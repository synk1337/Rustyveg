//! The crosses that go with whole objects ([`rveg_engine::object`]): their way is kept up to date with the
//! outlines the AI engine finds ([`crate::cutouts`]).
//!
//! Each time there are more outlines, or other ones, the pictures that are new are looked at on separate
//! threads, and the way of the object enters the project: as a note, which belongs to the step of the
//! gesture that asked for the outlines.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, TryRecvError, channel};
use std::time::{Duration, Instant};

use eframe::egui;
use rveg_core::window::Object;
use rveg_engine::object::{Measured, Path, path};
use rveg_engine::{Id, Project};

use crate::app::State;
use crate::{cutout_work, cutouts};

/// The ways of the objects that are followed.
#[derive(Default)]
pub struct Followed {
    /// What was measured of them, by their numbers.
    known: HashMap<Id, Measured>,
    /// Their outlines changed.
    changed: HashSet<Id>,
    /// Their ways were found from these pictures to those: not looked for again, whatever came of it.
    found: HashMap<Id, (i64, i64)>,
    job: Option<Job>,
    /// The state of the project when nothing was missing.
    looked: u64,
}

struct Job {
    object: Object,
    rx: Receiver<(Measured, Path)>,
    stop: Arc<AtomicBool>,
    done: Arc<AtomicUsize>,
    total: usize,
    started: Instant,
}

impl Drop for Job {
    /// Nobody waits for it any more.
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

impl Followed {
    /// The outlines of an object are not what they were.
    pub fn changed(&mut self, object: Object) {
        self.changed.insert(object.cutout);
    }

    pub fn busy(&self) -> bool {
        self.job.is_some()
    }

    /// The object whose way is found, and how much of it is done; nothing when that is quick.
    pub fn progress(&self) -> Option<(Object, f32)> {
        let j = self.job.as_ref().filter(|j| j.started.elapsed() > Duration::from_secs(1))?;
        Some((j.object, j.done.load(Ordering::Relaxed) as f32 / j.total.max(1) as f32))
    }

    /// What is being looked at is given up: the project is about to be another.
    pub fn cancel(&mut self) {
        self.changed.clear();
        self.found.clear();
        self.job = None;
    }

    /// An object whose way is not that of its outlines, in a media whose pictures are at hand.
    fn behind(&self, p: &Project, at_hand: impl Fn(Id) -> bool) -> Option<Object> {
        p.media.iter().filter(|m| !m.crosses.is_empty() && at_hand(m.id)).find_map(|m| {
            let is_behind = |cutout: &Id| {
                let c = m.cutouts.iter().find(|c| c.id == *cutout)?;
                let span = (c.first, c.last());
                let apart = self.found.get(cutout) != Some(&span) && m.crosses.iter().any(|x| x.cutout == Some(c.id) && (x.first, x.last()) != span);
                (apart || self.changed.contains(cutout)).then_some(Object { media: m.id, cutout: *cutout })
            };
            m.crosses.iter().filter_map(|x| x.cutout).find_map(|c| is_behind(&c))
        })
    }
}

/// Takes in what was found, and looks for what is missing. Called at the end of each frame of the interface.
pub fn poll(st: &mut State, ctx: &egui::Context) {
    if let Some(job) = st.crosses.objects.job.take() {
        match job.rx.try_recv() {
            Ok((known, way)) => {
                st.crosses.objects.known.insert(job.object.cutout, known);
                enter(st, job.object, &way);
            }
            Err(TryRecvError::Empty) => {
                st.crosses.objects.job = Some(job);
                ctx.request_repaint_after(Duration::from_millis(100));
                return;
            }
            // It could not be done.
            Err(TryRecvError::Disconnected) => {}
        }
    }
    let now = st.doc.revision();
    let f = &st.crosses.objects;
    if (f.looked == now && f.changed.is_empty()) || st.doc.is_live() {
        return;
    }
    if let Some(object) = f.behind(&st.doc.project, |m| cutouts::has_objects(st, m)) {
        start(st, object, ctx);
    } else {
        (st.crosses.objects.looked, st.crosses.objects.changed) = (now, HashSet::new());
    }
}

fn start(st: &mut State, object: Object, ctx: &egui::Context) {
    let Some(c) = cutouts::cutout_of(&st.doc.project, object).cloned() else { return };
    let src = st.rt.video(object.media);
    let f = &mut st.crosses.objects;
    f.changed.remove(&object.cutout);
    f.found.insert(object.cutout, (c.first, c.last()));
    let mut known = f.known.remove(&object.cutout).unwrap_or_default();
    let (tx, rx) = channel();
    let (stop, done, total) = (Arc::new(AtomicBool::new(false)), Arc::new(AtomicUsize::new(0)), known.left(&c));
    f.job = Some(Job { object, rx, stop: stop.clone(), done: done.clone(), total, started: Instant::now() });
    let ctx = ctx.clone();
    std::thread::spawn(move || {
        known.complete(src.as_ref(), &c, &|n| {
            done.store(n, Ordering::Relaxed);
            !stop.load(Ordering::Relaxed)
        });
        if !stop.load(Ordering::Relaxed) {
            let way = path(&c, &known, cutout_work::aspect(src.as_ref()), src.frame_rate().fps());
            let _ = tx.send((known, way));
        }
        drop(tx);
        ctx.request_repaint();
    });
}

/// The crosses of an object go along `way`.
fn enter(st: &mut State, object: Object, way: &Path) {
    let crosses = |p: &Project| p.media_item(object.media).map_or(Vec::new(), |m| m.crosses.iter().filter(|c| c.cutout == Some(object.cutout)).cloned().collect());
    let (was, mut now) = (crosses(&st.doc.project), crosses(&st.doc.project));
    now.iter_mut().for_each(|c| c.goes_along(way));
    if was == now {
        return;
    }
    st.doc.note(|p| {
        let Some(m) = p.media.iter_mut().find(|m| m.id == object.media) else { return };
        m.crosses.iter_mut().filter(|c| c.cutout == Some(object.cutout)).for_each(|c| c.goes_along(way));
    });
}
