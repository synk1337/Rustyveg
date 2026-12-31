//! Editing operations, independent of the interface (and therefore tested).
//!
//! They reproduce the gestures that make the "everything on the timeline" editing fast:
//! cut (S), trim an edge, Ctrl + drag an edge to change the rate, move,
//! drop a media (video + audio grouped), delete.

use std::collections::{HashMap, HashSet};

use rveg_core::i18n::trc;
use rveg_core::{Curve, Envelope, Keyframe, Lerp, ParamValue, PluginRef, Time, tr};

use crate::beats::on_frame;
use crate::model::{AudioEvent, Fade, Id, MAX_SEMITONES, MediaSource, Pitch, Project, VideoEvent, VideoTrack};
use crate::pace::{picture_among, sample, short_of, up};
use crate::runtime::Runtime;
use crate::streams::{self, Stream};

/// Duration of an event created from a media without a duration (still image, generator).
pub const DEFAULT_STILL_LENGTH: Time = Time(5 * rveg_core::FLICKS_PER_SECOND);

/// Playback rate allowed by Ctrl + drag.
pub const MIN_RATE: f64 = 0.05;
pub const MAX_RATE: f64 = 20.0;

#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub enum Kind {
    Video,
    Audio,
}

/// Location of an event: track type, track index, index within the track.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct Loc {
    pub kind: Kind,
    pub track: usize,
    pub index: usize,
}

pub fn locate(p: &Project, id: Id) -> Option<Loc> {
    for (track, t) in p.video_tracks.iter().enumerate() {
        if let Some(index) = t.events.iter().position(|e| e.id == id) {
            return Some(Loc { kind: Kind::Video, track, index });
        }
    }
    for (track, t) in p.audio_tracks.iter().enumerate() {
        if let Some(index) = t.events.iter().position(|e| e.id == id) {
            return Some(Loc { kind: Kind::Audio, track, index });
        }
    }
    None
}

pub fn video_event(p: &Project, id: Id) -> Option<&VideoEvent> {
    p.video_tracks.iter().flat_map(|t| &t.events).find(|e| e.id == id)
}

pub fn video_event_mut(p: &mut Project, id: Id) -> Option<&mut VideoEvent> {
    p.video_tracks.iter_mut().flat_map(|t| &mut t.events).find(|e| e.id == id)
}

pub fn audio_event(p: &Project, id: Id) -> Option<&AudioEvent> {
    p.audio_tracks.iter().flat_map(|t| &t.events).find(|e| e.id == id)
}

pub fn audio_event_mut(p: &mut Project, id: Id) -> Option<&mut AudioEvent> {
    p.audio_tracks.iter_mut().flat_map(|t| &mut t.events).find(|e| e.id == id)
}

/// Start, end and group of an event, whatever its type.
pub fn span(p: &Project, id: Id) -> Option<(Time, Time, Option<Id>)> {
    video_event(p, id)
        .map(|e| (e.start, e.end(), e.group))
        .or_else(|| audio_event(p, id).map(|e| (e.start, e.end(), e.group)))
}

/// The event and those of its group.
pub fn with_group(p: &Project, id: Id) -> Vec<Id> {
    let Some((_, _, Some(g))) = span(p, id) else { return vec![id] };
    let v = p.video_tracks.iter().flat_map(|t| &t.events).filter(|e| e.group == Some(g)).map(|e| e.id);
    let a = p.audio_tracks.iter().flat_map(|t| &t.events).filter(|e| e.group == Some(g)).map(|e| e.id);
    v.chain(a).collect()
}

/// The events `ids` and those of their groups.
pub(crate) fn with_groups(p: &Project, ids: &[Id]) -> HashSet<Id> {
    let all = || p.video_tracks.iter().flat_map(|t| &t.events).map(|e| (e.id, e.group)).chain(p.audio_tracks.iter().flat_map(|t| &t.events).map(|e| (e.id, e.group)));
    let mut chosen: HashSet<Id> = ids.iter().copied().collect();
    let groups: HashSet<Id> = all().filter(|(id, _)| chosen.contains(id)).filter_map(|(_, g)| g).collect();
    chosen.extend(all().filter(|(_, g)| g.is_some_and(|g| groups.contains(&g))).map(|(id, _)| id));
    chosen
}

/// The events of a project set aside from its tracks, to change thousands of them one after another:
/// only those at hand go back in the tracks meanwhile, where they are found at once.
pub(crate) struct Aside {
    video: Vec<(usize, Option<VideoEvent>)>,
    audio: Vec<(usize, Option<AudioEvent>)>,
    at: HashMap<Id, (Kind, usize)>,
    groups: HashMap<Id, Vec<Id>>,
}

impl Aside {
    pub(crate) fn of(p: &mut Project) -> Aside {
        let mut aside = Aside { video: Vec::new(), audio: Vec::new(), at: HashMap::new(), groups: HashMap::new() };
        aside.store(p);
        for (id, group) in aside.video.iter().flat_map(|(_, e)| e).map(|e| (e.id, e.group)).chain(aside.audio.iter().flat_map(|(_, e)| e).map(|e| (e.id, e.group))) {
            if let Some(g) = group {
                aside.groups.entry(g).or_default().push(id);
            }
        }
        aside
    }

    fn store(&mut self, p: &mut Project) {
        for (track, t) in p.video_tracks.iter_mut().enumerate() {
            for e in t.events.drain(..) {
                let next = self.video.len();
                let (_, i) = *self.at.entry(e.id).or_insert((Kind::Video, next));
                if i == next {
                    self.video.push((track, None));
                }
                self.video[i] = (track, Some(e));
            }
        }
        for (track, t) in p.audio_tracks.iter_mut().enumerate() {
            for e in t.events.drain(..) {
                let next = self.audio.len();
                let (_, i) = *self.at.entry(e.id).or_insert((Kind::Audio, next));
                if i == next {
                    self.audio.push((track, None));
                }
                self.audio[i] = (track, Some(e));
            }
        }
    }

    /// Changes the events `ids` and their groups, the only ones of the project meanwhile.
    pub(crate) fn with<R>(&mut self, p: &mut Project, ids: &[Id], change: impl FnOnce(&mut Project) -> R) -> R {
        for id in ids {
            let group = match self.at.get(id) {
                Some((Kind::Video, i)) => self.video[*i].1.as_ref().and_then(|e| e.group),
                Some((Kind::Audio, i)) => self.audio[*i].1.as_ref().and_then(|e| e.group),
                None => None,
            };
            for id in group.and_then(|g| self.groups.get(&g)).map_or(std::slice::from_ref(id), |g| g) {
                match self.at.get(id) {
                    Some((Kind::Video, i)) => {
                        let (track, e) = &mut self.video[*i];
                        p.video_tracks[*track].events.extend(e.take());
                    }
                    Some((Kind::Audio, i)) => {
                        let (track, e) = &mut self.audio[*i];
                        p.audio_tracks[*track].events.extend(e.take());
                    }
                    None => {}
                }
            }
        }
        resort(p);
        let done = change(p);
        self.store(p);
        done
    }

    /// Every event back on its track.
    pub(crate) fn put_back(self, p: &mut Project) {
        for (track, e) in self.video {
            p.video_tracks[track].events.extend(e);
        }
        for (track, e) in self.audio {
            p.audio_tracks[track].events.extend(e);
        }
        resort(p);
    }
}

pub(crate) fn resort(p: &mut Project) {
    p.video_tracks.iter_mut().for_each(|t| t.sort());
    p.audio_tracks.iter_mut().for_each(|t| t.sort());
}

pub(crate) fn shift_params(fx: &mut [PluginRef], dt: Time) {
    for r in fx {
        for v in r.params.values_mut() {
            if let ParamValue::Float(env) = v {
                *env = env.shifted(dt);
            }
        }
        r.mask = r.mask.iter().map(|w| w.shifted(dt)).collect();
    }
}

/// Effects whose time starts at `at`.
pub(crate) fn params_from(fx: &[PluginRef], at: Time) -> Vec<PluginRef> {
    split_params(fx, at).1
}

fn split_params(fx: &[PluginRef], at: Time) -> (Vec<PluginRef>, Vec<PluginRef>) {
    let (mut left, mut right) = (fx.to_vec(), fx.to_vec());
    for (l, r) in left.iter_mut().zip(right.iter_mut()) {
        for (key, v) in l.params.iter_mut() {
            if let ParamValue::Float(env) = v {
                let (a, b) = env.split_at(at);
                *env = a;
                r.params.insert(key.clone(), ParamValue::Float(b));
            }
        }
        (l.mask, r.mask) = l.mask.iter().map(|w| w.split_at(at)).unzip();
    }
    (left, right)
}

/// Cuts event `id` (and its group) at timeline time `t`.
/// Returns the identifiers of the new right-hand parts.
pub fn split(p: &mut Project, id: Id, t: Time) -> Vec<Id> {
    split_all(p, id, &[t])
}

/// [`split`] at each of the instants `times`, in one go: the first part keeps its identifier.
/// Returns those of the new parts, the last ones first.
pub fn split_all(p: &mut Project, id: Id, times: &[Time]) -> Vec<Id> {
    let mut times = times.to_vec();
    times.sort();
    times.dedup();
    let members: Vec<(Id, Time, Time)> = with_group(p, id).into_iter().filter_map(|m| span(p, m).map(|(s, e, _)| (m, s, e))).collect();
    let mut created = Vec::new();
    let mut cuts: Vec<Vec<(Time, Id, Option<Id>)>> = vec![Vec::new(); members.len()];
    for t in times.into_iter().rev() {
        let group = (members.len() > 1).then(|| p.new_id());
        for ((_, start, end), cuts) in members.iter().zip(&mut cuts) {
            if t > *start && t < *end {
                let part = p.new_id();
                created.push(part);
                cuts.push((t, part, group));
            }
        }
    }
    for ((m, ..), cuts) in members.into_iter().zip(cuts) {
        let Some(loc) = locate(p, m).filter(|_| !cuts.is_empty()) else { continue };
        // From the end: what is left of the event is cut again.
        match loc.kind {
            Kind::Video => {
                let track = &mut p.video_tracks[loc.track];
                let parts: Vec<VideoEvent> = cuts.into_iter().map(|(t, id, group)| split_video(&mut track.events[loc.index], t, id, group)).collect();
                track.events.extend(parts);
                track.sort();
            }
            Kind::Audio => {
                let track = &mut p.audio_tracks[loc.track];
                let parts: Vec<AudioEvent> = cuts.into_iter().map(|(t, id, group)| split_audio(&mut track.events[loc.index], t, id, group)).collect();
                track.events.extend(parts);
                track.sort();
            }
        }
    }
    created
}

/// `e` ends at `t`; what followed is the new event `id`, in the group `group`.
pub(crate) fn split_video(e: &mut VideoEvent, t: Time, id: Id, group: Option<Id>) -> VideoEvent {
    let local = t - e.start;
    let mut right = e.clone();
    (right.id, right.group) = (id, group);
    right.start = t;
    right.length = e.end() - t;
    right.take_offset = Time::from_seconds(e.source_seconds(local));
    right.fade_in = Fade::NONE;
    right.fade_in_transition = None;
    right.transition = None;
    right.transition_keys.clear();
    if let Some(v) = &e.velocity {
        let (a, b) = v.split_at(local);
        e.velocity = Some(a);
        right.velocity = Some(b);
    }
    if let Some(pc) = &e.pan_crop {
        let (a, b) = pc.split_at(local);
        e.pan_crop = Some(a);
        right.pan_crop = Some(b);
    }
    (e.fx, right.fx) = split_params(&e.fx, local);
    (e.opacity, right.opacity) = e.opacity.split_at(local);
    if let Some(g) = &e.grade {
        let (l, r) = g.split_at(local);
        e.grade = Some(l);
        right.grade = Some(r);
    }
    e.length = local;
    e.fade_out = Fade::NONE;
    e.fade_out_transition = None;
    right
}

/// What `e` plays between `a` and `b`, as the clip `id`; `e` then ends at `a`.
pub(crate) fn part_of_video(e: &mut VideoEvent, a: Time, b: Time, id: Id) -> VideoEvent {
    let mut part = if a > e.start { split_video(e, a, id, e.group) } else { VideoEvent { id, ..e.clone() } };
    if b < part.end() {
        split_video(&mut part, b, id, None);
    }
    part
}

/// [`part_of_video`] for a sound.
pub(crate) fn part_of_audio(e: &mut AudioEvent, a: Time, b: Time, id: Id) -> AudioEvent {
    let mut part = if a > e.start { split_audio(e, a, id, e.group) } else { AudioEvent { id, ..e.clone() } };
    if b < part.end() {
        split_audio(&mut part, b, id, None);
    }
    part
}

/// [`split_video`] for a sound.
pub(crate) fn split_audio(e: &mut AudioEvent, t: Time, id: Id, group: Option<Id>) -> AudioEvent {
    let local = t - e.start;
    let mut right = e.clone();
    (right.id, right.group) = (id, group);
    right.start = t;
    right.length = e.end() - t;
    right.take_offset = e.source_time(local);
    if let Some(v) = &e.velocity {
        let (a, b) = v.split_at(local);
        e.velocity = Some(a);
        right.velocity = Some(b);
    }
    if let Some(v) = &e.volume {
        let (a, b) = v.split_at(local);
        e.volume = Some(a);
        right.volume = Some(b);
    }
    right.fade_in = Fade::NONE;
    (e.fx, right.fx) = split_params(&e.fx, local);
    e.length = local;
    e.fade_out = Fade::NONE;
    right
}

/// Moves the event (and its group) by `dt`, without going before 0: its picture then stops on the
/// first frame where all of it has room.
pub fn move_by(p: &mut Project, ids: &[Id], dt: Time) {
    let all = with_groups(p, ids);
    let rate = p.settings.frame_rate;
    let picture = p.video_tracks.iter().flat_map(|t| &t.events).filter(|e| all.contains(&e.id)).map(|e| e.start).min();
    let video = p.video_tracks.iter_mut().flat_map(|t| &mut t.events).map(|e| (e.id, &mut e.start));
    let audio = p.audio_tracks.iter_mut().flat_map(|t| &mut t.events).map(|e| (e.id, &mut e.start));
    let starts: Vec<&mut Time> = video.chain(audio).filter(|(id, _)| all.contains(id)).map(|(_, start)| start).collect();
    let earliest = starts.iter().map(|s| **s).min().unwrap_or(Time::ZERO);
    let room = Time::ZERO - earliest;
    let dt = if dt < room { picture.map_or(room, |start| short_of(rate, start, room)) } else { dt };
    starts.into_iter().for_each(|s| *s += dt);
    resort(p);
}

/// Moves a single event to another track (same type).
pub fn move_to_track(p: &mut Project, id: Id, track: usize) {
    let Some(loc) = locate(p, id) else { return };
    match loc.kind {
        Kind::Video if track < p.video_tracks.len() && track != loc.track => {
            let e = p.video_tracks[loc.track].events.remove(loc.index);
            p.video_tracks[track].add(e);
        }
        Kind::Audio if track < p.audio_tracks.len() && track != loc.track => {
            let e = p.audio_tracks[loc.track].events.remove(loc.index);
            p.audio_tracks[track].add(e);
        }
        _ => {}
    }
}

/// Moves the events of type `kind` among `ids` by `by` tracks, all together: those on several
/// tracks stay as far apart. Where there is no track, one is made: after the last one, and for
/// videos above the first one too. `name`: what the nth track is called.
pub fn move_tracks(p: &mut Project, ids: &[Id], kind: Kind, by: i64, name: &dyn Fn(usize) -> String) {
    let ids: HashSet<Id> = ids.iter().copied().collect();
    let on: Vec<bool> = match kind {
        Kind::Video => p.video_tracks.iter().map(|t| t.events.iter().any(|e| ids.contains(&e.id))).collect(),
        Kind::Audio => p.audio_tracks.iter().map(|t| t.events.iter().any(|e| ids.contains(&e.id))).collect(),
    };
    let (Some(first), Some(last)) = (on.iter().position(|on| *on), on.iter().rposition(|on| *on)) else { return };
    let (first, last) = (first as i64, last as i64);
    let mut by = by;
    if kind == Kind::Audio {
        // Above the first sounds are the pictures.
        by = by.max(-first);
    }
    let above = (-(first + by)).max(0);
    for _ in 0..above {
        let track = VideoTrack::new(p.new_id(), &name(p.video_tracks.len() + 1));
        p.video_tracks.insert(0, track);
    }
    let count = |p: &Project| if kind == Kind::Video { p.video_tracks.len() } else { p.audio_tracks.len() } as i64;
    while count(p) <= last + by + above {
        let name = name(count(p) as usize + 1);
        match kind {
            Kind::Video => {
                p.add_video_track(&name);
            }
            Kind::Audio => {
                p.add_audio_track(&name);
            }
        }
    }
    match kind {
        Kind::Video => shift_tracks(p.video_tracks.iter_mut().map(|t| &mut t.events).collect(), by, |e| ids.contains(&e.id), |e| e.start),
        Kind::Audio => shift_tracks(p.audio_tracks.iter_mut().map(|t| &mut t.events).collect(), by, |e| ids.contains(&e.id), |e| e.start),
    }
}

/// The events that `moves` go `by` tracks further.
fn shift_tracks<E>(mut tracks: Vec<&mut Vec<E>>, by: i64, moves: impl Fn(&E) -> bool, start: impl Fn(&E) -> Time) {
    let mut moved: Vec<(usize, E)> = Vec::new();
    for (i, events) in tracks.iter_mut().enumerate() {
        let (gone, kept): (Vec<E>, Vec<E>) = std::mem::take(*events).into_iter().partition(&moves);
        **events = kept;
        moved.extend(gone.into_iter().map(|e| ((i as i64 + by) as usize, e)));
    }
    for (i, e) in moved {
        tracks[i].push(e);
    }
    for events in tracks {
        events.sort_by_key(&start);
    }
}

/// Trims (or extends) the start: the content stays in place on the timeline.
pub fn trim_start(p: &mut Project, id: Id, new_start: Time, min_len: Time) {
    for m in with_group(p, id) {
        trim_start_one(p, m, new_start, min_len);
    }
    resort(p);
}

/// [`trim_start`] of a single event, without its group (the track is not re-sorted).
pub(crate) fn trim_start_one(p: &mut Project, m: Id, new_start: Time, min_len: Time) {
    let Some((start, end, _)) = span(p, m) else { return };
    let new_start = new_start.min(end - min_len).max(Time::ZERO);
    let dt = new_start - start;
    if dt == Time::ZERO {
        return;
    }
    if let Some(e) = video_event_mut(p, m) {
        e.take_offset = Time::from_seconds(e.source_seconds(dt));
        e.velocity = e.velocity.as_ref().map(|v| v.shifted(Time::ZERO - dt));
        if let Some(pc) = &mut e.pan_crop {
            *pc = pc.shifted(Time::ZERO - dt);
        }
        shift_params(&mut e.fx, Time::ZERO - dt);
        e.grade = e.grade.as_ref().map(|g| g.shifted(Time::ZERO - dt));
        e.opacity = e.opacity.shifted(Time::ZERO - dt);
        e.start = new_start;
        e.length = end - new_start;
    } else if let Some(e) = audio_event_mut(p, m) {
        e.take_offset = e.source_time(dt);
        e.velocity = e.velocity.as_ref().map(|v| v.shifted(Time::ZERO - dt));
        e.volume = e.volume.as_ref().map(|v| v.shifted(Time::ZERO - dt));
        shift_params(&mut e.fx, Time::ZERO - dt);
        e.start = new_start;
        e.length = end - new_start;
    }
}

/// Trims (or extends) the end.
pub fn trim_end(p: &mut Project, id: Id, new_end: Time, min_len: Time) {
    for m in with_group(p, id) {
        trim_end_one(p, m, new_end, min_len);
    }
}

/// [`trim_end`] of a single event, without its group.
pub(crate) fn trim_end_one(p: &mut Project, m: Id, new_end: Time, min_len: Time) {
    let Some((start, _, _)) = span(p, m) else { return };
    let length = (new_end - start).max(min_len);
    if let Some(e) = video_event_mut(p, m) {
        e.length = length;
    } else if let Some(e) = audio_event_mut(p, m) {
        e.length = length;
    }
}

/// Ctrl + drag the end: the same content fills the new duration (the rate changes).
pub fn stretch_end(p: &mut Project, id: Id, new_end: Time, min_len: Time) {
    stretch(p, id, false, new_end, min_len);
}

/// The velocity envelope a clip starts with: normal speed. The points added to it take its curve,
/// smooth: the speed changes without a jolt.
pub fn normal_speed() -> Envelope<f64> {
    Envelope::constant(1.0).key(Time::ZERO, 1.0, Curve::Smooth).even()
}

/// `env` with the smooth curve at each of its points, but those that hold their speed (freezes) and those
/// whose curve was drawn by hand.
pub fn smoothed(env: &Envelope<f64>) -> Envelope<f64> {
    Envelope::from_keys(env.keys().iter().map(|k| Keyframe { curve: if matches!(k.curve, Curve::Hold | Curve::Free(_)) { k.curve } else { Curve::Smooth }, ..k.clone() })).even()
}

/// Does [`smoothed`] change something in the speed curve `env`?
pub fn is_rough(env: &Envelope<f64>) -> bool {
    rveg_core::looks_uneven(env) || smoothed(env) != env.clone().even()
}

/// A new point on the speed curve `env`, at `t`: the speed does not change. Where it was steady, the
/// parts on both sides are then those drawn ([`Keyframe::even`]); elsewhere, they stay what they were.
pub fn add_speed_point(env: &mut Envelope<f64>, t: Time) {
    add_key_keeping_value(env, t);
    let keys = env.keys();
    let i = keys.partition_point(|k| k.time < t);
    let v = keys[i].value;
    let steady = |k: Option<&Keyframe<f64>>| k.is_none_or(|k| k.value == v);
    let (before, after) = (steady(i.checked_sub(1).map(|j| &keys[j])), steady(keys.get(i + 1)));
    if let (true, Some(j)) = (before, i.checked_sub(1)) {
        env.set_even(j, true);
    }
    if after {
        env.set_even(i, true);
    }
}

/// The same, the speed curve going through its new point as it did.
pub fn cut_speed(env: &mut Envelope<f64>, t: Time) {
    let exact = env.keys().windows(2).find(|k| k[0].time < t && t < k[1].time).is_none_or(|k| k[0].even || k[0].value.max(k[1].value) <= 1.0);
    let before = env.clone();
    add_speed_point(env, t);
    if exact {
        let even: Vec<bool> = env.keys().iter().map(|k| k.even).collect();
        *env = before;
        env.cut(t);
        even.into_iter().enumerate().for_each(|(i, even)| env.set_even(i, even));
    }
}

/// Moves the point `index` of a speed curve, and gives the parts on both sides of it the curve
/// drawn. Returns its new number.
pub fn move_speed_point(env: &mut Envelope<f64>, index: usize, t: Time, v: f64) -> usize {
    let i = env.move_key(index, t, v);
    for j in i.saturating_sub(1)..=i {
        env.set_even(j, true);
    }
    i
}

/// The curve of the part of a speed curve that starts at its point `index`: the one drawn.
pub fn set_speed_curve(env: &mut Envelope<f64>, index: usize, curve: Curve) {
    env.set_curve(index, curve);
    env.set_even(index, true);
}

/// Velocity envelope of an event, video or audio.
pub fn velocity(p: &Project, id: Id) -> Option<&Envelope<f64>> {
    video_event(p, id).map(|e| &e.velocity).or_else(|| audio_event(p, id).map(|e| &e.velocity))?.as_ref()
}

/// [`velocity`], to be changed; `None`: no such event.
pub fn velocity_mut(p: &mut Project, id: Id) -> Option<&mut Option<Envelope<f64>>> {
    if video_event(p, id).is_some() {
        return video_event_mut(p, id).map(|e| &mut e.velocity);
    }
    audio_event_mut(p, id).map(|e| &mut e.velocity)
}

/// The video event whose speed the sound `e` takes: its picture, unless it plays at its own speed.
pub fn picture_of(p: &Project, e: &AudioEvent) -> Option<Id> {
    if e.follows { linked_picture(p, e) } else { None }
}

/// The sounds of the video event `id`: the same media, in the same group.
pub fn linked_sounds(p: &Project, id: Id) -> Vec<Id> {
    let Some((media, Some(group))) = video_event(p, id).map(|e| (e.media, e.group)) else { return Vec::new() };
    p.audio_tracks.iter().flat_map(|t| &t.events).filter(|e| e.group == Some(group) && e.media == media).map(|e| e.id).collect()
}

/// The sounds among the clips `ids`, and those of the pictures among them; each once.
pub fn sounds_of(p: &Project, ids: &[Id]) -> Vec<Id> {
    let mut sounds: Vec<Id> = ids.iter().flat_map(|id| if audio_event(p, *id).is_some() { vec![*id] } else { linked_sounds(p, *id) }).collect();
    sounds.sort();
    sounds.dedup();
    sounds
}

/// Moves the pitch of the sounds `ids` by `semitones` more, to the nearest cent, within
/// [`MAX_SEMITONES`]; those moved together stay as far from each other.
pub fn transpose(p: &mut Project, ids: &[Id], semitones: f32) {
    let now: Vec<f32> = ids.iter().filter_map(|id| audio_event(p, *id)).map(|e| e.semitones).collect();
    let (low, high) = now.iter().fold((0.0f32, 0.0f32), |(a, b), x| (a.min(*x), b.max(*x)));
    let by = semitones.clamp((-MAX_SEMITONES - low).min(0.0), (MAX_SEMITONES - high).max(0.0));
    for id in ids {
        if let Some(e) = audio_event_mut(p, *id) {
            e.semitones = ((e.semitones + by) * 100.0).round() / 100.0;
        }
    }
}

/// The picture of the sound `e`: the same media, in the same group.
pub fn linked_picture(p: &Project, e: &AudioEvent) -> Option<Id> {
    let group = e.group?;
    let same = p.video_tracks.iter().flat_map(|t| &t.events).filter(|v| v.group == Some(group) && v.media == e.media);
    // Several pieces of it in one group: the one it plays the longest with.
    same.max_by_key(|v| v.end().min(e.end()) - v.start.max(e.start)).map(|v| v.id)
}

/// The event whose speed `id` plays at: the picture of a sound that follows it, itself otherwise.
pub fn speed_owner(p: &Project, id: Id) -> Id {
    audio_event(p, id).and_then(|e| picture_of(p, e)).unwrap_or(id)
}

/// Position in the media (seconds) of an event, video or audio, at local time `local`.
pub fn source_at(p: &Project, id: Id, local: Time) -> Option<f64> {
    video_event(p, id).map(|e| e.source_seconds(local)).or_else(|| audio_event(p, id).map(|e| e.source_time(local).seconds()))
}

/// Back to the playback rate ×1, the same content filling its own duration; the group with it.
pub fn restore_rate(p: &mut Project, id: Id, min_len: Time) {
    let (Some((start, end, _)), Some(rate)) = (span(p, id), rate_of(p, id)) else { return };
    stretch(p, id, false, start + (end - start).scale(rate), min_len);
    for m in with_group(p, id) {
        // What the rounding of the lengths left.
        let one = |r: &mut f64| {
            if (*r - 1.0).abs() < 1e-5 {
                *r = 1.0;
            }
        };
        if let Some(e) = video_event_mut(p, m) {
            one(&mut e.playback_rate);
        } else if let Some(e) = audio_event_mut(p, m) {
            one(&mut e.playback_rate);
        }
    }
}

/// Gives each sound that follows its picture the speed of that picture, instant for instant on
/// the timeline. What it plays where the picture starts does not change: a sound slipped on
/// purpose stays slipped. To be called after any change; nothing happens where nothing changed.
pub fn follow_pictures(p: &mut Project) {
    let mut changes = Vec::new();
    for e in p.audio_tracks.iter().flat_map(|t| &t.events) {
        let Some(v) = picture_of(p, e).and_then(|id| video_event(p, id)) else { continue };
        let velocity = v.velocity.as_ref().map(|env| if v.start == e.start { env.clone() } else { env.shifted(v.start - e.start) });
        if velocity == e.velocity && v.playback_rate == e.playback_rate {
            continue;
        }
        let local = v.start - e.start;
        let mut new = AudioEvent { velocity, playback_rate: v.playback_rate, ..e.clone() };
        new.take_offset += e.source_time(local) - new.source_time(local);
        changes.push(new);
    }
    for new in changes {
        if let Some(e) = audio_event_mut(p, new.id) {
            *e = new;
        }
    }
}

/// Sounds from before they could follow their picture: those that play at their own speed, like
/// their picture if they have one, take what a new clip has. Nothing sounds different; a speed
/// given from now on is heard. To be called on a project just read; one that knows about it already
/// ([`Project::sounds_follow`]) keeps what was chosen for each.
pub(crate) fn adopt_sounds(p: &mut Project) {
    if std::mem::replace(&mut p.sounds_follow, true) {
        return;
    }
    let own = |v: Id| video_event(p, v).is_some_and(VideoEvent::at_own_speed);
    let old = |e: &&AudioEvent| !e.follows && e.pitch == Pitch::Tape && e.at_own_speed() && linked_picture(p, e).is_none_or(own);
    let ids: Vec<Id> = p.audio_tracks.iter().flat_map(|t| &t.events).filter(old).map(|e| e.id).collect();
    for id in ids {
        let generated = audio_event(p, id).and_then(|e| p.media_item(e.media)).is_some_and(|m| matches!(m.source, MediaSource::AudioGenerator { .. }));
        if let Some(e) = audio_event_mut(p, id) {
            (e.follows, e.pitch) = (true, if generated { Pitch::Tape } else { Pitch::Kept });
        }
    }
}

/// The sound takes the speed of its picture, or plays at its own.
pub fn set_follows(p: &mut Project, id: Id, on: bool) {
    let picture = audio_event(p, id).and_then(|e| linked_picture(p, e)).and_then(|v| video_event(p, v)).map(|v| v.start);
    let Some(e) = audio_event_mut(p, id) else { return };
    e.follows = on;
    if !on {
        e.pitch = Pitch::Kept;
    }
    if let (false, Some(start)) = (on, picture) {
        let local = start - e.start;
        let before = e.source_time(local);
        (e.velocity, e.playback_rate) = (None, 1.0);
        e.take_offset += before - e.source_time(local);
    }
    follow_pictures(p);
}

/// A curve of a clip (its speed, its frame) that goes from the length `from` to `to`, by either
/// edge: its points move with the start of the clip and keep their spacing. Those the end reaches,
/// or that were on it, go with it while a long stretch where nothing changes before them ([`give`])
/// can take the change; a last point that only holds its value up to the end stays there. What does
/// not fit is past the end: hidden, not lost. `least`: a frame.
pub fn moved_with_edges<T: Lerp + PartialEq>(curve: &Envelope<T>, from: Time, to: Time, least: Time) -> Envelope<T> {
    let all = curve.keys();
    let near_end = from - least.scale(0.5);
    let holds = match all {
        [.., a, b] => b.time >= near_end && a.value == b.value,
        _ => false,
    };
    let keys = &all[..all.len() - usize::from(holds)];
    let last = keys[keys.len() - 1].time;
    let by = if last > from + least.scale(0.5) {
        Time::ZERO
    } else if last >= near_end {
        to - from
    } else {
        (to - last).min(Time::ZERO)
    };
    let (tail, room) = give(keys, from - last, least).filter(|_| by != Time::ZERO).unwrap_or((keys.len(), Time::ZERO));
    let by = by.max(Time::ZERO - room);
    let mut out: Vec<Keyframe<T>> = keys.iter().enumerate().map(|(i, k)| Keyframe { time: if i < tail { k.time } else { k.time + by }, ..k.clone() }).collect();
    if holds {
        let time = to.max(out[out.len() - 1].time + least);
        out.push(Keyframe { time, ..all[all.len() - 1].clone() });
    }
    let moved = Envelope::from_keys(out);
    if curve.is_animated() { moved.animated() } else { moved }
}

/// The stretch where nothing changes that gets shorter or longer with the clip: the first point
/// after it, and how much shorter it may get. The longest one, if it is before every change, or
/// lasts longer than all the changes around it (and than what is `after` the last point): between
/// closer points, it is part of a ramp.
fn give<T: PartialEq>(keys: &[Keyframe<T>], after: Time, least: Time) -> Option<(usize, Time)> {
    let same = |i: usize| keys[i].value == keys[i + 1].value;
    let first = (0..keys.len() - 1).find(|i| !same(*i)).unwrap_or(keys.len());
    let mut best = (keys[0].time > Time::ZERO).then_some((keys[0].time, 0, keys[0].time));
    for i in (0..keys.len() - 1).filter(|i| same(*i) || keys[*i].curve == Curve::Hold) {
        let length = keys[i + 1].time - keys[i].time.max(Time::ZERO);
        let around = if i <= first { Time::ZERO } else { (keys[i].time - keys[first].time + keys[keys.len() - 1].time - keys[i + 1].time).max(after) };
        let room = length - around.max(least);
        if room >= Time::ZERO && best.is_none_or(|b| length > b.0) {
            best = Some((length, i + 1, room));
        }
    }
    best.map(|(_, tail, room)| (tail, room))
}

/// The points of the speed and of the frame (Pan/Crop) move with the edges of the clips trimmed
/// between `before` and `p`: [`ramps_follow_edges`], [`frames_follow_edges`].
pub fn points_follow_edges(before: &Project, p: &mut Project) {
    ramps_follow_edges(before, p);
    frames_follow_edges(before, p);
}

/// The keyframes of the frame (Pan/Crop) move with the edges of the clips trimmed between `before`
/// and `p`, like the points of their speed ([`moved_with_edges`]): trimming the start does not take
/// them away. Those made from what the pictures show ([`PanCrop::on_pictures`]) stay on them, those
/// laid on the beat stay on the beat, and the subject the frame follows is where it is.
///
/// [`PanCrop::on_pictures`]: rveg_video::PanCrop::on_pictures
pub fn frames_follow_edges(before: &Project, p: &mut Project) {
    let least = p.settings.frame_rate.frame_duration();
    for (t, track) in p.video_tracks.iter_mut().enumerate() {
        for (i, e) in track.events.iter_mut().enumerate() {
            let Some(pc) = e.pan_crop.as_mut().filter(|pc| !pc.on_pictures && !pc.is_still()) else { continue };
            // Mostly where it was.
            let was = before.video_tracks.get(t).and_then(|t| t.events.get(i)).filter(|o| o.id == e.id).or_else(|| video_event(before, e.id));
            let Some((was, frame)) = was.and_then(|o| Some((o, &o.pan_crop.as_ref()?.frame))) else { continue };
            // Another rate: the clip was stretched, its keyframes with it.
            if was.length == e.length || was.length <= Time::ZERO || was.playback_rate != e.playback_rate || crate::beats::on_beats(before, e.id, frame) {
                continue;
            }
            pc.frame = moved_with_edges(frame, was.length, e.length, least);
        }
    }
}

/// The velocity points move with the edges of the clips trimmed between `before` and `p`
/// ([`moved_with_edges`]). The clip keeps the frame of the edge that did not move, its sound stays
/// in sync. A curve laid on the beat stays there ([`beats::carries`](crate::beats::carries)).
pub fn ramps_follow_edges(before: &Project, p: &mut Project) {
    let videos = p.video_tracks.iter().flat_map(|t| &t.events).filter(|e| e.velocity.is_some()).map(|e| e.id);
    let sounds = p.audio_tracks.iter().flat_map(|t| &t.events).filter(|e| e.velocity.is_some()).map(|e| e.id);
    for id in videos.chain(sounds).collect::<Vec<_>>() {
        let (Some(old), Some((s0, e0, _)), Some((s1, e1, _))) = (velocity(before, id), span(before, id), span(p, id)) else { continue };
        let (len0, len1) = (e0 - s0, e1 - s1);
        // Another rate: the clip was stretched, its curve with it.
        if len0 == len1 || len0 <= Time::ZERO || rate_of(before, id) != rate_of(p, id) || speed_owner(p, id) != id {
            continue;
        }
        if video_event(p, id).is_some() && crate::beats::carries(before, id) {
            continue;
        }
        let at = |p: &Project, local: Time| source_at(p, id, local).unwrap_or(0.0);
        let (first, last) = (at(p, Time::ZERO), at(p, len1));
        let end_stays = (last - at(before, len0)).abs() < (first - at(before, Time::ZERO)).abs();
        // What its sounds play where the picture starts.
        let sounds: Vec<(Id, Time, f64)> = linked_sounds(p, id)
            .into_iter()
            .filter_map(|a| audio_event(p, a))
            .filter(|a| picture_of(p, a) == Some(id))
            .map(|a| (a.id, a.start, a.source_time(s1 - a.start).seconds()))
            .collect();

        let curve = moved_with_edges(old, len0, len1, p.settings.frame_rate.frame_duration());
        if let Some(v) = velocity_mut(p, id) {
            *v = Some(curve.clone());
        }
        let moved = if end_stays { last - at(p, len1) } else { 0.0 };
        let shift = |offset: Time, by: f64| offset + Time::from_seconds(by);
        if let Some(e) = video_event_mut(p, id) {
            e.take_offset = shift(e.take_offset, moved);
        } else if let Some(e) = audio_event_mut(p, id) {
            e.take_offset = shift(e.take_offset, moved);
        }
        for (a, start, heard) in sounds {
            if let Some(e) = audio_event_mut(p, a) {
                e.velocity = Some(curve.shifted(s1 - start));
                e.take_offset = shift(e.take_offset, heard + moved - e.source_time(s1 - start).seconds());
            }
        }
    }
}

/// Playback rate of an event, video or audio.
pub fn rate_of(p: &Project, id: Id) -> Option<f64> {
    video_event(p, id).map(|e| e.playback_rate).or_else(|| audio_event(p, id).map(|e| e.playback_rate))
}

/// Time stretch (Ctrl + drag an edge, or the time stretch tool): the edge (`left`: the start)
/// goes to `edge` and the same content fills the new duration, so the playback rate changes; the
/// other edge stays. The whole group stretches together, video and audio alike, so they stay in
/// sync. At the rate limits ([`MIN_RATE`], [`MAX_RATE`]), the duration follows the allowed rate.
pub fn stretch(p: &mut Project, id: Id, left: bool, edge: Time, min_len: Time) {
    let Some((s0, e0, _)) = span(p, id) else { return };
    let new = if left { e0 - edge.max(Time::ZERO).min(e0 - min_len) } else { (edge - s0).max(min_len) };
    let members = with_group(p, id);
    // The group scales around the edge that stays: as far as the rate of each member goes, none
    // before zero, nor shorter than `min_len` (one that was already does not shrink).
    let pivot = if left { e0 } else { s0 };
    let (mut least, mut most) = (0.0f64, f64::INFINITY);
    for m in &members {
        let (Some(r), Some((s, e, _))) = (rate_of(p, *m), span(p, *m)) else { continue };
        (least, most) = (least.max(r / MAX_RATE).max(min_len.seconds() / (e - s).seconds()), most.min(r / MIN_RATE));
        if s < pivot {
            most = most.min(pivot.seconds() / (pivot - s).seconds());
        }
    }
    let f = (new.seconds() / (e0 - s0).seconds()).max(least.min(1.0)).min(most.max(1.0));
    for m in members {
        let Some((s, e, _)) = span(p, m) else { continue };
        let (start, length) = (pivot + (s - pivot).scale(f), Time::from_seconds((e - s).seconds() * f));
        let start = start.max(Time::ZERO);
        if let Some(ev) = video_event_mut(p, m) {
            (ev.start, ev.length, ev.playback_rate) = (start, length, ev.playback_rate / f);
            // The speed changes where it did in the content, not at the same time.
            ev.velocity = ev.velocity.as_ref().map(|v| v.stretched(f));
            // The frame too: it moves with what the clip shows.
            ev.pan_crop = ev.pan_crop.as_ref().map(|pc| pc.stretched(f));
            // And the masks: they stay on what they surround.
            let of_effects = ev.fx.iter_mut().flat_map(|r| &mut r.mask);
            let of_layers = ev.grade.iter_mut().flat_map(|g| &mut g.layers).flat_map(|l| &mut l.windows);
            for w in of_effects.chain(of_layers) {
                *w = w.stretched(f);
            }
        } else if let Some(ev) = audio_event_mut(p, m) {
            (ev.start, ev.length, ev.playback_rate) = (start, length, ev.playback_rate / f);
            ev.velocity = ev.velocity.as_ref().map(|v| v.stretched(f));
            ev.volume = ev.volume.as_ref().map(|v| v.stretched(f));
        }
    }
    resort(p);
}

/// Stretching the start; when rippling, the event stays in place (its end moves instead) and
/// what follows tracks its end.
pub fn stretch_start_ripple(p: &mut Project, id: Id, new_start: Time, min_len: Time, mode: Ripple) {
    let Some((s0, e0, _)) = span(p, id) else { return };
    if mode.is_on() {
        trim_end_ripple(p, id, s0 + (e0 - new_start), min_len, true, mode);
    } else {
        stretch(p, id, true, new_start, min_len);
    }
}

// ---- Edit tools: slip, slide, roll, shuffle, split trim -----------------------------------

/// What an event shows of its media: offset (s), media consumed up to its end (s), rate, media,
/// and whether it loops (a video can repeat its media; audio goes silent past its end).
struct Take {
    offset: f64,
    used: f64,
    rate: f64,
    media: Id,
    loops: bool,
}

fn take_of(p: &Project, id: Id) -> Option<Take> {
    if let Some(e) = video_event(p, id) {
        let offset = e.take_offset.seconds();
        return Some(Take { offset, used: e.source_seconds(e.length) - offset, rate: e.playback_rate, media: e.media, loops: e.loop_media });
    }
    audio_event(p, id).map(|e| Take { offset: e.take_offset.seconds(), used: (e.source_time(e.length) - e.take_offset).seconds(), rate: e.playback_rate, media: e.media, loops: false })
}

fn set_take_offset(p: &mut Project, id: Id, offset: f64) {
    let offset = Time::from_seconds(offset.max(0.0));
    if let Some(e) = video_event_mut(p, id) {
        e.set_offset(offset);
    } else if let Some(e) = audio_event_mut(p, id) {
        e.set_offset(offset);
    }
}

/// Slip (Alt + drag an event, or the slip tool): the media moves by `dt` under the event, which
/// stays in place; its group slips along (picture and sound stay in sync), not its other takes. Every member keeps
/// showing its own media: never before its first frame, nor past its end unless it loops.
/// Returns the shift applied.
pub fn slip(p: &mut Project, rt: &Runtime, id: Id, dt: Time) -> Time {
    let members = with_group(p, id);
    let (mut lo, mut hi) = (f64::NEG_INFINITY, f64::INFINITY);
    for m in &members {
        let Some(t) = take_of(p, *m) else { continue };
        // The offset goes down by `dt × rate`: it stays ≥ 0 and the end stays in the media.
        hi = hi.min(t.offset / t.rate);
        if let (false, Some(d)) = (t.loops, rt.duration(t.media)) {
            lo = lo.max((t.offset + t.used - d.seconds()) / t.rate);
        }
    }
    let d = dt.seconds().clamp(lo.min(0.0), hi.max(0.0));
    for m in members {
        if let Some(t) = take_of(p, m) {
            set_take_offset(p, m, t.offset - d * t.rate);
        }
    }
    Time::from_seconds(d)
}

/// Slip trim (Alt + drag an edge, or an edge with the slip tool): the edge (`left`: the start)
/// goes to `t` and the media moves with it, so the edge keeps its frame while the opposite edge,
/// which stays in place, shows other media. The group follows. Returns the edge's shift.
pub fn slip_trim(p: &mut Project, rt: &Runtime, id: Id, left: bool, t: Time, min_len: Time) -> Time {
    let Some((s0, e0, _)) = span(p, id) else { return Time::ZERO };
    let members = with_group(p, id);
    // How far each way every member lets the edge go: a clip already shorter than `min_len` stays as
    // it is, without pushing the others.
    let (mut lo, mut hi) = (f64::NEG_INFINITY, f64::INFINITY);
    for m in &members {
        let (Some(tk), Some((s, e, _))) = (take_of(p, *m), span(p, *m)) else { continue };
        let len = (e - s).seconds();
        if left {
            // The start keeps its frame: extending it lengthens what the end consumes.
            (lo, hi) = (lo.max(-s.seconds()), hi.min(len - min_len.seconds()));
            if let (false, Some(dur)) = (tk.loops, rt.duration(tk.media)) {
                lo = lo.max(-((dur.seconds() - tk.offset - tk.used) / tk.rate).max(0.0));
            }
        } else {
            // The end keeps its frame: the offset goes down by `d × rate`.
            (lo, hi) = (lo.max(min_len.seconds() - len), hi.min(tk.offset / tk.rate));
        }
    }
    let d = (t - if left { s0 } else { e0 }).seconds().max(lo.min(0.0)).min(hi.max(0.0));
    for m in members {
        let (Some(tk), Some((s, e, _))) = (take_of(p, m), span(p, m)) else { continue };
        let dt = Time::from_seconds(d);
        if left {
            if let Some(ev) = video_event_mut(p, m) {
                (ev.start, ev.length) = (s + dt, e - s - dt);
            } else if let Some(ev) = audio_event_mut(p, m) {
                (ev.start, ev.length) = (s + dt, e - s - dt);
            }
        } else {
            if let Some(ev) = video_event_mut(p, m) {
                ev.length = e - s + dt;
            } else if let Some(ev) = audio_event_mut(p, m) {
                ev.length = e - s + dt;
            }
            set_take_offset(p, m, tk.offset - d * tk.rate);
        }
    }
    resort(p);
    Time::from_seconds(d)
}

/// The event of the same track that touches or overlaps the start (`left`) or the end of `id`,
/// without covering it: the other side of its cut.
pub fn neighbor(p: &Project, id: Id, left: bool) -> Option<Id> {
    let loc = locate(p, id)?;
    let (s, e, _) = span(p, id)?;
    let spans: Vec<(Id, Time, Time)> = match loc.kind {
        Kind::Video => p.video_tracks[loc.track].events.iter().map(|x| (x.id, x.start, x.end())).collect(),
        Kind::Audio => p.audio_tracks[loc.track].events.iter().map(|x| (x.id, x.start, x.end())).collect(),
    };
    spans
        .into_iter()
        .filter(|&(n, ns, ne)| n != id && if left { ns < s && ne >= s && ne < e } else { ns > s && ns <= e && ne > e })
        .max_by_key(|&(_, ns, ne)| if left { ne } else { Time::ZERO - ns })
        .map(|(n, ..)| n)
}

/// Rolling edit (an edge with the slide tool): the cut between the edge of `id` (`left`: its
/// start) and its [`neighbor`] moves by `dt`. Both keep their media in place on the timeline and
/// an overlap keeps its length: only the moment of the cut changes. Without a neighbor, a plain
/// trim. Groups follow. Returns the shift applied.
pub fn roll(p: &mut Project, id: Id, left: bool, dt: Time, min_len: Time) -> Time {
    let Some((s0, e0, _)) = span(p, id) else { return Time::ZERO };
    let nb = neighbor(p, id, left).and_then(|n| span(p, n).map(|(ns, ne, _)| (n, ns, ne)));
    let mut d = dt;
    let pictures = picture_among(p, &[id]).is_some() || nb.is_some_and(|n| picture_among(p, &[n.0]).is_some());
    let rate = p.settings.frame_rate;
    let on_frames = |d: Time, edge: Time| if d != dt && pictures { short_of(rate, edge, d) } else { d };
    // The other side, when it is a sound that overlaps by a part of a frame: its picture stays on frames.
    let sound = nb.is_some_and(|(n, ..)| audio_event(p, n).is_some() && picture_among(p, &[n]).is_some());
    let other = |t: Time| if sound { on_frame(t, rate) } else { t };
    if left {
        // A clip already shorter than `min_len` stays as it is, without pushing the cut.
        d = d.max(Time::ZERO - s0).min((e0 - s0 - min_len).max(Time::ZERO));
        if let Some((_, ns, ne)) = nb {
            d = d.max((min_len - (ne - ns)).min(Time::ZERO));
        }
        d = on_frames(d, s0);
        if d == Time::ZERO {
            return d;
        }
        trim_start(p, id, s0 + d, min_len);
        if let Some((n, _, ne)) = nb {
            trim_end(p, n, other(ne + d), min_len);
        }
    } else {
        d = d.max((min_len - (e0 - s0)).min(Time::ZERO));
        if let Some((_, ns, ne)) = nb {
            d = d.min((ne - ns - min_len).max(Time::ZERO));
        }
        d = on_frames(d, e0);
        if d == Time::ZERO {
            return d;
        }
        trim_end(p, id, e0 + d, min_len);
        if let Some((n, ns, _)) = nb {
            trim_start(p, n, other(ns + d), min_len);
        }
    }
    d
}

/// Slide (Ctrl + Alt + drag an event, or the slide tool): the event moves by `dt` while its media
/// stays in place on the timeline, like a window sliding over it; the events that touch or overlap
/// its edges follow (their cuts roll), so no gap or extra overlap appears and the rest of the
/// timeline does not move. The group slides along. Returns the shift applied.
pub fn slide(p: &mut Project, rt: &Runtime, id: Id, dt: Time, min_len: Time) -> Time {
    let members = with_group(p, id);
    let mut d = dt.seconds();
    let mut plan: Vec<(Id, Option<Id>, Option<Id>)> = Vec::new();
    for &m in &members {
        let (Some((s, _, _)), Some(tk)) = (span(p, m), take_of(p, m)) else { continue };
        d = d.max(-s.seconds());
        // The media stays: the offset changes by `d × rate`, within the media.
        d = d.max(-tk.offset / tk.rate);
        if let (false, Some(dur)) = (tk.loops, rt.duration(tk.media)) {
            d = d.min(((dur.seconds() - tk.offset - tk.used) / tk.rate).max(0.0));
        }
        let before = neighbor(p, m, true).filter(|n| !members.contains(n));
        let after = neighbor(p, m, false).filter(|n| !members.contains(n));
        if let Some((ns, ne, _)) = before.and_then(|n| span(p, n)) {
            d = d.max((min_len - (ne - ns)).seconds().min(0.0));
        }
        if let Some((ns, ne, _)) = after.and_then(|n| span(p, n)) {
            d = d.min((ne - ns - min_len).seconds().max(0.0));
        }
        plan.push((m, before, after));
    }
    let stopped = d != dt.seconds();
    let dt = Time::from_seconds(d);
    let picture = picture_among(p, &[id]).and_then(|v| span(p, v)).filter(|_| stopped);
    let dt = picture.map_or(dt, |v| short_of(p.settings.frame_rate, v.0, dt));
    for (m, before, after) in plan {
        let Some((s, e, _)) = span(p, m) else { continue };
        let length = e - s;
        // Moving the start with the media in place, then restoring the length (in the order
        // that never makes the event shorter than a frame).
        if dt > Time::ZERO {
            trim_end_one(p, m, e + dt, min_len);
            trim_start_one(p, m, s + dt, min_len);
        } else {
            trim_start_one(p, m, s + dt, min_len);
            trim_end_one(p, m, s + dt + length, min_len);
        }
        if let Some(n) = before {
            if let Some((_, ne, _)) = span(p, n) {
                trim_end_one(p, n, ne + dt, min_len);
            }
        }
        if let Some(n) = after {
            if let Some((ns, _, _)) = span(p, n) {
                trim_start_one(p, n, ns + dt, min_len);
            }
        }
    }
    resort(p);
    dt
}

/// Where the shuffle tool puts events back on a track: the cut nearest to `t` (inside an event,
/// its start or its end, whichever is closer); on an empty track, `t` itself, or the frame there.
fn shuffle_point(p: &Project, kind: Kind, track: usize, t: Time) -> Time {
    let spans: Vec<(Time, Time)> = match kind {
        Kind::Video => p.video_tracks[track].events.iter().map(|e| (e.start, e.end())).collect(),
        Kind::Audio => p.audio_tracks[track].events.iter().map(|e| (e.start, e.end())).collect(),
    };
    if let Some(&(s, e)) = spans.iter().find(|(s, e)| t >= *s && t < *e) {
        return if t - s < e - t { s } else { e };
    }
    spans.iter().flat_map(|&(s, e)| [s, e]).min_by_key(|c| (*c - t).0.abs()).unwrap_or_else(|| {
        let set = &p.settings;
        if kind == Kind::Video { on_frame(t, set.frame_rate) } else { sample(set, t) }.max(Time::ZERO)
    })
}

/// Shuffle tool: `ids` (and their groups) leave their place, whose gap closes, then go back in at
/// the cut of `anchor`'s track nearest to `t`, pushing what follows (an event straddling that point
/// on another of their tracks is split). The order of the clips changes; no gap or overlap
/// appears, and the track envelopes do not move. Returns where they went in.
pub fn shuffle(p: &mut Project, ids: &[Id], anchor: Id, t: Time) -> Option<Time> {
    let mut all: Vec<Id> = ids.iter().flat_map(|id| with_group(p, *id)).collect();
    all.sort();
    all.dedup();
    // With a picture, a sound goes in at a cut of the pictures.
    let aloc = locate(p, picture_among(p, &[anchor]).or_else(|| picture_among(p, ids)).unwrap_or(anchor))?;
    let block_start = all.iter().filter_map(|id| span(p, *id)).map(|s| s.0).min()?;
    let block_end = all.iter().filter_map(|id| span(p, *id)).map(|s| s.1).max()?;
    let tracks = tracks_of(p, &all);
    // Lift the events.
    let spans: Vec<(Kind, usize, Time, Time)> = all.iter().filter_map(|id| Some((locate(p, *id)?, span(p, *id)?))).map(|(l, s)| (l.kind, l.track, s.0, s.1)).collect();
    let mut video: Vec<(usize, VideoEvent)> = Vec::new();
    let mut audio: Vec<(usize, AudioEvent)> = Vec::new();
    for (ti, track) in p.video_tracks.iter_mut().enumerate() {
        let (lifted, kept): (Vec<_>, Vec<_>) = std::mem::take(&mut track.events).into_iter().partition(|e| all.contains(&e.id));
        track.events = kept;
        video.extend(lifted.into_iter().map(|e| (ti, e)));
    }
    for (ti, track) in p.audio_tracks.iter_mut().enumerate() {
        let (lifted, kept): (Vec<_>, Vec<_>) = std::mem::take(&mut track.events).into_iter().partition(|e| all.contains(&e.id));
        track.events = kept;
        audio.extend(lifted.into_iter().map(|e| (ti, e)));
    }
    close_gaps(p, &spans, &tracks, Ripple::Tracks, false);
    // Make room at the chosen cut.
    let at = shuffle_point(p, aloc.kind, aloc.track, t);
    let straddling: Vec<Id> = p
        .video_tracks
        .iter()
        .enumerate()
        .flat_map(|(ti, t)| t.events.iter().map(move |e| (Kind::Video, ti, e.start, e.end(), e.id)))
        .chain(p.audio_tracks.iter().enumerate().flat_map(|(ti, t)| t.events.iter().map(move |e| (Kind::Audio, ti, e.start, e.end(), e.id))))
        .filter(|(k, ti, s, e, _)| tracks.contains(&(*k, *ti)) && *s < at && *e > at)
        .map(|(.., id)| id)
        .collect();
    for id in straddling {
        // A sound cut with its picture, on a frame.
        let at = if picture_among(p, &[id]).is_some() && !p.video_tracks.iter().flat_map(|t| &t.events).any(|e| e.start == at || e.end() == at) { up(p.settings.frame_rate, at) } else { at };
        if span(p, id).is_some_and(|(s, e, _)| s < at && e > at) {
            split(p, id, at);
        }
    }
    let cut = |t: Time| video.iter().any(|(_, e)| e.start == t || e.end() == t);
    // When a sound comes first, its pictures still land on frames.
    let to = match video.iter().map(|(_, e)| e.start - block_start + at).min() {
        Some(first) if !cut(block_start) => at + up(p.settings.frame_rate, first) - first,
        _ => at,
    };
    let room = block_end - block_start + to - at;
    let pick = |k: Kind, ti: usize, s: Time, _: Id| tracks.contains(&(k, ti)) && s >= at;
    let room = if cut(block_start) && cut(block_end) { room } else { paced(p, room, pick) };
    shift_events(p, room, pick);
    // Put them back.
    for (ti, mut e) in video {
        e.start = e.start - block_start + to;
        p.video_tracks[ti].add(e);
    }
    for (ti, mut e) in audio {
        e.start = e.start - block_start + to;
        p.audio_tracks[ti].add(e);
    }
    Some(at)
}

/// Split trim tool: splits `id` (and its group) at `at`, then removes what lies between `at` and
/// `to`, on whichever side `to` is (up to the whole part on that side). When rippling, what
/// follows closes the gap. `to == at`: a plain split.
pub fn split_trim(p: &mut Project, id: Id, at: Time, to: Time, min_len: Time, mode: Ripple) {
    let (Some(loc), Some((s, e, _))) = (locate(p, id), span(p, id)) else { return };
    if at <= s || at >= e {
        return;
    }
    let right = split(p, id, at).into_iter().find(|r| locate(p, *r).is_some_and(|l| l.kind == loc.kind && l.track == loc.track));
    if to > at {
        let Some(r) = right else { return };
        if to > e - min_len {
            let gone = with_group(p, r);
            delete_ripple(p, &gone, mode);
        } else {
            trim_start_ripple(p, r, to, min_len, mode);
        }
    } else if to < at {
        if to < s + min_len {
            let gone = with_group(p, id);
            delete_ripple(p, &gone, mode);
        } else {
            trim_end_ripple(p, id, to, min_len, false, mode);
        }
    }
}

/// Envelope tool: the keys `indices` of `env` move together, by `dt` and through `value`; each
/// stays between the keys that do not move (at least `frame` apart), and a first key at 0 stays at
/// 0 (only its value changes). Every key moves by the same time, so the selection keeps its
/// shape. Returns that time.
pub fn move_keys<T: rveg_core::Lerp>(env: &mut Envelope<T>, indices: &[usize], dt: Time, value: impl Fn(T) -> T, frame: Time) -> Time {
    let keys = env.keys();
    let selected = |i: usize| indices.contains(&i);
    let moves = |i: usize| selected(i) && !(i == 0 && keys[0].time == Time::ZERO);
    let (mut lo, mut hi) = (Time(i64::MIN), Time(i64::MAX));
    for i in (0..keys.len()).filter(|i| moves(*i)) {
        lo = lo.max(match (0..i).rev().find(|j| !moves(*j)) {
            Some(j) => keys[j].time + frame - keys[i].time,
            None => Time::ZERO - keys[i].time,
        });
        if let Some(j) = (i + 1..keys.len()).find(|j| !moves(*j)) {
            hi = hi.min(keys[j].time - frame - keys[i].time);
        }
    }
    let dt = dt.max(lo.min(Time::ZERO)).min(hi.max(Time::ZERO));
    let moved: Vec<Keyframe<T>> = keys
        .iter()
        .enumerate()
        .map(|(i, k)| Keyframe { time: if moves(i) { k.time + dt } else { k.time }, value: if selected(i) { value(k.value.clone()) } else { k.value.clone() }, ..k.clone() })
        .collect();
    *env = Envelope::from_keys(moved);
    dt
}

/// Removes the keys `indices` of `env`; the envelope keeps at least one (the first one left).
pub fn remove_keys<T: rveg_core::Lerp>(env: &mut Envelope<T>, indices: &[usize]) {
    let mut sorted = indices.to_vec();
    sorted.sort_unstable();
    sorted.dedup();
    for i in sorted.into_iter().rev() {
        env.remove(i);
    }
}

/// The sounds among `ids` that are there without their picture: the others go with it.
fn sounds_alone(p: &Project, ids: &[Id]) -> Vec<Id> {
    ids.iter().copied().filter(|id| audio_event(p, *id).is_some_and(|e| linked_picture(p, e).is_none_or(|v| !ids.contains(&v)))).collect()
}

/// Whether all the clips `ids` are off; a picture speaks for its sounds.
pub fn are_off(p: &Project, ids: &[Id]) -> bool {
    let pictures = ids.iter().filter_map(|id| video_event(p, *id)).map(|e| e.off);
    let sounds = sounds_alone(p, ids);
    let mut all = pictures.chain(sounds.iter().filter_map(|id| audio_event(p, *id)).map(|e| e.off)).peekable();
    all.peek().is_some() && all.all(|off| off)
}

/// Turns the clips `ids` off, or on again: they keep their place and all their settings. The sounds of
/// a picture go with it, and one that was off already is still off when it comes back.
pub fn turn(p: &mut Project, ids: &[Id], off: bool) {
    let alone = sounds_alone(p, ids);
    // Once each, even the sound of several pictures; `true`: one of them was not so yet.
    let mut linked: HashMap<Id, bool> = HashMap::new();
    for id in ids {
        let Some(e) = video_event_mut(p, *id) else { continue };
        let changed = std::mem::replace(&mut e.off, off) != off;
        for sound in linked_sounds(p, *id) {
            *linked.entry(sound).or_default() |= changed;
        }
    }
    for (id, changed) in linked {
        let e = audio_event_mut(p, id).expect("a sound of the picture");
        (e.off, e.stays_off) = match (off, changed) {
            (true, true) => (true, e.off),
            (true, false) => (true, e.off && e.stays_off),
            (false, true) => (e.stays_off, false),
            (false, false) => continue,
        };
    }
    for id in alone {
        let e = audio_event(p, id).expect("a sound");
        let without_picture = linked_picture(p, e).and_then(|v| video_event(p, v)).is_some_and(|v| v.off);
        let e = audio_event_mut(p, id).expect("a sound");
        (e.off, e.stays_off) = (off, off && without_picture);
    }
}

/// How many clips are off, a picture and its sound being one.
pub fn how_many_off(p: &Project) -> usize {
    let pictures: Vec<&VideoEvent> = p.video_tracks.iter().flat_map(|t| &t.events).filter(|e| e.off).collect();
    let groups: HashSet<Id> = pictures.iter().filter_map(|e| e.group).collect();
    pictures.len() + p.audio_tracks.iter().flat_map(|t| &t.events).filter(|e| e.off && e.group.is_none_or(|g| !groups.contains(&g))).count()
}

pub fn delete(p: &mut Project, ids: &[Id]) {
    let ids: HashSet<Id> = ids.iter().copied().collect();
    for t in &mut p.video_tracks {
        t.events.retain(|e| !ids.contains(&e.id));
    }
    for t in &mut p.audio_tracks {
        t.events.retain(|e| !ids.contains(&e.id));
    }
}

/// Place a media takes once dropped on the timeline (ghost of a drag, drop).
#[derive(Clone, Debug, PartialEq)]
pub struct Footprint {
        /// A video event (images, and any media without sound).
    pub video: bool,
    /// An audio event for each of these.
    pub sounds: Vec<Stream>,
    pub length: Time,
}

/// What [`place_media`] will place for `media`.
pub fn footprint(rt: &Runtime, media: Id) -> Footprint {
    let sounds = streams::of_media(rt, media);
    // A timeline with nothing on it yet: room to see it.
    let length = rt.duration(media).filter(|_| rt.nested(media).is_none_or(|n| n.project().duration() > Time::ZERO));
    Footprint { video: rt.has_video(media) || sounds.is_empty(), sounds, length: length.unwrap_or(DEFAULT_STILL_LENGTH) }
}

/// Places a media on the timeline at `at`: a video event and an audio event for each of its
/// sounds, grouped. Creates the missing tracks. Returns the identifiers created.
pub fn place_media(p: &mut Project, rt: &Runtime, media: Id, at: Time, video_track: usize, audio_track: usize) -> Vec<Id> {
    place_events(p, rt, media, Time::ZERO, &footprint(rt, media), at, (video_track, audio_track), Ripple::Off)
}

/// The clips of a media that starts at `offset`, taking the room `footprint`: see [`place_media`]
/// and [`crate::pieces::insert`].
#[allow(clippy::too_many_arguments)]
pub(crate) fn place_events(p: &mut Project, rt: &Runtime, media: Id, offset: Time, footprint: &Footprint, at: Time, (video_track, audio_track): (usize, usize), ripple: Ripple) -> Vec<Id> {
    if p.media_item(media).is_none() || !p.can_place(media) {
        // Removed from the project while it was carried; or a timeline that would show itself.
        return Vec::new();
    }
    let Footprint { video, sounds, length } = footprint;
    let group = (usize::from(*video) + sounds.len() > 1).then(|| p.new_id());
    let tracks = streams::tracks_of(p, rt, footprint, at, audio_track, ripple.is_on());
    let mut created = Vec::new();
    if *video {
        while p.video_tracks.len() <= video_track {
            let n = p.video_tracks.len() + 1;
            p.add_video_track(&tr!("Video {n}", n = n));
        }
        let id = p.new_id();
        let mut e = VideoEvent::new(id, media, at, *length);
        (e.group, e.take_offset) = (group, offset);
        // Past its end, a timeline shows nothing: it may still get longer.
        e.loop_media = !p.is_timeline(media);
        p.video_tracks[video_track].add(e);
        created.push(id);
    }
    for (sound, track) in sounds.iter().zip(tracks) {
        let id = p.new_id();
        let mut e = AudioEvent::new(id, media, at, *length);
        (e.group, e.take_offset, e.stream) = (group, offset, sound.index);
        streams::ready_track(p, track, sound).add(e);
        created.push(id);
    }
    insert_ripple(p, &created, at, ripple);
    created
}

/// Adds a key to an envelope, keeping the current value at that time.
pub fn add_key_keeping_value<T: rveg_core::Lerp>(env: &mut Envelope<T>, t: Time) {
    env.place(t, env.value_at(t));
}

/// The keyframe button of a setting: a key at `t` that changes nothing. Even the only one is a
/// keyframe: a change made elsewhere will add another.
pub fn animate<T: rveg_core::Lerp>(env: &mut Envelope<T>, t: Time) {
    let first = &env.keys()[0];
    if !env.is_animated() && first.time < Time::ZERO {
        // The fixed value of a clip whose start was trimmed: its animation starts with the clip.
        *env = Envelope::constant(first.value.clone()).key(Time::ZERO, first.value.clone(), first.curve);
    }
    add_key_keeping_value(env, t);
    *env = env.clone().animated();
}

// ---- Ripple editing ----------------------------------------------------------------------

/// Ripple editing (Vegas's "Auto Ripple", Ctrl+L): what follows an edit shifts with
/// it, leaving no gap and not overlapping what comes after.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub enum Ripple {
    #[default]
    Off,
        /// The tracks of the affected events (and of their groups).
    Tracks,
        /// All tracks, and the markers.
    All,
}

impl Ripple {
    pub fn is_on(self) -> bool {
        self != Ripple::Off
    }

    pub fn label(self) -> &'static str {
        match self {
            Ripple::Off => trc("ripple editing", "Off"),
            Ripple::Tracks => tr!("Affected tracks"),
            Ripple::All => tr!("All tracks and markers"),
        }
    }
}

/// Tracks (type, number) of the events `ids`, without duplicates.
fn tracks_of(p: &Project, ids: &[Id]) -> Vec<(Kind, usize)> {
    let mut v: Vec<(Kind, usize)> = ids.iter().filter_map(|id| locate(p, *id)).map(|l| (l.kind, l.track)).collect();
    v.dedup();
    v.sort_by_key(|(k, t)| (*k == Kind::Audio, *t));
    v.dedup();
    v
}

fn in_scope(mode: Ripple, tracks: &[(Kind, usize)], kind: Kind, track: usize) -> bool {
    mode == Ripple::All || tracks.contains(&(kind, track))
}

/// Shifts by `dt` the events that `pick(type, track, start, id)` selects.
fn shift_events(p: &mut Project, dt: Time, mut pick: impl FnMut(Kind, usize, Time, Id) -> bool) {
    for (ti, t) in p.video_tracks.iter_mut().enumerate() {
        for e in t.events.iter_mut().filter(|e| pick(Kind::Video, ti, e.start, e.id)).collect::<Vec<_>>() {
            e.start += dt;
        }
    }
    for (ti, t) in p.audio_tracks.iter_mut().enumerate() {
        for e in t.events.iter_mut().filter(|e| pick(Kind::Audio, ti, e.start, e.id)).collect::<Vec<_>>() {
            e.start += dt;
        }
    }
    resort(p);
}

/// The shift `dt` of what `pick` selects, asked for by a sound alone: in whole frames if there are
/// pictures there, never less room than asked for.
fn paced(p: &Project, dt: Time, mut pick: impl FnMut(Kind, usize, Time, Id) -> bool) -> Time {
    let pictures = p.video_tracks.iter().enumerate().any(|(ti, t)| t.events.iter().any(|e| pick(Kind::Video, ti, e.start, e.id)));
    if pictures { up(p.settings.frame_rate, dt) } else { dt }
}

/// Smallest start among the events that `pick` selects.
fn earliest(p: &Project, mut pick: impl FnMut(Kind, usize, Time, Id) -> bool) -> Option<Time> {
    let v = p.video_tracks.iter().enumerate().flat_map(|(ti, t)| t.events.iter().map(move |e| (Kind::Video, ti, e.start, e.id)));
    let a = p.audio_tracks.iter().enumerate().flat_map(|(ti, t)| t.events.iter().map(move |e| (Kind::Audio, ti, e.start, e.id)));
    v.chain(a).filter(|(k, t, s, id)| pick(*k, *t, *s, *id)).map(|(_, _, s, _)| s).min()
}

/// Points of a track envelope at or after `at` shift by `dt`. When closing a gap
/// (`close`, `dt` < 0), those in the removed part `[at + dt, at)` disappear.
fn ripple_envelope<T: rveg_core::Lerp>(env: &mut Envelope<T>, at: Time, dt: Time, close: bool) {
    if dt == Time::ZERO || env.is_constant() {
        return;
    }
    let gone = at + dt;
    let keys: Vec<Keyframe<T>> = env
        .keys()
        .iter()
        .filter(|k| !(close && dt < Time::ZERO && k.time >= gone && k.time < at))
        .cloned()
        .map(|mut k| {
            if k.time >= at {
                k.time = (k.time + dt).max(Time::ZERO);
            }
            k
        })
        .collect();
    if !keys.is_empty() {
        *env = Envelope::from_keys(keys);
    }
}

/// Envelopes of the affected tracks and, in "all" mode, of the buses, and markers: whatever is at or after `at`
/// shifts by `dt`.
fn shift_lanes(p: &mut Project, mode: Ripple, tracks: &[(Kind, usize)], at: Time, dt: Time, close: bool) {
    for (ti, t) in p.video_tracks.iter_mut().enumerate() {
        if in_scope(mode, tracks, Kind::Video, ti) {
            ripple_envelope(&mut t.opacity, at, dt, close);
        }
    }
    for (ti, t) in p.audio_tracks.iter_mut().enumerate() {
        if in_scope(mode, tracks, Kind::Audio, ti) {
            ripple_envelope(&mut t.volume_db, at, dt, close);
            ripple_envelope(&mut t.pan, at, dt, close);
            ripple_envelope(&mut t.around.depth, at, dt, close);
            t.sends.iter_mut().for_each(|s| ripple_envelope(&mut s.level_db, at, dt, close));
        }
    }
    if mode == Ripple::All {
        for b in &mut p.buses {
            [&mut b.volume_db, &mut b.pan, &mut b.around.depth].into_iter().chain(b.sends.iter_mut().map(|s| &mut s.level_db)).for_each(|e| ripple_envelope(e, at, dt, close));
        }
        ripple_envelope(&mut p.master_volume_db, at, dt, close);
        for m in &mut p.markers {
            // In the removed part, it stays at the cut point; what lasts beyond is shorter, or longer, by that much.
            m.go(|t| if t >= at { (t + dt).max(Time::ZERO) } else if close && dt < Time::ZERO && t >= at + dt { at + dt } else { t });
        }
        p.markers.sort_by_key(|m| m.time);
    }
}

/// The time from `a` to `b` is gone: the envelopes of all the tracks and the markers follow.
pub(crate) fn close_lanes(p: &mut Project, a: Time, b: Time) {
    shift_lanes(p, Ripple::All, &[], b, a - b, true);
}

/// What follows a modified event (`group`, which started at `start` and ended at `end`)
/// shifts by `dt`: on its tracks, everything that starts after its start; elsewhere ("all"
/// mode), what starts at its end or after. Nothing goes before 0.
fn follow(p: &mut Project, mode: Ripple, group: &[Id], start: Time, end: Time, dt: Time) {
    if !mode.is_on() || dt == Time::ZERO {
        return;
    }
    let tracks = tracks_of(p, group);
    let pick = |k: Kind, t: usize, s: Time, id: Id| !group.contains(&id) && if tracks.contains(&(k, t)) { s > start } else { mode == Ripple::All && s >= end };
    let room = earliest(p, pick).map_or(dt, |first| dt.max(Time::ZERO - first));
    let dt = if room != dt || picture_among(p, group).is_none() { paced(p, room, pick) } else { dt };
    shift_events(p, dt, pick);
    shift_lanes(p, mode, &tracks, end, dt, true);
}

/// Deletes `ids`; when rippling, what follows moves back to close the time they occupied, without
/// pulling anything before the start of the gap (nor overlapping what already starts there).
pub fn delete_ripple(p: &mut Project, ids: &[Id], mode: Ripple) {
    let spans: Vec<(Kind, usize, Time, Time)> = ids
        .iter()
        .filter_map(|id| {
            let l = locate(p, *id)?;
            let (s, e, _) = span(p, *id)?;
            Some((l.kind, l.track, s, e))
        })
        .collect();
    let tracks = tracks_of(p, ids);
    delete(p, ids);
    close_gaps(p, &spans, &tracks, mode, true);
}

/// Closes the time that `spans` (type, track, start, end) occupied on `tracks` (each separately,
/// or all together in "all" mode), without pulling anything before the start of a gap; `lanes`:
/// the track envelopes (and markers) follow.
fn close_gaps(p: &mut Project, spans: &[(Kind, usize, Time, Time)], tracks: &[(Kind, usize)], mode: Ripple, lanes: bool) {
    if !mode.is_on() {
        return;
    }
    // Each track separately ("tracks" mode), or all together.
    let scopes: Vec<Vec<(Kind, usize)>> = if mode == Ripple::All { vec![tracks.to_vec()] } else { tracks.iter().map(|t| vec![*t]).collect() };
    for scope in scopes {
        let mut ranges: Vec<(Time, Time)> = spans.iter().filter(|s| mode == Ripple::All || scope.contains(&(s.0, s.1))).map(|s| (s.2, s.3)).collect();
        ranges.sort();
        let mut merged: Vec<(Time, Time)> = Vec::new();
        for (a, b) in ranges {
            match merged.last_mut() {
                Some(last) if a <= last.1 => last.1 = last.1.max(b),
                _ => merged.push((a, b)),
            }
        }
        // Right to left: gaps on the left aren't shifted by those on the right.
        for (a, b) in merged.into_iter().rev() {
            let pick = |k: Kind, t: usize, s: Time, _: Id| in_scope(mode, &scope, k, t) && s >= a;
            let shift = earliest(p, pick).map_or(b - a, |first| (b - a).min(first - a));
            // Between two edges of pictures, exactly that; otherwise the pictures stay on frames.
            let seen = |t: Time| spans.iter().any(|s| s.0 == Kind::Video && (s.2 == t || s.3 == t)) || p.video_tracks.iter().flat_map(|v| &v.events).any(|e| e.start == t);
            let shift = if seen(a) && seen(a + shift) { shift } else { Time::ZERO - paced(p, Time::ZERO - shift, pick) };
            if shift <= Time::ZERO {
                continue;
            }
            shift_events(p, Time::ZERO - shift, pick);
            if lanes {
                shift_lanes(p, mode, &scope, a + shift, Time::ZERO - shift, true);
            }
        }
    }
}

/// Insertion while rippling: `created` was just placed starting at `at`; what started at
/// `at` or after on the affected tracks moves back until after its end, and what overlapped `at`
/// is cut in two.
pub fn insert_ripple(p: &mut Project, created: &[Id], at: Time, mode: Ripple) {
    let Some(len) = created.iter().filter_map(|id| span(p, *id)).map(|(_, e, _)| e - at).max() else { return };
    let tracks = tracks_of(p, created);
    make_room(p, &tracks, created, &[], at, len, mode);
}

/// Room for `len` right after the events `ids`, which end at `at`: what follows on the affected
/// tracks moves back. An event that overlaps the end of one of them (a crossfade) moves too, and
/// overlaps as much what comes there; elsewhere, what overlaps `at` is cut in two.
pub fn room_after(p: &mut Project, ids: &[Id], at: Time, len: Time, mode: Ripple) {
    let tracks = tracks_of(p, ids);
    let mut next = Vec::new();
    for &(kind, track) in &tracks {
        let on: Vec<(Id, Time, Time)> = match kind {
            Kind::Video => p.video_tracks[track].events.iter().map(|e| (e.id, e.start, e.end())).collect(),
            Kind::Audio => p.audio_tracks[track].events.iter().map(|e| (e.id, e.start, e.end())).collect(),
        };
        let last = on.iter().filter(|e| ids.contains(&e.0)).map(|e| e.1).max();
        next.extend(on.iter().filter(|e| !ids.contains(&e.0) && Some(e.1) > last && e.1 < at && e.2 > at).map(|e| e.0));
    }
    make_room(p, &tracks, ids, &next, at, len, mode);
}

/// Moves by `len` what starts at `at` or after, and `also`, but not `keep`; cuts the rest there. When
/// `at` or what goes there is between two frames, the pictures and their sounds are cut on the frame
/// before, and move by whole frames.
fn make_room(p: &mut Project, tracks: &[(Kind, usize)], keep: &[Id], also: &[Id], at: Time, len: Time, mode: Ripple) {
    if !mode.is_on() {
        return;
    }
    let rate = p.settings.frame_rate;
    let edge = |t: Time, of: &dyn Fn(Id) -> bool| p.video_tracks.iter().flat_map(|v| &v.events).any(|e| of(e.id) && (e.start == t || e.end() == t));
    let whole = edge(at, &|id| keep.contains(&id)) && edge(at + len, &|id| keep.contains(&id));
    let seen = if whole || edge(at, &|_| true) { at } else { rate.time_of_frame(rate.frame_at(at)) };
    let straddling: Vec<Id> = p
        .video_tracks
        .iter()
        .enumerate()
        .flat_map(|(ti, t)| t.events.iter().map(move |e| (Kind::Video, ti, e.start, e.end(), e.id)))
        .chain(p.audio_tracks.iter().enumerate().flat_map(|(ti, t)| t.events.iter().map(move |e| (Kind::Audio, ti, e.start, e.end(), e.id))))
        .filter(|(k, t, s, e, id)| in_scope(mode, tracks, *k, *t) && *s < at && *e > seen && !keep.contains(id) && !also.contains(id))
        .map(|(.., id)| id)
        .collect();
    for id in straddling {
        // A group member may have been cut along with the previous one.
        let at = if picture_among(p, &[id]).is_some() { seen } else { at };
        if span(p, id).is_some_and(|(s, e, _)| s < at && e > at) {
            split(p, id, at);
        }
    }
    let groups: HashSet<Id> = p.video_tracks.iter().flat_map(|t| &t.events).filter_map(|e| e.group).collect();
    let with_picture: HashSet<Id> = p.audio_tracks.iter().flat_map(|t| &t.events).filter(|e| e.group.is_some_and(|g| groups.contains(&g))).map(|e| e.id).collect();
    let pick = |k: Kind, t: usize, s: Time, id: Id| {
        let from = if k == Kind::Video || with_picture.contains(&id) { seen } else { at };
        in_scope(mode, tracks, k, t) && (s >= from || also.contains(&id)) && !keep.contains(&id)
    };
    let len = if whole { len } else { paced(p, len + at - seen, pick) };
    shift_events(p, len, pick);
    shift_lanes(p, mode, tracks, at, len, false);
}

/// Trimming the end (or rate change, `stretch`); when rippling, what follows tracks the end.
pub fn trim_end_ripple(p: &mut Project, id: Id, new_end: Time, min_len: Time, stretch: bool, mode: Ripple) {
    let group = with_group(p, id);
    // By a sound grouped with a picture, what follows goes with the picture.
    let held = picture_among(p, &[id]).unwrap_or(id);
    let Some((s0, e0, _)) = span(p, held) else { return };
    if stretch {
        stretch_end(p, id, new_end, min_len);
    } else {
        trim_end(p, id, new_end, min_len);
    }
    let Some((_, e1, _)) = span(p, held) else { return };
    follow(p, mode, &group, s0, e0, e1 - e0);
}

/// Trimming the start; when rippling, the event stays in place (its content starts earlier
/// or later) and what follows shifts by the same amount.
pub fn trim_start_ripple(p: &mut Project, id: Id, new_start: Time, min_len: Time, mode: Ripple) {
    let group = with_group(p, id);
    // By a sound grouped with a picture, the picture stays in place.
    let held = picture_among(p, &[id]).unwrap_or(id);
    let Some((s0, e0, _)) = span(p, held) else { return };
    trim_start(p, id, new_start, min_len);
    if !mode.is_on() {
        return;
    }
    let Some((s1, _, _)) = span(p, held) else { return };
    if s1 == s0 {
        return;
    }
    move_by(p, &[id], s0 - s1);
    follow(p, mode, &group, s0, e0, s0 - s1);
}

/// What the events `ids` hold before `t` (`before`), or after it, goes; when rippling, what follows
/// closes the gap. A group counts once. When rippling, of two events that overlap at `t` on a track,
/// only the one with the nearest edge is cut; and when all the tracks ripple, several events lose
/// the same time, up to the nearest of their edges: what was together stays together.
///
/// Returns the instant where the picture of `t` is now, or `None` if no event is under `t`.
pub fn cut_away(p: &mut Project, ids: &[Id], t: Time, before: bool, min_len: Time, mode: Ripple) -> Option<Time> {
    let edge_of = |p: &Project, id: Id| span(p, id).filter(|(s, e, _)| *s < t && t < *e).map(|(s, e, _)| if before { s } else { e });
    let nearer = |a: Time, b: Time| if before { a > b } else { a < b };
    // The events to cut: the first of each group, with where it is and its edge.
    let mut cut: Vec<(Id, Kind, usize, Time)> = Vec::new();
    for id in ids {
        let (Some(edge), Some(l)) = (edge_of(p, *id), locate(p, *id)) else { continue };
        if cut.iter().any(|c| with_group(p, c.0).contains(id)) {
            continue;
        }
        match cut.iter_mut().find(|c| mode.is_on() && (c.1, c.2) == (l.kind, l.track)) {
            Some(c) if nearer(edge, c.3) => *c = (*id, l.kind, l.track, edge),
            Some(_) => {}
            None => cut.push((*id, l.kind, l.track, edge)),
        }
    }
    let edge = cut.iter().map(|c| c.3).reduce(|a, b| if nearer(a, b) { a } else { b })?;
    let mut landed = edge;
    if mode != Ripple::All || cut.len() == 1 {
        for (id, ..) in &cut {
            if before {
                trim_start_ripple(p, *id, t, min_len, mode);
            } else {
                trim_end_ripple(p, *id, t, min_len, false, mode);
            }
        }
    } else {
        // The pictures lose whole frames, even if the nearest edge is that of a sound.
        let cut_ids: Vec<Id> = cut.iter().map(|c| c.0).collect();
        let nearest = edge;
        let edge = match picture_among(p, &cut_ids) {
            Some(_) if before => up(p.settings.frame_rate, edge).min(t),
            Some(_) => t + short_of(p.settings.frame_rate, t, edge - t),
            None => edge,
        };
        let (a, b) = (edge.min(t), edge.max(t));
        for (id, _, _, own) in &cut {
            if *own != nearest && a == b {
                continue;
            }
            if *own != nearest {
                // It goes on beyond the nearest edge: only what the others lose goes.
                let gone: Vec<Id> = split_all(p, *id, &[a, b]).into_iter().filter(|n| span(p, *n).is_some_and(|(s, ..)| s == a)).collect();
                delete(p, &gone);
            } else if before {
                trim_start(p, *id, t, min_len);
            } else {
                trim_end(p, *id, t, min_len);
            }
        }
        let tracks: Vec<(Kind, usize)> = cut.iter().map(|c| (c.1, c.2)).collect();
        let spans: Vec<(Kind, usize, Time, Time)> = tracks.iter().map(|(k, i)| (*k, *i, a, b)).collect();
        close_gaps(p, &spans, &tracks, mode, true);
        landed = edge;
    }
    Some(if before && mode.is_on() { landed } else { t })
}

/// Move; when rippling, what follows the moved events on their tracks (or everywhere)
/// goes with them.
pub fn move_ripple(p: &mut Project, ids: &[Id], dt: Time, mode: Ripple) {
    if !mode.is_on() {
        move_by(p, ids, dt);
        return;
    }
    let all = with_groups(p, ids);
    let first = |p: &Project| earliest(p, |_, _, _, id| all.contains(&id));
    let Some(s0) = first(p) else { return };
    move_by(p, ids, dt);
    let Some(s1) = first(p) else { return };
    let dt = s1 - s0;
    if dt == Time::ZERO {
        return;
    }
    let tracks = tracks_of(p, &all.iter().copied().collect::<Vec<_>>());
    let pick = |k: Kind, t: usize, s: Time, id: Id| !all.contains(&id) && in_scope(mode, &tracks, k, t) && s >= s0;
    let room = earliest(p, pick).map_or(dt, |first| dt.max(Time::ZERO - first));
    let dt = if room != dt || picture_among(p, ids).is_none() { paced(p, room, pick) } else { dt };
    shift_events(p, dt, pick);
    shift_lanes(p, mode, &tracks, s0, dt, false);
}

/// Two video events of a track that touch: `outgoing` ends where `incoming` starts.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct Cut {
    pub outgoing: Id,
    pub incoming: Id,
    pub at: Time,
}

/// The cut of video track `track` nearest to `t`, at most `tolerance` away.
pub fn video_cut_near(p: &Project, track: usize, t: Time, tolerance: Time) -> Option<Cut> {
    let events = &p.video_tracks.get(track)?.events;
    events
        .iter()
        .zip(events.iter().skip(1))
        .filter(|(e, n)| e.end() == n.start)
        .map(|(e, n)| Cut { outgoing: e.id, incoming: n.id, at: n.start })
        .filter(|c| (c.at - t).0.abs() <= tolerance.0)
        .min_by_key(|c| (c.at - t).0.abs())
}

/// Whether event-local time `local` of `e` still falls inside its media (`duration` in seconds,
/// `None`: unlimited, as for a still image or a generator).
fn inside_media(e: &VideoEvent, local: Time, duration: Option<f64>) -> bool {
    let s = e.source_seconds(local);
    s >= -1e-6 && duration.is_none_or(|d| s <= d + 1e-6)
}

/// How far (up to `max`) the event can be stretched, before its start (`before`) or after its
/// end, while showing its own media (no loop, no frozen frame): as far as asked for a photo.
pub(crate) fn media_reach(rt: &Runtime, e: &VideoEvent, before: bool, max: Time) -> Time {
    if rt.is_still(e.media) {
        return max;
    }
    let duration = rt.duration(e.media).map(|d| d.seconds());
    let at = |x: Time| if before { Time::ZERO - x } else { e.length + x };
    if inside_media(e, at(max), duration) {
        return max;
    }
    let (mut lo, mut hi) = (0i64, max.0);
    while hi - lo > 1 {
        let mid = lo + (hi - lo) / 2;
        if inside_media(e, at(Time(mid)), duration) { lo = mid } else { hi = mid }
    }
    Time(lo)
}

/// The overlap that [`overlap_cut`] would create, `(start, end)`: `length` long if both media
/// allow it, centered on the cut, in whole frames; shorter (or shifted to one side) when one
/// clip has no media left past the cut. `None`: neither has any.
pub fn cut_overlap(p: &Project, rt: &Runtime, cut: &Cut, length: Time, frame: Time) -> Option<(Time, Time)> {
    let (e, n) = (video_event(p, cut.outgoing)?, video_event(p, cut.incoming)?);
    let frames = |t: Time| t.0.max(0) / frame.0.max(1);
    // Each clip gives at most half of its length: the overlap never swallows a whole clip.
    let total = frames(length);
    let head = frames(media_reach(rt, n, true, Time(e.length.0 / 2)));
    let tail = frames(media_reach(rt, e, false, Time(n.length.0 / 2)));
    let mut before = head.min(total / 2);
    let after = tail.min(total - before);
    before = head.min(total - after);
    (before + after > 0).then(|| (cut.at - Time(before * frame.0), cut.at + Time(after * frame.0)))
}

/// Turns a cut into an overlap (see [`cut_overlap`]): the outgoing clip goes on past the cut,
/// the incoming one starts before it; what they show at each instant does not move. Grouped
/// audio follows, and gets a crossfade. Returns the overlap, `None` if nothing changed.
pub fn overlap_cut(p: &mut Project, rt: &Runtime, cut: &Cut, length: Time, frame: Time) -> Option<(Time, Time)> {
    let (start, end) = cut_overlap(p, rt, cut, length, frame)?;
    trim_end(p, cut.outgoing, end, frame);
    trim_start(p, cut.incoming, start, frame);
    Some((start, end))
}

/// Gives the overlap of `outgoing` and `incoming` (two video events of one track) a new
/// `length`, around its middle: both clips go back to the middle (a cut), then overlap again
/// as with [`overlap_cut`], showing their own pictures; the rest of the timeline does not move.
/// Returns the new overlap; `None` if neither clip has pictures of its own there (nothing changes).
pub fn resize_overlap(p: &mut Project, rt: &Runtime, outgoing: Id, incoming: Id, length: Time, frame: Time) -> Option<(Time, Time)> {
    let (start, end) = (video_event(p, incoming)?.start, video_event(p, outgoing)?.end());
    if end <= start {
        return None;
    }
    // The middle, on the frame grid: the half that `cut_overlap` puts before the cut.
    let f = frame.0.max(1);
    let at = start + Time((end - start).0 / f / 2 * f);
    trim_end(p, outgoing, at, frame);
    trim_start(p, incoming, at, frame);
    let made = overlap_cut(p, rt, &Cut { outgoing, incoming, at }, length, frame);
    if made.is_none() {
        trim_end(p, outgoing, end, frame);
        trim_start(p, incoming, start, frame);
    }
    made
}

/// Where a transition goes on a video track.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum EditPoint {
    /// Two events that overlap: the incoming one carries the transition.
    Overlap { outgoing: Id, incoming: Id },
    /// Two events that touch: the cut becomes an overlap.
    Cut(Cut),
    /// The start of an event with nothing before it on its track: a transition from nothing (the
    /// tracks below, or black), played by its fade-in.
    Head(Id),
    /// The end of an event with nothing after it: a transition to nothing, by its fade-out.
    Tail(Id),
}

/// The two ends of video event `id` as edit points: the event before it on its track if it
/// touches or overlaps it (otherwise its free head), and the same after it.
fn ends(p: &Project, id: Id) -> Option<[EditPoint; 2]> {
    let loc = locate(p, id).filter(|l| l.kind == Kind::Video)?;
    let events = &p.video_tracks[loc.track].events;
    let e = &events[loc.index];
    let before = match events[..loc.index].iter().rev().find(|o| o.end() >= e.start) {
        Some(o) if o.end() == e.start => EditPoint::Cut(Cut { outgoing: o.id, incoming: e.id, at: e.start }),
        Some(o) => EditPoint::Overlap { outgoing: o.id, incoming: e.id },
        None => EditPoint::Head(e.id),
    };
    let after = match events[loc.index + 1..].iter().find(|n| n.start <= e.end()) {
        Some(n) if n.start == e.end() => EditPoint::Cut(Cut { outgoing: e.id, incoming: n.id, at: n.start }),
        Some(n) => EditPoint::Overlap { outgoing: e.id, incoming: n.id },
        None => EditPoint::Tail(e.id),
    };
    Some([before, after])
}

/// The edit points at both ends of the video events `ids` (the others are ignored), each once, in
/// order: what a transition applied to a selection of clips goes on.
pub fn edit_points(p: &Project, ids: &[Id]) -> Vec<EditPoint> {
    let mut out = Vec::new();
    for point in ids.iter().filter_map(|id| ends(p, *id)).flatten() {
        if !out.contains(&point) {
            out.push(point);
        }
    }
    out
}

/// The cuts and overlaps of video track `track`, in order (not the free ends of its clips).
pub fn track_cuts(p: &Project, track: usize) -> Vec<EditPoint> {
    let Some(t) = p.video_tracks.get(track) else { return Vec::new() };
    t.events
        .iter()
        .zip(t.events.iter().skip(1))
        .filter_map(|(e, n)| match n.start {
            s if s == e.end() => Some(EditPoint::Cut(Cut { outgoing: e.id, incoming: n.id, at: s })),
            s if s < e.end() => Some(EditPoint::Overlap { outgoing: e.id, incoming: n.id }),
            _ => None,
        })
        .collect()
}

/// The start or end of video event `id` as an edit point, if nothing touches it there on its
/// track: [`EditPoint::Head`] or [`EditPoint::Tail`].
pub fn free_end(p: &Project, id: Id, head: bool) -> Option<EditPoint> {
    let point = ends(p, id)?[if head { 0 } else { 1 }];
    matches!(point, EditPoint::Head(_) | EditPoint::Tail(_)).then_some(point)
}

/// The span a transition put on `point` would cover (see [`put_transition`]), `None` if there is
/// no room for one.
pub fn transition_span(p: &Project, rt: &Runtime, point: EditPoint, length: Time, frame: Time) -> Option<(Time, Time)> {
    match point {
        EditPoint::Overlap { outgoing, incoming } => {
            let (e, n) = (video_event(p, outgoing)?, video_event(p, incoming)?);
            Some((n.start, e.end().min(n.end())))
        }
        EditPoint::Cut(cut) => cut_overlap(p, rt, &cut, length, frame),
        EditPoint::Head(id) | EditPoint::Tail(id) => {
            let head = matches!(point, EditPoint::Head(_));
            let e = video_event(p, id)?;
            let fade = if head { e.fade_in } else { e.fade_out };
            let f = frame.0.max(1);
            let len = if fade.is_none() { Time(length.0.min(e.length.0 / 2) / f * f) } else { fade.length };
            (len > Time::ZERO).then(|| if head { (e.start, e.start + len) } else { (e.end() - len, e.end()) })
        }
    }
}

/// Puts `transition` on `point` (`None`: a crossfade, or a plain fade on a free end), making room
/// for it: a cut becomes an overlap of about `length` ([`overlap_cut`]); a free end without a fade
/// gets one of `length`, at most half the event, in whole frames. Returns the span of the
/// transition, `None` if there is no room for one (nothing changes then).
pub fn put_transition(p: &mut Project, rt: &Runtime, point: EditPoint, transition: Option<PluginRef>, length: Time, frame: Time) -> Option<(Time, Time)> {
    let span = transition_span(p, rt, point, length, frame)?;
    match point {
        EditPoint::Overlap { incoming, .. } => video_event_mut(p, incoming)?.transition = transition,
        EditPoint::Cut(cut) => {
            overlap_cut(p, rt, &cut, length, frame)?;
            video_event_mut(p, cut.incoming)?.transition = transition;
        }
        EditPoint::Head(id) | EditPoint::Tail(id) => {
            let head = matches!(point, EditPoint::Head(_));
            let e = video_event_mut(p, id)?;
            let fade = if head { &mut e.fade_in } else { &mut e.fade_out };
            if fade.is_none() {
                *fade = Fade::new(span.1 - span.0, Fade::default_curve(false, head));
            }
            *e.fade_transition_mut(head) = transition;
        }
    }
    Some(span)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::model::*;
    use crate::render_video::{Quality, render_at};
    use rveg_core::params::values;
    use rveg_core::{Curve, Keyframe};
    use rveg_video::{CropRect, PanCrop};

    fn s(x: f64) -> Time {
        Time::from_seconds(x)
    }

    pub fn project() -> (Project, Runtime, Id, Id) {
        let mut p = Project::new(ProjectSettings { width: 64, height: 36, ..Default::default() });
        let clock = p.add_media("clock", MediaSource::VideoGenerator { generator: PluginRef::new("rveg.gen.clock", Default::default()), width: 64, height: 36 });
        let tone = p.add_media("beep", MediaSource::AudioGenerator { generator: PluginRef::new("rveg.gen.tone", values([("length", 8.0.into())])) });
        let rt = Runtime::for_project(&p);
        (p, rt, clock, tone)
    }

    /// Two halves of a clock clip that touch at 4 s, the second one starting 4 s into the media.
    fn cut_clock() -> (Project, Runtime, Cut) {
        let (mut p, rt, clock, _) = project();
        let first = place_media(&mut p, &rt, clock, s(0.0), 0, 0)[0];
        video_event_mut(&mut p, first).unwrap().length = s(8.0);
        let second = split(&mut p, first, s(4.0))[0];
        let cut = video_cut_near(&p, 0, s(4.1), s(0.2)).expect("cut");
        assert_eq!(cut, Cut { outgoing: first, incoming: second, at: s(4.0) });
        (p, rt, cut)
    }

    #[test]
    fn a_cut_becomes_a_centered_overlap_and_the_picture_stays_in_place() {
        let (mut p, rt, cut) = cut_clock();
        let frame = p.settings.frame_rate.frame_duration();
        let before: Vec<_> = [1.0, 3.2, 5.0].iter().map(|t| render_at(&p, &rt, s(*t), Quality::FULL)).collect();
        assert_eq!(video_cut_near(&p, 0, s(4.5), s(0.2)), None, "too far from the cut");
        let (start, end) = overlap_cut(&mut p, &rt, &cut, s(1.0), frame).expect("overlap");
        assert_eq!((start, end), (s(3.5), s(4.5)));
        let (e, n) = (video_event(&p, cut.outgoing).unwrap(), video_event(&p, cut.incoming).unwrap());
        assert_eq!((e.start, e.end()), (s(0.0), s(4.5)));
        assert_eq!((n.start, n.end()), (s(3.5), s(8.0)));
        assert!((n.take_offset.seconds() - 3.5).abs() < 1e-9, "the incoming clip shows the same instant");
        let after: Vec<_> = [1.0, 3.2, 5.0].iter().map(|t| render_at(&p, &rt, s(*t), Quality::FULL)).collect();
        assert_eq!(before, after, "outside the overlap, nothing moves");
        assert!(p.validate().is_ok());
    }

    #[test]
    fn a_cut_overlap_stays_inside_the_media() {
        let (mut p, rt, cut) = cut_clock();
        let frame = p.settings.frame_rate.frame_duration();
        // The incoming clip starts at the first frame of its media: everything goes after the cut.
        video_event_mut(&mut p, cut.incoming).unwrap().take_offset = Time::ZERO;
        assert_eq!(cut_overlap(&p, &rt, &cut, s(1.0), frame), Some((s(4.0), s(5.0))));
        // Twice as fast: one second of media is half a second before the clip; the rest of the
        // overlap goes after the cut.
        video_event_mut(&mut p, cut.incoming).unwrap().take_offset = s(1.0);
        video_event_mut(&mut p, cut.incoming).unwrap().playback_rate = 2.0;
        assert_eq!(cut_overlap(&p, &rt, &cut, s(2.0), frame), Some((s(3.5), s(5.5))));
    }

    #[test]
    fn an_overlap_changes_length_around_its_middle() {
        let (mut p, rt, cut) = cut_clock();
        let frame = p.settings.frame_rate.frame_duration();
        overlap_cut(&mut p, &rt, &cut, s(1.0), frame).unwrap();
        let outside: Vec<_> = [1.0, 6.5].iter().map(|t| render_at(&p, &rt, s(*t), Quality::FULL)).collect();
        let longer = resize_overlap(&mut p, &rt, cut.outgoing, cut.incoming, s(2.0), frame);
        assert_eq!(longer, Some((s(3.0), s(5.0))));
        assert_eq!(video_event(&p, cut.incoming).unwrap().start, s(3.0));
        assert_eq!(video_event(&p, cut.outgoing).unwrap().end(), s(5.0));
        let after: Vec<_> = [1.0, 6.5].iter().map(|t| render_at(&p, &rt, s(*t), Quality::FULL)).collect();
        assert_eq!(outside, after, "outside the overlap, nothing moves");
        // Back to one second: the same overlap as at first.
        assert_eq!(resize_overlap(&mut p, &rt, cut.outgoing, cut.incoming, s(1.0), frame), Some((s(3.5), s(4.5))));
        assert!((video_event(&p, cut.incoming).unwrap().take_offset.seconds() - 3.5).abs() < 1e-9);
        assert!(p.validate().is_ok());
    }

    #[test]
    fn a_cut_overlap_never_swallows_a_clip() {
        let (mut p, rt, cut) = cut_clock();
        let frame = p.settings.frame_rate.frame_duration();
        video_event_mut(&mut p, cut.incoming).unwrap().length = s(0.4);
        let (start, end) = cut_overlap(&p, &rt, &cut, s(1.0), frame).unwrap();
        assert_eq!(end - s(4.0), s(0.2), "half of the short incoming clip at most");
        assert_eq!(s(4.0) - start, s(0.8), "the rest before the cut");
    }

    #[test]
    fn split_preserves_the_picture_on_both_sides() {
        let (mut p, rt, clock, _) = project();
        let ids = place_media(&mut p, &rt, clock, s(1.0), 0, 0);
        let id = ids[0];
        {
            let e = video_event_mut(&mut p, id).unwrap();
            e.velocity = Some(Envelope::from_keys([Keyframe::at(0.0, 1.0, Curve::Smooth), Keyframe::at(3.0, 3.0, Curve::Linear)]));
            e.fx.push(PluginRef::new("rveg.invert", values([("amount", Envelope::ramp(s(0.0), 0.0, s(4.0), 1.0, Curve::Linear).into())])));
            // A masked effect whose window moves (keyframes) and is tracked.
            use rveg_core::window::{Motion, Window, WindowKind, WindowShape};
            let shape = |x| WindowShape { x, y: 0.0, width: 0.4, height: 0.4, angle: 0.0, soft: 0.1, ..WindowShape::default() };
            let window = Window {
                shape: Envelope::from_keys([Keyframe::new(s(0.0), shape(-0.4), Curve::Linear), Keyframe::new(s(4.0), shape(0.4), Curve::Linear)]),
                track: Some(Envelope::from_keys([Keyframe::new(s(0.0), Motion::IDENTITY, Curve::Linear), Keyframe::new(s(4.0), Motion { y: 0.2, ..Motion::IDENTITY }, Curve::Linear)])),
                ..Window::new(WindowKind::Ellipse)
            };
            e.fx.push(PluginRef { mask: vec![window], ..PluginRef::new("rveg.pixelate", values([("size", 6.0.into())])) });
            // An opacity that fades over the event.
            e.opacity = Envelope::ramp(s(0.0), 1.0, s(4.0), 0.3, Curve::Linear);
        }
        let before: Vec<_> = [1.5, 2.9, 3.3, 5.5].iter().map(|t| render_at(&p, &rt, s(*t), Quality::FULL)).collect();
        let right = split(&mut p, id, s(3.0));
        assert_eq!(right.len(), 1);
        assert_eq!(p.video_tracks[0].events.len(), 2);
        let after: Vec<_> = [1.5, 2.9, 3.3, 5.5].iter().map(|t| render_at(&p, &rt, s(*t), Quality::FULL)).collect();
        for (a, b) in before.iter().zip(&after) {
            let err = a.pixels().iter().zip(b.pixels()).fold(0.0f32, |m, (x, y)| m.max((x.r - y.r).abs()));
            assert!(err < 0.02, "a split must not change the picture ({err})");
        }
        assert!(p.validate().is_ok());
    }

    /// What the project shows and plays: some of its frames, all their prints, its sound.
    fn all_of(p: &Project) -> (Vec<rveg_video::Frame>, Vec<u64>, rveg_audio::AudioBuffer, i64) {
        let rt = Runtime::for_project(p);
        let q = Quality::preview(0.1);
        let frames = p.frame_count();
        (
            (0..12).map(|k| render_at(p, &rt, p.settings.frame_rate.time_of_frame(k * frames / 12 + 3), q)).collect(),
            crate::prints::frame_prints(p, &rt, q, 0, 1, frames as usize),
            crate::render_audio::render_audio(p, &rt, Time::ZERO, p.ends()),
            frames,
        )
    }

    #[test]
    fn a_sound_that_was_off_before_its_picture_is_still_off_after() {
        let mut p = Project::new(ProjectSettings::default());
        let media = p.add_media("Game.mp4", MediaSource::File { path: "Game.mp4".into() });
        let [picture, game, voice, group] = std::array::from_fn(|_| p.new_id());
        let second = Time::from_seconds(1.0);
        p.add_video_track("V").add(VideoEvent { group: Some(group), ..VideoEvent::new(picture, media, Time::ZERO, second) });
        for (id, stream) in [(game, 0), (voice, 1)] {
            p.add_audio_track("A").add(AudioEvent { group: Some(group), stream, ..AudioEvent::new(id, media, Time::ZERO, second) });
        }
        let off = |p: &Project| (video_event(p, picture).unwrap().off, audio_event(p, game).unwrap().off, audio_event(p, voice).unwrap().off);
        // A sound chosen alone goes off alone, and says nothing of the clip.
        turn(&mut p, &[voice], true);
        assert_eq!((off(&p), are_off(&p, &[voice]), are_off(&p, &[picture, voice])), ((false, false, true), true, false));
        // The clip off and on again, chosen by its picture or whole: as it was.
        let was = p.clone();
        for ids in [vec![picture], vec![picture, game, voice]] {
            turn(&mut p, &ids, true);
            assert_eq!((off(&p), are_off(&p, &ids)), ((true, true, true), true));
            // Twice off is no more than off.
            turn(&mut p, &ids, true);
            turn(&mut p, &ids, false);
            assert!(p == was);
        }
        // What is done to a sound meanwhile counts: turned on alone, then off again.
        turn(&mut p, &[picture], true);
        turn(&mut p, &[voice], false);
        assert_eq!(off(&p), (true, true, false));
        turn(&mut p, &[game], true);
        turn(&mut p, &[picture], false);
        assert_eq!(off(&p), (false, true, false));
    }

    #[test]
    fn a_clip_that_is_off_is_as_if_it_was_not_there() {
        let p = crate::demo::build();
        let was = all_of(&p);
        let pictures: Vec<Id> = p.video_tracks.iter().flat_map(|t| &t.events).map(|e| e.id).collect();
        let sounds = p.audio_tracks.iter().flat_map(|t| &t.events).map(|e| e.id);
        let every: Vec<Id> = pictures.iter().copied().chain(sounds).collect();
        let changed = std::sync::atomic::AtomicUsize::new(0);
        std::thread::scope(|scope| {
            for id in &every {
                let (p, was, changed) = (&p, &was, &changed);
                scope.spawn(move || {
                    let ids = with_group(p, *id);
                    let (mut off, mut gone) = (p.clone(), p.clone());
                    turn(&mut off, &ids, true);
                    delete(&mut gone, &ids);
                    assert!(are_off(&off, &ids) && !are_off(p, &ids) && how_many_off(&off) == 1);
                    assert_eq!(off.duration(), p.duration());
                    let now = all_of(&off);
                    assert!(now == all_of(&gone), "{id:?}");
                    assert_eq!(crate::loud::print(&off, &Runtime::for_project(&off)), crate::loud::print(&gone, &Runtime::for_project(&gone)));
                    changed.fetch_add(usize::from(now != *was), std::sync::atomic::Ordering::Relaxed);
                    assert_eq!(*off.playing(), gone);
                    // And back as it was.
                    turn(&mut off, &ids, false);
                    assert_eq!(off, *p);
                });
            }
        });
        assert_eq!(changed.into_inner(), every.len());
        // Inside another timeline too.
        let mut q = p.clone();
        let made = crate::timelines::nest(&mut q, &every, "All").unwrap();
        let t = q.timelines.iter_mut().find(|t| t.media == made.timeline).unwrap();
        let first = t.video_tracks[0].events[0].id;
        t.make_mut().video_tracks[0].events[0].off = true;
        let mut gone = p.clone();
        delete(&mut gone, &[first]);
        let (inside, flat) = (all_of(&q), all_of(&gone));
        assert!(inside.0 == flat.0 && inside.2 == flat.2);
        assert!(all_of(&q.playing()).0 == flat.0);
        // Its clip off, then its clips back where it was: they are off as well.
        turn(&mut q, &made.clips, true);
        assert_eq!(q.frame_count(), 0);
        let rt = Runtime::for_project(&q);
        let back = crate::timelines::unnest(&mut q, &rt, made.clips[0]);
        assert!(back.len() == every.len() && are_off(&q, &back));
    }

    #[test]
    fn next_to_a_clip_that_is_off_there_is_no_transition() {
        let (mut p, rt, c) = cut_clock();
        let frame = p.settings.frame_rate.frame_duration();
        overlap_cut(&mut p, &rt, &c, s(1.0), frame).unwrap();
        video_event_mut(&mut p, c.incoming).unwrap().take_offset += s(2.0);
        let [a, b] = [0, 1].map(|i| p.video_tracks[0].events[i].clone());
        let middle = b.start + (a.end() - b.start).scale(0.5);
        let at = |p: &Project| render_at(p, &rt, middle, Quality::FULL);
        let (crossed, mut alone) = (at(&p), p.clone());
        delete(&mut alone, &[b.id]);
        turn(&mut p, &[b.id], true);
        assert!(at(&p) == at(&alone) && at(&p) != crossed);
        // What plays ends with the one that is on, the project with the other.
        assert_eq!((p.ends(), p.duration()), (a.end(), b.end()));
        // It is written, and only then does it take a new version to read.
        let text = serde_json::to_string(&p).unwrap();
        assert!(text.contains("\"off\":true") && serde_json::from_str::<Project>(&text).unwrap() == p);
        turn(&mut p, &[b.id], false);
        assert!(!serde_json::to_string(&p).unwrap().contains("\"off\""));
    }

    #[test]
    fn grouped_events_move_and_split_together() {
        let (mut p, rt, _, tone) = project();
        // A lone audio media doesn't create video.
        assert_eq!(place_media(&mut p, &rt, tone, s(0.0), 0, 0).len(), 1);
        assert!(p.video_tracks.is_empty());
        // Video + audio grouped "by hand".
        let (mut p, rt, clock, tone) = project();
        let v = place_media(&mut p, &rt, clock, s(0.0), 0, 0)[0];
        let a = place_media(&mut p, &rt, tone, s(0.0), 0, 0)[0];
        let g = p.new_id();
        video_event_mut(&mut p, v).unwrap().group = Some(g);
        audio_event_mut(&mut p, a).unwrap().group = Some(g);
        move_by(&mut p, &[v], s(2.0));
        assert_eq!(audio_event(&p, a).unwrap().start, s(2.0));
        move_by(&mut p, &[v], s(-10.0));
        assert_eq!(video_event(&p, v).unwrap().start, Time::ZERO, "never before 0");
        let right = split(&mut p, a, s(1.0));
        assert_eq!(right.len(), 2, "the split applies to the group");
        assert_eq!(span(&p, right[0]).unwrap().2, span(&p, right[1]).unwrap().2, "the right parts form a new group");
        assert_ne!(span(&p, right[0]).unwrap().2, Some(g));
        assert_eq!(audio_event(&p, right[1]).unwrap().take_offset, s(1.0));
    }

    #[test]
    fn trim_start_keeps_content_in_place() {
        let (mut p, rt, clock, _) = project();
        let id = place_media(&mut p, &rt, clock, s(1.0), 0, 0)[0];
        video_event_mut(&mut p, id).unwrap().velocity = Some(Envelope::ramp(s(0.0), 0.5, s(4.0), 2.0, Curve::Smooth));
        video_event_mut(&mut p, id).unwrap().opacity = Envelope::ramp(s(0.0), 0.2, s(4.0), 1.0, Curve::Linear);
        let before = render_at(&p, &rt, s(3.2), Quality::FULL);
        trim_start(&mut p, id, s(2.0), s(0.1));
        let e = video_event(&p, id).unwrap();
        assert_eq!((e.start, e.end()), (s(2.0), s(6.0)));
        let after = render_at(&p, &rt, s(3.2), Quality::FULL);
        let err = before.pixels().iter().zip(after.pixels()).fold(0.0f32, |m, (x, y)| m.max((x.r - y.r).abs()));
        assert!(err < 0.02, "{err}");
        trim_end(&mut p, id, s(1.0), s(0.1));
        assert_eq!(video_event(&p, id).unwrap().length, s(0.1), "minimum length kept");
    }

    #[test]
    fn ctrl_drag_changes_the_playback_rate() {
        let (mut p, rt, clock, _) = project();
        let id = place_media(&mut p, &rt, clock, s(0.0), 0, 0)[0];
        stretch_end(&mut p, id, s(10.0), s(0.1));
        let e = video_event(&p, id).unwrap();
        assert!((e.playback_rate - 0.5).abs() < 1e-9 && e.length == s(10.0));
        stretch_end(&mut p, id, s(0.01), s(0.1));
        let e = video_event(&p, id).unwrap();
        assert_eq!(e.playback_rate, MAX_RATE);
        assert!((e.length.seconds() - 0.25).abs() < 1e-6, "the length follows the rate limit");
    }

    #[test]
    fn stretching_keeps_the_content_of_a_speed_ramp() {
        let (mut p, rt, clock, _) = project();
        let id = place_media(&mut p, &rt, clock, s(1.0), 0, 0)[0];
        video_event_mut(&mut p, id).unwrap().velocity = Some(Envelope::ramp(s(1.0), 0.5, s(3.0), 3.0, Curve::Smooth));
        let shown = |p: &Project, x: f64| {
            let e = video_event(p, id).unwrap();
            e.source_seconds(e.length.scale(x))
        };
        let before = [0.25, 0.5, 1.0].map(|x| shown(&p, x));
        stretch_end(&mut p, id, s(9.0), s(0.1));
        for (x, b) in [0.25, 0.5, 1.0].into_iter().zip(before) {
            assert!((shown(&p, x) - b).abs() < 1e-6, "at {x}: {} for {b}", shown(&p, x));
        }
    }

    #[test]
    fn delete_and_keys() {
        let (mut p, rt, clock, _) = project();
        let ids = place_media(&mut p, &rt, clock, s(0.0), 0, 0);
        delete(&mut p, &ids);
        assert!(p.video_tracks[0].events.is_empty());
        let mut env = Envelope::ramp(s(0.0), 0.0f32, s(2.0), 1.0, Curve::Linear);
        add_key_keeping_value(&mut env, s(1.0));
        assert_eq!(env.keys().len(), 3);
        assert_eq!(env.value_at(s(1.0)), 0.5);
    }
    #[test]
    fn new_ramps_have_the_curve_drawn_and_old_ones_keep_theirs() {
        let half = |env: &Envelope<f64>| rveg_core::speed_height(env.value_at(s(1.5)));
        let drawn = (rveg_core::speed_height(1.0) + rveg_core::speed_height(4.0)) / 2.0;
        // Made here: two points, one of them pulled up.
        let mut env = normal_speed();
        add_speed_point(&mut env, s(1.0));
        add_speed_point(&mut env, s(2.0));
        move_speed_point(&mut env, 2, s(2.0), 4.0);
        assert!((half(&env) - drawn).abs() < 1e-9 && !rveg_core::looks_uneven(&env));
        // A point added in the middle of it: the parts on both sides are of the same kind.
        let speed = env.value_at(s(1.5));
        add_speed_point(&mut env, s(1.5));
        assert!(env.value_at(s(1.5)) == speed && env.keys().iter().all(|k| k.even));

        // From a project made before: the same, until it is touched.
        let old = Envelope::from_keys([(0.0, 1.0), (1.0, 1.0), (2.0, 4.0), (5.0, 4.0), (6.0, 0.5)].map(|(t, v)| Keyframe::at(t, v, Curve::Smooth)));
        assert!(old.value_at(s(1.5)) == 2.5 && rveg_core::looks_uneven(&old) && is_rough(&old));
        let mut env = old.clone();
        add_speed_point(&mut env, s(1.5));
        assert_eq!(env.value_at(s(1.5)), 2.5);
        // Its ramp gets the curve chosen in the menu; the other one stays.
        let mut env = old.clone();
        set_speed_curve(&mut env, 1, Curve::Linear);
        assert!((half(&env) - drawn).abs() < 1e-9);
        assert_eq!(env.value_at(s(5.5)), old.value_at(s(5.5)));
        // Cut, trimmed, stretched: a ramp stays what it is.
        let ramp = env.even();
        let (a, b) = ramp.split_at(s(1.5));
        let longer = moved_with_edges(&ramp, s(7.0), s(9.0), s(0.04));
        assert!([a, b, longer, ramp.stretched(2.0), ramp.shifted(s(1.0)), smoothed(&old)].iter().all(|e| e.keys().iter().all(|k| k.even)));
        // Kept in the project, and left out when there is nothing to say.
        let json = serde_json::to_string(&ramp).unwrap();
        assert_eq!(serde_json::from_str::<Envelope<f64>>(&json).unwrap(), ramp);
        assert!(!serde_json::to_string(&old).unwrap().contains("even"));
    }

        /// Video track `track` made of events at the given intervals (in seconds).
    fn strip(p: &mut Project, rt: &Runtime, clock: Id, track: usize, spans: &[(f64, f64)]) -> Vec<Id> {
        spans
            .iter()
            .map(|(a, b)| {
                let id = place_media(p, rt, clock, s(*a), track, 0)[0];
                video_event_mut(p, id).unwrap().length = s(b - a);
                id
            })
            .collect()
    }

    fn spans_of(p: &Project, track: usize) -> Vec<(f64, f64)> {
        p.video_tracks[track].events.iter().map(|e| (e.start.seconds(), e.end().seconds())).collect()
    }

    #[test]
    fn ripple_delete_closes_the_gap_without_pulling_anything_before_it() {
        let (mut p, rt, clock, _) = project();
        let ids = strip(&mut p, &rt, clock, 0, &[(0.0, 2.0), (2.0, 5.0), (6.0, 8.0)]);
        strip(&mut p, &rt, clock, 1, &[(3.0, 4.0)]);
        p.add_marker(Marker::new(s(7.0), "end"));
        p.video_tracks[0].opacity = Envelope::from_keys([Keyframe::at(0.0, 1.0, Curve::Linear), Keyframe::at(3.0, 0.2, Curve::Linear), Keyframe::at(7.0, 0.5, Curve::Linear)]);

        // Without ripple: a gap.
        let mut off = p.clone();
        delete_ripple(&mut off, &[ids[1]], Ripple::Off);
        assert_eq!(spans_of(&off, 0), [(0.0, 2.0), (6.0, 8.0)]);

        // Affected tracks: the rest of the track moves back by the 3 s removed; the other track and the
        // marker don't move; the envelope point in the removed part disappears.
        let mut tracks = p.clone();
        delete_ripple(&mut tracks, &[ids[1]], Ripple::Tracks);
        assert_eq!(spans_of(&tracks, 0), [(0.0, 2.0), (3.0, 5.0)]);
        assert_eq!(spans_of(&tracks, 1), [(3.0, 4.0)]);
        assert_eq!(tracks.markers[0].time, s(7.0));
        let keys: Vec<f64> = tracks.video_tracks[0].opacity.keys().iter().map(|k| k.time.seconds()).collect();
        assert_eq!(keys, [0.0, 4.0]);

        // All tracks: the event on track 2 starts inside the gap, 1 s after its
        // start; so everything only moves back 1 s (nothing goes before the gap).
        let mut all = p.clone();
        delete_ripple(&mut all, &[ids[1]], Ripple::All);
        assert_eq!(spans_of(&all, 0), [(0.0, 2.0), (5.0, 7.0)]);
        assert_eq!(spans_of(&all, 1), [(2.0, 3.0)]);
        assert_eq!(all.markers[0].time, s(6.0));

        // A marker that lasts loses what was removed under it: all around it, across one of its ends, on the
        // whole of it.
        for (span, left) in [((1.0, 7.0), (1.0, 6.0)), ((2.5, 7.0), (2.0, 6.0)), ((1.0, 2.5), (1.0, 2.0)), ((2.2, 2.8), (2.0, 2.0)), ((0.5, 1.5), (0.5, 1.5))] {
            let mut p = p.clone();
            p.markers = vec![Marker { length: s(span.1) - s(span.0), ..Marker::new(s(span.0), "") }];
            delete_ripple(&mut p, &[ids[1]], Ripple::All);
            assert_eq!((p.markers[0].time.seconds(), p.markers[0].end().seconds()), left, "{span:?}");
        }
    }

    #[test]
    fn ripple_trims_keep_what_follows_attached() {
        let (mut p, rt, clock, _) = project();
        let ids = strip(&mut p, &rt, clock, 0, &[(0.0, 2.0), (2.0, 5.0), (6.0, 8.0)]);
        // End shortened by 1 s: what follows moves back 1 s.
        let mut end = p.clone();
        trim_end_ripple(&mut end, ids[1], s(4.0), s(0.1), false, Ripple::Tracks);
        assert_eq!(spans_of(&end, 0), [(0.0, 2.0), (2.0, 4.0), (5.0, 7.0)]);
        // Extended: what follows moves forward by the same amount.
        let mut longer = p.clone();
        trim_end_ripple(&mut longer, ids[1], s(5.5), s(0.1), false, Ripple::Tracks);
        assert_eq!(spans_of(&longer, 0), [(0.0, 2.0), (2.0, 5.5), (6.5, 8.5)]);
        // Start trimmed by 1 s: the event stays at 2 s, its content starts 1 s later.
        let mut start = p.clone();
        let offset0 = video_event(&p, ids[1]).unwrap().take_offset;
        trim_start_ripple(&mut start, ids[1], s(3.0), s(0.1), Ripple::Tracks);
        assert_eq!(spans_of(&start, 0), [(0.0, 2.0), (2.0, 4.0), (5.0, 7.0)]);
        assert!(video_event(&start, ids[1]).unwrap().take_offset > offset0, "the content is trimmed at the start");
        // Without ripple, trims stay local.
        let mut plain = p.clone();
        trim_start_ripple(&mut plain, ids[1], s(3.0), s(0.1), Ripple::Off);
        assert_eq!(spans_of(&plain, 0), [(0.0, 2.0), (3.0, 5.0), (6.0, 8.0)]);
    }

    #[test]
    fn what_is_before_or_after_the_cursor_goes_and_the_gap_closes() {
        let (mut p, rt, clock, tone) = project();
        let ids = strip(&mut p, &rt, clock, 0, &[(0.0, 2.0), (2.0, 5.0), (6.0, 8.0)]);
        let min = s(0.1);
        let cut = |ids: &[Id], t: f64, before: bool, mode: Ripple| {
            let mut q = p.clone();
            let at = cut_away(&mut q, ids, s(t), before, min, mode);
            (q, at.map(|t| t.seconds()))
        };
        // Before: the clip begins where it was, with what the cursor showed; the cursor goes there.
        let (q, at) = cut(&[ids[1]], 3.0, true, Ripple::Tracks);
        assert_eq!((spans_of(&q, 0), at), (vec![(0.0, 2.0), (2.0, 4.0), (5.0, 7.0)], Some(2.0)));
        // After: it ends at the cursor, which stays.
        let (q, at) = cut(&[ids[1]], 3.0, false, Ripple::Tracks);
        assert_eq!((spans_of(&q, 0), at), (vec![(0.0, 2.0), (2.0, 3.0), (4.0, 6.0)], Some(3.0)));
        // Without ripple, the gap stays; and nothing happens away from the clips.
        let (q, at) = cut(&[ids[1]], 3.0, true, Ripple::Off);
        assert_eq!((spans_of(&q, 0), at), (vec![(0.0, 2.0), (3.0, 5.0), (6.0, 8.0)], Some(3.0)));
        assert!(cut(&ids, 5.5, true, Ripple::Tracks) == (p.clone(), None) && cut(&ids, 2.0, true, Ripple::Tracks).1.is_none());

        // A picture and its sound, both selected: cut once, not twice.
        let (mut q, rt, clock, tone2) = project();
        let (v, a) = av_pair(&mut q, &rt, clock, tone2, 1.0, 4.0);
        assert_eq!(cut_away(&mut q, &[v, a], s(2.0), true, min, Ripple::Tracks), Some(s(1.0)));
        assert_eq!((spans_of(&q, 0), span(&q, a).map(|(a, b, _)| (a.seconds(), b.seconds()))), (vec![(1.0, 4.0)], Some((1.0, 4.0))));

        // All the tracks: a second clip, from before the cut to after it, loses the same second, and
        // what follows on both moves once.
        let long = strip(&mut p, &rt, clock, 1, &[(1.0, 5.0), (6.0, 7.0)]);
        let _ = tone;
        for order in [[ids[1], long[0]], [long[0], ids[1]]] {
            let mut q = p.clone();
            assert_eq!(cut_away(&mut q, &order, s(3.0), true, min, Ripple::All), Some(s(2.0)));
            assert_eq!(spans_of(&q, 0), [(0.0, 2.0), (2.0, 4.0), (5.0, 7.0)]);
            assert_eq!(spans_of(&q, 1), [(1.0, 2.0), (2.0, 4.0), (5.0, 6.0)]);
        }
        // Two clips crossfading under the cursor: only the one that begins last is cut.
        let mut q = p.clone();
        let over = strip(&mut q, &rt, clock, 2, &[(0.0, 4.0), (3.0, 5.0)]);
        assert_eq!(cut_away(&mut q, &over, s(3.5), true, min, Ripple::Tracks), Some(s(3.0)));
        assert_eq!(spans_of(&q, 2), [(0.0, 4.0), (3.0, 4.5)]);
    }

    #[test]
    fn room_after_a_clip_keeps_the_crossfade_that_ends_it() {
        let (mut p, rt, clock, _) = project();
        let ids = strip(&mut p, &rt, clock, 0, &[(0.0, 4.5), (4.0, 8.0), (9.0, 10.0)]);
        strip(&mut p, &rt, clock, 1, &[(3.0, 6.0)]);
        let room = |mode: Ripple| {
            let mut q = p.clone();
            room_after(&mut q, &ids[..1], s(4.5), s(4.5), mode);
            q
        };
        // The next clip will overlap what comes in between as it overlapped this one.
        let q = room(Ripple::Tracks);
        assert_eq!((spans_of(&q, 0), spans_of(&q, 1)), (vec![(0.0, 4.5), (8.5, 12.5), (13.5, 14.5)], vec![(3.0, 6.0)]));
        // On the other tracks, what is there at this moment is cut.
        let q = room(Ripple::All);
        assert_eq!((spans_of(&q, 0), spans_of(&q, 1)), (vec![(0.0, 4.5), (8.5, 12.5), (13.5, 14.5)], vec![(3.0, 4.5), (9.0, 10.5)]));
        assert_eq!(room(Ripple::Off), p);
    }

    #[test]
    fn ripple_move_and_insert_carry_the_rest_along() {
        let (mut p, rt, clock, _) = project();
        let ids = strip(&mut p, &rt, clock, 0, &[(0.0, 2.0), (2.0, 5.0), (6.0, 8.0)]);
        let mut moved = p.clone();
        move_ripple(&mut moved, &[ids[1]], s(1.0), Ripple::Tracks);
        assert_eq!(spans_of(&moved, 0), [(0.0, 2.0), (3.0, 6.0), (7.0, 9.0)]);
        // Leftwards, what follows tracks it, without going before 0.
        let mut left = p.clone();
        move_ripple(&mut left, &[ids[2]], s(-10.0), Ripple::Tracks);
        assert_eq!(spans_of(&left, 0), [(0.0, 2.0), (0.0, 2.0), (2.0, 5.0)]);

        // Insertion at 3 s of a 5 s media: the straddling event is cut, what follows moves back.
        let mut ins = p.clone();
        let created = place_media(&mut ins, &rt, clock, s(3.0), 0, 0);
        insert_ripple(&mut ins, &created, s(3.0), Ripple::Tracks);
        assert_eq!(spans_of(&ins, 0), [(0.0, 2.0), (2.0, 3.0), (3.0, 8.0), (8.0, 10.0), (11.0, 13.0)]);
        // Without ripple, nothing else moves.
        let mut plain = p.clone();
        let created = place_media(&mut plain, &rt, clock, s(3.0), 0, 0);
        insert_ripple(&mut plain, &created, s(3.0), Ripple::Off);
        assert_eq!(plain.video_tracks[0].events.len(), 4);
    }

    /// A clock clip (picture) and a tone (sound) grouped, both from `start` for `length`.
    fn av_pair(p: &mut Project, rt: &Runtime, clock: Id, tone: Id, start: f64, length: f64) -> (Id, Id) {
        let v = place_media(p, rt, clock, s(start), 0, 0)[0];
        let a = place_media(p, rt, tone, s(start), 0, 0)[0];
        let g = p.new_id();
        let ve = video_event_mut(p, v).unwrap();
        (ve.group, ve.length) = (Some(g), s(length));
        let ae = audio_event_mut(p, a).unwrap();
        (ae.group, ae.length) = (Some(g), s(length));
        (v, a)
    }

    fn frame_at(p: &Project, rt: &Runtime, t: f64) -> rveg_video::Frame {
        render_at(p, rt, s(t), Quality::FULL)
    }

    #[test]
    fn slip_moves_the_media_under_events_that_stay_put() {
        let (mut p, rt, clock, tone) = project();
        let (v, a) = av_pair(&mut p, &rt, clock, tone, 2.0, 4.0);
        video_event_mut(&mut p, v).unwrap().take_offset = s(3.0);
        audio_event_mut(&mut p, a).unwrap().take_offset = s(3.0);
        let picture = frame_at(&p, &rt, 3.0);
        // The media dragged 1 s to the right: the events don't move, the picture follows the mouse.
        assert_eq!(slip(&mut p, &rt, v, s(1.0)), s(1.0));
        assert_eq!(span(&p, v).unwrap().0, s(2.0));
        assert_eq!(video_event(&p, v).unwrap().take_offset, s(2.0));
        assert_eq!(audio_event(&p, a).unwrap().take_offset, s(2.0), "the grouped sound slips along");
        assert_eq!(frame_at(&p, &rt, 4.0), picture);
        // Never before the first frame of the media…
        assert_eq!(slip(&mut p, &rt, v, s(5.0)), s(2.0));
        assert_eq!(video_event(&p, v).unwrap().take_offset, Time::ZERO);
        // …nor past the end of the 8 s tone (4 s used): the sound limits the group.
        assert_eq!(slip(&mut p, &rt, a, s(-10.0)), s(-4.0));
        assert_eq!(audio_event(&p, a).unwrap().take_offset, s(4.0));
        assert!(p.validate().is_ok());
    }

    #[test]
    fn slip_trim_carries_the_media_with_the_edge() {
        let (mut p, rt, clock, _) = project();
        let v = place_media(&mut p, &rt, clock, s(2.0), 0, 0)[0];
        video_event_mut(&mut p, v).unwrap().take_offset = s(1.0);
        let first = frame_at(&p, &rt, 2.0);
        // Start pulled 1 s later: it keeps its frame, the end stays at 7 s.
        slip_trim(&mut p, &rt, v, true, s(3.0), s(0.1));
        let e = video_event(&p, v).unwrap();
        assert_eq!((e.start, e.end(), e.take_offset), (s(3.0), s(7.0), s(1.0)));
        assert_eq!(frame_at(&p, &rt, 3.0), first);
        // End pulled 0.5 s later: it keeps its frame, the media moves with it.
        let last = frame_at(&p, &rt, 6.9);
        slip_trim(&mut p, &rt, v, false, s(7.5), s(0.1));
        let e = video_event(&p, v).unwrap();
        assert_eq!((e.start, e.end(), e.take_offset), (s(3.0), s(7.5), s(0.5)));
        assert_eq!(frame_at(&p, &rt, 7.4), last);
        // The first frame of the media limits how far the end goes.
        slip_trim(&mut p, &rt, v, false, s(20.0), s(0.1));
        let e = video_event(&p, v).unwrap();
        assert_eq!((e.end(), e.take_offset), (s(8.0), Time::ZERO));
        // With a clip shorter than the least length in its group: nobody goes before zero.
        let short = place_media(&mut p, &rt, clock, s(20.0), 0, 0)[0];
        video_event_mut(&mut p, short).unwrap().length = s(0.05);
        for (id, start) in [(v, Time::ZERO), (short, s(20.0))] {
            let e = video_event_mut(&mut p, id).unwrap();
            (e.start, e.group) = (start, Some(Id(77)));
        }
        for (id, left, t) in [(v, true, s(1.0)), (short, true, s(20.02)), (v, false, s(2.0))] {
            slip_trim(&mut p, &rt, id, left, t, s(0.1));
            let (a, b) = (video_event(&p, v).unwrap(), video_event(&p, short).unwrap());
            assert_eq!((a.start, b.start, b.length), (Time::ZERO, s(20.0), s(0.05)));
        }
    }

    #[test]
    fn roll_moves_a_cut_and_keeps_every_picture() {
        let (mut p, rt, cut) = cut_clock();
        let frame = p.settings.frame_rate.frame_duration();
        let times = [1.0, 3.6, 4.3, 6.5];
        let before: Vec<_> = times.iter().map(|t| frame_at(&p, &rt, *t)).collect();
        assert_eq!(roll(&mut p, cut.incoming, true, s(0.5), frame), s(0.5));
        assert_eq!(span(&p, cut.outgoing).unwrap().1, s(4.5));
        assert_eq!(span(&p, cut.incoming).unwrap().0, s(4.5));
        // From the other side of the cut, back before the start.
        assert_eq!(roll(&mut p, cut.outgoing, false, s(-1.0), frame), s(-1.0));
        assert_eq!((span(&p, cut.outgoing).unwrap().1, span(&p, cut.incoming).unwrap().0), (s(3.5), s(3.5)));
        let after: Vec<_> = times.iter().map(|t| frame_at(&p, &rt, *t)).collect();
        assert_eq!(before, after, "both halves keep their media in place");
        // A clip is never swallowed.
        roll(&mut p, cut.incoming, true, s(10.0), frame);
        assert_eq!(span(&p, cut.incoming).unwrap().0, s(8.0) - frame);
        // An overlap rolls whole: its length stays.
        let (mut p, rt, cut) = cut_clock();
        overlap_cut(&mut p, &rt, &cut, s(1.0), frame).unwrap();
        roll(&mut p, cut.incoming, true, s(0.5), frame);
        assert_eq!((span(&p, cut.incoming).unwrap().0, span(&p, cut.outgoing).unwrap().1), (s(4.0), s(5.0)));
        assert!(p.validate().is_ok());
    }

    #[test]
    fn slide_moves_the_window_and_the_neighbors_follow() {
        let (mut p, rt, clock, _) = project();
        let frame = p.settings.frame_rate.frame_duration();
        let ids = strip(&mut p, &rt, clock, 0, &[(0.0, 2.0), (2.0, 5.0), (5.0, 8.0)]);
        video_event_mut(&mut p, ids[1]).unwrap().take_offset = s(10.0);
        let middle = frame_at(&p, &rt, 3.5);
        assert_eq!(slide(&mut p, &rt, ids[1], s(1.0), frame), s(1.0));
        assert_eq!(spans_of(&p, 0), [(0.0, 3.0), (3.0, 6.0), (6.0, 8.0)]);
        assert_eq!(frame_at(&p, &rt, 3.5), middle, "the media stays where it was on the timeline");
        // Leftwards, the clip before keeps at least a frame; the end of the timeline never moves.
        slide(&mut p, &rt, ids[1], s(-10.0), frame);
        assert_eq!(span(&p, ids[0]).unwrap(), (Time::ZERO, frame, None));
        assert_eq!(span(&p, ids[1]).unwrap().0, frame);
        assert_eq!(span(&p, ids[2]).unwrap().1, s(8.0));
        assert!(p.validate().is_ok());
    }

    #[test]
    fn shuffle_reorders_the_clips_without_gaps() {
        let (mut p, rt, clock, _) = project();
        let ids = strip(&mut p, &rt, clock, 0, &[(0.0, 2.0), (2.0, 5.0), (5.0, 6.0)]);
        // The first clip dropped near the end of the last one: it goes after it.
        let mut q = p.clone();
        assert_eq!(shuffle(&mut q, &[ids[0]], ids[0], s(3.9)), Some(s(4.0)));
        assert_eq!(spans_of(&q, 0), [(0.0, 3.0), (3.0, 4.0), (4.0, 6.0)]);
        assert_eq!(q.video_tracks[0].events.iter().map(|e| e.id).collect::<Vec<_>>(), [ids[1], ids[2], ids[0]]);
        // The last one dropped on the first half of the first: it goes in front.
        let mut r = p.clone();
        assert_eq!(shuffle(&mut r, &[ids[2]], ids[2], s(0.5)), Some(Time::ZERO));
        assert_eq!(r.video_tracks[0].events.iter().map(|e| e.id).collect::<Vec<_>>(), [ids[2], ids[0], ids[1]]);
        assert_eq!(spans_of(&r, 0), [(0.0, 1.0), (1.0, 3.0), (3.0, 6.0)]);
        // A clip and its sound: both change places together.
        let (mut p, rt, clock, tone) = project();
        let (v1, a1) = av_pair(&mut p, &rt, clock, tone, 0.0, 2.0);
        let (v2, a2) = av_pair(&mut p, &rt, clock, tone, 2.0, 1.0);
        assert_eq!(shuffle(&mut p, &[v1], v1, s(2.9)), Some(s(1.0)));
        assert_eq!(p.video_tracks[0].events.iter().map(|e| e.id).collect::<Vec<_>>(), [v2, v1]);
        assert_eq!(p.audio_tracks[0].events.iter().map(|e| (e.id, e.start.seconds(), e.end().seconds())).collect::<Vec<_>>(), [(a2, 0.0, 1.0), (a1, 1.0, 3.0)]);
        assert!(p.validate().is_ok());
    }

    #[test]
    fn split_trim_removes_what_the_drag_covers() {
        let (mut p, rt, clock, _) = project();
        let frame = p.settings.frame_rate.frame_duration();
        let ids = strip(&mut p, &rt, clock, 0, &[(0.0, 4.0), (4.0, 6.0)]);
        // Rightwards, without ripple: the part between 1 and 2.5 s goes, a gap stays.
        let mut a = p.clone();
        split_trim(&mut a, ids[0], s(1.0), s(2.5), frame, Ripple::Off);
        assert_eq!(spans_of(&a, 0), [(0.0, 1.0), (2.5, 4.0), (4.0, 6.0)]);
        // Leftwards, with ripple: the gap closes.
        let mut b = p.clone();
        split_trim(&mut b, ids[0], s(3.0), s(2.0), frame, Ripple::Tracks);
        assert_eq!(spans_of(&b, 0), [(0.0, 2.0), (2.0, 3.0), (3.0, 5.0)]);
        // Past the end, the whole right part goes; a plain click only splits.
        let mut c = p.clone();
        split_trim(&mut c, ids[0], s(3.0), s(9.0), frame, Ripple::Off);
        assert_eq!(spans_of(&c, 0), [(0.0, 3.0), (4.0, 6.0)]);
        let mut d = p.clone();
        split_trim(&mut d, ids[0], s(3.0), s(3.0), frame, Ripple::Off);
        assert_eq!(spans_of(&d, 0), [(0.0, 3.0), (3.0, 4.0), (4.0, 6.0)]);
        assert!(a.validate().is_ok() && b.validate().is_ok());
    }

    #[test]
    fn time_stretch_keeps_picture_and_sound_together() {
        let (mut p, rt, clock, tone) = project();
        let (v, a) = av_pair(&mut p, &rt, clock, tone, 1.0, 5.0);
        // The end pulled to 11 s: twice as long, half speed, picture and sound alike.
        stretch(&mut p, v, false, s(11.0), s(0.1));
        let (ve, ae) = (video_event(&p, v).unwrap(), audio_event(&p, a).unwrap());
        assert_eq!((ve.start, ve.end(), ve.playback_rate), (s(1.0), s(11.0), 0.5));
        assert_eq!((ae.start, ae.end(), ae.playback_rate), (s(1.0), s(11.0), 0.5));
        // The start pulled to 6 s (from the sound): 5 s long again, the end stays.
        stretch(&mut p, a, true, s(6.0), s(0.1));
        let (ve, ae) = (video_event(&p, v).unwrap(), audio_event(&p, a).unwrap());
        assert_eq!((ve.start, ve.end(), ve.playback_rate, ve.take_offset), (s(6.0), s(11.0), 1.0, Time::ZERO));
        assert_eq!((ae.start, ae.end(), ae.playback_rate, ae.take_offset), (s(6.0), s(11.0), 1.0, Time::ZERO));
        // Back to the normal rate in one go, picture and sound.
        stretch(&mut p, v, false, s(9.0), s(0.1));
        restore_rate(&mut p, a, s(0.1));
        let (ve, ae) = (video_event(&p, v).unwrap(), audio_event(&p, a).unwrap());
        assert_eq!((ve.length, ve.playback_rate, ae.length, ae.playback_rate), (s(5.0), 1.0, s(5.0), 1.0));
        // A faster sound consumes its media faster: trims and splits follow its rate.
        audio_event_mut(&mut p, a).unwrap().playback_rate = 2.0;
        video_event_mut(&mut p, v).unwrap().group = None;
        trim_start(&mut p, a, s(7.0), s(0.1));
        assert_eq!(audio_event(&p, a).unwrap().take_offset, s(2.0));
        let right = split(&mut p, a, s(8.0))[0];
        assert_eq!(audio_event(&p, right).unwrap().take_offset, s(4.0));
        assert!(p.validate().is_ok());
    }

    /// The sound plays the same moment of the media as its picture, all along.
    fn assert_together(p: &Project, v: Id, a: Id, apart: f64) {
        let (ve, ae) = (video_event(p, v).unwrap(), audio_event(p, a).unwrap());
        for k in 0..=20 {
            let t = ve.start + ve.length.scale(f64::from(k) / 20.0);
            let (seen, heard) = (ve.source_seconds(t - ve.start), ae.source_time(t - ae.start).seconds());
            assert!((heard - seen - apart).abs() < 1e-6, "at {}: {seen} seen, {heard} heard", t.seconds());
        }
    }

    #[test]
    fn a_sound_follows_the_speed_of_its_picture() {
        let (mut p, rt, clock, tone) = project();
        let (v, a) = av_pair(&mut p, &rt, clock, tone, 1.0, 5.0);
        audio_event_mut(&mut p, a).unwrap().media = clock;
        // The sound starts before the picture (its media with it) and is slipped by 0.2 s.
        video_event_mut(&mut p, v).unwrap().take_offset = s(1.0);
        audio_event_mut(&mut p, a).unwrap().take_offset = s(0.7);
        (audio_event_mut(&mut p, a).unwrap().start, audio_event_mut(&mut p, a).unwrap().length) = (s(0.5), s(5.5));
        let mut d = crate::Document::new(p);
        assert!(!d.is_dirty() && !d.is_live(), "nothing changes by itself");
        let ramp = Envelope::ramp(s(1.0), 1.0, s(3.0), -0.5, Curve::Smooth);
        d.edit("Velocity", |p| video_event_mut(p, v).unwrap().velocity = Some(ramp.clone()));
        assert_eq!(audio_event(&d.project, a).unwrap().velocity, Some(ramp.shifted(s(0.5))));
        assert_together(&d.project, v, a, 0.2);
        // Live, then one step to undo for both.
        video_event_mut(&mut d.project, v).unwrap().playback_rate = 1.5;
        d.touch();
        assert_together(&d.project, v, a, 0.2);
        d.checkpoint("Playback rate");
        assert!(!d.checkpoint("Nothing more"));
        d.undo();
        assert_eq!(audio_event(&d.project, a).unwrap().playback_rate, 1.0);
        // Every cut keeps them together.
        let frame = s(1.0 / 30.0);
        d.edit("Trim", |p| trim_start(p, v, s(1.8), frame));
        assert_together(&d.project, v, a, 0.2);
        let mut right = Vec::new();
        d.edit("Split", |p| right = split(p, v, s(3.0)));
        assert_together(&d.project, v, a, 0.2);
        assert_together(&d.project, right[0], right[1], 0.2);
        d.edit("Stretch", |p| stretch(p, right[1], false, s(9.0), frame));
        assert_together(&d.project, right[0], right[1], 0.2);
        d.edit("Slip", |p| {
            slip(p, &rt, right[0], s(0.1));
        });
        assert_together(&d.project, right[0], right[1], 0.2);
        d.edit("Roll", |p| {
            roll(p, v, false, s(-0.3), frame);
        });
        assert_together(&d.project, v, a, 0.2);
        assert_together(&d.project, right[0], right[1], 0.2);
        assert!(d.project.validate().is_ok());
    }

    #[test]
    fn the_first_keyframe_counts() {
        // At the start of a clip as anywhere else.
        let mut e = Envelope::constant(2.0f32);
        animate(&mut e, Time::ZERO);
        assert!(e.is_animated() && e.keys().len() == 1);
        // Later: the value of the start is kept too.
        let mut e = Envelope::constant(2.0f32).shifted(s(-3.0));
        animate(&mut e, s(1.0));
        assert_eq!(e.keys().iter().map(|k| k.time).collect::<Vec<_>>(), [Time::ZERO, s(1.0)]);
    }

    #[test]
    fn points_added_to_a_speed_curve_are_smooth() {
        let mut v = normal_speed();
        assert!(v.is_constant() && v.value_at(s(3.0)) == 1.0);
        add_key_keeping_value(&mut v, s(1.0));
        assert!(v.keys().iter().all(|k| k.curve == Curve::Smooth));
        let rough = Envelope::from_keys([(0.0, 1.0, Curve::Linear), (1.0, 0.0, Curve::Hold), (2.0, 3.0, Curve::Fast)].map(|(t, v, c)| Keyframe::at(t, v, c)));
        let smooth = smoothed(&rough);
        assert_eq!(smooth.keys().iter().map(|k| k.curve).collect::<Vec<_>>(), [Curve::Smooth, Curve::Hold, Curve::Smooth]);
        assert_eq!(smoothed(&smooth), smooth);
    }

    #[test]
    fn velocity_points_follow_the_edges() {
        let (mut p, rt, clock, tone) = project();
        let (v, a) = av_pair(&mut p, &rt, clock, tone, 2.0, 8.0);
        audio_event_mut(&mut p, a).unwrap().media = clock;
        let e = video_event_mut(&mut p, v).unwrap();
        (e.take_offset, e.velocity) = (s(3.0), Some(Envelope::from_keys([(0.0, 2.0), (1.0, 0.5), (7.0, 0.5), (8.0, 3.0)].map(|(t, v)| Keyframe::at(t, v, Curve::Smooth)))));
        audio_event_mut(&mut p, a).unwrap().take_offset = s(3.0);
        follow_pictures(&mut p);
        let frame = s(1.0 / 30.0);
        let points = |p: &Project| velocity(p, v).unwrap().keys().iter().map(|k| (k.time.seconds() * 1e6).round() / 1e6).collect::<Vec<_>>();
        let ends = |p: &Project| (source_at(p, v, Time::ZERO).unwrap(), source_at(p, v, video_event(p, v).unwrap().length).unwrap());
        let trimmed = |p: &Project, f: &dyn Fn(&mut Project)| {
            let mut after = p.clone();
            f(&mut after);
            ramps_follow_edges(p, &mut after);
            let same = after.clone();
            follow_pictures(&mut after);
            assert!(same == after, "nothing left for the sound to catch up");
            assert_together(&after, v, a, 0.0);
            assert!(after.validate().is_ok());
            after
        };
        // The start pulled to the right: the points go with it, as far from one another; those of the
        // end stay on it. The last frame stays too.
        let half = trimmed(&p, &|p| trim_start(p, v, s(4.0), frame));
        assert_eq!(points(&half), [0.0, 1.0, 5.0, 6.0]);
        assert!((ends(&half).1 - ends(&p).1).abs() < 1e-6 && ends(&half).0 > ends(&p).0);
        // Back where it was: as before.
        let back = trimmed(&half, &|p| trim_start(p, v, s(2.0), frame));
        assert_eq!(points(&back), points(&p));
        assert!((ends(&back).0 - ends(&p).0).abs() < 1e-6);
        // The end: the first frame stays.
        let short = trimmed(&p, &|p| trim_end(p, v, s(8.0), frame));
        assert_eq!(points(&short), [0.0, 1.0, 5.0, 6.0]);
        assert!((ends(&short).0 - 3.0).abs() < 1e-6);
        // Rippling, the start stays in place on the timeline, but it is the start that is trimmed.
        let ripple = trimmed(&p, &|p| trim_start_ripple(p, v, s(4.0), frame, Ripple::Tracks));
        assert_eq!((points(&ripple), video_event(&ripple, v).unwrap().start), (points(&half), s(2.0)));
        assert!((ends(&ripple).1 - ends(&p).1).abs() < 1e-6);
        // Moved or stretched: nothing to do.
        let moved = trimmed(&p, &|p| move_by(p, &[v], s(1.0)));
        assert_eq!(points(&moved), points(&p));
        let stretched = trimmed(&p, &|p| stretch(p, v, false, s(18.0), frame));
        assert_eq!(points(&stretched), [0.0, 2.0, 14.0, 16.0]);
        // A sound alone has its own points.
        let mut alone = p.clone();
        for id in [v, a] {
            if let Some(e) = video_event_mut(&mut alone, id) {
                (e.group, e.velocity) = (None, None);
            } else if let Some(e) = audio_event_mut(&mut alone, id) {
                e.group = None;
            }
        }
        let mut after = alone.clone();
        trim_start(&mut after, a, s(4.0), frame);
        ramps_follow_edges(&alone, &mut after);
        assert_eq!(velocity(&after, a).unwrap().keys().iter().map(|k| k.time).collect::<Vec<_>>(), [0.0, 1.0, 5.0, 6.0].map(s));
    }

    #[test]
    fn keyframes_of_the_frame_follow_the_edges() {
        let (mut p, rt, clock, tone) = project();
        let (v, _) = av_pair(&mut p, &rt, clock, tone, 2.0, 8.0);
        let full = CropRect::full(1920, 1080);
        let keys = |times: &[(f64, f64)]| Envelope::from_keys(times.iter().map(|(t, zoom)| Keyframe { glide: 0.5, ..Keyframe::at(*t, full.zoom(*zoom), Curve::Smooth) }));
        // Closer at the start, back at the end.
        video_event_mut(&mut p, v).unwrap().pan_crop = Some(PanCrop::new(keys(&[(0.0, 1.0), (1.0, 2.0), (7.0, 2.0), (8.0, 1.0)])));
        let frame = s(1.0 / 30.0);
        let points = |p: &Project| video_event(p, v).unwrap().pan_crop.as_ref().unwrap().frame.keys().iter().map(|k| (k.time.seconds() * 1e6).round() / 1e6).collect::<Vec<_>>();
        let trimmed = |p: &Project, f: &dyn Fn(&mut Project)| {
            let mut after = p.clone();
            f(&mut after);
            points_follow_edges(p, &mut after);
            assert!(after.validate().is_ok());
            after
        };
        // The start pulled to the right: the keyframes go with it, as far from one another; those of
        // the end stay on it. Back where it was: as before, their curves and their turns too.
        let half = trimmed(&p, &|p| trim_start(p, v, s(4.0), frame));
        assert_eq!(points(&half), [0.0, 1.0, 5.0, 6.0]);
        assert!(trimmed(&half, &|p| trim_start(p, v, s(2.0), frame)).video_tracks == p.video_tracks);
        let short = trimmed(&p, &|p| trim_end(p, v, s(8.0), frame));
        assert_eq!(points(&short), points(&half));
        let ripple = trimmed(&p, &|p| trim_start_ripple(p, v, s(4.0), frame, Ripple::Tracks));
        assert_eq!((points(&ripple), video_event(&ripple, v).unwrap().start), (points(&half), s(2.0)));
        // Moved or stretched: nothing to do.
        assert_eq!(points(&trimmed(&p, &|p| move_by(p, &[v], s(1.0)))), points(&p));
        assert_eq!(points(&trimmed(&p, &|p| stretch(p, v, false, s(18.0), frame))), [0.0, 2.0, 14.0, 16.0]);
        // No room left: the last ones wait past the end, none is lost and none comes closer.
        let little = trimmed(&p, &|p| trim_start(p, v, s(9.0), frame));
        let gaps = |t: &[f64]| (t[1] - t[0], t[3] - t[2]);
        assert_eq!((points(&little).len(), points(&little)[0], gaps(&points(&little))), (4, 0.0, (1.0, 1.0)));
        // Made from what the pictures show, they stay on them.
        let mut tied = p.clone();
        video_event_mut(&mut tied, v).unwrap().pan_crop.as_mut().unwrap().on_pictures = true;
        assert_eq!(points(&trimmed(&tied, &|p| trim_start(p, v, s(4.0), frame))), [-2.0, -1.0, 5.0, 6.0]);
        // A single frame for the whole clip: as it was.
        let mut still = p.clone();
        video_event_mut(&mut still, v).unwrap().pan_crop = Some(PanCrop { still: true, ..PanCrop::new(Envelope::constant(full)) });
        assert_eq!(points(&trimmed(&still, &|p| trim_end(p, v, s(4.0), frame))), [0.0]);
    }

    #[test]
    fn a_volume_envelope_stays_on_its_sound() {
        let (mut p, rt, _, tone) = project();
        let id = place_media(&mut p, &rt, tone, s(0.0), 0, 0)[0];
        let points = Envelope::from_keys([(1.0, 0.0), (2.0, -12.0), (5.0, -12.0), (6.0, 3.0)].map(|(t, v)| Keyframe::at(t, v, Curve::Smooth)));
        let e = audio_event_mut(&mut p, id).unwrap();
        (e.length, e.gain_db) = (s(8.0), -6.0);
        assert_eq!((e.volume_at(s(3.0)), e.volume_mut().is_constant(), e.volume_at(s(3.0))), (-6.0, true, -6.0), "its envelope starts from its gain");
        e.volume = Some(points.clone());
        let heard = |p: &Project, t: f64| p.audio_tracks[0].events.iter().find(|e| s(t) >= e.start && s(t) < e.end()).map(|e| e.volume_at(s(t) - e.start)).unwrap();
        let before: Vec<f32> = (0..80).map(|k| heard(&p, k as f64 * 0.1)).collect();
        // Trimmed, then cut in the middle of a slope: every instant is as loud as it was.
        trim_start(&mut p, id, s(0.7), s(0.04));
        trim_end(&mut p, id, s(7.5), s(0.04));
        split(&mut p, id, s(5.4));
        for (k, before) in before.iter().enumerate().take(75).skip(7) {
            assert!((heard(&p, k as f64 * 0.1) - before).abs() < 1e-4, "{k}");
        }
        // Slower, the points go with what they were on.
        let mut slow = p.clone();
        stretch_end(&mut slow, id, s(0.7) + (s(5.4) - s(0.7)).scale(2.0), s(0.04));
        let slowed = audio_event(&slow, id).unwrap();
        assert!((slowed.volume_at((s(2.0) - s(0.7)).scale(2.0)) + 12.0).abs() < 1e-3);
        // Louder all along, within the limits; one volume again.
        let e = audio_event_mut(&mut p, id).unwrap();
        e.louder(20.0, -96.0..=12.0);
        assert_eq!((e.volume_at(s(2.0)), e.volume_at(s(0.0))), (8.0, 12.0));
        e.set_gain(-3.0);
        assert!(e.volume.is_none() && e.volume_at(s(2.0)) == -3.0);
        assert!(p.validate().is_ok());
    }

    #[test]
    fn a_clip_dragged_past_the_tracks_makes_one() {
        let (mut p, rt, clock, tone) = project();
        let sound = place_media(&mut p, &rt, tone, s(0.0), 0, 0)[0];
        let (low, high) = (place_media(&mut p, &rt, clock, s(0.0), 0, 0)[0], place_media(&mut p, &rt, clock, s(0.0), 1, 0)[0]);
        let name = |n: usize| format!("Track {n}");
        let at = |p: &Project, id: Id| locate(p, id).map(|l| l.track).unwrap();
        let sizes = |p: &Project| (p.video_tracks.len(), p.audio_tracks.len());
        assert_eq!(sizes(&p), (2, 1));
        // A sound below the last one: a new track, under its name. Above the first: it stays.
        move_tracks(&mut p, &[sound, low], Kind::Audio, 1, &name);
        assert_eq!((at(&p, sound), at(&p, low), sizes(&p), p.audio_tracks[1].name.as_str()), (1, 0, (2, 2), "Track 2"));
        move_tracks(&mut p, &[sound], Kind::Audio, -5, &name);
        assert_eq!((at(&p, sound), sizes(&p)), (0, (2, 2)));
        // Two pictures on two tracks stay one above the other, up and down.
        let first = p.video_tracks[0].id;
        move_tracks(&mut p, &[low, high], Kind::Video, -1, &name);
        assert_eq!((at(&p, low), at(&p, high), sizes(&p)), (0, 1, (3, 2)));
        assert_eq!(p.video_tracks[1].id, first, "the new one is above");
        move_tracks(&mut p, &[low, high], Kind::Video, 2, &name);
        assert_eq!((at(&p, low), at(&p, high), sizes(&p)), (2, 3, (4, 2)));
        assert!(p.validate().is_ok());
    }

    #[test]
    fn velocity_points_keep_their_spacing() {
        let frame = s(1.0 / 30.0);
        let curve = |points: &[(f64, f64)]| Envelope::from_keys(points.iter().map(|(t, v)| Keyframe::at(*t, *v, Curve::Smooth)));
        let to = |points: &[(f64, f64)], from: f64, to: f64| moved_with_edges(&curve(points), s(from), s(to), frame).keys().iter().map(|k| (k.time.seconds() * 1e6).round() / 1e6).collect::<Vec<_>>();
        // Hits at the start, then a steady speed: as they were, however short the clip gets, and
        // however long it gets again.
        let hits = [(0.0, 3.0), (0.2, 0.5), (0.7, 0.5), (0.8, 2.0), (1.1, 1.0)];
        let times = hits.map(|h| h.0);
        for (from, length) in [(10.0, 4.0), (10.0, 1.1), (10.0, 0.75), (0.75, 10.0), (1.1, 10.0)] {
            assert_eq!(to(&hits, from, length), times, "{from} to {length}");
        }
        // A point that holds the speed up to the end stays on the end.
        let held = [&hits[..], &[(10.0, 1.0)]].concat();
        assert_eq!(to(&held, 10.0, 4.0), [&times[..], &[4.0]].concat());
        assert_eq!(to(&held, 10.0, 0.5), [&times[..], &[1.133333]].concat());
        // A ramp that the end reaches goes with it, the steady speed before it gives way…
        let late = [(0.0, 1.0), (6.0, 1.0), (7.0, 4.0), (7.5, 4.0), (8.0, 0.5)];
        assert_eq!(to(&late, 10.0, 9.0), late.map(|k| k.0));
        assert_eq!(to(&late, 10.0, 5.0), [0.0, 3.0, 4.0, 4.5, 5.0]);
        assert_eq!(to(&late, 10.0, 1.0)[2..], [1.033333, 1.533333, 2.033333]);
        assert_eq!(to(&late, 8.0, 11.0), [0.0, 9.0, 10.0, 10.5, 11.0]);
        // …between two ramps too, as long as it lasts longer than they do.
        let both = [(0.0, 3.0), (0.5, 1.0), (7.0, 1.0), (8.0, 3.0)];
        assert_eq!(to(&both, 8.0, 5.0), [0.0, 0.5, 4.0, 5.0]);
        assert_eq!(to(&both, 8.0, 2.0), [0.0, 0.5, 2.0, 3.0]);
        // Steady before the first point: that is where they go.
        assert_eq!(to(&[(6.0, 1.0), (7.0, 4.0)], 10.0, 5.0), [4.0, 5.0]);
        // One ramp over the whole clip: it is cut.
        assert_eq!(to(&[(0.0, 1.0), (8.0, 4.0)], 8.0, 5.0), [0.0, 8.0]);
        // One speed for the whole clip: nothing to move.
        assert_eq!(to(&[(0.0, 2.0)], 10.0, 5.0), [0.0]);
    }

    #[test]
    fn sounds_moved_in_pitch_together_stay_as_far_apart() {
        let (mut p, rt, clock, tone) = project();
        let (v, a) = av_pair(&mut p, &rt, clock, tone, 1.0, 4.0);
        audio_event_mut(&mut p, a).unwrap().media = clock;
        let b = p.new_id();
        p.audio_tracks[0].add(AudioEvent::new(b, tone, s(8.0), s(2.0)));
        // The picture stands for its sound, once.
        assert_eq!(sounds_of(&p, &[v, b, a]), if a < b { [a, b] } else { [b, a] });
        assert!(sounds_of(&p, &[]).is_empty());
        let at = |p: &Project| (audio_event(p, a).unwrap().semitones, audio_event(p, b).unwrap().semitones);
        transpose(&mut p, &[b], 3.0);
        transpose(&mut p, &[a, b], 0.25);
        assert_eq!(at(&p), (0.25, 3.25));
        // The highest one stops at the end of the range, and the other with it.
        transpose(&mut p, &[a, b], 24.0);
        assert_eq!(at(&p), (21.0, 24.0));
        transpose(&mut p, &[a, b], 1.0);
        assert_eq!(at(&p), (21.0, 24.0));
        transpose(&mut p, &[a, b], -12.0);
        assert_eq!(at(&p), (9.0, 12.0));
        // Cut in two, both halves keep it.
        split(&mut p, a, s(3.0));
        assert!(p.audio_tracks.iter().flat_map(|t| &t.events).filter(|e| e.media == clock).all(|e| e.semitones == 9.0));
    }

    #[test]
    fn a_sound_may_keep_its_own_speed() {
        let (mut p, rt, clock, tone) = project();
        let (v, a) = av_pair(&mut p, &rt, clock, tone, 1.0, 4.0);
        audio_event_mut(&mut p, a).unwrap().media = clock;
        video_event_mut(&mut p, v).unwrap().velocity = Some(Envelope::constant(0.5));
        follow_pictures(&mut p);
        assert_together(&p, v, a, 0.0);
        set_follows(&mut p, a, false);
        assert!(audio_event(&p, a).unwrap().at_own_speed());
        assert_eq!(audio_event(&p, a).unwrap().take_offset, Time::ZERO, "still together where the picture starts");
        follow_pictures(&mut p);
        assert!(audio_event(&p, a).unwrap().at_own_speed());
        set_follows(&mut p, a, true);
        assert_together(&p, v, a, 0.0);
        // Alone, it keeps the speed it had; another media in the group never takes it.
        audio_event_mut(&mut p, a).unwrap().group = None;
        video_event_mut(&mut p, v).unwrap().velocity = None;
        follow_pictures(&mut p);
        assert_eq!(audio_event(&p, a).unwrap().velocity, Some(Envelope::constant(0.5)));
        assert_eq!(picture_of(&p, audio_event(&p, a).unwrap()), None);
        // A project from before this setting: its sounds stay as they were.
        let old: AudioEvent = serde_json::from_str(r#"{"id":1,"media":2,"start":0,"length":705600000,"group":3}"#).unwrap();
        assert!(!old.follows && old.pitch == Pitch::Tape && old.velocity.is_none());
        // Opened, they are ready to follow, except where that would change what is heard.
        for (velocity, ready) in [(None, true), (Some(Envelope::constant(0.5)), false)] {
            video_event_mut(&mut p, v).unwrap().velocity = velocity;
            let group = video_event(&p, v).unwrap().group;
            let e = audio_event_mut(&mut p, a).unwrap();
            (e.group, e.velocity, e.follows, e.pitch) = (group, None, false, Pitch::Tape);
            p.sounds_follow = false;
            adopt_sounds(&mut p);
            let e = audio_event(&p, a).unwrap();
            assert_eq!((e.follows, e.pitch == Pitch::Kept, e.at_own_speed()), (ready, ready, true));
        }
        // In a project of today, the same settings were chosen: they stay.
        (video_event_mut(&mut p, v).unwrap().velocity, audio_event_mut(&mut p, a).unwrap().pitch) = (None, Pitch::Tape);
        let mut again: Project = serde_json::from_str(&serde_json::to_string(&p).unwrap()).unwrap();
        adopt_sounds(&mut again);
        assert_eq!(again, p);
        assert!(!audio_event(&again, a).unwrap().follows);
        // And a new one comes back from its file as it was.
        let new = audio_event(&p, a).unwrap();
        assert_eq!(&serde_json::from_str::<AudioEvent>(&serde_json::to_string(new).unwrap()).unwrap(), new);
    }

    #[test]
    fn a_group_stretches_as_far_as_each_of_its_clips_can() {
        let (mut p, rt, clock, _) = project();
        let [long, short, before] = [10.0, 12.0, 1.0].map(|t| place_media(&mut p, &rt, clock, s(t), 0, 0)[0]);
        for (id, length) in [(long, 5.0), (short, 0.2), (before, 2.0)] {
            let e = video_event_mut(&mut p, id).unwrap();
            (e.length, e.group) = (s(length), Some(Id(77)));
        }
        // To a tenth: the short clip would be shorter than a frame.
        let mut small = p.clone();
        stretch(&mut small, long, false, s(10.5), s(0.04));
        assert_eq!([long, short].map(|id| video_event(&small, id).unwrap().length), [s(1.0), s(0.04)]);
        // Twice as long from the end: the first clip stops at zero, and the others with it.
        stretch(&mut p, long, true, s(5.0), s(0.04));
        let of = |id| video_event(&p, id).unwrap();
        assert_eq!((of(before).start, of(long).end()), (Time::ZERO, s(15.0)));
        assert!((of(before).length.seconds() / 2.0 - of(long).length.seconds() / 5.0).abs() < 1e-6);
    }

    #[test]
    fn a_clip_alone_in_its_group_is_cut_in_two_clips() {
        let (mut p, rt, clock, _) = project();
        let id = place_media(&mut p, &rt, clock, s(2.0), 0, 0)[0];
        video_event_mut(&mut p, id).unwrap().group = Some(Id(77));
        let parts = split_all(&mut p, id, &[s(3.0), s(4.0), s(3.0), s(1.0), s(30.0)]);
        let starts: Vec<Time> = parts.iter().map(|id| video_event(&p, *id).unwrap().start).collect();
        assert_eq!(starts, [s(4.0), s(3.0)]);
        move_by(&mut p, &parts[..1], s(5.0));
        assert_eq!([id, parts[1]].map(|id| video_event(&p, id).unwrap().start), [s(2.0), s(3.0)]);
    }

    #[test]
    fn stretching_keeps_masks_on_what_they_surround() {
        use rveg_core::window::{Motion, Window, WindowKind, WindowShape};
        let (mut p, rt, clock, tone) = project();
        let (v, _) = av_pair(&mut p, &rt, clock, tone, 0.0, 4.0);
        let x = |x: f32| WindowShape { x, width: 0.2, height: 0.2, ..WindowShape::default() };
        let track = |a: f32, b: f32| Envelope::from_keys([Keyframe::at(0.0, Motion { x: a, ..Motion::IDENTITY }, Curve::Linear), Keyframe::at(4.0, Motion { x: b, ..Motion::IDENTITY }, Curve::Linear)]);
        let window = Window { shape: Envelope::from_keys([Keyframe::at(0.0, x(0.0), Curve::Linear), Keyframe::at(2.0, x(0.4), Curve::Linear)]), track: Some(track(0.0, 0.1)), ..Window::new(WindowKind::Ellipse) };
        let place = |p: &Project, t: f64| {
            let e = video_event(p, v).unwrap();
            [e.fx[0].mask[0].shape_at(s(t)).x, e.grade.as_ref().unwrap().layers[0].windows[0].shape_at(s(t)).x]
        };
        let e = video_event_mut(&mut p, v).unwrap();
        e.fx = vec![rveg_core::PluginRef { mask: vec![window.clone()], ..rveg_core::PluginRef::new("rveg.invert", Default::default()) }];
        let layer = rveg_video::secondary::Layer { windows: vec![window], ..Default::default() };
        e.grade = Some(rveg_video::color::Grade { layers: vec![layer], ..Default::default() });
        let before = place(&p, 1.0);
        // Twice as long: what was seen at 1 s is now at 2 s, its masks too.
        stretch(&mut p, v, false, s(8.0), s(0.1));
        let after = place(&p, 2.0);
        assert!(before.iter().zip(after).all(|(a, b)| (a - b).abs() < 1e-5 && *a > 0.2), "{before:?} {after:?}");
    }

    #[test]
    fn envelope_keys_move_together_and_keep_their_order() {
        let frame = s(0.1);
        let mut env = Envelope::from_keys([Keyframe::at(0.0, 0.0f32, Curve::Linear), Keyframe::at(1.0, 0.5, Curve::Linear), Keyframe::at(2.0, 1.0, Curve::Linear), Keyframe::at(3.0, 0.2, Curve::Linear)]);
        // Two keys 2 s later: they stop a frame before the next key, together.
        assert_eq!(move_keys(&mut env, &[1, 2], s(2.0), |v| v + 0.25, frame), s(0.9));
        let times: Vec<Time> = env.keys().iter().map(|k| k.time).collect();
        assert_eq!(times, [s(0.0), s(1.9), s(2.9), s(3.0)]);
        assert_eq!(env.keys()[1].value, 0.75);
        // A first key at 0 keeps its time; only its value changes.
        assert_eq!(move_keys(&mut env, &[0, 1], s(-5.0), |v| v - 0.5, frame), s(-1.8));
        assert_eq!((env.keys()[0].time, env.keys()[0].value), (Time::ZERO, -0.5));
        assert_eq!(env.keys()[1].time, s(0.1));
        // Removing them all leaves one.
        remove_keys(&mut env, &[3, 0, 1, 2]);
        assert_eq!(env.keys().len(), 1);
    }

    #[test]
    fn transitions_go_on_the_edit_points_of_a_selection() {
        let (mut p, rt, cut) = cut_clock();
        let frame = p.settings.frame_rate.frame_duration();
        let clock = video_event(&p, cut.outgoing).unwrap().media;
        // A third clip, alone after a gap.
        let third = place_media(&mut p, &rt, clock, s(10.0), 0, 0)[0];
        video_event_mut(&mut p, third).unwrap().length = s(2.0);
        let (a, b) = (cut.outgoing, cut.incoming);
        assert_eq!(edit_points(&p, &[b]), [EditPoint::Cut(cut), EditPoint::Tail(b)]);
        assert_eq!(edit_points(&p, &[b, a]), [EditPoint::Cut(cut), EditPoint::Tail(b), EditPoint::Head(a)], "each point once");
        assert_eq!(edit_points(&p, &[third]), [EditPoint::Head(third), EditPoint::Tail(third)]);
        assert_eq!(track_cuts(&p, 0), [EditPoint::Cut(cut)], "free ends are not cuts");
        assert_eq!((free_end(&p, a, true), free_end(&p, a, false)), (Some(EditPoint::Head(a)), None));
        assert_eq!(transition_span(&p, &rt, EditPoint::Tail(third), s(1.0), frame), Some((s(11.0), s(12.0))), "what a drop would cover");

        let push = || Some(PluginRef::new("rveg.push", Default::default()));
        let spans: Vec<_> = edit_points(&p, &[a, b]).into_iter().map(|point| put_transition(&mut p, &rt, point, push(), s(1.0), frame)).collect();
        assert_eq!(spans, [Some((s(0.0), s(1.0))), Some((s(3.5), s(4.5))), Some((s(7.0), s(8.0)))]);
        let (ea, eb) = (video_event(&p, a).unwrap(), video_event(&p, b).unwrap());
        assert_eq!((ea.fade_in.length, ea.fade_in_transition.clone()), (s(1.0), push()), "from black, by the fade-in");
        assert_eq!((eb.fade_out.length, eb.fade_out_transition.clone()), (s(1.0), push()), "to black, by the fade-out");
        assert_eq!(eb.transition, push());
        // The cut is now an overlap: back to a crossfade.
        let overlap = EditPoint::Overlap { outgoing: a, incoming: b };
        assert_eq!(track_cuts(&p, 0), [overlap]);
        assert_eq!(edit_points(&p, &[b])[0], overlap);
        assert_eq!(put_transition(&mut p, &rt, overlap, None, s(1.0), frame), Some((s(3.5), s(4.5))));
        assert_eq!(video_event(&p, b).unwrap().transition, None);
        // A fade that is already there keeps its length; a short clip gets half of itself.
        video_event_mut(&mut p, third).unwrap().fade_in = Fade::new(s(0.3), Curve::Linear);
        assert_eq!(put_transition(&mut p, &rt, EditPoint::Head(third), push(), s(1.0), frame), Some((s(10.0), s(10.3))));
        video_event_mut(&mut p, third).unwrap().length = s(0.5);
        let (start, end) = put_transition(&mut p, &rt, EditPoint::Tail(third), push(), s(1.0), frame).unwrap();
        assert_eq!((end, end - start), (s(10.5), Time(7 * frame.0)), "half the clip, in whole frames");
        assert!(p.validate().is_ok());
    }
}
