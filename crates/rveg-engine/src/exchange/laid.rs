//! The clips of a track, in frames of its timeline: with the transitions between them where they share a
//! moment, or cut where the programs that have no such moment want them to be.

use std::collections::HashMap;

use rveg_core::{FrameRate, Time};

use super::{Clip, Passage, Sequence, Source, Track};

/// A clip on its track, in frames of the sequence.
pub(super) struct Item<'a> {
    pub clip: &'a Clip,
    pub start: i64,
    pub end: i64,
    /// It starts, it ends under a transition.
    pub under: (bool, bool),
    /// By its identifier in the document, and its place among those of its track, from 1.
    pub id: usize,
    pub nth: usize,
}

/// Something on a track.
pub(super) enum Thing<'a> {
    Clip(Item<'a>),
    Passage { start: i64, end: i64, place: &'static str, passage: &'a Passage },
}

/// The rate these files can say that is the nearest to `rate`: so many frames, or a thousandth less.
pub(super) fn told(rate: FrameRate) -> (u64, bool) {
    let fps = rate.fps();
    let (whole, less) = (fps.round().max(1.0), (fps * 1.001).round().max(1.0));
    if (less / 1.001 - fps).abs() < (whole - fps).abs() { (less as u64, true) } else { (whole as u64, false) }
}

pub(super) fn rate_of((base, less): (u64, bool)) -> FrameRate {
    if less { FrameRate::reduced(base * 1000, 1001) } else { FrameRate::reduced(base, 1) }.unwrap_or(FrameRate::FPS_30)
}

pub(super) fn frame(rate: FrameRate, t: Time) -> i64 {
    (t.seconds() * rate.fps()).round() as i64
}

/// The clips of a track in frames, with the transitions between them and at their edges.
pub(super) fn laid<'a>(track: &'a Track, rate: FrameRate, ids: &mut usize) -> Vec<Thing<'a>> {
    let mut items: Vec<Item> = Vec::with_capacity(track.clips.len());
    for clip in track.clips.iter().filter(|c| !matches!(c.source, Source::Adjustment | Source::Unknown(_))) {
        let (mut start, end) = (frame(rate, clip.start).max(0), frame(rate, clip.end()));
        if let Some(last) = items.last() {
            start = start.max(last.start + 1);
        }
        // Less than a frame.
        if end <= start {
            continue;
        }
        *ids += 1;
        items.push(Item { clip, start, end, under: (false, false), id: *ids, nth: items.len() + 1 });
    }
    let mut out = Vec::with_capacity(2 * items.len());
    let edges: Vec<(i64, i64)> = items.iter().map(|i| (i.start, i.end)).collect();
    for (k, mut item) in items.into_iter().enumerate() {
        let clip = item.clip;
        let (before, after) = (k.checked_sub(1).map(|b| edges[b]), edges.get(k + 1));
        // The part that is its own: what no transition with a neighbor holds.
        let from = before.map_or(item.start, |b| b.1.clamp(item.start, item.end));
        let to = after.map_or(item.end, |a| a.0.clamp(item.start, item.end));
        let mut free = (from, to);
        let length = |p: &Passage| frame(rate, p.length);
        match (&clip.into, &clip.fade_in) {
            (Some(passage), _) if from > item.start => {
                item.under.0 = true;
                out.push(Thing::Passage { start: item.start, end: from, place: "center", passage });
            }
            (_, Some(passage)) if length(passage) > 0 && free.0 == item.start => {
                let end = (item.start + length(passage)).min(free.1);
                if end > item.start {
                    (item.under.0, free.0) = (true, end);
                    out.push(Thing::Passage { start: item.start, end, place: "start-black", passage });
                }
            }
            _ => {}
        }
        item.under.1 = to < item.end;
        let mut leaving = None;
        if to == item.end && let Some(passage) = clip.fade_out.as_ref().filter(|p| length(p) > 0) {
            let start = (item.end - length(passage)).max(free.0);
            if start < item.end {
                item.under.1 = true;
                leaving = Some(Thing::Passage { start, end: item.end, place: "end-black", passage });
            }
        }
        out.push(Thing::Clip(item));
        out.extend(leaving);
    }
    out
}

/// The sounds of the pictures that play the same thing at the same moment, for the programs where a clip has
/// both: by their pictures. `fits`: whether such a clip can say this of a sound.
pub(super) fn heard(s: &Sequence, fits: impl Fn(&Clip) -> bool) -> HashMap<*const Clip, &Clip> {
    let mut out: HashMap<*const Clip, &Clip> = HashMap::new();
    let near = |a: Time, b: Time| (a - b).seconds().abs() < 0.002;
    // By when they start: an edit has thousands of them.
    let step = |t: Time| (t.seconds() / 0.002).floor() as i64;
    let mut starts: HashMap<i64, Vec<&Clip>> = HashMap::new();
    s.video.iter().filter(|t| !t.muted).flat_map(|t| &t.clips).for_each(|v| starts.entry(step(v.start)).or_default().push(v));
    let sounds = s.audio.iter().filter(|t| !t.muted && t.pan == 0.0).flat_map(|t| &t.clips);
    // The first sound of their media, or that of a timeline.
    for c in sounds.filter(|c| c.channels.is_none_or(|c| c.0 == 0) && fits(c)) {
        let same = |v: &&Clip| v.source == c.source && v.off == c.off && v.camera.is_none() && near(v.start, c.start) && near(v.length, c.length) && near(v.take, c.take) && v.pace == c.pace && v.into.is_some() == c.into.is_some();
        let at = step(c.start);
        let mut seen = (at - 1..=at + 1).filter_map(|k| starts.get(&k)).flatten().copied().filter(same);
        if let Some(v) = seen.find(|v| !out.contains_key(&std::ptr::from_ref(*v))) {
            out.insert(v, c);
        }
    }
    out
}

/// A clip as the programs that never have two of them at once on a track know it.
pub(super) struct Cut<'a> {
    pub clip: &'a Clip,
    pub start: i64,
    pub end: i64,
    /// Its transition with the one before, that ends where it starts, and how many frames it lasts.
    pub into: Option<(&'a Passage, i64)>,
    pub fade_in: Option<&'a Passage>,
    pub fade_out: Option<&'a Passage>,
}

/// Those of a track, cut in the middle of what they share.
pub(super) fn cuts(track: &Track, rate: FrameRate) -> Vec<Cut<'_>> {
    let mut out: Vec<Cut> = Vec::new();
    let mut shared = None;
    for thing in laid(track, rate, &mut 0) {
        match thing {
            Thing::Passage { start, end, place: "center", passage } => shared = Some((passage, start, end)),
            Thing::Passage { .. } => {}
            Thing::Clip(item) => {
                let mut cut = Cut { clip: item.clip, start: item.start, end: item.end, into: None, fade_in: item.clip.fade_in.as_ref(), fade_out: item.clip.fade_out.as_ref() };
                let last = out.last_mut().filter(|last| last.end > cut.start);
                if let Some((passage, start, end)) = shared.take() {
                    (cut.start, cut.into, cut.fade_in) = ((start + end) / 2, Some((passage, end - start)), None);
                }
                if let Some(last) = last {
                    (last.end, last.fade_out) = (cut.start.max(last.start), None);
                }
                out.push(cut);
            }
        }
    }
    out.retain(|c| c.end > c.start);
    out
}

/// Those of a track of sounds, whole, on two of them: those that share a moment are not on the same one, and
/// each fades under the other.
pub(super) fn apart(track: &Track, rate: FrameRate) -> [Vec<Cut<'_>>; 2] {
    let mut out: [Vec<Cut>; 2] = Default::default();
    let mut last: Option<usize> = None;
    let mut shared = None;
    for thing in laid(track, rate, &mut 0) {
        match thing {
            Thing::Passage { place: "center", passage, .. } => shared = Some(passage),
            Thing::Passage { .. } => {}
            Thing::Clip(item) => {
                let mut cut = Cut { clip: item.clip, start: item.start, end: item.end, into: None, fade_in: item.clip.fade_in.as_ref(), fade_out: item.clip.fade_out.as_ref() };
                let into = shared.take();
                let side = match (into, last) {
                    (Some(passage), Some(side)) => {
                        cut.fade_in = Some(passage);
                        out[side].last_mut().into_iter().for_each(|c| c.fade_out = Some(passage));
                        1 - side
                    }
                    _ => 0,
                };
                let free = out[side].last().map_or(0, |c| c.end);
                let side = if free > cut.start { 1 - side } else { side };
                cut.start = cut.start.max(out[side].last().map_or(0, |c| c.end));
                if cut.end > cut.start {
                    out[side].push(cut);
                    last = Some(side);
                }
            }
        }
    }
    out
}
