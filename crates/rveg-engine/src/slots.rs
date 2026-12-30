//! The places of a montage: another media can take the place of a clip, and everything else stays
//! as it is — the cuts, the speed, the effects, the transitions, what falls on the music.
//!
//! Every montage has places: the clips that come from files. Those that show the same passage (the
//! two halves of a cut clip, a copy blurred behind it, a replay) form one, filled together. In a
//! template ([`crate::template`]) the places are written down ([`InSlot`]), and may be empty: a card
//! with a number.

use std::collections::{HashMap, HashSet};

use rveg_core::params::values;
use rveg_core::{PluginRef, Time, VelocityMap, tr};
use rveg_video::generator::SLOT_ID;
use rveg_video::pancrop::{CropRect, PanCrop};

use crate::attaching::{self, Thing};
use crate::beats;
use crate::edit::{self, MAX_RATE, MIN_RATE};
use crate::model::{BlendMode, Id, InSlot, MediaItem, MediaSource, Project, VideoEvent};
use crate::runtime::Runtime;
use crate::streams;

/// A media too short for its place is slowed down to this at most; beyond, it starts again.
pub const SLOWEST: f64 = 0.5;

/// The longest side of the card of an empty place, in pixels.
const CARD: u32 = 960;

/// A place of the montage.
#[derive(Clone, Debug, PartialEq)]
pub struct Slot {
    /// Its clips, in the order of the timeline.
    pub clips: Vec<Id>,
    pub media: Id,
    pub start: Time,
    pub end: Time,
    /// What it plays of its media, in seconds.
    pub plays: (f64, f64),
    /// Nothing was chosen for it yet.
    pub empty: bool,
    /// Its media belongs to the montage: a logo, a texture.
    pub stays: bool,
}

impl Slot {
    /// The seconds of footage it goes through.
    pub fn needs(&self) -> f64 {
        self.plays.1 - self.plays.0
    }
}

/// The lowest and the highest position a clip plays in its media, in seconds.
pub(crate) fn played(e: &VideoEvent) -> (f64, f64) {
    let Some(env) = &e.velocity else {
        let from = e.take_offset.seconds();
        return (from, from + e.playback_rate * e.length.seconds());
    };
    let map = VelocityMap::new(env.clone());
    // It only turns back where the speed is below zero.
    let parts = if env.keys().iter().any(|k| k.value < 0.0) { 64 } else { 1 };
    let at = |k: i32| e.take_offset.seconds() + e.playback_rate * map.source_offset(e.length.scale(f64::from(k) / f64::from(parts)));
    (0..=parts).map(at).fold((f64::INFINITY, f64::NEG_INFINITY), |(a, b), t| (a.min(t), b.max(t)))
}

/// Can another media take the place of this one? A file, or an empty place: not a title, nor a
/// color.
fn replaceable(m: &MediaItem) -> bool {
    matches!(m.source, MediaSource::File { .. }) || m.is_empty_slot()
}

/// Whether `media` belongs to the montage rather than giving its place: as it was said
/// ([`MediaItem::stays`]), or by what it is — a picture laid over the others.
pub fn staying(p: &Project, rt: &Runtime, media: Id) -> bool {
    let Some(m) = p.media_item(media) else { return false };
    if let Some(stays) = m.stays {
        return stays;
    }
    if m.is_empty_slot() {
        return false;
    }
    let mine = || p.video_tracks.iter().enumerate().flat_map(|(n, t)| t.events.iter().filter(|e| e.media == media).map(move |e| (n, t, e)));
    // A texture, a light leak: mixed with what is below it.
    if mine().next().is_some() && mine().all(|(_, t, e)| t.blend != BlendMode::SourceAlpha || e.blend != BlendMode::SourceAlpha) {
        return true;
    }
    if !rt.is_still(media) {
        return false;
    }
    // A logo: a still picture above other ones most of the time.
    let (mut over, mut all) = (Time::ZERO, Time::ZERO);
    for (n, _, e) in mine() {
        let below = p.video_tracks[n + 1..].iter().flat_map(|t| &t.events).filter(|o| o.media != media && p.media_item(o.media).is_some_and(replaceable));
        let mut spans: Vec<(Time, Time)> = below.map(|o| (o.start.max(e.start), o.end().min(e.end()))).filter(|(a, b)| b > a).collect();
        spans.sort();
        let mut reached = e.start;
        for (a, b) in spans {
            over += (b - a.max(reached)).max(Time::ZERO);
            reached = reached.max(b);
        }
        all += e.length;
    }
    over > all.scale(0.5)
}

/// The places of the montage, in the order of the timeline.
pub fn all(p: &Project, rt: &Runtime) -> Vec<Slot> {
    struct Clip {
        id: Id,
        media: Id,
        slot: Option<Id>,
        start: Time,
        end: Time,
        plays: (f64, f64),
        ends: (f64, f64),
    }
    let media: HashMap<Id, &MediaItem> = p.media.iter().filter(|m| replaceable(m)).map(|m| (m.id, m)).collect();
    let mut clips: Vec<Clip> = Vec::new();
    for e in p.video_tracks.iter().flat_map(|t| &t.events).filter(|e| media.contains_key(&e.media)) {
        let ends = (e.take_offset.seconds(), e.source_seconds(e.length));
        clips.push(Clip { id: e.id, media: e.media, slot: e.slot.map(|s| s.id), start: e.start, end: e.end(), plays: played(e), ends });
    }
    // Which clips go together.
    let mut root: Vec<usize> = (0..clips.len()).collect();
    fn find(root: &mut [usize], mut i: usize) -> usize {
        while root[i] != i {
            root[i] = root[root[i]];
            i = root[i];
        }
        i
    }
    let join = |root: &mut Vec<usize>, a: usize, b: usize| {
        let (a, b) = (find(root, a), find(root, b));
        root[a.max(b)] = a.min(b);
    };
    let mut named: HashMap<Id, usize> = HashMap::new();
    let mut loose: HashMap<Id, Vec<usize>> = HashMap::new();
    for (i, c) in clips.iter().enumerate() {
        // The card of an empty place is its own.
        let name = c.slot.or_else(|| media[&c.media].is_empty_slot().then_some(c.media));
        match name {
            Some(name) => match named.get(&name) {
                Some(first) => join(&mut root, *first, i),
                None => drop(named.insert(name, i)),
            },
            None => loose.entry(c.media).or_default().push(i),
        }
    }
    let frame = p.settings.frame_rate.frame_duration();
    for mut same in loose.into_values() {
        // The passage goes on from one to the next: a clip that was cut.
        same.sort_by_key(|i| clips[*i].start);
        for &i in &same {
            let at = clips[i].end;
            let from = same.partition_point(|j| clips[*j].start < at - frame);
            let next = same[from..].iter().take_while(|j| clips[**j].start <= at + frame);
            for &j in next.filter(|j| **j != i && (clips[**j].ends.0 - clips[i].ends.1).abs() < 0.1) {
                join(&mut root, i, j);
            }
        }
        // The same passage twice: a layer behind it, a replay.
        same.sort_by(|a, b| clips[*a].plays.0.total_cmp(&clips[*b].plays.0));
        for (n, &i) in same.iter().enumerate() {
            let (a, b) = clips[i].plays;
            for &j in same[n + 1..].iter().take_while(|j| clips[**j].plays.0 < b) {
                let (c, d) = clips[j].plays;
                if b.min(d) - c.max(a) >= 0.5 * (b - a).min(d - c) {
                    join(&mut root, i, j);
                }
            }
        }
    }
    let mut slots: HashMap<usize, Slot> = HashMap::new();
    let mut stays: HashMap<Id, bool> = HashMap::new();
    let mut order: Vec<usize> = (0..clips.len()).collect();
    order.sort_by_key(|i| (clips[*i].start, *i));
    for i in order {
        let c = &clips[i];
        let slot = slots.entry(find(&mut root, i)).or_insert_with(|| Slot {
            clips: Vec::new(),
            media: c.media,
            start: c.start,
            end: c.end,
            plays: c.plays,
            empty: media[&c.media].is_empty_slot(),
            stays: *stays.entry(c.media).or_insert_with(|| staying(p, rt, c.media)),
        });
        slot.clips.push(c.id);
        slot.end = slot.end.max(c.end);
        slot.plays = (slot.plays.0.min(c.plays.0), slot.plays.1.max(c.plays.1));
    }
    let mut slots: Vec<Slot> = slots.into_values().collect();
    slots.sort_by_key(|s| (s.start, s.clips[0]));
    slots
}

/// The place a clip belongs to, or the one of its picture.
pub fn of_clip(p: &Project, rt: &Runtime, id: Id) -> Option<Slot> {
    let id = edit::audio_event(p, id).and_then(|e| edit::linked_picture(p, e)).unwrap_or(id);
    let e = edit::video_event(p, id)?;
    if !p.media_item(e.media).is_some_and(replaceable) {
        return None;
    }
    all(p, rt).into_iter().find(|s| s.clips.contains(&id))
}

/// The instant of these clips where the best of a media belongs: the clip, and the time in it. The
/// slow motion of a ramp; without one, the beat nearest to the middle.
pub fn hit(p: &Project, clips: &[Id]) -> Option<(Id, Time)> {
    let events: Vec<&VideoEvent> = clips.iter().filter_map(|id| edit::video_event(p, *id)).collect();
    let ramped = |e: &&VideoEvent| {
        let env = e.velocity.as_ref()?;
        const PARTS: i32 = 160;
        let at = |k: i32| e.length.scale(f64::from(k) / f64::from(PARTS));
        let speeds: Vec<f64> = (0..=PARTS).map(|k| env.value_at(at(k)).abs()).collect();
        let (low, high) = speeds.iter().fold((f64::INFINITY, 0.0f64), |(a, b), v| (a.min(*v), b.max(*v)));
        if high - low < 0.15 * high {
            return None;
        }
        let slow = |v: &f64| *v <= low + 0.1 * (high - low);
        let from = speeds.iter().position(slow)?;
        let lasts = speeds[from..].iter().take_while(|v| slow(v)).count() as i32 - 1;
        // It happens as the slow motion begins, and is then seen going on.
        let t = at(from as i32) + (at(from as i32 + lasts) - at(from as i32)).scale(0.3);
        Some((low * e.playback_rate, e.id, t))
    };
    if let Some((_, id, t)) = events.iter().filter_map(ramped).min_by(|a, b| a.0.total_cmp(&b.0)) {
        return Some((id, t));
    }
    let e = events.iter().max_by_key(|e| e.length)?;
    let middle = e.start + e.length.scale(0.5);
    let far = |t: Time| (t - middle).max(middle - t);
    let beat = beats::between(p, e.start, e.end(), &[]).into_iter().map(|b| b.time).min_by_key(|t| far(*t)).filter(|t| far(*t) < e.length.scale(0.3));
    Some((e.id, beat.unwrap_or(middle) - e.start))
}

/// What goes in a place.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Choice {
    pub media: Id,
    /// The passage chosen in it: it starts there.
    pub range: Option<(Time, Time)>,
    /// Its best instant: it falls where the place has its own ([`hit`]).
    pub best: Option<Time>,
}

impl Choice {
    pub fn whole(media: Id) -> Choice {
        Choice { media, range: None, best: None }
    }
}

/// What filling a place did, besides putting the media there.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Filled {
    /// The media is too short: it plays at this fraction of the speed.
    pub slowed: Option<f64>,
    /// Even so it is too short: it starts again.
    pub loops: bool,
    /// The clips had a sound, this media has none.
    pub silent: bool,
    /// Things attached to the media that was there, which stay where they were.
    pub let_go: usize,
    /// Stabilized clips: the new picture has to be analyzed.
    pub analyze: Vec<Id>,
}

/// What of the media `d` seconds long is shown, `needs` seconds being gone through: where it
/// starts, and the fraction of the speed, `slowest` at least.
fn passage(needs: f64, d: Option<f64>, start: Option<f64>, best: Option<f64>, hit: f64, slowest: f64) -> (f64, f64) {
    let Some(d) = d else { return (start.unwrap_or(0.0).max(0.0), 1.0) };
    let slowed = if needs > d + 1e-6 { (d / needs).max(slowest) } else { 1.0 };
    let from = match (best, start) {
        (Some(best), _) => best - hit * slowed,
        (None, Some(start)) => start,
        // Its middle: a clip rarely starts with what matters.
        (None, None) => d / 2.0 - hit * slowed,
    };
    (from.min(d - needs * slowed).max(0.0), slowed)
}

/// The playback rate of a clip that was slowed down by `was`, slowed down by `slowed`.
fn paced(rate: f64, was: f64, slowed: f64) -> f64 {
    (rate / was * slowed).clamp(MIN_RATE, MAX_RATE)
}

/// Puts a media in the place made of `clips`: the same cuts, speed, effects and transitions with
/// another picture, and its sound where there was one. `None`: nothing done (no such clips, or the
/// picture of this media is not there yet).
pub fn fill(p: &mut Project, rt: &Runtime, clips: &[Id], choice: &Choice) -> Option<Filled> {
    let events: Vec<VideoEvent> = clips.iter().filter_map(|id| edit::video_event(p, *id).cloned()).collect();
    let first = events.first()?;
    if p.media_item(choice.media).is_none() || !p.can_place(choice.media) || rt.awaits_picture(choice.media) {
        return None;
    }
    let mut done = Filled::default();
    let old = first.media;
    let was = first.slot.map_or(1.0, |s| s.slowed);
    let (a, b) = events.iter().map(played).fold((f64::INFINITY, f64::NEG_INFINITY), |(a, b), (c, d)| (a.min(c), b.max(d)));
    let hit = hit(p, clips).and_then(|(id, t)| events.iter().find(|e| e.id == id).map(|e| (e.source_seconds(t) - a) / was)).unwrap_or(0.0);
    let needs = (b - a) / was;
    let still = rt.is_still(choice.media);
    let length = rt.duration(choice.media).filter(|_| !still).map(Time::seconds);
    // A clip that is already in slow motion does not go below the slowest there is.
    let least = events.iter().map(|e| e.playback_rate / was).fold(f64::INFINITY, f64::min);
    let slowest = (MIN_RATE / least).clamp(SLOWEST, 1.0);
    let (from, slowed) = passage(needs, length, choice.range.map(|r| r.0.seconds()), choice.best.map(Time::seconds), hit, slowest);
    done.slowed = (slowed < 0.999).then_some(slowed);
    done.loops = length.is_some_and(|d| needs * slowed > d + 0.05);

    let sounds: Vec<Id> = {
        let mut all: Vec<Id> = clips.iter().flat_map(|id| edit::linked_sounds(p, *id)).collect();
        all.sort();
        all.dedup();
        all
    };
    if old != choice.media {
        done.let_go = let_go(p, rt, clips, old);
        // What was taken apart was the sound of the other one.
        crate::apart::put_back(p, rt, clips);
    }
    let sizes = (size(p, rt, old, choice.media), rt.video(choice.media).size());
    let out = (p.settings.width, p.settings.height);
    // Its own from now on: another place may show the same passage of this media.
    let named = first.slot.map_or_else(|| p.new_id(), |s| s.id);
    let moved = |offset: Time| Time::from_seconds((from + (offset.seconds() - a) / was * slowed).max(0.0));
    for id in clips {
        let Some(e) = edit::video_event_mut(p, *id) else { continue };
        e.media = choice.media;
        e.set_offset(if still { Time::ZERO } else { moved(e.take_offset) });
        e.playback_rate = paced(e.playback_rate, was, slowed);
        e.slot = Some(InSlot { id: named, slowed });
        e.pan_crop = reframed(e.pan_crop.take(), sizes.0, sizes.1, out);
        if old != choice.media {
            forget_tracks(e);
            if let Some(s) = e.stabilize.as_mut().filter(|s| s.analyzed()) {
                s.path.clear();
                done.analyze.push(*id);
            }
        }
    }
    let (before, now) = (streams_of(rt, old), streams::of_media(rt, choice.media));
    done.silent = !sounds.is_empty() && now.is_empty() && !before.is_empty();
    for id in sounds {
        let Some(e) = edit::audio_event_mut(p, id) else { continue };
        if old != choice.media {
            let rank = before.iter().position(|s| s.index == e.stream);
            let same_name = rank.and_then(|r| now.iter().find(|s| !s.name.is_empty() && s.name == before[r].name));
            if let Some(s) = same_name.or_else(|| rank.and_then(|r| now.get(r))).or(now.first()) {
                e.stream = s.index;
            }
        }
        e.media = choice.media;
        e.set_offset(moved(e.take_offset));
        e.playback_rate = paced(e.playback_rate, was, slowed);
    }
    drop_card(p, old);
    number_cards(p, rt);
    Some(done)
}

/// The sounds of a media, that of a clip if it has none any more.
fn streams_of(rt: &Runtime, media: Id) -> Vec<streams::Stream> {
    let all = streams::of_media(rt, media);
    if all.is_empty() { vec![streams::Stream::default()] } else { all }
}

/// The size of the picture that was framed: that of the new one when it is not known.
pub(crate) fn size(p: &Project, rt: &Runtime, media: Id, new: Id) -> (u32, u32) {
    match p.media_item(media).map(|m| &m.source) {
        Some(MediaSource::VideoGenerator { width, height, .. }) => (*width, *height),
        _ if rt.is_offline(media) || rt.awaits_picture(media) => rt.video(new).size(),
        _ => rt.video(media).size(),
    }
}

/// The empty place `media` is no longer in the project when nothing plays it.
pub(crate) fn drop_card(p: &mut Project, media: Id) {
    if p.media_item(media).is_some_and(MediaItem::is_empty_slot) && crate::sounds::uses(p, media) == 0 {
        p.media.retain(|m| m.id != media);
    }
}

/// What was attached to a detail of `media` that these clips showed stays where it was; also the
/// frames that followed something in these clips. Returns how many.
fn let_go(p: &mut Project, rt: &Runtime, clips: &[Id], media: Id) -> usize {
    let span = |p: &Project| {
        let of = clips.iter().filter_map(|id| edit::span(p, *id));
        of.fold((Time::MAX, Time::ZERO), |(a, b), (s, e, _)| (a.min(s), b.max(e)))
    };
    let (start, end) = span(p);
    let elsewhere: Vec<(Time, Time)> = p.video_tracks.iter().flat_map(|t| &t.events).filter(|e| e.media == media && !clips.contains(&e.id)).map(|e| (e.start, e.end())).collect();
    let mut gone = 0;
    for thing in attaching::all(p) {
        if thing.attach(p).is_none_or(|a| a.media != media) {
            continue;
        }
        let (from, to) = thing.extent(p);
        let own = matches!(&thing, Thing::Frame(id) if clips.contains(id));
        let carried = |(a, b): &(Time, Time)| *a < to && *b > from;
        if own || from < end && to > start && !elsewhere.iter().any(carried) {
            thing.leave(p, rt, from.max(start));
            gone += 1;
        }
    }
    // A frame that follows by itself, without a cross.
    for id in clips {
        if edit::video_event(p, *id).is_some_and(|e| e.pan_crop.as_ref().is_some_and(|pc| pc.follow.is_some())) {
            Thing::Frame(*id).leave(p, rt, start);
            gone += 1;
        }
        gone += edit::video_event_mut(p, *id).map_or(0, |e| crate::cutout::let_go(e, media));
    }
    gone
}

/// The masks of the clip stay where they are: what they followed is not in the picture any more.
pub(crate) fn forget_tracks(e: &mut VideoEvent) {
    let of_effects = e.fx.iter_mut().flat_map(|r| &mut r.mask);
    let of_layers = e.grade.iter_mut().flat_map(|g| &mut g.layers).flat_map(|l| &mut l.windows);
    of_effects.chain(of_layers).for_each(|w| w.track = None);
}

/// The Pan/Crop of a picture of size `old`, for one of size `new`: the same frame. What filled the
/// frame of the project still does; what was shown whole still is.
pub fn reframed(pan_crop: Option<PanCrop>, old: (u32, u32), new: (u32, u32), out: (u32, u32)) -> Option<PanCrop> {
    let ratio = |(w, h): (u32, u32)| f64::from(w) / f64::from(h.max(1));
    let alike = |a: f64, b: f64| (a / b - 1.0).abs() < 0.01;
    let aspect = ratio(out);
    let full = alike(ratio(old), aspect);
    if pan_crop.is_none() && (!full || alike(ratio(new), aspect)) {
        return None;
    }
    if old == new {
        return pan_crop;
    }
    let mut pc = pan_crop.unwrap_or_else(|| PanCrop::default_for(old, out));
    if alike(ratio(old), ratio(new)) {
        let k = f64::from(new.0) / f64::from(old.0);
        pc.frame.each_value(|r| *r = r.scaled(k));
        return Some(pc);
    }
    // Against the frame that fills the project with this picture, or the one that shows it whole.
    let fills = full || pc.frame.keys().iter().all(|k| k.value.width <= CropRect::fill(old.0, old.1, aspect).width * 1.001);
    let of = |(w, h): (u32, u32)| if fills { CropRect::fill(w, h, aspect) } else { CropRect::fit(w, h, aspect) };
    let (from, to) = (of(old), of(new));
    let along = |center: f64, size: f64, old: f64, resized: f64, new: f64| {
        let (off, room) = (center - old / 2.0, (old - size) / 2.0);
        // The same part of the way to the edge; past the edges, the same part of the frame.
        let moved = if room > 1e-6 && off.abs() <= room * 1.001 { off / room * ((new - resized) / 2.0) } else { off / size.max(1e-9) * resized };
        new / 2.0 + moved
    };
    let size = |(w, h): (u32, u32)| (f64::from(w), f64::from(h));
    let ((ow, oh), (nw, nh)) = (size(old), size(new));
    pc.frame.each_value(|r| {
        let (width, height) = (r.width / from.width * to.width, r.height / from.height * to.height);
        r.center_x = along(r.center_x, r.width, ow, width, nw);
        r.center_y = along(r.center_y, r.height, oh, height, nh);
        (r.width, r.height) = (width, height);
    });
    Some(pc)
}

/// Shows another passage of its media in a place: `dt` later in it. Returns by how much it moved.
pub fn slide(p: &mut Project, rt: &Runtime, clips: &[Id], dt: Time) -> Time {
    let events: Vec<&VideoEvent> = clips.iter().filter_map(|id| edit::video_event(p, *id)).collect();
    let Some(first) = events.first() else { return Time::ZERO };
    let (a, b) = events.iter().map(|e| played(e)).fold((f64::INFINITY, f64::NEG_INFINITY), |(a, b), (c, d)| (a.min(c), b.max(d)));
    let last = rt.duration(first.media).map_or(f64::INFINITY, |d| (d.seconds() - b).max(0.0));
    let dt = Time::from_seconds(dt.seconds().clamp(-a.max(0.0), last));
    // It stays a place of its own, even where another one shows the same passage.
    let place = first.slot.unwrap_or_else(|| InSlot { id: p.new_id(), slowed: 1.0 });
    let mut ids: Vec<Id> = clips.iter().flat_map(|id| edit::linked_sounds(p, *id)).chain(clips.iter().copied()).collect();
    ids.sort();
    ids.dedup();
    for id in ids {
        if let Some(e) = edit::video_event_mut(p, id) {
            e.set_offset((e.take_offset + dt).max(Time::ZERO));
            e.slot = Some(place);
        } else if let Some(e) = edit::audio_event_mut(p, id) {
            e.set_offset((e.take_offset + dt).max(Time::ZERO));
        }
    }
    dt
}

/// The card of an empty place, for a picture of this size.
pub(crate) fn card(p: &mut Project, (w, h): (u32, u32)) -> Id {
    let k = (f64::from(CARD) / f64::from(w.max(h))).min(1.0);
    let side = |n: u32| ((f64::from(n) * k / 2.0).round() as u32 * 2).max(2);
    let generator = PluginRef::new(SLOT_ID, values([("number", 1.0.into()), ("length", 0.0.into())]));
    p.add_media("", MediaSource::VideoGenerator { generator, width: side(w), height: side(h) })
}

/// Empties the place made of `clips`: a card holds it. Its number is to be given by
/// [`number_cards`].
pub fn empty(p: &mut Project, rt: &Runtime, clips: &[Id]) -> Option<Id> {
    let old = edit::video_event(p, *clips.first()?)?.media;
    if p.media_item(old)?.is_empty_slot() {
        return Some(old);
    }
    let (w, h) = size(p, rt, old, old);
    crate::apart::put_back(p, rt, clips);
    let slot = p.new_id();
    let card = card(p, (w, h));
    let (width, _) = size(p, rt, card, card);
    let_go(p, rt, clips, old);
    let events: Vec<VideoEvent> = clips.iter().filter_map(|id| edit::video_event(p, *id).cloned()).collect();
    let was = events[0].slot.map_or(1.0, |s| s.slowed);
    let a = events.iter().map(|e| played(e).0).fold(f64::INFINITY, f64::min);
    let moved = |offset: Time| Time::from_seconds(((offset.seconds() - a) / was).max(0.0));
    let sounds: HashSet<Id> = clips.iter().flat_map(|id| edit::linked_sounds(p, *id)).collect();
    for e in &events {
        let Some(new) = edit::video_event_mut(p, e.id) else { continue };
        new.media = card;
        new.take_offset = moved(e.take_offset);
        new.playback_rate = paced(e.playback_rate, was, 1.0);
        new.slot = Some(InSlot { id: e.slot.map_or(slot, |s| s.id), slowed: 1.0 });
        // The card has the shape of the picture, but for the rounding of its size.
        new.pan_crop = new.pan_crop.take().map(|mut pc| {
            pc.frame.each_value(|r| *r = r.scaled(f64::from(width) / f64::from(w.max(1))));
            pc
        });
        forget_tracks(new);
        if let Some(s) = &mut new.stabilize {
            s.path.clear();
        }
    }
    for id in sounds {
        if let Some(e) = edit::audio_event_mut(p, id) {
            (e.media, e.take_offset, e.playback_rate) = (card, moved(e.take_offset), paced(e.playback_rate, was, 1.0));
        }
    }
    Some(card)
}

/// Writes on the card of each empty place its number on the timeline and the footage it needs. Returns
/// whether anything changed.
pub fn number_cards(p: &mut Project, rt: &Runtime) -> bool {
    if !p.media.iter().any(MediaItem::is_empty_slot) {
        return false;
    }
    let mut changed = false;
    for (n, s) in all(p, rt).into_iter().filter(|s| !s.stays).enumerate().filter(|(_, s)| s.empty) {
        let new = PluginRef::new(SLOT_ID, values([("number", (n as f32 + 1.0).into()), ("length", ((s.needs() * 10.0).ceil() as f32 / 10.0).into())]));
        let Some(m) = p.media.iter_mut().find(|m| m.id == s.media) else { continue };
        let name = tr!("Clip {n}", n = n + 1);
        if m.name != name {
            m.name = name;
            changed = true;
        }
        if let MediaSource::VideoGenerator { generator, .. } = &mut m.source {
            if *generator != new {
                *generator = new;
                changed = true;
            }
        }
    }
    changed
}

#[cfg(test)]
pub(crate) mod tests {
    use std::sync::Arc;

    use super::*;
    use crate::model::{AudioEvent, Fade, ProjectSettings};
    use rveg_audio::AudioBuffer;
    use rveg_audio::source::Clip;
    use rveg_core::{Curve, Envelope, FrameRate, Keyframe};
    use rveg_media::Sound;
    use rveg_video::{Frame, Rgba, VideoSource};

    pub fn s(x: f64) -> Time {
        Time::from_seconds(x)
    }

    /// A recording of this size and length.
    #[derive(Debug)]
    struct Film(u32, u32, Option<f64>, FrameRate);

    impl VideoSource for Film {
        fn is_still(&self) -> bool {
            self.2.is_none()
        }
        fn size(&self) -> (u32, u32) {
            (self.0, self.1)
        }
        fn frame_rate(&self) -> FrameRate {
            self.3
        }
        fn duration(&self) -> Option<Time> {
            self.2.map(s)
        }
        fn frame(&self, _: i64) -> Frame {
            Frame::filled(self.0, self.1, Rgba::WHITE)
        }
    }

    /// A project with files that need not exist.
    pub struct Bench {
        pub p: Project,
        pub rt: Runtime,
    }

    impl Bench {
        pub fn new() -> Bench {
            let p = Project::new(ProjectSettings { width: 1920, height: 1080, frame_rate: FrameRate::FPS_30, ..Default::default() });
            Bench { rt: Runtime::for_project(&p), p }
        }

        pub fn film(&mut self, name: &str, size: (u32, u32), lasts: impl Into<Option<f64>>, sounds: &[&str]) -> Id {
            self.film_at(FrameRate::FPS_30, name, size, lasts, sounds)
        }

        /// The same with that many pictures a second; without a size, it is only a sound.
        pub fn film_at(&mut self, rate: FrameRate, name: &str, size: (u32, u32), lasts: impl Into<Option<f64>>, sounds: &[&str]) -> Id {
            let id = self.p.add_media(name, MediaSource::File { path: format!("Z:/nowhere/{name}").into() });
            self.rt.sync(&self.p);
            let lasts = lasts.into();
            if size != (0, 0) {
                self.rt.set_video(id, Arc::new(Film(size.0, size.1, lasts, rate)));
            } else {
                self.rt.no_video(id);
            }
            let sound = |name: &&str| Sound { audio: Arc::new(Clip { sample_rate: 48_000, data: AudioBuffer::new(1, (lasts.unwrap_or(1.0) * 48_000.0) as usize) }), name: (*name).to_owned(), aside: None };
            self.rt.set_sounds(id, sounds.iter().map(sound).collect());
            id
        }

        pub fn clip(&mut self, track: usize, media: Id, start: f64, length: f64, offset: f64) -> Id {
            while self.p.video_tracks.len() <= track {
                self.p.add_video_track("V");
            }
            let id = self.p.new_id();
            self.p.video_tracks[track].add(VideoEvent::new(id, media, s(start), s(length)).with_take_offset(s(offset)));
            id
        }

        /// The sound of a clip, linked to it.
        pub fn with_sound(&mut self, clip: Id, stream: usize) -> Id {
            if self.p.audio_tracks.is_empty() {
                self.p.add_audio_track("A");
            }
            let (id, group) = (self.p.new_id(), self.p.new_id());
            let e = edit::video_event_mut(&mut self.p, clip).unwrap();
            e.group = Some(group);
            let sound = AudioEvent { stream, take_offset: e.take_offset, group: Some(group), playback_rate: e.playback_rate, velocity: e.velocity.clone(), ..AudioEvent::new(id, e.media, e.start, e.length) };
            self.p.audio_tracks[0].add(sound);
            id
        }

        pub fn video(&self, id: Id) -> &VideoEvent {
            edit::video_event(&self.p, id).unwrap()
        }
    }

    fn slow_in_the_middle() -> Envelope<f64> {
        Envelope::from_keys([Keyframe::at(0.0, 2.0, Curve::Linear), Keyframe::at(0.8, 0.25, Curve::Linear), Keyframe::at(1.4, 0.25, Curve::Linear), Keyframe::at(2.0, 2.0, Curve::Linear)])
    }

    #[test]
    fn a_montage_has_the_places_one_sees() {
        let mut b = Bench::new();
        let (game, other, logo, leak) = (b.film("game.mp4", (1920, 1080), 60.0, &[]), b.film("other.mp4", (1920, 1080), 60.0, &[]), b.film("logo.png", (400, 400), None, &[]), b.film("leak.mp4", (1920, 1080), 10.0, &[]));
        // The logo and a light leak over everything; a blurred copy behind the second clip.
        let mark = b.clip(0, logo, 0.0, 8.0, 0.0);
        let light = b.clip(1, leak, 0.0, 8.0, 0.0);
        b.p.video_tracks[1].blend = BlendMode::Screen;
        let one = b.clip(2, game, 0.0, 2.0, 10.0);
        let two = b.clip(2, game, 2.0, 2.0, 30.0);
        let behind = b.clip(3, game, 2.0, 2.0, 30.0);
        let three = b.clip(2, other, 4.0, 2.0, 5.0);
        // Cut in two, the second half with another speed.
        let half = edit::split(&mut b.p, three, s(5.0))[0];
        edit::video_event_mut(&mut b.p, half).unwrap().velocity = Some(Envelope::constant(0.5));
        // The first one again at the end.
        let again = b.clip(2, game, 6.0, 1.0, 10.5);
        let title = b.p.add_media("t", MediaSource::VideoGenerator { generator: PluginRef::new("rveg.gen.text", Default::default()), width: 64, height: 36 });
        b.clip(0, title, 8.0, 1.0, 0.0);
        let slots = all(&b.p, &b.rt);
        let seen: Vec<(Vec<Id>, bool)> = slots.iter().map(|s| (s.clips.clone(), s.stays)).collect();
        assert_eq!(seen, [(vec![mark], true), (vec![light], true), (vec![one, again], false), (vec![two, behind], false), (vec![three, half], false)]);
        assert_eq!((slots[2].plays, slots[4].plays), ((10.0, 12.0), (5.0, 6.5)));
        // Said otherwise.
        b.p.media.iter_mut().find(|m| m.id == logo).unwrap().stays = Some(false);
        assert!(!all(&b.p, &b.rt)[0].stays);
        assert_eq!(of_clip(&b.p, &b.rt, behind).unwrap().clips, [two, behind]);
    }

    #[test]
    fn another_media_keeps_the_montage() {
        let mut b = Bench::new();
        let (game, clip) = (b.film("game.mp4", (1920, 1080), 60.0, &["Mic", "Game"]), b.film("clip.mp4", (1280, 720), 20.0, &["Game"]));
        let id = b.clip(0, game, 4.0, 2.0, 10.0);
        let e = edit::video_event_mut(&mut b.p, id).unwrap();
        e.velocity = Some(slow_in_the_middle());
        e.pan_crop = Some(PanCrop::new(Envelope::constant(CropRect { center_x: 480.0, center_y: 540.0, width: 960.0, height: 540.0, rotation: 5.0 })));
        e.fade_in = Fade { length: s(0.2), ..Default::default() };
        let sound = b.with_sound(id, 1);
        let before = b.video(id).clone();
        let (hit_clip, at) = hit(&b.p, &[id]).unwrap();
        assert!(hit_clip == id && (0.8..1.2).contains(&at.seconds()), "{at:?}");

        let done = fill(&mut b.p, &b.rt, &[id], &Choice { best: Some(s(12.0)), ..Choice::whole(clip) }).unwrap();
        assert_eq!(done, Filled::default());
        let e = b.video(id);
        assert_eq!((e.start, e.length, &e.velocity, e.fade_in, e.playback_rate), (before.start, before.length, &before.velocity, before.fade_in, 1.0));
        assert!((e.source_seconds(at) - 12.0).abs() < 1e-6, "its best instant in the slow motion");
        let r = e.pan_crop.as_ref().unwrap().frame.value_at(Time::ZERO);
        assert_eq!((r.center_x, r.center_y, r.width, r.rotation), (320.0, 360.0, 640.0, 5.0), "the same frame on a smaller picture");
        let a = edit::audio_event(&b.p, sound).unwrap();
        assert_eq!((a.media, a.stream, a.take_offset), (clip, 0, e.take_offset), "the sound of the same name");

        // Near the end of its media: as far as it goes. A chosen passage: from its start.
        fill(&mut b.p, &b.rt, &[id], &Choice { best: Some(s(19.99)), ..Choice::whole(clip) }).unwrap();
        assert!((played(b.video(id)).1 - 20.0).abs() < 1e-6);
        fill(&mut b.p, &b.rt, &[id], &Choice { range: Some((s(3.0), s(4.0))), ..Choice::whole(clip) }).unwrap();
        assert_eq!(b.video(id).take_offset, s(3.0));
        assert_eq!(slide(&mut b.p, &b.rt, &[id], s(-5.0)), s(-3.0));
        assert_eq!((b.video(id).take_offset, edit::audio_event(&b.p, sound).unwrap().take_offset), (Time::ZERO, Time::ZERO));
    }

    #[test]
    fn a_short_media_is_slowed_down_then_repeated() {
        let mut b = Bench::new();
        let (game, short, tiny) = (b.film("game.mp4", (1920, 1080), 60.0, &["a"]), b.film("short.mp4", (1920, 1080), 1.5, &[]), b.film("tiny.mp4", (1920, 1080), 0.5, &[]));
        let id = b.clip(0, game, 0.0, 2.0, 10.0);
        b.with_sound(id, 0);
        let half = edit::split(&mut b.p, id, s(1.0))[0];
        let done = fill(&mut b.p, &b.rt, &[id, half], &Choice::whole(short)).unwrap();
        assert!((done.slowed.unwrap() - 0.75).abs() < 1e-9 && done.silent && !done.loops);
        let (one, two) = (b.video(id), b.video(half));
        assert_eq!((one.take_offset, one.playback_rate), (Time::ZERO, 0.75));
        assert!((two.take_offset.seconds() - 0.75).abs() < 1e-6, "still in one piece");
        assert_eq!(of_clip(&b.p, &b.rt, half).unwrap().clips, [id, half]);
        let done = fill(&mut b.p, &b.rt, &[id, half], &Choice::whole(tiny)).unwrap();
        assert!(done.slowed == Some(SLOWEST) && done.loops);
        // A long one again: at its own speed.
        fill(&mut b.p, &b.rt, &[id, half], &Choice { range: Some((s(10.0), s(12.0))), ..Choice::whole(game) }).unwrap();
        assert_eq!((b.video(id).playback_rate, b.video(id).take_offset, b.video(half).take_offset), (1.0, s(10.0), s(11.0)));
        // Already nearly as slow as a clip can be: it repeats instead, and a file keeps its speed.
        for clip in [id, half] {
            edit::video_event_mut(&mut b.p, clip).unwrap().playback_rate = MIN_RATE * 1.25;
        }
        edit::video_event_mut(&mut b.p, id).unwrap().length = s(20.0);
        let done = fill(&mut b.p, &b.rt, &[id], &Choice::whole(tiny)).unwrap();
        assert!((done.slowed.unwrap() - 0.8).abs() < 1e-9 && done.loops);
        assert!((b.video(id).playback_rate - MIN_RATE).abs() < 1e-12);
    }

    #[test]
    fn a_picture_of_another_shape_still_fills_the_frame() {
        let out = (1920, 1080);
        let same = |a: f64, b: f64| assert!((a - b).abs() < 1e-6, "{a} {b}");
        // By default: whole when it has the shape of the project, filling it otherwise.
        assert_eq!(reframed(None, (1920, 1080), (2560, 1440), out), None);
        let r = reframed(None, (1920, 1080), (1080, 1920), out).unwrap().frame.value_at(Time::ZERO);
        assert_eq!((r.width, r.center_x, r.center_y), (1080.0, 540.0, 960.0));
        // Shown with bars on purpose: still.
        assert_eq!(reframed(None, (1080, 1920), (1920, 1080), out), None);
        // Zoomed in on the left third: still, at the same distance from the edges.
        let of = |x, w: f64| Some(PanCrop::new(Envelope::constant(CropRect { center_x: x, center_y: 540.0, width: w, height: w * 9.0 / 16.0, rotation: 0.0 })));
        let r = reframed(of(480.0, 960.0), (1920, 1080), (1000, 1000), out).unwrap().frame.value_at(Time::ZERO);
        same(r.width, 500.0);
        same(r.center_x, 250.0);
        // Moved out of the picture (it slides in): by the same part of the frame.
        let r = reframed(of(-960.0, 1920.0), (1920, 1080), (1000, 1000), out).unwrap().frame.value_at(Time::ZERO);
        same(r.center_x, 500.0 - 1000.0);
    }

    #[test]
    fn a_place_is_emptied_and_filled_again() {
        let mut b = Bench::new();
        let (game, photo) = (b.film("game.mp4", (3840, 2160), 60.0, &["a"]), b.film("photo.jpg", (1000, 1500), None, &[]));
        let id = b.clip(0, game, 0.0, 2.0, 10.0);
        let sound = b.with_sound(id, 0);
        let other = b.clip(0, game, 2.0, 1.25, 30.0);
        edit::video_event_mut(&mut b.p, id).unwrap().pan_crop = Some(PanCrop::new(Envelope::constant(CropRect::full(3840, 2160).zoom(2.0))));
        let card = empty(&mut b.p, &b.rt, &[id]).unwrap();
        empty(&mut b.p, &b.rt, &[other]).unwrap();
        assert!(number_cards(&mut b.p, &b.rt) && !number_cards(&mut b.p, &b.rt));
        b.rt.sync(&b.p);
        assert_eq!(b.rt.video(card).size(), (960, 540));
        assert_eq!(b.video(id).pan_crop.as_ref().unwrap().frame.value_at(Time::ZERO).width, 480.0);
        assert_eq!((b.video(id).take_offset, edit::audio_event(&b.p, sound).unwrap().media), (Time::ZERO, card));
        let slots = all(&b.p, &b.rt);
        assert!(slots.len() == 2 && slots.iter().all(|s| s.empty && !s.stays));
        assert_eq!(b.p.media_item(slots[1].media).unwrap().name, "Clip 2");
        let picture = b.rt.video(card).frame(0);
        let bright = picture.pixels().iter().filter(|p| p.r > 0.8).count();
        assert!(bright > 1_500, "its number is on it ({bright})");
        // Written, read again, filled: the cards go.
        b.p = crate::document::from_json(&crate::document::to_json(&b.p)).unwrap();
        fill(&mut b.p, &b.rt, &[id], &Choice::whole(photo)).unwrap();
        assert!(b.p.media_item(card).is_none() && b.video(id).take_offset == Time::ZERO);
        let r = b.video(id).pan_crop.as_ref().unwrap().frame.value_at(Time::ZERO);
        assert_eq!((r.width, r.center_y), (500.0, 750.0));
        assert_eq!(all(&b.p, &b.rt).iter().filter(|s| s.empty).count(), 1);
    }

    #[test]
    fn what_was_attached_stays_where_it_was() {
        let mut b = Bench::new();
        let (game, clip) = (b.film("game.mp4", (1920, 1080), 60.0, &[]), b.film("clip.mp4", (1920, 1080), 20.0, &[]));
        let id = b.clip(1, game, 0.0, 2.0, 0.0);
        let logo = b.film("logo.png", (100, 100), None, &[]);
        let mark = b.clip(0, logo, 0.0, 2.0, 0.0);
        let cross = b.p.new_id();
        b.p.media.iter_mut().find(|m| m.id == game).unwrap().crosses.push(crate::cross::Cross::new(cross, [0.1, 0.1], 0));
        edit::video_event_mut(&mut b.p, mark).unwrap().attach = Some(rveg_core::Attach { media: game, cross, ..Default::default() });
        let done = fill(&mut b.p, &b.rt, &[id], &Choice::whole(clip)).unwrap();
        assert_eq!((done.let_go, b.video(mark).attach.is_none()), (1, true));
    }
}
