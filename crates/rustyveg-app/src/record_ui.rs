//! A voice recorded on the timeline while it plays: a bar above the tracks (the microphone, how loud it is, the
//! countdown), and what goes on until the clip is there.
//!
//! The microphone is only open while the bar is. A recording starts at the playhead, or at the start of the region it
//! is in: what comes before plays during the countdown, already recorded, so that a word begun too early is not lost.
//! Then the clip is put where the voice was said, by what was heard at that time ([`crate::playback::Sounding`]) and
//! when each sample reached the microphone ([`crate::microphone::Taken`]); where it lands is decided by
//! [`rveg_engine::voice_over`].

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::{Receiver, TryRecvError, channel};
use std::time::{Duration, Instant};

use eframe::egui::{self, Align2, Color32, Rect, RichText, Sense, Stroke, StrokeKind, Ui, pos2, vec2};
use rveg_audio::recording::Clock;
use rveg_core::i18n::n_;
use rveg_core::{Time, tr};
use rveg_engine::runtime::Ahead;
use rveg_engine::voice_over::{self, Target, Turn};
use rveg_engine::edit::{self, Kind};
use rveg_engine::{Id, MediaSource, Project};

use crate::app::State;
use crate::keys::{self, Cmd};
use crate::microphone::{Made, Microphone, Source, Taken, Trouble};
use crate::playback::Playback;
use crate::{icons, outside, theme};

const HEIGHT: f32 = 30.0;
/// The end of what is stopped by hand is the noise of the key or of the mouse.
const KEY: f64 = 0.1;
/// The file goes on for that long: the end of a word that was cut is there.
const AFTER: Duration = Duration::from_millis(350);
/// Shorter than this, in seconds, nothing was said.
const LEAST: f64 = 0.2;
/// Of a loop that was stopped, the last turn is kept from this length, in seconds.
const TURN: f64 = 1.0;
/// Two clocks that are apart by less than this at the end, in seconds: nobody hears it.
const APART: f64 = 0.01;
/// The playback stopped for longer than this, in seconds: the voice may be late from there.
const STUMBLED: f64 = 0.06;
pub const COUNTS: [u32; 4] = [0, 3, 5, 10];

/// What was chosen in the bar, kept from one day to the next.
#[derive(Clone, Debug, PartialEq)]
pub struct Settings {
    /// How the system calls the microphone. `None`: the default one.
    pub microphone: Option<String>,
    /// Seconds.
    pub count: u32,
    /// The montage is heard meanwhile.
    pub hear: bool,
    pub clean: bool,
    /// How late the microphone is, in milliseconds.
    pub delay: i32,
}

impl Default for Settings {
    fn default() -> Self {
        Settings { microphone: None, count: 3, hear: true, clean: false, delay: 0 }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Stage {
    /// For the microphone.
    Waiting,
    Counting,
    Speaking,
    /// The last words are on their way.
    Ending,
}

/// One time through it.
struct Pass {
    /// Of the playback ([`Playback::generation`]).
    generation: u64,
    to: Time,
    /// When each second of the timeline was heard.
    heard: Clock,
}

impl Pass {
    /// Of the playback that has just started.
    fn new(playback: &Playback, from: Time) -> Pass {
        Pass { generation: playback.generation(), to: from, heard: Clock::default() }
    }
}

struct Voice {
    stage: Stage,
    from: Time,
    until: Option<Time>,
    target: Target,
    timeline: Option<Id>,
    path: PathBuf,
    count: f64,
    /// When the countdown started.
    since: Option<Instant>,
    passes: Vec<Pass>,
    /// What went wrong meanwhile.
    note: Option<String>,
    /// It has been shown on the timeline.
    seen: bool,
    /// The microphone is told to stop then.
    ends: Option<Instant>,
}

impl Voice {
    /// Seconds left before it starts.
    fn left(&self, playback: &Playback) -> f64 {
        if playback.is_playing() { (self.from - playback.position()).seconds() } else { self.count - self.since.map_or(0.0, |s| s.elapsed().as_secs_f64()) }
    }
}

/// What was recorded, being opened.
struct Landing {
    path: PathBuf,
    turns: Vec<Turn>,
    speed: f64,
    target: Target,
    until: Option<Time>,
    timeline: Option<Id>,
    note: Option<String>,
    opened: Receiver<Ahead>,
    ready: Option<Ahead>,
}

/// What is being said, for the timeline.
pub struct Live {
    pub track: Option<Id>,
    /// The interface sees it for the first time.
    pub begins: bool,
    from: Time,
    to: Time,
    /// The loudest between two places. `None` during the countdown.
    look: Option<Box<dyn Fn(f64, f64) -> f32>>,
}

#[derive(Default)]
pub struct Recorder {
    pub open: bool,
    pub settings: Settings,
    /// In place of a real microphone.
    made: Option<Made>,
    mic: Option<Microphone>,
    /// A new track, whatever is selected.
    new_track: bool,
    /// The selection when that was said.
    selected: Option<(Kind, usize)>,
    voice: Option<Voice>,
    landing: Option<Landing>,
    clipped: Option<Instant>,
    listed: Option<Instant>,
    /// The project without what is being said again: its revision, and itself.
    without: Option<(u64, Arc<Project>)>,
}

impl Recorder {
    /// `made`: no real microphone is opened, ever.
    pub fn new(mut settings: Settings, made: bool) -> Recorder {
        if crate::robot::is_on() {
            // It would never wait.
            settings.count = 0;
        }
        Recorder { settings, made: (made || cfg!(test) || crate::robot::is_on()).then(Made::voice), ..Default::default() }
    }

    /// The countdown, or the recording, is under way.
    pub fn is_on(&self) -> bool {
        self.voice.is_some()
    }

    /// Something is on its way to the timeline.
    pub fn is_busy(&self) -> bool {
        self.voice.is_some() || self.landing.is_some()
    }

    pub fn show(&mut self) {
        self.open = true;
        if self.mic.is_none() {
            let mut made = self.made.clone();
            if let Some(m) = made.as_mut().filter(|_| crate::robot::is_on() && crate::playback::clock() % 3 == 0) {
                // What a robot meets, now and then.
                m.unplugged = Some(5.0);
            }
            self.mic = Some(Microphone::open(made.map_or_else(|| Source::Real(self.settings.microphone.clone()), Source::Made)));
            self.clipped = None;
        }
    }

    /// The bar opens or closes. What was being said is kept.
    pub fn switch(&mut self, st: &mut State, playback: &mut Playback) {
        if self.open {
            self.stop(st, playback);
            self.open = false;
        } else {
            self.show();
        }
    }

    /// Another microphone, or the same one tried again.
    fn change(&mut self, microphone: Option<String>) {
        self.settings.microphone = microphone;
        self.mic = None;
        self.show();
    }

    /// The track it goes to: the one selected, otherwise that of the voices. `None`: a new one.
    fn track(&self, st: &State) -> Option<Id> {
        let p = &st.doc.project;
        let selected = st.selected_track.filter(|t| t.0 == Kind::Audio).and_then(|t| p.audio_tracks.get(t.1)).map(|t| t.id);
        if self.new_track && self.selected == st.selected_track { None } else { selected.or_else(|| voice_over::own_track(p)) }
    }

    /// Starts, or stops and keeps what was said; while it counts down, gives up.
    pub fn press(&mut self, st: &mut State, playback: &mut Playback) {
        if self.voice.is_some() {
            self.stop(st, playback);
        } else if !self.open {
            self.show();
            st.status = tr!("The microphone is ready: {key} starts the recording at the playhead", key = keys::said(Cmd::Record));
        } else if self.landing.is_none() {
            self.start(st, playback);
        }
    }

    fn start(&mut self, st: &mut State, playback: &mut Playback) {
        playback.stop();
        let (from, until) = span(st);
        let path = match new_file(st.doc.path.as_deref()) {
            Ok(path) => path,
            Err(e) => {
                st.status = Trouble::Disk(e).text();
                return;
            }
        };
        self.show();
        let target = voice_over::aim(&st.doc.project, self.track(st), from);
        self.without = None;
        self.voice = Some(Voice { stage: Stage::Waiting, from, until, target, timeline: st.doc.project.open_timeline, path, count: f64::from(self.settings.count), since: None, passes: Vec::new(), note: None, seen: false, ends: None });
        st.source.shown = false;
        st.status = tr!("Get ready to speak").into();
        self.settle_cursor(st, from);
    }

    fn settle_cursor(&self, st: &mut State, at: Time) {
        (st.cursor, st.cursor_moved) = (at, false);
    }

    /// Where it is said again, the project as it is heard meanwhile.
    fn heard(&mut self, project: Arc<Project>, revision: u64) -> Arc<Project> {
        let Some((v, again)) = self.voice.as_ref().and_then(|v| Some((v, v.target.again?))) else { return project };
        if self.without.as_ref().is_none_or(|w| w.0 != revision) {
            self.without = Some((revision, Arc::new(voice_over::meanwhile(&project, again, v.from, v.until))));
        }
        self.without.as_ref().map_or(project, |w| w.1.clone())
    }

    /// Ends it, and keeps what was said. During the countdown, nothing was.
    pub fn stop(&mut self, st: &mut State, playback: &mut Playback) {
        let Some(v) = &mut self.voice else { return };
        match v.stage {
            Stage::Waiting | Stage::Counting => self.forget(st, playback),
            Stage::Speaking => {
                let to = playback.position() - Time::from_seconds(KEY);
                if let Some(pass) = v.passes.last_mut() {
                    pass.to = to;
                }
                let stays = keys::play() == Cmd::PlayPause;
                self.end(st, playback, if stays { playback.position() } else { Time::ZERO }, stays);
            }
            Stage::Ending => {}
        }
    }

    fn end(&mut self, st: &mut State, playback: &mut Playback, at: Time, stays: bool) {
        let Some(v) = &mut self.voice else { return };
        playback.stop();
        playback.silence(false);
        (v.stage, v.ends) = (Stage::Ending, Some(Instant::now() + AFTER));
        let from = v.from;
        self.settle_cursor(st, if stays { at } else { from });
    }

    /// Gives up: nothing is left of it.
    pub fn forget(&mut self, st: &mut State, playback: &mut Playback) {
        if let Some(v) = self.voice.take() {
            playback.stop();
            playback.silence(false);
            if let Some(mic) = &self.mic {
                mic.forget();
            }
            self.settle_cursor(st, v.from);
            st.status = tr!("Recording canceled").into();
        }
    }

    /// Another project: what was said stays in its file.
    pub fn elsewhere(&mut self) {
        if self.voice.take().is_some() {
            if let Some(mic) = &self.mic {
                mic.stop();
            }
        }
        (self.landing, self.without) = (None, None);
    }

    /// One frame of it, in place of the ordinary playback.
    pub fn tick(&mut self, st: &mut State, playback: &mut Playback, loops: bool, project: Arc<Project>, revision: u64) {
        let project = self.heard(project, revision);
        playback.update(project, st.rt.clone());
        let Some(mic) = &self.mic else { return self.voice = None };
        // One of a recording that was given up may still come.
        let taken = mic.taken().filter(|t| t.path.as_os_str().is_empty() || self.voice.as_ref().is_some_and(|v| v.path == t.path));
        if let Some(taken) = taken {
            return self.receive(st, playback, taken);
        }
        let Some(v) = &mut self.voice else { return };
        // The place where the mouse clicks waits until it is over.
        st.cursor_moved = false;
        match v.stage {
            Stage::Waiting => {
                if let Some(trouble) = mic.trouble() {
                    st.status = trouble.text();
                    self.voice = None;
                } else if mic.is_ready() {
                    mic.record(&v.path);
                    v.stage = Stage::Counting;
                }
            }
            Stage::Counting => {
                // It already hears.
                if v.since.is_none() && mic.hears() {
                    v.since = Some(Instant::now());
                }
                let Some(since) = v.since else { return st.cursor = v.from };
                let lead = v.count.min(v.from.seconds());
                let from = v.from - Time::from_seconds(lead);
                if !playback.is_playing() {
                    st.cursor = from;
                    if since.elapsed().as_secs_f64() >= v.count - lead {
                        playback.silence(!self.settings.hear);
                        playback.play(from);
                        v.passes.push(Pass::new(playback, v.from));
                    }
                }
                self.follow(st, playback, loops);
            }
            // Something else stopped it.
            Stage::Speaking if !playback.is_playing() => self.end(st, playback, Time::ZERO, false),
            Stage::Speaking => self.follow(st, playback, loops),
            Stage::Ending => {
                if v.ends.take_if(|e| *e <= Instant::now()).is_some() {
                    mic.stop();
                }
            }
        }
    }

    /// The playback goes on: where it is, and when that is heard.
    fn follow(&mut self, st: &mut State, playback: &mut Playback, loops: bool) {
        let Some(v) = self.voice.as_mut().filter(|_| playback.is_playing()) else { return };
        let at = playback.position();
        let Some(pass) = v.passes.last_mut() else { return };
        if pass.generation != playback.generation() {
            // Another sound card in the place of one that is gone. What is said from there on would not be in its place.
            if v.stage == Stage::Speaking {
                v.note = Some(tr!("{trouble}: what was said until then is kept", trouble = tr!("The sound card has changed")));
                return self.end(st, playback, Time::ZERO, false);
            }
            *pass = Pass::new(playback, v.from);
        }
        if let Some(s) = playback.sounding() {
            pass.heard.note(s.place, s.at);
        }
        if at >= v.from && v.stage == Stage::Counting {
            v.stage = Stage::Speaking;
            st.status = tr!("Recording").into();
        }
        let end = v.until.filter(|u| at >= *u);
        if let Some(pass) = v.passes.last_mut() {
            pass.to = end.unwrap_or(at);
        }
        st.cursor = end.unwrap_or(at);
        if end.is_some() {
            if loops {
                playback.play(v.from);
                v.passes.push(Pass::new(playback, v.from));
            } else {
                self.end(st, playback, Time::ZERO, false);
            }
        }
    }

    /// The file is written.
    fn receive(&mut self, st: &mut State, playback: &mut Playback, taken: Taken) {
        let Some(mut v) = self.voice.take() else { return };
        if v.stage != Stage::Ending {
            // It stopped by itself.
            playback.stop();
            playback.silence(false);
            self.settle_cursor(st, v.from);
        }
        self.without = None;
        if v.passes.len() > 1 && v.passes.last().is_some_and(|p| (p.to - v.from).seconds() < TURN) {
            v.passes.pop();
        }
        let (turns, speed) = placed(&v.passes, v.from, &taken, self.settings.delay);
        let trouble = taken.broke.as_ref().map(Trouble::text);
        if turns.is_empty() || taken.silent {
            if taken.frames > 0 || taken.path.exists() {
                // Its silence.
                let _ = std::fs::remove_file(&taken.path);
            }
            st.status = trouble.unwrap_or_else(|| if taken.silent && !turns.is_empty() { tr!("Nothing was heard: the microphone may be turned off, by a button on it or in the settings of the system") } else { tr!("Nothing was recorded") }.into());
            return;
        }
        let stumbled = v.passes.iter().any(|p| p.heard.stopped(1.0) > STUMBLED);
        let note = trouble.map(|t| tr!("{trouble}: what was said until then is kept", trouble = t));
        let note = note.or(v.note).or_else(|| stumbled.then(|| tr!("Playback stopped for a moment while you were speaking: check that the voice is in its place from there").into()));
        let (tx, opened) = channel();
        let (rt, settings, path) = (st.rt.clone(), st.doc.project.settings.clone(), taken.path.clone());
        std::thread::spawn(move || {
            let _ = tx.send(rt.open_ahead(&MediaSource::File { path }, Default::default(), &settings));
        });
        self.landing = Some(Landing { path: taken.path, turns, speed, target: v.target, until: v.until, timeline: v.timeline, note, opened, ready: None });
    }

    /// The voice, once its file is open, goes on the timeline. Returns its track.
    pub fn poll(&mut self, st: &mut State, ctx: &egui::Context) -> Option<usize> {
        if self.open && self.mic.is_some() {
            // How loud it is.
            ctx.request_repaint_after(Duration::from_millis(33));
        }
        if self.voice.is_some() {
            ctx.request_repaint();
        } else if !self.open {
            // Turned off once what was said is in its file.
            self.mic = None;
        }
        let landing = self.landing.as_mut()?;
        if landing.ready.is_none() {
            match landing.opened.try_recv() {
                Ok(ahead) => landing.ready = Some(ahead),
                Err(TryRecvError::Empty) => {
                    ctx.request_repaint_after(Duration::from_millis(15));
                    return None;
                }
                Err(TryRecvError::Disconnected) => {
                    st.status = tr!("The voice could not be opened: it is in {path}", path = landing.path.display());
                    self.landing = None;
                    return None;
                }
            }
        }
        // Not in the middle of a gesture.
        if crate::windows::any_down(ctx) || st.doc.is_live() {
            return None;
        }
        let landing = self.landing.take()?;
        self.land(st, landing)
    }

    fn land(&mut self, st: &mut State, landing: Landing) -> Option<usize> {
        // On the timeline it was said on.
        let p = &st.doc.project;
        let first = || p.timeline_names().iter().map(|t| t.0).min();
        if let Some(there) = landing.timeline.or_else(first).filter(|t| p.open_timeline != Some(*t) && p.is_timeline(*t)) {
            crate::timelines_ui::open(st, there);
        }
        let Landing { path, turns, speed, target, until, note, ready, .. } = landing;
        let name = path.file_stem().map_or_else(|| tr!("Voice").to_owned(), |n| n.to_string_lossy().into_owned());
        st.doc.checkpoint(n_("Change"));
        let before = st.doc.project.clone();
        let source = MediaSource::File { path: st.as_written(path.clone()) };
        let media = st.doc.project.add_media(&name, source);
        st.doc.project.media.iter_mut().filter(|m| m.id == media).for_each(|m| m.recorded = true);
        let mut rt = (*st.rt).clone();
        rt.adopt(media, ready?);
        st.rt = Arc::new(rt);
        st.doc.touch();
        st.sync_runtime();
        let rt = st.rt.clone();
        if let Some(e) = rt.error(media) {
            st.doc.project = before;
            st.doc.touch();
            st.status = tr!("{name}: {error}", name = path.display(), error = e);
            return None;
        }
        let landed = voice_over::land(&mut st.doc.project, &rt, media, &turns, target, until, speed);
        let clean = self.settings.clean;
        if let Some(e) = landed.filter(|l| clean && !l.take).and_then(|l| edit::audio_event_mut(&mut st.doc.project, l.clip)) {
            crate::voice_ui::clean(&mut e.fx, true);
        }
        st.doc.commit(n_("Record a voice"), before);
        let landed = landed?;
        st.selection = vec![landed.clip];
        st.selected_track = Some((Kind::Audio, landed.track));
        self.new_track = false;
        let track = st.doc.project.audio_tracks.get(landed.track).map_or("", |t| t.name.as_str());
        st.status = note.unwrap_or_else(|| {
            if landed.take || turns.len() > 1 {
                let n = rveg_engine::takes::list(&st.doc.project, landed.clip).len();
                tr!("“{name}” recorded: the clip has {n} takes, choose one in its menu", name = name, n = n)
            } else {
                tr!("“{name}” recorded on “{track}”", name = name, track = track)
            }
        });
        Some(landed.track)
    }

    /// What is being said, to be drawn on the tracks.
    pub fn live(&mut self) -> Option<Live> {
        let v = self.voice.as_mut()?;
        let speaks = matches!(v.stage, Stage::Speaking | Stage::Ending);
        let line = v.passes.last().filter(|_| speaks).and_then(|p| p.heard.line(1.0));
        let look = line.zip(self.mic.as_ref()).map(|(line, mic)| {
            let ear = mic.ear();
            Box::new(move |a: f64, b: f64| ear.loudest(line.at(a), line.at(b))) as Box<dyn Fn(f64, f64) -> f32>
        });
        let to = v.passes.last().map_or(v.from, |p| p.to.max(v.from));
        Some(Live { track: v.target.track, begins: !std::mem::replace(&mut v.seen, true), from: v.from, to, look })
    }

    // ---- What is shown --------------------------------------------------------------------------

    /// The bar, above the tracks, while it is open.
    pub fn bar(&mut self, ui: &mut Ui, st: &mut State, playback: &mut Playback) {
        if !self.open {
            return;
        }
        self.show();
        let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), HEIGHT), Sense::hover());
        ui.painter().rect_filled(rect, 0.0, theme::BAR);
        ui.painter().rect_filled(Rect::from_min_max(pos2(rect.left(), rect.bottom() - 1.0), rect.max), 0.0, theme::BG);
        let mut inner = ui.new_child(egui::UiBuilder::new().id_salt("record").max_rect(rect.shrink2(vec2(6.0, 3.0))).layout(egui::Layout::left_to_right(egui::Align::Center)));
        let ui = &mut inner;
        ui.spacing_mut().item_spacing.x = 6.0;

        let on = self.voice.is_some();
        let trouble = self.mic.as_ref().and_then(Microphone::trouble);
        let (icon, text) = if on { (icons::STOP, tr!("Stop")) } else { (icons::RECORD, tr!("Record")) };
        let button = egui::Button::new(RichText::new(icons::with(icon, text)).color(theme::BRIGHT)).fill(theme::MUTE).min_size(vec2(96.0, theme::ROW));
        let tip = if on {
            keys::with_key(tr!("Stops here and keeps what was said"), Cmd::Record)
        } else {
            keys::with_key(tr!("Records your voice at the playhead while the project plays. In a region: from its start to its end; looped, each turn is a take. Again from the start of a voice: another take of it"), Cmd::Record)
        };
        if ui.add_enabled(on || (trouble.is_none() && self.landing.is_none()), button).on_hover_text(tip).clicked() {
            self.press(st, playback);
        }
        ui.add_enabled_ui(!on, |ui| self.microphones(ui));
        match trouble {
            Some(t) => {
                let refused = t == Trouble::Refused;
                ui.label(RichText::new(icons::with(icons::WARNING, t.text())).color(theme::WARN));
                if refused && ui.button(tr!("Allow it…")).on_hover_text(tr!("Opens the settings of Windows: turn on the access to the microphone, for desktop apps too")).clicked() {
                    outside::microphone_settings();
                }
                if ui.button(tr!("Try again")).clicked() {
                    self.change(self.settings.microphone.clone());
                }
            }
            None => self.meter(ui),
        }
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if theme::tool(ui, icons::CLOSE, tr!("Close: the microphone is turned off")).clicked() {
                self.switch(st, playback);
            }
            self.more(ui, st);
            ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                ui.add_enabled_ui(!on, |ui| {
                    ui.add_space(4.0);
                    self.countdown(ui);
                    self.tracks(ui, st);
                });
                let mut hear = self.settings.hear;
                if theme::toggle(ui, icons::HEADPHONES, hear, tr!("Hear the project while you speak: with headphones, otherwise the microphone hears it too. Off: the speakers are silent")).clicked() {
                    hear = !hear;
                    self.settings.hear = hear;
                    playback.silence(on && !hear);
                }
                if theme::toggle(ui, icons::WAND, self.settings.clean, tr!("Clean the voice: hiss, a fan, a keyboard go away behind it. It is an effect of the clip, that can be taken off later")).clicked() {
                    self.settings.clean ^= true;
                }
            });
        });
    }

    fn microphones(&mut self, ui: &mut Ui) {
        let Some(mic) = &self.mic else { return };
        let name = mic.name().unwrap_or_else(|| if mic.trouble().is_some() { tr!("Microphone") } else { tr!("Opening…") }.into());
        let mut chosen = None;
        let shown = theme::combo("microphone").width(190.0).selected_text(RichText::new(name)).truncate().show_ui(ui, |ui| {
            let again = self.listed.is_none_or(|t| t.elapsed() > Duration::from_secs(2));
            if again {
                self.listed = Some(Instant::now());
            }
            if ui.selectable_label(self.settings.microphone.is_none(), tr!("Default microphone")).clicked() {
                chosen = Some(None);
            }
            for (id, name) in mic.list(again) {
                if ui.selectable_label(self.settings.microphone.as_ref() == Some(&id), name).clicked() {
                    chosen = Some(Some(id));
                }
            }
        });
        shown.response.on_hover_text(tr!("The microphone. It is only on while this bar is open"));
        if let Some(id) = chosen {
            self.change(id);
        }
    }

    /// How loud the microphone is, from −60 dB to the most a file holds.
    fn meter(&mut self, ui: &mut Ui) {
        let Some(mic) = &self.mic else { return };
        let level = mic.level();
        if level >= 0.99 {
            self.clipped = Some(Instant::now());
        }
        let clipped = self.clipped.is_some_and(|t| t.elapsed() < Duration::from_secs(2));
        let (rect, resp) = ui.allocate_exact_size(vec2(130.0, 12.0), Sense::hover());
        let place = |db: f32| rect.left() + 1.0 + (rect.width() - 2.0) * ((db + 60.0) / 60.0).clamp(0.0, 1.0);
        let p = ui.painter();
        p.rect(rect, theme::ROUND, theme::FIELD, Stroke::new(1.0, theme::LINE), StrokeKind::Inside);
        let end = place(rveg_audio::gain_to_db(level));
        for (from, to, color) in [(-60.0, -12.0, theme::GOOD), (-12.0, -3.0, theme::WARN), (-3.0, 0.0, theme::BAD)] {
            let (a, b) = (place(from), place(to).min(end));
            if b > a {
                p.rect_filled(Rect::from_x_y_ranges(a..=b, rect.top() + 2.0..=rect.bottom() - 2.0), 0.0, color);
            }
        }
        for db in [-48.0, -36.0, -24.0, -12.0] {
            theme::vline(p, place(db), (rect.top() + 2.0..=rect.bottom() - 2.0).into(), 1.0, theme::FIELD);
        }
        resp.on_hover_text(tr!("How loud your voice is: up to about two thirds is right. In the red, it is distorted: speak further away, or lower the microphone in the settings of the system"));
        let said = if mic.is_muted() { Some(tr!("Nothing is heard")) } else { clipped.then(|| tr!("Too loud")) };
        if let Some(said) = said {
            ui.label(RichText::new(said).font(theme::font(theme::SMALL)).color(if clipped { theme::BAD } else { theme::WARN }));
        }
    }

    fn countdown(&mut self, ui: &mut Ui) {
        let text = |n: u32| if n == 0 { tr!("At once").to_owned() } else { tr!("In {n} s", n = n) };
        let shown = theme::combo("countdown").width(74.0).selected_text(text(self.settings.count)).show_ui(ui, |ui| {
            for n in COUNTS {
                ui.selectable_value(&mut self.settings.count, n, text(n));
            }
        });
        shown.response.on_hover_text(tr!("The countdown, on the picture. What comes before plays meanwhile"));
    }

    fn tracks(&mut self, ui: &mut Ui, st: &mut State) {
        // Where it really goes: something may be in its way.
        let track = voice_over::aim(&st.doc.project, self.track(st), span(st).0).track;
        let name = |id: Id| st.doc.project.audio_tracks.iter().find(|t| t.id == id).map(|t| t.name.clone());
        let mut chosen = None;
        let shown = theme::combo("voice track").width(120.0).selected_text(track.and_then(name).unwrap_or_else(|| tr!("New track").into())).truncate().show_ui(ui, |ui| {
            if ui.selectable_label(track.is_none(), tr!("New track")).clicked() {
                chosen = Some(None);
            }
            for (i, t) in st.doc.project.audio_tracks.iter().enumerate() {
                if ui.selectable_label(track == Some(t.id), format!("{}  {}", i + 1, t.name)).clicked() {
                    chosen = Some(Some(i));
                }
            }
        });
        shown.response.on_hover_text(tr!("The track of your voice. Where something is in its way, it goes to another one: nothing is ever covered"));
        if let Some(track) = chosen {
            self.new_track = track.is_none();
            if let Some(i) = track {
                st.selected_track = Some((Kind::Audio, i));
            }
            self.selected = st.selected_track;
        }
    }

    fn more(&mut self, ui: &mut Ui, st: &State) {
        theme::menu(ui, icons::OPTIONS, tr!("More settings"), |ui| {
            ui.horizontal(|ui| {
                ui.label(tr!("The microphone is late by"));
                ui.add(egui::DragValue::new(&mut self.settings.delay).range(-500..=1000).speed(1.0).suffix(format!(" {}", tr!("ms"))));
            })
            .response
            .on_hover_text(tr!("Voices are put where you said them by themselves. Some wireless microphones and some programs that change the voice are late without saying so: if yours always lands too late, write here by how much"));
            ui.separator();
            if ui.button(tr!("Show the folder of the recordings")).clicked() {
                let last = st.doc.project.media.iter().rev().find(|m| m.recorded).and_then(|m| match &m.source {
                    MediaSource::File { path } => Some(path.clone()),
                    _ => None,
                });
                let last = last.map(|p| if p.is_relative() { st.doc.path.as_deref().and_then(Path::parent).map_or(p.clone(), |d| d.join(&p)) } else { p });
                outside::show_in_explorer(&last.unwrap_or_else(|| folders(st.doc.path.as_deref()).into_iter().next().unwrap_or_default()));
                ui.close();
            }
        });
    }

    /// The countdown, then how long it has been recording, over the picture, which is in `area`.
    pub fn overlay(&self, ui: &Ui, area: Rect, playback: &Playback) {
        let Some(v) = &self.voice else { return };
        let painter = ui.painter_at(area);
        match v.stage {
            Stage::Waiting => plate(&painter, area, "…", tr!("Opening the microphone")),
            Stage::Counting => {
                let left = v.left(playback).ceil().max(1.0);
                plate(&painter, area, &format!("{left:.0}"), tr!("Get ready to speak"));
            }
            Stage::Speaking | Stage::Ending => {
                let text = icons::with(icons::RECORD, told(v.passes.last().map_or(Time::ZERO, |p| p.to - v.from)));
                let galley = painter.layout_no_wrap(text, theme::digits(15.0), theme::BRIGHT);
                let rect = Align2::CENTER_TOP.anchor_size(area.center_top() + vec2(0.0, 10.0), galley.size() + vec2(18.0, 8.0));
                painter.rect_filled(rect, theme::ROUND, theme::MUTE);
                painter.galley(rect.min + vec2(9.0, 4.0), galley, theme::BRIGHT);
            }
        }
    }
}

/// Where a recording would start, and end by itself: over the region the cursor is in, otherwise from the cursor.
fn span(st: &State) -> (Time, Option<Time>) {
    let region = st.region.filter(|(a, b)| st.cursor >= *a && st.cursor < *b);
    (region.map_or(st.cursor, |r| r.0).max(Time::ZERO), region.map(|r| r.1))
}

/// Minutes and seconds.
fn told(t: Time) -> String {
    let s = t.seconds().max(0.0) as u64;
    format!("{}:{:02}", s / 60, s % 60)
}

/// A number to be seen from afar, and what it is about.
fn plate(painter: &egui::Painter, area: Rect, number: &str, text: &str) {
    let tall = (area.height() * 0.34).clamp(60.0, 170.0);
    let number = painter.layout_no_wrap(number.to_owned(), theme::digits(tall), theme::BRIGHT);
    let text = painter.layout_no_wrap(text.to_owned(), theme::font(14.0), theme::TEXT);
    let size = vec2((number.size().x + tall * 0.5).max(text.size().x + 40.0), number.size().y + text.size().y + 16.0);
    let rect = Rect::from_center_size(area.center(), size);
    painter.rect(rect, theme::ROUND, Color32::from_black_alpha(190), Stroke::new(2.0, theme::MUTE), StrokeKind::Inside);
    painter.galley(pos2(rect.center().x - number.size().x / 2.0, rect.top() + 4.0), number.clone(), theme::BRIGHT);
    painter.galley(pos2(rect.center().x - text.size().x / 2.0, rect.top() + 4.0 + number.size().y), text, theme::TEXT);
}

impl Live {
    /// Draws it in the lane `lane`, whose times are where `x_of` says.
    pub fn paint(&self, painter: &egui::Painter, lane: Rect, x_of: impl Fn(f64) -> f32) {
        let (from, to) = (self.from.seconds(), self.to.seconds());
        let (left, right) = (x_of(from), x_of(to).max(x_of(from) + 2.0));
        let rect = Rect::from_min_max(pos2(left, lane.top() + 1.0), pos2(right, lane.bottom() - 2.0));
        painter.rect(rect, theme::ROUND, theme::MUTE.gamma_multiply(0.45), Stroke::new(1.0, theme::MUTE), StrokeKind::Inside);
        let text = match (&self.look, self.track) {
            (None, _) => tr!("Your voice starts here"),
            (_, None) => tr!("Recording, on a new track"),
            _ => tr!("Recording"),
        };
        let badge = || theme::badge(&painter.with_clip_rect(lane), rect.left_top() + vec2(4.0, 4.0), Align2::LEFT_TOP, &icons::with(icons::RECORD, text), theme::BRIGHT);
        let seen = rect.intersect(painter.clip_rect());
        let Some(look) = self.look.as_ref().filter(|_| seen.width() > 0.0 && to > from) else {
            badge();
            return;
        };
        let per_pixel = (to - from) / f64::from(right - left).max(1.0);
        let (middle, tall) = (rect.center().y, rect.height() * 0.46);
        for x in seen.left().floor() as i32..seen.right().ceil() as i32 {
            let at = from + f64::from(x as f32 - left) * per_pixel;
            let h = (look(at, at + per_pixel).min(1.0) * tall).max(0.5);
            theme::vline(painter, x as f32 + 0.5, (middle - h..=middle + h).into(), 1.0, theme::BRIGHT);
        }
        badge();
    }
}

/// Where in its file each time through it starts, and how many seconds of the file there are in one of the timeline.
fn placed(passes: &[Pass], from: Time, taken: &Taken, delay: i32) -> (Vec<Turn>, f64) {
    let rate = f64::from(taken.rate.max(1));
    let Some(mic) = taken.clock.line(1.0 / rate) else { return (Vec::new(), 1.0) };
    let lasts = taken.frames as f64 / rate;
    let mut turns = Vec::new();
    let mut speed: f64 = 1.0;
    for pass in passes {
        let Some(heard) = pass.heard.line(1.0) else { continue };
        let own = heard.pace / (mic.pace * rate);
        let at = mic.count(heard.at(from.seconds())) / rate + f64::from(delay) / 1000.0;
        // The file starts later, or ends sooner.
        let early = (-at).max(0.0);
        let from = from + Time::from_seconds(early);
        let to = pass.to.min(from + Time::from_seconds(lasts - at.max(0.0)));
        if (to - from).seconds() < LEAST {
            continue;
        }
        if ((own - 1.0) * (to - from).seconds()).abs() > APART {
            speed = own;
        }
        turns.push(Turn { from, to, at: Time::from_seconds(at.max(0.0)) });
    }
    (turns, speed)
}

/// Where the recordings of the project `path` go, in the order they are tried.
fn folders(path: Option<&Path>) -> Vec<PathBuf> {
    // A capture writes nothing in the folders of the user.
    if cfg!(test) {
        return vec![std::env::temp_dir().join(format!("rustyveg-recordings-{}-{:?}", std::process::id(), std::thread::current().id()))];
    }
    if std::env::var_os("RUSTYVEG_CAPTURE").is_some_and(|_| !crate::robot::is_on()) {
        return vec![std::env::temp_dir().join("rustyveg-recordings")];
    }
    let documents = outside::folder_for(None).join("Rustyveg").join("Recordings");
    path.map(|p| outside::folder_for(Some(p)).join("Recordings")).into_iter().chain([documents]).collect()
}

/// A name that no file has: nothing is made yet, but it can be.
fn new_file(project: Option<&Path>) -> Result<PathBuf, String> {
    let mut why = String::new();
    for folder in folders(project) {
        let there = folder.exists();
        let path = (1..).map(|n| folder.join(format!("{}.wav", tr!("Voice {n}", n = n)))).find(|p| !p.exists()).unwrap_or_default();
        match std::fs::create_dir_all(&folder).and_then(|()| crate::separate_ui::try_in(&path)) {
            Ok(()) => {
                if !there {
                    // The microphone makes it again: given up, no trace is left.
                    let _ = std::fs::remove_dir(&folder);
                }
                return Ok(path);
            }
            Err(e) => why = format!("{}: {e}", folder.display()),
        }
    }
    Err(why)
}

#[cfg(test)]
mod tests {
    use super::*;
    use rveg_audio::wav::decode_wav;
    use rveg_core::PluginRef;
    use rveg_engine::{AudioEvent, Document, takes};

    use crate::microphone::Shape;

    fn s(t: f64) -> Time {
        Time::from_seconds(t)
    }

    struct Bench {
        st: State,
        playback: Playback,
        recorder: Recorder,
        ctx: egui::Context,
        loops: bool,
        /// A place of the timeline, and when it was heard.
        heard: Vec<(f64, f64)>,
    }

    impl Bench {
        /// A click every half second of the clock comes in the microphone.
        fn new(count: u32) -> Bench {
            let mut p = Project::default();
            let tone = p.add_media("music", MediaSource::AudioGenerator { generator: PluginRef::new("rveg.gen.tone", Default::default()) });
            let id = p.new_id();
            p.add_audio_track("Music").add(AudioEvent::new(id, tone, s(0.0), s(30.0)));
            let mut st = State::new(Document::new(p));
            st.sync_runtime();
            let playback = Playback::new(Arc::new(st.doc.project.clone()), st.rt.clone());
            let mut recorder = Recorder::new(Settings { count, ..Default::default() }, true);
            recorder.made = Some(Made { shape: Shape { rate: 48_000, channels: 2 }, hear: Arc::new(|t| if t.rem_euclid(0.5) < 0.002 { 0.5 } else { 0.01 }), ..Made::voice() });
            Bench { st, playback, recorder, ctx: egui::Context::default(), loops: false, heard: Vec::new() }
        }

        fn frame(&mut self) {
            let (project, revision) = (Arc::new(self.st.doc.project.clone()), self.st.doc.revision());
            if self.recorder.is_on() {
                self.recorder.tick(&mut self.st, &mut self.playback, self.loops, project, revision);
                self.heard.extend(self.playback.sounding().map(|s| (s.place, s.at)));
            }
            self.recorder.poll(&mut self.st, &self.ctx);
            std::thread::sleep(Duration::from_millis(4));
        }

        fn until(&mut self, what: impl Fn(&Bench) -> bool) {
            let limit = Instant::now() + Duration::from_secs(20);
            while !what(self) {
                assert!(Instant::now() < limit, "nothing came: {}", self.st.status);
                self.frame();
            }
        }

        fn press(&mut self) {
            self.recorder.press(&mut self.st, &mut self.playback);
        }

        fn clip(&self) -> &AudioEvent {
            edit::audio_event(&self.st.doc.project, self.st.selection[0]).unwrap()
        }

        fn file(&self) -> PathBuf {
            match &self.st.doc.project.media_item(self.clip().media).unwrap().source {
                MediaSource::File { path } => path.clone(),
                other => panic!("{other:?}"),
            }
        }
    }

    fn speaks(b: &Bench) -> bool {
        b.recorder.voice.as_ref().is_some_and(|v| v.stage == Stage::Speaking)
    }

    impl Drop for Bench {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&folders(None)[0]);
        }
    }

    #[test]
    fn a_voice_is_where_it_was_said() {
        let mut b = Bench::new(1);
        b.st.cursor = s(0.4);
        b.press();
        assert!(b.recorder.open && !b.recorder.is_on(), "the microphone first");
        b.press();
        b.until(|b| b.playback.is_playing());
        assert!(b.st.cursor < s(0.4), "what comes before plays during the countdown");
        b.until(speaks);
        // A click elsewhere waits until it is over.
        b.st.set_cursor(s(12.0));
        b.frame();
        assert!(b.st.cursor < s(1.0));
        b.until(|b| b.st.cursor > s(1.6));
        let live = b.recorder.live().unwrap();
        assert_eq!((live.from, live.track), (s(0.4), None));
        let loud = live.look.unwrap()(0.8, 1.4);
        assert!(loud > 0.4, "{loud}");
        // (On a busy computer, a frame may come well after the instant waited for.)
        let stopped = b.st.cursor.seconds();
        b.press();
        assert!(!b.playback.is_playing() && b.st.cursor == s(0.4), "as Space does");
        b.until(|b| !b.recorder.is_busy());
        let p = &b.st.doc.project;
        assert_eq!((p.audio_tracks.len(), p.audio_tracks[1].name.as_str(), b.st.selected_track), (2, "Voice", Some((Kind::Audio, 1))));
        let clip = b.clip();
        assert_eq!(clip.start, s(0.4));
        assert!((clip.end().seconds() - (stopped - 0.1)).abs() < 0.1, "{} {stopped}", clip.end().seconds());
        assert!(p.media_item(clip.media).unwrap().recorded && clip.at_own_speed());
        // Each click is at the place that was heard when it was made.
        let sound = decode_wav(&std::fs::read(b.file()).unwrap()).unwrap();
        assert_eq!(sound.data.channels(), 1);
        let (place, at) = b.heard[b.heard.len() / 2];
        let mut clicks = 0;
        for k in (at * 2.0).ceil() as i64 - 6..(at * 2.0).ceil() as i64 + 6 {
            let t = place + k as f64 / 2.0 - at;
            if t < 0.45 || t > clip.end().seconds() - 0.05 {
                continue;
            }
            let i = clip.source_time(s(t) - clip.start).to_samples(48_000) as usize;
            let first = (i - 480..i + 480).find(|i| sound.data.channel(0)[*i] > 0.4).expect("a click");
            assert!((first as f64 - i as f64).abs() < 48.0, "{} samples", first as i64 - i as i64);
            clicks += 1;
        }
        assert!(clicks >= 2, "{clicks}");
        // It goes in one step, and comes back.
        assert_eq!(b.st.doc.history.labels().collect::<Vec<_>>(), ["Record a voice"]);
        // Said again: another take, the other one is not heard meanwhile.
        b.press();
        b.until(speaks);
        assert!(b.recorder.without.as_ref().is_some_and(|w| w.1.audio_tracks[1].events.is_empty()));
        b.until(|b| b.st.cursor > s(1.0));
        b.press();
        b.until(|b| !b.recorder.is_busy());
        assert_eq!((b.st.doc.project.audio_tracks[1].events.len(), takes::list(&b.st.doc.project, b.st.selection[0]).len()), (1, 2));
        // The bar closes: so does the microphone.
        b.recorder.switch(&mut b.st, &mut b.playback);
        b.frame();
        assert!(!b.recorder.open && b.recorder.mic.is_none());
    }

    #[test]
    fn a_sound_card_that_goes_away_ends_it() {
        let mut b = Bench::new(0);
        b.st.cursor = s(2.0);
        b.press();
        b.press();
        b.until(|b| b.st.cursor > s(3.0));
        // Another one: the playback starts again from where it was.
        let at = b.playback.position();
        b.playback.play(at);
        b.until(|b| !b.recorder.is_busy());
        assert!((b.clip().end() - at).seconds().abs() < 0.1 && b.st.status.contains("sound card"), "{:?} {}", b.clip().end(), b.st.status);
    }

    #[test]
    fn given_up_it_leaves_nothing() {
        let mut b = Bench::new(3);
        (b.st.cursor, b.recorder.open) = (s(8.0), true);
        b.recorder.show();
        b.press();
        b.until(|b| b.playback.is_playing());
        assert!(folders(None)[0].join("Voice 1.wav").exists() && b.st.cursor < s(5.5));
        b.press();
        assert!(!b.recorder.is_busy() && !b.playback.is_playing() && b.st.cursor == s(8.0));
        b.until(|_| !folders(None)[0].exists());
        assert_eq!((b.st.doc.project.media.len(), b.st.doc.history.len()), (1, 0));
    }

    #[test]
    fn a_region_that_loops_makes_takes() {
        let mut b = Bench::new(0);
        (b.st.region, b.st.cursor, b.loops) = (Some((s(2.0), s(3.2))), s(2.5), true);
        b.press();
        b.press();
        b.until(|b| b.recorder.voice.as_ref().is_some_and(|v| v.passes.len() == 3) && b.st.cursor > s(2.3));
        b.press();
        b.until(|b| !b.recorder.is_busy());
        let takes = takes::list(&b.st.doc.project, b.st.selection[0]);
        assert_eq!((b.clip().start, b.clip().end(), takes.len(), takes[1].playing), (s(2.0), s(3.2), 2, true), "the last turn was too short");
        assert!((takes[1].from - takes[0].from).seconds() > 1.15);
        // Without a loop, it stops by itself.
        b.loops = false;
        b.press();
        b.until(|b| !b.recorder.is_busy());
        assert_eq!((b.clip().end(), takes::list(&b.st.doc.project, b.st.selection[0]).len()), (s(3.2), 3));
    }

    #[test]
    fn a_microphone_that_is_unplugged_keeps_what_was_said() {
        let mut b = Bench::new(0);
        b.recorder.made.as_mut().unwrap().unplugged = Some(1.2);
        b.press();
        b.press();
        b.until(|b| b.recorder.is_on() && speaks(b));
        b.until(|b| !b.recorder.is_busy());
        assert!(b.clip().length > s(0.6) && b.st.status.contains("unplugged"), "{}", b.st.status);
        // It is not there any more: that is said, and nothing begins.
        let before = b.st.doc.project.clone();
        b.press();
        b.until(|b| !b.recorder.is_busy());
        assert_eq!(b.st.doc.project, before);
        // One that hears nothing leaves no clip.
        b.recorder.made = Some(Made { hear: Arc::new(|_| 0.0), ..Made::voice() });
        b.recorder.change(None);
        b.press();
        b.until(|b| b.st.cursor > s(1.0));
        b.press();
        b.until(|b| !b.recorder.is_busy());
        assert!(b.st.doc.project == before && b.st.status.contains("turned off"), "{}", b.st.status);
    }

    #[test]
    fn two_clocks_that_differ_stay_together() {
        // The montage is heard from the instant 10 on; the microphone, on since 7, is slow by 80 millionths.
        let clock = |from: f64, unit: f64, n: usize, step: f64| {
            let mut c = Clock::default();
            (0..n).for_each(|k| c.note(k as f64 * step, from + k as f64 * step * unit));
            c
        };
        let taken = |frames: u64| Taken { path: PathBuf::new(), rate: 48_000, frames, clock: clock(7.0, 1.00008 / 48_000.0, 60_000, 480.0), broke: None, silent: false };
        let pass = |to: f64| Pass { generation: 1, to: s(to), heard: clock(10.0, 1.0, 40_000, 0.016) };
        // The timeline starts at 0 when the instant is 10: 20 is heard at 30, 23 s after the start of the file.
        let (turns, speed) = placed(&[pass(620.0)], s(20.0), &taken(700 * 48_000), 0);
        assert!((turns[0].at.seconds() - 23.0 / 1.00008).abs() < 1e-4 && (speed - 1.0 / 1.00008).abs() < 1e-6, "{turns:?} {speed}");
        // Nobody hears it over a few seconds; a microphone that is late is put right.
        let (turns, speed) = placed(&[pass(30.0)], s(20.0), &taken(700 * 48_000), 150);
        assert!((turns[0].at.seconds() - 23.15).abs() < 0.003 && speed == 1.0);
        // The file starts after, or ends before.
        let (turns, _) = placed(&[pass(30.0)], s(0.0), &taken(20 * 48_000), -4000);
        assert!((turns[0].from.seconds() - 1.0).abs() < 0.001 && turns[0].at == Time::ZERO && (turns[0].to.seconds() - 21.0).abs() < 0.001, "{turns:?}");
        assert!(placed(&[pass(20.1)], s(20.0), &taken(700 * 48_000), 0).0.is_empty());
    }
}
