//! Slow motion whose missing frames are made by the AI engine (`Resample::Ai`): where, when, and what stands for
//! it. The engine itself is not here: a stand-in writes what it was asked for in the picture.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use rveg_core::{Envelope, FrameRate, PluginInfo, PluginRef, Time};
use rveg_engine::*;
use rveg_video::between::Ways;
use rveg_video::{Frame, Rgba};

/// A number that grows by one at each picture.
#[derive(Debug)]
struct Filmed(FrameRate);

impl rveg_video::VideoSource for Filmed {
    fn size(&self) -> (u32, u32) {
        (32, 18)
    }
    fn frame_rate(&self) -> FrameRate {
        self.0
    }
    fn duration(&self) -> Option<Time> {
        Some(Time::from_seconds(10.0))
    }
    fn frame(&self, index: i64) -> Frame {
        Frame::filled(32, 18, Rgba::rgb(index as f32 / 1000.0, 0.0, 0.0))
    }
}

static FILMED: PluginInfo = PluginInfo { id: "test.filmed", name: "Filmed", category: "Test", params: &[] };

impl rveg_video::VideoGenerator for Filmed {
    fn info(&self) -> &'static PluginInfo {
        &FILMED
    }
    fn create(&self, _: &rveg_core::params::Params, _: u32, _: u32, _: FrameRate) -> Arc<dyn rveg_video::VideoSource> {
        Arc::new(Filmed(self.0))
    }
}

/// A clip of ten seconds filmed at `rate` a second, in a project at 60, at the speed `speed`.
fn filmed(rate: u32, speed: f64) -> (Project, Runtime) {
    let mut p = Project::new(ProjectSettings { width: 32, height: 18, frame_rate: FrameRate { num: 60, den: 1 }, ..ProjectSettings::default() });
    let m = p.add_media("filmed", MediaSource::VideoGenerator { generator: PluginRef::new(FILMED.id, Default::default()), width: 32, height: 18 });
    let mut registry = Registry::builtin();
    registry.video_generators.push(Arc::new(Filmed(FrameRate { num: rate, den: 1 })));
    let mut rt = Runtime::new(Arc::new(registry));
    rt.sync(&p);
    let id = p.new_id();
    let mut e = VideoEvent::new(id, m, Time::ZERO, Time::from_seconds(10.0)).with_resample(Resample::Ai).with_velocity(Envelope::constant(speed));
    e.take_offset = Time::from_seconds(1.0);
    p.add_video_track("V1").add(e);
    (p, rt)
}

/// One test, for what makes the frames is the same for the whole program.
#[test]
fn the_ai_makes_what_is_missing_and_only_that() {
    let shown = |p: &Project, rt: &Runtime, f: i64, copies: Copies| f64::from(render_frame(p, rt, f, Quality { copies, ..Quality::FULL }).get(16, 9).r) * 1000.0;
    let whole = |n: f64| (n - n.round()).abs() < 0.005;
    let (slow, slow_rt) = filmed(60, 0.25);

    // No engine: the optical flow makes them, and it is known.
    let before = between::missed();
    assert!((shown(&slow, &slow_rt, 2, Copies::Never) - 60.5).abs() < 0.02);
    assert_eq!(between::missed(), before + 1);
    assert!(!reading(&slow, &slow_rt, 2, Quality { copies: Copies::Any, ..Quality::FULL }).copied, "nothing better to wait for");

    // The stand-in gives the first of the two pictures: its number tells the frame was made by it.
    let asked = Arc::new(Mutex::new(Vec::new()));
    let fails = Arc::new(AtomicBool::new(false));
    let (told, falls) = (asked.clone(), fails.clone());
    between::make_with(|w, h| (w, h), move |pair, t| {
        assert_eq!((pair.width, pair.height, pair.pictures[0].len(), pair.pictures[1].len()), (32, 18, 32 * 18 * 3, 32 * 18 * 3));
        told.lock().unwrap().push(t);
        (!falls.load(Ordering::Relaxed)).then(|| Ways::new(1, 1, [1.0, 1.0], vec![0.0, 0.0, 0.0, 0.0, 1.0]).unwrap())
    });
    let took = || std::mem::take(&mut *asked.lock().unwrap());

    // As long as the clip has enough pictures of its own, they are shown and nothing is asked for.
    for (rate, speed, made) in [(600, 1.0, false), (600, 0.37, false), (600, 0.1, false), (600, 0.09, true), (240, 0.25, false), (240, 0.2, true), (60, 1.0, false), (60, 0.5, true), (30, 1.0, true), (30, 2.0, false)] {
        between::forget();
        let (p, rt) = filmed(rate, speed);
        for f in 1..40 {
            assert!(whole(shown(&p, &rt, f, Copies::Never)), "{rate} at {speed}, frame {f}");
        }
        assert_eq!(!took().is_empty(), made, "{rate} at {speed}");
    }

    // At a quarter of the speed: three frames of four, at their instants; a whole one stays as filmed.
    between::forget();
    let seen: Vec<f64> = (0..5).map(|f| shown(&slow, &slow_rt, f, Copies::Never).round()).collect();
    assert_eq!((seen, took()), (vec![60.0, 60.0, 60.0, 60.0, 61.0], vec![0.25, 0.5, 0.75]));
    // Kept: the same frame again asks for nothing.
    shown(&slow, &slow_rt, 2, Copies::Never);
    assert!(took().is_empty());

    // During playback, the optical flow; the preview knows that a better picture can be had at rest.
    for copies in [Copies::Enough, Copies::Any] {
        assert!((shown(&slow, &slow_rt, 2, copies) - 60.5).abs() < 0.02, "{copies:?}");
        let r = reading(&slow, &slow_rt, 2, Quality { copies, ..Quality::FULL });
        assert!(r.slow && r.copied, "{copies:?}");
        assert!(!reading(&slow, &slow_rt, 4, Quality { copies, ..Quality::FULL }).copied, "one of its own");
    }
    assert!(!reading(&slow, &slow_rt, 2, Quality::FULL).copied);
    assert!(took().is_empty());

    // On a timeline that is slowed down, the clip of that timeline says how.
    between::forget();
    let (mut p, mut rt) = filmed(60, 1.0);
    let id = p.video_tracks[0].events[0].id;
    p.video_tracks[0].events[0].resample = Resample::Nearest;
    let made = timelines::nest(&mut p, &[id], "Slow").unwrap();
    for (resample, by_ai) in [(Resample::Ai, true), (Resample::OpticalFlow, false), (Resample::Nearest, false)] {
        let e = edit::video_event_mut(&mut p, made.clips[0]).unwrap();
        (e.playback_rate, e.resample) = (0.25, resample);
        rt.sync(&p);
        let n = shown(&p, &rt, 2, Copies::Never);
        assert_eq!((took().len(), whole(n)), (usize::from(by_ai), resample != Resample::OpticalFlow), "{resample:?}: {n}");
    }

    // The engine falls: the optical flow again, and the export says so.
    between::forget();
    fails.store(true, Ordering::Relaxed);
    let before = between::missed();
    assert!((shown(&slow, &slow_rt, 2, Copies::Never) - 60.5).abs() < 0.02);
    assert_eq!((between::missed(), took()), (before + 1, vec![0.5]));
    // A failure is not kept.
    fails.store(false, Ordering::Relaxed);
    assert!((shown(&slow, &slow_rt, 2, Copies::Never) - 60.0).abs() < 0.005);
}
