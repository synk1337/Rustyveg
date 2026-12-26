//! Clips and media put in time by their sound ([`rveg_engine::same_moment`]): in the menu of the
//! clips, and a multicam timeline in that of the project's media.
//!
//! They are compared aside; the editor goes on meanwhile. How far it is is written at the bottom of
//! the window, where a click stops it.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::mpsc::{Receiver, TryRecvError, channel};
use std::time::Duration;

use eframe::egui::{self, CursorIcon};
use rveg_core::i18n::n_;
use rveg_core::{tr, trn};
use rveg_engine::cameras;
use rveg_engine::same_moment::{self, Clips, Moment, Recording};
use rveg_engine::{Id, Project, edit};

use crate::app::State;
use crate::theme;

/// What is done once they have been compared.
enum What {
    /// These clips are moved, on the timeline of this media (`None`: the only one).
    Clips(Clips, Option<Id>),
    /// These media go on a timeline of their own.
    Multicam(Vec<Id>, Vec<Recording>),
}

struct Job {
    what: What,
    said: Receiver<Option<Vec<Moment>>>,
    /// Found, but the timeline of the clips is not the one that is open.
    found: Option<Vec<Moment>>,
    share: Arc<AtomicU32>,
    stop: Arc<AtomicBool>,
}

impl Drop for Job {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

#[derive(Default)]
pub struct Aligning {
    /// Asked for; started as soon as their files are open.
    clips: Option<(Vec<Id>, Option<Id>)>,
    media: Option<Vec<Id>>,
    job: Option<Job>,
}

impl Aligning {
    pub fn busy(&self) -> bool {
        self.job.as_ref().is_some_and(|j| j.found.is_none()) || self.clips.is_some() || self.media.is_some()
    }
}

/// Aligns the clips `ids` by their sound; `first`: the one that stays where it is, otherwise the
/// longest.
pub fn align(st: &mut State, ids: &[Id], first: Option<Id>) {
    let mut whole: Vec<Id> = ids.iter().flat_map(|id| edit::with_group(&st.doc.project, *id)).collect();
    whole.sort_unstable();
    whole.dedup();
    st.aligning.clips = Some((whole, first));
}

/// Makes a timeline of these media, in time with each other.
pub fn multicam(st: &mut State, media: &[Id]) {
    st.aligning.media = Some(media.to_vec());
}

/// In the menu of clip `id`; `targets`: the clips it is about. `true`: done.
pub fn clip_menu(ui: &mut egui::Ui, st: &mut State, id: Id, targets: &[Id]) -> bool {
    if cameras::can_gather(&st.doc.project, &st.rt, targets) {
        let hint = tr!("They become a single clip, which shows one camera at a time: the preview shows them side by side, and a click cuts from one to another");
        if ui.button(tr!("Make a multicam clip")).on_hover_text(hint).clicked() {
            gather(st, targets);
            return true;
        }
    }
    let p = &st.doc.project;
    let media = |id: &Id| edit::video_event(p, *id).map(|e| e.media).or_else(|| edit::audio_event(p, *id).map(|e| e.media));
    let sounds = |id: &Id| media(id).filter(|m| st.rt.has_audio(*m));
    let first = targets.iter().find_map(sounds);
    if !targets.iter().filter_map(sounds).any(|m| Some(m) != first) {
        return false;
    }
    let button = egui::Button::new(tr!("Align by sound")).shortcut_text(crate::keys::key_of(crate::keys::Cmd::AlignSounds));
    let hint = tr!("Cameras and recorders of the same moment: their sounds are compared, and each clip goes where it belongs. This one stays in place");
    if ui.add(button).on_hover_text(hint).clicked() {
        align(st, targets, Some(id));
        return true;
    }
    false
}

/// At the bottom of the window; a click stops it.
pub fn progress(ui: &mut egui::Ui, st: &mut State) {
    let Some(j) = st.aligning.job.as_ref().filter(|j| j.found.is_none()) else { return };
    let share = f32::from_bits(j.share.load(Ordering::Relaxed));
    let chip = theme::progress_chip(ui, &tr!("Comparing the sounds: {percent}%", percent = format!("{:.0}", share * 100.0)), share);
    if chip.on_hover_text(tr!("Click to stop")).on_hover_cursor(CursorIcon::PointingHand).clicked() {
        st.aligning = Aligning::default();
        st.status = tr!("Stopped: nothing was moved").into();
    }
}

pub fn poll(st: &mut State, ctx: &egui::Context) {
    begin(st, ctx);
    let Some(mut job) = st.aligning.job.take() else { return };
    if job.found.is_none() {
        match job.said.try_recv() {
            Ok(Some(found)) => job.found = Some(found),
            Err(TryRecvError::Empty) => {
                ctx.request_repaint_after(Duration::from_millis(80));
                st.aligning.job = Some(job);
                return;
            }
            Ok(None) | Err(TryRecvError::Disconnected) => {
                st.status = tr!("The sounds could not be compared").into();
                return;
            }
        }
    }
    let there = match &job.what {
        What::Clips(_, timeline) => st.doc.project.open_timeline == *timeline || timeline.is_none(),
        What::Multicam(..) => true,
    };
    // Not in the middle of a gesture.
    if !there || ctx.input(|i| i.pointer.any_down()) {
        st.aligning.job = Some(job);
        return;
    }
    let found = job.found.take().unwrap_or_default();
    match &job.what {
        What::Clips(clips, _) => put(st, clips, &found),
        What::Multicam(media, recordings) => make(st, media, recordings, &found),
    }
}

/// Starts what is asked for.
fn begin(st: &mut State, ctx: &egui::Context) {
    if let Some((ids, first)) = st.aligning.clips.take() {
        let media = |id: &Id| edit::video_event(&st.doc.project, *id).map(|e| e.media).or_else(|| edit::audio_event(&st.doc.project, *id).map(|e| e.media));
        if ids.iter().filter_map(media).any(|m| st.rt.is_opening(m)) {
            st.aligning.clips = Some((ids, first));
            return;
        }
        let clips = Clips::of(&st.doc.project, &st.rt, &ids, first);
        if !clips.can() {
            st.status = if clips.other_speed.is_empty() {
                tr!("Select clips of several recordings, with their sound, to align them").into()
            } else {
                tr!("Only clips at their normal speed can be aligned").into()
            };
            return;
        }
        let (recordings, first) = (clips.recordings.clone(), clips.first);
        let timeline = st.doc.project.open_timeline;
        st.aligning.job = Some(start(ctx, What::Clips(clips, timeline), recordings, first));
    }
    if let Some(media) = st.aligning.media.take() {
        if media.iter().any(|m| st.rt.is_opening(*m)) {
            st.aligning.media = Some(media);
            return;
        }
        let recordings: Vec<Recording> = media.iter().filter_map(|m| Recording::of(&st.rt, *m)).collect();
        if recordings.len() < 2 {
            st.status = tr!("Select the videos and the sounds of the same moment").into();
            return;
        }
        // The clock of the recorder, if there is one: its sound is the one that is heard.
        let first = (0..recordings.len()).filter(|i| !st.rt.has_video(recordings[*i].media)).max_by_key(|i| st.rt.duration(recordings[*i].media));
        st.aligning.job = Some(start(ctx, What::Multicam(media, recordings.clone()), recordings, first));
    }
}

fn start(ctx: &egui::Context, what: What, recordings: Vec<Recording>, first: Option<usize>) -> Job {
    let (say, said) = channel();
    let (share, stop) = (Arc::new(AtomicU32::new(0)), Arc::new(AtomicBool::new(false)));
    let (ctx, far, stopped) = (ctx.clone(), share.clone(), stop.clone());
    std::thread::spawn(move || {
        let each = |x: f32| {
            far.store(x.to_bits(), Ordering::Relaxed);
            !stopped.load(Ordering::Relaxed)
        };
        let _ = say.send(same_moment::listen(&recordings, first, &each));
        ctx.request_repaint();
    });
    Job { what, said, found: None, share, stop }
}

fn name(p: &Project, media: Id) -> String {
    p.media_item(media).map_or_else(String::new, |m| m.name.clone())
}

/// The names of these, one after another; the first ones when they are many.
fn names(p: &Project, media: impl Iterator<Item = Id>) -> String {
    let mut all: Vec<Id> = Vec::new();
    for m in media {
        if !all.contains(&m) {
            all.push(m);
        }
    }
    let mut text = all.iter().take(3).map(|m| tr!("“{name}”", name = name(p, *m))).collect::<Vec<_>>().join(", ");
    if all.len() > 3 {
        text += "…";
    }
    text
}

fn put(st: &mut State, clips: &Clips, found: &[Moment]) {
    if found.is_empty() {
        st.status = tr!("These clips have no sound in common: nothing was moved").into();
        return;
    }
    let rt = st.rt.clone();
    let mut done = same_moment::Aligned::default();
    st.doc.edit(n_("Align by sound"), |p| done = clips.align(p, &rt, found));
    let p = &st.doc.project;
    let media = |ids: &[Id]| -> Vec<Id> { ids.iter().filter_map(|id| edit::audio_event(p, *id).map(|e| e.media).or_else(|| edit::video_event(p, *id).map(|e| e.media))).collect() };
    let mut said = vec![match (done.moved, done.together.len()) {
        (_, 0) => tr!("These clips are no longer there").to_owned(),
        (0, _) => tr!("These clips are already in time with each other").to_owned(),
        (n, _) => trn!("{n} clip aligned by its sound", "{n} clips aligned by their sound", n),
    }];
    if done.clocks > 0 {
        said.push(trn!("the clock of {n} recording set right", "the clocks of {n} recordings set right", done.clocks));
    }
    if !done.early.is_empty() {
        said.push(tr!("before the start of the timeline: {names}", names = names(p, media(&done.early).into_iter())));
    }
    if !done.alone.is_empty() {
        said.push(tr!("nothing in common, left in place: {names}", names = names(p, media(&done.alone).into_iter())));
    }
    if !clips.other_speed.is_empty() {
        said.push(tr!("at another speed, left in place: {names}", names = names(p, media(&clips.other_speed).into_iter())));
    }
    st.status = said.join(" · ");
}

/// A name for a timeline with several cameras.
fn free_name(p: &Project) -> String {
    let taken: Vec<&str> = p.timeline_names().into_iter().map(|t| t.1).collect();
    (1..).map(|n| tr!("Multicam {n}", n = n)).find(|n| !taken.contains(&n.as_str())).unwrap_or_default()
}

/// The clips `ids`, already in time with each other, become one clip with several cameras.
pub fn gather(st: &mut State, ids: &[Id]) {
    let rt = st.rt.clone();
    let mut made = None;
    st.doc.edit(n_("Multicam clip"), |p| {
        let name = free_name(p);
        made = cameras::gathered(p, &rt, ids, &name);
    });
    if let Some(made) = made {
        view(st, made.clips);
        st.status = tr!("“{name}”: click a camera in the preview, or press 1 to 9, to cut to it", name = name(&st.doc.project, made.timeline));
    }
}

/// The cameras of the clip made of `parts` are shown side by side, from its start if the cursor is not
/// on it.
fn view(st: &mut State, parts: Vec<Id>) {
    st.sync_runtime();
    let span = parts.iter().find_map(|id| edit::span(&st.doc.project, *id));
    if let Some((start, ..)) = span.filter(|s| st.cursor < s.0 || st.cursor >= s.1) {
        st.set_cursor(start);
    }
    st.selection = parts;
    st.selected_track = None;
    st.source.shown = false;
    st.cameras.on = true;
}

fn make(st: &mut State, media: &[Id], recordings: &[Recording], found: &[Moment]) {
    let rt = st.rt.clone();
    let (mut made, mut parts) = (None, Vec::new());
    st.doc.edit(n_("Multicam timeline"), |p| {
        let name = free_name(p);
        made = same_moment::multicam(p, &rt, media, recordings, found, &name);
        // One clip of it here, if there is something to choose from.
        let tracks = made.as_ref().and_then(|m| p.timeline(m.timeline)).filter(|_| !found.is_empty()).map(|t| t.video.iter().filter(|t| !t.events.is_empty()).map(|t| t.id).collect::<Vec<Id>>());
        if let (Some(m), Some(tracks)) = (&made, tracks.filter(|t| t.len() > 1)) {
            let first = cameras::opening(p, m.timeline, &tracks);
            parts = cameras::placed(p, m.timeline, first);
        }
    });
    let Some(made) = made else {
        st.status = tr!("Select the videos and the sounds of the same moment").into();
        return;
    };
    let here = !parts.is_empty();
    if here {
        view(st, parts);
    } else {
        crate::timelines_ui::open(st, made.timeline);
    }
    st.show_all = true;
    let p = &st.doc.project;
    let mut said = vec![match made.together.len() {
        n if here => trn!("“{name}”: {n} recording in time. Click a camera in the preview, or press 1 to 9, to cut to it", "“{name}”: {n} recordings in time. Click a camera in the preview, or press 1 to 9, to cut to it", n, name = name(p, made.timeline)),
        0 => tr!("“{name}” is open, but these recordings have no sound in common: they follow one another", name = name(p, made.timeline)),
        n => trn!("“{name}” is open: {n} recording in time", "“{name}” is open: {n} recordings in time with each other", n, name = name(p, made.timeline)),
    }];
    if made.clocks > 0 {
        said.push(trn!("the clock of {n} recording set right", "the clocks of {n} recordings set right", made.clocks));
    }
    if !made.together.is_empty() && !made.alone.is_empty() {
        said.push(tr!("nothing in common, at the end: {names}", names = names(p, made.alone.iter().copied())));
    }
    st.status = said.join(" · ");
}

#[cfg(test)]
mod tests {
    use super::*;
    use rveg_core::Time;
    use rveg_engine::pieces::{self, Piece};
    use rveg_engine::{Document, MediaSource, ProjectSettings};

    fn s(x: f64) -> Time {
        Time::from_seconds(x)
    }

    /// Three recordings on the timeline: the first two of the same sound, another one.
    fn state() -> (State, Vec<Id>, Vec<Id>) {
        let mut p = Project::new(ProjectSettings::default());
        let library = rveg_audio::sounds::library();
        let of = |id: &str| MediaSource::AudioGenerator { generator: library.iter().find(|x| x.id == id).expect("a sound").generator.clone() };
        let media: Vec<Id> = [("one", "sfx.heavy_rain"), ("two", "sfx.heavy_rain"), ("other", "sfx.vinyl_crackle")].map(|(name, id)| p.add_media(name, of(id))).to_vec();
        let mut st = State::new(Document::new(p));
        st.sync_runtime();
        let rt = st.rt.clone();
        let mut clips = Vec::new();
        st.doc.edit("Clips", |p| {
            clips = vec![
                pieces::place(p, &rt, &Piece::whole(media[0]), s(1.0), 0, 0)[0],
                pieces::place(p, &rt, &Piece::of(media[1], Some((s(0.5), s(8.0)))), s(20.0), 0, 1)[0],
                pieces::place(p, &rt, &Piece::whole(media[2]), s(30.0), 0, 1)[0],
            ];
        });
        (st, media, clips)
    }

    fn wait(st: &mut State) {
        let ctx = egui::Context::default();
        for _ in 0..2000 {
            poll(st, &ctx);
            if !st.aligning.busy() && st.aligning.job.is_none() {
                return;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        panic!("it never ends");
    }

    #[test]
    fn clips_go_where_they_were_heard() {
        let (mut st, _, clips) = state();
        let start = |st: &State, k: usize| edit::audio_event(&st.doc.project, clips[k]).map(|e| (e.start.seconds() - e.take_offset.seconds()) as f32).unwrap();
        align(&mut st, &clips, Some(clips[0]));
        assert!(st.aligning.busy());
        wait(&mut st);
        assert!((start(&st, 1) - 1.0).abs() < 0.001 && start(&st, 2) == 30.0, "{} {}", start(&st, 1), start(&st, 2));
        assert_eq!(st.status, "1 clip aligned by its sound · nothing in common, left in place: “other”");
        assert_eq!(st.doc.undo().as_deref(), Some("Align by sound"));
        assert_eq!(start(&st, 1), 19.5);
        // Nothing to compare; nothing found; stopped.
        align(&mut st, &clips[..1], None);
        wait(&mut st);
        assert_eq!((st.status.as_str(), st.doc.history.undo_label()), ("Select clips of several recordings, with their sound, to align them", Some("Clips")));
        align(&mut st, &clips[1..], None);
        wait(&mut st);
        assert_eq!((st.status.as_str(), st.doc.history.undo_label()), ("These clips have no sound in common: nothing was moved", Some("Clips")));
    }

    #[test]
    fn a_multicam_timeline_of_the_media() {
        let (mut st, media, _) = state();
        multicam(&mut st, &media);
        wait(&mut st);
        let p = &st.doc.project;
        assert_eq!(p.timeline_names().iter().map(|t| t.1).collect::<Vec<_>>(), ["Main timeline", "Multicam 1"]);
        assert_eq!(p.open_timeline, Some(p.timeline_names()[1].0));
        assert_eq!(p.audio_tracks.iter().map(|t| t.name.as_str()).collect::<Vec<_>>(), ["one", "two", "other"]);
        assert_eq!(st.status, "“Multicam 1” is open: 2 recordings in time with each other · nothing in common, at the end: “other”");
    }
}
