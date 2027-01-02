//! What each frame of the timeline is made of, without computing it.
//!
//! [`frame_prints`] gives a number for each frame: as long as it stays the same, so does the
//! picture. The RAM preview keeps its frames through the edits that way: those of the clips that
//! were not touched are still good, the others are computed again.
//!
//! It errs on the safe side: a frame may be computed again for nothing (a keyframe moved at the
//! other end of its clip), it never passes for good when it is not. Projects, tracks and clips are
//! taken apart field by field: a new field does not compile until its place is decided here. The
//! robot of `tests/robot.rs` checks the promise after each of its edits.

use std::collections::HashMap;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::PathBuf;

use rveg_core::window::{Object, Window};
use rveg_core::{Attach, PluginRef, Time};
use rveg_video::color::Grade;
use rveg_video::pancrop::PanCrop;
use serde::Serialize;

use crate::model::{Id, MediaSource, Project, ProjectSettings, VideoEvent, VideoTrack};
use crate::render_video::{Copies, Quality, is_matte, matte_of};
use crate::runtime::Runtime;

/// One number after another: the order counts.
fn mix(a: u64, b: u64) -> u64 {
    let x = (a.rotate_left(23) ^ b).wrapping_mul(0x9E37_79B9_7F4A_7C15);
    x ^ (x >> 32)
}

struct Printer<'a> {
    project: &'a Project,
    rt: &'a Runtime,
    q: Quality,
    buffer: Vec<u8>,
    media: HashMap<Id, u64>,
    luts: HashMap<PathBuf, u64>,
}

impl Printer<'_> {
    /// Print of a value, as the project file would write it.
    fn of(&mut self, value: &impl Serialize) -> u64 {
        self.buffer.clear();
        let _ = serde_json::to_writer(&mut self.buffer, value);
        hash(&self.buffer)
    }

    /// Print of a color grade, of a clip that shows `own` or of anything else; the file of its LUT counts with its date.
    fn grade(&mut self, g: Option<&Grade>, own: Option<Id>) -> u64 {
        let Some(g) = g.filter(|g| g.enabled) else { return 0 };
        let print = self.of(g);
        let grade = self.windows(g.layers.iter().flat_map(|l| &l.windows), own, print);
        let Some(lut) = &g.lut else { return grade };
        let rt = self.rt;
        let file = *self.luts.entry(rt.resolve(std::path::Path::new(&lut.path))).or_insert_with_key(|p| hash(&std::fs::metadata(p).and_then(|m| m.modified()).ok()));
        mix(grade, file)
    }

    /// Print of an effect chain (0: none that shows), of a clip that shows `own` or of anything else.
    fn chain(&mut self, chain: &[PluginRef], own: Option<Id>) -> u64 {
        chain.iter().filter(|r| r.enabled).fold(0, |all, r| {
            let print = self.of(r);
            let print = r.attach.values().fold(print, |all, a| mix(all, self.attached(a, 0)));
            mix(all, self.windows(r.mask.iter(), own, print))
        })
    }

    /// Print of a Pan/Crop, with the cross its frame goes with.
    fn frame(&mut self, pc: Option<&PanCrop>) -> u64 {
        let print = self.of(&pc);
        let cross = pc.and_then(|pc| pc.follow.as_ref()?.window.attach.as_ref());
        cross.map_or(print, |a| mix(print, self.crosses(a)))
    }

    fn crosses(&mut self, a: &Attach) -> u64 {
        let project = self.project;
        let crosses = project.media_item(a.media).map_or(&[][..], |m| &m.crosses).iter().filter(|c| a.holds(a.media, c.id));
        let filmings = project.media_item(a.media).map_or(&[][..], |m| &m.filmings);
        let filming = |c: &crate::cross::Cross| c.place.as_ref().and_then(|p| filmings.iter().find(|f| f.id == p.filming)).map_or(0, |f| f.print());
        crosses.fold(self.of(a), |all, c| mix(mix(all, self.of(c)), filming(c)))
    }

    /// Print of what moves the thing attached by `a`: the crosses of the media, and every clip that
    /// may show it.
    fn attached(&mut self, a: &Attach, depth: u32) -> u64 {
        let print = self.crosses(a);
        self.shown(a.media, print, depth)
    }

    /// Print of what a window is around: the outlines of the object, and every clip that may show it
    /// (in a clip that shows `own` itself, there is no other to look at).
    fn object(&mut self, o: &Object, own: Option<Id>) -> u64 {
        let project = self.project;
        let cutouts = project.media_item(o.media).map_or(&[][..], |m| &m.cutouts).iter().filter(|c| c.id == o.cutout);
        let print = cutouts.fold(0, |all, c| mix(all, hash(&(c.first, c.step, c.outlines.iter().map(|o| o.bytes()).collect::<Vec<_>>()))));
        if own == Some(o.media) { print } else { self.shown(o.media, print, 0) }
    }

    /// The print of what the windows are carried by, added to `print`.
    fn windows<'w>(&mut self, windows: impl Iterator<Item = &'w Window>, own: Option<Id>, print: u64) -> u64 {
        windows.fold(print, |print, w| {
            let print = w.attach.as_ref().map_or(print, |a| mix(print, self.attached(a, 0)));
            w.object.as_ref().map_or(print, |o| mix(print, self.object(o, own)))
        })
    }

    /// `print`, with every clip that may show `media`.
    fn shown(&mut self, media: Id, mut print: u64, depth: u32) -> u64 {
        let project = self.project;
        for (n, track) in project.video_tracks.iter().enumerate() {
            for e in track.events.iter().filter(|e| e.media == media) {
                let place = self.of(&(n, e.id, e.camera, (e.start, e.length, e.off), &e.stabilize, &e.attach));
                print = mix(mix(mix(print, place), self.frame(e.pan_crop.as_ref())), self.of(&(e.take_offset, e.playback_rate, &e.velocity, e.loop_media, e.resample)));
                if let Some(next) = e.attach.as_ref().filter(|_| depth < 3) {
                    print = mix(print, self.attached(next, depth + 1));
                }
            }
        }
        print
    }

    /// Print of the picture the surface `a` lays something on is in, when that matters: what is seen of the surface, and
    /// how the clips that show it look.
    fn film(&mut self, a: &Attach) -> u64 {
        let project = self.project;
        if !a.lay.is_some_and(|l| l.looks_at_it()) {
            return 0;
        }
        let seen = project.media_item(a.media).and_then(|m| crate::cutout::seen_of(&m.cutouts, a.cross));
        let print = seen.map_or(1, |c| self.object(&Object { media: a.media, cutout: c.id }, Some(a.media)));
        let clips = project.video_tracks.iter().flat_map(|t| &t.events).filter(|e| e.media == a.media);
        clips.fold(print, |print, e| {
            let print = mix(mix(print, self.chain(&e.fx, Some(e.media))), self.grade(e.grade.as_ref(), Some(e.media)));
            mix(print, self.of(&(e.off, &e.opacity)))
        })
    }

    fn transition(&mut self, r: Option<&PluginRef>) -> u64 {
        r.filter(|r| r.enabled).map_or(0, |r| self.of(r))
    }

    fn media(&mut self, id: Id) -> u64 {
        if let Some(print) = self.media.get(&id) {
            return *print;
        }
        let item = self.project.media_item(id);
        let source = match item.map(|m| &m.source) {
            // Written from the folder of the project or not, it is the same file.
            Some(MediaSource::File { path }) => hash(&self.rt.resolve(path)),
            source => self.of(&source),
        };
        let read = item.filter(|m| !m.reading.is_usual()).map_or(source, |m| mix(source, hash(&m.reading)));
        let print = mix(read, self.rt.picture_print(id));
        self.media.insert(id, print);
        print
    }

    /// What is beneath and above the tracks.
    fn whole(&mut self) -> u64 {
        let Project { settings, media: _, media_folders: _, video_tracks: _, audio_tracks: _, buses: _, video_output_fx, video_output_grade, master_fx: _, master_volume_db: _, show_master: _, loudness: _, markers: _, folders: _, open_timeline: _, timelines: _, sounds_follow: _, next_id: _ } = self.project;
        let ProjectSettings { width, height, frame_rate, sample_rate: _, channels: _, motion_blur, hdr } = settings;
        // Off, or in a quality that does not show it: the same picture.
        let open = motion_blur.filter(|_| self.q.motion_blur).map_or(0.0, |b| b.shutter);
        let settings = self.of(&(width, height, frame_rate, open, hdr));
        let quality = hash(&format!("{:?}", Quality { copies: Copies::Never, ..self.q }));
        let fx = self.chain(video_output_fx, None);
        // The effects of the output know where the project ends.
        let end = if fx == 0 { 0 } else { self.project.ends().0 as u64 };
        [quality, self.grade(video_output_grade.as_ref(), None), fx, end, rveg_video::font::edition()].into_iter().fold(settings, mix)
    }

    /// Print of a track: what applies to all its clips. `matte`: it is that of another one.
    /// Without its opacity when that moves: see [`frame_prints`].
    fn track(&mut self, track: &VideoTrack, matte: bool) -> u64 {
        let VideoTrack { id, name: _, events: _, fx, opacity, blend, muted: _, solo: _, show_opacity: _, grade, matte: _, folder: _, subtitles: _ } = track;
        // What shows a mask names the track; so does the one it is the matte of.
        let named = if matte || self.q.mask_view.is_some() { id.0 } else { 0 };
        let opacity = if opacity.is_constant() { self.of(opacity) } else { 1 };
        let matte = matte_of(self.project, track).map(|(m, _)| m);
        let rest = self.of(&(blend, matte));
        [opacity, rest, self.chain(fx, None), self.grade(grade.as_ref(), None)].into_iter().fold(named, mix)
    }

    /// Print of a clip, but for its fades and the transitions at its ends.
    fn event(&mut self, e: &VideoEvent) -> u64 {
        let VideoEvent {
            id,
            media,
            camera,
            start,
            length,
            // Those that are off are never asked for.
            off: _,
            group: _,
            take_offset,
            playback_rate,
            velocity,
            loop_media,
            resample,
            fx,
            pan_crop,
            attach,
            fade_in: _,
            fade_out: _,
            fade_in_transition: _,
            fade_out_transition: _,
            transition: _,
            transition_curve: _,
            transition_keys: _,
            grade,
            stabilize,
            opacity,
            blend,
            slot: _,
            // Those that wait do not show.
            takes: _,
        } = e;
        let named = if self.q.mask_view.is_some() { id.0 } else { 0 };
        let time = self.of(&(start, take_offset, playback_rate, velocity, loop_media, resample));
        let picture = self.of(&(stabilize, opacity, blend));
        let picture = mix(picture, self.frame(pan_crop.as_ref()));
        let picture = attach.as_ref().map_or(picture, |a| mix(picture, self.attached(a, 0)));
        let picture = attach.as_ref().map_or(picture, |a| mix(picture, self.film(a)));
        let fx = self.chain(fx, Some(*media));
        // The effects know where the clip ends.
        let length = if fx == 0 { 0 } else { length.0 as u64 };
        [self.media(*media), camera.map_or(0, |c| c.0), time, picture, fx, length, self.grade(grade.as_ref(), Some(*media))].into_iter().fold(named, mix)
    }
}

fn hash(value: &(impl Hash + ?Sized)) -> u64 {
    let mut h = DefaultHasher::new();
    value.hash(&mut h);
    h.finish()
}

/// Prints of the `count` frames that follow `first`, one every `step`, at quality `q`: two frames
/// of the same number have the same picture if they have the same print.
pub fn frame_prints(project: &Project, rt: &Runtime, q: Quality, first: i64, step: i64, count: usize) -> Vec<u64> {
    let mut p = Printer { project, rt, q, buffer: Vec::new(), media: HashMap::new(), luts: HashMap::new() };
    let mut prints = vec![p.whole(); count];
    let rate = project.settings.frame_rate;
    let step = step.max(1);
    let times: Vec<Time> = (0..count as i64).map(|k| rate.time_of_frame(first + k * step)).collect();
    let (Some(from), Some(to)) = (times.first().copied(), times.last().copied()) else { return prints };
    // Every instant from `t` to `t + open` counts in the picture of `t`.
    let open = match project.settings.motion_blur {
        Some(mb) if q.motion_blur && mb.shutter > 0.0 => rate.frame_duration().scale(f64::from(mb.shutter)),
        _ => Time::ZERO,
    };
    let solo = project.video_tracks.iter().any(|t| t.solo);
    let shown = |t: &VideoTrack| t.plays(solo) && !is_matte(project, t.id);
    let mut here: Vec<u8> = Vec::new();
    for track in &project.video_tracks {
        let matte = project.video_tracks.iter().any(|t| shown(t) && matte_of(project, t).is_some_and(|(_, m)| m.id == track.id));
        if !shown(track) && !matte {
            continue;
        }
        // The frames where a clip shows.
        let span = |e: &VideoEvent| {
            let start = times.partition_point(|t| *t + open < e.start);
            start..times.partition_point(|t| *t < e.end()).max(start)
        };
        let events: Vec<&VideoEvent> = track.on().collect();
        here.clear();
        here.resize(count, 0);
        for e in events.iter().filter(|e| e.start <= to + open && from < e.end()) {
            here[span(e)].iter_mut().for_each(|n| *n = n.saturating_add(1));
        }
        if here.iter().all(|n| *n == 0) {
            continue;
        }
        let whole = p.track(track, matte);
        // An opacity that moves counts by its value; over the shutter's opening, by its whole curve.
        let moving = (!track.opacity.is_constant()).then(|| if open > Time::ZERO { Some(p.of(&track.opacity)) } else { None });
        for (k, _) in here.iter().enumerate().filter(|(_, n)| **n > 0) {
            let opacity = match moving {
                None => 0,
                Some(Some(curve)) => curve,
                Some(None) => u64::from(track.opacity.value_at(times[k]).to_bits()),
            };
            prints[k] = mix(mix(prints[k], whole), opacity);
        }
        // Where the clips before the one looked at end, at the latest.
        let mut before = Time(i64::MIN);
        for (i, e) in events.iter().enumerate() {
            let (overlaps_prev, end) = (before > e.start, e.end());
            before = before.max(end);
            if !(e.start <= to + open && from < end) {
                continue;
            }
            let print = p.event(e);
            let span = span(e);
            for (k, n) in span.clone().zip(&here[span.clone()]) {
                prints[k] = mix(prints[k], print);
                // Several at once: a transition, for as long as they overlap. One that ends while the
                // shutter is open: it shows for a part of it.
                if *n > 1 || end <= times[k] + open {
                    prints[k] = mix(prints[k], end.0 as u64);
                }
            }
            if here[span.clone()].iter().any(|n| *n > 1) {
                let VideoEvent { transition, transition_curve, transition_keys, .. } = e;
                let print = mix(p.transition(transition.as_ref()), p.of(&(transition_curve, transition_keys)));
                for k in span.clone().filter(|k| here[*k] > 1) {
                    prints[k] = mix(prints[k], print);
                }
            }
            // The fades, which give way to a transition.
            if !e.fade_in.is_none() && !overlaps_prev {
                let print = mix(p.of(&e.fade_in), p.transition(e.fade_in_transition.as_ref()));
                for k in span.clone().take_while(|k| times[*k] - e.start < e.fade_in.length) {
                    prints[k] = mix(prints[k], print);
                }
            }
            if !e.fade_out.is_none() && events.get(i + 1).is_none_or(|n| n.start >= end) {
                let print = mix(p.of(&(e.fade_out, end)), p.transition(e.fade_out_transition.as_ref()));
                for k in span.rev().take_while(|k| end - (times[*k] + open) < e.fade_out.length) {
                    prints[k] = mix(prints[k], print);
                }
            }
        }
    }
    prints
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::*;
    use rveg_core::params::values;
    use rveg_core::{Curve, Envelope};

    const Q: Quality = Quality { scale: 0.5, ..Quality::FULL };

    fn s(t: f64) -> Time {
        Time::from_seconds(t)
    }

    /// Two tracks of clips of one second each, at 10 frames per second: 0 to 1, 1 to 2, 2 to 3 below;
    /// 1 to 2 above.
    fn project() -> Project {
        let mut p = Project::new(ProjectSettings { width: 64, height: 36, frame_rate: rveg_core::FrameRate::new(10, 1), ..Default::default() });
        let bars = p.add_media("Bars", MediaSource::VideoGenerator { generator: PluginRef::new("rveg.gen.clock", Default::default()), width: 64, height: 36 });
        for starts in [vec![1.0], vec![0.0, 1.0, 2.0]] {
            let events: Vec<_> = starts.into_iter().map(|t| VideoEvent::new(p.new_id(), bars, s(t), s(1.0))).collect();
            let track = p.add_video_track("");
            track.events = events;
        }
        p
    }

    /// The frames of the first three seconds whose print is changed by `edit`.
    fn changed(p: &Project, q: Quality, edit: impl Fn(&mut Project)) -> Vec<usize> {
        let mut after = p.clone();
        edit(&mut after);
        let [a, b] = [p, &after].map(|p| frame_prints(p, &Runtime::for_project(p), q, 0, 1, 30));
        (0..30).filter(|k| a[*k] != b[*k]).collect()
    }

    fn fx() -> PluginRef {
        PluginRef::new("rveg.fx.blur", values([("radius", 0.1.into())]))
    }

    #[test]
    fn an_edit_changes_the_frames_it_touches() {
        let p = project();
        let of = |edit: &dyn Fn(&mut Project)| changed(&p, Q, edit);
        let none: Vec<usize> = Vec::new();
        // What does not show: names, sounds, markers, clips of the same group.
        assert_eq!(of(&|_| ()), none);
        assert_eq!(
            of(&|p| {
                p.add_audio_track("Voice").volume_db = (-6.0).into();
                p.add_marker(Marker::new(s(0.5), "Here"));
                p.video_tracks[1].name = "Below".into();
                p.video_tracks[1].events[0].group = Some(Id(99));
                p.media[0].name = "Other".into();
            }),
            none
        );
        // A clip: its frames only.
        assert_eq!(of(&|p| p.video_tracks[1].events[0].fx.push(fx())), (0..10).collect::<Vec<_>>());
        assert_eq!(of(&|p| p.video_tracks[1].events[2].opacity = 0.5.into()), (20..30).collect::<Vec<_>>());
        assert_eq!(of(&|p| p.video_tracks[1].events[1].take_offset = s(0.2)), (10..20).collect::<Vec<_>>());
        // Cut after 0.5 s: what is left does not change.
        assert_eq!(of(&|p| p.video_tracks[1].events[0].length = s(0.5)), (5..10).collect::<Vec<_>>());
        // Not with an effect: it may play its exit.
        let mut animated = p.clone();
        animated.video_tracks[1].events[0].fx.push(fx());
        assert_eq!(changed(&animated, Q, |p| p.video_tracks[1].events[0].length = s(0.5)), (0..10).collect::<Vec<_>>());
        // Moved: where it was and where it is.
        assert_eq!(of(&|p| p.video_tracks[0].events[0].start = s(1.5)), (10..25).collect::<Vec<_>>());
        // A track: where it has clips. A muted one is not there.
        assert_eq!(of(&|p| p.video_tracks[0].blend = BlendMode::Screen), (10..20).collect::<Vec<_>>());
        assert_eq!(of(&|p| p.video_tracks[0].muted = true), (10..20).collect::<Vec<_>>());
        assert_eq!(of(&|p| p.video_tracks[0].solo = true), (0..30).collect::<Vec<_>>());
        // Tracks exchanged: where both show, if they are not the same.
        assert_eq!(of(&|p| p.video_tracks.swap(0, 1)), none);
        let mut two = p.clone();
        two.video_tracks[0].events[0].opacity = 0.5.into();
        assert_eq!(changed(&two, Q, |p| p.video_tracks.swap(0, 1)), (10..20).collect::<Vec<_>>());
        // The whole picture.
        assert_eq!(of(&|p| p.settings.width = 128).len(), 30);
        assert_eq!(of(&|p| p.video_output_fx.push(fx())).len(), 30);
        let scaled = frame_prints(&p, &Runtime::for_project(&p), Quality { scale: 0.25, ..Q }, 0, 1, 30);
        assert!(scaled.iter().zip(frame_prints(&p, &Runtime::for_project(&p), Q, 0, 1, 30)).all(|(a, b)| *a != b));
    }

    #[test]
    fn opacities_fades_and_transitions_count_where_they_show() {
        let mut p = project();
        let of = |p: &Project, edit: &dyn Fn(&mut Project)| changed(p, Q, edit);
        // The opacity of a track, over time: the frames where its value changes.
        p.video_tracks[1].opacity = Envelope::constant(1.0).key(s(0.0), 1.0, Curve::Linear).key(s(2.0), 1.0, Curve::Linear);
        assert_eq!(of(&p, &|p| p.video_tracks[1].opacity.insert(rveg_core::Keyframe::new(s(3.0), 0.0, Curve::Linear))), (21..30).collect::<Vec<_>>());
        // Fades.
        assert_eq!(of(&p, &|p| p.video_tracks[1].events[0].fade_in.length = s(0.3)), [0, 1, 2]);
        assert_eq!(of(&p, &|p| p.video_tracks[1].events[0].fade_out.length = s(0.3)), [8, 9]);
        p.video_tracks[1].events[0].fade_out.length = s(0.3);
        assert_eq!(of(&p, &|p| p.video_tracks[1].events[0].fade_out.curve = Curve::Linear), [8, 9]);
        // An overlap: a transition, over which the fade gives way.
        let edit = |p: &mut Project| p.video_tracks[1].events[1].start = s(0.6);
        assert_eq!(of(&p, &edit), (6..20).collect::<Vec<_>>());
        edit(&mut p);
        assert_eq!(of(&p, &|p| p.video_tracks[1].events[1].transition_curve = Curve::Fast), (6..10).collect::<Vec<_>>());
        assert_eq!(of(&p, &|p| p.video_tracks[1].events[0].fade_out.curve = Curve::Linear), Vec::<usize>::new());
        // Turned off and on again, the frames are the same ones.
        let turned = |on: bool| move |p: &mut Project| p.settings.motion_blur.as_mut().unwrap().turn(on);
        let mut blurred = p.clone();
        blurred.settings.motion_blur = Some(MotionBlur::new(0.7));
        assert_eq!(changed(&blurred, Q, turned(false)).len(), 30);
        assert!(changed(&blurred, Q, |p| (turned(false)(p), turned(true)(p)).1).is_empty());
        assert!(changed(&blurred, Quality { motion_blur: false, ..Q }, turned(false)).is_empty());
        // With motion blur, the frame before a clip begins to show it.
        p.settings.motion_blur = Some(MotionBlur::new(0.5));
        assert_eq!(of(&p, &|p| p.video_tracks[0].events[0].opacity = 0.5.into()), (10..20).collect::<Vec<_>>());
        p.video_tracks[0].events[0].start = s(1.04);
        assert_eq!(of(&p, &|p| p.video_tracks[0].events[0].opacity = 0.5.into()), (10..=20).collect::<Vec<_>>());
        // A clip that ends while the shutter is open: how long it shows counts.
        let ends = |at: f64| {
            let mut p = p.clone();
            p.video_tracks[1].events[2].length = s(at - 2.0);
            p
        };
        assert_eq!(changed(&ends(2.92), Q, |p| *p = ends(2.94)), [29]);
        assert!(changed(&ends(2.96), Q, |p| *p = ends(2.98)).is_empty(), "it is closed by then");
    }

    #[test]
    fn a_matte_and_a_mask_count() {
        let mut p = project();
        let top = p.video_tracks[0].id;
        p.video_tracks[1].matte = Some(Matte { track: top, kind: MatteKind::Luma, invert: false });
        assert_eq!(changed(&p, Q, |p| p.video_tracks[0].events[0].opacity = 0.5.into()), (10..20).collect::<Vec<_>>());
        assert_eq!(changed(&p, Q, |p| p.video_tracks[1].matte.as_mut().unwrap().invert = true).len(), 30);
        // Taken up by an undo, everything is as before; a file opened from elsewhere too.
        let q = Quality { motion_blur: false, ..Q };
        assert_eq!(changed(&p, q, |p| *p = serde_json::from_str(&serde_json::to_string(p).unwrap()).unwrap()), Vec::<usize>::new());
    }
}
