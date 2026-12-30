//! "Separate its sound", in the menu of the clips: the voice, the music and the sound effects of a video, or the
//! voice and the instruments of a song, each on its own track ([`rveg_engine::apart`]).
//!
//! The AI engine takes the sound apart aside ([`rveg_ai::separate`]); the editor goes on meanwhile. How far it is is
//! written at the bottom of the window, where a click stops it. Its parts are written once, in a file beside the
//! recording: every other clip of it has them at once.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::mpsc::{Receiver, TryRecvError, channel};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use eframe::egui::{self, CursorIcon};
use rveg_ai::apart::{self as hearing, MODELS};
use rveg_ai::separate::Separation;
use rveg_ai::{Engine, Trouble};
use rveg_audio::AudioSource;
use rveg_core::i18n::n_;
use rveg_core::{Time, tr, trn};
use rveg_engine::apart::{self, Apart, Kind, Part, Split};
use rveg_engine::{Id, MediaSource, Project, edit};
use rveg_media::tracks::Tracks;

use crate::app::State;
use crate::{clip_sounds, outside, theme};

/// Below, nothing is heard in a part.
const NOTHING: f32 = 5e-4;

/// A sound of a media, and what it is taken for.
type What = (Id, usize, Kind);

/// This clip will play this sound of its media this way.
#[derive(Clone, Copy, Debug)]
struct Goal {
    clip: Id,
    of: usize,
    split: Split,
}

/// A sound to take apart.
struct Task {
    what: What,
    recording: PathBuf,
    source: Arc<dyn AudioSource>,
    span: Option<(Time, Time)>,
    /// The names of its file, in the order they are tried.
    folders: [PathBuf; 2],
    name: String,
}

impl Task {
    /// Its first sample, and how many.
    fn samples(&self) -> (i64, i64) {
        let rate = self.source.sample_rate();
        let (from, to) = self.span.unwrap_or((Time::ZERO, self.source.duration().unwrap_or_default()));
        let from = from.to_samples(rate);
        (from, (to.to_samples(rate) - from).max(0))
    }
}

enum Said {
    Done(What, PathBuf, Apart),
    End(Result<(), String>),
}

struct Job {
    goals: Vec<Goal>,
    /// The timeline of the clips.
    timeline: Option<Id>,
    /// The names of the recordings, for whoever waits.
    names: Vec<String>,
    /// What clips lack of a sound already taken apart: nobody asked for it.
    by_itself: Vec<What>,
    said: Receiver<Said>,
    done: Vec<(What, Apart)>,
    end: Option<Result<(), String>>,
    share: Arc<AtomicU32>,
    turn: Arc<AtomicU32>,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Drop for Job {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

#[derive(Default)]
pub struct Separating {
    asked: Vec<Goal>,
    job: Option<Job>,
    /// What was taken apart since the editor is open: an undone choice made again has it at once.
    made: HashMap<(PathBuf, usize, Kind), Apart>,
    /// What clips lack, and could not have.
    given_up: Vec<What>,
    /// The project and the open media whose clips were last looked at for what they lack.
    looked_at: (u64, usize),
}

impl Separating {
    pub fn busy(&self) -> bool {
        self.job.is_some() || !self.asked.is_empty()
    }

    /// Another project is opened: what was made can still serve.
    pub fn elsewhere(mut self) -> Separating {
        Separating { made: std::mem::take(&mut self.made), ..Default::default() }
    }

    /// The editor closes: the file being written is taken away first.
    pub fn leave(&mut self) {
        let Some(mut job) = self.job.take() else { return };
        job.stop.store(true, Ordering::Relaxed);
        let since = Instant::now();
        while job.thread.as_ref().is_some_and(|t| !t.is_finished()) && since.elapsed() < Duration::from_secs(3) {
            std::thread::sleep(Duration::from_millis(10));
        }
        drop(job.thread.take_if(|t| t.is_finished()).map(JoinHandle::join));
    }
}

fn is_ready(engine: &Engine) -> bool {
    engine.ready() && engine.file(MODELS).is_file()
}

fn name(split: Split) -> &'static str {
    match split {
        Split::Whole => tr!("Original sound"),
        Split::Video => tr!("Voice, music and sound effects"),
        Split::Song => tr!("Voice and instruments"),
        Split::Band => tr!("Voice, drums, bass and other instruments"),
    }
}

fn hint(split: Split) -> &'static str {
    match split {
        Split::Whole => tr!("As it was recorded"),
        Split::Video => tr!("For a video: someone speaks over music, shots, steps, explosions. Each goes on its own track"),
        Split::Song => tr!("For a song: without the voice, or the voice alone"),
        Split::Band => tr!("For a song, with a track for each"),
    }
}

/// The sounds of its recording that the clip `id` plays, whole or in parts: from a sound, that one only.
fn sounds(st: &State, id: Id) -> Vec<usize> {
    let p = &st.doc.project;
    let own = edit::audio_event(p, id);
    let Some(media) = own.map(|e| e.media).or_else(|| edit::video_event(p, id).map(|e| e.media)).and_then(|m| p.media_item(m)) else { return Vec::new() };
    if !matches!(media.source, MediaSource::File { .. }) || st.rt.is_offline(media.id) || st.rt.is_opening(media.id) {
        return Vec::new();
    }
    let only = own.map(|e| media.recorded(e.stream));
    let there = |of: &usize| *of < st.rt.own_sounds(media.id) && only.is_none_or(|o| o == *of) && st.rt.sound(media.id, *of).is_some_and(|s| s.duration().is_some_and(|d| d > Time::ZERO));
    apart::recorded(p, id).into_iter().map(|f| f.0).filter(there).collect()
}

/// The clips a choice made on one of them is for: once for each group, with its sound number `of`, or its only one.
fn goals(st: &State, ids: &[Id], of: usize) -> Vec<(Id, usize)> {
    let mut groups = Vec::new();
    let mut found = Vec::new();
    for id in ids {
        let group = edit::span(&st.doc.project, *id).and_then(|s| s.2);
        let all = sounds(st, *id);
        let Some(of) = all.iter().find(|o| **o == of).or(all.first().filter(|_| all.len() == 1)) else { continue };
        if group.is_none_or(|g| !groups.contains(&(g, *of))) {
            groups.extend(group.map(|g| (g, *of)));
            found.push((*id, *of));
        }
    }
    found
}

/// Whether a clip can play its sound this way at once.
fn is_there(st: &State, &Goal { clip, of, split }: &Goal) -> bool {
    let (p, Some(kind)) = (&st.doc.project, split.kind()) else { return true };
    let Some(media) = media_of(p, clip).and_then(|m| p.media_item(m)) else { return false };
    let Some(a) = media.taken_apart(of, kind) else { return false };
    let length = st.rt.sound(media.id, of).and_then(|s| s.duration()).unwrap_or(Time::MAX);
    let plays = apart::recorded(p, clip).into_iter().filter(|f| f.0 == of).flat_map(|f| f.1).filter_map(|s| edit::audio_event(p, s)).map(|e| e.played());
    let within = |(from, to): (Time, Time)| (from.max(Time::ZERO).min(length), to.min(length));
    !st.rt.lacks_apart(media.id, a.first) && st.rt.resolve(&a.path).is_file() && plays.map(within).all(|t| a.covers(t))
}

pub fn media_of(p: &Project, clip: Id) -> Option<Id> {
    edit::audio_event(p, clip).map(|e| e.media).or_else(|| edit::video_event(p, clip).map(|e| e.media))
}

/// In the menu of clip `id`; `targets`: the clips it is about. `true`: chosen.
pub fn menu(ui: &mut egui::Ui, st: &mut State, id: Id, targets: &[Id]) -> bool {
    let all = sounds(st, id);
    let Some(media) = media_of(&st.doc.project, id).filter(|_| !all.is_empty()) else { return false };
    let mut done = false;
    ui.menu_button(tr!("Separate its sound"), |ui| {
        if let [of] = all[..] {
            done = choices(ui, st, targets, of);
            return;
        }
        // The game, the microphone: each one is taken apart on its own.
        for of in all {
            let name = clip_sounds::label(&st.rt, media, of);
            ui.menu_button(name, |ui| done |= choices(ui, st, targets, of));
        }
    });
    done
}

fn choices(ui: &mut egui::Ui, st: &mut State, targets: &[Id], of: usize) -> bool {
    ui.set_min_width(180.0);
    let clips = goals(st, targets, of);
    if clips.len() > 1 {
        ui.label(theme::note(trn!("For the {n} selected clip", "For the {n} selected clips", clips.len())));
    }
    let ready = is_ready(&st.ai.engine);
    let mut chosen = None;
    for split in Split::ALL {
        let goals: Vec<Goal> = clips.iter().map(|&(clip, of)| Goal { clip, of, split }).collect();
        let on = clips.iter().all(|(id, of)| apart::split_of(&st.doc.project, *id, *of) == Some(split));
        let can = ready || goals.iter().all(|g| is_there(st, g));
        let r = ui.add_enabled(can, egui::RadioButton::new(on, name(split)));
        if r.on_hover_text(hint(split)).on_disabled_hover_text(tr!("This copy of Rustyveg came without the AI engine")).clicked() {
            chosen = Some(goals);
        }
    }
    let Some(goals) = chosen else { return false };
    ask(st, goals);
    true
}

fn ask(st: &mut State, goals: Vec<Goal>) {
    // The last word about a clip is the right one.
    st.separating.asked.retain(|g| !goals.iter().any(|n| (n.clip, n.of) == (g.clip, g.of)));
    if let Some(job) = &mut st.separating.job {
        job.goals.retain(|g| !goals.iter().any(|n| (n.clip, n.of) == (g.clip, g.of)));
    }
    let given_up = |w: &What| goals.iter().any(|g| media_of(&st.doc.project, g.clip) == Some(w.0));
    st.separating.given_up.retain(|w| !given_up(w));
    // Without anything to wait for, it is done now.
    if goals.iter().all(|g| is_there(st, g)) {
        apply(st, &goals);
    } else {
        st.separating.asked.extend(goals);
    }
}

/// For the captures: the selected clips play their first sound this way (`video`, `song`, `band`, `whole`).
pub fn automate(st: &mut State, word: &str) {
    let split = match word {
        "video" => Split::Video,
        "song" => Split::Song,
        "band" => Split::Band,
        _ => Split::Whole,
    };
    let ids = st.selection.clone();
    let of = ids.first().and_then(|id| sounds(st, *id).first().copied()).unwrap_or(0);
    let goals = goals(st, &ids, of).into_iter().map(|(clip, of)| Goal { clip, of, split }).collect();
    ask(st, goals);
}

/// The clips play their sounds as asked: one step of the history.
fn apply(st: &mut State, goals: &[Goal]) {
    let rt = st.rt.clone();
    let mut changed = 0;
    st.doc.edit(n_("Separate the sound"), |p| {
        changed = goals.iter().filter(|g| apart::play(p, &rt, g.clip, g.of, g.split)).count();
    });
    let p = &st.doc.project;
    st.selection.retain(|id| edit::span(p, *id).is_some());
    let Some(split) = goals.first().map(|g| g.split).filter(|_| changed > 0) else { return };
    st.status = match split {
        Split::Whole => trn!("{n} clip plays its original sound again", "{n} clips play their original sound again", changed),
        _ => format!("{} · {}", trn!("Sound of {n} clip separated, each part on its own track", "Sound of {n} clips separated, each part on its own track", changed), said(p, goals)),
    };
}

/// The parts that are heard, and those in which there is nothing.
fn said(p: &Project, goals: &[Goal]) -> String {
    let mut none: Vec<Part> = Vec::new();
    for g in goals {
        let a = media_of(p, g.clip).and_then(|m| p.media_item(m)).and_then(|m| m.taken_apart(g.of, g.split.kind()?));
        let silent: Vec<Part> = a.map_or_else(Vec::new, |a| g.split.parts().iter().copied().filter(|part| a.silent.contains(part)).collect());
        if silent.is_empty() {
            return name(goals[0].split).to_owned();
        }
        none.extend(silent);
    }
    none.dedup();
    tr!("nothing was heard for: {names}", names = none.iter().map(|p| p.label()).collect::<Vec<_>>().join(", "))
}

/// At the bottom of the window; a click stops it.
pub fn progress(ui: &mut egui::Ui, st: &mut State) {
    let Some(job) = &st.separating.job else { return };
    let share = f32::from_bits(job.share.load(Ordering::Relaxed));
    let name = job.names.get(job.turn.load(Ordering::Relaxed) as usize).map_or("", String::as_str);
    let text = tr!("Separating the sound of “{name}”: {percent}%", name = short(name), percent = format!("{:.0}", share * 100.0));
    if theme::progress_chip(ui, &text, share).on_hover_text(tr!("Click to stop")).on_hover_cursor(CursorIcon::PointingHand).clicked() {
        job.stop.store(true, Ordering::Relaxed);
        st.separating.asked.clear();
    }
}

/// A long name, cut.
fn short(name: &str) -> String {
    if name.chars().count() > 30 { name.chars().take(28).chain(['…']).collect() } else { name.to_owned() }
}

/// Follows what goes on in the background. Called at every frame.
pub fn poll(st: &mut State, ctx: &egui::Context) {
    receive(st, ctx);
    if st.separating.job.is_some() || ctx.input(|i| i.pointer.any_down()) {
        return;
    }
    if !st.separating.asked.is_empty() {
        begin(st, ctx);
        return;
    }
    let now = (st.doc.revision(), Arc::as_ptr(&st.rt) as usize);
    if std::mem::replace(&mut st.separating.looked_at, now) != now {
        complete(st, ctx);
    }
}

fn receive(st: &mut State, ctx: &egui::Context) {
    let Some(mut job) = st.separating.job.take() else { return };
    while job.end.is_none() {
        match job.said.try_recv() {
            Ok(Said::Done(what, recording, apart)) => {
                st.separating.made.insert((recording, what.1, what.2), apart.clone());
                job.done.push((what, apart));
            }
            Ok(Said::End(end)) => job.end = Some(end),
            Err(TryRecvError::Empty) => {
                ctx.request_repaint_after(Duration::from_millis(80));
                break;
            }
            Err(TryRecvError::Disconnected) => job.end = Some(Err(tr!("unknown error").into())),
        }
    }
    // Their clips are on the timeline that was open, and not in the middle of a gesture.
    let there = job.timeline.is_none() || st.doc.project.open_timeline == job.timeline;
    let Some(end) = job.end.take_if(|_| there && !ctx.input(|i| i.pointer.any_down())) else {
        st.separating.job = Some(job);
        return;
    };
    let stopped = job.stop.load(Ordering::Relaxed);
    let done = std::mem::take(&mut job.done);
    for (what, apart) in &done {
        add(st, *what, apart);
    }
    // A clip whose sound could not be taken apart stays as it is.
    let goals: Vec<Goal> = std::mem::take(&mut job.goals).into_iter().filter(|g| is_known(&st.doc.project, g)).collect();
    if !goals.is_empty() {
        apply(st, &goals);
    }
    st.separating.given_up.extend(job.by_itself.iter().filter(|w| !done.iter().any(|d| d.0 == **w)));
    match end {
        Err(why) => st.status = tr!("The sound could not be separated: {error}", error = why),
        Ok(()) if stopped && done.is_empty() => st.status = tr!("Stopped: the sound stays as it is").into(),
        Ok(()) => {}
    }
}

fn is_known(p: &Project, g: &Goal) -> bool {
    media_of(p, g.clip).and_then(|m| p.media_item(m)).is_some_and(|m| g.split.kind().is_none_or(|k| m.taken_apart(g.of, k).is_some()))
}

/// The project knows of this sound taken apart. It is not a step of its history: nothing is heard of it yet.
fn add(st: &mut State, (media, _, _): What, apart: &Apart) {
    let own = st.rt.own_sounds(media);
    let apart = Apart { path: st.as_written(apart.path.clone()), ..apart.clone() };
    st.doc.note(|p| {
        apart::add(p, media, own, apart.clone());
    });
    // A file made again where the last one was.
    let gone = st.doc.project.media_item(media).is_some_and(|m| m.apart.iter().any(|a| st.rt.lacks_apart(media, a.first)));
    if gone {
        let mut rt = (*st.rt).clone();
        rt.forget_apart(media);
        st.rt = Arc::new(rt);
    }
}

/// Starts what is asked for.
fn begin(st: &mut State, ctx: &egui::Context) {
    let opening = |g: &Goal| media_of(&st.doc.project, g.clip).is_some_and(|m| st.rt.is_opening(m));
    if st.separating.asked.iter().any(opening) {
        return;
    }
    let goals = std::mem::take(&mut st.separating.asked);
    let mut wanted: Vec<What> = Vec::new();
    for g in goals.iter().filter(|g| !is_there(st, g)) {
        let what = media_of(&st.doc.project, g.clip).zip(g.split.kind()).map(|(m, k)| (m, g.of, k));
        wanted.extend(what.filter(|w| !wanted.contains(w)));
    }
    let clips: Vec<Id> = goals.iter().flat_map(|g| apart::recorded(&st.doc.project, g.clip).into_iter().filter(|f| f.0 == g.of).flat_map(|f| f.1)).collect();
    let tasks = to_do(st, &wanted, &clips);
    if tasks.is_empty() {
        let goals: Vec<Goal> = goals.into_iter().filter(|g| is_known(&st.doc.project, g)).collect();
        apply(st, &goals);
        return;
    }
    start(st, ctx, tasks, goals, Vec::new());
}

/// Clips that play more of a sound than what was taken apart get the rest, or all of it if its file is gone.
fn complete(st: &mut State, ctx: &egui::Context) {
    let mut lacking = apart::lacking(&st.doc.project, &st.rt);
    lacking.retain(|w| !st.separating.given_up.contains(w));
    if lacking.is_empty() || !is_ready(&st.ai.engine) {
        return;
    }
    let tasks = to_do(st, &lacking, &[]);
    if !tasks.is_empty() {
        start(st, ctx, tasks, Vec::new(), lacking);
    }
}

/// What is left to take apart: what was made before is given to the project. `clips`: those that will play it.
fn to_do(st: &mut State, wanted: &[What], clips: &[Id]) -> Vec<Task> {
    let mut tasks = Vec::new();
    for &what in wanted {
        let (media, of, kind) = what;
        let p = &st.doc.project;
        let Some(m) = p.media_item(media) else { continue };
        let (MediaSource::File { path }, Some(source)) = (&m.source, st.rt.sound(media, of)) else { continue };
        let recording = st.rt.resolve(path);
        let length = source.duration().unwrap_or_default();
        let used: Vec<(Time, Time)> = apart::used(p, media, of, clips).into_iter().map(|(a, b)| (a.max(Time::ZERO).min(length), b.min(length))).collect();
        let key = (recording.clone(), of, kind);
        if let Some(made) = st.separating.made.get(&key).filter(|a| a.path.is_file() && used.iter().all(|t| a.covers(*t))).cloned() {
            add(st, what, &made);
            continue;
        }
        let sound = if st.rt.own_sounds(media) > 1 { clip_sounds::label(&st.rt, media, of) } else { String::new() };
        let documents = outside::folder_for(None).join("Rustyveg");
        tasks.push(Task { what, source, span: apart::span_for(length, &used), folders: [outside::folder_for(Some(&recording)), documents], name: apart::file_name(&recording, &sound, kind), recording });
    }
    tasks
}

fn start(st: &mut State, ctx: &egui::Context, tasks: Vec<Task>, goals: Vec<Goal>, by_itself: Vec<What>) {
    let (say, said) = channel();
    let (share, turn, stop): (Arc<AtomicU32>, Arc<AtomicU32>, Arc<AtomicBool>) = Default::default();
    let names = tasks.iter().map(|t| st.doc.project.media_item(t.what.0).map_or_else(String::new, |m| m.name.clone())).collect();
    let (engine, ctx) = (st.ai.engine.clone(), ctx.clone());
    let (far, now, stopped) = (share.clone(), turn.clone(), stop.clone());
    let thread = std::thread::spawn(move || {
        let all = tasks.iter().map(|t| t.samples().1).sum::<i64>().max(1) as f32;
        let mut before = 0.0;
        let mut end = Ok(());
        for (k, task) in tasks.iter().enumerate() {
            now.store(k as u32, Ordering::Relaxed);
            let own = task.samples().1 as f32;
            let each = |x: f32| far.store(((before + own * x) / all).to_bits(), Ordering::Relaxed);
            match separate(&engine, task, &stopped, &each) {
                Ok(apart) => drop(say.send(Said::Done(task.what, task.recording.clone(), apart))),
                Err(None) => break,
                // The others may do better.
                Err(Some(why)) => end = Err(why),
            }
            before += own;
        }
        let _ = say.send(Said::End(end));
        ctx.request_repaint();
    });
    st.separating.job = Some(Job { goals, timeline: st.doc.project.open_timeline, names, by_itself, said, done: Vec::new(), end: None, share, turn, stop, thread: Some(thread) });
}

fn heard_as(kind: Kind) -> hearing::Kind {
    match kind {
        Kind::Video => hearing::Kind::Video,
        Kind::Song => hearing::Kind::Song,
    }
}

/// Takes a sound apart and writes its file; `Err(None)`: stopped.
fn separate(engine: &Engine, task: &Task, stop: &AtomicBool, far: &dyn Fn(f32)) -> Result<Apart, Option<String>> {
    let (_, of, kind) = task.what;
    let (from, len) = task.samples();
    let path = place(&task.folders, &task.name).map_err(Some)?;
    let labels: Vec<&str> = kind.parts().iter().map(|p| p.label()).collect();
    let mut separation = Separation::new(heard_as(kind), task.source.clone(), from, len);
    let mut file = Tracks::create(&path, task.source.sample_rate(), task.source.channels(), &labels).map_err(Some)?;
    let mut problem = None;
    let models = engine.file(MODELS);
    let result = engine.work(stop, |job| {
        separation.go(job, &models, &mut |share, parts| {
            far(share);
            // It is not the engine that cannot: asking it again would not help.
            file.write(parts).map_err(|e| {
                problem = Some(e);
                Trouble::Stopped
            })
        })
    });
    if problem.is_some() {
        return Err(problem);
    }
    result.map_err(|e| (e != Trouble::Stopped).then(|| e.to_string()))?;
    file.finish().map_err(Some)?;
    let gain = separation.gain();
    let silent = kind.parts().iter().zip(separation.peaks()).filter(|(_, peak)| **peak * gain < NOTHING).map(|(part, _)| *part).collect();
    Ok(Apart { of, first: 0, kind, path, span: task.span, gain, silent })
}

/// A file that does not exist yet, in the first of `folders` where one can be written.
fn place(folders: &[PathBuf], name: &str) -> Result<PathBuf, String> {
    let mut why = String::new();
    for (i, folder) in folders.iter().enumerate() {
        // The folder of the recording is there; the one in the documents may be new.
        let made = if i > 0 { std::fs::create_dir_all(folder) } else { Ok(()) };
        let (stem, end) = name.rsplit_once('.').unwrap_or((name, "mka"));
        let names = (1..).map(|n| if n == 1 { name.to_owned() } else { format!("{stem} {n}.{end}") });
        let Some(path) = names.map(|n| folder.join(n)).find(|p| !p.exists()) else { continue };
        match made.and_then(|()| try_in(&path)) {
            Ok(()) => return Ok(path),
            Err(e) => why = format!("{}: {e}", folder.display()),
        }
    }
    Err(why)
}

/// Whether `path` can be written.
pub fn try_in(path: &Path) -> std::io::Result<()> {
    std::fs::File::create_new(path)?;
    std::fs::remove_file(path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use rveg_audio::AudioBuffer;
    use rveg_engine::Document;
    use rveg_engine::pieces::{self, Piece};

    fn s(x: f64) -> Time {
        Time::from_seconds(x)
    }

    #[test]
    fn the_file_has_what_the_networks_give() {
        use hearing::Part as Heard;
        for kind in [Kind::Video, Kind::Song] {
            let same = |a: &Heard, b: &Part| matches!((a, b), (Heard::Voice, Part::Voice) | (Heard::Music, Part::Music) | (Heard::Effects, Part::Effects) | (Heard::Instruments, Part::Instruments) | (Heard::Drums, Part::Drums) | (Heard::Bass, Part::Bass) | (Heard::Others, Part::Others));
            let given = heard_as(kind).tracks();
            assert!(given.len() == kind.parts().len() && given.iter().zip(kind.parts()).all(|(a, b)| same(a, b)), "{kind:?}");
        }
    }

    #[test]
    fn a_file_takes_a_name_that_is_free() {
        let dir = std::env::temp_dir().join(format!("rustyveg-separate-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let folders = [dir.join("nowhere"), dir.join("own")];
        let first = place(&folders, "a.b (voice).mka").unwrap();
        assert_eq!(first, dir.join("own").join("a.b (voice).mka"));
        std::fs::write(&first, "x").unwrap();
        assert_eq!(place(&folders, "a.b (voice).mka").unwrap(), dir.join("own").join("a.b (voice) 2.mka"));
        assert_eq!(std::fs::read(&first).unwrap(), b"x");
        std::fs::remove_dir_all(dir).ok();
    }

    /// A recording twice on the timeline, whose sound was taken apart before.
    fn state(name: &str) -> Option<(State, PathBuf, Vec<Id>)> {
        rveg_media::tools()?;
        let dir = std::env::temp_dir().join(format!("rustyveg-separate-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let steady = |v: f32| {
            let mut b = AudioBuffer::new(1, 48_000 * 6);
            b.channel_mut(0).fill(v);
            b
        };
        let recording = dir.join("match.wav");
        std::fs::write(&recording, rveg_audio::wav::encode_wav16(&steady(0.5), 48_000)).unwrap();
        let path = dir.join("parts.mka");
        let mut file = Tracks::create(&path, 48_000, 1, &["Voice", "Music", "Sound effects"]).unwrap();
        file.write(&[steady(0.3), steady(0.0), steady(0.2)]).unwrap();
        file.finish().unwrap();
        let mut p = Project::default();
        let media = p.add_media("match.wav", MediaSource::File { path: recording.clone() });
        let mut st = State::new(Document::new(p));
        st.sync_runtime();
        let rt = st.rt.clone();
        let mut clips = Vec::new();
        st.doc.edit("Place", |p| clips = [0.0, 6.0].iter().map(|at| pieces::place(p, &rt, &Piece::whole(media), s(*at), 0, 0)[0]).collect());
        let apart = Apart { of: 0, first: 0, kind: Kind::Video, path, span: None, gain: 1.0, silent: vec![Part::Music] };
        st.separating.made.insert((recording, 0, Kind::Video), apart);
        Some((st, dir, clips))
    }

    fn numbers(st: &State) -> Vec<(String, Vec<usize>)> {
        st.doc.project.audio_tracks.iter().map(|t| (t.name.clone(), t.events.iter().map(|e| e.stream).collect())).collect()
    }

    #[test]
    fn what_was_made_serves_again_and_undo_gives_the_sound_back() {
        let Some((mut st, dir, clips)) = state("again") else { return };
        let ctx = egui::Context::default();
        assert_eq!((sounds(&st, clips[0]), goals(&st, &clips, 0).len()), (vec![0], 2));
        let steps = st.doc.history.len();
        ask(&mut st, vec![Goal { clip: clips[0], of: 0, split: Split::Video }]);
        assert!(st.separating.busy() && st.doc.history.len() == steps);
        poll(&mut st, &ctx);
        assert!(!st.separating.busy() && st.doc.history.len() == steps + 1);
        // No track for the music there is not.
        assert_eq!(numbers(&st)[0].1, [1, 0]);
        assert_eq!(numbers(&st)[1], ("Sound effects".into(), vec![3]));
        assert!(st.status.contains("nothing was heard for: Music"), "{}", st.status);
        st.sync_runtime();
        assert_eq!((st.rt.own_sounds(st.doc.project.media[0].id), sounds(&st, clips[0])), (1, vec![0]));
        // Undone, the project still knows of it: again at once.
        st.doc.undo();
        assert_eq!(numbers(&st)[0].1, [0, 0]);
        assert!(is_there(&st, &Goal { clip: clips[1], of: 0, split: Split::Video }));
        ask(&mut st, vec![Goal { clip: clips[1], of: 0, split: Split::Video }]);
        assert_eq!((st.separating.busy(), numbers(&st)[0].1.as_slice()), (false, [0, 1].as_slice()));
        // Its file is gone: it has to be made again.
        std::fs::remove_file(dir.join("parts.mka")).unwrap();
        assert!(!is_there(&st, &Goal { clip: clips[0], of: 0, split: Split::Video }));
        let media = st.doc.project.media[0].id;
        assert_eq!(to_do(&mut st, &[(media, 0, Kind::Video)], &clips).len(), 1);
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn without_the_engine_the_sound_stays_and_it_is_said() {
        let Some((mut st, dir, clips)) = state("without") else { return };
        let ctx = egui::Context::default();
        ask(&mut st, vec![Goal { clip: clips[0], of: 0, split: Split::Song }]);
        for _ in 0..500 {
            poll(&mut st, &ctx);
            if !st.separating.busy() {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(!st.separating.busy() && numbers(&st)[0].1 == [0, 0]);
        assert!(st.status.starts_with("The sound could not be separated"), "{}", st.status);
        assert!(!dir.join("match (voice, instruments).mka.part").exists());
        std::fs::remove_dir_all(dir).ok();
    }
}
