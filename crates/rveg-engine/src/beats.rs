//! The beat of the music on the timeline, and editing on it: cutting clips on the beats, laying
//! them end to end so that every cut falls on one.
//!
//! The beat belongs to the **media** ([`MediaItem::beats`](crate::MediaItem)), in its own time:
//! the clips that play it carry it along, moved, trimmed or stretched.

use std::collections::HashSet;

use rveg_audio::fx::Pulse;
use rveg_core::{Envelope, FrameRate, Lerp, Time, tr};
use serde::{Deserialize, Serialize};

use crate::edit::{self, Aside, Cut};
use crate::model::{AudioEvent, Id, Project};
use crate::runtime::Runtime;

fn four() -> u32 {
    4
}

fn is_zero(n: &u32) -> bool {
    *n == 0
}

/// The beats of a piece of music, in the time of its media.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Beats {
    /// Beats per minute (their mean, when the tempo is free).
    pub bpm: f64,
    /// Beat 0.
    pub first: Time,
    /// The beats one by one, when the tempo moves (a live recording); empty: a steady tempo.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub free: Vec<Time>,
    /// Beats in a bar.
    #[serde(default = "four")]
    pub bar: u32,
    /// The beat (0 to `bar` − 1) that starts the bars.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub downbeat: u32,
}

/// Slowest and fastest tempo.
pub const MIN_BPM: f64 = 20.0;
pub const MAX_BPM: f64 = 400.0;

impl Beats {
    /// Listens to a media between two of its instants (`None`: no clear beat).
    pub fn detect(src: &dyn rveg_audio::AudioSource, from: Time, to: Time) -> Option<Beats> {
        let d = rveg_audio::beats::detect(src, from, to)?;
        Some(Beats { bpm: d.bpm, first: Time::from_seconds(d.first), free: d.free.iter().map(|t| Time::from_seconds(*t)).collect(), bar: 4, downbeat: d.downbeat as u32 })
    }

    pub fn is_steady(&self) -> bool {
        self.free.is_empty()
    }

    /// Seconds between two beats (on average when the tempo is free).
    pub fn period(&self) -> f64 {
        60.0 / self.bpm.clamp(MIN_BPM, MAX_BPM)
    }

    /// The beats between two instants of the media (seconds), each with its place in its bar.
    pub(crate) fn between(&self, a: f64, b: f64) -> Vec<(f64, u32)> {
        let bar = self.bar.max(1) as i64;
        let place = |k: i64| (k - self.downbeat as i64).rem_euclid(bar) as u32;
        if !self.is_steady() {
            return self.free.iter().enumerate().map(|(k, t)| (t.seconds(), place(k as i64))).filter(|(t, _)| *t >= a && *t <= b).collect();
        }
        let (first, period) = (self.first.seconds(), self.period());
        let from = ((a.max(0.0) - first) / period - 1e-9).ceil() as i64;
        let to = ((b - first) / period + 1e-9).floor() as i64;
        (from..=to).map(|k| (first + k as f64 * period, place(k))).collect()
    }

    /// Which beat it is at an instant of the media (seconds), from the first one that starts a bar, and how fast they go
    /// there.
    fn phase(&self, t: f64) -> (f64, f64) {
        let (last, down) = (self.free.len().saturating_sub(1), f64::from(self.downbeat));
        let k = self.free.partition_point(|b| b.seconds() <= t);
        if (1..=last).contains(&k) {
            let (a, b) = (self.free[k - 1].seconds(), self.free[k].seconds());
            let long = (b - a).max(60.0 / MAX_BPM);
            return ((k - 1) as f64 + ((t - a) / long).min(1.0) - down, 60.0 / long);
        }
        let (n, from) = if k == 0 { (0, self.free.first().unwrap_or(&self.first)) } else { (last, &self.free[last]) };
        (n as f64 + (t - from.seconds()) / self.period() - down, 60.0 / self.period())
    }

    /// Twice the tempo: a beat between each two.
    pub fn double(&mut self) {
        self.bpm = (self.bpm * 2.0).min(MAX_BPM);
        self.free = self.free.iter().enumerate().flat_map(|(i, t)| [Some(*t), self.free.get(i + 1).map(|n| Time((t.0 + n.0) / 2))]).flatten().collect();
        self.downbeat = self.downbeat * 2 % self.bar.max(1);
    }

    /// Half the tempo: one beat out of two, the ones that start the bars among them.
    pub fn halve(&mut self) {
        let odd = self.downbeat % 2;
        if self.is_steady() {
            self.first += Time::from_seconds(odd as f64 * self.period());
        } else {
            self.free = self.free.iter().skip(odd as usize).step_by(2).copied().collect();
            self.first = self.free.first().copied().unwrap_or(self.first);
        }
        self.bpm = (self.bpm / 2.0).max(MIN_BPM);
        self.downbeat = (self.downbeat - odd) / 2;
    }

    /// Moves every beat by `dt`.
    pub fn shift(&mut self, dt: Time) {
        self.first += dt;
        self.free.iter_mut().for_each(|t| *t += dt);
    }

    /// The bars start one beat later.
    pub fn next_downbeat(&mut self) {
        self.downbeat = (self.downbeat + 1) % self.bar.max(1);
    }
}

/// A beat on the timeline.
#[derive(Copy, Clone, Debug, PartialEq)]
pub struct Beat {
    pub time: Time,
    /// Its place in the bar: 0 starts it.
    pub place: u32,
}

impl Beat {
    pub fn starts_bar(&self) -> bool {
        self.place == 0
    }
}

/// The beats an audio event plays, on the timeline.
pub fn of_event(p: &Project, e: &AudioEvent) -> Vec<Beat> {
    let Some(b) = p.media_item(e.media).and_then(|m| m.beats.as_ref()) else { return Vec::new() };
    let (from, to) = e.played();
    let beats = b.between(from.seconds(), to.seconds());
    let times: Vec<Time> = beats.iter().map(|(t, _)| Time::from_seconds(*t)).collect();
    e.locals_of(&times).into_iter().map(|(i, local)| Beat { time: e.start + local, place: beats[i].1 }).collect()
}

/// The beats of all the audio events between two instants, in order. Those of the events in
/// `except` are left out.
pub fn between(p: &Project, from: Time, to: Time, except: &[Id]) -> Vec<Beat> {
    let events = p.audio_tracks.iter().flat_map(|t| &t.events).filter(|e| e.start <= to && e.end() >= from && !except.contains(&e.id));
    let mut all: Vec<Beat> = events.flat_map(|e| of_event(p, e)).filter(|b| b.time >= from && b.time <= to).collect();
    all.sort_by_key(|b| (b.time, b.place));
    // The same music twice (a clip cut in two, a copy on another track): one beat.
    all.dedup_by(|b, a| (b.time - a.time).seconds() < 0.005);
    all
}

/// Where the music is at an instant of the timeline, for the effects that follow it: that of the sound that plays
/// there, or else goes on as the last one did, or already goes as the next one will.
pub fn pulse(p: &Project, t: Time) -> Pulse {
    let known: Vec<(Id, &Beats)> = p.media.iter().filter_map(|m| Some((m.id, m.beats.as_ref()?))).collect();
    let of = |e: &AudioEvent| known.iter().find(|(id, _)| *id == e.media).map(|k| k.1);
    let far = |e: &AudioEvent| match () {
        () if e.start > t => (2, e.start - t),
        () if e.end() <= t => (1, t - e.end()),
        () => (0, Time::ZERO),
    };
    let events = p.audio_tracks.iter().flat_map(|t| &t.events).filter_map(|e| Some((e, of(e)?)));
    let Some((e, beats)) = events.min_by_key(|(e, _)| far(e)) else { return Pulse::plain(t) };
    let local = (t - e.start).clamp(Time::ZERO, e.length);
    let bar = f64::from(beats.bar.max(1));
    let (beat, tempo) = beats.phase(e.source_time(local).seconds());
    let speed = e.playback_rate * e.velocity.as_ref().map_or(1.0, |v| v.value_at(local));
    let tempo = (tempo * speed.abs()).clamp(MIN_BPM, MAX_BPM);
    // Whole bars more, always the same for this sound: no beat is before the first one.
    let (first, before) = (beats.phase(e.source_time(Time::ZERO).seconds()).0, e.start.seconds() * beats.bpm * e.playback_rate / 60.0);
    let more = ((before - first) / bar - 1e-6).ceil().max(0.0) * bar;
    let beat = beat + more + (t - e.start - local).seconds() * tempo / 60.0;
    Pulse { tempo, beat: if beat < 0.0 { beat.rem_euclid(bar) } else { beat }, bar: beats.bar.max(1) }
}

/// Which beats an edit falls on.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub enum Every {
    Half,
    #[default]
    Beat,
    Two,
    Bar,
}

impl Every {
    pub const ALL: [Every; 4] = [Every::Half, Every::Beat, Every::Two, Every::Bar];

    pub fn label(self) -> &'static str {
        match self {
            Every::Half => tr!("Half beats"),
            Every::Beat => tr!("Every beat"),
            Every::Two => tr!("Every 2 beats"),
            Every::Bar => tr!("Every bar"),
        }
    }

    /// Those of `beats` it keeps (or the halves it adds).
    pub fn of(self, beats: &[Beat]) -> Vec<Time> {
        match self {
            Every::Beat => beats.iter().map(|b| b.time).collect(),
            Every::Two => beats.iter().filter(|b| b.place % 2 == 0).map(|b| b.time).collect(),
            Every::Bar => beats.iter().filter(|b| b.starts_bar()).map(|b| b.time).collect(),
            Every::Half => {
                let next = beats.iter().skip(1).map(Some).chain([None]);
                // No half beat in the silence between two pieces of music.
                let half = |a: Time, b: Time| ((b - a).seconds() < 3.0).then(|| Time((a.0 + b.0) / 2));
                beats.iter().zip(next).flat_map(|(b, n)| [Some(b.time), n.and_then(|n| half(b.time, n.time))]).flatten().collect()
            }
        }
    }
}

/// Every `every` of the project's music, continued at the same pace before its first beat (down
/// to 0) and after its last one (up to `until`). Empty: no music whose beat is known.
pub fn grid(p: &Project, every: Every, until: Time) -> Vec<Time> {
    let mut times = every.of(&between(p, Time::ZERO, p.duration(), &[]));
    if times.len() < 2 {
        return Vec::new();
    }
    let mut gaps: Vec<i64> = times.windows(2).map(|w| (w[1] - w[0]).0).collect();
    gaps.sort_unstable();
    let gap = Time(gaps[gaps.len() / 2].max(1));
    let mut before = Vec::new();
    let mut t = times[0] - gap;
    while t >= Time::ZERO {
        before.push(t);
        t -= gap;
    }
    before.reverse();
    before.append(&mut times);
    times = before;
    while times[times.len() - 1] < until {
        times.push(times[times.len() - 1] + gap);
    }
    times
}

/// The part of [`grid`] that covers a clip from `start` to `end`, in clip time (its first instant is
/// at or before 0, its last at or after the end), and the rank of its first interval in the music:
/// the clips of a montage alternate together. `None`: no music whose beat is known.
pub fn grid_of_clip(p: &Project, every: Every, start: Time, end: Time) -> Option<(Vec<Time>, usize)> {
    let all = grid(p, every, end + Time::from_seconds(12.0));
    let from = all.partition_point(|t| *t <= start);
    let to = all.partition_point(|t| *t < end);
    if all.is_empty() || to >= all.len() {
        return None;
    }
    // One beat before the clip, even when the grid starts inside it.
    let first = from.saturating_sub(1);
    let mut grid: Vec<Time> = all[first..=to].iter().map(|t| *t - start).collect();
    if from == 0 {
        grid.insert(0, grid[0] - (all[1] - all[0]));
        // An odd rank for what comes before the first interval.
        return Some((grid, 1));
    }
    Some((grid, first))
}

/// Is the velocity curve of the clip `id` laid on the beat: a point on every beat it plays over (or
/// every other one, every bar…), three at least?
pub fn carries(p: &Project, id: Id) -> bool {
    edit::velocity(p, id).is_some_and(|curve| on_beats(p, id, curve))
}

/// The same for any curve of the clip `id`, that of its frame for one.
pub(crate) fn on_beats<T: Lerp>(p: &Project, id: Id, curve: &Envelope<T>) -> bool {
    let Some((start, end, _)) = edit::span(p, id) else { return false };
    let beats = between(p, start, end, &[id]);
    let near = |t: Time| curve.keys().iter().any(|k| (k.time + start - t).seconds().abs() < 0.003);
    Every::ALL.iter().any(|every| {
        let marks = every.of(&beats);
        marks.len() >= 3 && marks.into_iter().all(near)
    })
}

/// The nearest whole frame: cuts fall on frames.
pub(crate) fn on_frame(t: Time, rate: FrameRate) -> Time {
    let n = rate.frame_at(t);
    let (a, b) = (rate.time_of_frame(n), rate.time_of_frame(n + 1));
    if t - a <= b - t { a } else { b }
}

/// Cuts the events `ids` (and their groups) on every `every` beat they last over; returns the new
/// parts. Without a known beat, nothing changes.
pub fn cut(p: &mut Project, ids: &[Id], every: Every) -> Vec<Id> {
    let rate = p.settings.frame_rate;
    let beats: Vec<Time> = every.of(&between(p, Time::ZERO, p.duration(), &[])).into_iter().map(|t| on_frame(t, rate)).collect();
    let mut done: HashSet<Id> = HashSet::new();
    let mut created = Vec::new();
    let mut aside = Aside::of(p);
    for id in ids {
        if done.contains(id) {
            continue;
        }
        aside.with(p, &[*id], |p| {
            done.extend(edit::with_group(p, *id));
            let Some((start, end, _)) = edit::span(p, *id) else { return };
            let (a, b) = (beats.partition_point(|t| *t <= start), beats.partition_point(|t| *t < end));
            created.extend(edit::split_all(p, *id, &beats[a.min(b)..b]));
        });
    }
    aside.put_back(p);
    created
}

/// How long the clips laid on the beat last.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum Lengths {
    /// One interval each (a beat, two, a bar).
    Same,
    /// Their own length, to the nearest beat.
    Own,
}

/// Lays the video clips `ids` end to end from the first one, so that every cut falls on an
/// `every` beat: each clip keeps its first picture and is trimmed (or goes on in its media) at its
/// end. Overlaps keep their transition, centered on the beat; a clip never goes on past the end of
/// its media if a shorter length on the beat exists. The clips in between on the same tracks are
/// laid too, and the ones after make room. Returns how many clips were laid.
pub fn lay(p: &mut Project, rt: &Runtime, ids: &[Id], every: Every, lengths: Lengths) -> usize {
    let rate = p.settings.frame_rate;
    let frame = rate.frame_duration();
    let ids: HashSet<Id> = ids.iter().copied().collect();
    let mut count = 0;
    for track in 0..p.video_tracks.len() {
        let events = &p.video_tracks[track].events;
        let chosen: Vec<usize> = (0..events.len()).filter(|i| ids.contains(&events[*i].id)).collect();
        let (Some(&a), Some(&z)) = (chosen.first(), chosen.last()) else { continue };
        let run: Vec<Id> = events[a..=z].iter().map(|e| e.id).collect();
        let after: Vec<Id> = events[z + 1..].iter().map(|e| e.id).collect();
        // Room for one interval per clip and their own lengths, whichever is longer.
        let own: Time = events[a..=z].iter().map(|e| e.length).fold(Time::ZERO, |s, l| s + l);
        let until = events[z].end() + own + Time::from_seconds(15.0 * run.len() as f64);

        // Each clip between the middles of its overlaps, where the cuts are.
        let middle = |i: usize| -> (Time, Time) {
            let (e, n) = (&events[i], &events[i + 1]);
            let overlap = (e.end() - n.start).max(Time::ZERO);
            (if overlap > Time::ZERO { on_frame(n.start + Time(overlap.0 / 2), rate) } else { n.start }, overlap)
        };
        // A clip that follows another one closely stays against it.
        let held = a > 0 && events[a - 1].end() >= events[a].start;
        let start = events[a].start;
        let mut from: Vec<(Time, Time)> = Vec::new();
        let mut overlaps: Vec<Time> = Vec::new();
        for (i, clip) in events.iter().enumerate().take(z + 1).skip(a) {
            let s = if i == a { start } else { middle(i - 1).0.max(clip.start) };
            let e = if i == z { clip.end() } else { middle(i).0.min(clip.end()) };
            from.push((s, e));
            overlaps.push(if i == z { Time::ZERO } else { middle(i).1 });
        }
        let old_end = events[z].end();
        let grid: Vec<Time> = {
            let mut g: Vec<Time> = grid(p, every, until).into_iter().map(|t| on_frame(t, rate)).collect();
            g.dedup();
            g
        };
        if grid.is_empty() {
            continue;
        }
        let nearest = |t: Time| {
            let i = grid.partition_point(|g| *g < t);
            if i == grid.len() || i > 0 && t - grid[i - 1] <= grid[i] - t { i - 1 } else { i }
        };
        let begin = if held { start } else { grid[nearest(start)].max(if a > 0 { events[a - 1].end() } else { Time::ZERO }) };

        // Where every cut goes.
        let mut cuts = vec![begin];
        for (clip, (s, e)) in events[a..=z].iter().zip(&from) {
            let at = cuts[cuts.len() - 1];
            let next = grid.partition_point(|g| *g < at + frame + frame).min(grid.len() - 1);
            let wanted = match lengths {
                Lengths::Same => next,
                Lengths::Own => nearest(at + (*e - *s)).max(next),
            };
            // What the media still has after the clip, past what it shows now.
            let limit = Time::from_seconds(3600.0);
            let more = edit::media_reach(rt, clip, false, limit);
            let last = (next..=wanted).rev().find(|i| more >= limit || grid[*i] - at <= clip.end() + more - *s).unwrap_or(next);
            cuts.push(grid[last]);
        }

        // Cuts instead of overlaps, each clip at its place, then the overlaps again.
        let mut aside = Aside::of(p);
        for ((id, (s, e)), w) in run.iter().zip(&from).zip(cuts.windows(2)) {
            aside.with(p, &[*id], |p| {
                edit::trim_end(p, *id, *e, frame);
                edit::trim_start(p, *id, *s, frame);
                edit::move_by(p, &[*id], w[0] - *s);
                edit::trim_end(p, *id, w[1], frame);
            });
        }
        for (i, overlap) in overlaps.iter().enumerate().filter(|(_, o)| **o > Time::ZERO) {
            let cut = Cut { outgoing: run[i], incoming: run[i + 1], at: cuts[i + 1] };
            aside.with(p, &[cut.outgoing, cut.incoming], |p| edit::overlap_cut(p, rt, &cut, *overlap, frame));
        }
        aside.put_back(p);
        // What followed closely still does; what is in the way moves on.
        let new_end = cuts[cuts.len() - 1];
        if let Some((next, ..)) = after.first().and_then(|id| edit::span(p, *id)) {
            if next <= old_end || next < new_end {
                let dt = if next <= old_end { new_end - old_end } else { new_end - next };
                edit::move_by(p, &after, dt);
            }
        }
        count += run.len();
    }
    count
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::*;
    use rveg_core::PluginRef;
    use rveg_core::params::values;

    fn s(x: f64) -> Time {
        Time::from_seconds(x)
    }

    fn steady(bpm: f64, first: f64, downbeat: u32) -> Beats {
        Beats { bpm, first: s(first), free: Vec::new(), bar: 4, downbeat }
    }

    fn times(b: &[Beat]) -> Vec<f64> {
        b.iter().map(|b| (b.time.seconds() * 1000.0).round() / 1000.0).collect()
    }

    /// Music at 120 (from 1 s of its media, the first beat at 0.25 s), and an empty video track.
    fn project() -> (Project, Id) {
        let mut p = Project::new(ProjectSettings { width: 32, height: 18, ..Default::default() });
        let music = p.add_media("Music", MediaSource::AudioGenerator { generator: PluginRef::new("rveg.gen.demo_song", values([("length", 60.0.into())])) });
        p.media[0].beats = Some(steady(120.0, 0.25, 1));
        let id = p.new_id();
        let mut e = AudioEvent::new(id, music, s(2.0), s(20.0));
        e.take_offset = s(1.0);
        p.add_audio_track("A").add(e);
        p.add_video_track("V");
        (p, id)
    }

    #[test]
    fn the_plug_ins_of_others_are_told_the_beats_that_are_heard() {
        let (mut p, id) = project();
        let close = |a: f64, b: f64| (a - b).abs() < 1e-6;
        // On each beat that is heard, a whole number, and the first of a bar where one starts.
        let right = |p: &Project, tempo: f64| {
            let all = of_event(p, &p.audio_tracks[0].events[0]);
            assert!(all.len() > 10);
            let mut last = f64::NEG_INFINITY;
            for b in all {
                let is = pulse(p, b.time);
                let off = is.beat - is.beat.round();
                assert!(off.abs() < 1e-5 && (is.beat.round() as i64).rem_euclid(4) == i64::from(b.place), "{b:?} {is:?}");
                assert!(close(is.tempo, tempo) && is.beat > last && is.beat > -1e-5, "{is:?}");
                last = is.beat;
            }
        };
        right(&p, 120.0);
        // Before it and after it, it goes on.
        let at = |p: &Project, t: f64| pulse(p, s(t));
        assert!(close(at(&p, 2.0).beat - at(&p, 0.0).beat, 4.0) && at(&p, 0.0).beat >= 0.0);
        assert!(close(at(&p, 25.0).beat - at(&p, 21.0).beat, 8.0));
        // Cut in two, nothing is seen.
        let whole = [3.0, 9.9, 10.1, 30.0].map(|t| at(&p, t));
        edit::split(&mut p, id, s(10.0));
        assert_eq!(p.audio_tracks[0].events.len(), 2);
        assert!([3.0, 9.9, 10.1, 30.0].map(|t| at(&p, t)).iter().zip(whole).all(|(a, b)| close(a.beat, b.beat) && a.tempo == b.tempo));
        // Half as fast: so are they.
        let (mut slow, _) = project();
        slow.audio_tracks[0].events[0].playback_rate = 0.5;
        right(&slow, 60.0);
        slow.audio_tracks[0].events[0].velocity = Some(Envelope::constant(1.5));
        right(&slow, 90.0);
        // Played by hand, each beat has its own length.
        let (mut free, _) = project();
        free.media[0].beats.as_mut().unwrap().free = (0..60).map(|k| s(0.3 + k as f64 * 0.5 + f64::from(k % 2) * 0.1)).collect();
        for (b, tempo) in of_event(&free, &free.audio_tracks[0].events[0]).iter().zip([100.0, 150.0].into_iter().cycle()) {
            assert!((pulse(&free, b.time + s(0.01)).tempo - tempo).abs() < 0.01, "{b:?} {:?}", pulse(&free, b.time + s(0.01)));
        }
        // No music that is known.
        p.media[0].beats = None;
        assert_eq!(at(&p, 3.0), Pulse { tempo: 120.0, beat: 6.0, bar: 4 });
    }

    fn clip(p: &mut Project, start: f64, length: f64) -> Id {
        let media = match p.media.iter().find(|m| m.name == "Clock") {
            Some(m) => m.id,
            None => p.add_media("Clock", MediaSource::VideoGenerator { generator: PluginRef::new("rveg.gen.clock", Default::default()), width: 32, height: 18 }),
        };
        let id = p.new_id();
        p.video_tracks[0].add(VideoEvent::new(id, media, s(start), s(length)));
        id
    }

    #[test]
    fn beats_follow_the_clip_that_plays_them() {
        let (mut p, id) = project();
        // Media 1.25 s (its first beat after 1 s) at timeline 2.25 s; beats 1, 5, 9… start bars.
        let all = between(&p, Time::ZERO, s(5.0), &[]);
        assert_eq!(times(&all), [2.25, 2.75, 3.25, 3.75, 4.25, 4.75]);
        assert_eq!(all.iter().map(|b| b.place).collect::<Vec<_>>(), [1, 2, 3, 0, 1, 2]);
        // Twice as fast: twice as close.
        edit::audio_event_mut(&mut p, id).unwrap().playback_rate = 2.0;
        assert_eq!(times(&between(&p, Time::ZERO, s(3.0), &[])), [2.125, 2.375, 2.625, 2.875]);
        assert!(between(&p, Time::ZERO, s(3.0), &[id]).is_empty());
        // Half its speed from 1 s into the clip: twice as far apart from there.
        let e = edit::audio_event_mut(&mut p, id).unwrap();
        (e.playback_rate, e.velocity) = (1.0, Some({
            use rveg_core::{Curve, Envelope, Keyframe};
            Envelope::from_keys([Keyframe::at(0.0, 1.0, Curve::Hold), Keyframe::at(1.0, 0.5, Curve::Hold)])
        }));
        assert_eq!(times(&between(&p, Time::ZERO, s(6.0), &[])), [2.25, 2.75, 3.5, 4.5, 5.5]);
        // Cut in two: no beat twice, none lost.
        edit::audio_event_mut(&mut p, id).unwrap().playback_rate = 1.0;
        let whole = times(&between(&p, Time::ZERO, s(30.0), &[]));
        edit::split(&mut p, id, s(4.25));
        assert_eq!(times(&between(&p, Time::ZERO, s(30.0), &[])), whole);
    }

    #[test]
    fn tempo_corrections() {
        let mut b = steady(120.0, 0.25, 3);
        b.double();
        assert_eq!((b.bpm, b.downbeat), (240.0, 2));
        let mut b = steady(120.0, 0.25, 3);
        let bars = |b: &Beats| b.between(0.0, 10.0).into_iter().filter(|(_, place)| *place == 0).map(|(t, _)| (t * 1000.0).round()).collect::<Vec<_>>();
        let before = bars(&b);
        b.halve();
        assert_eq!((b.bpm, b.first, b.downbeat), (60.0, s(0.75), 1));
        assert!(bars(&b).iter().all(|t| before.contains(t)), "bars still start on the same beats");
        let mut f = Beats { free: vec![s(0.0), s(0.5), s(1.1), s(1.6)], ..steady(115.0, 0.0, 1) };
        f.halve();
        assert_eq!(f.free, [s(0.5), s(1.6)]);
        f.double();
        assert_eq!(f.free.len(), 3);
        f.shift(s(0.1));
        assert_eq!(f.free[0], s(0.6));
        // Saved with the media, absent when unknown.
        let (p, _) = project();
        let json = crate::document::to_json(&p);
        assert!(json.contains("\"bpm\"") && crate::document::from_json(&json).unwrap() == p);
        assert_eq!(json.matches("\"beats\"").count(), 1);
    }

    #[test]
    fn every_other_beat_and_bars() {
        let (p, _) = project();
        let all = between(&p, Time::ZERO, s(6.0), &[]);
        let secs = |v: Vec<Time>| v.iter().map(|t| t.seconds()).collect::<Vec<_>>();
        assert_eq!(secs(Every::Bar.of(&all)), [3.75, 5.75]);
        assert_eq!(secs(Every::Two.of(&all)), [2.75, 3.75, 4.75, 5.75]);
        assert_eq!(secs(Every::Half.of(&all[..3])), [2.25, 2.5, 2.75, 3.0, 3.25]);
        // The grid goes on before and after the music.
        let g = grid(&p, Every::Bar, s(26.0));
        assert_eq!(secs(g[..3].to_vec()), [1.75, 3.75, 5.75]);
        assert!(g[g.len() - 1] >= s(26.0));
    }

    #[test]
    fn cutting_on_the_bars() {
        let (mut p, _) = project();
        let id = clip(&mut p, 3.0, 4.0);
        let made = cut(&mut p, &[id], Every::Bar);
        // 3.75 and 5.75 s, on the nearest frames.
        let starts: Vec<f64> = p.video_tracks[0].events.iter().map(|e| e.start.seconds()).collect();
        assert_eq!(made.len(), 2);
        assert!((starts[1] - 3.75).abs() <= 1.0 / 60.0 + 1e-9 && (starts[2] - 5.75).abs() <= 1.0 / 60.0 + 1e-9, "{starts:?}");
        assert!(p.validate().is_ok());
        assert!(starts.iter().all(|t| (t * 30.0 - (t * 30.0).round()).abs() < 1e-6), "whole frames");
    }

    #[test]
    fn laying_clips_on_the_beat() {
        let (mut p, _) = project();
        let ids = [clip(&mut p, 3.1, 1.3), clip(&mut p, 4.4, 0.8), clip(&mut p, 5.0, 2.0), clip(&mut p, 7.0, 1.0), clip(&mut p, 12.0, 1.0)];
        let rt = Runtime::for_project(&p);
        let picture = |p: &Project, id: Id| edit::video_event(p, id).unwrap().take_offset;
        let near = |t: Time, x: f64| (t.seconds() - x).abs() <= 1.0 / 60.0 + 1e-9;
        // The first three; the second and the third overlap by 0.2 s, the fourth touches.
        let mut own = p.clone();
        assert_eq!(lay(&mut own, &rt, &ids[..3], Every::Beat, Lengths::Own), 3);
        assert!(own.validate().is_ok(), "{:?}", own.validate());
        let at = |id: Id| edit::span(&own, id).map(|(a, b, _)| (a, b)).unwrap();
        // 3.25 → 4.75 (1.3 s: nearest beat to 4.55) → 5.25 or 5.75 → …
        assert!(near(at(ids[0]).0, 3.25), "{:?}", at(ids[0]));
        assert!(near(at(ids[0]).1, 4.75), "{:?}", at(ids[0]));
        assert_eq!(picture(&own, ids[0]), picture(&p, ids[0]), "same first picture");
        let overlap = at(ids[1]).1 - at(ids[2]).0;
        assert!((overlap.seconds() - 0.2).abs() < 1.0 / 29.0, "the overlap stays: {overlap:?}");
        let middle = (at(ids[1]).1.seconds() + at(ids[2]).0.seconds()) / 2.0;
        assert!(((middle - 0.25) * 2.0 - ((middle - 0.25) * 2.0).round()).abs() < 0.07, "centered on a beat: {middle}");
        assert_eq!(at(ids[3]).0, at(ids[2]).1, "the next clip still touches");
        // One bar each: 3.75, 5.75, 7.75, 9.75; the fourth moves on, and the fifth with it.
        let mut same = p.clone();
        lay(&mut same, &rt, &ids[..3], Every::Bar, Lengths::Same);
        assert!(same.validate().is_ok(), "{:?}", same.validate());
        let cuts: Vec<f64> = ids[..4].iter().map(|id| edit::span(&same, *id).unwrap().0.seconds()).collect();
        assert!((cuts[0] - 3.75).abs() < 0.02 && (cuts[1] - 5.75).abs() < 0.02 && (cuts[3] - 9.75).abs() < 0.02, "{cuts:?}");
        // Without a beat, nothing moves.
        let mut none = p.clone();
        none.media[0].beats = None;
        let before = none.clone();
        assert_eq!(lay(&mut none, &rt, &ids, Every::Beat, Lengths::Same), 0);
        assert!(cut(&mut none, &ids, Every::Beat).is_empty());
        assert_eq!(none, before);
    }
}
