//! Another music under a montage: what fell on the beats of the old one falls on those of the new
//! one. The cuts, the ramps, the camera moves and the effects follow; a clip still shows its best
//! instant on the same beat, and a sound effect strikes where it did.
//!
//! A song twice as fast does not make the montage twice as short: the tempos are compared at the
//! nearest beat, its double or its half.

use std::collections::HashMap;

use rveg_core::{ParamValue, PluginRef, Time};
use rveg_video::color::Grade;

use crate::beats::{self, Beats, on_frame};
use crate::edit;
use crate::model::{Id, MediaSource, Project};
use crate::runtime::Runtime;
use crate::slots::{self, Choice};
use crate::sounds;

/// Where each instant of the timeline goes.
#[derive(Clone, Debug, PartialEq)]
pub struct Map {
    /// Instants, before and after, in seconds: the beats.
    knots: Vec<(f64, f64)>,
    /// How much longer things last before the first one and after the last one.
    slope: f64,
}

impl Map {
    /// Nothing moves.
    fn still() -> Map {
        Map { knots: vec![(0.0, 0.0)], slope: 1.0 }
    }

    fn seconds(&self, t: f64) -> f64 {
        let i = self.knots.partition_point(|k| k.0 <= t);
        let (first, last) = (self.knots[0], self.knots[self.knots.len() - 1]);
        if i == 0 {
            return first.1 + (t - first.0) * self.slope;
        }
        if i == self.knots.len() {
            return last.1 + (t - last.0) * self.slope;
        }
        let (a, b) = (self.knots[i - 1], self.knots[i]);
        a.1 + (t - a.0) / (b.0 - a.0) * (b.1 - a.1)
    }

    pub fn at(&self, t: Time) -> Time {
        if *self == Map::still() { t } else { Time::from_seconds(self.seconds(t.seconds())).max(Time::ZERO) }
    }
}

/// What changing the music did.
#[derive(Clone, Debug, PartialEq)]
pub struct Changed {
    /// The montage was laid on the beats of the new one: their tempos were known.
    pub on_beat: bool,
    /// It lasts this many times what it lasted.
    pub longer: f64,
    /// The new music stops before the montage does.
    pub short: bool,
    pub map: Map,
}

/// The music of the montage: the sound that plays the longest without a picture, one whose beat is
/// known rather than another.
pub fn music(p: &Project, rt: &Runtime) -> Option<Id> {
    let mut lasts: HashMap<Id, Time> = HashMap::new();
    for e in p.audio_tracks.iter().flat_map(|t| t.on()) {
        let made = p.media_item(e.media).is_some_and(|m| matches!(m.source, MediaSource::VideoGenerator { .. }));
        if !made && edit::linked_picture(p, e).is_none() && !sounds::is_effect(p, rt, e.media) {
            *lasts.entry(e.media).or_default() += e.length;
        }
    }
    let known = |m: &Id| p.media_item(*m).is_some_and(|m| m.beats.is_some());
    lasts.into_iter().max_by_key(|(m, t)| (known(m), *t, *m)).map(|(m, _)| m)
}

/// Where the montage plays its music from: the instant of the media under the start of its first
/// clip.
pub fn starts(p: &Project, music: Id) -> Option<Time> {
    p.audio_tracks.iter().flat_map(|t| t.on()).filter(|e| e.media == music).min_by_key(|e| e.start).map(|e| e.take_offset)
}

/// Beats and their numbers, the first of a bar, the usual gap.
type OldBeats = (Vec<(f64, i64)>, i64, f64);

/// The beats a music gives to the timeline, numbered: a silence between two of its clips counts
/// for the beats it would have had. With them, their usual gap in seconds.
fn old_beats(p: &Project, music: Id) -> Option<OldBeats> {
    let others: Vec<Id> = p.audio_tracks.iter().flat_map(|t| &t.events).filter(|e| e.media != music).map(|e| e.id).collect();
    let all = beats::between(p, Time::ZERO, p.duration(), &others);
    let mut gaps: Vec<f64> = all.windows(2).map(|w| (w[1].time - w[0].time).seconds()).collect();
    gaps.sort_by(f64::total_cmp);
    let gap = *gaps.get(gaps.len() / 2)?;
    let mut numbered: Vec<(f64, i64)> = Vec::new();
    let mut downbeat = None;
    for b in &all {
        let t = b.time.seconds();
        let n = match numbered.last() {
            // Two clips of the music that do not go on from each other: the beats of one of them.
            Some((last, _)) if t - last < gap * 0.5 => continue,
            Some((last, n)) => n + ((t - last) / gap).round().max(1.0) as i64,
            None => 0,
        };
        if b.starts_bar() {
            downbeat.get_or_insert(n);
        }
        numbered.push((t, n));
    }
    Some((numbered, downbeat.unwrap_or(0), gap))
}

/// The beats of the new music at the pace nearest to `gap` seconds (its own, or one out of two…).
fn at_pace(mut new: Beats, gap: f64) -> Beats {
    let edge = std::f64::consts::SQRT_2;
    for _ in 0..4 {
        let ratio = new.period() / gap;
        if ratio > edge && new.bpm * 2.0 <= beats::MAX_BPM {
            new.double();
        } else if ratio < 1.0 / edge && new.bpm / 2.0 >= beats::MIN_BPM {
            new.halve();
        }
    }
    new
}

/// Where the timeline goes, and the instant of the song under its start, for the song to start
/// from `from` or near it. `start`: when the old music starts.
fn lay_out(old: &(Vec<(f64, i64)>, i64, f64), new: &Beats, song: Option<f64>, start: f64, from: f64) -> (Map, f64) {
    let (beats, downbeat, gap) = old;
    let period = new.period();
    let slope = period / gap;
    let last = beats[beats.len() - 1].1;
    let listed = new.between(0.0, song.unwrap_or(from + (last as f64 + 64.0) * period));
    // The song goes on at the same pace before its first beat and past its last one.
    let beat = |j: i64| match listed.get(j.max(0) as usize) {
        Some((t, _)) if j >= 0 => *t,
        _ if listed.is_empty() => new.first.seconds() + j as f64 * period,
        _ if j < 0 => listed[0].0 + j as f64 * period,
        _ => listed[listed.len() - 1].0 + (j - listed.len() as i64 + 1) as f64 * period,
    };
    let bars: Vec<i64> = listed.iter().enumerate().filter(|(_, b)| b.1 == 0).map(|(j, _)| j as i64).collect();
    // The instant of the song under the start of the music, if the bar that starts on its beat `j`
    // comes on the first bar of the montage.
    let (first, _) = beats[0];
    let under = |j: i64| beat(j - downbeat) - (first - start) * slope;
    let nearest = |all: &mut dyn Iterator<Item = i64>| all.min_by(|a, b| (under(*a) - from).abs().total_cmp(&(under(*b) - from).abs()));
    let j = nearest(&mut bars.iter().copied().filter(|j| under(*j) >= -1e-6)).or_else(|| nearest(&mut bars.iter().copied())).unwrap_or(*downbeat);
    // The start of the timeline stays its start.
    let shift = first * slope - beat(j - downbeat);
    let knots = beats.iter().map(|(t, n)| (*t, beat(j - downbeat + n) + shift)).collect();
    (Map { knots, slope }, -shift)
}

/// The keyframes of these effects, and of their masks, `k` times as far from the start of their clip.
pub(crate) fn effects_last(all: &mut [PluginRef], k: f64) {
    for fx in all {
        for v in fx.params.values_mut() {
            if let ParamValue::Float(curve) = v {
                *curve = curve.stretched(k);
            }
        }
        fx.mask.iter_mut().for_each(|w| *w = w.stretched(k));
    }
}

fn effects_go(all: &mut [PluginRef], map: &Map) {
    for fx in all {
        for v in fx.params.values_mut() {
            if let ParamValue::Float(curve) = v {
                *curve = curve.retimed(|t| map.at(t));
            }
        }
        fx.mask.iter_mut().for_each(|w| *w = w.retimed(|t| map.at(t)));
    }
}

fn windows_go(grade: Option<&mut Grade>, map: &Map) {
    grade.into_iter().flat_map(|g| &mut g.layers).flat_map(|l| &mut l.windows).for_each(|w| *w = w.retimed(|t| map.at(t)));
}

/// Moves everything but the clips of `music` where `map` says.
fn retime(p: &mut Project, rt: &Runtime, music: Id, map: &Map) {
    let rate = p.settings.frame_rate;
    let frame = rate.frame_duration();
    let slots = slots::all(p, rt);
    // The best instant of each place, in its media: it stays under the same beat.
    let mut held: HashMap<Id, f64> = HashMap::new();
    for s in &slots {
        let Some(at) = slots::hit(p, &s.clips).and_then(|(id, t)| edit::video_event(p, id).map(|e| e.source_seconds(t))) else { continue };
        let sounds = s.clips.iter().flat_map(|id| edit::linked_sounds(p, *id));
        held.extend(s.clips.iter().copied().chain(sounds).map(|id| (id, at)));
    }
    // How much longer a clip lasts, put on the frames; and there, without that: a clip shorter than a
    // frame lasts one, but what it shows is as far as before from the best instant of its place.
    let longer = |start: Time, length: Time, lasts: Time| {
        let (k, there) = (lasts.seconds() / length.seconds(), (map.at(start + length) - map.at(start)).seconds() / length.seconds());
        // Nothing goes before the start of the timeline: there, what is left keeps its pace.
        let there = if there > 1e-3 { there } else { 1.0 };
        (if length < frame { there } else { k }, if (k - there).abs() > there * 0.02 { there } else { k })
    };
    let kept = |id: Id, offset: Time, k: f64| held.get(&id).map_or(offset, |hit| Time::from_seconds((hit + (offset.seconds() - hit) * k).max(0.0)));
    for t in &mut p.video_tracks {
        for e in &mut t.events {
            let start = on_frame(map.at(e.start), rate);
            let end = on_frame(map.at(e.end()), rate).max(start + frame);
            let (k, far) = longer(e.start, e.length, end - start);
            (e.start, e.length) = (start, end - start);
            e.velocity = e.velocity.as_ref().map(|v| v.stretched(k));
            e.pan_crop = e.pan_crop.as_ref().map(|pc| pc.stretched(k));
            e.opacity = e.opacity.stretched(k);
            for f in [&mut e.fade_in, &mut e.fade_out] {
                f.length = f.length.scale(k);
            }
            effects_last(&mut e.fx, k);
            e.grade = e.grade.as_ref().map(|g| g.stretched(k));
            e.take_offset = kept(e.id, e.take_offset, far);
        }
        t.opacity = t.opacity.retimed(|t| map.at(t));
        effects_go(&mut t.fx, map);
        windows_go(t.grade.as_mut(), map);
        t.sort();
    }
    // What goes with a picture lasts as it does; a sound effect strikes at the same place of the
    // music; anything else keeps its length.
    let mut moved: Vec<(Id, Option<Time>)> = Vec::new();
    let mut moments: HashMap<Id, Time> = HashMap::new();
    for e in p.audio_tracks.iter().flat_map(|t| &t.events).filter(|e| e.media != music) {
        if held.contains_key(&e.id) || edit::linked_picture(p, e).is_some() {
            moved.push((e.id, None));
            continue;
        }
        let strikes = if sounds::is_effect(p, rt, e.media) {
            let moment = *moments.entry(e.media).or_insert_with(|| rt.audio(e.media).map_or(Time::ZERO, |src| Time::from_seconds(rveg_audio::sounds::moment(src.as_ref()))));
            sounds::strike(e, moment)
        } else {
            None
        };
        moved.push((e.id, Some(strikes.unwrap_or(Time::ZERO))));
    }
    for (id, strikes) in moved {
        let Some(e) = edit::audio_event_mut(p, id) else { continue };
        if let Some(strikes) = strikes {
            let start = map.at(e.start + strikes) - strikes;
            if start < Time::ZERO {
                let cut = (Time::ZERO - start).min(e.length.scale(0.9)).min(e.length - Time(1));
                e.take_offset = e.source_time(cut);
                e.length -= cut;
            }
            e.start = start.max(Time::ZERO);
            continue;
        }
        let (start, end) = (map.at(e.start), map.at(e.end()));
        // Like its picture, on the frames.
        let (start, end) = (on_frame(start, rate), on_frame(end, rate).max(on_frame(start, rate) + frame));
        let (k, far) = longer(e.start, e.length, end - start);
        (e.start, e.length) = (start, end - start);
        e.velocity = e.velocity.as_ref().map(|v| v.stretched(k));
        e.volume = e.volume.as_ref().map(|v| v.stretched(k));
        for f in [&mut e.fade_in, &mut e.fade_out] {
            f.length = f.length.scale(k);
        }
        effects_last(&mut e.fx, k);
        e.take_offset = kept(e.id, e.take_offset, far);
    }
    for t in &mut p.audio_tracks {
        t.volume_db = t.volume_db.retimed(|t| map.at(t));
        t.pan = t.pan.retimed(|t| map.at(t));
        t.around = t.around.moved(|e| e.retimed(|t| map.at(t)));
        t.sends.iter_mut().for_each(|s| s.level_db = s.level_db.retimed(|t| map.at(t)));
        effects_go(&mut t.fx, map);
        t.sort();
    }
    for b in &mut p.buses {
        b.volume_db = b.volume_db.retimed(|t| map.at(t));
        b.pan = b.pan.retimed(|t| map.at(t));
        b.around = b.around.moved(|e| e.retimed(|t| map.at(t)));
        b.sends.iter_mut().for_each(|s| s.level_db = s.level_db.retimed(|t| map.at(t)));
        effects_go(&mut b.fx, map);
    }
    effects_go(&mut p.video_output_fx, map);
    windows_go(p.video_output_grade.as_mut(), map);
    effects_go(&mut p.master_fx, map);
    p.master_volume_db = p.master_volume_db.retimed(|t| map.at(t));
    p.markers.iter_mut().for_each(|m| m.time = map.at(m.time));

    // A clip that lasts longer may go past the end of its media: earlier in it, or slower.
    for s in slots.iter().filter(|s| !s.empty) {
        let Some(d) = rt.duration(s.media).filter(|_| !rt.is_still(s.media) && !rt.awaits_picture(s.media)) else { continue };
        let plays = s.clips.iter().filter_map(|id| edit::video_event(p, *id)).map(slots::played);
        let (a, b) = plays.fold((f64::INFINITY, f64::NEG_INFINITY), |(a, b), (c, d)| (a.min(c), b.max(d)));
        // One that already started again goes on doing so.
        if b > d.seconds() + 0.02 && s.plays.1 <= d.seconds() + 0.02 {
            slots::fill(p, rt, &s.clips, &Choice { media: s.media, range: Some((Time::from_seconds(a), Time::from_seconds(b))), best: None });
        }
    }
}

/// Puts the music `new` in the place of `old`, played from about `from`: the montage is laid again
/// on its beats, when both are known. `None`: nothing plays the old one, or the new one has no
/// sound.
pub fn change(p: &mut Project, rt: &Runtime, old: Id, new: Id, from: Time) -> Option<Changed> {
    let start = p.audio_tracks.iter().flat_map(|t| &t.events).filter(|e| e.media == old).map(|e| e.start).min()?;
    if !rt.has_audio(new) || !p.can_place(new) {
        return None;
    }
    let lasted = p.duration();
    let song = rt.duration(new).map(Time::seconds);
    let laid = old_beats(p, old).zip(p.media_item(new)?.beats.clone()).map(|(beats, new)| {
        let new = at_pace(new, beats.2);
        lay_out(&beats, &new, song, start.seconds(), from.seconds())
    });
    let on_beat = laid.is_some();
    let (map, under) = laid.unwrap_or((Map::still(), from.seconds() - start.seconds()));
    if on_beat {
        retime(p, rt, old, &map);
    }
    let mut short = false;
    for t in &mut p.audio_tracks {
        for e in t.events.iter_mut().filter(|e| e.media == old) {
            let (was, mut at) = (e.start, map.at(e.start));
            // The shortest of slivers still lasts.
            let end = map.at(e.end()).max(at + Time(1));
            // The montage may start before the song does.
            let before = -(under + at.seconds());
            if before > 0.0 {
                at = (at + Time::from_seconds(before)).min(end - Time(1));
            }
            let mut offset = Time::from_seconds((under + at.seconds()).max(0.0));
            if let Some(d) = rt.duration(new) {
                offset = offset.min(d - Time::from_seconds(0.1)).max(Time::ZERO);
                short |= (end - at) > d - offset + Time::from_seconds(0.05);
                e.length = (end - at).min(d - offset);
            } else {
                e.length = end - at;
            }
            e.volume = e.volume.as_ref().map(|v| v.retimed(|t| (map.at(was + t) - at).max(Time::ZERO)));
            (e.media, e.stream, e.start, e.take_offset, e.playback_rate, e.velocity, e.semitones) = (new, 0, at, offset, 1.0, None, 0.0);
        }
        t.sort();
    }
    // The metronome of a template has done its time.
    let metronome = |m: &MediaSource| matches!(m, MediaSource::AudioGenerator { generator } if generator.plugin == rveg_audio::source::METRONOME_ID);
    if p.media_item(old).is_some_and(|m| metronome(&m.source)) && sounds::uses(p, old) == 0 {
        p.media.retain(|m| m.id != old);
    }
    slots::number_cards(p, rt);
    let longer = if lasted > Time::ZERO { p.duration().seconds() / lasted.seconds() } else { 1.0 };
    Some(Changed { on_beat, longer, short, map })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{AudioEvent, VideoEvent};
    use crate::slots::tests::{Bench, s};
    use rveg_core::params::values;
    use rveg_core::{Curve, Envelope, Keyframe};

    fn steady(bpm: f64, first: f64, downbeat: u32) -> Beats {
        Beats { bpm, first: s(first), free: Vec::new(), bar: 4, downbeat }
    }

    fn song(b: &mut Bench, name: &str, lasts: f64, beats: Option<Beats>) -> Id {
        let id = b.p.add_media(name, MediaSource::AudioGenerator { generator: PluginRef::new("rveg.gen.tone", values([("length", (lasts as f32).into())])) });
        b.p.media.iter_mut().find(|m| m.id == id).unwrap().beats = beats;
        b.rt.sync(&b.p);
        id
    }

    /// Four clips of a second (two beats) on a music at 120, whose bars start at 1 s.
    fn montage() -> (Bench, Id, Vec<Id>) {
        let mut b = Bench::new();
        let game = b.film("game.mp4", (1920, 1080), 60.0, &[]);
        let old = song(&mut b, "old", 60.0, Some(steady(120.0, 0.0, 2)));
        let id = b.p.new_id();
        b.p.add_audio_track("Music").add(AudioEvent::new(id, old, Time::ZERO, s(8.0)));
        let clips: Vec<Id> = (0..4).map(|i| b.clip(0, game, 1.0 + 1.0 * f64::from(i), 1.0, 10.0 * f64::from(i) + 5.0)).collect();
        (b, old, clips)
    }

    #[test]
    fn the_cuts_go_on_the_beats_of_the_new_music() {
        let (mut b, old, clips) = montage();
        // The slow motion of the second clip, a sound effect on the third cut, a marker.
        let e = edit::video_event_mut(&mut b.p, clips[1]).unwrap();
        e.velocity = Some(Envelope::from_keys([Keyframe::at(0.0, 2.0, Curve::Linear), Keyframe::at(0.5, 0.2, Curve::Hold), Keyframe::at(1.0, 0.2, Curve::Hold)]));
        let (_, at) = slots::hit(&b.p, &[clips[1]]).unwrap();
        let shown = b.video(clips[1]).source_seconds(at);
        let whip = rveg_audio::sounds::library().into_iter().find(|s| s.name.contains("hoosh")).unwrap();
        let whip = sounds::media_for(&mut b.p, "w", &MediaSource::AudioGenerator { generator: whip.generator });
        b.rt.sync(&b.p);
        let shape = sounds::Shape::of(b.rt.audio(whip).unwrap().as_ref()).unwrap();
        let whip = sounds::place(&mut b.p, &b.rt, whip, shape, s(3.0), None);
        b.p.add_marker(crate::model::Marker::new(s(4.0), ""));

        // At 150, bars from 0.3 s.
        let new = song(&mut b, "new", 60.0, Some(steady(150.0, 0.3, 0)));
        assert_eq!(music(&b.p, &b.rt), Some(old));
        let done = change(&mut b.p, &b.rt, old, new, Time::ZERO).unwrap();
        assert!(done.on_beat && !done.short && (done.longer - 0.8).abs() < 0.01, "{done:?}");
        let beats: Vec<(f64, bool)> = beats::between(&b.p, Time::ZERO, s(6.0), &[]).iter().map(|b| (b.time.seconds(), b.starts_bar())).collect();
        for (id, start) in clips.iter().zip([0.8, 1.6, 2.4, 3.2]) {
            let e: &VideoEvent = b.video(*id);
            assert!((e.start.seconds() - start).abs() < 0.02 && (e.length.seconds() - 0.8).abs() < 0.02, "{:?}", e.start);
            assert!(beats.iter().any(|(t, _)| (t - start).abs() < 1e-3), "{beats:?}");
        }
        assert!(beats.iter().any(|(t, bar)| *bar && (t - 0.8).abs() < 1e-3), "a bar under the first cut, as before: {beats:?}");
        let e = b.video(clips[1]);
        let k = e.length.seconds();
        assert!((e.source_seconds(at.scale(k)) - shown).abs() < 0.01, "the same picture in the slow motion");
        let w = edit::audio_event(&b.p, whip).unwrap();
        assert!((sounds::strike(w, shape.moment).unwrap() + w.start - s(2.4)).seconds().abs() < 0.02 && w.length == shape.length, "it strikes on the same cut");
        assert!((b.p.markers[0].time.seconds() - 3.2).abs() < 0.01);
    }

    #[test]
    fn a_tempo_twice_as_fast_leaves_the_montage_as_long() {
        let (mut b, old, clips) = montage();
        let new = song(&mut b, "new", 60.0, Some(steady(236.0, 0.0, 0)));
        let done = change(&mut b.p, &b.rt, old, new, s(20.0)).unwrap();
        assert!((done.longer - 120.0 / 118.0).abs() < 0.01, "{}", done.longer);
        let from = starts(&b.p, new).unwrap().seconds();
        assert!((from - 20.0).abs() < 2.1, "it starts about where it was asked: {from}");
        assert!((b.video(clips[0]).start.seconds() - 120.0 / 118.0).abs() < 0.02);
        // And back: the same instants.
        change(&mut b.p, &b.rt, new, old, Time::ZERO).unwrap();
        assert!((b.video(clips[3]).start.seconds() - 4.0).abs() < 0.05, "{:?}", b.video(clips[3]).start);
    }

    #[test]
    fn without_a_beat_only_the_music_changes() {
        let (mut b, old, clips) = montage();
        let new = song(&mut b, "new", 5.0, None);
        let done = change(&mut b.p, &b.rt, old, new, s(1.0)).unwrap();
        assert_eq!((done.on_beat, done.short), (false, true));
        let e = &b.p.audio_tracks[0].events[0];
        assert_eq!((e.media, e.take_offset, e.length, b.video(clips[2]).start), (new, s(1.0), s(4.0), s(3.0)));
        assert!(change(&mut b.p, &b.rt, old, new, Time::ZERO).is_none(), "nothing plays it any more");
    }

    #[test]
    fn a_slower_music_does_not_go_past_the_end_of_a_clip() {
        let (mut b, old, clips) = montage();
        let short = b.film("short.mp4", (1920, 1080), 1.1, &[]);
        slots::fill(&mut b.p, &b.rt, &clips[..1], &Choice::whole(short)).unwrap();
        let new = song(&mut b, "new", 60.0, Some(steady(90.0, 0.0, 0)));
        change(&mut b.p, &b.rt, old, new, Time::ZERO).unwrap();
        let e = b.video(clips[0]);
        assert!((e.length.seconds() - 1.333).abs() < 0.02 && e.playback_rate < 0.84, "{} {}", e.length.seconds(), e.playback_rate);
        assert!(slots::played(e).1 <= 1.1 + 1e-6);
    }

    /// Found by the robot: laid closer together, their two ends fell on the same instant.
    #[test]
    fn a_sliver_of_the_music_still_lasts() {
        let (mut b, old, _) = montage();
        for i in 0..40 {
            let id = b.p.new_id();
            b.p.audio_tracks[0].add(AudioEvent::new(id, old, s(8.5) + Time(1_000_003 * i), Time(1)));
        }
        let new = song(&mut b, "new", 60.0, Some(steady(150.0, 0.0, 0)));
        change(&mut b.p, &b.rt, old, new, Time::ZERO).unwrap();
        assert_eq!(b.p.audio_tracks[0].events.len(), 41);
        assert!(b.p.audio_tracks[0].events.iter().all(|e| e.media == new && e.length > Time::ZERO));
    }

    #[test]
    fn a_sliver_of_a_clip_stays_beside_it() {
        let (mut b, old, clips) = montage();
        let end = b.video(clips[1]).end();
        let sliver = edit::split(&mut b.p, clips[1], end - Time(1))[0];
        let new = song(&mut b, "new", 60.0, Some(steady(150.0, 0.0, 0)));
        change(&mut b.p, &b.rt, old, new, Time::ZERO).unwrap();
        let (clip, sliver) = (b.video(clips[1]), b.video(sliver));
        assert_eq!(sliver.length, b.p.settings.frame_rate.frame_duration());
        assert!((sliver.take_offset.seconds() - slots::played(clip).1).abs() < 0.3, "{:?} after {:?}", sliver.take_offset, slots::played(clip));
    }
}
