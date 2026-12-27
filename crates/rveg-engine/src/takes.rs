//! Takes: several versions of a shot in one clip, to compare them in place and keep the best.
//!
//! What is done to a clip stays whichever of its takes plays: its cuts, its speed, its effects, its
//! colors, its fades, its transitions. Only what depends on the picture goes with the take that
//! shows it ([`Own`]): its frame (Pan/Crop), its stabilization, what the masks follow.
//!
//! The clip itself says what plays, so everything that draws, plays or edits it goes on without
//! knowing that there are others. Those are kept by how much later they start ([`Take::later`]): a
//! clip trimmed or cut is so in all of them. A picture and its sounds change together: their takes
//! have the same numbers.

use std::collections::HashSet;

use rveg_core::{Time, tr};
use rveg_video::pancrop::PanCrop;
use rveg_video::stabilize::Stabilize;

use crate::edit::{self, Kind};
use crate::model::{AudioEvent, AudioTrack, Id, Own, OwnTrack, Project, Take, Takes, VideoEvent, VideoTrack};
use crate::pieces::{self, Piece};
use crate::runtime::Runtime;
use crate::slots;

/// A take, to be shown in a list.
#[derive(Clone, Debug, PartialEq)]
pub struct Shown {
    pub id: Id,
    pub name: String,
    /// The media that makes the difference: its sound when only that changes.
    pub media: Id,
    /// Where it starts in it.
    pub from: Time,
    pub playing: bool,
}

/// Why something does not become a take of a clip.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum Refusal {
    /// The media is not in the project, or still being opened, or would show itself.
    NotReady,
    /// A clip without sound, and a take that only has that; or the reverse.
    NoPicture,
    NoSound,
}

/// What [`play`] changed.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Played {
    pub changed: bool,
    /// The clips whose picture has to be analyzed again to be stabilized.
    pub analyze: Vec<Id>,
}

/// A clip of a group, as seen from here.
struct Face {
    id: Id,
    media: Id,
    takes: Vec<Id>,
    stream: usize,
    span: (Time, Time),
}

impl Face {
    fn like(&self, other: &Face) -> bool {
        if self.takes.is_empty() && other.takes.is_empty() { self.media == other.media } else { self.takes.iter().any(|t| other.takes.contains(t)) }
    }

    fn with(&self, other: &Face) -> Time {
        self.span.1.min(other.span.1) - self.span.0.max(other.span.0)
    }
}

fn ids(takes: &Option<Takes>) -> Vec<Id> {
    takes.iter().flat_map(|t| &t.all).map(|t| t.id).collect()
}

/// The clips that change takes with `id`: the picture first, then its sounds.
pub fn family(p: &Project, id: Id) -> Vec<Id> {
    let of_video = |e: &VideoEvent| Face { id: e.id, media: e.media, takes: ids(&e.takes), stream: 0, span: (e.start, e.end()) };
    let of_audio = |e: &AudioEvent| Face { id: e.id, media: e.media, takes: ids(&e.takes), stream: e.stream, span: (e.start, e.end()) };
    let Some((_, _, group)) = edit::span(p, id) else { return Vec::new() };
    let Some(group) = group else { return vec![id] };
    let videos: Vec<Face> = p.video_tracks.iter().flat_map(|t| &t.events).filter(|e| e.group == Some(group)).map(of_video).collect();
    let audios: Vec<Face> = p.audio_tracks.iter().flat_map(|t| &t.events).filter(|e| e.group == Some(group)).map(of_audio).collect();
    // Several pictures of the same media in one group: each sound with the one it plays the longest with.
    let picture = |a: &Face| videos.iter().filter(|v| v.like(a)).max_by_key(|v| v.with(a)).map(|v| v.id);
    let own = videos.iter().find(|v| v.id == id).map(|v| v.id).or_else(|| audios.iter().find(|a| a.id == id).and_then(picture));
    let mut sounds: Vec<&Face> = match own {
        Some(v) => audios.iter().filter(|a| picture(a) == Some(v)).collect(),
        None => {
            let me = audios.iter().find(|a| a.id == id);
            audios.iter().filter(|a| a.id == id || me.is_some_and(|me| me.like(a) && picture(a).is_none() && me.with(a) > Time::ZERO)).collect()
        }
    };
    sounds.sort_by_key(|a| a.stream);
    own.into_iter().chain(sounds.into_iter().map(|a| a.id)).collect()
}

fn takes_of(p: &Project, id: Id) -> Option<&Takes> {
    match edit::video_event(p, id) {
        Some(e) => e.takes.as_ref(),
        None => edit::audio_event(p, id)?.takes.as_ref(),
    }
}

fn takes_mut(p: &mut Project, id: Id) -> Option<&mut Option<Takes>> {
    // Looked for twice: a borrow that is returned from one arm lasts through the other.
    if edit::video_event(p, id).is_some() { edit::video_event_mut(p, id).map(|e| &mut e.takes) } else { edit::audio_event_mut(p, id).map(|e| &mut e.takes) }
}

fn offset(p: &Project, id: Id) -> Time {
    edit::video_event(p, id).map(|e| e.take_offset).or_else(|| edit::audio_event(p, id).map(|e| e.take_offset)).unwrap_or(Time::ZERO)
}

/// The takes of the clip `id`, in order. None: it has only what it plays.
pub fn list(p: &Project, id: Id) -> Vec<Shown> {
    let family = family(p, id);
    let Some(first) = family.iter().find_map(|m| takes_of(p, *m)) else { return Vec::new() };
    // What take `t` plays on the clip `m` of the family, and from where.
    let plays = |m: Id, t: Id| {
        let takes = takes_of(p, m)?;
        let line = takes.get(t)?;
        let now = same_as_now(p, m)?;
        Some(if takes.playing == t { (now.media, now.from) } else { (line.media, now.from + line.later) })
    };
    let shown = |t: &Take| {
        // A sound on a picture that stays is told by the sound.
        let own = |m: &&Id| plays(**m, t.id).is_some_and(|(media, _)| first.all.iter().all(|o| o.id == t.id || plays(**m, o.id).is_none_or(|(other, _)| other != media)));
        let (media, from) = family.iter().find(own).or(family.first()).and_then(|m| plays(*m, t.id)).unwrap_or((t.media, Time::ZERO));
        let name = if t.name.is_empty() { p.media_item(media).map_or("?", |m| m.name.as_str()) } else { t.name.as_str() };
        Shown { id: t.id, name: name.to_owned(), media, from: from.max(Time::ZERO), playing: first.playing == t.id }
    };
    first.all.iter().map(shown).collect()
}

/// The clip `e` as it would be with `take`: to show its picture, not framed.
pub fn as_played(e: &VideoEvent, take: Id) -> VideoEvent {
    let mut e = e.clone();
    if let Some(t) = e.takes.as_ref().filter(|t| t.playing != take).and_then(|t| t.get(take)) {
        (e.media, e.camera, e.take_offset) = (t.media, t.camera, e.take_offset + t.later);
    }
    e
}

/// Which of its takes a clip plays, from 1, and how many it has; `None`: it has only one.
pub fn count(takes: &Option<Takes>) -> Option<(usize, usize)> {
    let t = takes.as_ref()?;
    Some((t.all.iter().position(|x| x.id == t.playing)? + 1, t.all.len()))
}

/// The clips of a family have a first take: what they play.
fn begin(p: &mut Project, family: &[Id]) {
    if family.iter().any(|m| takes_of(p, *m).is_some()) {
        return;
    }
    let id = p.new_id();
    for m in family {
        let take = match (edit::video_event(p, *m), edit::audio_event(p, *m)) {
            (Some(e), _) => Take { camera: e.camera, ..Take::new(id, e.media) },
            (_, Some(e)) => Take { stream: e.stream, ..Take::new(id, e.media) },
            _ => continue,
        };
        if let Some(takes) = takes_mut(p, *m) {
            *takes = Some(Takes { playing: id, all: vec![take] });
        }
    }
}

impl Takes {
    /// `take` plays from now on; `leave` writes down what the one that did was.
    fn change(&mut self, take: Id, leave: impl FnOnce(&mut Take)) {
        let by = self.get(take).map_or(Time::ZERO, |t| t.later);
        if let Some(left) = self.all.iter_mut().find(|t| t.id == self.playing) {
            left.later = Time::ZERO;
            leave(left);
        }
        self.all.iter_mut().for_each(|t| t.later -= by);
        self.playing = take;
        if let Some(t) = self.all.iter_mut().find(|t| t.id == take) {
            (t.later, t.own) = (Time::ZERO, None);
        }
    }
}

impl Take {
    pub(crate) fn new(id: Id, media: Id) -> Take {
        Take { id, name: String::new(), media, camera: None, stream: 0, later: Time::ZERO, own: None }
    }
}

/// How far a clip has gone in its media, by the clock of `anchor`, when `m` starts: between a
/// picture and a sound that starts before or after it.
fn between(p: &Project, anchor: Id, m: Id) -> Time {
    let (Some((a, ..)), Some((b, ..))) = (edit::span(p, anchor), edit::span(p, m)) else { return Time::ZERO };
    if a == b {
        return Time::ZERO;
    }
    let at = |t: Time| edit::source_at(p, anchor, t).unwrap_or(0.0);
    Time::from_seconds(at(b - a) - at(Time::ZERO))
}

/// A line of a take for each clip of a family.
struct Line {
    media: Id,
    camera: Option<Id>,
    stream: usize,
    from: Time,
    own: Option<Box<Own>>,
}

/// What waits for `m` is what it plays.
fn same_as_now(p: &Project, m: Id) -> Option<Line> {
    match (edit::video_event(p, m), edit::audio_event(p, m)) {
        (Some(e), _) => Some(Line { media: e.media, camera: e.camera, stream: 0, from: e.take_offset, own: None }),
        (_, Some(e)) => Some(Line { media: e.media, camera: None, stream: e.stream, from: e.take_offset, own: None }),
        _ => None,
    }
}

fn join(p: &mut Project, family: &[Id], name: &str, lines: Vec<Line>) -> Id {
    begin(p, family);
    let id = p.new_id();
    for (m, line) in family.iter().zip(lines) {
        let later = line.from - offset(p, *m);
        if let Some(Some(takes)) = takes_mut(p, *m) {
            takes.all.push(Take { id, name: name.to_owned(), media: line.media, camera: line.camera, stream: line.stream, later, own: line.own });
        }
    }
    id
}

/// Adds `piece` as a take of the clip `id`, named `name` (empty: like its media). What it does not
/// have, picture or sound, stays that of the clip; a sound of the clip it has no counterpart for is
/// silent. It does not play yet. Returns the take.
pub fn add(p: &mut Project, rt: &Runtime, id: Id, piece: &Piece, name: &str) -> Result<Id, Refusal> {
    let family = family(p, id);
    let Some(first) = family.first().copied() else { return Err(Refusal::NotReady) };
    if p.media_item(piece.media).is_none() || !p.can_place(piece.media) || rt.is_opening(piece.media) {
        return Err(Refusal::NotReady);
    }
    let (from, footprint) = pieces::footprint(p, rt, piece);
    let picture = edit::video_event(p, first).is_some();
    match (picture, family.len() > usize::from(picture)) {
        (true, false) if !footprint.video => return Err(Refusal::NoPicture),
        (false, _) if footprint.sounds.is_empty() => return Err(Refusal::NoSound),
        _ => {}
    }
    let still = rt.is_still(piece.media);
    let mut lines = Vec::new();
    for (i, m) in family.iter().enumerate() {
        let from = if still { Time::ZERO } else { from + between(p, first, *m) };
        let line = if picture && i == 0 {
            footprint.video.then_some(Line { media: piece.media, camera: None, stream: 0, from, own: None })
        } else {
            let rank = i - usize::from(picture);
            // Past the last one: a number that no sound of it has.
            let stream = footprint.sounds.get(rank).map_or(rt.sounds(piece.media).len(), |s| s.index);
            (!footprint.sounds.is_empty()).then_some(Line { media: piece.media, camera: None, stream, from, own: None })
        };
        match line.or_else(|| same_as_now(p, *m)) {
            Some(line) => lines.push(line),
            None => return Err(Refusal::NotReady),
        }
    }
    // Told by its sound when it only has that: the picture is that of another take.
    let named = if name.is_empty() && picture && !footprint.video { p.media_item(piece.media).map_or(String::new(), |m| m.name.clone()) } else { name.to_owned() };
    Ok(join(p, &family, &named, lines))
}

impl Own {
    fn of(e: &VideoEvent) -> Own {
        let mut tracks = Vec::new();
        for (i, r) in e.fx.iter().enumerate() {
            for (j, w) in r.mask.iter().enumerate() {
                tracks.extend(w.track.clone().map(|track| OwnTrack { plugin: r.plugin.clone(), at: (i, j), track }));
            }
        }
        for (i, l) in e.grade.iter().flat_map(|g| &g.layers).enumerate() {
            for (j, w) in l.windows.iter().enumerate() {
                tracks.extend(w.track.clone().map(|track| OwnTrack { plugin: String::new(), at: (i, j), track }));
            }
        }
        Own { pan_crop: e.pan_crop.clone(), stabilize: e.stabilize.clone(), tracks, from: e.take_offset, rate: e.playback_rate }
    }

    /// `e`, which shows its picture again, takes it back: on the same pictures, even if the clip was
    /// trimmed or stretched meanwhile.
    fn back_in(self, e: &mut VideoEvent) {
        let rate = if self.rate.is_finite() && self.rate > 0.0 { self.rate } else { 1.0 };
        let pace = e.velocity.as_ref().map_or(1.0, |v| v.value_at(Time::ZERO));
        let gone = (e.take_offset - self.from).seconds() / rate / if pace.abs() < 0.05 { 1.0 } else { pace };
        let (dt, factor) = (Time::from_seconds(-gone), rate / e.playback_rate.max(1e-6));
        let (moved, slower) = (dt.seconds().abs() > 1e-4, (factor - 1.0).abs() > 1e-9);
        let framed = self.pan_crop.map(|pc| if moved { pc.shifted(dt) } else { pc });
        e.pan_crop = framed.map(|pc| if slower { pc.stretched(factor) } else { pc });
        e.stabilize = match (self.stabilize, e.stabilize.take()) {
            // Set otherwise since: as the clip says, with what was seen of this picture.
            (Some(own), Some(now)) => {
                let mut s = Stabilize { first: own.first, fps: own.fps, aspect: own.aspect, path: own.path.clone(), fill: own.fill, ..now };
                if s != own {
                    s.refresh();
                }
                Some(s)
            }
            (None, Some(now)) => Some(Stabilize { path: Vec::new(), ..now }),
            (_, None) => None,
        };
        slots::forget_tracks(e);
        for OwnTrack { plugin, at: (i, j), track } in self.tracks {
            let window = if plugin.is_empty() {
                e.grade.as_mut().and_then(|g| g.layers.get_mut(i)).and_then(|l| l.windows.get_mut(j))
            } else {
                e.fx.get_mut(i).filter(|r| r.plugin == plugin).and_then(|r| r.mask.get_mut(j))
            };
            if let Some(w) = window {
                let track = if moved { track.shifted(dt) } else { track };
                w.track = Some(if slower { track.stretched(factor) } else { track });
            }
        }
    }
}

/// The frame a take starts with: that of the one it follows, without what was made from its pictures.
fn inherited(pc: Option<PanCrop>) -> Option<PanCrop> {
    let mut pc = pc?;
    if pc.on_pictures || pc.follow.is_some() {
        pc.follow = None;
        pc.on_pictures = false;
        pc.set_still(true, Time::ZERO);
    }
    Some(pc)
}

/// `take` plays in the clip `e`; the sizes: those of the picture that was framed, of the new one and
/// of the project. `None`: it does already, or does not exist. `Some(true)`: to be analyzed again.
fn put_video(e: &mut VideoEvent, take: Id, [old, new, out]: [(u32, u32); 3]) -> Option<bool> {
    let next = e.takes.as_ref().filter(|t| t.playing != take)?.get(take)?.clone();
    // The same pictures (only the sound of the take differs): nothing to change in how they are framed.
    let same = next.media == e.media && next.camera == e.camera && next.later == Time::ZERO;
    let own = (!same).then(|| Box::new(Own::of(e)));
    let (media, camera) = (e.media, e.camera);
    if let Some(takes) = &mut e.takes {
        takes.change(take, |t| (t.media, t.camera, t.own) = (media, camera, own));
    }
    (e.media, e.camera) = (next.media, next.camera);
    e.take_offset += next.later;
    if same {
        return Some(false);
    }
    match next.own {
        Some(own) => own.back_in(e),
        None => {
            e.pan_crop = slots::reframed(inherited(e.pan_crop.take()), old, new, out);
            slots::forget_tracks(e);
            e.stabilize.iter_mut().for_each(|s| s.path.clear());
        }
    }
    Some(e.stabilize.as_ref().is_some_and(|s| s.enabled && !s.analyzed()))
}

fn put_audio(e: &mut AudioEvent, take: Id) -> bool {
    let Some(next) = e.takes.as_ref().filter(|t| t.playing != take).and_then(|t| t.get(take)).cloned() else { return false };
    let (media, stream) = (e.media, e.stream);
    if let Some(takes) = &mut e.takes {
        takes.change(take, |t| (t.media, t.stream) = (media, stream));
    }
    (e.media, e.stream) = (next.media, next.stream);
    e.take_offset += next.later;
    true
}

/// The clip `id` plays `take`, with its sounds.
pub fn play(p: &mut Project, rt: &Runtime, id: Id, take: Id) -> Played {
    let mut done = Played::default();
    let out = (p.settings.width, p.settings.height);
    for m in family(p, id) {
        let framed = edit::video_event(p, m).map(|e| {
            let next = e.takes.as_ref().and_then(|t| t.get(take)).map_or(e.media, |t| t.media);
            // A camera of a timeline has its own size.
            let old = if e.camera.is_some() { rt.shown(e).size() } else { slots::size(p, rt, e.media, next) };
            [old, slots::size(p, rt, next, e.media), out]
        });
        if let (Some(sizes), Some(e)) = (framed, edit::video_event_mut(p, m)) {
            let put = put_video(e, take, sizes);
            done.changed |= put.is_some();
            done.analyze.extend((put == Some(true)).then_some(m));
        } else if let Some(e) = edit::audio_event_mut(p, m) {
            done.changed |= put_audio(e, take);
        }
    }
    done
}

/// The next take of the clip `id`, or the one before; after the last, the first.
pub fn next(p: &mut Project, rt: &Runtime, id: Id, back: bool) -> Played {
    let all = list(p, id);
    let Some(i) = all.iter().position(|t| t.playing) else { return Played::default() };
    let to = if back { i + all.len() - 1 } else { i + 1 } % all.len();
    play(p, rt, id, all[to].id)
}

/// Takes `take` away from the clip `id`; if it was playing, the next one does. A clip that has only
/// one left is a clip like any other.
pub fn remove(p: &mut Project, rt: &Runtime, id: Id, take: Id) -> Played {
    let all = list(p, id);
    let mut done = Played::default();
    if all.len() > 1 && all.iter().any(|t| t.id == take && t.playing) {
        let i = all.iter().position(|t| t.id == take).unwrap_or(0);
        done = play(p, rt, id, all[if i + 1 < all.len() { i + 1 } else { i - 1 }].id);
    }
    for m in family(p, id) {
        if let Some(takes) = takes_mut(p, m) {
            takes.iter_mut().for_each(|t| t.all.retain(|x| x.id != take || t.playing == take));
            if takes.as_ref().is_some_and(|t| t.all.len() < 2) {
                *takes = None;
            }
        }
    }
    done
}

/// Only the one that plays is kept.
pub fn keep_playing(p: &mut Project, id: Id) {
    for m in family(p, id) {
        if let Some(takes) = takes_mut(p, m) {
            *takes = None;
        }
    }
}

/// Every clip keeps only what it plays.
pub(crate) fn forget_all(p: &mut Project) {
    p.video_tracks.iter_mut().flat_map(|t| &mut t.events).for_each(|e| e.takes = None);
    p.audio_tracks.iter_mut().flat_map(|t| &mut t.events).for_each(|e| e.takes = None);
}

pub fn rename(p: &mut Project, id: Id, take: Id, name: &str) {
    for m in family(p, id) {
        if let Some(Some(takes)) = takes_mut(p, m) {
            takes.all.iter_mut().filter(|t| t.id == take).for_each(|t| t.name = name.trim().to_owned());
        }
    }
}

/// The clips `ids` become the takes of the first of them, which goes on playing; the others leave the
/// timeline. The first is the one that starts the earliest, the one on top if several do; one with a
/// picture before a sound. Returns it. `None`: there are not two clips to put together.
pub fn stack(p: &mut Project, rt: &Runtime, ids: &[Id]) -> Option<Id> {
    let mut families: Vec<Vec<Id>> = Vec::new();
    for id in ids {
        if !families.iter().any(|f| f.contains(id)) {
            families.extend(Some(family(p, *id)).filter(|f| !f.is_empty()));
        }
    }
    let place = |p: &Project, f: &[Id]| {
        let at = edit::locate(p, f[0])?;
        Some((at.kind != Kind::Video, edit::span(p, f[0])?.0, at.track))
    };
    families.sort_by_key(|f| place(p, f));
    let (base, others) = families.split_first()?;
    let picture = edit::video_event(p, base[0]).is_some();
    let mut gone: Vec<Id> = Vec::new();
    for f in others {
        let filmed = edit::video_event(p, f[0]).is_some();
        if (picture && !filmed && base.len() == 1) || (!picture && filmed) {
            continue;
        }
        let takes = list(p, f[0]);
        let all: Vec<Option<Id>> = if takes.is_empty() { vec![None] } else { takes.iter().map(|t| Some(t.id)).collect() };
        for take in all {
            // Each of its own takes, as it plays it.
            let mut with = p.clone();
            take.iter().for_each(|t| drop(play(&mut with, rt, f[0], *t)));
            let start = edit::span(&with, f[0]).map_or(Time::ZERO, |s| s.0);
            let mut lines = Vec::new();
            for (i, m) in base.iter().enumerate() {
                let line = if picture && i == 0 {
                    edit::video_event(&with, f[0]).map(|e| Line { media: e.media, camera: e.camera, stream: 0, from: e.take_offset, own: Some(Box::new(Own::of(e))) })
                } else {
                    let sounds = &f[usize::from(filmed)..];
                    let rank = i - usize::from(picture);
                    let of = |m: &Id, stream: Option<usize>| {
                        let e = edit::audio_event(&with, *m)?;
                        // As far from its picture as it was.
                        let from = e.source_time(start - e.start) + between(p, base[0], base[i]);
                        Some(Line { media: e.media, camera: None, stream: stream.unwrap_or(e.stream), from, own: None })
                    };
                    match sounds.get(rank) {
                        Some(m) => of(m, None),
                        None => sounds.first().and_then(|m| of(m, Some(edit::audio_event(&with, *m).map_or(0, |e| rt.sounds(e.media).len())))),
                    }
                };
                lines.extend(line.or_else(|| same_as_now(p, *m)));
            }
            if lines.len() != base.len() {
                continue;
            }
            let shown = take.and_then(|t| takes.iter().find(|x| x.id == t));
            let named = shown.map(|t| t.name.clone()).filter(|_| shown.is_some_and(|t| p.media_item(t.media).is_none_or(|m| m.name != t.name)));
            let sound_only = || (picture && !filmed).then(|| lines.last().and_then(|l| p.media_item(l.media)).map(|m| m.name.clone())).flatten();
            let name = named.or_else(sound_only).unwrap_or_default();
            join(p, base, &name, lines);
        }
        gone.extend(f);
    }
    if gone.is_empty() {
        return None;
    }
    let base = base[0];
    edit::delete(p, &gone);
    Some(base)
}

/// Each of the other takes of the clip `id` becomes a clip of its own, at the same time on the tracks
/// below: the one that plays stays in sight. Returns the clips made.
pub fn spread(p: &mut Project, rt: &Runtime, id: Id) -> Vec<Id> {
    let family = family(p, id);
    let mut made = Vec::new();
    let mut under: Vec<Id> = family.clone();
    for take in list(p, id).into_iter().filter(|t| !t.playing) {
        let group = (family.len() > 1).then(|| p.new_id());
        let mut copies = Vec::new();
        for (m, above) in family.iter().zip(&mut under) {
            let (Some(at), Some(over)) = (edit::locate(p, *m), edit::locate(p, *above)) else { continue };
            let new = p.new_id();
            match at.kind {
                Kind::Video => {
                    let e = VideoEvent { id: new, group, transition: None, transition_keys: Vec::new(), ..p.video_tracks[at.track].events[at.index].clone() };
                    p.video_tracks[at.track].add(e);
                }
                Kind::Audio => {
                    let e = AudioEvent { id: new, group, ..p.audio_tracks[at.track].events[at.index].clone() };
                    p.audio_tracks[at.track].add(e);
                }
            }
            lower(p, new, over.track);
            *above = new;
            copies.push(new);
        }
        if let Some(first) = copies.first() {
            play(p, rt, *first, take.id);
            keep_playing(p, *first);
        }
        made.extend(copies);
    }
    keep_playing(p, id);
    made
}

/// The clip `id` goes to the first track below `from` where nothing plays at that time, otherwise to a
/// new one just below.
fn lower(p: &mut Project, id: Id, from: usize) {
    let (Some(at), Some((start, end, _))) = (edit::locate(p, id), edit::span(p, id)) else { return };
    let crossed = |a: Time, b: Time| b.min(end) > a.max(start);
    let free = |p: &Project, i: usize| match at.kind {
        Kind::Video => p.video_tracks[i].events.iter().all(|e| !crossed(e.start, e.end())),
        Kind::Audio => p.audio_tracks[i].events.iter().all(|e| !crossed(e.start, e.end())),
    };
    let count = if at.kind == Kind::Video { p.video_tracks.len() } else { p.audio_tracks.len() };
    let to = (from + 1..count).find(|i| free(p, *i)).unwrap_or_else(|| {
        let new = p.new_id();
        match at.kind {
            Kind::Video => p.video_tracks.insert(from + 1, VideoTrack { folder: p.video_tracks[from].folder, ..VideoTrack::new(new, &tr!("Video {n}", n = count + 1)) }),
            Kind::Audio => p.audio_tracks.insert(from + 1, AudioTrack { folder: p.audio_tracks[from].folder, ..AudioTrack::new(new, &tr!("Audio {n}", n = count + 1)) }),
        }
        from + 1
    });
    edit::move_to_track(p, id, to);
}

/// The clips whose media goes play another of their takes, if it stays; the takes of these media go.
pub(crate) fn without(video: &mut [VideoTrack], audio: &mut [AudioTrack], gone: impl Fn(Id) -> bool) {
    // A take goes as a whole: the picture and the sounds would not be the same one any more. One that
    // only loses its sound keeps its picture.
    for e in video.iter_mut().flat_map(|t| &mut t.events).filter(|e| gone(e.media)) {
        if let Some(to) = e.takes.as_ref().and_then(|t| t.others().find(|t| !gone(t.media))).map(|t| t.id) {
            put_video(e, to, [(0, 0); 3]);
        }
    }
    let shown: Vec<(Id, Id)> = video.iter().flat_map(|t| &t.events).filter_map(|e| Some((e.group?, e.takes.as_ref()?.playing))).collect();
    for e in audio.iter_mut().flat_map(|t| &mut t.events) {
        let Some(takes) = &e.takes else { continue };
        let with = shown.iter().find(|(g, t)| Some(*g) == e.group && takes.get(*t).is_some()).map(|(_, t)| *t);
        if let Some(to) = with.or_else(|| if gone(e.media) { takes.others().find(|t| !gone(t.media)).map(|t| t.id) } else { None }) {
            put_audio(e, to);
        }
    }
    let all = video.iter_mut().flat_map(|t| &mut t.events).map(|e| &mut e.takes).chain(audio.iter_mut().flat_map(|t| &mut t.events).map(|e| &mut e.takes));
    for takes in all {
        clean(takes, &gone);
    }
}

fn clean(takes: &mut Option<Takes>, gone: &impl Fn(Id) -> bool) -> bool {
    let Some(t) = takes else { return false };
    let before = t.all.len();
    let mut seen = HashSet::new();
    let playing = t.playing;
    t.all.retain(|x| seen.insert(x.id) && (x.id == playing || !gone(x.media)));
    let whole = t.all.len() == before && before > 1 && t.get(playing).is_some();
    if t.all.len() < 2 || t.get(playing).is_none() {
        *takes = None;
    }
    !whole
}

/// The takes whose media is not in the project go. Returns how many clips had some, or takes that do
/// not hold together.
pub(crate) fn tidy(p: &mut Project) -> usize {
    let events = || p.video_tracks.iter().flat_map(|t| &t.events).map(|e| &e.takes).chain(p.audio_tracks.iter().flat_map(|t| &t.events).map(|e| &e.takes));
    if events().all(Option::is_none) {
        return 0;
    }
    let known: HashSet<Id> = p.media.iter().map(|m| m.id).collect();
    let gone = |m: Id| !known.contains(&m);
    let video = p.video_tracks.iter_mut().flat_map(|t| &mut t.events).map(|e| &mut e.takes);
    let audio = p.audio_tracks.iter_mut().flat_map(|t| &mut t.events).map(|e| &mut e.takes);
    video.chain(audio).map(|takes| usize::from(clean(takes, &gone))).sum()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::document::{from_json, to_json};
    use crate::slots::tests::{Bench, s};
    use rveg_core::{Curve, Envelope, Keyframe};
    use rveg_video::CropRect;

    const FRAME: Time = Time(705_600_000 / 30);

    /// A clip of 4 s, from 10 s of a wide recording with the game and the microphone, at 2 s; and
    /// another recording, smaller.
    fn bench() -> (Bench, [Id; 2], Vec<Id>) {
        let mut b = Bench::new();
        let a = b.film("a.mp4", (1920, 1080), 60.0, &["Game", "Mic"]);
        let c = b.film("b.mp4", (1280, 720), 30.0, &["Game", "Mic"]);
        let ids = pieces::place(&mut b.p, &b.rt, &Piece::of(a, Some((s(10.0), s(14.0)))), s(2.0), 0, 0);
        (b, [a, c], ids)
    }

    fn piece(media: Id, from: f64, to: f64) -> Piece {
        Piece::of(media, Some((s(from), s(to))))
    }

    /// What each clip of the family plays: media, number of the sound, start in the media.
    fn now(p: &Project, id: Id) -> Vec<(Id, usize, f64)> {
        let of = |m: &Id| same_as_now(p, *m).map(|l| (l.media, l.stream, (l.from.seconds() * 1000.0).round() / 1000.0));
        family(p, id).iter().filter_map(of).collect()
    }

    #[test]
    fn the_picture_and_its_sounds_change_together_and_come_back() {
        let (mut b, [a, c], ids) = bench();
        assert_eq!(ids.len(), 3);
        assert_eq!(family(&b.p, ids[2]), ids, "from any of them");
        assert!(list(&b.p, ids[0]).is_empty());
        let before = b.p.clone();
        let take = add(&mut b.p, &b.rt, ids[1], &piece(c, 5.0, 12.0), "").unwrap();
        assert_eq!(now(&b.p, ids[0]), [(a, 0, 10.0), (a, 0, 10.0), (a, 1, 10.0)], "it does not play yet");
        assert!(play(&mut b.p, &b.rt, ids[0], take).changed);
        assert_eq!(now(&b.p, ids[0]), [(c, 0, 5.0), (c, 0, 5.0), (c, 1, 5.0)]);
        assert_eq!(edit::span(&b.p, ids[0]), edit::span(&before, ids[0]), "the cut stays");
        let names: Vec<(String, f64, bool)> = list(&b.p, ids[1]).into_iter().map(|t| (t.name, t.from.seconds(), t.playing)).collect();
        assert_eq!(names, [("a.mp4".into(), 10.0, false), ("b.mp4".into(), 5.0, true)]);
        assert!(b.p.validate().is_ok());
        assert_eq!(from_json(&to_json(&b.p)).unwrap(), b.p, "written and read");
        assert!(!play(&mut b.p, &b.rt, ids[0], take).changed, "it already does");
        // All around, and back: as it was.
        assert!(next(&mut b.p, &b.rt, ids[2], false).changed);
        keep_playing(&mut b.p, ids[0]);
        assert_eq!((&b.p.video_tracks, &b.p.audio_tracks), (&before.video_tracks, &before.audio_tracks));
    }

    #[test]
    fn a_clip_trimmed_or_cut_is_so_in_all_its_takes() {
        let (mut b, [a, c], ids) = bench();
        let first = {
            let take = add(&mut b.p, &b.rt, ids[0], &piece(c, 5.0, 12.0), "").unwrap();
            play(&mut b.p, &b.rt, ids[0], take);
            list(&b.p, ids[0])[0].id
        };
        edit::trim_start(&mut b.p, ids[0], s(3.0), FRAME);
        let right = edit::split(&mut b.p, ids[0], s(4.5));
        assert_eq!(now(&b.p, right[0])[0], (c, 0, 7.5));
        play(&mut b.p, &b.rt, right[0], first);
        assert_eq!(now(&b.p, right[0]), [(a, 0, 12.5), (a, 0, 12.5), (a, 1, 12.5)]);
        assert_eq!(now(&b.p, ids[0])[0], (c, 0, 6.0), "each half has its own");
        play(&mut b.p, &b.rt, ids[0], first);
        assert_eq!(now(&b.p, ids[0])[1], (a, 0, 11.0));
        // Slipped: only the one that plays.
        edit::slip(&mut b.p, &b.rt, ids[0], s(2.0));
        assert_eq!(now(&b.p, ids[0])[2], (a, 1, 9.0));
        next(&mut b.p, &b.rt, ids[0], false);
        assert_eq!(now(&b.p, ids[0]), [(c, 0, 6.0), (c, 0, 6.0), (c, 1, 6.0)]);
    }

    #[test]
    fn a_sound_that_starts_before_its_picture_stays_with_it() {
        let (mut b, [_, c], ids) = bench();
        edit::trim_start_one(&mut b.p, ids[0], s(3.0), FRAME);
        let take = add(&mut b.p, &b.rt, ids[0], &piece(c, 5.0, 12.0), "").unwrap();
        play(&mut b.p, &b.rt, ids[0], take);
        assert_eq!(now(&b.p, ids[0]), [(c, 0, 5.0), (c, 0, 4.0), (c, 1, 4.0)]);
    }

    #[test]
    fn what_a_take_does_not_have_stays_that_of_the_clip() {
        let (mut b, [a, _], ids) = bench();
        let voice = b.film("voice.wav", (0, 0), 20.0, &[""]);
        let still = b.film("photo.png", (800, 600), None, &[]);
        let sound = Piece { video: false, ..piece(voice, 1.0, 5.0) };
        let take = add(&mut b.p, &b.rt, ids[0], &sound, "").unwrap();
        play(&mut b.p, &b.rt, ids[0], take);
        // One sound for two: the second is silent.
        assert_eq!(now(&b.p, ids[0]), [(a, 0, 10.0), (voice, 0, 1.0), (voice, 1, 1.0)]);
        assert!(b.rt.sound(voice, 1).is_none());
        assert_eq!(list(&b.p, ids[0])[1].name, "voice.wav");
        // A picture alone: what is heard goes on.
        let photo = add(&mut b.p, &b.rt, ids[0], &Piece::whole(still), "").unwrap();
        play(&mut b.p, &b.rt, ids[0], photo);
        assert_eq!(now(&b.p, ids[0]), [(still, 0, 0.0), (voice, 0, 1.0), (voice, 1, 1.0)]);
        // Neither one without the other.
        let alone = pieces::place(&mut b.p, &b.rt, &Piece::whole(still), s(20.0), 0, 0)[0];
        assert_eq!(add(&mut b.p, &b.rt, alone, &sound, ""), Err(Refusal::NoPicture));
        let heard = pieces::place(&mut b.p, &b.rt, &sound, s(20.0), 0, 0)[0];
        assert_eq!(add(&mut b.p, &b.rt, heard, &Piece::whole(still), ""), Err(Refusal::NoSound));
        assert_eq!(add(&mut b.p, &b.rt, heard, &Piece::whole(Id(9_999)), ""), Err(Refusal::NotReady));
    }

    #[test]
    fn each_take_keeps_its_frame_on_its_pictures() {
        let (mut b, [_, c], ids) = bench();
        let small = CropRect { width: 960.0, height: 540.0, ..CropRect::full(1920, 1080) };
        let keys = vec![Keyframe::new(s(1.0), CropRect::full(1920, 1080), Curve::Linear), Keyframe::new(s(3.0), small, Curve::Linear)];
        edit::video_event_mut(&mut b.p, ids[0]).unwrap().pan_crop = Some(PanCrop::new(Envelope::from_keys(keys)));
        let framed = |p: &Project| edit::video_event(p, ids[0]).unwrap().pan_crop.clone().unwrap().frame;
        let before = framed(&b.p);
        let take = add(&mut b.p, &b.rt, ids[0], &piece(c, 5.0, 12.0), "").unwrap();
        play(&mut b.p, &b.rt, ids[0], take);
        // The first time, that of the clip, at the size of this picture.
        assert_eq!(framed(&b.p).keys()[1].value.width, 640.0);
        edit::video_event_mut(&mut b.p, ids[0]).unwrap().pan_crop = None;
        // Trimmed by a second meanwhile: the keyframes are on the same pictures.
        edit::trim_start(&mut b.p, ids[0], s(3.0), FRAME);
        next(&mut b.p, &b.rt, ids[0], false);
        let after = framed(&b.p);
        assert_eq!(after.keys()[1].value, before.keys()[1].value);
        assert!((after.keys()[1].time - s(2.0)).seconds().abs() < 1e-6, "{:?}", after.keys()[1].time);
        next(&mut b.p, &b.rt, ids[0], true);
        assert_eq!(edit::video_event(&b.p, ids[0]).unwrap().pan_crop, None, "and this one its own");
    }

    #[test]
    fn clips_become_takes_and_takes_become_clips() {
        let (mut b, [a, c], ids) = bench();
        let other = pieces::place(&mut b.p, &b.rt, &piece(c, 8.0, 10.0), s(6.0), 0, 0);
        let third = pieces::place(&mut b.p, &b.rt, &piece(a, 40.0, 43.0), s(8.0), 0, 0);
        assert_eq!(stack(&mut b.p, &b.rt, &[third[0], ids[1], other[2], other[0]]), Some(ids[0]));
        assert_eq!(b.p.video_tracks[0].events.len(), 1);
        assert_eq!(b.p.audio_tracks.iter().map(|t| t.events.len()).sum::<usize>(), 2);
        let of = |p: &Project| list(p, ids[0]).into_iter().map(|t| (t.media, t.from.seconds(), t.playing)).collect::<Vec<_>>();
        assert_eq!(of(&b.p), [(a, 10.0, true), (c, 8.0, false), (a, 40.0, false)]);
        assert_eq!(stack(&mut b.p, &b.rt, &[ids[0], ids[1]]), None, "one clip is not two");
        next(&mut b.p, &b.rt, ids[0], false);
        assert_eq!(now(&b.p, ids[0]), [(c, 0, 8.0), (c, 0, 8.0), (c, 1, 8.0)]);
        // Stacked again with one more: all the takes come.
        let last = pieces::place(&mut b.p, &b.rt, &piece(c, 1.0, 3.0), s(0.0), 0, 0);
        let mut again = b.p.clone();
        assert_eq!(stack(&mut again, &b.rt, &[last[0], ids[0]]), Some(last[0]));
        assert_eq!(list(&again, last[0]).len(), 4);

        let made = spread(&mut b.p, &b.rt, ids[0]);
        assert_eq!(made.len(), 6);
        assert!(list(&b.p, ids[0]).is_empty());
        let shown: Vec<Vec<(Id, usize, f64)>> = [ids[0], made[0], made[3]].iter().map(|id| now(&b.p, *id)).collect();
        assert_eq!(shown, [vec![(c, 0, 8.0), (c, 0, 8.0), (c, 1, 8.0)], vec![(a, 0, 10.0), (a, 0, 10.0), (a, 1, 10.0)], vec![(a, 0, 40.0), (a, 0, 40.0), (a, 1, 40.0)]]);
        let rows: Vec<usize> = [ids[0], made[0], made[3]].iter().map(|id| edit::locate(&b.p, *id).unwrap().track).collect();
        assert_eq!(rows, [0, 1, 2], "below, in their order");
        assert!(b.p.validate().is_ok());
    }

    #[test]
    fn a_take_or_its_media_can_go() {
        let (mut b, [a, c], ids) = bench();
        let take = add(&mut b.p, &b.rt, ids[0], &piece(c, 5.0, 12.0), "Best").unwrap();
        play(&mut b.p, &b.rt, ids[0], take);
        rename(&mut b.p, ids[1], take, " The one ");
        assert_eq!(list(&b.p, ids[0])[1].name, "The one");
        let mut one = b.p.clone();
        remove(&mut one, &b.rt, ids[0], take);
        assert_eq!(now(&one, ids[0]), [(a, 0, 10.0), (a, 0, 10.0), (a, 1, 10.0)]);
        assert!(one.video_tracks[0].events[0].takes.is_none(), "a clip like any other");
        // Its media leaves the project: the clip stays, with the other take.
        assert_eq!(crate::sounds::uses(&b.p, a), 3);
        crate::timelines::remove_media(&mut b.p, &[c]);
        assert_eq!(now(&b.p, ids[0]), [(a, 0, 10.0), (a, 0, 10.0), (a, 1, 10.0)]);
        assert!(b.p.video_tracks[0].events[0].takes.is_none());
        crate::timelines::remove_media(&mut b.p, &[a]);
        assert!(b.p.video_tracks[0].events.is_empty());
    }

    #[test]
    fn two_halves_in_one_group_change_each_on_its_own() {
        let (mut b, [a, c], ids) = bench();
        let take = add(&mut b.p, &b.rt, ids[0], &piece(c, 5.0, 12.0), "").unwrap();
        edit::split(&mut b.p, ids[0], s(4.0));
        let all: Vec<Id> = b.p.video_tracks[0].events.iter().map(|e| e.id).chain(b.p.audio_tracks.iter().flat_map(|t| &t.events).map(|e| e.id)).collect();
        let group = Some(b.p.new_id());
        for id in all {
            edit::video_event_mut(&mut b.p, id).into_iter().for_each(|e| e.group = group);
            edit::audio_event_mut(&mut b.p, id).into_iter().for_each(|e| e.group = group);
        }
        play(&mut b.p, &b.rt, ids[0], take);
        let media: Vec<Id> = b.p.video_tracks[0].events.iter().map(|e| e.media).chain(b.p.audio_tracks[0].events.iter().map(|e| e.media)).collect();
        assert_eq!(media, [c, a, c, a]);
    }
}
