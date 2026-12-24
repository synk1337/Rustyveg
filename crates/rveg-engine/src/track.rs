//! Analysis of the camera's motion over a clip's frames, for its stabilization
//! (`rveg_video::tracking` does the computation; here we read the frames).

use rveg_core::{FrameRate, Time};
use rveg_video::matching::reduce;
use rveg_video::stabilize::Stabilize;
use rveg_video::tracking::{CameraTracker, Gray, WORK};

use crate::model::VideoEvent;
use crate::render_video::{size_within, source_span};
use crate::runtime::Runtime;

/// Analyzes the camera's motion over the source frames `e` shows, for its stabilization (its
/// settings are kept, the analysis replaced). `each(done, total)` follows each frame; returning
/// `false` stops the analysis (`None`).
pub fn analyze_camera(rt: &Runtime, e: &VideoEvent, rate: FrameRate, mut each: impl FnMut(usize, usize) -> bool) -> Option<Stabilize> {
    let src = rt.video(e.media);
    let (first, last) = source_span(src.as_ref(), e, rate)?;
    let total = (last - first + 1) as usize;
    let mut camera = CameraTracker::new();
    let mut path = Vec::with_capacity(total);
    for (done, i) in (first..=last).enumerate() {
        path.push(camera.push(Gray::from_frame(&reduce(&src.frame_for(i, size_within(src.size(), WORK), false), WORK))));
        if !each(done + 1, total) {
            return None;
        }
    }
    let (w, h) = src.size();
    let mut s = Stabilize { first, fps: src.frame_rate().fps(), aspect: w as f32 / h.max(1) as f32, path, ..e.stabilize.clone().unwrap_or_default() };
    s.refresh();
    Some(s)
}

/// Project frames covered by an event (first, last).
pub fn event_frames(e: &VideoEvent, rate: FrameRate) -> Option<(i64, i64)> {
    let mut first = rate.frame_at(e.start);
    if rate.time_of_frame(first) < e.start {
        first += 1;
    }
    let last = rate.frame_at(e.end() - Time(1));
    (first <= last).then_some((first, last))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{MediaSource, Project, ProjectSettings, VideoTrack};
    use rveg_core::{Id, PluginRef};

    fn s(x: f64) -> Time {
        Time::from_seconds(x)
    }

    /// A shaky camera filming a textured scene while panning slowly to the right: 320 × 180,
    /// 25 frames per second, 3 seconds.
    #[derive(Debug)]
    struct Shaky;

    impl Shaky {
        /// Where the camera is at frame `i`, in pixels: the pan and the shakes.
        fn offset(i: i64) -> [f32; 2] {
            let t = i as f32;
            [1.2 * t + 5.0 * (t * 1.7).sin(), 3.5 * (t * 2.3).cos()]
        }
    }

    impl rveg_video::VideoSource for Shaky {
        fn size(&self) -> (u32, u32) {
            (320, 180)
        }
        fn frame_rate(&self) -> FrameRate {
            FrameRate::FPS_25
        }
        fn duration(&self) -> Option<Time> {
            Some(Time::from_seconds(3.0))
        }
        fn frame(&self, index: i64) -> rveg_video::Frame {
            let o = Shaky::offset(index);
            rveg_video::Frame::from_fn(320, 180, |x, y| {
                let (x, y) = (x as f32 + o[0], y as f32 + o[1]);
                let v = 0.5 + 0.18 * (0.11 * x + 0.3).sin() * (0.13 * y).sin() + 0.12 * (0.037 * x + 0.05 * y).sin() * (0.07 * y - 0.021 * x).cos() + 0.1 * (0.23 * x).sin() * (0.19 * y + 1.0).cos();
                rveg_video::Rgba::rgb(v, v * 0.9, v * 0.8)
            })
        }
    }

    #[derive(Debug)]
    struct ShakyGenerator;

    static SHAKY: rveg_core::PluginInfo = rveg_core::PluginInfo { id: "test.shaky", name: "Shaky", category: "Test", params: &[] };

    impl rveg_video::VideoGenerator for ShakyGenerator {
        fn info(&self) -> &'static rveg_core::PluginInfo {
            &SHAKY
        }
        fn create(&self, _: &rveg_core::Params, _: u32, _: u32, _: FrameRate) -> std::sync::Arc<dyn rveg_video::VideoSource> {
            std::sync::Arc::new(Shaky)
        }
    }

    #[test]
    fn a_shaky_camera_is_measured_and_steadied() {
        use crate::render_video::{Quality, render_at};
        use rveg_video::stabilize::StabilizeMode;
        let settings = ProjectSettings { width: 320, height: 180, frame_rate: FrameRate::FPS_25, sample_rate: 48_000, channels: 2, motion_blur: None, hdr: None };
        let mut p = Project::new(settings);
        let id = p.add_media("Shaky", MediaSource::VideoGenerator { generator: PluginRef::new("test.shaky", Default::default()), width: 320, height: 180 });
        let (tid, eid) = (p.new_id(), p.new_id());
        let mut track = VideoTrack::new(tid, "V1");
        // The clip shows source frames 10 to 59.
        track.add(VideoEvent { take_offset: s(0.4), ..VideoEvent::new(eid, id, s(1.0), s(2.0)) });
        p.video_tracks.push(track);
        let mut registry = crate::Registry::builtin();
        registry.video_generators.push(std::sync::Arc::new(ShakyGenerator));
        let mut rt = Runtime::new(std::sync::Arc::new(registry));
        rt.sync(&p);
        let e = p.video_tracks[0].events[0].clone();
        let mut seen = 0;
        let stab = analyze_camera(&rt, &e, p.settings.frame_rate, |done, total| {
            seen = done;
            assert_eq!(total, 50);
            true
        })
        .unwrap();
        assert_eq!((stab.first, stab.path.len(), seen), (10, 50, 50));
        // The measured path is the camera's (the scene moves the other way), to a fraction of a pixel.
        for (k, m) in stab.path.iter().enumerate() {
            let (o, o0) = (Shaky::offset(10 + k as i64), Shaky::offset(10));
            let (dx, dy) = (-(o[0] - o0[0]), -(o[1] - o0[1]));
            assert!((m.x * 180.0 - dx).abs() < 0.4 && (m.y * 180.0 - dy).abs() < 0.4, "frame {k}: {m:?} vs ({dx}, {dy})");
        }
        // Stabilized on a tripod, two neighboring frames show the same picture (inside the frame).
        let shake = |p: &Project, t: f64| {
            let (a, b) = (render_at(p, &rt, s(t), Quality::FULL), render_at(p, &rt, s(t + 0.04), Quality::FULL));
            let mut sum = 0.0f32;
            for y in 30..150 {
                for x in 60..260 {
                    sum += (a.get(x, y).r - b.get(x, y).r).abs();
                }
            }
            sum / (120.0 * 200.0)
        };
        let before = shake(&p, 1.6);
        p.video_tracks[0].events[0].stabilize = Some(rveg_video::stabilize::Stabilize { mode: StabilizeMode::Tripod, ..stab.clone() });
        let tripod = shake(&p, 1.6);
        assert!(tripod < before * 0.1, "{tripod} vs {before}");
        // Smoothed: the shakes go, and the zoom keeps the edges out of sight.
        let mut smooth = stab.clone();
        smooth.smoothing = 0.5;
        smooth.refresh();
        assert!(smooth.fill > 1.0 && smooth.fill < 1.3, "{}", smooth.fill);
        p.video_tracks[0].events[0].stabilize = Some(smooth);
        let steady = shake(&p, 1.6);
        assert!(steady < before * 0.5, "{steady} vs {before}");
        let frame = render_at(&p, &rt, s(1.6), Quality::FULL);
        assert!(frame.pixels().iter().all(|px| px.a > 0.99));
        // Trimmed, the analysis still applies (it follows the source frames).
        let mut slow = p.clone();
        crate::edit::trim_start(&mut slow, eid, s(1.2), s(0.1));
        assert_eq!(render_at(&slow, &rt, s(1.6), Quality::FULL), frame);
    }

    #[test]
    fn the_frames_of_a_clip_start_inside_it() {
        // An event that doesn't start on a project frame.
        let e = VideoEvent::new(Id(1), Id(2), s(1.01), s(1.0));
        assert_eq!(event_frames(&e, FrameRate::FPS_25), Some((26, 50)));
    }
}
