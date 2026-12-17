//! Suivi de mouvement des fenêtres de correction (panneau Couleur).
//!
//! Le calcul tourne sur un fil à part (`rveg_engine::track_window`). Chaque image suivie entre
//! dans le projet dès qu'elle arrive, et le curseur l'accompagne : on voit la fenêtre suivre
//! l'objet dans l'aperçu. Tout le suivi forme une seule étape d'historique.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, TryRecvError, channel};
use std::time::Instant;

use eframe::egui;
use rveg_core::{Curve, Envelope, Keyframe, Time};
use rveg_engine::{Id, Project, TrackEnd, edit, event_frames, track_window};
use rveg_video::secondary::Window;
use rveg_video::tracking::{Allow, Motion};

use crate::app::State;

/// Une fenêtre de l'étalonnage d'un clip : (clip, couche, fenêtre).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TrackTarget {
    pub event: Id,
    pub layer: usize,
    pub window: usize,
}

/// Suivi demandé depuis le panneau, lancé à la fin de l'image.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TrackRequest {
    pub target: TrackTarget,
    pub forward: bool,
    /// Une seule image (sinon jusqu'au bord du clip).
    pub single: bool,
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
}

/// État du suivi : ce qu'il suit (taille, rotation), les demandes et le calcul en cours.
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

    /// Avancement du suivi de cette fenêtre : (images suivies, à suivre), sans l'image de
    /// départ.
    pub fn progress(&self, target: TrackTarget) -> Option<(usize, usize)> {
        self.job.as_ref().filter(|j| j.target == target).map(|j| (j.done.saturating_sub(1), j.total.saturating_sub(1)))
    }

    pub fn stop(&self) {
        if let Some(j) = &self.job {
            j.stop.store(true, Ordering::Relaxed);
        }
    }
}

/// Arrête le suivi en cours sur-le-champ : les images déjà suivies forment son étape
/// d'historique (un Ctrl+Z pendant un suivi l'annule donc en entier). Renvoie `None` sans
/// suivi en cours, sinon si cette étape a été enregistrée.
pub fn cancel(st: &mut State) -> Option<bool> {
    let job = st.tracking.job.take()?;
    job.stop.store(true, Ordering::Relaxed);
    Some(st.doc.checkpoint("Suivre une fenêtre"))
}

fn window_of(p: &Project, t: TrackTarget) -> Option<&Window> {
    edit::video_event(p, t.event)?.grade.as_ref()?.layers.get(t.layer)?.windows.get(t.window)
}

fn window_mut(p: &mut Project, t: TrackTarget) -> Option<&mut Window> {
    edit::video_event_mut(p, t.event)?.grade.as_mut()?.layers.get_mut(t.layer)?.windows.get_mut(t.window)
}

/// Garde les clés du suivi d'un seul côté de `at` (compris) : on refait le suivi de l'autre côté.
fn keep_side(track: &Option<Envelope<Motion>>, at: Time, before: bool) -> Option<Envelope<Motion>> {
    let keys: Vec<Keyframe<Motion>> = track.as_ref()?.keys().iter().filter(|k| if before { k.time <= at } else { k.time >= at }).cloned().collect();
    (!keys.is_empty()).then(|| Envelope::from_keys(keys))
}

/// Lance les suivis demandés et range les images suivies. Appelé à la fin de chaque image de
/// l'interface.
pub fn poll(st: &mut State, ctx: &egui::Context) {
    for r in std::mem::take(&mut st.tracking.requests) {
        start(st, r, ctx);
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
                    st.status = "Suivi interrompu : la fenêtre n'existe plus.".into();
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
    st.doc.checkpoint("Suivre une fenêtre");
    let frames = job.done.saturating_sub(1);
    let rate = st.doc.project.settings.frame_rate;
    let secs = format!("{:.1}", job.started.elapsed().as_secs_f64()).replace('.', ",");
    st.status = match end {
        TrackEnd::Done if frames == 0 => "Rien à suivre de ce côté : le curseur est au bord du clip.".into(),
        TrackEnd::Done if frames == 1 => "Fenêtre suivie d'une image.".into(),
        TrackEnd::Done => format!("Fenêtre suivie sur {frames} images ({secs} s)."),
        TrackEnd::Stopped => format!("Suivi arrêté après {frames} images."),
        TrackEnd::Lost(t) => format!("Suivi perdu à {} : l'objet est sorti, caché ou trop changé. Replacez la fenêtre sur lui et relancez.", rate.timecode(t)),
    };
}

fn start(st: &mut State, r: TrackRequest, ctx: &egui::Context) {
    if st.tracking.busy() {
        return;
    }
    let p = &st.doc.project;
    let rate = p.settings.frame_rate;
    let (Some(e), Some(window)) = (edit::video_event(p, r.target.event).cloned(), window_of(p, r.target).cloned()) else { return };
    let Some((first, last)) = event_frames(&e, rate) else { return };
    let from = st.cursor;
    let count = r.single.then_some(1);
    // Images à suivre, point de départ compris (comme `track_window`).
    let f0 = rate.frame_at(from).clamp(first, last);
    let reach = count.map_or(i64::MAX / 4, |n| n as i64);
    let total = if r.forward { last.min(f0 + reach) - f0 + 1 } else { f0 - first.max(f0 - reach) + 1 };
    // Le suivi déjà fait au-delà du point de départ, dans le sens du suivi, est refait.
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
    let (rt, allow, flag, ctx) = (st.rt.clone(), st.tracking.allow, stop.clone(), ctx.clone());
    std::thread::spawn(move || {
        let end = track_window(&rt, &e, rate, &window, from, r.forward, count, allow, |local, motion, done, total| {
            let sent = tx.send(Msg::Key { local, motion, done, total }).is_ok();
            ctx.request_repaint();
            sent && !flag.load(Ordering::Relaxed)
        });
        let _ = tx.send(Msg::End(end));
        ctx.request_repaint();
    });
    st.tracking.job = Some(Job { target: r.target, stop, rx, done: 0, total: total as usize, started: Instant::now() });
    st.status = "Suivi de la fenêtre… (Échap arrête)".into();
}

#[cfg(test)]
mod tests {
    use super::*;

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
