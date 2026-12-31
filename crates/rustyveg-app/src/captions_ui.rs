//! Automatic subtitles: a voice of the project is listened to on this computer, and its words are
//! laid as title clips on a track of their own ([`rveg_engine::speech`]).

use std::collections::HashMap;
use std::time::Duration;

use eframe::egui::{self, Align2, Color32, Pos2, Rect, Sense, pos2, vec2};
use rveg_core::i18n::{n_, tr};
use rveg_core::params::{ParamValue, Params};
use rveg_core::{PluginRef, Time, tr, trn};
use rveg_engine::edit::Kind;
use rveg_engine::speech::{self, Pace, Said, Writing};
use rveg_engine::{AudioEvent, Id, Project, ProjectSettings, SubtitleTrack, edit};
use rveg_video::fx::{FX_PRESETS, FxContext};
use rveg_video::{Frame, Rgba};
use serde_json::{Value, json};

use crate::app::State;
use crate::listening::{self, For};
use crate::{icons, theme, user_file};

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
    /// A ready-made style, or "user:" and the name of one of the user's.
    style: String,
    pace: Pace,
    capitals: bool,
    punctuation: bool,
}

impl Default for Wish {
    fn default() -> Wish {
        Wish { scope: Scope::All, voice: None, style: STYLES[0].to_owned(), pace: Pace::Lines, capitals: false, punctuation: true }
    }
}

const PACES: [(Pace, &str); 3] = [(Pace::Lines, "lines"), (Pace::Few, "few"), (Pace::Word, "word")];

impl Wish {
    fn text(&self) -> String {
        let pace = PACES.iter().find(|p| p.0 == self.pace).map(|p| p.1);
        json!({ "style": self.style, "pace": pace, "capitals": self.capitals, "punctuation": self.punctuation }).to_string()
    }

    fn read(&mut self, text: &str) {
        let Ok(v) = serde_json::from_str::<Value>(text) else { return };
        let word = |key: &str| v[key].as_str().unwrap_or_default();
        self.pace = PACES.iter().find(|p| p.1 == word("pace")).map_or(self.pace, |p| p.0);
        if !word("style").is_empty() {
            self.style = word("style").to_owned();
        }
        self.capitals = v["capitals"].as_bool().unwrap_or(self.capitals);
        self.punctuation = v["punctuation"].as_bool().unwrap_or(self.punctuation);
    }
}

/// Subtitles to be made once the voice is heard.
struct Waiting {
    wish: Wish,
    /// The clips they are for, and the part of the timeline.
    clips: Vec<Id>,
    region: Option<(Time, Time)>,
}

#[derive(Default)]
pub struct Captions {
    open: bool,
    loaded: bool,
    wish: Wish,
    /// The clips the window was opened for.
    clips: Vec<Id>,
    waiting: Option<Waiting>,
    problem: Option<String>,
    /// The subtitles made last: their track, and their clips.
    last: Option<(Id, Vec<Id>)>,
    replace: bool,
    /// The styles as drawn, and what for.
    pictures: HashMap<String, (egui::TextureHandle, u64)>,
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
        st.speech.load();
        self.open = true;
        if self.waiting.is_some() {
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
        self.wish.voice = self.wish.voice.filter(|v| there(*v)).or_else(|| listening::voice_track(p, &st.rt, &self.clips));
        if style_of(&self.wish.style, st).is_none() {
            self.wish.style = STYLES[0].to_owned();
        }
    }

    /// Automated checks: settings separated by commas, then `go` to start.
    pub fn automate(&mut self, st: &mut State, ctx: &egui::Context, text: &str) {
        for word in text.split(',').map(str::trim) {
            if let Some(p) = PACES.iter().find(|p| p.1 == word) {
                self.wish.pace = p.0;
            } else if st.speech.set_model(word) {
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

    /// Another project is opened: what was going on was for the clips of the last one.
    pub fn elsewhere(&mut self) {
        (self.waiting, self.last, self.problem, self.wish.voice, self.open) = (None, None, None, None, false);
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

    fn start(&mut self, st: &mut State, ctx: &egui::Context) {
        self.problem = None;
        user_file::save(FILE, &self.wish.text());
        let region = st.region.filter(|_| self.wish.scope == Scope::Region);
        let p = &st.doc.project;
        let clips: Vec<AudioEvent> = self.voice(p, region).into_iter().cloned().collect();
        let ids: Vec<Id> = clips.iter().map(|e| e.id).collect();
        // Of a clip at a constant speed, only what the region plays.
        let heard: Vec<AudioEvent> = clips.into_iter().map(|e| match region {
            Some((a, b)) if e.velocity.is_none() => {
                let (from, to) = (e.start.max(a), e.end().min(b));
                AudioEvent { take_offset: e.source_time(from - e.start), start: from, length: to - from, ..e }
            }
            _ => e,
        }).collect();
        self.waiting = Some(Waiting { wish: self.wish.clone(), clips: ids, region });
        st.speech.start(p, &st.rt, &heard, For::Subtitles, ctx);
    }

    /// What was heard, laid on the timeline. The number of the new track.
    fn finish(&mut self, st: &mut State, l: Waiting) -> Option<usize> {
        let p = &st.doc.project;
        let events: Vec<&AudioEvent> = p.audio_tracks.iter().flat_map(|t| &t.events).filter(|e| l.clips.contains(&e.id)).collect();
        let mut words = speech::said_by(p, events);
        if let Some((a, b)) = l.region {
            words.retain(|w| (a..b).contains(&(w.start + (w.end - w.start).scale(0.5))));
        }
        let style = style_of(&l.wish.style, st).or_else(|| style_of(STYLES[0], st)).map(|s| s.1).unwrap_or_default();
        let writing = Writing { style, pace: l.wish.pace, capitals: l.wish.capitals, punctuation: l.wish.punctuation };
        let list = writing.write(&words, &p.settings);
        let language = speech::language_of(p, p.audio_tracks.iter().flat_map(|t| &t.events).filter(|e| l.clips.contains(&e.id)));
        if list.is_empty() {
            let text = tr!("No speech was heard there").to_owned();
            st.status.clone_from(&text);
            self.problem = Some(text);
            self.open = true;
            return None;
        }
        let old = self.before(p).filter(|_| self.replace);
        let (picture, name) = (tr!("Title"), tr!("Subtitles"));
        let mut track = None;
        st.doc.edit(n_("Automatic subtitles"), |p| {
            let id = speech::place(p, &list, picture, name);
            if let Some(t) = p.video_tracks.iter_mut().find(|t| t.id == id) {
                t.subtitles = Some(SubtitleTrack { on: true, language: language.clone() });
            }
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
    pub fn poll(&mut self, st: &mut State) -> Option<usize> {
        if let Some(clips) = st.caption.take() {
            self.show_for(st, clips);
        }
        match st.speech.ended(For::Subtitles)? {
            Ok(()) => {
                let w = self.waiting.take()?;
                self.finish(st, w)
            }
            Err(e) => {
                self.waiting = None;
                st.status = tr!("Automatic subtitles: {error}", error = e);
                self.problem = Some(e);
                self.open = true;
                None
            }
        }
    }

    /// In the bar at the bottom of the editor, while a voice is listened to and the window closed.
    pub fn progress(&mut self, ui: &mut egui::Ui, st: &State) {
        let Some((For::Subtitles, share)) = st.speech.progress().filter(|_| !self.open) else { return };
        let text = tr!("Subtitles: {percent}%", percent = format!("{:.0}", share * 100.0));
        if theme::progress_chip(ui, &text, share).on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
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
            ui.add_enabled_ui(self.waiting.is_none(), |ui| {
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

    fn settings(&mut self, ui: &mut egui::Ui, st: &mut State) {
        theme::grid(ui, "captions_grid", |ui| {
            theme::name(ui, tr!("Voice"));
            listening::track_choice(ui, "captions_voice", 300.0, &st.doc.project, &st.rt, &mut self.wish.voice);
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
            st.speech.language_choice(ui, "captions_language");
            ui.end_row();

            theme::name(ui, tr!("Model"));
            ui.horizontal(|ui| st.speech.model_choice(ui));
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
    fn footer(&mut self, ui: &mut egui::Ui, st: &mut State) -> bool {
        if self.waiting.is_some() {
            let (share, mut stop) = (st.speech.progress().map_or(1.0, |p| p.1), false);
            theme::buttons(ui, |ui| {
                stop = theme::other_button(ui, tr!("Cancel")).clicked();
                ui.add_space(6.0);
                let room = vec2(ui.available_width(), 26.0);
                ui.allocate_ui_with_layout(room, egui::Layout::left_to_right(egui::Align::Center), |ui| theme::progress_bar(ui, &tr!("Listening… {percent}%", percent = format!("{:.0}", share * 100.0)), share));
            });
            if stop {
                self.waiting = None;
                st.speech.stop();
            }
            return false;
        }
        let able = listening::able(ui.ctx());
        if able == Some(false) {
            ui.add_space(6.0);
            ui.label(theme::warning(listening::unable()));
        } else if let Some(problem) = self.problem.as_ref().or(st.speech.problem.as_ref()) {
            ui.add_space(6.0);
            ui.label(theme::warning(problem));
        }
        let p = &st.doc.project;
        let clips = self.voice(p, st.region);
        let opening = clips.iter().any(|e| st.rt.is_opening(e.media));
        let why = if clips.is_empty() {
            Some(tr!("There is no sound of this track there"))
        } else if opening {
            Some(tr!("The media of the project are still being opened."))
        } else if !st.speech.ready() {
            Some(tr!("Download a model first"))
        } else if matches!(st.speech.progress(), Some((For::Transcript, _))) {
            Some(tr!("The transcript is being written: wait for its end"))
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
    use rveg_engine::speech::{Spoken, Unheard, Word};
    use rveg_engine::{Document, MediaSource, VideoEvent};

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

    /// What the recognizer would answer is known: a word every second, from `from` to `to`. Then the
    /// subtitles are made.
    fn make(c: &mut Captions, st: &mut State, part: Option<(Id, f64, f64)>, region: Option<(Time, Time)>) -> Option<usize> {
        if let Some((media, a, b)) = part {
            let word = |i: i32| Word { start: s(f64::from(i) + 0.2), end: s(f64::from(i) + 0.8), text: format!("w{i}"), glued: false };
            let words = (a as i32..b as i32).map(word).collect();
            let part = Unheard { media, stream: 0, from: s(a), to: s(b) };
            st.speech.keep(&mut st.doc, "precise", &[part], vec![Spoken { language: "en".into(), words, sounds: Vec::new() }]);
        }
        st.speech.inform(&mut st.doc);
        let clips = c.voice(&st.doc.project, region).iter().map(|e| e.id).collect();
        let w = Waiting { wish: c.wish.clone(), clips, region };
        c.finish(st, w)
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
        assert_eq!(make(&mut c, &mut st, Some((voice, 0.0, 12.0)), None), Some(0));
        assert_eq!(texts(&st), ["w0", "w1", "w2", "w3", "w6", "w7", "w8", "w9"], "the words that the clips play");
        assert!(!c.open && st.doc.project.media_item(voice).unwrap().transcripts.len() == 1);
        // Another style: nothing to listen to, and the same place on the timeline.
        c.show_for(&mut st, Vec::new());
        (c.wish.capitals, c.wish.style) = (true, "fxpreset.title_karaoke".into());
        assert_eq!(make(&mut c, &mut st, None, None), Some(0));
        assert!(st.doc.project.video_tracks.len() == 2 && texts(&st)[0] == "W0", "in place of the others");
        // Undone, they go.
        assert!(st.doc.undo().is_some() && st.doc.undo().is_some());
        assert!(st.doc.project.video_tracks.len() == 1);
        assert!(c.before(&st.doc.project).is_none());
        // One clip only, then a region.
        c.show_for(&mut st, vec![ids[2]]);
        assert!(c.wish.scope == Scope::Clips);
        make(&mut c, &mut st, None, None);
        assert_eq!(texts(&st), ["W6", "W7", "W8", "W9"]);
        c.wish.scope = Scope::Region;
        make(&mut c, &mut st, None, Some((s(2.0), s(12.0))));
        assert_eq!(texts(&st), ["W2", "W3", "W6", "W7"]);
        // Nobody speaks there: said, and nothing changes.
        let tracks = st.doc.project.video_tracks.len();
        assert!(make(&mut c, &mut st, None, Some((s(5.0), s(8.0)))).is_none() && c.problem.is_some() && st.doc.project.video_tracks.len() == tracks);
    }

    #[test]
    fn another_project_does_not_get_the_words_of_the_last_one() {
        let (mut st, ..) = state();
        let mut c = Captions::default();
        c.show_for(&mut st, Vec::new());
        c.start(&mut st, &egui::Context::default());
        assert!(c.waiting.is_some() && st.speech.busy());
        c.elsewhere();
        st.speech.elsewhere();
        assert!(!st.speech.busy() && !c.open && c.waiting.is_none());
        // The same numbers name other clips there.
        let (mut other, ..) = state();
        std::mem::swap(&mut other.speech, &mut st.speech);
        other.speech.poll(&mut other.doc, &egui::Context::default());
        assert!(c.poll(&mut other).is_none() && other.doc.project.video_tracks.len() == 1);
    }

    #[test]
    fn wishes_are_read_back() {
        let wish = Wish { style: STYLES[3].into(), pace: Pace::Few, capitals: true, punctuation: false, ..Wish::default() };
        let mut back = Wish::default();
        back.read(&wish.text());
        assert_eq!(back, wish);
        back.read("nonsense");
        assert_eq!(back, wish);
        assert!(STYLES.iter().all(|s| FX_PRESETS.iter().any(|p| p.id == *s && is_title(&p.plugins()))));
    }
}
