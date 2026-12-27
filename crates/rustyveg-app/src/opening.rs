//! Opening the files of the project in the background: the editor is there at once, whatever the
//! length of the recordings. What is under the cursor comes first; of each file, its picture
//! first, then its sounds.

use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, TryRecvError, channel};
use std::sync::Arc;

use eframe::egui;
use rveg_core::{Time, tr};
use rveg_engine::runtime::{Ahead, Unopened};
use rveg_engine::{Id, Project, Runtime};

use crate::app::State;

/// Files opened at the same time: each one runs FFmpeg, for each of its sounds.
const OPENERS: usize = 6;

/// Some files on their way.
pub struct Opening {
    arrivals: Receiver<(Id, Ahead)>,
    left: usize,
    total: usize,
}

impl Opening {
    fn start(ctx: &egui::Context, rt: &Runtime, files: Vec<Unopened>) -> Opening {
        let (tx, arrivals) = channel();
        let total = files.len();
        let (files, next) = (Arc::new(files), Arc::new(AtomicUsize::new(0)));
        for i in 0..total.min(OPENERS) {
            let (files, next, tx, ctx, rt) = (files.clone(), next.clone(), tx.clone(), ctx.clone(), rt.clone());
            let _ = std::thread::Builder::new().name(format!("opening-{i}")).spawn(move || {
                while let Some(file) = files.get(next.fetch_add(1, Ordering::Relaxed)) {
                    let send = |media| {
                        let sent = tx.send((file.id, media)).is_ok();
                        ctx.request_repaint();
                        sent
                    };
                    let media = rt.open_file(file, &mut |picture| {
                        send(picture);
                    });
                    // Nobody waits any more: another project.
                    if !send(media) {
                        return;
                    }
                }
            });
        }
        Opening { arrivals, left: total, total }
    }
}

/// How far each media is from the cursor on the timeline; those that are not there are missing.
fn distances(p: &Project, cursor: Time) -> HashMap<Id, i64> {
    let mut found: HashMap<Id, i64> = HashMap::new();
    let video = p.video_tracks.iter().flat_map(|t| &t.events).map(|e| (e.media, e.start, e.end()));
    let audio = p.audio_tracks.iter().flat_map(|t| &t.events).map(|e| (e.media, e.start, e.end()));
    for (media, start, end) in video.chain(audio) {
        let far = (start.0 - cursor.0).max(cursor.0 - end.0).max(0);
        found.entry(media).and_modify(|d| *d = far.min(*d)).or_insert(far);
    }
    found
}

impl State {
    /// The media follow the project: new ones are opened, those gone are forgotten. The files are
    /// opened in the background, unless there is no window to refresh (tests).
    pub(crate) fn sync_runtime(&mut self) {
        let Some(ctx) = self.window.clone() else { return self.sync_runtime_now() };
        if self.rt_revision == self.doc.revision() {
            return;
        }
        self.rt_revision = self.doc.revision();
        let mut rt = (*self.rt).clone();
        let (changed, mut files) = rt.sync_but_files(&self.doc.project);
        if !files.is_empty() {
            let far = distances(&self.doc.project, self.cursor);
            files.sort_by_key(|f| far.get(&f.id).copied().unwrap_or(i64::MAX));
            self.opening.push(Opening::start(&ctx, &rt, files));
        }
        if changed {
            self.rt = Arc::new(rt);
        }
    }

    /// The project was saved at `path`: the files it names from its folder are there from now on.
    pub(crate) fn settle_in(&mut self, path: &std::path::Path) {
        let folder = path.parent().map(std::path::Path::to_path_buf);
        if self.rt.base_dir != folder {
            let mut rt = (*self.rt).clone();
            rt.settle_in(folder);
            self.rt = Arc::new(rt);
            self.rt_revision = !self.doc.revision();
            self.sync_runtime();
        }
    }

    /// How the project writes the file `path` ([`rveg_engine::gather::as_written`]).
    pub(crate) fn as_written(&self, path: std::path::PathBuf) -> std::path::PathBuf {
        rveg_engine::gather::as_written(&self.doc.project, self.rt.base_dir.as_deref(), path)
    }

    /// The same, files included: when what follows needs them.
    pub(crate) fn sync_runtime_now(&mut self) {
        if self.rt_revision == self.doc.revision() {
            return;
        }
        self.rt_revision = self.doc.revision();
        let mut rt = (*self.rt).clone();
        if rt.sync(&self.doc.project) {
            self.rt = Arc::new(rt);
        }
    }

    /// Takes in the files opened since; `wait`: all of them.
    pub(crate) fn receive_media(&mut self, wait: bool) {
        if self.opening.is_empty() {
            return;
        }
        let mut rt = (*self.rt).clone();
        let mut changed = false;
        for o in &mut self.opening {
            while o.left > 0 {
                let arrival = if wait { o.arrivals.recv().map_err(|_| TryRecvError::Disconnected) } else { o.arrivals.try_recv() };
                match arrival {
                    Ok((id, media)) => {
                        o.left -= usize::from(!media.is_opening());
                        changed |= rt.arrive(id, media);
                    }
                    Err(TryRecvError::Empty) => break,
                    // One of them crashed: the others are there.
                    Err(TryRecvError::Disconnected) => o.left = 0,
                }
            }
        }
        self.opening.retain(|o| o.left > 0);
        if self.opening.is_empty() && rt.opening() > 0 {
            rt.give_up_opening();
            changed = true;
        }
        if changed {
            self.rt = Arc::new(rt);
            self.arrivals += 1;
        }
    }

    /// Files opened and files asked for, while some are missing.
    pub(crate) fn opening_progress(&self) -> Option<(usize, usize)> {
        let sum = |f: fn(&Opening) -> usize| self.opening.iter().map(f).sum::<usize>();
        (!self.opening.is_empty()).then(|| (sum(|o| o.total - o.left), sum(|o| o.total)))
    }

    /// Changes with everything that is seen of the project: an edit, or a media that arrives (which
    /// is nothing to save).
    pub(crate) fn content(&self) -> u64 {
        self.doc.revision() ^ self.arrivals.rotate_right(16)
    }

    /// Whether one of these media cannot be placed yet: its length and its sounds are not known.
    /// The status bar says so.
    pub(crate) fn not_ready(&mut self, media: impl IntoIterator<Item = Id>) -> bool {
        let media: Vec<Id> = media.into_iter().collect();
        if crate::timelines_ui::refused(self, media.iter().copied()) {
            return true;
        }
        let Some(id) = media.into_iter().find(|id| self.rt.is_opening(*id)) else { return false };
        let name = self.doc.project.media_item(id).map_or_else(String::new, |m| m.name.clone());
        self.status = tr!("“{name}” is still being opened: it can be placed in a moment", name = name);
        true
    }
}

#[cfg(test)]
mod tests {
    use rveg_engine::{Document, MediaSource, Project};

    use super::*;

    #[test]
    fn a_project_is_there_before_its_files() {
        let dir = std::env::temp_dir().join(format!("rustyveg-opening-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut p = Project::default();
        let ids: Vec<Id> = (0..9)
            .map(|i| {
                let path = dir.join(format!("{i}.wav"));
                if i != 4 {
                    std::fs::write(&path, rveg_audio::wav::encode_wav16(&rveg_audio::fx::sine(48_000, 330.0, 0.4, 4800), 48_000)).unwrap();
                }
                p.add_media(&format!("{i}"), MediaSource::File { path })
            })
            .collect();
        let mut st = State::open(Document::new(p), Some(egui::Context::default()));
        let before = st.content();
        assert_eq!((st.opening_progress(), st.rt.opening()), (Some((0, 9)), 9));
        assert!(st.not_ready([ids[2]]) && st.status.contains("“2”"));
        st.receive_media(true);
        assert_eq!((st.opening_progress(), st.rt.opening()), (None, 0));
        assert!(ids.iter().enumerate().all(|(i, id)| st.rt.has_audio(*id) == (i != 4) && st.rt.is_offline(*id) == (i == 4)));
        assert!(st.content() != before && !st.doc.is_dirty(), "drawn again, nothing to save");
        assert!(!st.not_ready(ids));
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn what_is_under_the_cursor_comes_first() {
        let p = rveg_engine::demo::build();
        let e = &p.video_tracks[0].events[1];
        let far = distances(&p, e.start + Time(1));
        assert_eq!(far[&e.media], 0);
        assert!(far.values().any(|d| *d > 0));
    }
}
