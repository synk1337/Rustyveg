//! Speed ramps ready to use: shapes of a clip's velocity envelope, over the whole clip or repeated
//! on the beat of the music.
//!
//! A shape gives speeds; the envelope made from it is then scaled so that the clip still starts and
//! ends on the same pictures: it keeps its place on the timeline and never runs out of media, where
//! the usual "speed curves" make the clip longer or shorter and break the cuts around it.

use serde::{Deserialize, Serialize};

use rveg_core::i18n::n_;
use rveg_core::{Curve, Envelope, Keyframe, MAX_VELOCITY, MIN_VELOCITY, Time, VelocityMap};

use crate::beats::{self, Every};
use crate::edit;
use crate::model::{Id, Project};

/// A ready-made speed ramp.
#[derive(Debug)]
pub struct SpeedPreset {
    pub id: &'static str,
    pub name: &'static str,
    /// What it does, in one sentence.
    pub about: &'static str,
    /// Repeated on the beat, over this many intervals; `None`: once over the clip.
    pub beats: Option<u32>,
    /// (Where, 0..1 of the clip or in intervals; speed; curve to the next point).
    points: &'static [(f64, f64, Curve)],
}

use Curve::{Hold, Linear, Slow, Smooth};

pub const SPEED_PRESETS: &[SpeedPreset] = &[
    SpeedPreset { id: "speed.up", name: n_("Speed up"), about: n_("Starts in slow motion and ends fast"), beats: None, points: &[(0.0, 0.4, Smooth), (1.0, 2.6, Linear)] },
    SpeedPreset { id: "speed.down", name: n_("Slow down"), about: n_("Starts fast and ends in slow motion"), beats: None, points: &[(0.0, 2.6, Smooth), (1.0, 0.4, Linear)] },
    SpeedPreset {
        id: "speed.slow_middle",
        name: n_("Slow middle"),
        about: n_("Fast, slow motion on the key moment, fast again"),
        beats: None,
        points: &[(0.0, 2.8, Linear), (0.28, 2.8, Smooth), (0.4, 0.3, Linear), (0.68, 0.3, Smooth), (0.8, 2.8, Linear), (1.0, 2.8, Linear)],
    },
    SpeedPreset {
        id: "speed.fast_middle",
        name: n_("Fast middle"),
        about: n_("Slow motion, a burst of speed, slow motion again"),
        beats: None,
        points: &[(0.0, 0.5, Linear), (0.3, 0.5, Smooth), (0.42, 4.0, Linear), (0.6, 4.0, Smooth), (0.72, 0.5, Linear), (1.0, 0.5, Linear)],
    },
    SpeedPreset { id: "speed.fast_in", name: n_("Fast start"), about: n_("Rushes in, then settles: to come out of a cut"), beats: None, points: &[(0.0, 5.0, Smooth), (0.3, 0.7, Linear), (1.0, 0.7, Linear)] },
    SpeedPreset { id: "speed.fast_out", name: n_("Fast end"), about: n_("Calm, then rushes out: to lead into a cut"), beats: None, points: &[(0.0, 0.7, Linear), (0.7, 0.7, Slow), (1.0, 5.0, Linear)] },
    SpeedPreset {
        id: "speed.waves",
        name: n_("Ups and downs"),
        about: n_("Fast and slow in turn, four times"),
        beats: None,
        points: &[
            (0.0, 3.0, Linear),
            (0.1, 3.0, Smooth),
            (0.18, 0.4, Linear),
            (0.34, 0.4, Smooth),
            (0.42, 3.0, Linear),
            (0.5, 3.0, Smooth),
            (0.58, 0.4, Linear),
            (0.76, 0.4, Smooth),
            (0.84, 3.0, Linear),
            (1.0, 3.0, Linear),
        ],
    },
    SpeedPreset {
        id: "speed.freeze",
        name: n_("Short freeze"),
        about: n_("The picture stops for a moment in the middle, then goes on"),
        beats: None,
        points: &[(0.0, 1.3, Linear), (0.4, 1.3, Smooth), (0.45, 0.0, Linear), (0.6, 0.0, Smooth), (0.65, 1.3, Linear), (1.0, 1.3, Linear)],
    },
    SpeedPreset {
        id: "speed.rewind",
        name: n_("Rewind"),
        about: n_("Goes back for a moment, then plays it again faster"),
        beats: None,
        points: &[(0.0, 1.4, Linear), (0.42, 1.4, Smooth), (0.48, -1.0, Linear), (0.66, -1.0, Smooth), (0.72, 2.2, Linear), (1.0, 2.2, Linear)],
    },
    SpeedPreset {
        id: "speed.beat_hit",
        name: n_("Hits"),
        about: n_("Top speed on each beat, slow motion until the next one"),
        beats: Some(1),
        points: &[(0.0, 4.0, Smooth), (0.4, 0.35, Linear), (0.82, 0.35, Slow)],
    },
    SpeedPreset {
        id: "speed.beat_slow",
        name: n_("Slow beats"),
        about: n_("Slow motion on each beat, fast in between"),
        beats: Some(1),
        points: &[(0.0, 0.3, Linear), (0.3, 0.3, Smooth), (0.55, 3.0, Linear), (0.75, 3.0, Smooth)],
    },
    SpeedPreset {
        id: "speed.beat_freeze",
        name: n_("Freezes"),
        about: n_("The picture stops on each beat, then catches up"),
        beats: Some(1),
        points: &[(0.0, 0.0, Hold), (0.3, 2.4, Smooth), (0.98, 1.0, Hold)],
    },
    SpeedPreset {
        id: "speed.beat_rewind",
        name: n_("Rewinds"),
        about: n_("Goes back a little on each beat, then forward again"),
        beats: Some(1),
        points: &[(0.0, -1.0, Linear), (0.22, -1.0, Smooth), (0.35, 2.0, Linear), (0.92, 2.0, Smooth)],
    },
    SpeedPreset { id: "speed.beat_turns", name: n_("Fast and slow"), about: n_("One interval fast, the next one in slow motion"), beats: Some(2), points: &[(0.0, 2.6, Hold), (1.0, 0.4, Hold)] },
];

pub fn preset(id: &str) -> Option<&'static SpeedPreset> {
    SPEED_PRESETS.iter().find(|s| s.id == id)
}

/// How a preset is applied.
#[derive(Copy, Clone, Debug, PartialEq)]
pub struct SpeedOptions {
    /// The beats that carry it (presets on the beat).
    pub every: Every,
    /// 0: normal speed throughout; 1: the preset as it is; above: stronger.
    pub strength: f64,
    /// The clip starts and ends on the same pictures as before.
    pub same_ends: bool,
}

impl Default for SpeedOptions {
    fn default() -> SpeedOptions {
        SpeedOptions { every: Every::Beat, strength: 1.0, same_ends: true }
    }
}

/// A speed taken away from (or toward) normal by `strength`; a forward speed stays forward.
fn stronger(v: f64, strength: f64) -> f64 {
    let s = 1.0 + (v - 1.0) * strength;
    if v >= 0.0 { s.max(0.0) } else { s }
}

impl SpeedPreset {
    /// Its shape over 0..1 (one clip, or four beats), for a drawing.
    pub fn outline(&self, strength: f64) -> Envelope<f64> {
        let unit = Time::from_seconds(1.0);
        match self.beats {
            None => self.over_clip(unit, strength),
            Some(n) => {
                let grid: Vec<Time> = (0..=4).map(|k| Time(unit.0 * k / 4)).collect();
                self.over_beats(&grid, 0, n, unit, strength)
            }
        }
    }

    fn over_clip(&self, length: Time, strength: f64) -> Envelope<f64> {
        Envelope::from_keys(self.points.iter().map(|(x, v, c)| Keyframe::new(length.scale(*x), stronger(*v, strength), *c))).even()
    }

    /// Repeated on `grid` (instants of the clip that cover it whole); `first`: the rank of its first
    /// interval in the music, so that the clips of a montage alternate together.
    fn over_beats(&self, grid: &[Time], first: usize, span: u32, length: Time, strength: f64) -> Envelope<f64> {
        let mut keys = Vec::new();
        for (i, w) in grid.windows(2).enumerate() {
            let turn = ((first + i) as u32 % span) as f64;
            for (x, v, c) in self.points.iter().filter(|(x, ..)| *x >= turn && *x < turn + 1.0) {
                keys.push(Keyframe::new(w[0] + (w[1] - w[0]).scale(*x - turn), stronger(*v, strength), *c));
            }
        }
        // The last interval goes toward the beat after it.
        let (x, v, c) = self.points[0];
        debug_assert_eq!(x, 0.0);
        if span == 1 {
            keys.push(Keyframe::new(grid[grid.len() - 1], stronger(v, strength), c));
        }
        // Only the points around the clip (one on each side), as after a trim.
        Envelope::from_keys(keys).even().split_at(Time::ZERO).1.split_at(length).0
    }

    /// The envelope for a clip that lasts `length`. `grid` covers it for a preset on the beat (see
    /// [`beats::grid`]), in clip time; `advance`: seconds of media the clip has to go through.
    pub fn envelope(&self, length: Time, grid: &[Time], first: usize, options: &SpeedOptions, advance: Option<f64>) -> Option<Envelope<f64>> {
        let shape = match self.beats {
            None => self.over_clip(length, options.strength),
            Some(span) if grid.len() >= 2 => self.over_beats(grid, first, span, length, options.strength),
            Some(_) => return None,
        };
        Some(match advance {
            Some(target) => scaled_to(&shape, length, target),
            None => shape,
        })
    }
}

/// `shape` with its speeds multiplied so that the clip goes through `target` seconds of media, as
/// closely as the limits of the speed allow.
fn scaled_to(shape: &Envelope<f64>, length: Time, target: f64) -> Envelope<f64> {
    let times = |f: f64| Envelope::from_keys(shape.keys().iter().map(|k| Keyframe { value: (k.value * f).clamp(MIN_VELOCITY, MAX_VELOCITY), ..k.clone() }));
    let through = |f: f64| VelocityMap::new(times(f)).source_offset(length);
    if target <= 0.0 || through(1.0) <= 0.0 {
        return shape.clone();
    }
    let (mut lo, mut hi) = (0.0, 1.0);
    while through(hi) < target && hi < 64.0 {
        (lo, hi) = (hi, hi * 2.0);
    }
    for _ in 0..60 {
        let mid = (lo + hi) / 2.0;
        if through(mid) < target { lo = mid } else { hi = mid }
    }
    times(hi)
}

/// Seconds of media (before the playback rate) that a clip goes through.
pub fn advance(p: &Project, id: Id) -> Option<f64> {
    let (start, end, _) = edit::span(p, id)?;
    Some(match edit::velocity(p, id) {
        Some(v) => VelocityMap::new(v.clone()).source_offset(end - start),
        None => (end - start).seconds(),
    })
}

/// Gives the clip `id`, video or audio, the speed ramp `preset`. `through`: the seconds of media it must go
/// through when it keeps its ends ([`advance`] before the ramp). `false`: nothing done (no such
/// clip, or a preset on the beat without a known beat).
pub fn apply(p: &mut Project, id: Id, preset: &SpeedPreset, options: &SpeedOptions, through: f64) -> bool {
    let Some((start, end, _)) = edit::span(p, id) else { return false };
    let (mut grid, mut first) = (Vec::new(), 0);
    if preset.beats.is_some() {
        let Some(found) = beats::grid_of_clip(p, options.every, start, end) else { return false };
        (grid, first) = found;
    }
    let Some(env) = preset.envelope(end - start, &grid, first, options, options.same_ends.then_some(through)) else { return false };
    edit::velocity_mut(p, id).map(|v| *v = Some(env)).is_some()
}

/// The speed curve of a clip, kept to be given to others: points in clip time, exactly as they are.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SpeedCurve {
    pub points: Envelope<f64>,
    /// The length of the clip it comes from.
    pub length: Time,
}

/// Where a kept curve goes in a clip.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub enum Place {
    /// From the start of the clip, its points as far from one another as they were.
    #[default]
    Start,
    /// The same, its first change of speed at the cursor; the clip keeps its speed around it.
    Cursor,
    /// Shorter or longer, to last as long as the clip.
    Whole,
}

/// How long the speed takes to join a curve put in the middle of a clip, and to leave it.
const JOIN: Time = Time::from_millis(150);

impl SpeedCurve {
    /// The curve `points` of a clip that lasts `length`: the points hidden past its edges, but the
    /// ones its ends go toward, are left out.
    pub fn new(points: &Envelope<f64>, length: Time) -> SpeedCurve {
        SpeedCurve { points: points.split_at(Time::ZERO).1.split_at(length).0, length }
    }

    /// That of the clip `id`. `None`: it plays at normal speed.
    pub fn of(p: &Project, id: Id) -> Option<SpeedCurve> {
        let (start, end, _) = edit::span(p, id)?;
        Some(SpeedCurve::new(edit::velocity(p, id)?, end - start))
    }

    /// The points between which the speed changes: without the steady speed before them and after.
    fn changes(&self) -> &[Keyframe<f64>] {
        let keys = self.points.keys();
        let steady = |i: &usize| keys[*i].value == keys[*i + 1].value;
        let first = (0..keys.len() - 1).find(|i| !steady(i)).unwrap_or(0);
        let last = (0..keys.len() - 1).rev().find(|i| !steady(i)).map_or(0, |i| i + 1);
        &keys[first..=last]
    }

    /// When its last change of speed ends, for a drawing that leaves the steady rest out.
    pub fn busy(&self) -> Time {
        self.changes().last().map_or(Time::ZERO, |k| k.time).max(Time::ZERO)
    }

    /// The curve of a clip that lasts `length` and has the curve `now`, once given this one. `at`:
    /// the cursor, in clip time, for [`Place::Cursor`].
    pub fn placed(&self, now: Option<&Envelope<f64>>, length: Time, place: Place, at: Time) -> Envelope<f64> {
        match place {
            Place::Start => self.points.clone(),
            Place::Whole => self.points.stretched(length.seconds() / self.length.seconds()),
            Place::Cursor => {
                let normal = edit::normal_speed();
                let now = now.unwrap_or(&normal);
                let new = self.changes();
                let shift = at - new[0].time;
                let (from, to) = (at, new[new.len() - 1].time + shift);
                let kept = |k: &&Keyframe<f64>| k.time < from || k.time > to;
                let mut keys: Vec<Keyframe<f64>> = now.keys().iter().filter(kept).cloned().collect();
                // What the speed was just before and is just after, unless a point is nearer, or it
                // is the ramp's and does not change.
                let (before, after) = (now.keys().iter().rev().find(|k| k.time < from), now.keys().iter().find(|k| k.time > to));
                for (t, next, end) in [(from - JOIN, before, &new[0]), (to + JOIN, after, &new[new.len() - 1])] {
                    let v = now.value_at(t);
                    let near = next.is_some_and(|k| (k.time - if t < from { from } else { to }).0.abs() < JOIN.0);
                    let steady = v == end.value && next.is_none_or(|k| k.value == v);
                    if t > Time::ZERO && !near && !steady {
                        keys.push(Keyframe { even: true, ..Keyframe::new(t, v, Smooth) });
                    }
                }
                keys.extend(new.iter().map(|k| Keyframe { time: k.time + shift, ..k.clone() }));
                // Leaving it is smooth too.
                if let Some(k) = keys.iter_mut().find(|k| k.time == to) {
                    (k.curve, k.even) = (Smooth, true);
                }
                Envelope::from_keys(keys)
            }
        }
    }
}

/// Gives the clip `id`, video or audio, a kept curve. `cursor`: on the timeline. `false`: nothing
/// done (no such clip, or the cursor is not over it).
pub fn give(p: &mut Project, id: Id, curve: &SpeedCurve, place: Place, cursor: Time) -> bool {
    let Some((start, end, _)) = edit::span(p, id) else { return false };
    if place == Place::Cursor && !(start..end).contains(&cursor) {
        return false;
    }
    let new = curve.placed(edit::velocity(p, id), end - start, place, cursor - start);
    edit::velocity_mut(p, id).map(|v| *v = Some(new)).is_some()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::beats::Beats;
    use crate::model::*;
    use rveg_core::PluginRef;
    use rveg_core::params::values;

    fn s(x: f64) -> Time {
        Time::from_seconds(x)
    }

    /// Music at 100 from 1.3 s, and a 3 s clip at 2 s.
    fn project() -> (Project, Id) {
        let mut p = Project::new(ProjectSettings { width: 32, height: 18, ..Default::default() });
        let music = p.add_media("Music", MediaSource::AudioGenerator { generator: PluginRef::new("rveg.gen.demo_song", values([("length", 60.0.into())])) });
        p.media[0].beats = Some(Beats { bpm: 100.0, first: s(0.0), free: Vec::new(), bar: 4, downbeat: 0 });
        let a = p.new_id();
        p.add_audio_track("A").add(AudioEvent::new(a, music, s(1.3), s(20.0)));
        let clock = p.add_media("Clock", MediaSource::VideoGenerator { generator: PluginRef::new("rveg.gen.clock", Default::default()), width: 32, height: 18 });
        let id = p.new_id();
        p.add_video_track("V").add(VideoEvent::new(id, clock, s(2.0), s(3.0)).with_take_offset(s(4.0)));
        (p, id)
    }

    #[test]
    fn every_preset_keeps_the_ends_of_the_clip() {
        for preset in SPEED_PRESETS {
            for strength in [0.3, 1.0, 1.4] {
                for every in Every::ALL {
                    let (mut p, id) = project();
                    let o = SpeedOptions { every, strength, same_ends: true };
                    let through = advance(&p, id).unwrap();
                    assert!(apply(&mut p, id, preset, &o, through), "{}", preset.id);
                    let e = edit::video_event(&p, id).unwrap();
                    assert!((e.source_seconds(e.length) - 7.0).abs() < 1e-6, "{} at {strength}, {every:?}: ends at {}", preset.id, e.source_seconds(e.length));
                    assert_eq!(e.source_seconds(Time::ZERO), 4.0);
                    let env = e.velocity.as_ref().unwrap();
                    assert!(env.keys().iter().all(|k| (MIN_VELOCITY..=MAX_VELOCITY).contains(&k.value)));
                    assert!(env.keys().iter().filter(|k| k.time < Time::ZERO).count() <= 1 && env.keys().iter().filter(|k| k.time > e.length).count() <= 1);
                    assert!(p.validate().is_ok());
                }
            }
        }
    }

    #[test]
    fn a_kept_curve_goes_to_another_clip_as_it_is() {
        let (mut p, id) = project();
        let curve = |keys: &[(f64, f64)]| Envelope::from_keys(keys.iter().map(|(t, v)| Keyframe::at(*t, *v, Smooth)));
        let times = |e: &Envelope<f64>| e.keys().iter().map(|k| ((k.time.seconds() * 1e4).round() / 1e4, (k.value * 1e4).round() / 1e4)).collect::<Vec<_>>();
        assert_eq!(SpeedCurve::of(&p, id), None);
        // A steady speed, two hits, the steady speed again: up to a point hidden past the end.
        let hits = [(-1.0, 1.0), (0.5, 1.0), (0.7, 3.0), (1.0, 0.5), (1.5, 0.5), (4.0, 0.5), (6.0, 2.0)];
        *edit::velocity_mut(&mut p, id).unwrap() = Some(curve(&hits));
        let kept = SpeedCurve::of(&p, id).unwrap();
        assert_eq!((times(&kept.points), kept.length, kept.busy()), (hits[..6].to_vec(), s(3.0), s(1.0)));
        // Written and read back.
        assert_eq!(serde_json::from_str::<SpeedCurve>(&serde_json::to_string(&kept).unwrap()).unwrap(), kept);
        // On a clip twice as long: as it was, or over the whole of it.
        assert_eq!(kept.placed(None, s(6.0), Place::Start, s(1.0)), kept.points);
        assert_eq!(times(&kept.placed(None, s(6.0), Place::Whole, s(1.0)))[1..4], [(1.0, 1.0), (1.4, 3.0), (2.0, 0.5)]);
        // At the cursor: only the hits, and the speed there was around them.
        let there = curve(&[(0.0, 0.8), (2.2, 5.0), (5.0, 0.8)]);
        let put = kept.placed(Some(&curve(&[(0.0, 0.8)])), s(6.0), Place::Cursor, s(2.0));
        assert_eq!(times(&put), [(0.0, 0.8), (1.85, 0.8), (2.0, 1.0), (2.2, 3.0), (2.5, 0.5), (2.65, 0.8)]);
        assert_eq!((put.value_at(s(1.0)), put.value_at(s(5.0))), (0.8, 0.8));
        let over = kept.placed(Some(&there), s(6.0), Place::Cursor, s(2.0));
        assert_eq!(over.keys().iter().filter(|k| k.time == s(2.2)).map(|k| k.value).collect::<Vec<_>>(), [3.0], "what was under it is gone");
        assert!((over.value_at(s(2.65)) - there.value_at(s(2.65))).abs() < 1e-9 && over.value_at(s(5.0)) == 0.8);
        // The same speed after it: no point is added there, only the one before.
        assert_eq!(times(&kept.placed(Some(&curve(&[(0.0, 1.0), (4.0, 0.5)])), s(6.0), Place::Cursor, s(4.5))).len(), 6);
        // At the very start, nothing comes before.
        assert_eq!(times(&kept.placed(None, s(6.0), Place::Cursor, Time::ZERO)), [(0.0, 1.0), (0.2, 3.0), (0.5, 0.5), (0.65, 1.0)]);
        // One speed for the whole clip has no change: it starts at the cursor.
        let steady = SpeedCurve { points: Envelope::constant(0.5), length: s(3.0) };
        assert_eq!(steady.busy(), Time::ZERO);
        // The cursor has to be over the clip (2 s to 5 s).
        assert!(!give(&mut p, id, &kept, Place::Cursor, s(6.0)) && give(&mut p, id, &kept, Place::Cursor, s(3.0)));
        assert!(give(&mut p, id, &kept, Place::Start, s(6.0)) && p.validate().is_ok());
        assert_eq!(edit::velocity(&p, id), Some(&kept.points));
    }

    #[test]
    fn a_hit_falls_on_each_beat() {
        let (mut p, id) = project();
        let o = SpeedOptions { same_ends: false, ..Default::default() };
        assert!(apply(&mut p, id, preset("speed.beat_hit").unwrap(), &o, 3.0));
        let env = edit::video_event(&p, id).unwrap().velocity.clone().unwrap();
        // Beats at 1.3 + 0.6 k: 2.5, 3.1… on the timeline, 0.5, 1.1… in the clip.
        for k in 0..5 {
            let t = 0.5 + 0.6 * k as f64;
            assert!((env.value_at(s(t)) - 4.0).abs() < 1e-3, "beat at {t}: {}", env.value_at(s(t)));
            assert!(env.value_at(s(t + 0.3)) < 0.5, "slow after it");
        }
        // One bar in two when it alternates, whatever the clip: 1.3–1.9 fast, 1.9–2.5 slow…
        assert!(apply(&mut p, id, preset("speed.beat_turns").unwrap(), &o, 3.0));
        let env = edit::video_event(&p, id).unwrap().velocity.clone().unwrap();
        assert!((env.value_at(s(0.2)) - 0.4).abs() < 1e-9 || (env.value_at(s(0.2)) - 2.6).abs() < 1e-9);
        assert!((env.value_at(s(0.2)) - env.value_at(s(1.3))).abs() < 1e-9, "two intervals later, the same");
        assert!((env.value_at(s(0.2)) - env.value_at(s(0.7))).abs() > 1.0, "the next one, the other");
        // No beat known: refused, and the clip is unchanged.
        p.media[0].beats = None;
        let before = p.clone();
        assert!(!apply(&mut p, id, preset("speed.beat_hit").unwrap(), &o, 3.0));
        assert_eq!(p, before);
    }

    #[test]
    fn strength_goes_from_normal_speed_to_the_preset() {
        let up = preset("speed.up").unwrap();
        assert!(up.outline(0.0).keys().iter().all(|k| (k.value - 1.0).abs() < 1e-9));
        assert_eq!(up.outline(1.0).keys()[1].value, 2.6);
        assert!(preset("speed.freeze").unwrap().outline(1.5).keys().iter().all(|k| k.value >= 0.0), "a freeze does not go backward");
        // Identifiers and names are unique.
        for (i, a) in SPEED_PRESETS.iter().enumerate() {
            assert!(SPEED_PRESETS[i + 1..].iter().all(|b| b.id != a.id && b.name != a.name));
            assert!(a.points.iter().zip(a.points.iter().skip(1)).all(|(x, y)| x.0 < y.0), "{}", a.id);
        }
    }
}
