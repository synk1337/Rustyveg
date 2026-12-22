//! Stabilization of a clip (Properties panel). The analysis of the camera's motion runs on a
//! separate thread (`rveg_engine::analyze_camera`), its progress in the panel; then the
//! settings change the picture right away, without analyzing again.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, TryRecvError, channel};
use std::time::Instant;

use eframe::egui::{self};
use rveg_core::i18n::{decimal, n_};
use rveg_core::{tr, trn};
use rveg_engine::{Id, VideoEvent, analyze_camera, edit};
use rveg_video::stabilize::{Stabilize, StabilizeMode};

use crate::app::State;
use crate::{icons, theme};

enum Msg {
    Progress(usize, usize),
    End(Option<Stabilize>),
}

struct Job {
    event: Id,
    stop: Arc<AtomicBool>,
    rx: Receiver<Msg>,
    done: usize,
    total: usize,
    started: Instant,
}

/// The analysis asked from the panel (started at the end of the frame) or in progress.
#[derive(Default)]
pub struct Stabilizing {
    pub request: Option<Id>,
    job: Option<Job>,
}

impl Stabilizing {
    pub fn busy(&self) -> bool {
        self.job.is_some() || self.request.is_some()
    }

    /// Progress of the analysis of this clip: (frames analyzed, to analyze).
    pub fn progress(&self, event: Id) -> Option<(usize, usize)> {
        match (&self.job, self.request) {
            (Some(j), _) if j.event == event => Some((j.done, j.total)),
            (_, Some(r)) if r == event => Some((0, 0)),
            _ => None,
        }
    }

    pub fn stop(&self) {
        if let Some(j) = &self.job {
            j.stop.store(true, Ordering::Relaxed);
        }
    }
}

/// Starts the requested analysis and stores its result. Called at the end of each frame of the
/// interface.
pub fn poll(st: &mut State, ctx: &egui::Context) {
    if let Some(id) = st.stabilizing.request.take() {
        start(st, id, ctx);
    }
    let Some(mut job) = st.stabilizing.job.take() else { return };
    if ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
        job.stop.store(true, Ordering::Relaxed);
    }
    let mut end = None;
    loop {
        match job.rx.try_recv() {
            Ok(Msg::Progress(done, total)) => (job.done, job.total) = (done, total),
            Ok(Msg::End(result)) => {
                end = Some(result);
                break;
            }
            Err(TryRecvError::Empty) => break,
            Err(TryRecvError::Disconnected) => {
                end = Some(None);
                break;
            }
        }
    }
    let Some(result) = end else {
        st.stabilizing.job = Some(job);
        ctx.request_repaint();
        return;
    };
    let Some(s) = result else {
        st.status = tr!("Stabilization stopped: the clip is unchanged.").into();
        return;
    };
    let (frames, zoom, shaky) = (s.path.len(), decimal(s.zoom() as f64 * 100.0, 0), s.too_shaky());
    let secs = decimal(job.started.elapsed().as_secs_f64(), 1);
    let mut found = false;
    st.doc.edit(n_("Stabilize"), |p| {
        if let Some(e) = edit::video_event_mut(p, job.event) {
            e.stabilize = Some(s);
            found = true;
        }
    });
    st.status = if !found {
        tr!("Stabilization interrupted: the clip no longer exists.").into()
    } else if shaky {
        trn!("Clip stabilized ({n} frame analyzed in {secs} s), but too shaky to hide the edges at all times.", "Clip stabilized ({n} frames analyzed in {secs} s), but too shaky to hide the edges at all times.", frames, secs = secs)
    } else {
        trn!("Clip stabilized: {n} frame analyzed in {secs} s, zoom {zoom} %.", "Clip stabilized: {n} frames analyzed in {secs} s, zoom {zoom} %.", frames, secs = secs, zoom = zoom)
    };
}

fn start(st: &mut State, id: Id, ctx: &egui::Context) {
    if st.stabilizing.job.is_some() {
        return;
    }
    let Some(e) = edit::video_event(&st.doc.project, id).cloned() else { return };
    let rate = st.doc.project.settings.frame_rate;
    let (tx, rx) = channel();
    let stop = Arc::new(AtomicBool::new(false));
    let (rt, flag, ctx) = (st.rt.clone(), stop.clone(), ctx.clone());
    std::thread::spawn(move || {
        let result = analyze_camera(&rt, &e, rate, |done, total| {
            let sent = tx.send(Msg::Progress(done, total)).is_ok();
            ctx.request_repaint();
            sent && !flag.load(Ordering::Relaxed)
        });
        let _ = tx.send(Msg::End(result));
        ctx.request_repaint();
    });
    st.stabilizing.job = Some(Job { event: id, stop, rx, done: 0, total: 0, started: Instant::now() });
    st.status = tr!("Analyzing the camera's motion… (Esc stops)").into();
}

/// The Stabilization section of a clip's properties. Returns the history step of a change.
pub fn section(ui: &mut egui::Ui, job: &mut Stabilizing, e: &mut VideoEvent) -> Option<&'static str> {
    let note = |ui: &mut egui::Ui, text: &str| drop(ui.label(theme::note(text)));
    if let Some((done, total)) = job.progress(e.id) {
        ui.horizontal(|ui| {
            let frac = if total > 0 { done as f32 / total as f32 } else { 0.0 };
            ui.add(egui::ProgressBar::new(frac).desired_width((ui.available_width() - 90.0).max(60.0)).text(trn!("Analysis: {done} / {n} frame", "Analysis: {done} / {n} frames", total, done = done)));
            if ui.button(icons::with(icons::STOP, tr!("Stop"))).on_hover_text(tr!("Stop the analysis (Esc): the clip stays as it was")).clicked() {
                job.stop();
            }
        });
        return None;
    }
    let Some(s) = e.stabilize.as_mut().filter(|s| s.analyzed()) else {
        note(ui, tr!("Steadies a shaky camera: the clip is analyzed once, then its motion is smoothed, with a slight zoom that hides the edges."));
        if ui.add_enabled(!job.busy(), egui::Button::new(tr!("Stabilize"))).on_hover_text(tr!("Analyze the camera's motion over the clip (Esc stops)")).clicked() {
            job.request = Some(e.id);
        }
        return None;
    };
    let before = s.clone();
    let mut again = false;
    let mut remove = false;
    ui.horizontal_wrapped(|ui| {
        ui.checkbox(&mut s.enabled, tr!("Stabilize")).on_hover_text(tr!("Compare with the shaky clip"));
        let modes = StabilizeMode::ALL.map(|mode| {
            let tip = match mode {
                StabilizeMode::Smooth => tr!("The shakes go, the intended moves (pans, travelling) stay, smoothed"),
                StabilizeMode::Tripod => tr!("The camera seems fixed on a tripod: for a shot that shouldn't move"),
            };
            (mode, mode.label(), tip)
        });
        theme::choice(ui, &mut s.mode, &modes);
    });
    ui.add_enabled_ui(s.enabled, |ui| {
        theme::grid(ui, "stabilization", |ui| {
            if s.mode == StabilizeMode::Smooth {
                theme::name(ui, tr!("Smoothing"));
                ui.add(egui::Slider::new(&mut s.smoothing, 0.1..=5.0).logarithmic(true).suffix(" s").max_decimals(1))
                    .on_hover_text(tr!("Over how long the camera's motion is smoothed: longer is steadier, shorter follows the moves more closely"));
                ui.end_row();
            }
            theme::name(ui, tr!("Also correct"));
            ui.horizontal(|ui| {
                ui.checkbox(&mut s.rotation, tr!("Rotation")).on_hover_text(tr!("The camera turning around the lens"));
                ui.checkbox(&mut s.scale, tr!("Zoom")).on_hover_text(tr!("The camera moving forward and back"));
            });
            ui.end_row();
            theme::name(ui, tr!("Edges"));
            ui.horizontal(|ui| {
                ui.checkbox(&mut s.crop, tr!("Hide the edges")).on_hover_text(tr!("Zooms in just enough that the frame stays full; otherwise the edges show, transparent"));
                if s.crop {
                    note(ui, &tr!("zoom {zoom} %", zoom = decimal(s.zoom() as f64 * 100.0, 0)));
                }
            });
            ui.end_row();
        });
        if s.too_shaky() {
            ui.label(theme::warning(tr!("Too shaky to hide the edges at all times: they show now and then. Shorten the smoothing, or stop correcting the rotation.")));
        }
    });
    ui.horizontal_wrapped(|ui| {
        note(ui, &trn!("{n} frame analyzed.", "{n} frames analyzed.", s.path.len()));
        again = ui.add_enabled(!job.busy(), egui::Button::new(tr!("Analyze again"))).on_hover_text(tr!("After a change of the clip's media or of its length")).clicked();
        remove = ui.button(tr!("Remove")).on_hover_text(tr!("The clip goes back to its shaky camera, and the analysis is forgotten")).clicked();
    });
    if (s.mode, s.smoothing, s.rotation, s.scale) != (before.mode, before.smoothing, before.rotation, before.scale) {
        s.refresh();
    }
    let changed = *s != before;
    if again {
        job.request = Some(e.id);
    }
    if remove {
        e.stabilize = None;
        return Some(n_("Remove stabilization"));
    }
    changed.then_some(n_("Stabilization"))
}
