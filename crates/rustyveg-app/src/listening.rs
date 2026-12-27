//! Listening to the voices of a project, on this computer: which model, its download, what goes on in
//! the background, and what was heard. The automatic subtitles ([`crate::captions_ui`]) and the
//! transcript ([`crate::text_ui`]) both ask for it.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::mpsc::{Receiver, TryRecvError, channel};
use std::time::Duration;

use eframe::egui;
use rveg_core::i18n::tr;
use rveg_core::{Time, tr};
use rveg_engine::speech::{self, EDITION, Part, Spoken, Transcript, Unheard};
use rveg_engine::{AudioEvent, Document, Id, MediaItem, MediaSource, Project, Runtime};
use rveg_media::speech::{LANGUAGES, MODELS, Model};
use serde_json::{Value, json};

use crate::{icons, theme, update, user_file};

const FILE: &str = "speech.json";

/// Who asked for a voice to be listened to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum For {
    Subtitles,
    Transcript,
}

/// A model on its way.
struct Download {
    model: &'static Model,
    /// The file being written.
    part: PathBuf,
    rx: Receiver<Result<(), String>>,
    stop: Arc<AtomicBool>,
}

/// What was heard in each part; or why nothing was.
type Heard = Result<Vec<Spoken>, String>;

/// A voice being listened to.
struct Job {
    of: For,
    model: &'static str,
    parts: Vec<Unheard>,
    rx: Receiver<Heard>,
    /// How far it is, in thousandths.
    done: Arc<AtomicU32>,
    stop: Arc<AtomicBool>,
}

pub struct Listener {
    loaded: bool,
    /// `None`: found by itself.
    pub language: Option<&'static str>,
    model: &'static str,
    download: Option<Download>,
    job: Option<Job>,
    /// How the last job ended, until whoever asked for it reads it.
    ended: Option<(For, Result<(), String>)>,
    /// Why the last model could not be downloaded.
    pub problem: Option<String>,
    /// Everything heard since the editor was started, by file: undoing what was made of it does not
    /// make it listen again.
    heard: Vec<(PathBuf, Vec<Transcript>)>,
    /// The revision of the project that has it all.
    informed: u64,
}

impl Default for Listener {
    fn default() -> Listener {
        Listener { loaded: false, language: None, model: MODELS[0].id, download: None, job: None, ended: None, problem: None, heard: Vec::new(), informed: 0 }
    }
}

impl Drop for Listener {
    fn drop(&mut self) {
        self.stop();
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
pub fn able(ctx: &egui::Context) -> Option<bool> {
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

/// What to say when it cannot.
pub fn unable() -> &'static str {
    if rveg_media::tools().is_none() { tr(rveg_media::NO_FFMPEG) } else { tr!("This FFmpeg cannot write speech down: that takes version 8 or later, in its “full” build.") }
}

/// The words, in any language, that a track of voice is often called by.
const VOICES: [&str; 26] = [
    "mic", "voice", "voix", "voz", "vocal", "voce", "stimme", "mikro", "mikrofon", "głos", "ses", "comment", "komment", "narrat", "speech", "speak", "podcast", "interview", "голос", "микрофон", "マイク", "声", "마이크", "목소리", "麦克风", "语音",
];

/// The track the voice most likely is on, among those with one of `events` (all, if there are none).
pub fn voice_track(p: &Project, rt: &Runtime, events: &[Id]) -> Option<Id> {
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

/// The list of the audio tracks, to choose that of the voice.
pub fn track_choice(ui: &mut egui::Ui, id: &str, width: f32, p: &Project, rt: &Runtime, voice: &mut Option<Id>) {
    let label = |id: Option<Id>| p.audio_tracks.iter().position(|t| Some(t.id) == id).map_or_else(|| tr!("No sound").to_owned(), |i| track_label(p, rt, i));
    let list = theme::combo(id).selected_text(label(*voice)).width(width).truncate().show_ui(ui, |ui| {
        for t in p.audio_tracks.iter().filter(|t| !t.events.is_empty()) {
            ui.selectable_value(voice, Some(t.id), label(Some(t.id)));
        }
    });
    list.response.on_hover_text(tr!("The track on which someone speaks. With the microphone apart from the game, the words are understood better."));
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

/// How long a sound of a media is, once it is open.
fn length(rt: &Runtime) -> impl Fn(Id, usize) -> Option<Time> + '_ {
    |media, stream| Some(rt.sound(media, stream)?.duration().unwrap_or(Time::from_seconds(3600.0)))
}

/// Where the file `path` of the project saved at `project` is: two projects may give the same name to
/// two files, each in its own folder.
fn place(project: Option<&Path>, path: &Path) -> PathBuf {
    match project.and_then(Path::parent) {
        Some(folder) if path.is_relative() => folder.join(path),
        _ => path.to_owned(),
    }
}

impl Listener {
    /// The settings kept from the last time.
    pub fn load(&mut self) {
        if std::mem::replace(&mut self.loaded, true) {
            return;
        }
        let Some(v) = user_file::read(FILE).and_then(|t| serde_json::from_str::<Value>(&t).ok()) else { return };
        let word = |key: &str| v[key].as_str().unwrap_or_default();
        self.language = LANGUAGES.iter().map(|l| l.0).find(|l| *l == word("language"));
        self.model = MODELS.iter().map(|m| m.id).find(|m| *m == word("model")).unwrap_or(self.model);
    }

    fn model(&self) -> &'static Model {
        MODELS.iter().find(|m| m.id == self.model).unwrap_or(&MODELS[0])
    }

    /// Automated checks.
    pub fn set_model(&mut self, id: &str) -> bool {
        let found = MODELS.iter().find(|m| m.id == id);
        self.model = found.map_or(self.model, |m| m.id);
        found.is_some()
    }

    pub fn busy(&self) -> bool {
        self.job.is_some()
    }

    /// Whom it is listening for, and how far it is (0..1).
    pub fn progress(&self) -> Option<(For, f32)> {
        self.job.as_ref().map(|j| (j.of, j.done.load(Ordering::Relaxed) as f32 / 1000.0))
    }

    pub fn stop(&mut self) {
        if let Some(j) = self.job.take() {
            j.stop.store(true, Ordering::Relaxed);
        }
    }

    /// Another project is opened: what was going on was for the clips of the last one. A model being
    /// downloaded goes on, and what was heard in files stays known.
    pub fn elsewhere(&mut self) {
        self.stop();
        (self.ended, self.problem, self.informed) = (None, None, 0);
    }

    /// Whether the model chosen is there.
    pub fn ready(&self) -> bool {
        folder().is_some_and(|f| self.model().in_folder(&f).is_some())
    }

    /// What of `events` is still to be listened to.
    pub fn unheard<'a>(&self, p: &Project, rt: &Runtime, events: impl IntoIterator<Item = &'a AudioEvent>) -> Vec<Unheard> {
        speech::unheard(p, events, self.language, self.model, length(rt))
    }

    /// Starts to listen to `events`; when nothing is to be learnt there, it ends at once.
    pub fn start(&mut self, p: &Project, rt: &Runtime, events: &[AudioEvent], of: For, ctx: &egui::Context) {
        self.stop();
        (self.problem, self.ended) = (None, None);
        user_file::save(FILE, &json!({ "language": self.language, "model": self.model }).to_string());
        let parts = self.unheard(p, rt, events);
        let sounds: Vec<Part> = parts.iter().filter_map(|u| Some(Part { src: rt.sound(u.media, u.stream)?, from: u.from, to: u.to })).collect();
        let (tx, rx) = channel();
        let (done, stop) = (Arc::new(AtomicU32::new(0)), Arc::new(AtomicBool::new(false)));
        self.job = Some(Job { of, model: self.model, parts, rx, done: done.clone(), stop: stop.clone() });
        if sounds.is_empty() {
            let _ = tx.send(Ok(Vec::new()));
            return;
        }
        let Some(model) = folder().and_then(|f| self.model().in_folder(&f)) else {
            let _ = tx.send(Err(tr!("Download a model first").to_owned()));
            return;
        };
        let (language, ctx) = (self.language, ctx.clone());
        let spawned = std::thread::Builder::new().name("speech".into()).spawn(move || {
            let far = |x: f32| {
                done.store((x * 1000.0) as u32, Ordering::Relaxed);
                ctx.request_repaint();
            };
            let _ = tx.send(speech::listen(&sounds, &model, language, &far, &stop));
            ctx.request_repaint();
        });
        if let Err(e) = spawned {
            self.job = None;
            self.ended = Some((of, Err(e.to_string())));
        }
    }

    /// Follows what goes on in the background, and writes in the project what was heard in its media.
    /// Called at every frame.
    pub fn poll(&mut self, doc: &mut Document, ctx: &egui::Context) {
        if let Some(d) = &self.download {
            match d.rx.try_recv() {
                Err(TryRecvError::Empty) => ctx.request_repaint_after(Duration::from_millis(100)),
                Err(TryRecvError::Disconnected) | Ok(Ok(())) => self.download = None,
                Ok(Err(e)) => {
                    self.problem = Some(tr!("The model could not be downloaded: {error}", error = e));
                    self.download = None;
                }
            }
        }
        let result = match self.job.as_ref().map(|j| j.rx.try_recv()) {
            None => None,
            Some(Err(TryRecvError::Empty)) => {
                ctx.request_repaint_after(Duration::from_millis(100));
                None
            }
            Some(Err(TryRecvError::Disconnected)) => Some(Err(tr!("the speech recognizer stopped").to_owned())),
            Some(Ok(result)) => Some(result),
        };
        if let Some((job, result)) = result.and_then(|r| Some((self.job.take()?, r))) {
            let end = result.map(|found| self.keep(doc, job.model, &job.parts, found));
            self.ended = Some((job.of, end));
        }
        self.inform(doc);
    }

    /// How what `of` asked for has ended, once.
    pub fn ended(&mut self, of: For) -> Option<Result<(), String>> {
        self.ended.take_if(|e| e.0 == of).map(|e| e.1)
    }

    /// Keeps what was heard in `parts`: by file, or in the project for the sounds it makes itself.
    pub(crate) fn keep(&mut self, doc: &mut Document, model: &str, parts: &[Unheard], found: Vec<Spoken>) {
        for (u, s) in parts.iter().zip(found) {
            let t = Transcript { stream: u.stream, language: s.language, model: model.to_owned(), from: u.from, to: u.to, words: s.words, sounds: s.sounds, edition: EDITION };
            match doc.project.media_item(u.media).map(|m| &m.source) {
                Some(MediaSource::File { path }) => {
                    let path = place(doc.path.as_deref(), path);
                    match self.heard.iter_mut().find(|h| h.0 == path) {
                        Some((_, all)) => speech::add(all, t),
                        None => self.heard.push((path, vec![t])),
                    }
                }
                Some(_) => doc.note(|p| speech::learn(p, u.media, t.clone())),
                None => {}
            }
        }
        self.informed = 0;
    }

    /// The project is given all that was heard in its files: another one with the same files, or one
    /// taken back to before.
    pub(crate) fn inform(&mut self, doc: &mut Document) {
        if self.heard.is_empty() || self.informed == doc.revision() {
            return;
        }
        let project = doc.path.clone();
        let of = |m: &MediaItem| match &m.source {
            MediaSource::File { path } => {
                let path = place(project.as_deref(), path);
                self.heard.iter().find(|h| h.0 == path).map(|h| &h.1)
            }
            _ => None,
        };
        let missing: Vec<(Id, &Transcript)> = doc.project.media.iter().flat_map(|m| of(m).into_iter().flatten().filter(|t| !speech::holds(&m.transcripts, t)).map(|t| (m.id, t))).collect();
        if !missing.is_empty() {
            doc.note(|p| missing.iter().for_each(|(id, t)| speech::learn(p, *id, (*t).clone())));
        }
        self.informed = doc.revision();
    }

    pub fn language_choice(&mut self, ui: &mut egui::Ui, id: &str) {
        let name = |code: Option<&str>| LANGUAGES.iter().find(|l| Some(l.0) == code).map_or(tr!("Automatic"), |l| l.1);
        theme::combo(id).selected_text(name(self.language)).width(168.0).show_ui(ui, |ui| {
            for code in std::iter::once(None).chain(LANGUAGES.iter().map(|l| Some(l.0))) {
                ui.selectable_value(&mut self.language, code, name(code));
            }
        });
    }

    /// Which model writes the speech down, and its file: there, on its way, or to be downloaded.
    pub fn model_choice(&mut self, ui: &mut egui::Ui) {
        ui.add_enabled_ui(self.download.is_none(), |ui| {
            let options = MODELS.each_ref().map(|m| (m.id, tr(m.name), tr(m.note)));
            theme::choice(ui, &mut self.model, &options);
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
        let model = self.model();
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
}

#[cfg(test)]
mod tests {
    use super::*;
    use rveg_engine::speech::{Sound, Word};

    fn s(t: f64) -> Time {
        Time::from_seconds(t)
    }

    fn said(text: &str) -> Vec<Spoken> {
        let words = vec![Word { start: s(1.0), end: s(1.5), text: text.into(), glued: false }];
        vec![Spoken { language: "fr".into(), words, sounds: vec![Sound { start: s(2.0), end: s(2.3), hesitation: true }] }]
    }

    #[test]
    fn two_projects_may_name_two_files_the_same_way() {
        let at = |project: &str, file: &str| place(Some(Path::new(project)), Path::new(file));
        assert_ne!(at("C:/one/p.rveg", "Media/voice.wav"), at("C:/two/p.rveg", "Media/voice.wav"));
        assert_eq!(at("C:/one/p.rveg", "Media/voice.wav"), Path::new("C:/one").join("Media/voice.wav"));
        assert_eq!(at("C:/one/p.rveg", "D:/voice.wav"), at("C:/two/p.rveg", "D:/voice.wav"));
        assert_eq!(place(None, Path::new("voice.wav")), Path::new("voice.wav"));
    }

    #[test]
    fn what_was_heard_stays_known_through_undo_and_other_projects() {
        let project = || {
            let mut p = Project::new(Default::default());
            let id = p.add_media("rec.wav", MediaSource::File { path: "nowhere/rec.wav".into() });
            (Document::new(p), id)
        };
        let (mut doc, id) = project();
        let mut l = Listener::default();
        assert!(doc.edit("before", |p| p.markers.push(rveg_engine::Marker { time: s(1.0), label: String::new() })));
        let part = |from: f64, to: f64| vec![Unheard { media: id, stream: 0, from: s(from), to: s(to) }];
        l.keep(&mut doc, "precise", &part(0.0, 10.0), said("un"));
        l.inform(&mut doc);
        let words = |doc: &Document| doc.project.media[0].transcripts.iter().flat_map(|t| &t.words).map(|w| w.text.clone()).collect::<Vec<_>>();
        assert_eq!(words(&doc), ["un"]);
        assert!(doc.history.len() == 1 && !doc.is_live(), "no step of the history");
        // Nothing more to say: the project does not change at every frame.
        let revision = doc.revision();
        l.inform(&mut doc);
        assert_eq!(doc.revision(), revision);
        // Taken back to before.
        assert!(doc.undo().is_some());
        l.inform(&mut doc);
        assert_eq!(words(&doc), ["un"]);
        // A word put right stays so.
        doc.edit("correct", |p| speech::correct(p, (id, 0, s(1.0)), " deux "));
        l.inform(&mut doc);
        assert_eq!(words(&doc), ["deux"]);
        // Heard again, in part: what is newer is kept, without end.
        l.keep(&mut doc, "precise", &part(0.5, 20.0), said("trois"));
        l.inform(&mut doc);
        let revision = doc.revision();
        l.inform(&mut doc);
        assert!(words(&doc) == ["trois"] && doc.revision() == revision);
        // Another project with the same file.
        let (mut other, _) = project();
        l.elsewhere();
        l.inform(&mut other);
        assert_eq!(words(&other), ["trois"]);
    }
}
