//! What an edit is before it is written for another program, and what is said once it is.

use std::borrow::Cow;
use std::path::{Path, PathBuf};

use rveg_core::{Curve, Envelope, FrameRate, Keyframe, ParamValue, Time, tr};
use rveg_video::PanCrop;

use super::describe::Described;
use super::report::Left;
use super::{write_edl, xml};
use crate::attached::{Scene, Space};
use crate::document::write_atomic;
use crate::duck;
use crate::model::{Project, VideoEvent, VideoTrack};
use crate::runtime::Runtime;
use crate::subtitles::TITLE;

/// An edit that was written.
#[derive(Clone, Debug, PartialEq)]
pub struct Written {
    /// The one that was asked for, then the lists of the other tracks.
    pub files: Vec<PathBuf>,
    pub left: Left,
    /// How many new files were made for it, and the folder they are in.
    pub rendered: usize,
    pub folder: Option<PathBuf>,
    /// What is to be said of the plug-ins of others in what was rendered ([`crate::plugins`]).
    pub plugins: Vec<String>,
}

/// The lists of an edit, one for each of its tracks of pictures: the first one is `to`.
pub(super) fn lists(d: &Described, to: &Path, stem: &str) -> Result<Vec<PathBuf>, String> {
    let mut written = Vec::new();
    for (k, text) in write_edl::write(d, stem).iter().enumerate() {
        let path = if k == 0 { to.to_owned() } else { beside(to, stem, k + 1) };
        write_atomic(&path, text.as_bytes(), false).map_err(|e| tr!("{path}: {error}", path = path.display(), error = e))?;
        written.push(path);
    }
    Ok(written)
}

/// Where list number `n` goes: beside the first one, over the one it wrote before, never over
/// another file.
fn beside(to: &Path, stem: &str, n: usize) -> PathBuf {
    let ours = |p: &Path| std::fs::read(p).is_ok_and(|b| xml::decode(&b[..b.len().min(4096)]).lines().next() == Some(&format!("TITLE: {stem}")));
    let names = std::iter::once(format!("{stem} {n}.edl")).chain((2..).map(|k| format!("{stem} {n} ({k}).edl")));
    names.map(|name| to.with_file_name(name)).find(|p| !p.exists() || ours(p)).unwrap_or_else(|| to.with_file_name(format!("{stem} {n}.edl")))
}

/// What goes with a detail followed in a picture is somewhere at each instant: `p` with those places
/// instead of what they follow, which nothing else could tell. All the voices that lower something in it
/// are known too: it may have to listen to its sounds.
pub fn settled<'p>(p: &'p Project, rt: &Runtime) -> Cow<'p, Project> {
    let Some((p, rt)) = duck::ready(p, rt, &|_| true) else { return Cow::Borrowed(p) };
    if !follows(&p) {
        return p;
    }
    let mut out = p.clone().into_owned();
    settle(&mut out.video_tracks, &Scene::new(&p, &rt));
    for t in out.timelines.iter_mut().filter(|t| carried(&t.video_tracks)) {
        // As it is alone.
        if let Some(nested) = rt.nested(t.media) {
            settle(&mut t.make_mut().video_tracks, &Scene::new(nested.project(), nested.rt()));
        }
    }
    Cow::Owned(out)
}

/// Whether something in `p` goes with a detail followed in a picture, which a frame can say.
pub fn follows(p: &Project) -> bool {
    carried(&p.video_tracks) || p.timelines.iter().any(|t| carried(&t.video_tracks))
}

fn carried(tracks: &[VideoTrack]) -> bool {
    tracks.iter().flat_map(|t| &t.events).any(is_carried)
}

fn is_carried(e: &VideoEvent) -> bool {
    // In perspective, no frame says it: it stays laid there, and is drawn so ([`super::bake`]).
    let carried = e.attach.as_ref().is_some_and(|a| a.lay.is_none());
    carried || e.pan_crop.as_ref().is_some_and(|pc| pc.follow.is_some()) || e.fx.iter().any(|r| r.enabled && r.plugin == TITLE && !r.attach.is_empty())
}

fn settle(tracks: &mut [VideoTrack], scene: &Scene) {
    let rate = scene.project.settings.frame_rate;
    for e in tracks.iter_mut().flat_map(|t| &mut t.events).filter(|e| is_carried(e)) {
        let was = e.clone();
        let times = times(was.length, rate);
        let along = |f: &dyn Fn(Time) -> f32| rveg_core::Param::from_keys(times.iter().map(|t| Keyframe::new(*t, f(*t), Curve::Linear)));
        let carried = was.attach.as_ref().filter(|a| a.lay.is_none());
        if carried.is_some() || was.pan_crop.as_ref().is_some_and(|pc| pc.follow.is_some()) {
            let keys: Vec<Keyframe<_>> = times.iter().filter_map(|t| Some(Keyframe::new(*t, scene.placed(&was, was.start + *t)?.0, Curve::Linear))).collect();
            if !keys.is_empty() {
                let own = was.pan_crop.clone().unwrap_or_else(|| PanCrop::new(Envelope::constant(keys[0].value)));
                e.pan_crop = Some(PanCrop { frame: Envelope::from_keys(keys), follow: None, still: false, ..own });
            }
        }
        if let Some(a) = carried {
            if a.hides {
                e.opacity = along(&|t| was.opacity.value_at(t) * scene.presence(a, Space::Whole(&was), was.start + t));
            }
            e.attach = None;
        }
        for (r, own) in e.fx.iter_mut().zip(&was.fx).filter(|(r, _)| r.enabled && r.plugin == TITLE && !r.attach.is_empty()) {
            let Some(info) = scene.rt.registry.info(TITLE) else { continue };
            let space = Space::Picture(&was);
            let at = |name: &str, t: Time| {
                let placed = scene.params(info, own, space, was.start + t, t)?.0;
                match placed.get(name)? {
                    ParamValue::Placed(v) => Some(*v),
                    ParamValue::Float(v) => Some(v.value_at(t)),
                    _ => None,
                }
            };
            for name in ["center_x", "center_y", "size"].into_iter().filter(|n| at(n, Time::ZERO).is_some()) {
                r.params.insert(name.to_owned(), ParamValue::Float(along(&|t| at(name, t).unwrap_or_default())));
            }
            r.attach.clear();
        }
    }
}

fn times(length: Time, rate: FrameRate) -> Vec<Time> {
    let n = rate.frame_at(length - Time(1)).max(0) + 1;
    (0..n).map(|k| rate.time_of_frame(k)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::edit::{MAX_RATE, MIN_RATE};
    use crate::exchange::build::Facts;
    use crate::exchange::describe::describe;
    use crate::exchange::{Edit, FCP7, Form, LIST, Pace, Source, build, of_text, sent, write_fcp7, write_fcpx, write_otio};
    use crate::model::{Id, MediaSource};
    use std::collections::HashMap;
    use crate::model::{AudioEvent, AudioTrack, BlendMode, Fade, Marker, MediaItem, ProjectSettings, Shared, Timeline};
    use rveg_core::PluginRef;
    use rveg_core::params::values;
    use rveg_video::CropRect;

    fn s(x: f64) -> Time {
        Time::from_seconds(x)
    }

    fn settings(rate: FrameRate) -> ProjectSettings {
        ProjectSettings { width: 1920, height: 1080, frame_rate: rate, ..Default::default() }
    }

    /// A project with two films (1280 × 720 at 60, 1920 × 1080 at 30, 20 s each, with their sound), and
    /// what is known of them.
    fn project() -> (Project, HashMap<Id, Facts>, [Id; 2]) {
        let mut p = Project::new(settings(FrameRate::FPS_30));
        let ids = ["A b&é.mp4", "B.mp4"].map(|n| p.add_media(n, MediaSource::File { path: format!("D:/Films/{n}").into() }));
        let facts = |size, rate| Facts { numbered: false, size: Some(size), rate: Some(rate), still: false, length: Some(s(20.0)), sounds: vec![2], alpha: false, timecode: None };
        let known = HashMap::from([(ids[0], facts((1280, 720), FrameRate::FPS_60)), (ids[1], facts((1920, 1080), FrameRate::FPS_30))]);
        (p, known, ids)
    }

    fn clip(p: &mut Project, media: Id, start: f64, length: f64, take: f64) -> VideoEvent {
        VideoEvent { take_offset: s(take), loop_media: false, ..VideoEvent::new(p.new_id(), media, s(start), s(length)) }
    }

    fn track(p: &mut Project, name: &str, clips: Vec<VideoEvent>) {
        let mut t = VideoTrack::new(p.new_id(), name);
        for e in clips {
            t.add(e);
        }
        p.video_tracks.push(t);
    }

    /// `p` written then read again: what was written, what is read, the project it makes.
    fn trip(p: &Project, facts: &HashMap<Id, Facts>) -> (Described, Edit, Project) {
        let d = describe(p, facts, &HashMap::new(), None, &FCP7);
        let text = write_fcp7::write(&d);
        let back = of_text(&text, "x", None).unwrap_or_else(|e| panic!("{e}\n{text}"));
        let found: Vec<build::Found> = back.media.iter().map(|m| (Some(m.path.clone()), p.media.iter().find(|i| i.name == m.name).and_then(|i| facts.get(&i.id).cloned()))).collect();
        let made = build::project(back.clone(), &found).project;
        made.validate().unwrap();
        (d, back, made)
    }

    fn near(a: Time, b: Time) -> bool {
        (a - b).seconds().abs() < 0.001
    }

    /// A picture on screen: its media, its number there, two of its corners, its opacity.
    type Seen = (String, i64, [(f64, f64); 2], f32);

    /// Both show the same pictures of their media at the same places.
    fn same_pictures(p: &Project, q: &Project, sizes: [(u32, u32); 2], times: impl Iterator<Item = f64>) {
        let seen = |p: &Project, t: Time| -> Vec<Seen> {
            let mut out = Vec::new();
            for e in p.video_tracks.iter().rev().flat_map(|t| &t.events).filter(|e| e.start <= t && t < e.end()) {
                let name = p.media_item(e.media).map(|m: &MediaItem| m.name.clone()).unwrap();
                let size = sizes[usize::from(name.starts_with('B'))];
                let local = t - e.start;
                let (rect, fit) = e.pan_crop.as_ref().map_or((CropRect::fit(size.0, size.1, 16.0 / 9.0), rveg_video::Fit::KEEP), |pc| (pc.rect_at(local, size, (1920, 1080)), pc.fit()));
                let place = rveg_video::Placing::new(&rect, fit, 1920.0, 1080.0);
                let rate = if name.starts_with('B') { 30.0 } else { 60.0 };
                out.push((name, (e.source_seconds(local) * rate + 1e-4).floor() as i64, [place.output(0.0, 0.0), place.output(f64::from(size.0), 0.0)], e.opacity.value_at(local)));
            }
            out
        };
        for t in times {
            let (a, b) = (seen(p, s(t)), seen(q, s(t)));
            assert_eq!(a.len(), b.len(), "{t} s: {a:?} {b:?}");
            for (x, y) in a.iter().zip(&b) {
                assert!(x.0 == y.0 && (x.1 - y.1).abs() <= 1, "{t} s: {x:?} {y:?}");
                assert!((x.3 - y.3).abs() < 0.02, "{t} s: {x:?} {y:?}");
                for (m, n) in x.2.iter().zip(&y.2) {
                    assert!((m.0 - n.0).hypot(m.1 - n.1) < 2.0, "{t} s: {x:?} {y:?}");
                }
            }
        }
    }

    #[test]
    fn what_is_written_is_read_again_as_it_was() {
        let (mut p, facts, [a, b]) = project();
        let whole = CropRect::full(1280, 720);
        let plain = clip(&mut p, a, 0.0, 2.0, 3.0);
        let faster = VideoEvent { playback_rate: 2.5, ..clip(&mut p, b, 2.0, 2.0, 5.0) };
        let backward = VideoEvent { velocity: Some(Envelope::constant(-1.0)), ..clip(&mut p, b, 4.0, 2.0, 9.0) };
        let ramp = Envelope::from_keys([Keyframe::new(s(0.0), 1.0, Curve::Smooth), Keyframe::new(s(1.0), 3.0, Curve::Fast), Keyframe::new(s(2.0), 0.25, Curve::Linear)]);
        let ramped = VideoEvent { velocity: Some(ramp), ..clip(&mut p, a, 6.0, 2.0, 1.0) };
        let turned = CropRect { center_x: 500.0, center_y: 300.0, width: 640.0, height: 360.0, rotation: 200.0 };
        let moves = PanCrop::new(Envelope::from_keys([Keyframe::new(s(0.0), whole, Curve::Smooth), Keyframe::new(s(1.5), turned, Curve::Linear)]));
        let moved = VideoEvent { pan_crop: Some(moves), ..clip(&mut p, a, 8.0, 2.0, 4.0) };
        let light = VideoEvent { opacity: Envelope::from_keys([Keyframe::new(s(0.0), 0.2, Curve::Slow), Keyframe::new(s(2.0), 0.9, Curve::Linear)]), blend: BlendMode::Screen, ..clip(&mut p, b, 10.0, 2.0, 4.0) };
        track(&mut p, "Main", vec![plain, faster, backward, ramped, moved, light]);
        p.add_marker(Marker::new(s(1.0), "<Go> & \"see\""));
        let (d, back, made) = trip(&p, &facts);
        assert_eq!(d.left, Left::default());
        assert_eq!(back.media.iter().map(|m| m.path.clone()).collect::<Vec<_>>(), [PathBuf::from("D:/Films/A b&é.mp4"), PathBuf::from("D:/Films/B.mp4")]);
        assert_eq!((made.markers.len(), made.markers[0].label.as_str()), (1, "<Go> & \"see\""));
        assert_eq!(made.video_tracks[0].name, "Main");
        assert_eq!(made.video_tracks[0].events[5].blend, BlendMode::Screen);
        same_pictures(&p, &made, [(1280, 720), (1920, 1080)], (0..359).map(|k| (f64::from(k) + 0.1) / 30.0));
        // Once more, it does not change any more.
        let again = trip(&made, &made.media.iter().filter_map(|m| Some((m.id, facts.values().find(|f| f.size == Some(if m.name.starts_with('B') { (1920, 1080) } else { (1280, 720) }))?.clone()))).collect()).2;
        same_pictures(&made, &again, [(1280, 720), (1920, 1080)], (0..359).map(|k| (f64::from(k) + 0.1) / 30.0));
    }

    #[test]
    fn markers_keep_their_length_and_their_color_as_far_as_the_file_can_say_them() {
        use crate::markers::MarkerColor::{Blue, Orange, Purple, Yellow};
        let (mut p, facts, [a, _]) = project();
        let one = clip(&mut p, a, 0.0, 10.0, 0.0);
        track(&mut p, "V", vec![one]);
        for (from, lasts, color) in [(1.0, 3.0, Blue), (2.0, 0.0, Orange), (5.0, 0.5, Purple)] {
            p.add_marker(Marker { length: s(lasts), color, ..Marker::new(s(from), "Here") });
        }
        let told = |can: &crate::exchange::Skills| describe(&p, &facts, &HashMap::new(), None, can);
        let written = [
            (write_fcp7::write(&told(&FCP7)), true, [Yellow; 3]),
            (write_fcpx::write(&told(&FCP7)), true, [Yellow; 3]),
            (write_otio::write(&told(&FCP7), true), true, [Blue, Orange, Purple]),
            (write_edl::write(&told(&LIST), "L")[0].clone(), false, [Blue, crate::markers::MarkerColor::Red, Purple]),
        ];
        for (text, lengths, colors) in written {
            let made = build::project(of_text(&text, "x", None).unwrap(), &[]).project;
            assert_eq!(made.markers.iter().map(|m| m.color).collect::<Vec<_>>(), colors, "{text}");
            let spans: Vec<(f64, f64)> = made.markers.iter().map(|m| (m.time.seconds(), m.length.seconds())).collect();
            for (a, b) in spans.iter().zip([(1.0, 3.0), (2.0, 0.0), (5.0, 0.5)]) {
                assert!((a.0 - b.0).abs() < 0.02 && (a.1 - if lengths { b.1 } else { 0.0 }).abs() < 0.02, "{spans:?} {text}");
            }
        }
    }

    #[test]
    fn a_clip_backward_starts_with_its_own_picture() {
        // As Premiere writes it: the point of a picture is its end.
        let (mut p, facts, [_, b]) = project();
        let e = VideoEvent { velocity: Some(Envelope::constant(-1.0)), ..clip(&mut p, b, 0.0, 1.0, 9.0) };
        // Picture 270 at the first instant, 241 at the last one.
        assert_eq!((e.source_seconds(Time::ZERO) * 30.0).round(), 270.0);
        track(&mut p, "V", vec![e]);
        let text = write_fcp7::write(&describe(&p, &facts, &HashMap::new(), None, &FCP7));
        assert!(text.contains("<value>TRUE</value>") && text.contains("<when>329</when>") && text.contains("<value>271</value>"), "{text}");
        let made = trip(&p, &facts).2;
        assert_eq!((made.video_tracks[0].events[0].source_seconds(Time::ZERO) * 30.0).floor(), 270.0);
    }

    #[test]
    fn crossfades_fades_and_the_clips_over_others() {
        let (mut p, facts, [a, b]) = project();
        let wipe = PluginRef::new("rveg.linear_wipe", values([("angle", 90.0.into())]));
        let first = VideoEvent { fade_in: Fade::new(s(0.5), Curve::Linear), ..clip(&mut p, a, 0.0, 4.0, 1.0) };
        let second = VideoEvent { transition: Some(wipe.clone()), fade_out: Fade::new(s(1.0), Curve::Linear), ..clip(&mut p, b, 3.0, 4.0, 1.0) };
        // Inside the second one: it goes above.
        let third = VideoEvent { transition: Some(PluginRef::new("rveg.ink", Default::default())), ..clip(&mut p, a, 4.5, 1.0, 8.0) };
        track(&mut p, "V", vec![first, second, third]);
        let (d, _, made) = trip(&p, &facts);
        assert_eq!(d.left.transitions.values().sum::<usize>(), 1, "{:?}", d.left);
        assert_eq!(made.video_tracks.iter().map(|t| t.events.len()).collect::<Vec<_>>(), [1, 2]);
        let [x, y] = &made.video_tracks[1].events[..] else { panic!() };
        assert!(near(x.fade_in.length, s(0.5)) && near(x.end(), s(4.0)) && near(y.start, s(3.0)) && near(y.fade_out.length, s(1.0)));
        assert!(near(x.take_offset, s(1.0)) && near(y.take_offset, s(1.0)));
        let way = y.transition.as_ref().unwrap();
        assert_eq!((way.plugin.as_str(), &way.params["angle"]), ("rveg.linear_wipe", &wipe.params["angle"]));
        let over = &made.video_tracks[0].events[0];
        assert!(near(over.start, s(4.5)) && near(over.length, s(1.0)) && near(over.take_offset, s(8.0)));
    }

    #[test]
    fn a_media_that_starts_again_or_ends_is_cut_there() {
        let (mut p, facts, [_, b]) = project();
        let mut again = clip(&mut p, b, 0.0, 5.0, 18.0);
        again.loop_media = true;
        let past = clip(&mut p, b, 6.0, 5.0, 18.0);
        track(&mut p, "V", vec![again, past]);
        let id = p.new_id();
        let mut sound = AudioTrack::new(p.new_id(), "S");
        sound.add(AudioEvent { take_offset: s(18.0), ..AudioEvent::new(id, b, s(6.0), s(5.0)) });
        p.audio_tracks.push(sound);
        let (_, _, made) = trip(&p, &facts);
        let e = &made.video_tracks[0].events;
        assert_eq!(e.len(), 4);
        assert!(near(e[1].start, s(2.0)) && near(e[1].take_offset, Time::ZERO) && near(e[1].length, s(3.0)));
        // Its last picture, all along.
        assert!(near(e[3].start, s(8.0)) && near(e[3].length, s(3.0)));
        let at = |t: f64| (e[3].source_seconds(s(t)) * 30.0 + 1e-3).floor();
        assert_eq!((at(0.0), at(2.9)), (599.0, 599.0));
        // Nothing is heard past the end.
        assert!(made.audio_tracks[0].events.len() == 1 && near(made.audio_tracks[0].events[0].length, s(2.0)));
    }

    #[test]
    fn volumes_balance_and_the_two_sides_of_a_sound() {
        let (mut p, facts, [a, _]) = project();
        let (group, id) = (p.new_id(), p.new_id());
        let mut picture = clip(&mut p, a, 1.0, 3.0, 2.0);
        picture.group = Some(group);
        track(&mut p, "V", vec![picture]);
        let mut t = AudioTrack::new(p.new_id(), "Voice");
        let volume = rveg_core::Param::from_keys([Keyframe::new(s(0.0), 0.0, Curve::Smooth), Keyframe::new(s(3.0), -20.0, Curve::Linear)]);
        t.add(AudioEvent { take_offset: s(2.0), group: Some(group), gain_db: -3.0, volume: Some(volume), fade_out: Fade::new(s(1.0), Curve::Slow), ..AudioEvent::new(id, a, s(1.0), s(3.0)) });
        t.volume_db = Envelope::constant(2.0);
        t.pan = Envelope::constant(-0.5);
        t.muted = true;
        p.audio_tracks.push(t);
        // One decibel less on the bus it goes through, two at the end.
        p.master_volume_db = Envelope::constant(-2.0);
        let voice = p.audio_tracks[0].id;
        let bus = crate::buses::make(&mut p, &[voice], "Voices");
        p.bus_mut(bus).unwrap().volume_db = Envelope::constant(1.0);
        let (d, back, made) = trip(&p, &facts);
        assert_eq!((d.left.pans, d.left.loud), (1, 0));
        // One clip again, with its picture.
        assert_eq!(back.sequences[0].audio.iter().map(|t| t.clips.len()).sum::<usize>(), 1);
        let (v, t) = (&made.video_tracks[0].events[0], &made.audio_tracks[0]);
        let e = &t.events[0];
        assert!(v.group.is_some() && v.group == e.group && t.muted && t.name == "Voice");
        assert!((t.pan.value_at(Time::ZERO) + 0.5).abs() < 0.01 && e.fade_out.curve == Curve::Slow && near(e.fade_out.length, s(1.0)));
        let was = &p.audio_tracks[0].events[0];
        for k in 0..30 {
            let at = s(f64::from(k) / 10.0);
            let (x, y) = (was.volume_at(at) + 1.0, e.volume_at(at) + t.volume_db.value_at(e.start + at));
            assert!((x - y).abs() < 0.6, "{at:?}: {x} {y}");
        }
    }

    #[test]
    fn a_timeline_inside_and_a_camera_of_another() {
        let (mut p, facts, [a, b]) = project();
        let [main, inside] = ["Main", "Inside"].map(|n| p.add_media(n, MediaSource::Timeline));
        p.open_timeline = Some(main);
        let (one, two) = (clip(&mut p, a, 0.0, 10.0, 1.0), clip(&mut p, b, 2.0, 10.0, 3.0));
        track(&mut p, "One", vec![one]);
        track(&mut p, "Two", vec![two]);
        let video_tracks = std::mem::take(&mut p.video_tracks);
        let camera = video_tracks[1].id;
        p.timelines.push(Shared::new(Timeline { media: inside, width: 1920, height: 1080, motion_blur: None, video_tracks, audio_tracks: Vec::new(), buses: Vec::new(), video_output_fx: Vec::new(), video_output_grade: None, master_fx: Vec::new(), master_volume_db: Envelope::constant(0.0), show_master: false, loudness: None, markers: Vec::new(), folders: Vec::new() }));
        let whole = clip(&mut p, inside, 0.0, 4.0, 1.0);
        let shot = VideoEvent { camera: Some(camera), ..clip(&mut p, inside, 4.0, 3.0, 5.0) };
        // The camera had not started yet: it stays a timeline.
        let early = VideoEvent { camera: Some(camera), ..clip(&mut p, inside, 7.0, 3.0, 0.0) };
        track(&mut p, "V", vec![whole, shot, early]);
        let d = describe(&p, &facts, &HashMap::new(), None, &FCP7);
        let clips = &d.edit.sequences[0].video[0].clips;
        assert!(matches!(clips[0].source, Source::Sequence(1)) && matches!(clips[2].source, Source::Sequence(2)));
        // The film of the camera itself, 5 s in the timeline being 6 s in it.
        assert!(matches!(clips[1].source, Source::File(i) if d.edit.media[i].name == "B.mp4") && near(clips[1].take, s(6.0)));
        let (_, back, made) = trip(&p, &facts);
        assert_eq!(back.sequences.len(), 3);
        assert_eq!(made.timelines.len(), 2);
    }

    #[test]
    fn texts_and_colors_are_where_they_were() {
        let (mut p, facts, _) = project();
        let nothing = p.add_media("Title", MediaSource::VideoGenerator { generator: PluginRef::new("rveg.gen.solid", values([("color", [0.0, 0.0, 0.0, 0.0].into())])), width: 1920, height: 1080 });
        let red = p.add_media("Red", MediaSource::VideoGenerator { generator: PluginRef::new("rveg.gen.solid", values([("color", [1.0, 0.0, 0.0, 0.5].into())])), width: 1920, height: 1080 });
        let title = PluginRef::new(TITLE, values([("text", ParamValue::Text("Two\nlines <3".into())), ("size", 10.0.into()), ("center_x", 20.0.into()), ("center_y", (-30.0).into()), ("weight", ParamValue::Choice(8))]));
        let mut e = clip(&mut p, nothing, 1.0, 2.0, 0.0);
        e.fx.push(title);
        let mut turned = e.clone();
        (turned.id, turned.start) = (p.new_id(), s(4.0));
        turned.fx[0].params.insert("angle".into(), 30.0.into());
        turned.fx[0].params.insert("outline".into(), 5.0.into());
        let color = clip(&mut p, red, 0.0, 6.0, 0.0);
        track(&mut p, "Titles", vec![e, turned]);
        track(&mut p, "Colors", vec![color]);
        let (d, back, _) = trip(&p, &facts);
        // The outline of the second one stays here.
        assert_eq!(d.left.titles, 1);
        let video = &back.sequences[0].video;
        let Source::Titles(t) = &video[0].clips[0].source else { panic!("{:?}", video[0]) };
        assert_eq!(t[0].text, "Two\nlines <3");
        assert!(t[0].weight == 700 && (t[0].size - 0.1).abs() < 0.002 && (t[0].place.0 - 20.0).abs() < 0.1 && (t[0].place.1 + 30.0).abs() < 0.1, "{t:?}");
        // The other one is turned by its frame.
        assert!((video[0].clips[1].framing.turn[0].1 - 30.0).abs() < 0.01);
        assert!(matches!(video[1].clips[0].source, Source::Color([r, g, _, _]) if r > 0.99 && g < 0.01) && (video[1].clips[0].opacity[0].1 - 0.5).abs() < 0.01);
    }

    #[test]
    fn what_goes_with_a_detail_is_given_places() {
        use crate::attached::tests::{Case, H, TIMES, W};
        let c = Case::new();
        assert!(follows(&c.p));
        let settled = settled(&c.p, &c.rt);
        assert!(!follows(&settled));
        let e = &settled.video_tracks[0].events[0];
        let scene = Scene::new(&c.p, &c.rt);
        for t in TIMES {
            // At a picture of the project.
            let t = FrameRate::FPS_25.time_of_frame(FrameRate::FPS_25.frame_at(s(t)));
            let (was, _) = scene.placed(&c.p.video_tracks[0].events[0], t).unwrap();
            let now = e.pan_crop.as_ref().unwrap().rect_at(t - e.start, (20, 20), (W, H));
            assert!((was.center_x - now.center_x).hypot(was.center_y - now.center_y) < 0.01, "{was:?} {now:?}");
        }
        let plain = project().0;
        assert!(matches!(super::settled(&plain, &c.rt), Cow::Borrowed(_)));
    }

    #[test]
    fn what_is_laid_on_a_surface_stays_there_and_is_drawn() {
        use crate::exchange::describe::Need;
        let c = crate::surface::tests::Case::new();
        // No frame says a perspective.
        assert!(!follows(&c.p) && settled(&c.p, &c.rt).video_tracks[0].events[0].attach.is_some());
        let d = describe(&c.p, &HashMap::new(), &HashMap::new(), None, &FCP7);
        assert_eq!(d.poor.pictures.get(&c.red), Some(&Need::Look));
        assert_eq!(d.left.effects.values().sum::<usize>(), 1, "{:?}", d.left.effects);
    }

    #[test]
    fn a_list_has_its_cuts_dissolves_and_speeds() {
        let (mut p, mut facts, [a, b]) = project();
        facts.get_mut(&b).unwrap().timecode = Some("10:00:00:00".into());
        let (group, id) = (p.new_id(), p.new_id());
        let first = VideoEvent { group: Some(group), ..clip(&mut p, a, 0.0, 2.0, 1.0) };
        let second = clip(&mut p, b, 2.0, 3.0, 4.0);
        let third = VideoEvent { fade_out: Fade::new(s(1.0), Curve::Linear), playback_rate: 0.5, ..clip(&mut p, b, 4.0, 4.0, 10.0) };
        track(&mut p, "V", vec![first, second, third]);
        let mut t = AudioTrack::new(p.new_id(), "A");
        t.add(AudioEvent { take_offset: s(1.0), group: Some(group), ..AudioEvent::new(id, a, Time::ZERO, s(2.0)) });
        p.audio_tracks.push(t);
        let d = describe(&p, &facts, &HashMap::new(), None, &LIST);
        let [text] = &write_edl::write(&d, "Mine")[..] else { panic!() };
        let lines: Vec<&str> = text.lines().filter(|l| l.starts_with("00") || l.starts_with("M2")).collect();
        assert_eq!(
            lines,
            [
                "001  AX       AA/V  C        00:00:01:00 00:00:03:00 01:00:00:00 01:00:02:00",
                "002  AX       V     C        10:00:04:00 10:00:06:00 01:00:02:00 01:00:04:00",
                "003  AX       V     C        10:00:06:00 10:00:06:00 01:00:04:00 01:00:04:00",
                "003  AX       V     D    030 10:00:10:00 10:00:11:15 01:00:04:00 01:00:07:00",
                "M2   AX             015.0                10:00:10:00",
                "004  AX       V     C        10:00:11:15 10:00:11:15 01:00:07:00 01:00:07:00",
                "004  BL       V     D    030 00:00:00:00 00:00:01:00 01:00:07:00 01:00:08:00",
            ],
            "{text}"
        );
        let back = of_text(text, "x", None).unwrap();
        let found: Vec<build::Found> = back.media.iter().map(|m| (Some(m.path.clone()), p.media.iter().find(|i| i.name == m.name).and_then(|i| facts.get(&i.id).cloned()))).collect();
        assert_eq!(back.sequences[0].rate, Some(FrameRate::FPS_30));
        let made = build::project(back, &found).project;
        let e = &made.video_tracks[0].events;
        assert_eq!(e.len(), 3);
        assert!(near(e[0].take_offset, s(1.0)) && near(e[1].take_offset, s(4.0)) && near(e[1].end(), s(5.0)));
        assert!(near(e[2].start, s(4.0)) && near(e[2].take_offset, s(10.0)) && near(e[2].end(), s(8.0)) && near(e[2].fade_out.length, s(1.0)) && (e[2].playback_rate - 0.5).abs() < 1e-3);
        assert!(made.audio_tracks[0].events.len() == 1 && e[0].group.is_some());
    }

    /// However late its first cut is, a list starts where the project does, and a marker before that cut
    /// is not before the start.
    #[test]
    fn a_list_that_starts_late_keeps_its_places() {
        for (start, marks) in [(1200.0, vec![2.0, 1201.0]), (1200.0, vec![]), (4000.0, vec![5.0])] {
            let (mut p, facts, [a, _]) = project();
            let one = clip(&mut p, a, start, 2.0, 0.0);
            track(&mut p, "V", vec![one]);
            p.markers.clear();
            marks.iter().for_each(|m| { p.add_marker(Marker::new(s(*m), "Here")); });
            let text = &write_edl::write(&describe(&p, &facts, &HashMap::new(), None, &LIST), "Late")[0];
            let made = build::project(of_text(text, "x", None).unwrap(), &[]).project;
            assert!(near(made.video_tracks[0].events[0].start, s(start)), "{text}");
            assert_eq!(made.markers.len(), marks.len());
            assert!(made.markers.iter().zip(&marks).all(|(m, at)| near(m.time, s(*at))), "{:?}", made.markers);
        }
    }

    /// The rate of a clip has limits here; what is beyond them is in its velocity.
    #[test]
    fn a_speed_beyond_the_limits_is_still_a_speed() {
        for speed in [0.02, 0.5, 30.0, -0.02, -3.0] {
            let (mut p, facts, [a, _]) = project();
            let take = if speed < 0.0 { 15.0 } else { 0.0 };
            let one = VideoEvent { playback_rate: f64::abs(speed), velocity: (speed < 0.0).then(|| Envelope::constant(-1.0)), ..clip(&mut p, a, 0.0, 0.5, take) };
            track(&mut p, "V", vec![one]);
            let (.., made) = trip(&p, &facts);
            let e = &made.video_tracks[0].events[0];
            assert!((MIN_RATE..=MAX_RATE).contains(&e.playback_rate), "{speed}: {}", e.playback_rate);
            let got = e.playback_rate * e.velocity.as_ref().map_or(1.0, |v| v.value_at(Time::ZERO));
            assert!((got - speed).abs() < speed.abs() * 0.1, "{speed}: {got}");
        }
    }

    #[test]
    fn lists_of_other_tracks_go_beside_it_and_over_no_one() {
        let dir = std::env::temp_dir().join(format!("rveg-lists-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (mut p, _, [a, b]) = project();
        let (low, high) = (clip(&mut p, a, 0.0, 2.0, 0.0), clip(&mut p, b, 0.0, 2.0, 0.0));
        track(&mut p, "Up", vec![high]);
        track(&mut p, "Down", vec![low]);
        std::fs::write(dir.join("Mine 2.edl"), "TITLE: Another one\r\n").unwrap();
        let to = dir.join("Mine.edl");
        let names = |w: &Written| w.files.iter().map(|f| f.file_name().unwrap().to_string_lossy().into_owned()).collect::<Vec<_>>();
        let first = sent(&p, &to).unwrap();
        assert_eq!((names(&first), first.left.missing), (vec!["Mine.edl".to_owned(), "Mine 2 (2).edl".to_owned()], 2));
        // Again: over its own.
        assert_eq!(names(&sent(&p, &to).unwrap()), names(&first));
        assert!(std::fs::read_to_string(dir.join("Mine 2.edl")).unwrap().contains("Another"));
        let xml = sent(&p, &dir.join("Mine.XML")).unwrap();
        assert_eq!(xml.files.len(), 1);
        assert!(sent(&Project::new(settings(FrameRate::FPS_30)), &to).is_err());
        assert!(Form::of(Path::new("a.EDL")) == Some(Form::Edl) && Form::of(Path::new("a.rveg")).is_none());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn speeds_changing_are_points_close_enough() {
        let (mut p, facts, [a, _]) = project();
        let ramp = Envelope::from_keys([Keyframe::new(s(0.0), 0.0, Curve::Smooth), Keyframe::new(s(4.0), 4.0, Curve::Linear)]);
        let e = VideoEvent { velocity: Some(ramp), ..clip(&mut p, a, 0.0, 4.0, 2.0) };
        track(&mut p, "V", vec![e]);
        let d = describe(&p, &facts, &HashMap::new(), None, &FCP7);
        assert!(matches!(d.edit.sequences[0].video[0].clips[0].pace, Pace::Changing(_)));
        let made = trip(&p, &facts).2;
        same_pictures(&p, &made, [(1280, 720), (1920, 1080)], (0..119).map(|k| (f64::from(k) + 0.1) / 30.0));
    }
}
