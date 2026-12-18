//! Motion tracking of a correction window over a clip's frames
//! (`rveg_video::tracking` does the computation; here we read the clip's frames in the needed order).

use rveg_core::{FrameRate, Time};
use rveg_video::secondary::Window;
use rveg_video::tracking::{Allow, Gray, Motion, Tracker, WORK};

use crate::model::VideoEvent;
use crate::render_video::event_source;
use crate::runtime::Runtime;

/// Frames read at once when tracking backwards: a backward seek restarts the decoder, so we read
/// packets in order and process them in reverse afterwards.
const BACKWARD_CHUNK: usize = 24;

/// End of a tracking run.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TrackEnd {
        /// Reached the requested end.
    Done,
        /// Lost at this project time (the object left, hid, or the image changed too much).
    Lost(Time),
        /// Stopped by the caller.
    Stopped,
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

/// Tracks the `window` (of a layer of `e`'s color grade) from the project frame under
/// `from`, forwards or backwards, over at most `count` frames (otherwise to the clip's edge).
///
/// `each(local, motion, done, total)` receives each frame, the first being the starting point:
/// `local` is the time within the event, `motion` the window's motion at that time.
/// Returning `false` stops the tracking.
#[allow(clippy::too_many_arguments)]
pub fn track_window(rt: &Runtime, e: &VideoEvent, rate: FrameRate, window: &Window, from: Time, forward: bool, count: Option<usize>, allow: Allow, mut each: impl FnMut(Time, Motion, usize, usize) -> bool) -> TrackEnd {
    let Some((first, last)) = event_frames(e, rate) else { return TrackEnd::Done };
    let f0 = rate.frame_at(from).clamp(first, last);
    let reach = count.map_or(i64::MAX / 4, |n| n as i64);
    let frames: Vec<i64> = if forward { (f0..=last.min(f0 + reach)).collect() } else { (first.max(f0 - reach)..=f0).rev().collect() };
    let total = frames.len();
    let local = |f: i64| (rate.time_of_frame(f) - e.start).max(Time::ZERO);
    let gray = |f: i64| Gray::from_frame(&event_source(rt, e, rate.time_of_frame(f), WORK).0);
    let mut tracker = Tracker::new(window, window.motion_at(local(f0)), allow);
    let mut done = 0;
    while done < total {
        let batch: Vec<(i64, Gray)> = if forward || done == 0 {
            vec![(frames[done], gray(frames[done]))]
        } else {
            // Packet read in increasing order, then rendered in tracking order.
            let n = (total - done).min(BACKWARD_CHUNK);
            let mut b: Vec<(i64, Gray)> = frames[done..done + n].iter().rev().map(|f| (*f, gray(*f))).collect();
            b.reverse();
            b
        };
        for (f, image) in batch {
            let t = local(f);
            match tracker.push(image, window.shape.value_at(t)) {
                Some(m) => {
                    if !each(t, m, done, total) {
                        return TrackEnd::Stopped;
                    }
                }
                None => return TrackEnd::Lost(rate.time_of_frame(f)),
            }
            done += 1;
        }
    }
    TrackEnd::Done
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{MediaSource, Project, ProjectSettings, VideoTrack};
    use rveg_core::{Envelope, PluginRef};
    use rveg_video::secondary::WindowKind;
    use rveg_video::tracking::Motion;

    fn s(x: f64) -> Time {
        Time::from_seconds(x)
    }

    #[test]
    fn a_still_picture_is_followed_frame_by_frame_in_both_directions() {
        let settings = ProjectSettings { width: 320, height: 180, frame_rate: FrameRate::FPS_25, sample_rate: 48_000, channels: 2, motion_blur: None, hdr: None };
        let mut p = Project::new(settings);
        let checker = PluginRef::new("rveg.gen.checker", Default::default());
        let id = p.add_media("Checker", MediaSource::VideoGenerator { generator: checker, width: 320, height: 180 });
        let (tid, eid) = (p.new_id(), p.new_id());
        let mut track = VideoTrack::new(tid, "V1");
        // An event that doesn't start on a project frame.
        track.add(VideoEvent::new(eid, id, s(1.01), s(1.0)));
        p.video_tracks.push(track);
        let rt = Runtime::for_project(&p);
        let e = p.video_tracks[0].events[0].clone();
        let rate = p.settings.frame_rate;
        assert_eq!(event_frames(&e, rate), Some((26, 50)));
        let window = Window::new(WindowKind::Rectangle);
        let mut seen = Vec::new();
        let end = track_window(&rt, &e, rate, &window, s(1.5), true, Some(4), Allow::default(), |t, m, done, total| {
            seen.push((t, m, done, total));
            true
        });
        assert_eq!(end, TrackEnd::Done);
        // The frame under the cursor, then 4 frames; times are local to the event.
        assert_eq!(seen.iter().map(|x| x.0).collect::<Vec<_>>(), (37..=41).map(|f| rate.time_of_frame(f) - s(1.01)).collect::<Vec<_>>());
        assert!(seen.iter().all(|x| x.3 == 5));
        for (_, m, _, _) in &seen {
            assert!(m.x.abs() < 1e-3 && m.y.abs() < 1e-3 && (m.scale - 1.0).abs() < 1e-3 && m.angle.abs() < 0.05, "still picture: {m:?}");
        }
        // Backwards to the start of the clip, starting from the tracking already done at that time.
        let start = Motion { x: 0.1, ..Motion::IDENTITY };
        let tracked = Window { track: Some(Envelope::constant(start)), ..window.clone() };
        let mut back = Vec::new();
        let end = track_window(&rt, &e, rate, &tracked, s(1.5), false, None, Allow::default(), |t, m, _, _| {
            back.push((t, m));
            true
        });
        assert_eq!(end, TrackEnd::Done);
        assert_eq!(back.len(), 37 - 26 + 1);
        assert_eq!(back.last().unwrap().0, rate.time_of_frame(26) - s(1.01));
        assert!(back.windows(2).all(|w| w[0].0 > w[1].0));
        assert!(back.iter().all(|(_, m)| (m.x - 0.1).abs() < 1e-3));
        // Stop requested.
        let end = track_window(&rt, &e, rate, &window, s(1.5), true, None, Allow::default(), |_, _, done, _| done < 2);
        assert_eq!(end, TrackEnd::Stopped);
    }
}
