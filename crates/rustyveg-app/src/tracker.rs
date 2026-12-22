//! Motion tracking of windows: those of the correction layers (Color panel), the masks of a
//! clip's effects (Effects panel) and the subject its frame follows (Pan/Crop panel).
//!
//! The computation runs on a separate thread (`rveg_engine::track_window`). Each tracked frame enters
//! the project as soon as it arrives, and the cursor follows it: you see the window follow
//! the object in the preview. The whole track forms a single history step.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, TryRecvError, channel};
use std::time::Instant;

use eframe::egui;
use rveg_core::i18n::{decimal, n_};
use rveg_core::{Curve, Envelope, Keyframe, Time, tr, trn};
use rveg_engine::{Id, Project, TrackEnd, edit, event_frames, track_window};
use rveg_video::secondary::Window;
use rveg_video::tracking::{Allow, Motion};

use crate::app::State;

/// Where a clip's windows are: a layer of its grade, the mask of one of its effects, or the
/// subject its Pan/Crop frame follows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WindowHost {
    Layer(usize),
    Fx(usize),
    Frame,
}

/// A window of a clip: (clip, where, window).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TrackTarget {
    pub event: Id,
    pub host: WindowHost,
    pub window: usize,
}

/// Tracking requested from the panel, started at the end of the frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TrackRequest {
    pub target: TrackTarget,
    pub forward: bool,
    /// A single frame (otherwise up to the clip's edge).
    pub single: bool,
    /// Then, from the same frame, the other way: the whole clip.
    pub both: bool,
}

enum Msg {
    Key { local: Time, motion: Motion, done: usize, total: usize },
    End(TrackEnd),
}

struct Job {
    target: TrackTarget,
    stop: Arc<AtomicBool>,
    rx: Receiver<Msg>,
    done: usize,
    total: usize,
    started: Instant,
    /// Both ways: where it started from.
    from: Option<Time>,
    /// The way already done, when this is the second one.
    first: Option<Way>,
}

/// One way of a tracking done both ways: when it began, the frames tracked, and where the object
/// was lost.
struct Way {
    started: Instant,
    frames: usize,
    lost: Option<Time>,
}

/// Tracking state: what it tracks (size, rotation), the requests and the computation in progress.
#[derive(Default)]
pub struct Tracking {
    pub allow: Allow,
    pub requests: Vec<TrackRequest>,
    job: Option<Job>,
}

impl Tracking {
    pub fn busy(&self) -> bool {
        self.job.is_some()
    }

    /// Progress of this window's tracking: (frames tracked, to track), without the starting
    /// frame.
    pub fn progress(&self, target: TrackTarget) -> Option<(usize, usize)> {
        self.job.as_ref().filter(|j| j.target == target).map(|j| (j.done.saturating_sub(1), j.total.saturating_sub(1)))
    }

    pub fn stop(&self) {
        if let Some(j) = &self.job {
            j.stop.store(true, Ordering::Relaxed);
        }
    }
}

/// Stops the tracking in progress right away: the frames already tracked form its history
/// step (a Ctrl+Z during tracking therefore undoes all of it). Returns `None` when
/// no tracking is in progress, otherwise whether that step was recorded.
pub fn cancel(st: &mut State) -> Option<bool> {
    let job = st.tracking.job.take()?;
    job.stop.store(true, Ordering::Relaxed);
    Some(st.doc.checkpoint(n_("Track window")))
}

fn window_of(p: &Project, t: TrackTarget) -> Option<&Window> {
    let e = edit::video_event(p, t.event)?;
    match t.host {
        WindowHost::Layer(l) => e.grade.as_ref()?.layers.get(l)?.windows.get(t.window),
        WindowHost::Fx(i) => e.fx.get(i)?.mask.get(t.window),
        WindowHost::Frame => e.pan_crop.as_ref()?.follow.as_ref().map(|f| &f.window),
    }
}

fn window_mut(p: &mut Project, t: TrackTarget) -> Option<&mut Window> {
    let e = edit::video_event_mut(p, t.event)?;
    match t.host {
        WindowHost::Layer(l) => e.grade.as_mut()?.layers.get_mut(l)?.windows.get_mut(t.window),
        WindowHost::Fx(i) => e.fx.get_mut(i)?.mask.get_mut(t.window),
        WindowHost::Frame => e.pan_crop.as_mut()?.follow.as_mut().map(|f| &mut f.window),
    }
}

/// Keeps the tracking keys on one side only of `at` (inclusive): the other side is tracked again.
fn keep_side(track: &Option<Envelope<Motion>>, at: Time, before: bool) -> Option<Envelope<Motion>> {
    let keys: Vec<Keyframe<Motion>> = track.as_ref()?.keys().iter().filter(|k| if before { k.time <= at } else { k.time >= at }).cloned().collect();
    (!keys.is_empty()).then(|| Envelope::from_keys(keys))
}

/// Starts the requested tracks and stores the tracked frames. Called at the end of each frame of
/// the interface.
pub fn poll(st: &mut State, ctx: &egui::Context) {
    for r in std::mem::take(&mut st.tracking.requests) {
        start(st, r, None, ctx);
    }
    let Some(mut job) = st.tracking.job.take() else { return };
    if ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
        job.stop.store(true, Ordering::Relaxed);
    }
    let mut last = None;
    let mut end = None;
    loop {
        match job.rx.try_recv() {
            Ok(Msg::Key { local, motion, done, total }) => {
                let Some(w) = window_mut(&mut st.doc.project, job.target) else {
                    job.stop.store(true, Ordering::Relaxed);
                    st.status = tr!("Tracking interrupted: the window no longer exists.").into();
                    st.doc.touch();
                    return;
                };
                let key = Keyframe::new(local, motion, Curve::Linear);
                match &mut w.track {
                    Some(env) => env.insert(key),
                    None => w.track = Some(Envelope::from_keys([key])),
                }
                (job.done, job.total) = (done + 1, total);
                last = Some(local);
            }
            Ok(Msg::End(e)) => {
                end = Some(e);
                break;
            }
            Err(TryRecvError::Empty) => break,
            Err(TryRecvError::Disconnected) => {
                end = Some(TrackEnd::Stopped);
                break;
            }
        }
    }
    let event = edit::video_event(&st.doc.project, job.target.event).map(|e| (e.start, e.length));
    if let (Some(local), Some((start, _))) = (last, event) {
        st.doc.touch();
        st.set_cursor(start + local);
    }
    let Some(end) = end else {
        st.tracking.job = Some(job);
        ctx.request_repaint();
        return;
    };
    let mut frames = job.done.saturating_sub(1);
    let mut end = end;
    if let Some(from) = job.from {
        // The cursor comes back to where the window was placed.
        st.set_cursor(from);
        let lost = if let TrackEnd::Lost(t) = end { Some(t) } else { None };
        match job.first {
            None if !matches!(end, TrackEnd::Stopped) => {
                let request = TrackRequest { target: job.target, forward: false, single: false, both: true };
                start(st, request, Some(Way { started: job.started, frames, lost }), ctx);
                ctx.request_repaint();
                return;
            }
            Some(way) => {
                frames += way.frames;
                job.started = way.started;
                if let (Some(t), true) = (way.lost, matches!(end, TrackEnd::Done)) {
                    end = TrackEnd::Lost(t);
                }
            }
            None => {}
        }
    }
    st.doc.checkpoint(n_("Track window"));
    let rate = st.doc.project.settings.frame_rate;
    let secs = decimal(job.started.elapsed().as_secs_f64(), 1);
    st.status = match end {
        TrackEnd::Done if frames == 0 => tr!("Nothing to track in this direction: the cursor is at the edge of the clip.").into(),
        TrackEnd::Done if frames == 1 => tr!("Window tracked over one frame.").into(),
        TrackEnd::Done => trn!("Window tracked over {n} frame ({secs} s).", "Window tracked over {n} frames ({secs} s).", frames, secs = secs),
        TrackEnd::Stopped => trn!("Tracking stopped after {n} frame.", "Tracking stopped after {n} frames.", frames),
        TrackEnd::Lost(t) => tr!("Tracking lost at {time}: the object left the frame, got hidden or changed too much. Put the window back on it and track again.", time = rate.timecode(t)),
    };
}

/// `first`: the way already done, for the second one of a tracking both ways.
fn start(st: &mut State, r: TrackRequest, first: Option<Way>, ctx: &egui::Context) {
    if st.tracking.busy() {
        return;
    }
    let p = &st.doc.project;
    let rate = p.settings.frame_rate;
    let (Some(e), Some(window)) = (edit::video_event(p, r.target.event).cloned(), window_of(p, r.target).cloned()) else { return };
    let Some((start, last)) = event_frames(&e, rate) else { return };
    let from = st.cursor;
    let count = r.single.then_some(1);
    // Frames to track, starting point included (as in `track_window`).
    let f0 = rate.frame_at(from).clamp(start, last);
    let reach = count.map_or(i64::MAX / 4, |n| n as i64);
    let total = if r.forward { last.min(f0 + reach) - f0 + 1 } else { f0 - start.max(f0 - reach) + 1 };
    // Tracking already done beyond the starting point, in the tracking direction, is redone.
    let local0 = (rate.time_of_frame(f0) - e.start).max(Time::ZERO);
    if let Some(w) = window_mut(&mut st.doc.project, r.target) {
        let kept = keep_side(&w.track, local0, r.forward);
        if kept != w.track {
            w.track = kept;
            st.doc.touch();
        }
    }
    let (tx, rx) = channel();
    let stop = Arc::new(AtomicBool::new(false));
    // The size of the frame's subject is always read: whether the frame uses it is chosen after.
    let allow = if r.target.host == WindowHost::Frame { Allow { scale: true, rotation: false } } else { st.tracking.allow };
    let (rt, flag, ctx) = (st.rt.clone(), stop.clone(), ctx.clone());
    std::thread::spawn(move || {
        let end = track_window(&rt, &e, rate, &window, from, r.forward, count, allow, |local, motion, done, total| {
            let sent = tx.send(Msg::Key { local, motion, done, total }).is_ok();
            ctx.request_repaint();
            sent && !flag.load(Ordering::Relaxed)
        });
        let _ = tx.send(Msg::End(end));
        ctx.request_repaint();
    });
    st.tracking.job = Some(Job { target: r.target, stop, rx, done: 0, total: total as usize, started: Instant::now(), from: r.both.then_some(from), first });
    st.status = tr!("Tracking the window… (Esc stops)").into();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_subject_of_a_frame_is_tracked_over_the_whole_clip_in_one_step() {
        let mut st = State::new(rveg_engine::Document::new(rveg_engine::demo::build()));
        let e = st.doc.project.video_tracks[1].events[2].clone();
        let steps = st.doc.history.len();
        let at = e.start + e.length.scale(0.4);
        st.set_cursor(at);
        // Blurred bars or a subject: what the captures do, as the panel's buttons.
        crate::pancrop_ui::automate(&mut st, e.id, &[0.0, 0.0, 0.5, 0.5]);
        let ctx = egui::Context::default();
        let begun = Instant::now();
        poll(&mut st, &ctx);
        while st.tracking.busy() && begun.elapsed().as_secs() < 60 {
            std::thread::sleep(std::time::Duration::from_millis(2));
            poll(&mut st, &ctx);
        }
        let pc = edit::video_event(&st.doc.project, e.id).unwrap().pan_crop.clone().unwrap();
        let keys = pc.follow.unwrap().window.track.expect("tracked").keys().to_vec();
        let rate = st.doc.project.settings.frame_rate;
        let (first, last) = event_frames(&e, rate).unwrap();
        assert_eq!(keys.len() as i64, last - first + 1);
        assert_eq!(st.cursor, at, "the cursor comes back");
        // The subject chosen, then its track: a step each.
        assert_eq!(st.doc.history.len(), steps + 2);
    }

    #[test]
    fn retracking_keeps_only_the_other_side_of_the_start() {
        let s = Time::from_seconds;
        let m = |x: f32| Motion { x, ..Motion::IDENTITY };
        let track = Some(Envelope::from_keys((0..5).map(|k| Keyframe::new(s(k as f64), m(k as f32), Curve::Linear))));
        let fwd = keep_side(&track, s(2.0), true).unwrap();
        assert_eq!(fwd.keys().iter().map(|k| k.value.x).collect::<Vec<_>>(), [0.0, 1.0, 2.0]);
        let back = keep_side(&track, s(2.5), false).unwrap();
        assert_eq!(back.keys().iter().map(|k| k.value.x).collect::<Vec<_>>(), [3.0, 4.0]);
        assert!(keep_side(&track, s(-1.0), true).is_none());
        assert!(keep_side(&None, s(1.0), true).is_none());
    }
}
