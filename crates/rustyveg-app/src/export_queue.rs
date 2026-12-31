//! The exports asked for, made one after another on a thread of their own, each from a copy of the
//! project as it was: one can go on editing, and prepare the next ones.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use rveg_core::i18n::{decimal, n_, tr};
use rveg_core::{Time, tr, trn};
use rveg_engine::export::{self, Progress, Report, Stage};
use rveg_engine::order::{Order, What};
use rveg_engine::{Project, Runtime};

use crate::gpu;

pub enum State {
    Waiting,
    /// With what renders ("GPU" or "CPU").
    Running(JoinHandle<Result<Report, String>>, &'static str),
    Done(Result<Report, String>),
}

pub struct Job {
    pub id: u64,
    pub path: PathBuf,
    pub order: Order,
    project: Arc<Project>,
    rt: Arc<Runtime>,
    range: Option<(Time, Time)>,
    pub progress: Arc<Progress>,
    pub state: State,
}

impl Job {
    /// What it is doing, and for how long still.
    pub fn text(&self) -> String {
        if !matches!(self.state, State::Running(..)) {
            return tr!("waiting").into();
        }
        let p = &self.progress;
        let (done, total) = (p.done.load(Ordering::Relaxed), p.total.load(Ordering::Relaxed));
        let what = match (p.stage(), self.order.what) {
            (Stage::Sound, What::Sound(_)) | (Stage::Sound, _) => tr!("Mixing audio…").to_owned(),
            (Stage::Frames, _) => trn!("{done} / {total} frame", "{done} / {total} frames", total, done = done, total = total),
            (Stage::After, What::Gif) => tr!("Making the GIF…").to_owned(),
            (Stage::After, _) => tr!("Making it fit…").to_owned(),
        };
        p.left().map_or(what.clone(), |s| tr!("{what} — about {time} left", what = what, time = duration(s)))
    }

    pub fn is_done(&self) -> bool {
        matches!(self.state, State::Done(_))
    }
}

/// "42 s", "3 min 05 s".
pub fn duration(seconds: f64) -> String {
    let s = seconds.max(0.0).round() as u64;
    if s < 60 { tr!("{n} s", n = s) } else { tr!("{m} min {s} s", m = s / 60, s = format!("{:02}", s % 60)) }
}

#[derive(Default)]
pub struct Queue {
    pub jobs: Vec<Job>,
    last: u64,
    /// The editor's GPU: the frames go through it when it is chosen.
    pub gpu: gpu::Shared,
}

impl Queue {
    pub fn new(gpu: gpu::Shared) -> Queue {
        Queue { gpu, ..Queue::default() }
    }

    /// How many are not finished.
    pub fn left(&self) -> usize {
        self.jobs.iter().filter(|j| !j.is_done()).count()
    }

    /// As they are shown: the one being made, those that follow, then the finished ones from the last.
    pub fn in_view(&self) -> Vec<&Job> {
        let mut all: Vec<&Job> = self.jobs.iter().collect();
        all.sort_by_key(|j| match j.state {
            State::Running(..) => (0, 0),
            State::Waiting => (1, j.id),
            State::Done(_) => (2, u64::MAX - j.id),
        });
        all
    }

    /// The one being made.
    pub fn current(&self) -> Option<&Job> {
        self.jobs.iter().find(|j| matches!(j.state, State::Running(..)))
    }

    /// Adds an export, and starts it if none is running. Returns where it will be: beside `path` if
    /// another one is to be written there, or if a file is there that is to be kept.
    pub fn add(&mut self, path: PathBuf, keep: bool, order: Order, project: Arc<Project>, rt: Arc<Runtime>, range: Option<(Time, Time)>) -> PathBuf {
        let path = free(&path, |p| (keep && p.exists()) || self.jobs.iter().any(|j| !j.is_done() && same(&j.path, p)));
        // Finished and to the same place: the file is about to be another one.
        self.jobs.retain(|j| !(j.is_done() && same(&j.path, &path)));
        self.last += 1;
        self.jobs.push(Job { id: self.last, path: path.clone(), order, project, rt, range, progress: Arc::default(), state: State::Waiting });
        self.next();
        path
    }

    /// Starts the next one, if none is running.
    fn next(&mut self) {
        if self.current().is_some() {
            return;
        }
        let gpu = self.gpu.clone();
        let Some(job) = self.jobs.iter_mut().find(|j| matches!(j.state, State::Waiting)) else { return };
        let engine = if gpu.get().is_some() || gpu.opening() { n_("GPU") } else { n_("CPU") };
        let (path, order, project, rt, range, progress) = (job.path.clone(), job.order, job.project.clone(), job.rt.clone(), job.range, job.progress.clone());
        let work = move || {
            // Right after the editor opens: waiting for the card is shorter than doing without it.
            while gpu.opening() && !matches!(order.what, What::Sound(_)) && !progress.cancel.load(Ordering::Relaxed) {
                std::thread::sleep(Duration::from_millis(20));
            }
            export::export_with(&project, &rt, &path, &order, range, &progress, &|plan, coding| gpu.render_coded(plan, coding))
        };
        job.state = match std::thread::Builder::new().name("export".into()).spawn(work) {
            Ok(handle) => State::Running(handle, engine),
            Err(e) => State::Done(Err(e.to_string())),
        };
    }

    /// Takes in the one that is finished and starts the next. Returns what to say about it.
    pub fn poll(&mut self) -> Option<String> {
        let job = self.jobs.iter_mut().find(|j| matches!(&j.state, State::Running(handle, ..) if handle.is_finished()))?;
        let State::Running(handle, engine) = std::mem::replace(&mut job.state, State::Waiting) else { return None };
        let result = handle.join().unwrap_or_else(|_| Err(tr!("the render crashed").into()));
        let but = result.as_ref().ok().and_then(|r| r.but()).map_or_else(String::new, |b| format!(" · {b}"));
        let said = match &result {
            Ok(r) => tr!("Export finished in {secs} s ({engine}) → {path}", secs = decimal(r.seconds, 1), engine = tr(engine), path = r.path.display()) + &but,
            Err(e) => tr!("Export: {error}", error = e),
        };
        let canceled = job.progress.cancel.load(Ordering::Relaxed);
        let id = job.id;
        job.state = State::Done(result);
        if canceled {
            self.jobs.retain(|j| j.id != id);
        }
        self.next();
        Some(said)
    }

    /// Stops the one that is running, takes away one that is waiting or finished.
    pub fn remove(&mut self, id: u64) {
        self.jobs.retain(|j| {
            if j.id == id && matches!(j.state, State::Running(..)) {
                j.progress.cancel.store(true, Ordering::Relaxed);
                return true;
            }
            j.id != id
        });
    }

    /// Gives all of them up, before the editor closes, and waits for the files begun to be deleted.
    pub fn stop(&mut self) {
        self.jobs.retain(|j| matches!(j.state, State::Running(..)));
        for job in &mut self.jobs {
            job.progress.cancel.store(true, Ordering::Relaxed);
            if let State::Running(handle, ..) = std::mem::replace(&mut job.state, State::Waiting) {
                let limit = Instant::now() + Duration::from_secs(5);
                while !handle.is_finished() && Instant::now() < limit {
                    std::thread::sleep(Duration::from_millis(10));
                }
            }
        }
        self.jobs.clear();
    }
}

/// Whether both are the same file: Windows makes nothing of capitals.
fn same(a: &Path, b: &Path) -> bool {
    a.to_string_lossy().to_lowercase() == b.to_string_lossy().to_lowercase()
}

/// `path`, or the first of "name (2)", "name (3)"… that is not `taken`.
fn free(path: &Path, taken: impl Fn(&Path) -> bool) -> PathBuf {
    let stem = path.file_stem().unwrap_or_default().to_string_lossy().into_owned();
    let extension = path.extension().map_or_else(String::new, |e| format!(".{}", e.to_string_lossy()));
    std::iter::once(path.to_path_buf()).chain((2..).map(|n| path.with_file_name(format!("{stem} ({n}){extension}")))).find(|p| !taken(p)).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use rveg_engine::order::SoundCodec;

    use super::*;

    #[test]
    fn exports_are_made_one_after_another() {
        if rveg_media::tools().is_none() {
            return eprintln!("FFmpeg missing: test skipped");
        }
        let dir = std::env::temp_dir().join(format!("rustyveg-queue-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let project = Arc::new(rveg_engine::demo::build());
        let rt = Arc::new(Runtime::for_project(&project));
        let mut q = Queue::default();
        let order = Order { what: What::Sound(SoundCodec::Wav), ..Order::default() };
        let range = Some((Time::ZERO, Time::from_seconds(1.0)));
        let out = dir.join("a.wav");
        let paths: Vec<PathBuf> = (0..4).map(|_| q.add(out.clone(), false, order, project.clone(), rt.clone(), range)).collect();
        assert_eq!(paths, ["a.wav", "a (2).wav", "a (3).wav", "a (4).wav"].map(|n| dir.join(n)), "none replaces another");
        assert_eq!(q.left(), 4);
        // One that waits is taken away.
        q.remove(q.jobs[2].id);
        let mut said = Vec::new();
        let limit = Instant::now() + Duration::from_secs(30);
        while q.left() > 0 && Instant::now() < limit {
            assert!(q.jobs.iter().filter(|j| matches!(j.state, State::Running(..))).count() <= 1);
            assert!(q.current().is_none_or(|c| q.in_view()[0].id == c.id));
            said.extend(q.poll());
            std::thread::sleep(Duration::from_millis(2));
        }
        assert_eq!((q.left(), said.len(), q.jobs.len()), (0, 3, 3), "{said:?}");
        assert_eq!(q.in_view().iter().map(|j| j.id).collect::<Vec<_>>(), [4, 2, 1]);
        for (path, there) in paths.iter().zip([true, true, false, true]) {
            assert_eq!(path.exists(), there, "{}", path.display());
        }
        // Again to the same place: the former result leaves the list.
        assert_eq!(q.add(out.clone(), false, order, project.clone(), rt.clone(), range), out);
        assert_eq!(q.jobs.len(), 3);
        assert_eq!(q.add(out.clone(), true, order, project, rt, range), paths[2], "the files that are there stay");
        q.stop();
        assert_eq!((q.jobs.len(), out.exists()), (0, true), "the former file stays, or the new one");
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn two_markers_of_the_same_name_make_two_files() {
        let there = [PathBuf::from("Night - ACE.mp4"), PathBuf::from("Night - Ace (2).mp4")];
        assert_eq!(free(Path::new("Night - Ace.mp4"), |p| there.iter().any(|t| same(t, p))), PathBuf::from("Night - Ace (3).mp4"));
    }

    #[test]
    fn a_time_left_is_easy_to_read() {
        assert_eq!((duration(41.6), duration(185.0), duration(-1.0)), ("42 s".into(), "3 min 05 s".into(), "0 s".into()));
    }
}
