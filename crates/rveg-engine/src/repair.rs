//! A project whose file was damaged, or changed by hand, but can still be read: what would stop the
//! editor or a rendering is put right at once, on opening, and everything else is left as it is.
//!
//! What this version of the editor makes needs none of it (the bench checks it: `tests/robot.rs`).

use std::collections::HashSet;
use std::path::PathBuf;

use rveg_core::{Envelope, FLICKS_PER_SECOND, FrameRate, Lerp, ParamKind, ParamValue, PluginRef, Time};
use serde_json::Value;

use crate::beats::{MAX_BPM, MIN_BPM};
use crate::edit::{MAX_RATE, MIN_RATE};
use crate::model::{AudioTrack, Fade, Id, MAX_SEMITONES, MediaItem, MediaSource, Project, ProjectSettings, Shared, VideoTrack};
use crate::registry::Registry;

/// Instants and identifiers beyond three years are damage: brought back to eleven days, so that
/// editing them does not make them absurd again.
const ABSURD: i64 = 100 * FAR;
const FAR: i64 = 1_000_000 * FLICKS_PER_SECOND;

/// The same for other numbers: a `f32` holds them, with room to multiply.
const HUGE: f64 = 1e3 * LARGE;
const LARGE: f64 = 1e15;

/// Numbers too large for anything, as read in the file. Returns how many.
pub(crate) fn tame(v: &mut Value) -> usize {
    match v {
        Value::Number(n) => {
            let tamed = match (n.as_i64(), n.as_f64()) {
                (Some(i), _) if (-ABSURD..=ABSURD).contains(&i) => return 0,
                (Some(i), _) => Value::from(i.clamp(-FAR, FAR)),
                (None, _) if n.is_u64() => Value::from(FAR),
                (None, Some(x)) if x.abs() <= HUGE => return 0,
                (None, x) => Value::from(x.unwrap_or(0.0).clamp(-LARGE, LARGE)),
            };
            *v = tamed;
            1
        }
        Value::Array(all) => all.iter_mut().map(tame).sum(),
        Value::Object(all) => all.values_mut().map(tame).sum(),
        _ => 0,
    }
}

/// Counts what it changes.
struct Repair(usize);

impl Repair {
    /// `value` becomes what `good` makes of it.
    fn set<T: Copy + PartialEq>(&mut self, value: &mut T, good: impl FnOnce(T) -> T) {
        let good = good(*value);
        if *value != good {
            *value = good;
            self.0 += 1;
        }
    }

    fn keep<T>(&mut self, all: &mut Vec<T>, good: impl FnMut(&T) -> bool) {
        let n = all.len();
        all.retain(good);
        self.0 += n - all.len();
    }

    fn values<T: Lerp + Copy + PartialEq>(&mut self, curve: &mut Envelope<T>, good: impl Fn(T) -> T) {
        curve.each_value(|v| self.set(v, &good));
    }

    /// The settings of an effect, brought back within their limits when they are nowhere near them.
    fn effect(&mut self, known: &Registry, fx: &mut PluginRef) {
        for spec in known.info(&fx.plugin).map_or(&[][..], |i| i.params) {
            match (&spec.kind, fx.params.get_mut(spec.id)) {
                (&ParamKind::Float { min, max, .. }, Some(ParamValue::Float(curve))) => {
                    let far = 10.0 * min.abs().max(max.abs()).max(1.0);
                    self.values(curve, |v| if v.abs() > far { v.clamp(min, max) } else { v });
                }
                (_, Some(ParamValue::Color(c))) => c.iter_mut().for_each(|c| self.set(c, |v| if v.abs() > 1000.0 { v.clamp(0.0, 1.0) } else { v })),
                _ => {}
            }
        }
    }

    fn fade(&mut self, f: &mut Fade) {
        self.set(&mut f.length, |v| v.max(Time::ZERO));
    }
}

impl Project {
    /// Puts right what would make the project unusable. Returns how many things were.
    pub(crate) fn repair(&mut self) -> usize {
        let mut r = Repair(0);

        // Identifiers: each its own, below the next one.
        let largest = |p: &Project| {
            let media = p.media.iter().flat_map(|m| std::iter::once(m.id.0).chain(m.parts.iter().map(|part| part.id.0)).chain(m.crosses.iter().map(|c| c.id.0)));
            let video = p.each_timeline().flat_map(|t| t.video).flat_map(|t| std::iter::once(t.id.0).chain(t.events.iter().flat_map(|e| std::iter::once(e.id.0).chain(e.slot.map(|s| s.id.0)))));
            let audio = p.each_timeline().flat_map(|t| t.audio).flat_map(|t| std::iter::once(t.id.0).chain(t.events.iter().map(|e| e.id.0)));
            media.chain(video).chain(audio).max().unwrap_or(0)
        };
        self.next_id = self.next_id.max(largest(self) + 1);
        let (mut seen, mut next) = (HashSet::new(), self.next_id);
        let mut own = |r: &mut Repair, id: &mut Id| {
            if !seen.insert(*id) {
                *id = Id(next);
                seen.insert(*id);
                next += 1;
                r.0 += 1;
            }
        };
        for m in &mut self.media {
            own(&mut r, &mut m.id);
            m.parts.iter_mut().for_each(|part| own(&mut r, &mut part.id));
            m.crosses.iter_mut().for_each(|c| own(&mut r, &mut c.id));
        }
        let mut tracks = |video: &mut [VideoTrack], audio: &mut [AudioTrack]| {
            for t in video {
                own(&mut r, &mut t.id);
                t.events.iter_mut().for_each(|e| own(&mut r, &mut e.id));
            }
            for t in audio {
                own(&mut r, &mut t.id);
                t.events.iter_mut().for_each(|e| own(&mut r, &mut e.id));
            }
        };
        tracks(&mut self.video_tracks, &mut self.audio_tracks);
        for t in self.timelines.iter_mut().map(Shared::make_mut) {
            tracks(&mut t.video_tracks, &mut t.audio_tracks);
        }
        self.next_id = next;
        r.0 += self.repair_timelines();

        let known = Registry::builtin();
        self.each_timeline_mut(|p| p.repair_tracks(&mut r, &known, &mut seen));
        let made = self.media.iter_mut().filter_map(|m| match &mut m.source {
            MediaSource::VideoGenerator { generator, .. } | MediaSource::AudioGenerator { generator } => Some(generator),
            MediaSource::File { .. } | MediaSource::Timeline => None,
        });
        made.for_each(|fx| r.effect(&known, fx));

        for m in &mut self.media {
            r.keep(&mut m.parts, |part| part.end > part.start);
            for c in &mut m.crosses {
                r.set(&mut c.look.radius, |v| v.clamp(crate::cross::MIN_RADIUS, crate::cross::MAX_RADIUS));
                c.look.about.iter_mut().for_each(|a| r.set(a, |v| v.clamp(-crate::cross::MAX_RADIUS, crate::cross::MAX_RADIUS)));
                r.set(&mut c.first, |v| v.clamp(0, i64::from(u32::MAX)));
                r.keep(&mut c.hidden, |(a, b)| a <= b);
                if !c.fixes.is_sorted() {
                    c.fixes.sort_unstable();
                    r.0 += 1;
                }
            }
            if let MediaSource::VideoGenerator { width, height, .. } = &mut m.source {
                r.set(width, |v| v.clamp(1, 16_384));
                r.set(height, |v| v.clamp(1, 16_384));
            }
            if let Some(b) = &mut m.beats {
                r.set(&mut b.bpm, |v| v.clamp(MIN_BPM, MAX_BPM));
                r.set(&mut b.bar, |v| v.clamp(1, 64));
                r.set(&mut b.downbeat, |v| v.min(b.bar - 1));
                if !b.free.is_sorted_by(|a, b| a < b) {
                    b.free.sort();
                    b.free.dedup();
                    r.0 += 1;
                }
            }
            for t in &mut m.transcripts {
                r.keep(&mut t.words, |w| w.start >= Time::ZERO && w.end >= w.start && !w.text.is_empty());
                if !t.words.is_sorted_by_key(|w| w.start) {
                    t.words.sort_by_key(|w| w.start);
                    r.0 += 1;
                }
                r.keep(&mut t.sounds, |s| s.start >= Time::ZERO && s.end >= s.start);
                if !t.sounds.is_sorted_by_key(|s| s.start) {
                    t.sounds.sort_by_key(|s| s.start);
                    r.0 += 1;
                }
            }
        }
        r.0
    }

    /// [`Project::repair`] for the timeline that is open: its tracks, its output, its markers.
    /// `seen`: the numbers that are taken.
    fn repair_tracks(&mut self, r: &mut Repair, known: &Registry, seen: &mut HashSet<Id>) {
        settings(r, &mut self.settings);
        let video = self.video_tracks.iter_mut().flat_map(|t| {
            let events = t.events.iter_mut().flat_map(|e| e.fx.iter_mut().chain([&mut e.fade_in_transition, &mut e.fade_out_transition, &mut e.transition].into_iter().flatten()));
            t.fx.iter_mut().chain(events)
        });
        let audio = self.audio_tracks.iter_mut().flat_map(|t| t.fx.iter_mut().chain(t.events.iter_mut().flat_map(|e| &mut e.fx)));
        let outputs = self.video_output_fx.iter_mut().chain(&mut self.master_fx);
        video.chain(audio).chain(outputs).for_each(|fx| r.effect(known, fx));

        for e in self.video_tracks.iter_mut().flat_map(|t| &mut t.events) {
            r.set(&mut e.start, |v| v.max(Time::ZERO));
            r.set(&mut e.playback_rate, rate);
            r.fade(&mut e.fade_in);
            r.fade(&mut e.fade_out);
            if let Some(v) = &mut e.velocity {
                r.values(v, speed);
            }
            if let Some(pc) = &mut e.pan_crop {
                // Far enough apart, so that editing it afterwards does not make it damage again.
                let place = |v: f64| if v.abs() > 1e10 { v.clamp(-1e7, 1e7) } else { v };
                r.values(&mut pc.frame, |mut f| {
                    // A frame of no size shows nothing.
                    (f.width, f.height) = (f.width.clamp(1e-6, 1e9), f.height.clamp(1e-6, 1e9));
                    (f.center_x, f.center_y) = (place(f.center_x), place(f.center_y));
                    f.rotation = f.rotation.clamp(-1e6, 1e6);
                    f
                });
            }
            r.values(&mut e.opacity, |v| v.clamp(0.0, 1.0));
            if let Some(s) = &mut e.slot {
                r.set(&mut s.slowed, |v| if v > 0.0 { v.clamp(crate::slots::SLOWEST, 1.0) } else { 1.0 });
            }
            for k in &mut e.transition_keys {
                r.set(&mut k.at, |v| v.clamp(-10.0, 10.0));
                r.set(&mut k.progress, |v| v.clamp(-10.0, 10.0));
            }
        }
        for e in self.audio_tracks.iter_mut().flat_map(|t| &mut t.events) {
            r.set(&mut e.start, |v| v.max(Time::ZERO));
            r.set(&mut e.playback_rate, rate);
            r.fade(&mut e.fade_in);
            r.fade(&mut e.fade_out);
            if let Some(v) = &mut e.velocity {
                r.values(v, speed);
            }
            r.set(&mut e.semitones, |v| v.clamp(-MAX_SEMITONES, MAX_SEMITONES));
            r.set(&mut e.gain_db, |v| v.min(LOUD));
            if let Some(v) = &mut e.volume {
                r.values(v, |v| v.min(LOUD));
            }
        }
        for t in &mut self.video_tracks {
            r.values(&mut t.opacity, |v| v.clamp(0.0, 1.0));
            r.keep(&mut t.events, |e| e.length > Time::ZERO);
            t.sort();
        }
        for t in &mut self.audio_tracks {
            r.values(&mut t.volume_db, |v| v.min(LOUD));
            r.values(&mut t.pan, |v| v.clamp(-1.0, 1.0));
            r.keep(&mut t.events, |e| e.length > Time::ZERO);
            t.sort();
        }
        r.values(&mut self.master_volume_db, |v| v.min(LOUD));
        for m in &mut self.markers {
            r.set(&mut m.time, |v| v.max(Time::ZERO));
        }
        self.markers.sort_by_key(|m| m.time);

        // A clip whose media is gone from the list: a file to be found again, so the clip stays.
        let known: HashSet<Id> = self.media.iter().map(|m| m.id).collect();
        let video = self.video_tracks.iter().flat_map(|t| t.events.iter().map(|e| e.media));
        let mut lost: Vec<Id> = video.chain(self.audio_tracks.iter().flat_map(|t| t.events.iter().map(|e| e.media))).filter(|m| !known.contains(m)).collect();
        lost.sort();
        lost.dedup();
        for id in lost {
            // Its number may be that of a track or of another clip.
            let new = if seen.insert(id) { id } else { self.new_id() };
            self.next_id = self.next_id.max(new.0 + 1);
            self.media.push(MediaItem::new(new, "?", MediaSource::File { path: PathBuf::new() }));
            let video = self.video_tracks.iter_mut().flat_map(|t| t.events.iter_mut().map(|e| &mut e.media));
            video.chain(self.audio_tracks.iter_mut().flat_map(|t| t.events.iter_mut().map(|e| &mut e.media))).filter(|m| **m == id).for_each(|m| *m = new);
            r.0 += 1;
        }
    }
}

/// The loudest a sound is made, in decibels: beyond, it is damage (and would be to the ears).
const LOUD: f32 = 60.0;

fn rate(r: f64) -> f64 {
    if r > 0.0 { r.clamp(MIN_RATE, MAX_RATE) } else { 1.0 }
}

/// The same for the speed at a point of a velocity curve, backwards too.
fn speed(v: f64) -> f64 {
    if v.abs() > 1e3 { v.clamp(-MAX_RATE, MAX_RATE) } else { v }
}

fn settings(r: &mut Repair, s: &mut ProjectSettings) {
    let usual = ProjectSettings::default();
    let even = |n: u32| n.clamp(2, 16_384).next_multiple_of(2);
    if s.width == 0 || s.height == 0 {
        (s.width, s.height) = (usual.width, usual.height);
        r.0 += 1;
    }
    r.set(&mut s.width, even);
    r.set(&mut s.height, even);
    if FrameRate::reduced(s.frame_rate.num.into(), s.frame_rate.den.into()).is_none() {
        r.set(&mut s.frame_rate, |_| usual.frame_rate);
    }
    if !(8_000..=384_000).contains(&s.sample_rate) {
        r.set(&mut s.sample_rate, |_| usual.sample_rate);
    }
    if !(1..=8).contains(&s.channels) {
        r.set(&mut s.channels, |_| usual.channels);
    }
    if let Some(b) = &mut s.motion_blur {
        r.set(&mut b.shutter, |v| v.clamp(0.0, 1.0));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::document::{from_json, to_json};

    #[test]
    fn a_healthy_project_is_left_alone() {
        let mut p = crate::demo::build();
        assert_eq!(p.repair(), 0);
        assert_eq!(p, crate::demo::build());
    }

    #[test]
    fn a_damaged_project_opens_with_what_is_left_of_it() {
        let mut p = crate::demo::build();
        let clips = p.video_tracks.iter().map(|t| t.events.len()).sum::<usize>();
        p.settings.width = 0;
        p.settings.frame_rate = FrameRate { num: 0, den: 0 };
        let e = &mut p.video_tracks[0].events[0];
        (e.start, e.playback_rate, e.media) = (Time::ZERO - Time::from_seconds(3.0), 0.0, Id(777_777));
        e.velocity = Some(Envelope::constant(-70_000.0));
        p.video_tracks[1].id = p.video_tracks[0].id;
        p.master_volume_db = Envelope::constant(9_000.0);
        assert!(p.validate().is_err());
        let back = from_json(&to_json(&p)).unwrap();
        assert_eq!(back.validate(), Ok(()));
        assert_eq!((back.settings.width, back.settings.frame_rate), (1920, FrameRate::FPS_30));
        assert_eq!(back.video_tracks.iter().map(|t| t.events.len()).sum::<usize>(), clips);
        assert_eq!(back.master_volume_db.value_at(Time::ZERO), LOUD);
        assert!(back.video_tracks[0].events.iter().any(|e| e.velocity == Some(Envelope::constant(-MAX_RATE))));
        assert!(back.media.iter().any(|m| m.id == Id(777_777)));
        // Numbers that would overflow.
        let far = to_json(&crate::demo::build()).replacen("\"start\": 0", "\"start\": 9223372036854775807", 1).replacen("\"value\": 1.0", "\"value\": 1e300", 1);
        let back = from_json(&far).unwrap();
        assert!(back.validate().is_ok() && back.duration() > Time::ZERO);
    }
}
