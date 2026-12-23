//! Automatic subtitles: a voice of the project is listened to on this computer, and its words are
//! laid as title clips on a track of their own ([`rveg_engine::speech`]). The model that writes the
//! speech down is downloaded once, when its button is clicked.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::mpsc::{Receiver, TryRecvError, channel};
use std::time::Duration;

use eframe::egui::{self, Align2, Color32, Pos2, Rect, Sense, pos2, vec2};
use rveg_core::i18n::{n_, tr};
use rveg_core::params::{ParamValue, Params};
use rveg_core::{PluginRef, Time, tr, trn};
use rveg_engine::edit::Kind;
use rveg_engine::speech::{self, Pace, Part, Said, Transcript, Unheard, Writing};
use rveg_engine::{AudioEvent, Id, MediaSource, Project, ProjectSettings, Runtime, edit};
use rveg_media::speech::{LANGUAGES, MODELS, Model};
use rveg_video::fx::{FX_PRESETS, FxContext};
use rveg_video::{Frame, Rgba};
use serde_json::{Value, json};

use crate::app::State;
use crate::{icons, theme, update, user_file};

/// The ready-made styles offered, among those of the titles.
const STYLES: [&str; 8] = [
    "fxpreset.subtitle",
    "fxpreset.caption_box",
    "fxpreset.title_karaoke",
    "fxpreset.title_word_captions",
    "fxpreset.caption_punchy",
    "fxpreset.caption_highlighter",
    "fxpreset.caption_neon",
    "fxpreset.caption_quiet",
];

const FILE: &str = "captions.json";
const WIDTH: f32 = 640.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Scope {
    Clips,
    Region,
    All,
}

/// What is asked for in the window.
#[derive(Clone, Debug, PartialEq)]
struct Wish {
    scope: Scope,
    /// The track of the voice.
    voice: Option<Id>,
    /// `None`: found by itself.
    language: Option<&'static str>,
    model: &'static str,
    /// A ready-made style, or "user:" and the name of one of the user's.
    style: String,
    pace: Pace,
    capitals: bool,
    punctuation: bool,
}

impl Default for Wish {
    fn default() -> Wish {
        Wish { scope: Scope::All, voice: None, language: None, model: MODELS[0].id, style: STYLES[0].to_owned(), pace: Pace::Lines, capitals: false, punctuation: true }
    }
}

const PACES: [(Pace, &str); 3] = [(Pace::Lines, "lines"), (Pace::Few, "few"), (Pace::Word, "word")];

impl Wish {
    fn text(&self) -> String {
        let pace = PACES.iter().find(|p| p.0 == self.pace).map(|p| p.1);
        json!({ "language": self.language, "model": self.model, "style": self.style, "pace": pace, "capitals": self.capitals, "punctuation": self.punctuation }).to_string()
    }

    fn read(&mut self, text: &str) {
        let Ok(v) = serde_json::from_str::<Value>(text) else { return };
        let word = |key: &str| v[key].as_str().unwrap_or_default();
        self.language = LANGUAGES.iter().map(|l| l.0).find(|l| *l == word("language"));
        self.model = MODELS.iter().map(|m| m.id).find(|m| *m == word("model")).unwrap_or(self.model);
        self.pace = PACES.iter().find(|p| p.1 == word("pace")).map_or(self.pace, |p| p.0);
        if !word("style").is_empty() {
            self.style = word("style").to_owned();
        }
        self.capitals = v["capitals"].as_bool().unwrap_or(self.capitals);
        self.punctuation = v["punctuation"].as_bool().unwrap_or(self.punctuation);
    }

    fn model(&self) -> &'static Model {
        MODELS.iter().find(|m| m.id == self.model).unwrap_or(&MODELS[0])
    }
}

/// A model on its way.
struct Download {
    model: &'static Model,
    /// The file being written.
    part: PathBuf,
    rx: Receiver<Result<(), String>>,
    stop: Arc<AtomicBool>,
}

/// What was heard in each part, with its language; or why nothing was.
type Heard = Result<Vec<(String, Vec<speech::Word>)>, String>;

/// A voice being listened to.
struct Listening {
    wish: Wish,
    /// The clips it is for, and the part of the timeline.
    clips: Vec<Id>,
    region: Option<(Time, Time)>,
    parts: Vec<Unheard>,
    rx: Receiver<Heard>,
    /// How far it is, in thousandths.
    done: Arc<AtomicU32>,
    stop: Arc<AtomicBool>,
}

impl Listening {
    fn fraction(&self) -> f32 {
        self.done.load(Ordering::Relaxed) as f32 / 1000.0
    }
}

#[derive(Default)]
pub struct Captions {
    open: bool,
    loaded: bool,
    wish: Wish,
    /// The clips the window was opened for.
    clips: Vec<Id>,
    download: Option<Download>,
    listening: Option<Listening>,
    problem: Option<String>,
    /// Everything heard since the editor was started, by file: undoing the subtitles does not make
    /// it listen again.
    heard: Vec<(PathBuf, Transcript)>,
    /// The subtitles made last: their track, and their clips.
    last: Option<(Id, Vec<Id>)>,
    replace: bool,
    /// The styles as drawn, and what for.
    pictures: HashMap<String, (egui::TextureHandle, u64)>,
}

impl Drop for Captions {
    fn drop(&mut self) {
        self.stop_listening();
        if let Some(d) = self.download.take() {
            d.stop.store(true, Ordering::Relaxed);
        }
    }
}

/// Where the models are; `None` during automated checks, unless `RUSTYVEG_MODELS` says where: the
/// robot, which clicks everywhere, must not download any.
fn folder() -> Option<PathBuf> {
    const PLACE: &str = "RUSTYVEG_MODELS";
    (!crate::robot::is_on() || std::env::var_os(PLACE).is_some()).then(|| crate::proxies::folder("models", PLACE))?
}

/// Whether FFmpeg can write speech down, asked once on a thread of its own: `None` meanwhile.
fn able(ctx: &egui::Context) -> Option<bool> {
    static ASKED: AtomicBool = AtomicBool::new(false);
    if !ASKED.swap(true, Ordering::Relaxed) {
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            rveg_media::speech::can_hear();
            ctx.request_repaint();
        });
    }
    rveg_media::speech::known_to_hear()
}

/// The words, in any language, that a track of voice is often called by.
const VOICES: [&str; 26] = [
    "mic", "voice", "voix", "voz", "vocal", "voce", "stimme", "mikro", "mikrofon", "głos", "ses", "comment", "komment", "narrat", "speech", "speak", "podcast", "interview", "голос", "микрофон", "マイク", "声", "마이크", "목소리", "麦克风", "语音",
];

/// The track the voice most likely is on, among those with one of `events` (all, if there are none).
fn guess(p: &Project, rt: &Runtime, events: &[Id]) -> Option<Id> {
    let solo = p.audio_tracks.iter().any(|t| t.solo);
    let score = |t: &rveg_engine::AudioTrack| {
        let names = |e: &AudioEvent| crate::clip_sounds::clip_name(p, rt, e);
        let called = |name: &str| VOICES.iter().any(|v| name.to_lowercase().contains(v));
        let named = called(&t.name) || t.events.iter().take(20).any(|e| called(&names(e)));
        let filmed = t.events.iter().any(|e| rt.has_video(e.media));
        (t.plays(solo), named, filmed)
    };
    let with = |t: &&rveg_engine::AudioTrack| !t.events.is_empty() && (events.is_empty() || t.events.iter().any(|e| events.contains(&e.id)));
    // The first of the best ones.
    p.audio_tracks.iter().rev().filter(with).max_by_key(|t| score(t)).map(|t| t.id)
}

fn style_of(key: &str, st: &State) -> Option<(String, Vec<PluginRef>)> {
    if let Some(preset) = FX_PRESETS.iter().find(|p| p.id == key) {
        return Some((tr(preset.name).to_owned(), preset.plugins()));
    }
    st.fx_library.shelf.presets().iter().find(|p| p.key() == key).map(|p| (p.name.clone(), p.chain.clone()))
}

fn is_title(chain: &[PluginRef]) -> bool {
    chain.iter().any(|f| f.plugin == rveg_engine::subtitles::TITLE)
}

impl Captions {
    /// Opens the window: for the clips `clips` if there are some, otherwise for the region or the
    /// whole project.
    pub fn show_for(&mut self, st: &mut State, clips: Vec<Id>) {
        if !std::mem::replace(&mut self.loaded, true) {
            self.replace = true;
            if let Some(text) = user_file::read(FILE) {
                self.wish.read(&text);
            }
        }
        st.fx_library.shelf.load();
        self.open = true;
        if self.listening.is_some() {
            return;
        }
        self.problem = None;
        let p = &st.doc.project;
        self.clips = edit::sounds_of(p, &clips);
        self.wish.scope = match st.region {
            _ if !self.clips.is_empty() => Scope::Clips,
            Some(_) => Scope::Region,
            None => Scope::All,
        };
        let there = |id: Id| p.audio_tracks.iter().any(|t| t.id == id && (self.clips.is_empty() || t.events.iter().any(|e| self.clips.contains(&e.id))));
        self.wish.voice = self.wish.voice.filter(|v| there(*v)).or_else(|| guess(p, &st.rt, &self.clips));
        if style_of(&self.wish.style, st).is_none() {
            self.wish.style = STYLES[0].to_owned();
        }
    }

    /// Automated checks: settings separated by commas, then `go` to start.
    pub fn automate(&mut self, st: &mut State, ctx: &egui::Context, text: &str) {
        for word in text.split(',').map(str::trim) {
            if let Some(p) = PACES.iter().find(|p| p.1 == word) {
                self.wish.pace = p.0;
            } else if let Some(m) = MODELS.iter().find(|m| m.id == word) {
                self.wish.model = m.id;
            } else if let Some(s) = STYLES.iter().find(|s| s.ends_with(&format!("_{word}")) || **s == format!("fxpreset.{word}")) {
                self.wish.style = (*s).to_owned();
            } else if word == "capitals" {
                self.wish.capitals = true;
            } else if word == "bare" {
                self.wish.punctuation = false;
            } else if word == "clips" {
                let clips = st.selection.clone();
                self.show_for(st, clips);
            } else if word == "open" {
                self.show_for(st, Vec::new());
            } else if word == "go" {
                self.start(st, ctx);
            }
        }
    }

    pub fn busy(&self) -> bool {
        self.listening.is_some()
    }

    fn stop_listening(&mut self) {
        if let Some(l) = self.listening.take() {
            l.stop.store(true, Ordering::Relaxed);
        }
    }

    /// Another project is opened: what was going on was for the clips of the last one. A model being
    /// downloaded goes on.
    pub fn elsewhere(&mut self) {
        self.stop_listening();
        (self.last, self.problem, self.wish.voice, self.open) = (None, None, None, false);
        self.clips.clear();
    }

    /// The clips of the voice that the wish is about.
    fn voice<'a>(&self, p: &'a Project, region: Option<(Time, Time)>) -> Vec<&'a AudioEvent> {
        let Some(track) = p.audio_tracks.iter().find(|t| Some(t.id) == self.wish.voice) else { return Vec::new() };
        let within = |e: &&AudioEvent| match self.wish.scope {
            Scope::All => true,
            Scope::Clips => self.clips.contains(&e.id),
            Scope::Region => region.is_some_and(|(a, b)| e.start < b && e.end() > a),
        };
        track.events.iter().filter(within).collect()
    }

    /// The project with all that was heard in its files.
    fn informed(&self, project: &Project) -> Project {
        let mut p = project.clone();
        for (path, t) in &self.heard {
            let of_file = |m: &&rveg_engine::MediaItem| matches!(&m.source, MediaSource::File { path: own } if own == path);
            let known = |m: &rveg_engine::MediaItem| m.transcripts.iter().any(|k| k.stream == t.stream && k.from <= t.from && k.to >= t.to);
            let missing: Vec<Id> = p.media.iter().filter(of_file).filter(|m| !known(m)).map(|m| m.id).collect();
            for id in missing {
                speech::learn(&mut p, id, t.clone());
            }
        }
        p
    }

    fn start(&mut self, st: &mut State, ctx: &egui::Context) {
        self.problem = None;
        user_file::save(FILE, &self.wish.text());
        let region = st.region.filter(|_| self.wish.scope == Scope::Region);
        let p = self.informed(&st.doc.project);
        let clips: Vec<AudioEvent> = self.voice(&p, region).into_iter().cloned().collect();
        let ids: Vec<Id> = clips.iter().map(|e| e.id).collect();
        // Of a clip at a constant speed, only what the region plays.
        let heard: Vec<AudioEvent> = clips.into_iter().map(|e| match region {
            Some((a, b)) if e.velocity.is_none() => {
                let (from, to) = (e.start.max(a), e.end().min(b));
                AudioEvent { take_offset: e.source_time(from - e.start), start: from, length: to - from, ..e }
            }
            _ => e,
        }).collect();
        let rt = &st.rt;
        let parts = speech::unheard(&p, &heard, self.wish.language, self.wish.model, |media, stream| {
            let sound = rt.sound(media, stream)?;
            Some(sound.duration().unwrap_or(Time::from_seconds(3600.0)))
        });
        let sounds: Vec<Part> = parts.iter().filter_map(|u| Some(Part { src: rt.sound(u.media, u.stream)?, from: u.from, to: u.to })).collect();
        let model = folder().and_then(|f| self.wish.model().in_folder(&f));
        let (tx, rx) = channel();
        let (done, stop) = (Arc::new(AtomicU32::new(0)), Arc::new(AtomicBool::new(false)));
        self.listening = Some(Listening { wish: self.wish.clone(), clips: ids, region, parts, rx, done: done.clone(), stop: stop.clone() });
        if sounds.is_empty() {
            let _ = tx.send(Ok(Vec::new()));
            return;
        }
        let Some(model) = model else {
            let _ = tx.send(Err(tr!("Download a model first").to_owned()));
            return;
        };
        let (language, ctx) = (self.wish.language, ctx.clone());
        let spawned = std::thread::Builder::new().name("speech".into()).spawn(move || {
            let far = |x: f32| {
                done.store((x * 1000.0) as u32, Ordering::Relaxed);
                ctx.request_repaint();
            };
            let _ = tx.send(speech::listen(&sounds, &model, language, &far, &stop));
            ctx.request_repaint();
        });
        if let Err(e) = spawned {
            self.listening = None;
            self.problem = Some(e.to_string());
        }
    }

    /// What was heard, laid on the timeline. The number of the new track.
    fn finish(&mut self, st: &mut State, l: Listening, found: Vec<(String, Vec<speech::Word>)>) -> Option<usize> {
        let path_of = |id: Id| match st.doc.project.media_item(id).map(|m| &m.source) {
            Some(MediaSource::File { path }) => Some(path.clone()),
            _ => None,
        };
        let mut generated = Vec::new();
        for (u, (language, words)) in l.parts.iter().zip(found) {
            let t = Transcript { stream: u.stream, language, model: l.wish.model.to_owned(), from: u.from, to: u.to, words };
            match path_of(u.media) {
                Some(path) => self.heard.push((path, t)),
                None => generated.push((u.media, t)),
            }
        }
        let mut p = self.informed(&st.doc.project);
        generated.into_iter().for_each(|(id, t)| speech::learn(&mut p, id, t));
        let events: Vec<&AudioEvent> = p.audio_tracks.iter().flat_map(|t| &t.events).filter(|e| l.clips.contains(&e.id)).collect();
        let mut words = speech::said_by(&p, events);
        if let Some((a, b)) = l.region {
            words.retain(|w| (a..b).contains(&(w.start + (w.end - w.start).scale(0.5))));
        }
        let style = style_of(&l.wish.style, st).or_else(|| style_of(STYLES[0], st)).map(|s| s.1).unwrap_or_default();
        let writing = Writing { style, pace: l.wish.pace, capitals: l.wish.capitals, punctuation: l.wish.punctuation };
        let list = writing.write(&words, &p.settings);
        if list.is_empty() {
            let text = tr!("No speech was heard there").to_owned();
            st.status.clone_from(&text);
            self.problem = Some(text);
            self.open = true;
            return None;
        }
        let heard: Vec<(Id, Vec<Transcript>)> = p.media.iter().filter(|m| !m.transcripts.is_empty()).map(|m| (m.id, m.transcripts.clone())).collect();
        let old = self.before(&st.doc.project).filter(|_| self.replace);
        let (picture, name) = (tr!("Title"), tr!("Subtitles"));
        let mut track = None;
        st.doc.edit(n_("Automatic subtitles"), |p| {
            for (id, t) in heard {
                if let Some(m) = p.media.iter_mut().find(|m| m.id == id) {
                    m.transcripts = t;
                }
            }
            let id = speech::place(p, &list, picture, name);
            // In the place of those they replace.
            if let Some(i) = old.and_then(|old| p.video_tracks.iter().position(|t| t.id == old)) {
                p.video_tracks.remove(i);
                let new = p.video_tracks.remove(0);
                p.video_tracks.insert(i - 1, new);
            }
            track = Some(id);
        });
        let (index, t) = st.doc.project.video_tracks.iter().enumerate().find(|(_, t)| Some(t.id) == track)?;
        self.last = Some((t.id, t.events.iter().map(|e| e.id).collect()));
        st.selection.clear();
        st.selected_track = Some((Kind::Video, index));
        st.status = trn!("{n} subtitle on its own track", "{n} subtitles on their own track", list.len());
        self.open = false;
        Some(index)
    }

    /// The track of the subtitles made last, if they are still there.
    fn before(&self, p: &Project) -> Option<Id> {
        let (track, clips) = self.last.as_ref()?;
        let t = p.video_tracks.iter().find(|t| t.id == *track)?;
        (!t.events.is_empty() && t.events.iter().all(|e| clips.contains(&e.id))).then_some(*track)
    }

    /// Follows what goes on in the background. Called at every frame; the video track of the
    /// subtitles that were just made.
    pub fn poll(&mut self, st: &mut State, ctx: &egui::Context) -> Option<usize> {
        if let Some(clips) = st.caption.take() {
            self.show_for(st, clips);
        }
        if let Some(d) = &self.download {
            match d.rx.try_recv() {
                Err(TryRecvError::Empty) => ctx.request_repaint_after(Duration::from_millis(100)),
                Err(TryRecvError::Disconnected) => self.download = None,
                Ok(Ok(())) => self.download = None,
                Ok(Err(e)) => {
                    self.problem = Some(tr!("The model could not be downloaded: {error}", error = e));
                    self.download = None;
                }
            }
        }
        let result = match self.listening.as_ref()?.rx.try_recv() {
            Err(TryRecvError::Empty) => {
                ctx.request_repaint_after(Duration::from_millis(100));
                return None;
            }
            Err(TryRecvError::Disconnected) => Err(tr!("the speech recognizer stopped").to_owned()),
            Ok(result) => result,
        };
        let l = self.listening.take()?;
        match result {
            Ok(found) => self.finish(st, l, found),
            Err(e) => {
                st.status = tr!("Automatic subtitles: {error}", error = e);
                self.problem = Some(e);
                self.open = true;
                None
            }
        }
    }

    /// In the bar at the bottom of the editor, while a voice is listened to and the window closed.
    pub fn progress(&mut self, ui: &mut egui::Ui) {
        let Some(l) = self.listening.as_ref().filter(|_| !self.open) else { return };
        let text = tr!("Subtitles: {percent}%", percent = format!("{:.0}", l.fraction() * 100.0));
        if theme::progress_chip(ui, &text, l.fraction()).on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
            self.open = true;
        }
    }

    pub fn show(&mut self, ctx: &egui::Context, st: &mut State) {
        if !self.open {
            return;
        }
        let (mut closed, mut start) = (false, false);
        let window = egui::Window::new(tr!("Automatic subtitles")).id(egui::Id::unique("captions")).title_bar(false).resizable(false).pivot(Align2::CENTER_CENTER).default_pos(ctx.viewport_rect().center());
        window.show(ctx, |ui| {
            ui.set_width(WIDTH);
            closed = theme::window_head(ui, icons::CAPTIONS, tr!("Automatic subtitles"), true);
            ui.add_enabled_ui(self.listening.is_none(), |ui| {
                self.settings(ui, st);
                ui.add_space(8.0);
                self.styles(ui, st);
            });
            start = self.footer(ui, st);
        });
        if start {
            self.start(st, ctx);
        }
        if closed {
            self.open = false;
        }
    }

    fn settings(&mut self, ui: &mut egui::Ui, st: &State) {
        let p = &st.doc.project;
        theme::grid(ui, "captions_grid", |ui| {
            theme::name(ui, tr!("Voice"));
            let label = |id: Option<Id>| p.audio_tracks.iter().position(|t| Some(t.id) == id).map_or_else(|| tr!("No sound").to_owned(), |i| track_label(p, &st.rt, i));
            theme::combo("captions_voice").selected_text(label(self.wish.voice)).width(300.0).truncate().show_ui(ui, |ui| {
                for t in p.audio_tracks.iter().filter(|t| !t.events.is_empty()) {
                    ui.selectable_value(&mut self.wish.voice, Some(t.id), label(Some(t.id)));
                }
            }).response.on_hover_text(tr!("The track on which someone speaks. With the microphone apart from the game, the words are understood better."));
            ui.end_row();

            theme::name(ui, tr!("Range"));
            let mut options = vec![(Scope::All, tr!("Whole project"), "")];
            if st.region.is_some() || self.wish.scope == Scope::Region {
                options.push((Scope::Region, tr!("Render region"), ""));
            }
            if !self.clips.is_empty() {
                options.push((Scope::Clips, tr!("Selected clips"), ""));
            }
            theme::choice(ui, &mut self.wish.scope, &options);
            ui.end_row();

            theme::name(ui, tr!("Language"));
            let name = |code: Option<&str>| LANGUAGES.iter().find(|l| Some(l.0) == code).map_or(tr!("Automatic"), |l| l.1);
            theme::combo("captions_language").selected_text(name(self.wish.language)).width(168.0).show_ui(ui, |ui| {
                for code in std::iter::once(None).chain(LANGUAGES.iter().map(|l| Some(l.0))) {
                    ui.selectable_value(&mut self.wish.language, code, name(code));
                }
            });
            ui.end_row();

            theme::name(ui, tr!("Model"));
            ui.horizontal(|ui| self.model(ui));
            ui.end_row();

            theme::name(ui, tr!("Show"));
            let paces = [
                (Pace::Lines, tr!("Sentences"), tr!("On two lines at most, cut where one breathes")),
                (Pace::Few, tr!("A few words"), tr!("One short line at a time, as in short videos")),
                (Pace::Word, tr!("Word by word"), tr!("Each word alone, when it is said")),
            ];
            theme::choice(ui, &mut self.wish.pace, &paces);
            ui.end_row();

            theme::name(ui, tr!("Text"));
            ui.horizontal(|ui| {
                ui.checkbox(&mut self.wish.capitals, tr!("Capitals"));
                ui.add_space(8.0);
                ui.checkbox(&mut self.wish.punctuation, tr!("Punctuation")).on_hover_text(tr!("Without it, only question and exclamation marks stay"));
            });
            ui.end_row();
        });
    }

    /// Which model writes the speech down, and its file: there, on its way, or to be downloaded.
    fn model(&mut self, ui: &mut egui::Ui) {
        ui.add_enabled_ui(self.download.is_none(), |ui| {
            let options = MODELS.each_ref().map(|m| (m.id, tr(m.name), tr(m.note)));
            theme::choice(ui, &mut self.wish.model, &options);
        });
        ui.add_space(6.0);
        if let Some(d) = &self.download {
            let have = std::fs::metadata(&d.part).map_or(0, |m| m.len());
            let share = have as f32 / d.model.bytes as f32;
            let mb = |b: u64| format!("{:.0}", b as f64 / 1e6);
            let text = if have >= d.model.bytes { tr!("Checking…").to_owned() } else { tr!("{done} of {size} MB", done = mb(have), size = mb(d.model.bytes)) };
            theme::progress_chip(ui, &text, share.min(1.0));
            if theme::tool(ui, icons::CLOSE, tr!("Stop. The download goes on from there next time.")).clicked() {
                d.stop.store(true, Ordering::Relaxed);
                self.download = None;
            }
            return;
        }
        let model = self.wish.model();
        let Some(folder) = folder() else { return };
        if let Some(path) = model.in_folder(&folder) {
            ui.label(theme::note(icons::with(icons::CHECK, tr!("Ready"))).color(theme::GOOD)).on_hover_text(path.display().to_string());
            return;
        }
        let size = format!("{:.0}", model.bytes as f64 / 1e6);
        let tip = tr!("Only once, from Hugging Face, into {folder}. The sound itself never leaves this computer.", folder = folder.display());
        if ui.button(icons::with(icons::DOWNLOAD, tr!("Download ({size} MB)", size = size))).on_hover_text(tip).clicked() {
            self.problem = None;
            let (tx, rx) = channel();
            let stop = Arc::new(AtomicBool::new(false));
            let part = folder.join(format!("{}.part", model.file));
            self.download = Some(Download { model, part, rx, stop: stop.clone() });
            let ctx = ui.ctx().clone();
            std::thread::spawn(move || {
                let _ = tx.send(update::fetch(&model.url(), &folder.join(model.file), model.bytes, model.sha256, false, &stop));
                ctx.request_repaint();
            });
        }
    }

    /// The styles, as they will look.
    fn styles(&mut self, ui: &mut egui::Ui, st: &State) {
        let own: Vec<String> = st.fx_library.shelf.presets().iter().filter(|p| is_title(&p.chain)).map(|p| p.key()).collect();
        let keys: Vec<String> = STYLES.iter().map(|s| (*s).to_owned()).chain(own).collect();
        let n = 4;
        let width = ((WIDTH - theme::TILE_GAP * (n as f32 - 1.0)) / n as f32).floor();
        let size = vec2(width, (width * 9.0 / 16.0).round() + 20.0);
        let rows = keys.len().div_ceil(n);
        let words = sample();
        let height = rows.min(2) as f32 * (size.y + 4.0);
        egui::ScrollArea::vertical().id_salt("caption styles").max_height(height).auto_shrink([false, true]).show(ui, |ui| {
            ui.spacing_mut().item_spacing = vec2(theme::TILE_GAP, 4.0);
            for row in keys.chunks(n) {
                ui.horizontal(|ui| {
                    for key in row {
                        let Some((name, chain)) = style_of(key, st) else { continue };
                        let (rect, resp) = ui.allocate_exact_size(size, Sense::click());
                        if !ui.is_rect_visible(rect) {
                            continue;
                        }
                        let (hot, chosen) = (resp.hovered(), self.wish.style == *key);
                        let thumb = Rect::from_min_size(rect.min, vec2(width, size.y - 20.0));
                        let texture = self.picture(ui.ctx(), st, key, &chain, &words, thumb.size(), hot);
                        let p = ui.painter();
                        p.image(texture, thumb, Rect::from_min_max(Pos2::ZERO, pos2(1.0, 1.0)), Color32::WHITE);
                        theme::tile_outline(p, thumb, hot, chosen);
                        let color = if hot || chosen { theme::BRIGHT } else { theme::TEXT };
                        let text = theme::cut(p, &name, theme::font(12.0), color, width - 2.0);
                        let cut = text.elided;
                        p.galley(pos2(thumb.left() + 1.0, thumb.bottom() + 2.0), text, color);
                        let resp = if cut { resp.on_hover_text(name) } else { resp };
                        if resp.clicked() {
                            self.wish.style.clone_from(key);
                        }
                    }
                });
            }
        });
    }

    /// The style `key` on a few words; `alive`: they are said, over and over.
    #[allow(clippy::too_many_arguments)]
    fn picture(&mut self, ctx: &egui::Context, st: &State, key: &str, chain: &[PluginRef], words: &[Said], size: egui::Vec2, alive: bool) -> egui::TextureId {
        let scale = ctx.pixels_per_point().clamp(1.0, 2.0);
        let (w, h) = ((size.x * scale).round() as u32, (size.y * scale).round() as u32);
        let whole = words.last().map_or(1.0, |w| w.end.seconds()) + 0.4;
        let t = alive.then(|| (ctx.input(|i| i.time) * 24.0).floor() / 24.0 % whole);
        let shown = {
            use std::hash::{Hash, Hasher};
            let mut hash = std::collections::hash_map::DefaultHasher::new();
            (t.map(|t| (t * 1000.0) as u64), w, h, self.wish.capitals, self.wish.punctuation, self.wish.pace as u8, words.first().map(|w| &w.text), serde_json::to_string(chain).unwrap_or_default()).hash(&mut hash);
            hash.finish()
        };
        if alive {
            ctx.request_repaint_after(Duration::from_millis(40));
        }
        if let Some((texture, made)) = self.pictures.get(key)
            && *made == shown
        {
            return texture.id();
        }
        let writing = Writing { style: large(chain), pace: self.wish.pace, capitals: self.wish.capitals, punctuation: self.wish.punctuation };
        let image = draw(st, &writing, words, t.map(Time::from_seconds), (w, h));
        let texture = match self.pictures.remove(key) {
            Some((mut texture, _)) => {
                texture.set(image, egui::TextureOptions::LINEAR);
                texture
            }
            None => ctx.load_texture("caption style", image, egui::TextureOptions::LINEAR),
        };
        let id = texture.id();
        self.pictures.insert(key.to_owned(), (texture, shown));
        id
    }

    /// The buttons, and how far it is. Returns whether to start.
    fn footer(&mut self, ui: &mut egui::Ui, st: &State) -> bool {
        if let Some(l) = &self.listening {
            let (share, mut stop) = (l.fraction(), false);
            theme::buttons(ui, |ui| {
                stop = theme::other_button(ui, tr!("Cancel")).clicked();
                ui.add_space(6.0);
                let room = vec2(ui.available_width(), 26.0);
                ui.allocate_ui_with_layout(room, egui::Layout::left_to_right(egui::Align::Center), |ui| theme::progress_bar(ui, &tr!("Listening… {percent}%", percent = format!("{:.0}", share * 100.0)), share));
            });
            if stop {
                self.stop_listening();
            }
            return false;
        }
        let able = able(ui.ctx());
        if able == Some(false) {
            ui.add_space(6.0);
            let text = if rveg_media::tools().is_none() { tr(rveg_media::NO_FFMPEG) } else { tr!("This FFmpeg cannot write speech down: that takes version 8 or later, in its “full” build.") };
            ui.label(theme::warning(text));
        } else if let Some(problem) = &self.problem {
            ui.add_space(6.0);
            ui.label(theme::warning(problem));
        }
        let p = &st.doc.project;
        let clips = self.voice(p, st.region);
        let opening = clips.iter().any(|e| st.rt.is_opening(e.media));
        let model = self.wish.model();
        let ready = folder().is_some_and(|f| model.in_folder(&f).is_some());
        let why = if clips.is_empty() {
            Some(tr!("There is no sound of this track there"))
        } else if opening {
            Some(tr!("The media of the project are still being opened."))
        } else if !ready {
            Some(tr!("Download a model first"))
        } else {
            None
        };
        let again = self.before(p).is_some();
        theme::buttons(ui, |ui| {
            let button = theme::main_button(ui, why.is_none() && able == Some(true), &icons::with(icons::CAPTIONS, tr!("Create")));
            let button = match why {
                Some(why) => button.on_disabled_hover_text(why),
                None => button,
            };
            ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                if again {
                    ui.checkbox(&mut self.replace, tr!("In place of the last ones"));
                } else {
                    ui.add(egui::Label::new(theme::note(tr!("Everything happens on this computer: no sound is sent anywhere."))).truncate());
                }
            });
            button.clicked()
        })
    }
}

/// An audio track in the list: its name, and what plays on it.
fn track_label(p: &Project, rt: &Runtime, index: usize) -> String {
    let t = &p.audio_tracks[index];
    let name = if t.name.is_empty() { tr!("Track {n}", n = index + 1) } else { t.name.clone() };
    match t.events.first() {
        Some(e) => format!("{name}  ·  {}", crate::clip_sounds::clip_name(p, rt, e)),
        None => name,
    }
}

/// The words the styles are shown on.
fn sample() -> Vec<Said> {
    speech::example(tr!("Every word lights up when you say it"), 3.2)
}

/// A style for a small picture: its title in the middle, large enough to be read.
fn large(chain: &[PluginRef]) -> Vec<PluginRef> {
    let mut chain = chain.to_vec();
    if let Some(f) = chain.iter_mut().find(|f| f.plugin == rveg_engine::subtitles::TITLE) {
        let size = Params::new(rveg_video::title::Title::INFO.params, &f.params).float("size", Time::ZERO);
        // The small ones stay smaller than the others.
        for (id, v) in [("center_x", 0.0), ("center_y", 0.0), ("size", (9.0 + size).clamp(12.0, 20.0))] {
            f.params.insert(id.to_owned(), ParamValue::from(v));
        }
    }
    chain
}

/// The caption shown at `t` (`None`: one in the middle, once in place), over a dusk that suits light
/// and dark letters.
fn draw(st: &State, writing: &Writing, words: &[Said], t: Option<Time>, (w, h): (u32, u32)) -> egui::ColorImage {
    let settings = ProjectSettings { width: w, height: h, ..st.doc.project.settings.clone() };
    let mut title = Frame::filled(w, h, Rgba::TRANSPARENT);
    let list = writing.write(words, &settings);
    let shown = match t {
        Some(t) => list.iter().find(|(c, _)| t < c.end).or(list.last()),
        None => list.get(list.len() / 2),
    };
    if let Some((c, chain)) = shown {
        let length = c.end - c.start;
        let time = t.map_or(length.scale(0.6), |t| (t - c.start).max(Time::ZERO).min(length));
        let ctx = FxContext { time, scale: h as f32 / 1080.0, frame_rate: settings.frame_rate, length: Some(length) };
        for f in chain.iter().filter(|f| f.enabled) {
            if let Some(fx) = st.rt.registry.video_fx(&f.plugin) {
                fx.apply(&mut title, &Params::new(fx.info().params, &f.params), &ctx);
            }
        }
    }
    let out = Frame::from_fn(w, h, |x, y| {
        let (u, v) = (x as f32 / w as f32, y as f32 / h as f32);
        let k = 0.55 * v + 0.45 * u;
        title.get(x, y).over(Rgba::rgb(0.10 + 0.16 * k, 0.15 + 0.13 * k, 0.24 + 0.14 * k))
    });
    egui::ColorImage::from_rgb([w as usize, h as usize], &out.to_rgb8(Rgba::BLACK))
}

#[cfg(test)]
mod tests {
    use super::*;
    use rveg_engine::{Document, VideoEvent};

    fn s(t: f64) -> Time {
        Time::from_seconds(t)
    }

    /// A music track, then a microphone with two clips of the same recording.
    fn state() -> (State, Id, Vec<Id>) {
        let mut p = Project::new(Default::default());
        let voice = p.add_media("rec.wav", MediaSource::File { path: "nowhere/rec.wav".into() });
        let song = p.add_media("song.mp3", MediaSource::File { path: "nowhere/song.mp3".into() });
        let mut ids = Vec::new();
        let mut track = |p: &mut Project, name: &str, clips: &[(Id, f64, f64, f64)]| {
            let id = p.new_id();
            let mut t = rveg_engine::AudioTrack::new(id, name);
            for (media, start, from, length) in clips {
                let id = p.new_id();
                ids.push(id);
                t.add(AudioEvent { take_offset: s(*from), ..AudioEvent::new(id, *media, s(*start), s(*length)) });
            }
            p.audio_tracks.push(t);
            id
        };
        track(&mut p, "Music", &[(song, 0.0, 0.0, 20.0)]);
        track(&mut p, "Microphone", &[(voice, 0.0, 0.0, 4.0), (voice, 10.0, 6.0, 4.0)]);
        let video = p.new_id();
        p.video_tracks.push(rveg_engine::VideoTrack::new(video, "Video 1"));
        (State::new(Document::new(p)), voice, ids)
    }

    /// What the recognizer would answer: a word every second, from `from` to `to`.
    fn heard(c: &Captions, st: &State, parts: &[(Id, f64, f64)], region: Option<(Time, Time)>) -> (Listening, Vec<(String, Vec<speech::Word>)>) {
        let (_, rx) = channel();
        let l = Listening {
            wish: c.wish.clone(),
            clips: c.voice(&st.doc.project, region).iter().map(|e| e.id).collect(),
            region,
            parts: parts.iter().map(|(media, a, b)| Unheard { media: *media, stream: 0, from: s(*a), to: s(*b) }).collect(),
            rx,
            done: Default::default(),
            stop: Default::default(),
        };
        let words = |a: f64, b: f64| (a as i32..b as i32).map(|i| speech::Word { start: s(f64::from(i) + 0.2), end: s(f64::from(i) + 0.8), text: format!("w{i}"), glued: false }).collect();
        (l, parts.iter().map(|(_, a, b)| ("en".to_owned(), words(*a, *b))).collect())
    }

    fn texts(st: &State) -> Vec<String> {
        let t = |e: &VideoEvent| rveg_engine::subtitles::title_text(e).unwrap_or_default().to_owned();
        st.doc.project.video_tracks[0].events.iter().map(t).collect()
    }

    #[test]
    fn a_voice_is_found_and_its_words_go_on_a_track() {
        let (mut st, voice, ids) = state();
        let mut c = Captions::default();
        c.show_for(&mut st, Vec::new());
        assert_eq!(c.wish.voice, Some(st.doc.project.audio_tracks[1].id), "the microphone, not the music");
        c.wish.pace = Pace::Word;
        let (l, found) = heard(&c, &st, &[(voice, 0.0, 12.0)], None);
        assert_eq!(c.finish(&mut st, l, found), Some(0));
        assert_eq!(texts(&st), ["w0", "w1", "w2", "w3", "w6", "w7", "w8", "w9"], "the words that the clips play");
        assert!(!c.open && st.doc.project.media_item(voice).unwrap().transcripts.len() == 1);
        // Another style: nothing to listen to, and the same place on the timeline.
        c.show_for(&mut st, Vec::new());
        (c.wish.capitals, c.wish.style) = (true, "fxpreset.title_karaoke".into());
        let (l, found) = heard(&c, &st, &[], None);
        assert_eq!(c.finish(&mut st, l, found), Some(0));
        assert!(st.doc.project.video_tracks.len() == 2 && texts(&st)[0] == "W0", "in place of the others");
        // Undone, everything goes, but what was heard is still known.
        assert!(st.doc.undo().is_some() && st.doc.undo().is_some());
        assert!(st.doc.project.video_tracks.len() == 1 && st.doc.project.media_item(voice).unwrap().transcripts.is_empty());
        assert_eq!(c.informed(&st.doc.project).media_item(voice).unwrap().transcripts.len(), 1);
        assert!(c.before(&st.doc.project).is_none());
        // One clip only, then a region.
        c.show_for(&mut st, vec![ids[2]]);
        assert!(c.wish.scope == Scope::Clips);
        let (l, found) = heard(&c, &st, &[], None);
        c.finish(&mut st, l, found);
        assert_eq!(texts(&st), ["W6", "W7", "W8", "W9"]);
        c.wish.scope = Scope::Region;
        let (l, found) = heard(&c, &st, &[], Some((s(2.0), s(12.0))));
        c.finish(&mut st, l, found);
        assert_eq!(texts(&st), ["W2", "W3", "W6", "W7"]);
        // Nobody speaks there: said, and nothing changes.
        let tracks = st.doc.project.video_tracks.len();
        let (l, found) = heard(&c, &st, &[], Some((s(5.0), s(8.0))));
        assert!(c.finish(&mut st, l, found).is_none() && c.problem.is_some() && st.doc.project.video_tracks.len() == tracks);
    }

    #[test]
    fn another_project_does_not_get_the_words_of_the_last_one() {
        let (mut st, voice, _) = state();
        let mut c = Captions::default();
        c.show_for(&mut st, Vec::new());
        let (l, found) = heard(&c, &st, &[(voice, 0.0, 12.0)], None);
        let (tx, rx) = channel();
        let stop = l.stop.clone();
        c.listening = Some(Listening { rx, ..l });
        c.elsewhere();
        assert!(stop.load(Ordering::Relaxed) && !c.busy() && !c.open);
        // The same numbers name other clips there.
        let (mut other, ..) = state();
        let _ = tx.send(Ok(found));
        assert!(c.poll(&mut other, &egui::Context::default()).is_none());
        assert!(other.doc.project.video_tracks.len() == 1 && other.doc.project.media.iter().all(|m| m.transcripts.is_empty()));
    }

    #[test]
    fn wishes_are_read_back() {
        let wish = Wish { language: Some("fr"), model: MODELS[1].id, style: STYLES[3].into(), pace: Pace::Few, capitals: true, punctuation: false, ..Wish::default() };
        let mut back = Wish::default();
        back.read(&wish.text());
        assert_eq!(back, wish);
        back.read("nonsense");
        assert_eq!(back, wish);
        assert!(STYLES.iter().all(|s| FX_PRESETS.iter().any(|p| p.id == *s && is_title(&p.plugins()))));
    }
}
