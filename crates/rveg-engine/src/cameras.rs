//! Several cameras in one clip: a clip of a timeline can show one track of it only, and be cut from
//! one to another.
//!
//! A camera is a track of the timeline with something that moves on it. Without a choice, a clip
//! shows the timeline as it is; once a camera is chosen ([`VideoEvent::camera`]), the others are not
//! seen, while what is laid over them all, titles, logos or adjustments, stays.
//!
//! Cutting to a camera cuts the clip and its sound as splitting does: the sound goes on, and the
//! pieces are clips like any other, whose edges move with what they show. Coming back to the camera
//! of the piece beside takes the cut away.

use std::collections::HashSet;

use rveg_core::{Envelope, FrameRate, Lerp, ParamValue, PluginRef, Time};
use rveg_video::{CropRect, PanCrop};

use crate::edit::{self, Kind};
use crate::model::{AudioEvent, Id, MediaSource, Project, ProjectSettings, VideoEvent, VideoTrack};
use crate::render_video::{clamp_index, is_matte, source_position};
use crate::runtime::Runtime;
use crate::timelines;

/// One of the cameras of a timeline.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Camera {
    /// Its track.
    pub track: Id,
    /// That of its track, otherwise of what is on it first.
    pub name: String,
}

/// The cameras of the timeline that is open in `p`, from the top track down.
pub(crate) fn of(p: &Project, rt: &Runtime) -> Vec<Camera> {
    let moves = |e: &&VideoEvent| !p.is_adjustment(e.media) && !rt.is_still(e.media);
    let camera = |t: &VideoTrack| {
        let first = t.events.iter().find(moves).filter(|_| !t.muted && !is_matte(p, t.id))?;
        let named = |m: &crate::model::MediaItem| match (&m.source, m.name.rsplit_once('.')) {
            (MediaSource::File { .. }, Some((stem, _))) => stem.to_owned(),
            _ => m.name.clone(),
        };
        let name = if t.name.trim().is_empty() { p.media_item(first.media).map(named).unwrap_or_default() } else { t.name.clone() };
        Some(Camera { track: t.id, name })
    };
    p.video_tracks.iter().filter_map(camera).collect()
}

/// Whether the track `t` is seen when only camera `chosen` of `cameras` is. That the timeline plays
/// some of its tracks alone is for who works on it.
pub(crate) fn shows(cameras: &[Camera], chosen: Id, t: &VideoTrack) -> bool {
    !t.muted && (t.id == chosen || cameras.iter().all(|c| c.track != t.id))
}

/// Whether camera `track` of the timeline `media` has something to show at its frame `frame`.
pub fn films(rt: &Runtime, media: Id, track: Id, frame: i64) -> bool {
    let Some(p) = rt.nested(media).map(|n| n.project()) else { return false };
    let t = p.settings.frame_rate.time_of_frame(frame);
    p.video_tracks.iter().filter(|x| x.id == track).flat_map(|x| &x.events).any(|e| e.start <= t && t < e.end())
}

/// The first of the cameras `among` that films when the timeline `media` starts, otherwise the first.
pub fn opening(p: &Project, media: Id, among: &[Id]) -> Option<Id> {
    let there = p.timeline(media)?;
    let at_once = |id: &&Id| there.video.iter().any(|t| t.id == **id && t.events.iter().any(|e| e.start <= p.settings.frame_rate.frame_duration()));
    among.iter().find(at_once).or(among.first()).copied()
}

/// The clip with several cameras that is seen at time `t`: one of `first` if there is one, otherwise
/// the highest.
pub fn clip_at<'a>(p: &'a Project, rt: &Runtime, t: Time, first: &HashSet<Id>) -> Option<&'a VideoEvent> {
    let solo = p.video_tracks.iter().any(|t| t.solo);
    let there = || {
        let tracks = p.video_tracks.iter().filter(|x| x.plays(solo));
        tracks.filter_map(|x| x.events.iter().rev().find(|e| e.start <= t && t < e.end() && rt.cameras(e.media).len() > 1))
    };
    there().find(|e| first.contains(&e.id)).or_else(|| there().next())
}

/// The frame of its timeline that clip `e` shows at time `t` of the project.
pub fn frame_at(rt: &Runtime, e: &VideoEvent, t: Time) -> i64 {
    let src = rt.shown(e);
    let local = (t - e.start).max(Time::ZERO).min((e.length - Time(1)).max(Time::ZERO));
    clamp_index(src.as_ref(), e, (source_position(src.as_ref(), e, local) + 1e-6).floor() as i64)
}

/// A project whose picture is the cameras of the timeline `media`, side by side on rows of `columns`,
/// each one of `cell` pixels: at each of its frames, what they see at that frame of the timeline.
/// `None`: it is not a timeline.
pub fn wall(p: &Project, rt: &Runtime, media: Id, cell: (u32, u32), columns: usize) -> Option<Project> {
    let nested = rt.nested(media)?;
    let (cameras, inside) = (nested.cameras(), &nested.project().settings);
    let (columns, rows) = (columns.max(1), cameras.len().div_ceil(columns.max(1)).max(1));
    let settings = ProjectSettings { width: cell.0 * columns as u32, height: cell.1 * rows as u32, frame_rate: inside.frame_rate, motion_blur: None, ..p.settings.clone() };
    let mut out = Project { settings, media: vec![p.media_item(media)?.clone()], next_id: p.next_id, ..Project::default() };
    out.video_tracks.clear();
    out.audio_tracks.clear();
    let (w, h) = (f64::from(inside.width), f64::from(inside.height));
    for (k, camera) in cameras.iter().enumerate() {
        let (x, y) = ((k % columns) as f64, (k / columns) as f64);
        // The whole wall, around the picture of this one.
        let around = CropRect { center_x: w * (columns as f64 / 2.0 - x), center_y: h * (rows as f64 / 2.0 - y), width: w * columns as f64, height: h * rows as f64, rotation: 0.0 };
        let pan_crop = PanCrop { stretch_to_fill: true, ..PanCrop::new(Envelope::constant(around)) };
        let clip = VideoEvent { camera: Some(camera.track), loop_media: false, pan_crop: Some(pan_crop), ..VideoEvent::new(out.new_id(), media, Time::ZERO, nested.length()) };
        out.add_video_track("").add(clip);
    }
    Some(out)
}

/// A clip of the timeline `media`, with its sound, after everything else on the one that is open; it
/// shows `camera`. Returns its parts.
pub fn placed(p: &mut Project, media: Id, camera: Option<Id>) -> Vec<Id> {
    let Some(there) = p.timeline(media) else { return Vec::new() };
    let up = |rate: FrameRate, t: Time| match rate.time_of_frame(rate.frame_at(t)) {
        on if on < t => rate.time_of_frame(rate.frame_at(t) + 1),
        on => on,
    };
    let rate = p.settings.frame_rate;
    let (length, start) = (up(rate, there.end()).max(rate.frame_duration()), up(rate, p.duration()));
    let [pictures, sounds] = [there.video.iter().any(|t| !t.events.is_empty()), there.audio.iter().any(|t| !t.events.is_empty())];
    let group = (pictures && sounds).then(|| p.new_id());
    let mut out = Vec::new();
    if pictures {
        let clip = VideoEvent { camera, group, loop_media: false, ..VideoEvent::new(p.new_id(), media, start, length) };
        out.push(clip.id);
        if p.video_tracks.is_empty() {
            p.add_video_track("");
        }
        p.video_tracks[0].add(clip);
    }
    if sounds {
        let clip = AudioEvent { group, ..AudioEvent::new(p.new_id(), media, start, length) };
        out.push(clip.id);
        if p.audio_tracks.is_empty() {
            p.add_audio_track("");
        }
        p.audio_tracks[0].add(clip);
    }
    out
}

/// Clip `id` shows `camera` (`None`: its timeline as it is) from time `t` on: it is cut there. If
/// `t` is where it starts, it is not. Returns the clip that shows it; `None`: nothing changes.
pub fn cut_to(p: &mut Project, id: Id, camera: Option<Id>, t: Time) -> Option<Id> {
    let e = edit::video_event(p, id).filter(|e| e.camera != camera && t < e.end())?;
    let media = e.media;
    if t <= e.start {
        return show(p, &[id], camera).pop();
    }
    let track = edit::locate(p, id)?.track;
    let parts = edit::split(p, id, t);
    let part = parts.into_iter().find(|x| edit::locate(p, *x).is_some_and(|l| l.kind == Kind::Video && l.track == track) && edit::video_event(p, *x).is_some_and(|e| e.media == media))?;
    show(p, &[part], camera).pop()
}

/// The clips `ids` show `camera` all along. Returns those that show it: a clip that then goes on from
/// the one beside it is one with it.
pub fn show(p: &mut Project, ids: &[Id], camera: Option<Id>) -> Vec<Id> {
    let mut changed = Vec::new();
    for id in ids {
        if let Some(e) = edit::video_event_mut(p, *id).filter(|e| e.camera != camera) {
            // Another shake.
            (e.camera, e.stabilize) = (camera, None);
            changed.push(*id);
        }
    }
    let mut out: Vec<Id> = Vec::new();
    for id in changed {
        if edit::video_event(p, id).is_some() {
            let whole = mended(p, id);
            out.retain(|x| *x != whole && edit::video_event(p, *x).is_some());
            out.push(whole);
        }
    }
    out
}

/// Clip `id` with those beside it that it was cut from, if nothing sets them apart any more: the one
/// that is left.
fn mended(p: &mut Project, id: Id) -> Id {
    let beside = |p: &Project, id: Id, before: bool| {
        let events = &p.video_tracks[edit::locate(p, id)?.track].events;
        let e = events.iter().find(|e| e.id == id)?;
        events.iter().find(|x| if before { x.end() == e.start } else { x.start == e.end() }).map(|x| x.id)
    };
    if let Some(next) = beside(p, id, false) {
        joined(p, id, next);
    }
    match beside(p, id, true) {
        Some(last) if joined(p, last, id) => last,
        _ => id,
    }
}

/// Clip `b` and its sound go back to `a`, which they were cut from. `false`: they are not what
/// follows it, or something was changed since.
fn joined(p: &mut Project, a: Id, b: Id) -> bool {
    let (firsts, seconds) = (edit::with_group(p, a), edit::with_group(p, b));
    if firsts.contains(&b) {
        return false;
    }
    enum Whole {
        Video(Box<VideoEvent>),
        Audio(Box<AudioEvent>),
    }
    let mut whole = Vec::new();
    for id in &seconds {
        let Some(at) = edit::locate(p, *id) else { return false };
        let one = firsts.iter().filter(|x| edit::locate(p, **x).is_some_and(|l| (l.kind, l.track) == (at.kind, at.track))).find_map(|first| match at.kind {
            Kind::Video => pictures(edit::video_event(p, *first)?, edit::video_event(p, *id)?).map(|e| Whole::Video(Box::new(e))),
            Kind::Audio => sounds(edit::audio_event(p, *first)?, edit::audio_event(p, *id)?).map(|e| Whole::Audio(Box::new(e))),
        });
        let Some(one) = one else { return false };
        whole.push(one);
    }
    for e in whole {
        match e {
            Whole::Video(e) => edit::video_event_mut(p, e.id).into_iter().for_each(|x| *x = (*e).clone()),
            Whole::Audio(e) => edit::audio_event_mut(p, e.id).into_iter().for_each(|x| *x = (*e).clone()),
        }
    }
    edit::delete(p, &seconds);
    true
}

/// The clip that was cut into `a` and `b`; `None`: they are not two parts of the same one.
fn pictures(a: &VideoEvent, b: &VideoEvent) -> Option<VideoEvent> {
    if a.end() != b.start {
        return None;
    }
    let whole = VideoEvent {
        length: a.length + b.length,
        velocity: optional(&a.velocity, &b.velocity, a.length),
        opacity: curve(&a.opacity, &b.opacity, a.length),
        fx: settings(&a.fx, &b.fx, a.length),
        fade_out: b.fade_out,
        fade_out_transition: b.fade_out_transition.clone(),
        ..a.clone()
    };
    let mut left = whole.clone();
    let right = edit::split_video(&mut left, b.start, b.id, b.group);
    (left == *a && right == VideoEvent { take_offset: near(b.take_offset, right.take_offset), ..b.clone() }).then_some(whole)
}

/// [`pictures`] for a sound.
fn sounds(a: &AudioEvent, b: &AudioEvent) -> Option<AudioEvent> {
    if a.end() != b.start {
        return None;
    }
    let whole = AudioEvent {
        length: a.length + b.length,
        velocity: optional(&a.velocity, &b.velocity, a.length),
        volume: optional(&a.volume, &b.volume, a.length),
        fx: settings(&a.fx, &b.fx, a.length),
        fade_out: b.fade_out,
        ..a.clone()
    };
    let mut left = whole.clone();
    let right = edit::split_audio(&mut left, b.start, b.id, b.group);
    (left == *a && right == AudioEvent { take_offset: near(b.take_offset, right.take_offset), ..b.clone() }).then_some(whole)
}

/// `there` if `a` is at the same place but for a rounding.
fn near(a: Time, there: Time) -> Time {
    if (a - there).seconds().abs() < 1e-6 { there } else { a }
}

/// The curve cut into `a`, which lasts `length`, and `b`.
fn curve<T: Lerp>(a: &Envelope<T>, b: &Envelope<T>, length: Time) -> Envelope<T> {
    let last = a.keys().last().map_or(Time::ZERO, |k| k.time);
    let more: Vec<_> = b.shifted(length).keys().iter().filter(|k| k.time > last).cloned().collect();
    if more.is_empty() { a.clone() } else { Envelope::from_keys(a.keys().iter().cloned().chain(more).collect::<Vec<_>>()) }
}

fn optional<T: Lerp>(a: &Option<Envelope<T>>, b: &Option<Envelope<T>>, length: Time) -> Option<Envelope<T>> {
    a.as_ref().map(|a| b.as_ref().map_or_else(|| a.clone(), |b| curve(a, b, length)))
}

/// The effects, their settings being cut the same way.
fn settings(a: &[PluginRef], b: &[PluginRef], length: Time) -> Vec<PluginRef> {
    let mut out = a.to_vec();
    for (r, other) in out.iter_mut().zip(b) {
        for (key, v) in &mut r.params {
            if let (ParamValue::Float(env), Some(ParamValue::Float(after))) = (v, other.params.get(key)) {
                *env = curve(env, after, length);
            }
        }
    }
    out
}

/// Whether [`gathered`] can make one clip of these: two cameras at least, seen at the same time.
pub fn can_gather(p: &Project, rt: &Runtime, ids: &[Id]) -> bool {
    let camera = |t: &VideoTrack| -> Vec<(Time, Time)> { t.events.iter().filter(|e| ids.contains(&e.id) && !p.is_adjustment(e.media) && !rt.is_still(e.media)).map(|e| (e.start, e.end())).collect() };
    let cameras: Vec<Vec<(Time, Time)>> = p.video_tracks.iter().map(camera).collect();
    let meet = |a: &[(Time, Time)], b: &[(Time, Time)]| a.iter().any(|a| b.iter().any(|b| a.0 < b.1 && b.0 < a.1));
    (0..cameras.len()).any(|i| (i + 1..cameras.len()).any(|j| meet(&cameras[i], &cameras[j])))
}

/// The clips `ids`, cameras of the same moment on tracks of their own, become one clip that shows the
/// first of them ([`timelines::nest`]). If nothing is muted yet, only one of their sounds is heard:
/// what was recorded without a picture, otherwise that of the first camera.
pub fn gathered(p: &mut Project, rt: &Runtime, ids: &[Id], name: &str) -> Option<timelines::Nested> {
    let made = timelines::nest(p, ids, name)?;
    let t = p.timelines.iter_mut().find(|t| t.media == made.timeline)?.make_mut();
    let sounding = t.audio_tracks.iter().filter(|t| !t.events.is_empty()).count();
    if sounding > 1 && t.audio_tracks.iter().all(|t| !t.muted) {
        // The groups of the pictures of a track.
        let of = |t: &VideoTrack| -> Vec<Id> { t.events.iter().filter_map(|e| e.group).collect() };
        let cameras: Vec<Vec<Id>> = t.video_tracks.iter().map(of).collect();
        let goes = |t: &crate::model::AudioTrack, groups: &[Id]| t.events.iter().any(|e| e.group.is_some_and(|g| groups.contains(&g)));
        let recorder: Vec<bool> = t.audio_tracks.iter().map(|a| !a.events.is_empty() && !cameras.iter().any(|c| goes(a, c))).collect();
        let heard: Vec<bool> = if recorder.contains(&true) {
            recorder
        } else {
            let first = cameras.iter().find(|c| t.audio_tracks.iter().any(|a| goes(a, c)));
            t.audio_tracks.iter().map(|a| first.is_none_or(|c| goes(a, c))).collect()
        };
        t.audio_tracks.iter_mut().zip(heard).for_each(|(t, heard)| t.muted = !heard);
    }
    let alone = p.alone(p.timelines.iter().find(|t| t.media == made.timeline)?, p.media.clone());
    let cameras: Vec<Id> = of(&alone, rt).iter().map(|c| c.track).collect();
    let first = opening(p, made.timeline, &cameras);
    show(p, &made.clips, first);
    Some(made)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::document::{from_json, to_json};
    use crate::model::{BlendMode, Fade};
    use crate::render_audio::render_audio;
    use crate::render_video::{Quality, render_frame};
    use crate::{demo, nested::Nested};
    use rveg_core::params::values;
    use rveg_core::{Curve, Keyframe};
    use rveg_video::stabilize::Stabilize;
    use rveg_video::{Frame, Rgba, VideoSource};
    use std::sync::Arc;

    fn s(x: f64) -> Time {
        Time::from_seconds(x)
    }

    /// A camera: its color, and a green that grows with time.
    #[derive(Debug)]
    struct Seen(f32, f32);
    impl VideoSource for Seen {
        fn size(&self) -> (u32, u32) {
            (64, 36)
        }
        fn frame_rate(&self) -> FrameRate {
            FrameRate::FPS_25
        }
        fn duration(&self) -> Option<Time> {
            Some(s(20.0))
        }
        fn frame(&self, index: i64) -> Frame {
            Frame::filled(64, 36, Rgba::rgb(self.0, index as f32 / 1000.0, self.1))
        }
    }

    /// Three cameras and a recorder, each on a track, a title over them from 4 s on, all of it in a
    /// timeline; a clip of it, with its sound, from 1 s to 11 s of the project, which starts at its
    /// 2 s. With the tracks of the cameras.
    fn filmed() -> (Project, Runtime, Id, [Id; 3]) {
        let mut p = Project::default();
        (p.settings.width, p.settings.height, p.settings.frame_rate, p.settings.motion_blur) = (64, 36, FrameRate::FPS_25, None);
        (p.video_tracks, p.audio_tracks) = Default::default();
        let cams = ["Wide.mp4", "Close.mp4", "Side.mp4"].map(|n| p.add_media(n, MediaSource::File { path: format!("Z:/nowhere/{n}").into() }));
        let white = p.add_media("white", MediaSource::VideoGenerator { generator: PluginRef::new("rveg.gen.solid", values([("color", [1.0, 1.0, 1.0, 1.0].into())])), width: 8, height: 36 });
        let sound = rveg_audio::sounds::library().iter().find(|x| x.id == "sfx.heavy_rain").expect("a sound").generator.clone();
        let sound = p.add_media("Recorder", MediaSource::AudioGenerator { generator: sound });
        let ids: Vec<Id> = (0..5).map(|_| p.new_id()).collect();
        p.add_video_track("Title").add(VideoEvent::new(ids[0], white, s(4.0), s(16.0)));
        for (k, m) in cams.iter().enumerate() {
            // The last one has a name of its own.
            p.add_video_track(if k == 2 { "From the side" } else { "" }).add(VideoEvent::new(ids[k + 1], *m, Time::ZERO, s(20.0)));
        }
        p.add_audio_track("").add(AudioEvent::new(ids[4], sound, Time::ZERO, s(20.0)));
        let made = timelines::nest(&mut p, &ids, "Concert").unwrap();
        let mut rt = Runtime::for_project(&p);
        for (k, m) in cams.iter().enumerate() {
            rt.set_video(*m, Arc::new(Seen(0.2 * (k + 1) as f32, 0.1 * k as f32)));
        }
        rt.sync(&p);
        for id in &made.clips {
            if let Some(e) = edit::video_event_mut(&mut p, *id) {
                (e.start, e.length, e.take_offset) = (s(1.0), s(10.0), s(2.0));
            }
            if let Some(e) = edit::audio_event_mut(&mut p, *id) {
                (e.start, e.length, e.take_offset) = (s(1.0), s(10.0), s(2.0));
            }
        }
        let tracks = [0, 1, 2].map(|k| rt.cameras(made.timeline)[k].track);
        (p, rt, made.clips[0], tracks)
    }

    /// The camera seen at time `t` (1 to 3), the time of the picture and whether the title is there.
    fn seen(p: &Project, rt: &Runtime, t: f64) -> (i32, i32, bool) {
        let f = render_frame(p, rt, p.settings.frame_rate.frame_at(s(t)), Quality::FULL);
        let (at, title) = (f.pixels()[64 * 18 + 5], f.pixels()[64 * 18 + 32]);
        ((at.r * 5.0).round() as i32, (at.g * 1000.0).round() as i32, title.r > 0.9)
    }

    fn pieces(p: &Project) -> Vec<(Option<Id>, f64, f64)> {
        p.video_tracks.iter().flat_map(|t| &t.events).map(|e| (e.camera, e.start.seconds(), e.end().seconds())).collect()
    }

    #[test]
    fn a_clip_shows_the_camera_chosen_with_what_is_over_them_all() {
        let (mut p, rt, clip, cams) = filmed();
        let media = edit::video_event(&p, clip).unwrap().media;
        let names: Vec<&str> = rt.cameras(media).iter().map(|c| c.name.as_str()).collect();
        assert_eq!(names, ["Wide", "Close", "From the side"]);
        // As it is: the highest one.
        assert_eq!((seen(&p, &rt, 2.0), seen(&p, &rt, 5.0)), ((1, 75, false), (1, 150, true)));
        for (k, cam) in cams.iter().enumerate() {
            edit::video_event_mut(&mut p, clip).unwrap().camera = Some(*cam);
            assert_eq!((seen(&p, &rt, 2.0), seen(&p, &rt, 5.0)), ((k as i32 + 1, 75, false), (k as i32 + 1, 150, true)));
            // What reads the pictures of the clip one by one sees the same.
            let source = rt.shown(edit::video_event(&p, clip).unwrap());
            assert_eq!((source.frame(75).pixels()[0].r * 5.0).round() as usize, k + 1);
            assert!(Arc::ptr_eq(&source, &rt.shown(edit::video_event(&p, clip).unwrap())), "the same source each time");
        }
        // A track that is not a camera any more: the timeline as it is.
        edit::video_event_mut(&mut p, clip).unwrap().camera = Some(Id(9999));
        assert_eq!(seen(&p, &rt, 2.0).0, 1);
        let hashes = |p: &Project| crate::frame_prints(p, &rt, Quality::FULL, 40, 1, 5);
        let before = hashes(&p);
        edit::video_event_mut(&mut p, clip).unwrap().camera = Some(cams[2]);
        assert_ne!(before, hashes(&p));
    }

    #[test]
    fn who_works_on_the_timeline_chooses_what_is_a_camera() {
        let (mut p, mut rt, clip, cams) = filmed();
        let media = edit::video_event(&p, clip).unwrap().media;
        edit::video_event_mut(&mut p, clip).unwrap().camera = Some(cams[1]);
        let change = |p: &mut Project, f: &dyn Fn(&mut VideoTrack)| {
            let t = p.timelines.iter_mut().find(|t| t.media == media).unwrap().make_mut();
            t.video_tracks.iter_mut().find(|t| t.id == cams[2]).into_iter().for_each(f);
        };
        // Played alone there: the clip goes on showing its own.
        change(&mut p, &|t| t.solo = true);
        rt.sync(&p);
        assert_eq!((rt.cameras(media).len(), seen(&p, &rt, 5.0)), (3, (2, 150, true)));
        change(&mut p, &|t| (t.solo, t.muted) = (false, true));
        rt.sync(&p);
        assert_eq!((rt.cameras(media).len(), seen(&p, &rt, 5.0)), (2, (2, 150, true)));
        // The one it shows.
        edit::video_event_mut(&mut p, clip).unwrap().camera = Some(cams[2]);
        assert_eq!(seen(&p, &rt, 5.0), (1, 150, true));
    }

    #[test]
    fn cutting_from_one_to_another_leaves_the_sound_whole() {
        let (mut p, rt, clip, cams) = filmed();
        let heard = render_audio(&p, &rt, Time::ZERO, s(12.0));
        // While it plays: the first one at once, then at 3 s, 5 s, 7 s.
        assert_eq!(show(&mut p, &[clip], Some(cams[0])), [clip]);
        let there = p.clone();
        assert_eq!(cut_to(&mut p, clip, Some(cams[0]), s(3.0)), None, "already there");
        let two = cut_to(&mut p, clip, Some(cams[1]), s(3.0)).unwrap();
        let three = cut_to(&mut p, two, Some(cams[2]), s(5.0)).unwrap();
        let four = cut_to(&mut p, three, Some(cams[0]), s(7.0)).unwrap();
        p.validate().unwrap();
        let [a, b, c] = cams.map(Some);
        assert_eq!(pieces(&p), [(a, 1.0, 3.0), (b, 3.0, 5.0), (c, 5.0, 7.0), (a, 7.0, 11.0)]);
        assert_eq!([2.96, 3.0, 4.96, 5.0, 6.96, 7.0].map(|t| seen(&p, &rt, t).0), [1, 2, 2, 3, 3, 1]);
        assert_eq!(seen(&p, &rt, 7.0).1, 200, "they go on from one another");
        let now = render_audio(&p, &rt, Time::ZERO, s(12.0));
        let apart = (0..heard.channels()).flat_map(|c| heard.channel(c).iter().zip(now.channel(c))).fold(0.0f32, |m, (a, b)| m.max((a - b).abs()));
        assert!(apart < 1e-3, "{apart}");
        assert_eq!(edit::with_group(&p, four).len(), 2);

        // Another one in place of the third, then the one of the second: one piece less, and so on
        // until it is whole again.
        assert_eq!(show(&mut p, &[three], b), [two]);
        assert_eq!(pieces(&p), [(a, 1.0, 3.0), (b, 3.0, 7.0), (a, 7.0, 11.0)]);
        assert_eq!(cut_to(&mut p, two, a, s(3.0)), Some(clip));
        p.validate().unwrap();
        p.next_id = there.next_id;
        assert_eq!(p, there);
        // Sooner: the cut moves.
        let two = cut_to(&mut p, clip, b, s(6.0)).unwrap();
        assert!(cut_to(&mut p, clip, b, s(4.0)).is_some());
        assert_eq!((pieces(&p), edit::locate(&p, two).is_none()), (vec![(a, 1.0, 4.0), (b, 4.0, 11.0)], true));
    }

    #[test]
    fn what_was_changed_since_is_not_lost() {
        let (mut p, _, clip, cams) = filmed();
        let ramp = Envelope::from_keys(vec![Keyframe::new(Time::ZERO, 1.0, Curve::Smooth), Keyframe::new(s(8.0), 0.5, Curve::Linear)]);
        {
            let e = edit::video_event_mut(&mut p, clip).unwrap();
            (e.velocity, e.stabilize, e.camera) = (Some(ramp), Some(Stabilize::default()), Some(cams[0]));
            e.fade_out = Fade::new(s(0.5), Curve::Smooth);
        }
        let there = p.clone();
        let two = cut_to(&mut p, clip, Some(cams[1]), s(4.0)).unwrap();
        assert!(edit::video_event(&p, two).unwrap().stabilize.is_none() && edit::video_event(&p, clip).unwrap().stabilize.is_some());
        // The analysis of its shake is gone: it stays a piece of its own.
        assert_eq!(cut_to(&mut p, two, Some(cams[0]), s(4.0)), Some(two));
        edit::video_event_mut(&mut p, two).unwrap().stabilize = Some(Stabilize::default());
        assert!(joined(&mut p, clip, two));
        p.next_id = there.next_id;
        assert_eq!(p, there, "its ramp and its fade are whole");
        // An effect on one side.
        let two = cut_to(&mut p, clip, Some(cams[1]), s(4.0)).unwrap();
        edit::video_event_mut(&mut p, two).unwrap().blend = BlendMode::Screen;
        assert_eq!(cut_to(&mut p, two, Some(cams[0]), s(4.0)), Some(two));
        assert_eq!(pieces(&p).len(), 2);
    }

    #[test]
    fn the_clip_under_the_cursor() {
        let (mut p, rt, clip, cams) = filmed();
        let none = HashSet::new();
        let at = |p: &Project, t: f64, first: &HashSet<Id>| clip_at(p, &rt, s(t), first).map(|e| e.id);
        assert_eq!([0.5, 1.0, 10.9, 11.0].map(|t| at(&p, t, &none)), [None, Some(clip), Some(clip), None]);
        // Another one above.
        let id = p.new_id();
        let above = VideoEvent { id, start: s(5.0), camera: Some(cams[1]), ..edit::video_event(&p, clip).unwrap().clone() };
        p.add_video_track("Above").add(above);
        p.video_tracks.rotate_right(1);
        assert_eq!((at(&p, 6.0, &none), at(&p, 6.0, &HashSet::from([clip])), at(&p, 6.0, &HashSet::from([Id(77)]))), (Some(id), Some(clip), Some(id)));
        p.video_tracks[0].muted = true;
        assert_eq!(at(&p, 6.0, &none), Some(clip));
        // Not a media with a single picture to show.
        let demo = demo::build();
        assert_eq!(clip_at(&demo, &Runtime::for_project(&demo), s(1.0), &none), None);
    }

    #[test]
    fn all_of_them_side_by_side() {
        let (mut p, rt, clip, cams) = filmed();
        let e = edit::video_event(&p, clip).unwrap();
        assert_eq!([1.0, 1.5, 10.96].map(|t| frame_at(&rt, e, s(t))), [50, 62, 299]);
        let media = e.media;
        assert_eq!(wall(&p, &rt, cams[0], (32, 18), 2), None);
        let all = wall(&p, &rt, media, (32, 18), 2).unwrap();
        assert_eq!((all.settings.width, all.settings.height, all.video_tracks.len()), (64, 36, 3));
        let f = render_frame(&all, &rt, 150, Quality::FULL);
        let at = |x: usize, y: usize| f.pixels()[y * 64 + x];
        // Near the edges of each cell; nothing in the fourth. Each one with the title.
        for (k, (x, y)) in [(0, 0), (32, 0), (0, 18)].into_iter().enumerate() {
            for (dx, dy) in [(1, 1), (30, 16)] {
                let c = at(x + dx, y + dy);
                assert_eq!(((c.r * 5.0).round() as usize, (c.g * 1000.0).round()), (k + 1, 150.0), "camera {k} at {dx} {dy}");
            }
            assert!(at(x + 16, y + 9).r > 0.9, "camera {k}");
        }
        assert_eq!(at(48, 27).r, 0.0);
        assert!(films(&rt, media, cams[0], 499) && !films(&rt, media, cams[0], 500) && !films(&rt, media, clip, 5));

        // Another clip of it, at the end.
        let made = placed(&mut p, media, Some(cams[1]));
        p.validate().unwrap();
        let e = edit::video_event(&p, made[0]).unwrap();
        assert_eq!((made.len(), e.start, e.length, e.camera), (2, s(11.0), s(20.0), Some(cams[1])));
        assert_eq!(edit::with_group(&p, made[0]), made);
        assert_eq!(seen(&p, &rt, 12.0), (2, 25, false));
    }

    #[test]
    fn its_file_and_its_way_back() {
        let (mut p, rt, clip, cams) = filmed();
        let text = to_json;
        assert!(text(&p).contains("\"version\": 2") && !text(&p).contains("camera"));
        let two = cut_to(&mut p, clip, Some(cams[1]), s(6.0)).unwrap();
        assert!(text(&p).contains("\"version\": 3"));
        // Its frames made by the AI engine: an older Rustyveg would not know what to do of it.
        edit::video_event_mut(&mut p, two).unwrap().resample = crate::Resample::Ai;
        assert!(text(&p).contains("\"version\": 4") && text(&p).contains("\"ai\""));
        assert_eq!(from_json(&text(&p)).unwrap(), p);
        edit::video_event_mut(&mut p, two).unwrap().resample = crate::Resample::Nearest;
        assert_eq!(from_json(&text(&p)).unwrap(), p);
        // The clips of the camera take the place of the piece, with the title; one sound.
        assert_eq!(timelines::unnest_check(&p, two), Some(Ok(())));
        let was = [6.0, 8.0, 10.9].map(|t| seen(&p, &rt, t));
        assert_eq!(timelines::unnest(&mut p, &rt, two).len(), 3);
        p.validate().unwrap();
        assert_eq!([6.0, 8.0, 10.9].map(|t| seen(&p, &rt, t)), was);
        assert_eq!(was[0], (2, 175, true));
        let names: Vec<&str> = p.video_tracks.iter().filter(|t| !t.events.is_empty()).map(|t| t.name.as_str()).collect();
        assert_eq!(names.len(), 2, "{names:?}");
    }

    #[test]
    fn clips_already_on_their_tracks_become_one_with_cameras() {
        let mut p = Project::default();
        (p.video_tracks, p.audio_tracks) = Default::default();
        let tone = rveg_audio::sounds::library()[0].generator.clone();
        let cams = ["A.mp4", "B.mp4"].map(|n| p.add_media(n, MediaSource::File { path: format!("Z:/nowhere/{n}").into() }));
        let sound = p.add_media("Sound", MediaSource::AudioGenerator { generator: tone });
        let mut ids = Vec::new();
        for (k, m) in cams.iter().enumerate() {
            let (v, a, g) = (p.new_id(), p.new_id(), p.new_id());
            p.add_video_track("").add(VideoEvent { group: Some(g), ..VideoEvent::new(v, *m, s(1.0 + k as f64), s(5.0)) });
            p.add_audio_track("").add(AudioEvent { group: Some(g), ..AudioEvent::new(a, *m, s(1.0 + k as f64), s(5.0)) });
            ids.extend([v, a]);
        }
        let rt = Runtime::for_project(&p);
        assert!(can_gather(&p, &rt, &ids) && !can_gather(&p, &rt, &ids[..2]));
        let muted = |p: &Project| p.timelines[0].audio_tracks.iter().map(|t| t.muted).collect::<Vec<_>>();
        let mut q = p.clone();
        let made = gathered(&mut q, &rt, &ids, "Both").unwrap();
        q.validate().unwrap();
        assert_eq!(muted(&q), [false, true], "the first camera is heard");
        let alone: Vec<Camera> = Nested::cameras(Runtime::for_project(&q).nested(made.timeline).unwrap()).to_vec();
        assert_eq!(alone.iter().map(|c| c.name.as_str()).collect::<Vec<_>>(), ["A", "B"]);
        assert_eq!(edit::video_event(&q, made.clips[0]).unwrap().camera, Some(alone[0].track));
        // A recorder; what was chosen already.
        let id = p.new_id();
        p.add_audio_track("").add(AudioEvent::new(id, sound, s(1.0), s(5.0)));
        ids.push(id);
        let mut q = p.clone();
        gathered(&mut q, &rt, &ids, "All").unwrap();
        assert_eq!(muted(&q), [true, true, false]);
        p.audio_tracks[2].muted = true;
        gathered(&mut p, &rt, &ids, "Mine").unwrap();
        assert_eq!(muted(&p), [false, false, true]);
    }
}
