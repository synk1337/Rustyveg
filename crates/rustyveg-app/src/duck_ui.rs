//! A track or a bus that goes down while someone speaks on the others ([`rveg_engine::duck`]): its settings in
//! the Properties panel, the line of the menus that turns it on, and the sounds listened to for it, in the
//! background.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::mpsc::{Receiver, TryRecvError, channel};
use std::time::Duration;

use eframe::egui::{self, RichText};
use rveg_core::i18n::{self, n_};
use rveg_core::{Time, tr, trn};
use rveg_engine::duck::{self, DEEPEST_DB, LONGEST, Lowered, Talk, Unheard};
use rveg_engine::edit::Kind;
use rveg_engine::{Id, MediaSource, Project};

use crate::app::State;
use crate::dock::Tab;
use crate::theme;

/// What is known of the voices, and what is being listened to.
#[derive(Default)]
pub struct Ducking {
    job: Option<Job>,
    /// What was heard since the editor started, by file: a step undone, a project opened again have it back.
    known: Vec<(PathBuf, Vec<Talk>)>,
    /// The sounds that could not be listened to.
    given_up: Vec<(PathBuf, usize)>,
    /// The project and its media when `todo` was made.
    looked_at: (u64, usize),
    /// What is left to listen to, the one on its way first, and the seconds behind it.
    todo: Vec<Unheard>,
    done: f64,
    /// By how much everything goes down, for what is drawn, and the project it is that of.
    pub lowered: Lowered,
    followed: u64,
}

/// A part of a sound being listened to.
struct Job {
    what: Unheard,
    path: PathBuf,
    far: Arc<AtomicU32>,
    stop: Arc<AtomicBool>,
    rx: Receiver<Option<Talk>>,
}

impl Drop for Job {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

impl Ducking {
    /// How far the listening is (0..1), while there is some.
    pub fn progress(&self) -> Option<f32> {
        let job = self.job.as_ref()?;
        let left: f64 = self.todo.iter().map(seconds).sum();
        let now = seconds(&job.what) * f64::from(f32::from_bits(job.far.load(Ordering::Relaxed)));
        Some(((self.done + now) / (self.done + left).max(1e-3)).min(1.0) as f32)
    }

    fn keep(&mut self, path: PathBuf, talk: Talk) {
        match self.known.iter_mut().find(|k| k.0 == path) {
            Some((_, all)) => duck::add(all, talk),
            None => self.known.push((path, vec![talk])),
        }
    }
}

fn seconds(u: &Unheard) -> f64 {
    (u.to - u.from).seconds()
}

/// The lowering as the project is now, before it is drawn.
pub fn follow(st: &mut State) {
    let now = st.doc.revision();
    if std::mem::replace(&mut st.ducking.followed, now) != now {
        st.ducking.lowered.follow(&st.doc.project);
    }
}

/// The file of a media.
fn file(st: &State, media: Id) -> Option<PathBuf> {
    match &st.doc.project.media_item(media)?.source {
        MediaSource::File { path } => Some(crate::listening::place(st.doc.path.as_deref(), path)),
        _ => None,
    }
}

/// Listens to what is needed, one sound at a time. Called at every frame.
pub fn poll(st: &mut State, ctx: &egui::Context) {
    let end = match st.ducking.job.as_ref().map(|j| j.rx.try_recv()) {
        Some(Err(TryRecvError::Empty)) => {
            ctx.request_repaint_after(Duration::from_millis(100));
            None
        }
        Some(end) => Some(end.ok().flatten()),
        None => None,
    };
    let d = &mut st.ducking;
    if let Some((end, job)) = end.and_then(|end| Some((end, d.job.take()?))) {
        d.looked_at.0 = 0;
        match end {
            Some(talk) => {
                d.done += seconds(&job.what);
                d.keep(job.path.clone(), talk);
            }
            // Not asked to stop: that sound cannot be listened to.
            None if !job.stop.load(Ordering::Relaxed) => d.given_up.push((job.path.clone(), job.what.stream)),
            None => {}
        }
    }
    // What is found out goes into the project, which a gesture makes again from where it started.
    let now = (st.doc.revision(), Arc::as_ptr(&st.rt) as usize);
    if st.ducking.looked_at == now || crate::windows::any_down(ctx) {
        return;
    }
    if st.ducking.looked_at.1 != now.1 {
        st.ducking.given_up.clear();
    }
    inform(st);
    let todo = if duck::any(&st.doc.project) { duck::missing(&st.doc.project, &st.rt) } else { Vec::new() };
    let todo: Vec<(PathBuf, Unheard)> = todo.into_iter().filter_map(|u| Some((file(st, u.media)?, u))).filter(|(path, u)| !st.ducking.given_up.iter().any(|g| g.0 == *path && g.1 == u.stream)).collect();
    let d = &mut st.ducking;
    d.looked_at = (st.doc.revision(), now.1);
    // Not needed any more: what is on its way stops.
    d.job.take_if(|job| !todo.iter().any(|(path, u)| *path == job.path && u.stream == job.what.stream && u.from < job.what.to && u.to > job.what.from));
    if todo.is_empty() {
        d.done = 0.0;
    }
    if d.job.is_none()
        && let Some((path, what)) = todo.first().cloned()
    {
        let (far, stop, (tx, rx)) = (Arc::new(AtomicU32::new(0)), Arc::new(AtomicBool::new(false)), channel());
        let (rt, asked, told, stopped, ctx) = (st.rt.clone(), what.clone(), far.clone(), stop.clone(), ctx.clone());
        std::thread::spawn(move || {
            let each = |x: f32| {
                told.store(x.to_bits(), Ordering::Relaxed);
                !stopped.load(Ordering::Relaxed)
            };
            let _ = tx.send(duck::listen(&rt, &asked, &each));
            ctx.request_repaint();
        });
        d.job = Some(Job { what, path, far, stop, rx });
    }
    d.todo = todo.into_iter().map(|t| t.1).collect();
}

/// The project knows of all that was heard of its files.
fn inform(st: &mut State) {
    if st.ducking.known.is_empty() || !duck::any(&st.doc.project) {
        return;
    }
    let known = |id: Id| file(st, id).and_then(|path| st.ducking.known.iter().find(|k| k.0 == path)).map_or(&[][..], |k| &k.1);
    let lacking: Vec<(Id, Talk)> = st.doc.project.media.iter().flat_map(|m| known(m.id).iter().filter(|t| !duck::holds(&m.talk, t)).map(|t| (m.id, t.clone()))).collect();
    if !lacking.is_empty() {
        st.doc.note(|p| lacking.iter().for_each(|(id, t)| duck::learn(p, *id, t.clone())));
    }
}

/// In the bar at the bottom of the editor.
pub fn progress(ui: &mut egui::Ui, st: &State) {
    if let Some(share) = st.ducking.progress() {
        theme::progress_chip(ui, &listening(share), share).on_hover_text(tr!("Each sound is listened to once, to know when someone speaks in it. The work goes on meanwhile"));
    }
}

fn listening(share: f32) -> String {
    tr!("Listening to the voices: {percent}%", percent = format!("{:.0}", share * 100.0))
}

/// Those of the tracks and buses `ids` that can go down.
pub fn able(p: &Project, ids: &[Id]) -> Vec<Id> {
    ids.iter().copied().filter(|id| p.bus(*id).is_some() || p.audio_tracks.iter().any(|t| t.id == *id)).collect()
}

fn is_on(p: &Project, id: Id) -> bool {
    duck::of(p, id).is_some_and(|d| d.on)
}

/// The line of a menu that turns it on or off for the tracks or the bus `ids`: what it becomes, once clicked.
pub fn entry(ui: &mut egui::Ui, p: &Project, ids: &[Id]) -> Option<bool> {
    let ids = able(p, ids);
    let mut on = !ids.is_empty() && ids.iter().all(|id| is_on(p, *id));
    let clicked = !ids.is_empty() && ui.checkbox(&mut on, tr!("Lower when someone speaks")).on_hover_text(tr!("The music goes down by itself under the voices of the other tracks, and comes back after them")).clicked();
    if clicked {
        ui.close();
    }
    clicked.then_some(on)
}

/// Turns it on or off for tracks or buses, as one undo step; the settings of the one that is turned on come in
/// sight.
pub fn turn(st: &mut State, ids: &[Id], on: bool) {
    let ids = able(&st.doc.project, ids);
    st.doc.edit(n_("Lower when someone speaks"), |p| ids.iter().for_each(|id| duck::turn(p, *id, on)));
    let name = match ids[..] {
        [id] => name_of(&st.doc.project, id),
        _ => trn!("{n} track", "{n} tracks", ids.len()),
    };
    if let [id] = ids[..]
        && on
    {
        show(st, id);
    }
    st.status = said(&name, on);
}

/// What was just turned on or off, in the bar at the bottom.
fn said(name: &str, on: bool) -> String {
    if on { tr!("{name}: lowered when someone speaks on the other tracks", name = name) } else { tr!("{name}: no longer lowered when someone speaks", name = name) }
}

pub fn name_of(p: &Project, id: Id) -> String {
    let track = p.audio_tracks.iter().find(|t| t.id == id).map(|t| t.name.clone());
    track.or_else(|| p.bus(id).map(|b| b.name.clone())).unwrap_or_default()
}

/// The settings of a track or a bus, in the Properties panel.
pub fn show(st: &mut State, id: Id) {
    if st.doc.project.bus(id).is_some() {
        st.select_bus(id);
    } else if let Some(i) = st.doc.project.audio_tracks.iter().position(|t| t.id == id) {
        st.selection.clear();
        st.transitions.ids.clear();
        (st.selected_track, st.selected_media) = (Some((Kind::Audio, i)), None);
    }
    st.show_tab(Tab::Properties);
}

/// What the mark of a track or a bus that goes down says; `None`: it does not.
pub fn mark(p: &Project, id: Id) -> Option<String> {
    let d = duck::of(p, id).filter(|d| d.on)?;
    Some(tr!("Goes down by {n} dB when someone speaks. Click for its settings", n = i18n::decimal(f64::from(d.depth), usize::from(d.depth.fract() > 0.05))))
}

fn time_slider(ui: &mut egui::Ui, t: &mut Time, least: f64) -> bool {
    let mut s = t.seconds();
    let moved = crate::grip::slider_log(ui, least > 0.0, &mut s, least..=LONGEST.seconds(), |s| s.clamping(egui::SliderClamping::Edits).max_decimals(2).suffix(format!(" {}", i18n::tr("s")))).changed();
    if moved {
        *t = Time::from_seconds(s);
    }
    moved
}

/// The section of a track or a bus in its settings.
pub fn settings(ui: &mut egui::Ui, st: &mut State, id: Id) -> Option<&'static str> {
    follow(st);
    let now = duck::of(&st.doc.project, id).cloned();
    let on = now.as_ref().is_some_and(|d| d.on);
    let note = now.as_ref().filter(|d| d.on).map(|d| format!("−{:.0} dB", d.depth));
    if !theme::fold(ui, "duck", tr!("Lower when someone speaks"), note.as_deref(), true) {
        return None;
    }
    let mut turned = on;
    let tip = tr!("It goes down by itself just before a voice on another track, and comes back after it. Nothing to place by hand: move, cut or record a voice, and it follows");
    if ui.checkbox(&mut turned, tr!("Go down under the voices")).on_hover_text(tip).changed() {
        duck::turn(&mut st.doc.project, id, turned);
        st.status = said(&name_of(&st.doc.project, id), turned);
        return Some(n_("Lower when someone speaks"));
    }
    let mut d = now.filter(|d| d.on)?;
    let mut changed = false;
    theme::grid(ui, "duck settings", |ui| {
        theme::name(ui, tr!("Lower by")).on_hover_text(tr!("How much quieter it gets: 12 dB leaves it well under a voice, {most} dB silences it", most = DEEPEST_DB));
        changed |= crate::grip::slider(ui, &mut d.depth, 0.0..=DEEPEST_DB, |s| s.clamping(egui::SliderClamping::Edits).max_decimals(1).suffix(" dB")).changed();
        ui.end_row();
        theme::name(ui, tr!("Goes down in")).on_hover_text(tr!("It is already down when the voice starts"));
        changed |= time_slider(ui, &mut d.down, 0.01);
        ui.end_row();
        theme::name(ui, tr!("Comes back in")).on_hover_text(tr!("From the moment the voice stops"));
        changed |= time_slider(ui, &mut d.up, 0.01);
        ui.end_row();
        theme::name(ui, tr!("Short pauses")).on_hover_text(tr!("It stays down through the silences shorter than this, instead of coming back between two sentences"));
        changed |= time_slider(ui, &mut d.pauses, 0.0);
        ui.end_row();
    });

    let p = &st.doc.project;
    let lowered = &st.ducking.lowered;
    let others: Vec<usize> = duck::others(&p.audio_tracks, &p.buses, id).filter_map(|t| p.audio_tracks.iter().position(|x| x.id == t.id)).collect();
    let progress = st.ducking.progress();
    if others.is_empty() {
        ui.label(theme::note(tr!("No other track can lower it. Put the voices on a track of their own.")));
    } else {
        ui.add_space(4.0);
        ui.label(theme::note(tr!("When someone speaks on:")));
        let mut someone = false;
        for i in others {
            let t = &p.audio_tracks[i];
            let spoken = lowered.spoken(t.id).iter().fold(Time::ZERO, |sum, (a, b)| sum + (*b - *a));
            let mut counts = !d.ignored.contains(&t.id);
            someone |= counts && spoken > Time::ZERO;
            ui.horizontal(|ui| {
                if ui.checkbox(&mut counts, format!("{}  {}", i + 1, t.name)).changed() {
                    d.ignored.retain(|x| *x != t.id);
                    if !counts {
                        d.ignored.push(t.id);
                    }
                    changed = true;
                }
                if counts && spoken > Time::ZERO {
                    ui.label(RichText::new(crate::sound_library::length_text(spoken)).font(theme::digits(theme::SMALL)).color(theme::DIM)).on_hover_text(tr!("How long someone speaks on it"));
                }
            });
        }
        if progress.is_none() && !someone {
            ui.label(theme::note(tr!("Nobody is heard speaking there for now: it stays at its volume.")));
        }
    }
    ui.add_space(4.0);
    if let Some(share) = progress {
        theme::progress_bar(ui, &listening(share), share);
    }
    let tip = tr!("Its volume gets the same points as if they had been laid by hand, to change them one by one. It no longer follows the voices then");
    if progress.is_none() && ui.add_enabled(lowered.of(id).is_some(), egui::Button::new(tr!("Turn into volume points"))).on_hover_text(tip).clicked() {
        duck::to_points(&mut st.doc.project, id);
        st.status = said(&name_of(&st.doc.project, id), false);
        return Some(n_("Turn into volume points"));
    }
    if changed && let Some(place) = duck::place(&mut st.doc.project, id) {
        *place = Some(d);
    }
    changed.then_some(n_("Lower when someone speaks"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use rveg_engine::model::Shared;
    use rveg_engine::{AudioEvent, Document, ProjectSettings};

    fn s(x: f64) -> Time {
        Time::from_seconds(x)
    }

    /// A sound of a file on the track "Mic", and a track "Music".
    fn two(name: &str) -> (State, [Id; 2], Id, PathBuf) {
        let path = std::env::temp_dir().join(format!("rustyveg-duck-{}-{name}.wav", std::process::id()));
        std::fs::write(&path, rveg_audio::wav::encode_wav16(&rveg_audio::fx::sine(48_000, 330.0, 0.4, 96_000), 48_000)).unwrap();
        let mut p = Project::new(ProjectSettings::default());
        let said = p.add_media("said", MediaSource::File { path: path.clone() });
        let tracks = ["Mic", "Music"].map(|n| p.add_audio_track(n).id);
        let clip = p.new_id();
        p.audio_tracks[0].add(AudioEvent::new(clip, said, s(1.0), s(2.0)));
        let mut st = State::new(Document::new(p));
        st.sync_runtime();
        while st.rt.is_opening(said) {
            std::thread::sleep(Duration::from_millis(5));
            st.receive_media(true);
        }
        (st, tracks, said, path)
    }

    fn listen(st: &mut State, ctx: &egui::Context) {
        poll(st, ctx);
        while st.ducking.job.is_some() {
            std::thread::sleep(Duration::from_millis(5));
            poll(st, ctx);
        }
    }

    #[test]
    fn the_voices_are_listened_to_once_it_is_turned_on_and_known_ever_after() {
        let (mut st, [_, music], said, path) = two("once");
        let ctx = egui::Context::default();
        let known = |st: &State| st.doc.project.media_item(said).unwrap().talk.iter().map(|t| t.heard.clone()).collect::<Vec<_>>();
        listen(&mut st, &ctx);
        assert_eq!(known(&st), Vec::<Vec<_>>::new());
        turn(&mut st, &[music], true);
        assert_eq!((st.selected_track, st.tab_requests.contains(&(Tab::Properties, false))), (Some((Kind::Audio, 1)), true));
        poll(&mut st, &ctx);
        assert!(st.ducking.progress().is_some_and(|x| (0.0..=1.0).contains(&x)));
        listen(&mut st, &ctx);
        assert_eq!((known(&st), st.ducking.progress()), (vec![vec![(Time::ZERO, s(2.0))]], None));
        // It is no step of the history, and a step undone does not forget it.
        assert_eq!(st.doc.history.len(), 1);
        st.doc.undo();
        assert!(duck::of(&st.doc.project, music).is_none());
        st.doc.redo();
        poll(&mut st, &ctx);
        assert_eq!((known(&st).len(), st.ducking.job.is_some()), (1, false));
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn what_is_found_lowers_the_music_and_a_step_undone_has_it_back() {
        let (mut st, [mic, music], said, path) = two("found");
        let ctx = egui::Context::default();
        st.ducking.known.push((path.clone(), vec![Talk { stream: 0, heard: vec![(Time::ZERO, s(2.0))], parts: Shared::new(vec![(s(0.5), s(1.5))]) }]));
        turn(&mut st, &[music], true);
        listen(&mut st, &ctx);
        follow(&mut st);
        let at = |st: &State, t: f64| st.ducking.lowered.of(music).map(|l| l.value_at(s(t)));
        assert_eq!((at(&st, 2.0), at(&st, 0.0)), (Some(-12.0), Some(0.0)));
        assert_eq!(st.ducking.lowered.spoken(mic), [(s(1.5), s(2.5))]);
        // The clip moves: so does what is lowered.
        st.doc.edit("Move", |p| p.audio_tracks[0].events[0].start = s(5.0));
        follow(&mut st);
        assert_eq!((at(&st, 2.0), at(&st, 6.0)), (Some(0.0), Some(-12.0)));
        assert!(mark(&st.doc.project, music).is_some_and(|m| m.contains("12")) && mark(&st.doc.project, mic).is_none());
        // Turned off and on again, with its settings; another file has its own voices.
        duck::place(&mut st.doc.project, music).unwrap().as_mut().unwrap().depth = 20.0;
        turn(&mut st, &[music], false);
        assert!(mark(&st.doc.project, music).is_none());
        turn(&mut st, &[music], true);
        assert_eq!(duck::of(&st.doc.project, music).unwrap().depth, 20.0);
        crate::media_ui::replace_file(&mut st, said, &path.with_file_name("another.wav"));
        assert!(st.doc.project.media_item(said).unwrap().talk.is_empty());
        let _ = std::fs::remove_file(path);
    }
}
