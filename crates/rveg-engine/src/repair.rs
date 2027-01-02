//! A project whose file was damaged, or changed by hand, but can still be read: what would stop the
//! editor or a rendering is put right at once, on opening, and everything else is left as it is.
//!
//! What this version of the editor makes needs none of it (the bench checks it: `tests/robot.rs`).

use std::collections::HashSet;
use std::path::PathBuf;

use rveg_core::window::{Motion, Window};
use rveg_core::{Attach, Envelope, FLICKS_PER_SECOND, FrameRate, Lerp, ParamKind, ParamValue, PluginRef, Time};
use rveg_video::color::{Grade, Wheel};
use serde_json::Value;

use crate::beats::{MAX_BPM, MIN_BPM};
use crate::edit::{MAX_RATE, MIN_RATE};
use crate::model::{Around, AudioTrack, Fade, Id, MAX_SEMITONES, MediaItem, MediaSource, Project, ProjectSettings, Shared, Takes, VideoTrack};
use crate::registry::Registry;

/// Instants and identifiers beyond three years are damage: brought back to eleven days, so that
/// editing them does not make them absurd again. The limit itself is one of them: it is where [`Time::scale`] stops.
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
                (Some(i), _) if i.unsigned_abs() < ABSURD.unsigned_abs() => return 0,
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

    /// What follows a cross: a number that says nothing of where the cross was goes back to none.
    fn attached<'a>(&mut self, all: impl IntoIterator<Item = &'a mut Attach>) {
        let near = |v: f32| if v.abs() < 1e6 { v } else { 0.0 };
        for a in all {
            self.set(&mut a.from, |m| Motion { x: near(m.x), y: near(m.y), scale: if (1e-4..1e6).contains(&m.scale) { m.scale } else { 1.0 }, angle: near(m.angle) });
            self.set(&mut a.smooth, |v| v.clamp(0.0, 2.0));
        }
    }

    fn windows(&mut self, all: &mut [Window]) {
        self.attached(all.iter_mut().filter_map(|w| w.attach.as_mut()));
    }

    /// The settings of an effect, brought back within their limits when they are nowhere near them.
    fn effect(&mut self, known: &Registry, fx: &mut PluginRef) {
        self.attached(fx.attach.values_mut());
        self.windows(&mut fx.mask);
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

    /// The settings of a grade and of its layers: most are powers of two, and a large one makes
    /// light no number can hold.
    fn grade(&mut self, g: &mut Grade) {
        let near = |v: f32| if v.abs() > 20.0 { v.clamp(-10.0, 10.0) } else { v };
        // The gamma is itself a power of two that light is raised to.
        self.values(&mut g.gamma, |w| Wheel { x: w.x.clamp(-4.0, 4.0), y: w.y.clamp(-4.0, 4.0), master: w.master.clamp(-4.0, 4.0) });
        for curve in [&mut g.exposure, &mut g.temperature, &mut g.tint, &mut g.contrast, &mut g.pivot, &mut g.saturation, &mut g.vibrance] {
            self.values(curve, near);
        }
        for wheel in [&mut g.lift, &mut g.gain, &mut g.offset, &mut g.shadows, &mut g.midtones, &mut g.highlights] {
            self.values(wheel, |w| Wheel { x: near(w.x), y: near(w.y), master: near(w.master) });
        }
        for l in &mut g.layers {
            self.windows(&mut l.windows);
            self.grade(&mut l.correction);
        }
    }

    fn fade(&mut self, f: &mut Fade) {
        self.set(&mut f.length, |v| v.max(Time::ZERO));
    }
}

fn take_ids(takes: &Option<Takes>) -> impl Iterator<Item = u64> + '_ {
    takes.iter().flat_map(|t| &t.all).map(|t| t.id.0)
}

impl Project {
    /// Puts right what would make the project unusable. Returns how many things were.
    pub(crate) fn repair(&mut self) -> usize {
        let mut r = Repair(0);

        // Identifiers: each its own, below the next one.
        let largest = |p: &Project| {
            let media = p.media.iter().flat_map(|m| std::iter::once(m.id.0).chain(m.parts.iter().map(|part| part.id.0)).chain(m.crosses.iter().map(|c| c.id.0)).chain(m.filmings.iter().map(|f| f.id.0)).chain(m.cutouts.iter().map(|c| c.id.0)));
            let video = p.each_timeline().flat_map(|t| t.video).flat_map(|t| std::iter::once(t.id.0).chain(t.events.iter().flat_map(|e| std::iter::once(e.id.0).chain(e.slot.map(|s| s.id.0)).chain(take_ids(&e.takes)))));
            let audio = p.each_timeline().flat_map(|t| t.audio).flat_map(|t| std::iter::once(t.id.0).chain(t.events.iter().flat_map(|e| std::iter::once(e.id.0).chain(take_ids(&e.takes)))));
            let folders = p.folders.iter().chain(p.timelines.iter().flat_map(|t| &t.folders)).map(|f| f.id.0);
            let buses = p.buses.iter().chain(p.timelines.iter().flat_map(|t| &t.buses)).map(|b| b.id.0);
            let markers = p.markers.iter().chain(p.timelines.iter().flat_map(|t| &t.markers)).map(|m| m.id.0);
            let bins = p.media_folders.iter().map(|f| f.id.0);
            media.chain(bins).chain(video).chain(audio).chain(folders).chain(buses).chain(markers).max().unwrap_or(0)
        };
        self.next_id = self.next_id.max(largest(self) + 1);
        // Nothing was wrong with those that have none.
        crate::markers::adopt(self);
        // 0 is nobody's: where it is asked for, it is the master.
        let (mut seen, mut next) = (HashSet::from([Id(0)]), self.next_id);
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
            m.filmings.iter_mut().for_each(|f| own(&mut r, &mut f.id));
            m.cutouts.iter_mut().for_each(|c| own(&mut r, &mut c.id));
        }
        self.media_folders.iter_mut().for_each(|f| own(&mut r, &mut f.id));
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
        self.markers.iter_mut().for_each(|m| own(&mut r, &mut m.id));
        self.timelines.iter_mut().flat_map(|t| &mut Shared::make_mut(t).markers).for_each(|m| own(&mut r, &mut m.id));
        self.next_id = next;
        r.0 += self.repair_timelines() + crate::media_folders::tidy(self);

        let known = Registry::builtin();
        self.each_timeline_mut(|p| p.repair_tracks(&mut r, &known, &mut seen));
        let made = self.media.iter_mut().filter_map(|m| match &mut m.source {
            MediaSource::VideoGenerator { generator, .. } | MediaSource::AudioGenerator { generator } => Some(generator),
            MediaSource::File { .. } | MediaSource::Timeline => None,
        });
        made.for_each(|fx| r.effect(&known, fx));

        for m in &mut self.media {
            // A frame rate that is none.
            if m.reading.pictures.is_some_and(|rate| FrameRate::reduced(rate.num.into(), rate.den.into()).is_none()) {
                r.set(&mut m.reading.pictures, |_| Some(FrameRate::FPS_25));
            }
            r.keep(&mut m.parts, |part| part.end > part.start);
            r.keep(&mut m.cutouts, |c| !c.outlines.is_empty());
            r.keep(&mut m.filmings, |f| f.eyes.iter().any(Option::is_some));
            m.filmings.iter_mut().for_each(|f| r.set(&mut f.first, |v| v.clamp(0, i64::from(u32::MAX))));
            // Without a path, it is nowhere: what goes with it stays where it is.
            r.keep(&mut m.crosses, |c| !c.path.is_empty());
            for c in &mut m.crosses {
                // With an object that is not there, it stays where it was, and goes with what is there.
                if c.cutout.is_some_and(|o| m.cutouts.iter().all(|c| c.id != o)) {
                    (c.cutout, c.look) = (None, crate::cross::Look::default());
                    r.0 += 1;
                }
                // A surface that is none: its middle is still followed.
                if c.surface.as_ref().is_some_and(|s| !s.is_sound(c.path.len())) {
                    c.surface = None;
                    r.0 += 1;
                }
                // In a place nobody films, it is a surface like the others.
                if c.place.as_ref().is_some_and(|p| c.surface.is_none() || m.filmings.iter().all(|f| f.id != p.filming)) {
                    c.place = None;
                    r.0 += 1;
                }
                if let Some(p) = &mut c.place {
                    p.tidy(&mut |v, least, most, usual| r.set(v, |v| if v.is_finite() { v.clamp(least, most) } else { usual }));
                }
                let far = if c.cutout.is_some() { crate::object::FARTHEST } else { crate::cross::MAX_RADIUS };
                r.set(&mut c.look.radius, |v| v.clamp(crate::cross::MIN_RADIUS, far));
                c.look.about.iter_mut().for_each(|a| r.set(a, |v| v.clamp(-far, far)));
                r.set(&mut c.first, |v| v.clamp(0, i64::from(u32::MAX)));
                r.keep(&mut c.hidden, |(a, b)| a <= b);
                if !c.fixes.is_sorted() {
                    c.fixes.sort_unstable();
                    r.0 += 1;
                }
            }
            // A number that is not one of a sound: its parts would be among an endless list.
            r.keep(&mut m.apart, |a| a.first <= 1000 && a.of < a.first && a.span.is_none_or(|(from, to)| from >= Time::ZERO && to > from));
            for a in &mut m.apart {
                r.set(&mut a.gain, |v| if v.is_finite() { v.clamp(0.0, 1000.0) } else { 1.0 });
            }
            for c in &mut m.cutouts {
                r.set(&mut c.step, |v| v.clamp(1, 1000));
                r.set(&mut c.first, |v| v.clamp(0, i64::from(u32::MAX)));
                if c.shown.is_empty() {
                    // Without a picture to tell what it is, it could not be followed any further.
                    let seen = c.outlines.iter().position(|o| !o.is_nothing()).unwrap_or(0) as i64;
                    c.shown.push(crate::cutout::Shown { picture: c.first + c.step * seen, ..Default::default() });
                    r.0 += 1;
                }
                // Carried from a picture that has an outline, within those that have one.
                let known = c.shown.iter().map(|s| c.outline(s.picture).is_some()).collect::<Vec<_>>();
                let (first, last) = (c.first, c.last());
                for (s, known) in c.shown.iter_mut().zip(known) {
                    r.set(&mut s.carried, |to| to.filter(|_| known).map(|[a, b]| [a.clamp(first, s.picture), b.clamp(s.picture, last)]));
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
            // What was found is found again.
            r.keep(&mut m.talk, |t| [&t.heard, &*t.parts].iter().all(|spans| spans.iter().all(|(a, b)| *a >= Time::ZERO && a < b) && spans.is_sorted_by(|x, y| x.1 <= y.0)));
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
        let outputs = self.video_output_fx.iter_mut().chain(&mut self.master_fx).chain(self.buses.iter_mut().flat_map(|b| &mut b.fx));
        video.chain(audio).chain(outputs).for_each(|fx| r.effect(known, fx));
        let grades = self.video_tracks.iter_mut().flat_map(|t| t.events.iter_mut().map(|e| &mut e.grade).chain([&mut t.grade]));
        grades.chain([&mut self.video_output_grade]).flatten().for_each(|g| r.grade(g));

        for e in self.video_tracks.iter_mut().flat_map(|t| &mut t.events) {
            r.set(&mut e.start, |v| v.max(Time::ZERO));
            r.set(&mut e.playback_rate, rate);
            r.fade(&mut e.fade_in);
            r.fade(&mut e.fade_out);
            if let Some(v) = &mut e.velocity {
                r.values(v, speed);
            }
            r.attached(e.attach.as_mut());
            if let Some(pc) = &mut e.pan_crop {
                r.attached(pc.follow.as_mut().and_then(|f| f.window.attach.as_mut()));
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
        r.0 += crate::takes::tidy(self) + crate::folders::tidy(self) + crate::buses::tidy(self) + crate::duck::tidy(self);
        for t in &mut self.video_tracks {
            r.values(&mut t.opacity, |v| v.clamp(0.0, 1.0));
            r.keep(&mut t.events, |e| e.length > Time::ZERO);
            t.sort();
        }
        for t in &mut self.audio_tracks {
            r.values(&mut t.volume_db, |v| v.min(LOUD));
            r.values(&mut t.pan, |v| v.clamp(-1.0, 1.0));
            around(r, &mut t.around);
            t.sends.iter_mut().for_each(|s| r.values(&mut s.level_db, |v| v.min(LOUD)));
            r.keep(&mut t.events, |e| e.length > Time::ZERO);
            t.sort();
        }
        for b in &mut self.buses {
            r.values(&mut b.volume_db, |v| v.min(LOUD));
            r.values(&mut b.pan, |v| v.clamp(-1.0, 1.0));
            around(r, &mut b.around);
            b.sends.iter_mut().for_each(|s| r.values(&mut s.level_db, |v| v.min(LOUD)));
        }
        r.values(&mut self.master_volume_db, |v| v.min(LOUD));
        r.0 += usize::from(self.loudness.as_mut().is_some_and(crate::loud::Loudness::tidy));
        for m in &mut self.markers {
            r.set(&mut m.time, |v| v.max(Time::ZERO));
            r.set(&mut m.length, |v| v.max(Time::ZERO));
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

fn around(r: &mut Repair, a: &mut Around) {
    r.values(&mut a.depth, |v| v.clamp(0.0, 1.0));
    r.set(&mut a.center, |v| if v.is_finite() { v.clamp(0.0, 1.0) } else { 0.0 });
    r.set(&mut a.low_db, |v| if v.is_nan() { 0.0 } else { v.min(LOUD) });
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
    // Between white itself and the most that HDR says.
    if let Some(h) = &mut s.hdr {
        r.set(&mut h.peak, |v| v.clamp(rveg_video::color::REFERENCE_WHITE, 10_000.0));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::document::{from_json, to_json};
    use rveg_core::{Curve, Keyframe};
    use serde_json::json;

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
        p.settings.hdr = Some(rveg_video::color::Hdr { peak: -1.0, ..Default::default() });
        let e = &mut p.video_tracks[0].events[0];
        (e.start, e.playback_rate, e.media) = (Time::ZERO - Time::from_seconds(3.0), 0.0, Id(777_777));
        e.velocity = Some(Envelope::constant(-70_000.0));
        p.video_tracks[1].id = p.video_tracks[0].id;
        p.audio_tracks[0].id = Id(0);
        p.master_volume_db = Envelope::constant(9_000.0);
        assert!(p.validate().is_err());
        let back = from_json(&to_json(&p)).unwrap();
        assert_eq!(back.validate(), Ok(()));
        assert_eq!((back.settings.width, back.settings.frame_rate), (1920, FrameRate::FPS_30));
        assert_eq!(back.settings.hdr.map(|h| h.peak), Some(rveg_video::color::REFERENCE_WHITE));
        assert_eq!(back.video_tracks.iter().map(|t| t.events.len()).sum::<usize>(), clips);
        assert_ne!(back.audio_tracks[0].id, Id(0));
        assert_eq!(back.master_volume_db.value_at(Time::ZERO), LOUD);
        assert!(back.video_tracks[0].events.iter().any(|e| e.velocity == Some(Envelope::constant(-MAX_RATE))));
        assert!(back.media.iter().any(|m| m.id == Id(777_777)));
        // Numbers that would overflow.
        let far = to_json(&crate::demo::build()).replacen("\"start\": 0", "\"start\": 9223372036854775807", 1).replacen("\"value\": 1.0", "\"value\": 1e300", 1);
        let back = from_json(&far).unwrap();
        assert!(back.validate().is_ok() && back.duration() > Time::ZERO);
    }

    #[test]
    fn a_point_that_reached_the_limit_comes_back_from_it() {
        let limit = Time(i64::MAX / 2).min(Time::from_seconds(1e6).scale(1e6));
        assert_eq!(limit, Time(ABSURD), "where slowing down again and again stops");
        for (at, back) in [(limit, Time(FAR)), (limit + Time::from_seconds(5.0), Time(FAR)), (Time(ABSURD - 1), Time(ABSURD - 1)), (Time(1 - ABSURD), Time(1 - ABSURD)), (Time(-ABSURD), Time(-FAR))] {
            let mut point = json!({ "time": at.0 });
            assert_eq!(tame(&mut point), usize::from(at != back), "{at:?}");
            assert_eq!(point, json!({ "time": back.0 }), "{at:?}");
        }
    }

    #[test]
    fn what_follows_a_cross_from_nowhere_follows_it_from_where_it_is() {
        let good = Attach { from: Motion { x: 0.3, y: -0.2, scale: 1.4, angle: 170.0 }, smooth: 0.5, ..Attach::default() };
        // One on each kind of thing: the clip, a point of an effect, a mask, a window of a grade.
        let project = |a: &Attach| {
            let mut p = full();
            let e = &mut p.video_tracks[0].events[0];
            e.attach = Some(a.clone());
            e.fx[0].attach.insert("center".into(), a.clone());
            e.fx[0].mask[0].attach = Some(a.clone());
            e.grade.as_mut().unwrap().layers[0].windows[0].attach = Some(a.clone());
            p
        };
        assert_eq!(project(&good).repair(), 0);
        for (from, smooth, back) in [
            ([0.3, -0.2, 0.0, 170.0], 0.5, [0.3, -0.2, 1.0, 170.0]),
            ([0.3, -0.2, -1.0, 170.0], 0.5, [0.3, -0.2, 1.0, 170.0]),
            ([1e15, -0.2, 1.4, 170.0], 0.5, [0.0, -0.2, 1.4, 170.0]),
            ([0.3, -1e15, 1e15, -1e15], 0.5, [0.3, 0.0, 1.0, 0.0]),
            ([0.3, -0.2, 1.4, 170.0], -7.0, [0.3, -0.2, 1.4, 170.0]),
        ] {
            let mut p = project(&Attach { from: from.into(), smooth, ..good.clone() });
            assert_eq!(p.repair(), 4, "{from:?} {smooth}");
            assert!(p == project(&Attach { from: back.into(), smooth: smooth.max(0.0), ..good.clone() }), "{from:?} {smooth}");
        }
    }

    #[test]
    fn a_cut_out_object_keeps_a_picture_that_tells_what_it_is() {
        use crate::cutout::{Cutout, Shown};
        use rveg_core::outline::Outline;
        let mut p = crate::demo::build();
        let mut c = Cutout::new(Id(900), Shown { picture: 33, ..Shown::default() }, 2, Outline::nothing());
        c.extend(true, [crate::cutout::tests::disc([0.0, 0.0], 0.2, 1.5)]);
        c.shown.clear();
        p.media[0].cutouts.push(c);
        assert_eq!(p.repair(), 1);
        let c = &p.media[0].cutouts[0];
        assert!(c.shown.len() == 1 && c.outline(c.shown[0].picture).is_some_and(|o| !o.is_nothing()), "{:?}", c.shown);
        assert_eq!(p.repair(), 0);
    }

    #[test]
    fn a_cross_lets_go_of_an_object_that_is_not_there() {
        use crate::cross::Cross;
        use crate::cutout::{Cutout, Shown, tests::disc};
        let mut p = crate::demo::build();
        let (object, cross) = (p.new_id(), p.new_id());
        let c = Cutout::new(object, Shown { picture: 3, ..Shown::default() }, 1, disc([0.1, 0.0], 0.2, 1.5));
        let on_it = Cross::on_object(cross, &c, 1.5);
        p.media[0].cutouts.push(c);
        p.media[0].crosses.push(on_it);
        assert_eq!((p.repair(), p.media[0].crosses[0].cutout), (0, Some(object)));
        p.media[0].cutouts.clear();
        assert_eq!((p.repair(), p.media[0].crosses[0].cutout, p.media[0].crosses[0].path.len()), (1, None, 1));
    }

    /// A clip of one second that uses all there is to grade, mask and frame a picture, on a graded track.
    fn full() -> Project {
        use rveg_core::path::Path;
        use rveg_core::window::{Join, Motion, Window, WindowKind};
        use rveg_video::color::{Curves, Grade, Wheel};
        use rveg_video::secondary::{Layer, Qualifier};
        let second = Time::from_seconds(1.0);
        let moving = |a: f32, b: f32| {
            Envelope::from_keys([Keyframe::at(0.0, a, Curve::Linear), Keyframe::at(1.0, b, Curve::Linear)])
        };
        let wheel = |x: f32, y: f32, master: f32| Envelope::constant(Wheel { x, y, master });
        let line = vec![[0.0, 0.02], [0.4, 0.5], [1.0, 0.95]];
        let hues = vec![[0.1, 0.4], [0.6, 0.7]];
        let plain = Grade {
            exposure: moving(0.4, -0.3),
            temperature: 0.3.into(),
            tint: (-0.2).into(),
            contrast: 1.2.into(),
            saturation: 1.3.into(),
            vibrance: 0.2.into(),
            lift: wheel(0.02, -0.01, 0.03),
            gamma: wheel(-0.03, 0.02, 0.1),
            gain: wheel(0.05, 0.01, -0.1),
            offset: wheel(0.01, 0.0, 0.02),
            shadows: wheel(0.02, 0.01, 0.1),
            midtones: wheel(0.01, 0.03, -0.1),
            highlights: wheel(-0.02, 0.01, 0.1),
            curves: Curves { master: line.clone(), red: line.clone(), hue_hue: hues.clone(), hue_sat: hues.clone(), hue_lum: hues.clone(), lum_sat: hues.clone(), sat_sat: hues, ..Curves::default() },
            ..Grade::default()
        };
        let windows: Vec<Window> = WindowKind::ALL
            .into_iter()
            .zip([Join::Add, Join::Subtract, Join::Add, Join::Intersect])
            .map(|(kind, join)| {
                let mut w = Window { join, ..Window::new(kind) };
                w.shape.each_value(|s| (s.x, s.angle, s.grow) = (0.05, 12.0, 0.01));
                w.track = Some(Envelope::constant(Motion { x: 0.01, y: 0.02, scale: 1.1, angle: 3.0 }));
                w
            })
            .collect();
        assert_ne!(windows[2].path.value_at(Time::ZERO), Path::default());
        let layer = |qualifier| Layer { opacity: 0.8.into(), correction: plain.clone(), qualifier, windows: windows.clone(), ..Layer::default() };
        let picky = Qualifier { use_hue: true, use_sat: true, use_lum: true, hue_width: 0.4, sat_low: 0.1, lum_low: 0.1, blur: 0.01, clean_black: 0.05, clean_white: 0.05, ..Qualifier::default() };
        let grade = Grade { layers: vec![layer(None), layer(Some(picky))], ..plain.clone() };

        let mut p = crate::demo::build();
        (p.settings.width, p.settings.height) = (64, 36);
        p.audio_tracks.clear();
        p.markers.clear();
        p.video_tracks.truncate(1);
        let t = &mut p.video_tracks[0];
        t.grade = Some(grade.clone());
        t.events.truncate(1);
        let e = &mut t.events[0];
        (e.start, e.length, e.grade, e.velocity) = (Time::ZERO, second, Some(grade.clone()), None);
        let registry = crate::registry::Registry::builtin();
        for id in ["rveg.gaussian_blur", "rveg.mask"] {
            e.fx.push(PluginRef { mask: windows.clone(), ..PluginRef::with_defaults(registry.info(id).unwrap()) });
        }
        e.pan_crop = Some(rveg_video::PanCrop::default_for((640, 360), (64, 36)));
        p.video_output_grade = Some(grade);
        let used: HashSet<Id> = [p.video_tracks[0].events[0].media].into();
        p.media.retain(|m| used.contains(&m.id));
        p
    }

    /// Where the numbers of a file are.
    fn numbers(v: &Value, at: String, all: &mut Vec<String>) {
        match v {
            Value::Number(_) => all.push(at),
            Value::Array(list) => list.iter().enumerate().for_each(|(i, v)| numbers(v, format!("{at}/{i}"), all)),
            Value::Object(list) => list.iter().for_each(|(k, v)| numbers(v, format!("{at}/{k}"), all)),
            _ => {}
        }
    }

    /// Each number of a project in turn made absurd (of those alike in a list, the first): it opens,
    /// or says why not, and its picture is made of numbers.
    #[test]
    fn whatever_number_is_damaged_the_picture_is_a_picture() {
        use crate::{Quality, Runtime, render_at};
        let p = full();
        assert_eq!(p.clone().repair(), 0);
        let whole: Value = serde_json::from_str(&to_json(&p)).unwrap();
        let mut places = Vec::new();
        numbers(&whole["project"], "/project".into(), &mut places);
        let mut alike = HashSet::new();
        places.retain(|p| alike.insert(p.split('/').map(|k| if k.parse::<u32>().is_ok() { "N" } else { k }).collect::<Vec<_>>().join("/")));
        assert!(places.len() > 200, "{}", places.len());
        let registry = std::sync::Arc::new(crate::registry::Registry::builtin());
        let next = std::sync::atomic::AtomicUsize::new(0);
        let faults = std::sync::Mutex::new(Vec::new());
        std::thread::scope(|s| {
            for _ in 0..std::thread::available_parallelism().map_or(2, |n| n.get().min(8)) {
                s.spawn(|| {
                    while let Some(place) = places.get(next.fetch_add(1, std::sync::atomic::Ordering::Relaxed)) {
                        let was = whole.pointer(place).unwrap().as_f64().unwrap_or(1.0);
                        for new in [json!(i64::MAX), json!(i64::MIN), json!(1e300), json!(4e9), json!(0), json!(-1), json!(was * 1000.0), json!(was * -1000.0)] {
                            let mut file = whole.clone();
                            *file.pointer_mut(place).unwrap() = new.clone();
                            let seen = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                                let Ok(p) = from_json(&file.to_string()) else { return true };
                                let mut rt = Runtime::new(registry.clone());
                                rt.sync(&p);
                                let q = Quality::preview((9.0 / p.settings.height as f32).min(1.0));
                                render_at(&p, &rt, Time::from_seconds(0.5), q).pixels().iter().all(|p| [p.r, p.g, p.b, p.a].iter().all(|v| v.is_finite()))
                            }));
                            if !matches!(seen, Ok(true)) {
                                faults.lock().unwrap().push(format!("{place} = {new}"));
                            }
                        }
                    }
                });
            }
        });
        let faults = faults.into_inner().unwrap();
        assert!(faults.is_empty(), "{} faults:\n{}", faults.len(), faults.join("\n"));
    }
}
