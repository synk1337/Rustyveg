//! The Transcript panel: what a track says, as a text to edit ([`rveg_engine::by_text`]). What is taken
//! out of the text is taken out of the project, on every track at once; the silences and the
//! hesitations go in one click.

use std::collections::{HashMap, HashSet};
use std::ops::Range;

use eframe::egui::{self, Align2, Color32, CursorIcon, Key, Pos2, Rect, Sense, Stroke, Vec2, pos2, vec2};
use rveg_core::i18n::n_;
use rveg_core::{Time, tr, trn};
use rveg_engine::by_text::{self, Piece, Silences, What};
use rveg_engine::speech::{self, Unheard};
use rveg_engine::{Id, Project};
use serde_json::{Value, json};

use crate::app::State;
use crate::dock::Tab;
use crate::keys::Cmd;
use crate::listening::{self, For};
use crate::{icons, theme, user_file};

const FILE: &str = "transcript.json";
/// Size of the text, and height of its lines.
const SIZE: f32 = 14.0;
const LINE: f32 = 23.0;
/// The height of the time above a paragraph, and the room under it.
const HEAD: f32 = 17.0;
const GAP: f32 = 9.0;
/// A pause shorter than this (seconds) is only a wider space.
const SHOWN: f64 = 0.6;

const SEARCH: &str = "rveg transcript search";

/// What a button takes out.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Tidy {
    Silences,
    Hesitations,
}

/// What a text was read from: the project, the track, and the settings.
type Source = (u64, Option<Id>, Option<&'static str>, bool, [u64; 2]);

/// The text of the track, as last read.
#[derive(Default)]
struct Read {
    of: Option<Source>,
    pieces: Vec<Piece>,
    paragraphs: Vec<Range<usize>>,
    /// What was not listened to yet.
    unheard: Vec<Unheard>,
    silences: Vec<(Time, Time)>,
    hesitations: Vec<(Time, Time)>,
    /// Goes up when the text changes.
    edition: u64,
}

/// Where each piece is drawn, from the top left of the text.
#[derive(Default)]
struct Laid {
    of: (u64, u32, u32),
    pieces: Vec<Rect>,
    /// The top and the bottom of each paragraph.
    paragraphs: Vec<(f32, f32)>,
}

pub struct TextPanel {
    loaded: bool,
    track: Option<Id>,
    silences: Silences,
    /// The tracks cut with the voice, or not, against what is guessed.
    with: HashMap<Id, bool>,
    /// The search field is there; what is looked for.
    searching: bool,
    search: String,
    read: Read,
    laid: Laid,
    /// The pieces chosen: from where to where, in either order.
    chosen: Option<(usize, usize)>,
    /// The press under way began in the text.
    pressed: bool,
    /// What a button under the mouse would take out.
    shown: Option<Tidy>,
    /// The frame the panel was last drawn at.
    frame: u64,
    /// The piece to bring into view.
    reveal: Option<usize>,
    /// The piece being played, to follow it.
    playing: Option<usize>,
    /// The correction of a word being typed.
    draft: Option<String>,
    problem: Option<String>,
    editions: u64,
}

impl Default for TextPanel {
    fn default() -> TextPanel {
        TextPanel {
            loaded: false,
            track: None,
            silences: Silences { longer: Time::from_millis(700), leave: Time::from_millis(300) },
            with: HashMap::new(),
            searching: false,
            search: String::new(),
            read: Read::default(),
            laid: Laid::default(),
            chosen: None,
            pressed: false,
            shown: None,
            frame: 0,
            reveal: None,
            playing: None,
            draft: None,
            problem: None,
            editions: 0,
        }
    }
}

impl TextPanel {
    /// For another project: only the settings stay.
    pub fn elsewhere(self) -> TextPanel {
        TextPanel { loaded: self.loaded, silences: self.silences, editions: self.editions, ..TextPanel::default() }
    }

    fn load(&mut self) {
        if std::mem::replace(&mut self.loaded, true) {
            return;
        }
        let Some(v) = user_file::read(FILE).and_then(|t| serde_json::from_str::<Value>(&t).ok()) else { return };
        let ms = |key: &str, now: Time, range: Range<i64>| v[key].as_i64().map_or(now, |n| Time::from_millis(n.clamp(range.start, range.end)));
        self.silences = Silences { longer: ms("longer", self.silences.longer, 300..5000), leave: ms("leave", self.silences.leave, 0..2000) };
    }

    fn save(&self) {
        let ms = |t: Time| (t.seconds() * 1000.0).round() as i64;
        user_file::save(FILE, &json!({ "longer": ms(self.silences.longer), "leave": ms(self.silences.leave) }).to_string());
    }

    /// Reads the track again if anything changed.
    fn refresh(&mut self, st: &State) {
        let p = &st.doc.project;
        if !p.audio_tracks.iter().any(|t| Some(t.id) == self.track && !t.events.is_empty()) {
            self.track = listening::voice_track(p, &st.rt, &[]);
        }
        let settings = [self.silences.longer, self.silences.leave].map(|t| t.0 as u64);
        let of = Some((st.content(), self.track, st.speech.language, st.speech.ready(), settings));
        if self.read.of == of {
            return;
        }
        let track = p.audio_tracks.iter().find(|t| Some(t.id) == self.track);
        let pieces = track.map(|t| by_text::read(p, t)).unwrap_or_default();
        if pieces != self.read.pieces {
            self.editions += 1;
            (self.chosen, self.playing, self.draft) = (None, None, None);
        }
        self.read = Read {
            of,
            paragraphs: by_text::paragraphs(&pieces),
            unheard: track.map(|t| st.speech.unheard(p, &st.rt, &t.events)).unwrap_or_default(),
            silences: by_text::tidied(&pieces, Some(self.silences), false),
            hesitations: by_text::tidied(&pieces, None, true),
            pieces,
            edition: self.editions,
        };
    }

    /// The pieces chosen, in order.
    fn range(&self) -> Option<Range<usize>> {
        self.chosen.map(|(a, b)| a.min(b)..a.max(b) + 1).filter(|r| r.end <= self.read.pieces.len())
    }

    /// Whether the keys are for the text: some of it is chosen, and it is in view.
    fn holds(&self, ctx: &egui::Context) -> bool {
        self.chosen.is_some() && self.frame + 1 >= crate::windows::frame(ctx)
    }

    /// The sentence around a piece.
    fn sentence(&self, at: usize) -> (usize, usize) {
        let x = &self.read.pieces;
        let paragraph = self.read.paragraphs.iter().find(|r| r.contains(&at)).cloned().unwrap_or(0..x.len());
        let spoken = |i: &usize| x[*i].what != What::Pause;
        let from = (paragraph.start..at).rev().find(|i| x[*i].ends_sentence()).map_or(paragraph.start, |i| i + 1);
        let to = (at..paragraph.end).find(|i| x[*i].ends_sentence()).unwrap_or(paragraph.end - 1);
        // Without the silences around it.
        ((from..=to).find(spoken).unwrap_or(from), (from..=to).rev().find(spoken).unwrap_or(to))
    }

    /// The words of a part of the text, a line per paragraph.
    fn words(&self, range: Range<usize>) -> String {
        let mut out = String::new();
        for r in &self.read.paragraphs {
            let mut line = String::new();
            for x in self.read.pieces[r.start.max(range.start)..r.end.min(range.end).max(r.start.max(range.start))].iter().filter(|x| x.what == What::Word) {
                if !line.is_empty() && !x.glued {
                    line.push(' ');
                }
                line += &x.text;
            }
            if !line.is_empty() {
                if !out.is_empty() {
                    out.push('\n');
                }
                out += &line;
            }
        }
        out
    }

    /// The parts of the text where the search is found, across words.
    fn found(&self) -> Vec<Range<usize>> {
        let wanted: Vec<char> = self.search.trim().to_lowercase().chars().collect();
        if wanted.is_empty() {
            return Vec::new();
        }
        let (mut text, mut of) = (Vec::new(), Vec::new());
        for (i, x) in self.read.pieces.iter().enumerate().filter(|(_, x)| !x.text.is_empty()) {
            if !x.glued && !text.is_empty() {
                text.push(' ');
                of.push(i);
            }
            text.extend(x.text.to_lowercase().chars());
            of.resize(text.len(), i);
        }
        let mut out = Vec::new();
        let mut at = 0;
        while at + wanted.len() <= text.len() {
            if text[at..].starts_with(&wanted) {
                out.push(of[at]..of[at + wanted.len() - 1] + 1);
                at += wanted.len();
            } else {
                at += 1;
            }
        }
        out
    }

    /// The clips that are cut, as guessed and as asked.
    fn cut(&self, st: &State) -> HashSet<Id> {
        let (p, rt) = (&st.doc.project, &st.rt);
        let Some(voice) = self.track else { return HashSet::new() };
        let mut cut = by_text::cut_with(p, voice, |m| rt.has_video(m) && !rt.is_still(m));
        for (track, on) in self.with.iter().filter(|t| *t.0 != voice) {
            for id in clips_of(p, *track) {
                if *on {
                    cut.insert(id);
                } else {
                    cut.remove(&id);
                }
            }
        }
        cut
    }

    /// Takes time out of the project, on all the tracks. What it was, or nothing if there is nothing
    /// to take out.
    fn take_out(&mut self, st: &mut State, label: &str, spans: &[(Time, Time)]) -> Option<Vec<(Time, Time)>> {
        let voice = self.track?;
        let cut = self.cut(st);
        let gone = by_text::neat(&st.doc.project, voice, &cut, spans);
        if gone.is_empty() || !st.doc.edit(label, |p| by_text::take_out(p, &gone, &cut)) {
            return None;
        }
        let there = |t: Time| by_text::moved(&gone, t);
        let region = st.region.map(|(a, b)| (there(a), there(b))).filter(|(a, b)| b > a);
        st.set_cursor(there(st.cursor));
        st.region = region;
        self.chosen = None;
        Some(gone)
    }

    /// Takes out what is chosen, or all the rest.
    fn remove(&mut self, st: &mut State, rest: bool) {
        let Some(r) = self.range() else { return };
        let spans = by_text::without(&self.read.pieces, |i| r.contains(&i) != rest);
        let label = if rest { n_("Keep only this text") } else { n_("Cut the text") };
        let at = self.read.pieces[r.start].start;
        if let Some(gone) = self.take_out(st, label, &spans) {
            st.set_cursor(by_text::moved(&gone, at));
            st.status = tr!("The project is {length} shorter", length = seconds(total(&gone)));
        }
    }

    fn tidy(&mut self, st: &mut State, what: Tidy) {
        let (label, spans) = match what {
            Tidy::Silences => (n_("Remove the silences"), self.read.silences.clone()),
            Tidy::Hesitations => (n_("Remove the hesitations"), self.read.hesitations.clone()),
        };
        if let Some(gone) = self.take_out(st, label, &spans) {
            let length = seconds(total(&gone));
            st.status = trn!("{n} cut: the project is {length} shorter", "{n} cuts: the project is {length} shorter", gone.len(), length = length);
        }
    }

    fn listen(&mut self, st: &mut State, ctx: &egui::Context) {
        self.problem = None;
        let p = &st.doc.project;
        if let Some(t) = p.audio_tracks.iter().find(|t| Some(t.id) == self.track) {
            st.speech.start(p, &st.rt, &t.events, For::Transcript, ctx);
        }
    }

    /// Goes to a part of the text, and chooses it.
    fn go(&mut self, st: &mut State, r: &Range<usize>) {
        self.chosen = Some((r.start, r.end - 1));
        self.reveal = Some(r.start);
        st.set_cursor(self.read.pieces[r.start].start);
        st.show_time = Some(st.cursor);
    }
}

fn clips_of(p: &Project, track: Id) -> Vec<Id> {
    let video = p.video_tracks.iter().filter(|t| t.id == track).flat_map(|t| &t.events).map(|e| e.id);
    video.chain(p.audio_tracks.iter().filter(|t| t.id == track).flat_map(|t| &t.events).map(|e| e.id)).collect()
}

fn total(spans: &[(Time, Time)]) -> f64 {
    spans.iter().map(|(a, b)| (*b - *a).seconds()).sum()
}

/// "0.8 s", "42 s", "3 min 20 s".
fn seconds(s: f64) -> String {
    let number = |x: f64| if x < 9.95 { format!("{x:.1}") } else { format!("{x:.0}") };
    if s < 59.5 { tr!("{n} s", n = number(s)) } else { tr!("{m} min {s} s", m = (s.round() / 60.0) as i64, s = s.round() as i64 % 60) }
}

/// Moment of the project, above a paragraph.
pub fn clock(t: Time) -> String {
    let s = t.seconds() as i64;
    if s >= 3600 { format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60) } else { format!("{}:{:02}", s / 60, s % 60) }
}

/// Opens the panel on the track of a clip.
pub fn open_for(st: &mut State, clip: Id) {
    let p = &st.doc.project;
    if let Some(t) = p.audio_tracks.iter().find(|t| t.events.iter().any(|e| e.id == clip)) {
        st.text.track = Some(t.id);
    }
    st.show_tab(Tab::Text);
}

/// Follows the listening. Called at every frame.
pub fn poll(st: &mut State) {
    if let Some(end) = st.speech.ended(For::Transcript) {
        let mut panel = std::mem::take(&mut st.text);
        panel.refresh(st);
        panel.problem = match end {
            Err(e) => Some(e),
            Ok(()) if panel.read.pieces.iter().all(|x| x.text.is_empty()) => Some(tr!("No speech was heard there").to_owned()),
            Ok(()) => None,
        };
        if let Some(problem) = &panel.problem {
            st.status.clone_from(problem);
        }
        st.text = panel;
    }
}

/// In the bar at the bottom of the editor, while the panel is out of sight.
pub fn progress(ui: &mut egui::Ui, st: &mut State) {
    let Some((For::Transcript, share)) = st.speech.progress() else { return };
    if st.text.frame + 1 >= crate::windows::frame(ui.ctx()) {
        return;
    }
    let text = tr!("Transcript: {percent}%", percent = format!("{:.0}", share * 100.0));
    if theme::progress_chip(ui, &text, share).on_hover_cursor(CursorIcon::PointingHand).clicked() {
        st.show_tab(Tab::Text);
    }
}

/// A command of the keyboard, while some of the text is chosen: whether it was for the text.
pub fn command(st: &mut State, cmd: Cmd, ctx: &egui::Context) -> bool {
    if !st.text.holds(ctx) {
        return false;
    }
    let mut panel = std::mem::take(&mut st.text);
    match cmd {
        // Backspace takes out what is chosen, like Delete.
        Cmd::Delete | Cmd::RippleDelete | Cmd::PreviousRegion => panel.remove(st, false),
        Cmd::Copy | Cmd::Cut => {
            ctx.copy_text(panel.range().map(|r| panel.words(r)).unwrap_or_default());
            if cmd == Cmd::Cut {
                panel.remove(st, false);
            }
        }
        Cmd::SelectAll => panel.chosen = Some((0, panel.read.pieces.len().saturating_sub(1))),
        Cmd::SelectNone => panel.chosen = None,
        _ => {
            st.text = panel;
            return false;
        }
    }
    st.text = panel;
    true
}

pub fn show(ui: &mut egui::Ui, st: &mut State) {
    let mut panel = std::mem::take(&mut st.text);
    panel.load();
    st.speech.load();
    panel.show(ui, st);
    panel.frame = crate::windows::frame(ui.ctx());
    st.text = panel;
}

impl TextPanel {
    fn show(&mut self, ui: &mut egui::Ui, st: &mut State) {
        // Something else is clicked: the keys are for it again.
        let clicked = ui.input(|i| i.pointer.any_pressed().then(|| i.pointer.interact_pos()).flatten());
        let elsewhere = clicked.is_some_and(|p| !ui.max_rect().expand(theme::MARGIN).contains(p) && ui.ctx().layer_id_at(p).is_none_or(|l| l.order == egui::Order::Background));
        if elsewhere || crate::windows::pressed_in_another(ui.ctx()) || (self.chosen.is_some() && ui.input(|i| i.key_pressed(Key::Escape))) {
            self.chosen = None;
        }
        self.refresh(st);
        self.shown = None;
        let Some(track) = self.track else {
            theme::empty(ui, icons::CAPTIONS, tr!("What is said in the project is written here, and is edited like a text. Put a clip in which someone speaks on the timeline."));
            return;
        };
        ui.horizontal(|ui| {
            let mut voice = Some(track);
            let width = theme::beside(ui, 2);
            listening::track_choice(ui, "text_voice", width, &st.doc.project, &st.rt, &mut voice);
            if voice != self.track {
                self.track = voice;
                self.problem = None;
                self.refresh(st);
            }
            if theme::toggle(ui, icons::SEARCH, self.searching, tr!("Search the text")).clicked() {
                self.searching ^= true;
                self.search.clear();
                if self.searching {
                    ui.memory_mut(|m| m.request_focus(egui::Id::unique(SEARCH)));
                }
            }
            self.options(ui, st);
        });
        if let Some((of, share)) = st.speech.progress() {
            ui.add_space(4.0);
            let mut stop = false;
            ui.horizontal(|ui| {
                let width = ui.available_width() - 30.0;
                ui.allocate_ui(vec2(width, 26.0), |ui| theme::progress_bar(ui, &tr!("Listening… {percent}%", percent = format!("{:.0}", share * 100.0)), share));
                stop = of == For::Transcript && theme::tool(ui, icons::CLOSE, tr!("Cancel")).clicked();
            });
            if stop {
                st.speech.stop();
            }
        }
        if self.read.pieces.iter().all(|x| x.text.is_empty()) {
            if !st.speech.busy() {
                self.invite(ui, st);
            }
            return;
        }
        self.tools(ui, st);
        if !self.read.unheard.is_empty() && !st.speech.busy() {
            self.rest(ui, st);
        }
        if let Some(problem) = self.problem.as_ref().or(st.speech.problem.as_ref()) {
            ui.label(theme::warning(problem));
        }
        ui.add_space(4.0);
        self.text(ui, st);
    }

    /// Nothing was heard yet: what to do for it.
    fn invite(&mut self, ui: &mut egui::Ui, st: &mut State) {
        theme::empty(ui, icons::CAPTIONS, tr!("Take a sentence out of the text, and the video is cut with it. The voice of this track is first to be written down, on this computer."));
        ui.add_space(10.0);
        theme::grid(ui, "text_grid", |ui| {
            theme::name(ui, tr!("Language"));
            st.speech.language_choice(ui, "text_language");
            ui.end_row();
            theme::name(ui, tr!("Model"));
            ui.vertical(|ui| st.speech.model_choice(ui));
            ui.end_row();
        });
        let able = listening::able(ui.ctx());
        if able == Some(false) {
            ui.label(theme::warning(listening::unable()));
        } else if let Some(problem) = self.problem.as_ref().or(st.speech.problem.as_ref()) {
            ui.label(theme::warning(problem));
        }
        let opening = st.doc.project.audio_tracks.iter().filter(|t| Some(t.id) == self.track).flat_map(|t| &t.events).any(|e| st.rt.is_opening(e.media));
        let why = if opening {
            Some(tr!("The media of the project are still being opened."))
        } else if !st.speech.ready() {
            Some(tr!("Download a model first"))
        } else {
            None
        };
        let clicked = theme::buttons(ui, |ui| {
            let button = theme::main_button(ui, why.is_none() && able == Some(true), &icons::with(icons::CAPTIONS, tr!("Write the text")));
            why.map_or(button.clone(), |why| button.on_disabled_hover_text(why)).clicked()
        });
        if clicked {
            self.listen(st, ui.ctx());
        }
    }

    /// Clips were added since the voice was heard.
    fn rest(&mut self, ui: &mut egui::Ui, st: &mut State) {
        let long: f64 = self.read.unheard.iter().map(|u| (u.to - u.from).seconds()).sum();
        ui.add_space(4.0);
        let clicked = ui.horizontal(|ui| {
            let button = tr!("Write the text");
            let room = ui.available_width() - theme::button_width(ui, button) - ui.spacing().item_spacing.x;
            ui.allocate_ui_with_layout(vec2(room, theme::ROW), egui::Layout::left_to_right(egui::Align::Center), |ui| theme::line(ui, theme::note(tr!("{length} of this track are not written yet", length = seconds(long)))));
            ui.add_enabled(st.speech.ready(), egui::Button::new(button)).on_disabled_hover_text(tr!("Download a model first")).clicked()
        });
        if clicked.inner {
            self.listen(st, ui.ctx());
        }
    }

    /// Settings: the silences, what is cut with the voice, how it is listened to.
    fn options(&mut self, ui: &mut egui::Ui, st: &mut State) {
        let button = theme::tool(ui, icons::OPTIONS, tr!("Silences, tracks cut with the voice, language and model"));
        egui::Popup::menu(&button).close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside).show(|ui| {
            ui.set_width(330.0);
            // A menu takes the frames away.
            let rest = &mut ui.visuals_mut().widgets.inactive;
            (rest.weak_bg_fill, rest.bg_stroke) = (theme::FIELD, Stroke::new(1.0, theme::LINE));
            theme::section(ui, tr!("Silences"));
            let before = self.silences;
            theme::grid(ui, "text_silences", |ui| {
                let mut row = |name: &str, tip: &str, t: &mut Time, range: std::ops::RangeInclusive<f64>| {
                    theme::name(ui, name);
                    let mut s = t.seconds();
                    let drag = egui::DragValue::new(&mut s).range(range).speed(0.01).fixed_decimals(2).suffix(format!(" {}", tr!("s")));
                    if ui.add(drag).on_hover_text(tip).changed() {
                        *t = Time::from_millis((s * 1000.0).round() as i64);
                    }
                    ui.end_row();
                };
                row(tr!("Longer than"), tr!("The pauses shorter than this stay: they are the rhythm of the voice"), &mut self.silences.longer, 0.3..=5.0);
                row(tr!("Leave"), tr!("What stays of each silence"), &mut self.silences.leave, 0.0..=2.0);
            });
            if self.silences != before {
                self.save();
            }
            theme::section(ui, tr!("Cut with the voice"));
            let cut = self.cut(st);
            let p = &st.doc.project;
            let pictures = p.video_tracks.iter().enumerate().map(|(i, t)| (t.id, &t.name, i, true));
            let sounds = p.audio_tracks.iter().enumerate().map(|(i, t)| (t.id, &t.name, i, false));
            egui::ScrollArea::vertical().id_salt("text tracks").max_height(190.0).show(ui, |ui| {
                for (id, name, i, picture) in pictures.chain(sounds) {
                    let clips = clips_of(p, id);
                    if clips.is_empty() {
                        continue;
                    }
                    let mut on = 2 * clips.iter().filter(|c| cut.contains(c)).count() >= clips.len();
                    let name = if name.is_empty() { tr!("Track {n}", n = i + 1) } else { name.clone() };
                    let text = icons::with(if picture { icons::FILM } else { icons::SPEAKER }, name);
                    let tip = tr!("Checked: this track loses the same moments as the voice, and stays in sync with it. Otherwise its clips go on over the cuts, like a music, and end sooner.");
                    if ui.add_enabled(Some(id) != self.track, egui::Checkbox::new(&mut on, text)).on_hover_text(tip).changed() {
                        self.with.insert(id, on);
                    }
                }
            });
            theme::section(ui, tr!("Listening"));
            theme::grid(ui, "text_listening", |ui| {
                theme::name(ui, tr!("Language"));
                st.speech.language_choice(ui, "text_language_menu");
                ui.end_row();
                theme::name(ui, tr!("Model"));
                ui.vertical(|ui| st.speech.model_choice(ui));
                ui.end_row();
            });
        });
    }

    /// The two buttons that tidy the voice, and the search.
    fn tools(&mut self, ui: &mut egui::Ui, st: &mut State) {
        ui.add_space(4.0);
        let mut asked = None;
        let (silences, hesitations) = (&self.read.silences, &self.read.hesitations);
        let entries = [
            (Tidy::Silences, tr!("Silences"), silences, tr!("Shorten all the silences of the voice: everything after comes closer, on all the tracks"), tr!("No silence is longer than what the settings say")),
            (Tidy::Hesitations, tr!("Hesitations"), hesitations, tr!("Take out all the “uh” and “um” of the voice"), tr!("No hesitation was heard")),
        ];
        // How many there are, and how long they last where there is room for it.
        let text = |name: &str, spans: &[(Time, Time)], long: bool| match spans.len() {
            0 => name.to_owned(),
            n if long => format!("{name}  ·  {n}  ·  {}", seconds(total(spans))),
            n => format!("{name}  ·  {n}"),
        };
        let long = entries.iter().map(|e| theme::button_width(ui, &text(e.1, e.2, true))).sum::<f32>() + ui.spacing().item_spacing.x <= ui.available_width();
        theme::flow(ui, |ui| {
            for (what, name, spans, tip, none) in entries {
                let button = ui.add_enabled(!spans.is_empty(), egui::Button::new(text(name, spans, long)));
                if button.hovered() {
                    self.shown = Some(what);
                }
                let tip = if long { tip.to_owned() } else { format!("{tip}\n{}", seconds(total(spans))) };
                if button.on_hover_text(tip).on_disabled_hover_text(none).clicked() {
                    asked = Some(what);
                }
            }
        });
        if let Some(what) = asked {
            self.tidy(st, what);
            self.refresh(st);
        }
        if !self.searching {
            return;
        }
        ui.add_space(2.0);
        ui.horizontal(|ui| {
            let found = self.found();
            let note = if self.search.trim().is_empty() { String::new() } else { found.len().to_string() };
            let room = theme::button_width(ui, &note) + 4.0;
            let width = theme::beside(ui, 2) - room;
            let field = theme::search_as(ui, egui::Id::unique(SEARCH), &mut self.search, tr!("Search the text"), width);
            let enter = field.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
            ui.allocate_ui_with_layout(vec2(room, theme::ROW), egui::Layout::centered_and_justified(egui::Direction::LeftToRight), |ui| ui.label(theme::note(note)));
            let up = theme::tool_if(ui, !found.is_empty(), icons::ARROW_UP, false, tr!("Previous one")).clicked();
            let down = theme::tool_if(ui, !found.is_empty(), icons::ARROW_DOWN, false, tr!("Next one (Enter)")).clicked();
            let at = self.range().map_or(0, |r| r.start);
            let on = self.chosen.is_some();
            let next = if up {
                found.iter().rev().find(|r| r.start < at).or(found.last())
            } else if down || enter {
                found.iter().find(|r| r.start > at || (r.start == at && !on)).or(found.first())
            } else {
                None
            };
            if let Some(r) = next.cloned() {
                self.go(st, &r);
            }
            if enter {
                field.request_focus();
            }
        });
    }

    /// Where each piece goes, in this width.
    fn lay(&mut self, ui: &egui::Ui, width: f32) {
        let of = (self.read.edition, width.to_bits(), ui.ctx().pixels_per_point().to_bits());
        if self.laid.of == of {
            return;
        }
        let space = 4.5;
        let mut laid = Laid { of, pieces: vec![Rect::NOTHING; self.read.pieces.len()], paragraphs: Vec::new() };
        let mut y = 0.0;
        for r in &self.read.paragraphs {
            let top = y;
            y += HEAD;
            let mut x = 0.0;
            for i in r.clone() {
                let piece = &self.read.pieces[i];
                // A short pause only widens the space, and none is needed at the start of a line.
                let short = piece.what == What::Pause && piece.length().seconds() < SHOWN;
                let w = if short { if x > 0.0 { space } else { 0.0 } } else { width_of(ui, piece).min(width) };
                if x > 0.0 && !piece.glued && !short {
                    x += space;
                }
                if x > 0.0 && x + w > width {
                    (x, y) = (0.0, y + LINE);
                }
                laid.pieces[i] = Rect::from_min_size(pos2(x, y), vec2(w, LINE));
                x += w;
            }
            y += LINE + GAP;
            laid.paragraphs.push((top, y));
        }
        self.laid = laid;
    }

    /// The piece at a point of the text: the nearest on its line.
    fn piece_at(&self, at: Pos2) -> Option<usize> {
        let k = self.laid.paragraphs.partition_point(|p| p.1 <= at.y).min(self.laid.paragraphs.len().checked_sub(1)?);
        let far = |r: &Rect| ((at.y - r.center().y).abs().max(LINE / 2.0) * 1000.0 + (r.left() - at.x).max(at.x - r.right()).max(0.0)) as i64;
        self.read.paragraphs[k].clone().min_by_key(|i| far(&self.laid.pieces[*i]))
    }

    fn text(&mut self, ui: &mut egui::Ui, st: &mut State) {
        let whole = ui.available_rect_before_wrap();
        theme::scroll(ui, "text", |ui| {
            let width = ui.available_width();
            self.lay(ui, width);
            let height = self.laid.paragraphs.last().map_or(0.0, |p| p.1);
            let (rect, resp) = ui.allocate_exact_size(vec2(width, height.max(ui.available_height())), Sense::click_and_drag());
            self.mouse(ui, st, &resp, rect.min.to_vec2(), whole);
            self.follow(ui, st, rect.min.to_vec2());
            self.draw(ui, st, &resp, rect.min.to_vec2());
            self.menu(st, &resp);
        });
    }

    fn mouse(&mut self, ui: &egui::Ui, st: &mut State, resp: &egui::Response, origin: Vec2, whole: Rect) {
        if resp.hovered() {
            ui.ctx().set_cursor_icon(CursorIcon::Text);
        }
        let Some(pointer) = resp.interact_pointer_pos().or(resp.hover_pos()) else { return };
        let at = self.piece_at(pointer - origin);
        let (primary, secondary, shift) = ui.input(|i| (i.pointer.primary_pressed(), i.pointer.secondary_pressed(), i.modifiers.shift));
        if resp.is_pointer_button_down_on() && secondary {
            // The menu is for what is chosen, or for what is under the mouse.
            if let Some(i) = at.filter(|i| self.range().is_none_or(|r| !r.contains(i))) {
                self.chosen = Some((i, i));
            }
            self.draft = None;
        }
        if resp.is_pointer_button_down_on() && primary {
            self.pressed = true;
            // Under the last line: nothing.
            let below = self.laid.paragraphs.last().is_none_or(|p| (pointer - origin).y > p.1);
            match (at, self.chosen) {
                _ if below => self.chosen = None,
                (Some(i), Some((from, _))) if shift => self.chosen = Some((from, i)),
                (Some(i), _) => {
                    self.chosen = Some((i, i));
                    st.set_cursor(self.read.pieces[i].start);
                    st.selection.clear();
                }
                _ => {}
            }
        }
        if self.pressed && resp.dragged_by(egui::PointerButton::Primary) {
            if let (Some(i), Some((from, _))) = (at, self.chosen) {
                self.chosen = Some((from, i));
            }
            // Beyond the edges, the text scrolls.
            let past = (pointer.y - whole.bottom()).max(0.0) + (pointer.y - whole.top()).min(0.0);
            if past != 0.0 {
                ui.scroll_with_delta(vec2(0.0, -past.clamp(-40.0, 40.0) * 0.4));
                ui.ctx().request_repaint();
            }
        }
        if resp.triple_clicked() {
            if let Some(r) = at.and_then(|i| self.read.paragraphs.iter().find(|r| r.contains(&i))) {
                self.chosen = Some((r.start, r.end - 1));
            }
        } else if resp.double_clicked() {
            self.chosen = at.map(|i| self.sentence(i));
        }
        if self.pressed && !ui.input(|i| i.pointer.primary_down()) {
            self.pressed = false;
            // The cursor is at the start of what is chosen, whichever way it was.
            if let Some(r) = self.range() {
                st.set_cursor(self.read.pieces[r.start].start);
                st.show_time = Some(st.cursor);
            }
        }
    }

    /// Keeps what is played, or what was found, in view.
    fn follow(&mut self, ui: &egui::Ui, st: &State, origin: Vec2) {
        let x = &self.read.pieces;
        let at = x.partition_point(|x| x.start <= st.cursor).checked_sub(1).filter(|i| st.cursor < x[*i].end);
        let last = self.playing;
        self.playing = at.or(last);
        // The wheel looks elsewhere: it is left alone until the next line.
        let line = |i: usize| self.laid.pieces.get(i).map(|r| r.top());
        let next = self.playing.filter(|i| st.playing && !self.pressed && last.and_then(line) != line(*i));
        if let Some(r) = self.reveal.take().or(next).and_then(|i| self.laid.pieces.get(i)) {
            let r = r.translate(origin).expand2(vec2(0.0, LINE));
            if !ui.clip_rect().contains_rect(r) {
                ui.scroll_to_rect(r, Some(egui::Align::Center));
            }
        }
    }

    fn draw(&self, ui: &egui::Ui, st: &State, resp: &egui::Response, origin: Vec2) {
        let p = ui.painter();
        let view = ui.clip_rect().translate(-origin);
        let chosen = self.range().unwrap_or(0..0);
        let found = self.found();
        let gone = match self.shown {
            Some(Tidy::Silences) => &self.read.silences[..],
            Some(Tidy::Hesitations) => &self.read.hesitations[..],
            None => &[],
        };
        let under = resp.hover_pos().and_then(|at| self.piece_at(at - origin)).filter(|i| resp.hover_pos().is_some_and(|at| self.laid.pieces[*i].translate(origin).contains(at)));
        let first = self.laid.paragraphs.partition_point(|p| p.1 < view.top());
        for (r, (top, _)) in self.read.paragraphs.iter().zip(&self.laid.paragraphs).skip(first).take_while(|(_, p)| p.0 < view.bottom()) {
            let head = pos2(0.0, *top) + origin;
            p.text(head + vec2(0.0, HEAD / 2.0), Align2::LEFT_CENTER, clock(self.read.pieces[r.start].start), theme::digits(theme::TINY), theme::FAINT);
            for i in r.clone() {
                let (piece, rect) = (&self.read.pieces[i], self.laid.pieces[i].translate(origin));
                let on = chosen.contains(&i);
                let mut back = rect.shrink2(vec2(0.0, 1.0));
                // What is chosen makes one block, up to the next piece on the line.
                if let Some(next) = r.contains(&(i + 1)).then(|| self.laid.pieces[i + 1].translate(origin)).filter(|n| on && chosen.contains(&(i + 1)) && n.top() == rect.top()) {
                    back.max.x = next.left();
                }
                let playing = piece.start <= st.cursor && st.cursor < piece.end;
                if on {
                    p.rect_filled(back, 0.0, theme::CHOSEN);
                } else if found.iter().any(|f| f.contains(&i)) {
                    p.rect_filled(back.expand2(vec2(1.0, 0.0)), 2.0, theme::faded(theme::MARK, 0.28));
                }
                if playing && piece.what != What::Pause {
                    p.hline(rect.x_range(), rect.bottom() - 2.0, Stroke::new(2.0, theme::CURSOR));
                }
                let middle = piece.start + piece.length().scale(0.5);
                let goes = gone.iter().any(|(a, b)| *a <= middle && middle < *b);
                draw_piece(p, piece, rect, on, under == Some(i), goes);
            }
        }
    }

    fn menu(&mut self, st: &mut State, resp: &egui::Response) {
        resp.context_menu(|ui| {
            let Some(r) = self.range() else {
                ui.close();
                return;
            };
            let entry = |text: &str, key: &str| egui::Button::new(theme::entry(&format!("{text}\t{key}")));
            if ui.add(entry(tr!("Delete"), &crate::keys::key_of(Cmd::Delete))).clicked() {
                self.remove(st, false);
                ui.close();
                return;
            }
            if ui.button(tr!("Keep only this text")).on_hover_text(tr!("Takes out all the rest of the voice")).clicked() {
                self.remove(st, true);
                ui.close();
                return;
            }
            ui.separator();
            if ui.add(entry(tr!("Copy the text"), &crate::keys::key_of(Cmd::Copy))).clicked() {
                ui.ctx().copy_text(self.words(r.clone()));
                ui.close();
            }
            if ui.button(tr!("Copy the whole text")).clicked() {
                ui.ctx().copy_text(self.words(0..self.read.pieces.len()));
                ui.close();
            }
            if ui.button(tr!("Render region on it")).clicked() {
                st.region = Some((self.read.pieces[r.start].start, self.read.pieces[r.end - 1].end));
                st.region_of_clip = None;
                st.use_region();
                ui.close();
            }
            let piece = &self.read.pieces[r.start];
            if r.len() == 1 && !piece.text.is_empty() {
                ui.separator();
                let (of, now) = (piece.of, piece.text.clone());
                ui.menu_button(tr!("Correct the word"), |ui| {
                    let fresh = self.draft.is_none();
                    let draft = self.draft.get_or_insert_with(|| now.clone());
                    let field = ui.add(egui::TextEdit::singleline(draft).desired_width(180.0));
                    if fresh {
                        field.request_focus();
                    }
                    if field.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)) {
                        let text = std::mem::take(draft);
                        self.draft = None;
                        st.doc.edit(n_("Correct the word"), |p| speech::correct(p, of, &text));
                        ui.close();
                    }
                });
            }
        });
    }
}

/// How wide a piece is drawn.
fn width_of(ui: &egui::Ui, x: &Piece) -> f32 {
    let wide = |text: String, size: f32| ui.painter().layout_no_wrap(text, theme::font(size), theme::TEXT).size().x;
    match x.what {
        What::Word => wide(x.text.clone(), SIZE),
        What::Hesitation => wide(x.text.clone(), SIZE) + 8.0,
        What::Noise => 18.0,
        What::Pause => wide(seconds(x.length().seconds()), theme::TINY) + 10.0,
    }
}

fn draw_piece(p: &egui::Painter, x: &Piece, rect: Rect, on: bool, hot: bool, goes: bool) {
    let chip = rect.shrink2(vec2(0.0, 4.0));
    let color = |rest: Color32| if goes { theme::BAD } else if on || hot { theme::BRIGHT } else { rest };
    let write = |text: &str, size: f32, color: Color32| p.text(rect.center(), Align2::CENTER_CENTER, text, theme::font(size), color);
    match x.what {
        What::Word => {
            write(&x.text, SIZE, color(theme::TEXT));
        }
        What::Hesitation => {
            p.rect_stroke(chip.expand2(vec2(0.0, 1.0)), 3.0, Stroke::new(1.0, theme::faded(color(theme::WARN), 0.6)), egui::StrokeKind::Inside);
            write(&x.text, SIZE, color(theme::WARN));
        }
        What::Noise => {
            write(icons::SPEAKER, theme::SMALL, color(theme::FAINT));
        }
        What::Pause if x.length().seconds() < SHOWN => {
            if hot || goes {
                p.rect_filled(Rect::from_center_size(rect.center(), vec2(4.0, 4.0)), 2.0, color(theme::DIM));
            }
        }
        What::Pause => {
            p.rect_filled(chip.shrink2(vec2(0.0, 0.5)), 3.0, if on { theme::faded(Color32::BLACK, 0.25) } else { theme::RAISED });
            write(&seconds(x.length().seconds()), theme::TINY, color(theme::DIM));
        }
    }
    if goes {
        p.hline(rect.x_range(), rect.center().y, Stroke::new(1.0, theme::BAD));
    }
}

/// Automated checks: words separated by commas. `open`, `trackN`, a model, `listen`, `A-B` (chooses
/// these pieces), `silences`, `hesitations`, `delete`, `keep`, `find:WORDS` (with `_` for the spaces).
pub fn automate(st: &mut State, ctx: &egui::Context, text: &str) {
    let mut panel = std::mem::take(&mut st.text);
    panel.load();
    st.speech.load();
    for word in text.split(',').map(str::trim) {
        panel.refresh(st);
        if word == "open" {
            st.show_tab(Tab::Text);
        } else if let Some(n) = word.strip_prefix("track").and_then(|n| n.parse::<usize>().ok()) {
            panel.track = st.doc.project.audio_tracks.get(n).map(|t| t.id);
        } else if let Some(what) = word.strip_prefix("find:") {
            panel.search = what.replace('_', " ");
            panel.searching = true;
            if let Some(r) = panel.found().first().cloned() {
                panel.go(st, &r);
            }
        } else if let Some((a, b)) = word.split_once('-').and_then(|(a, b)| Some((a.parse().ok()?, b.parse().ok()?))) {
            panel.go(st, &(a..b));
        } else {
            match word {
                "listen" => panel.listen(st, ctx),
                "silences" => panel.tidy(st, Tidy::Silences),
                "hesitations" => panel.tidy(st, Tidy::Hesitations),
                "delete" => panel.remove(st, false),
                "keep" => panel.remove(st, true),
                _ => {
                    st.speech.set_model(word);
                }
            }
        }
    }
    st.text = panel;
}

#[cfg(test)]
mod tests {
    use super::*;
    use rveg_engine::speech::{Sound, Spoken, Word};
    use rveg_engine::{AudioEvent, Document, MediaSource, VideoEvent};

    fn s(t: f64) -> Time {
        Time::from_seconds(t)
    }

    /// A recording of 12 s, picture and voice, said as "w0 w1 (euh) w3. … w8 w9 w10 w11."
    fn state() -> (State, Id) {
        let mut p = Project::new(Default::default());
        let film = p.add_media("rec.mp4", MediaSource::File { path: "nowhere/rec.mp4".into() });
        let group = Some(p.new_id());
        let (video, audio) = (p.add_video_track("Video").id, p.add_audio_track("Voice").id);
        let v = VideoEvent { group, ..VideoEvent::new(p.new_id(), film, s(0.0), s(12.0)) };
        let a = AudioEvent { group, ..AudioEvent::new(p.new_id(), film, s(0.0), s(12.0)) };
        p.video_tracks.iter_mut().find(|t| t.id == video).unwrap().add(v);
        p.audio_tracks.iter_mut().find(|t| t.id == audio).unwrap().add(a);
        let mut st = State::new(Document::new(p));
        let word = |i: i32| Word { start: s(f64::from(i)), end: s(f64::from(i) + 0.8), text: if i == 3 || i == 11 { format!("w{i}.") } else { format!("w{i}") }, glued: false };
        let words = (0..12).filter(|i| *i != 2 && !(4..8).contains(i)).map(word).collect();
        let part = Unheard { media: film, stream: 0, from: s(0.0), to: s(12.0) };
        st.speech.keep(&mut st.doc, "precise", &[part], vec![Spoken { language: "fr".into(), words, sounds: vec![Sound { start: s(2.0), end: s(2.6), hesitation: true }] }]);
        st.speech.inform(&mut st.doc);
        (st, audio)
    }

    fn read(st: &mut State) -> String {
        let mut panel = std::mem::take(&mut st.text);
        panel.refresh(st);
        let text = panel.words(0..panel.read.pieces.len());
        st.text = panel;
        text
    }

    fn act(st: &mut State, what: &str) {
        automate(st, &egui::Context::default(), what);
    }

    #[test]
    fn what_leaves_the_text_leaves_the_project() {
        let (mut st, audio) = state();
        assert_eq!(read(&mut st), "w0 w1 w3.\nw8 w9 w10 w11.");
        assert_eq!(st.text.track, Some(audio));
        let steps = st.doc.history.len();
        // The "euh" and the silence of 4 s, each in one step.
        act(&mut st, "hesitations");
        assert_eq!(st.doc.history.len(), steps + 1);
        let long = st.doc.project.duration();
        assert!(long < s(11.5) && long > s(11.0), "{long}");
        act(&mut st, "silences");
        assert!((long - st.doc.project.duration()).seconds() > 3.7);
        assert_eq!(read(&mut st), "w0 w1 w3. w8 w9 w10 w11.", "all the words are still there");
        // The sentence found, taken out; then only "w9".
        act(&mut st, "find:w9_W10");
        let r = st.text.range().unwrap();
        assert_eq!(st.text.words(r.clone()), "w9 w10");
        assert_eq!(st.cursor, st.text.read.pieces[r.start].start);
        act(&mut st, "delete");
        assert_eq!(read(&mut st), "w0 w1 w3. w8 w11.");
        assert!(st.text.chosen.is_none());
        act(&mut st, "find:w8,keep");
        assert_eq!(read(&mut st), "w8");
        let p = &st.doc.project;
        assert!(p.video_tracks[0].events.len() == 1 && p.audio_tracks[0].events.len() == 1 && p.duration() < s(1.3));
        for _ in 0..4 {
            assert!(st.doc.undo().is_some());
        }
        assert_eq!(st.doc.project.duration(), s(12.0));
    }

    #[test]
    fn a_track_can_be_left_alone() {
        let (mut st, _) = state();
        read(&mut st);
        let picture = st.doc.project.video_tracks[0].id;
        assert_eq!(st.text.cut(&st).len(), 2);
        st.text.with.insert(picture, false);
        assert_eq!(st.text.cut(&st).len(), 1);
        act(&mut st, "silences");
        assert_eq!(st.doc.project.video_tracks[0].events.len(), 1, "it goes on over the cut");
        assert!(st.doc.project.audio_tracks[0].events.len() == 2);
    }

    #[test]
    fn a_double_click_takes_a_sentence() {
        let (mut st, _) = state();
        read(&mut st);
        let t = &st.text;
        let at = |w: &str| t.read.pieces.iter().position(|x| x.text == w).unwrap();
        assert_eq!(t.sentence(at("w1")), (at("w0"), at("w3.")));
        assert_eq!(t.sentence(at("w11.")), (at("w8"), at("w11.")));
        assert_eq!(seconds(0.84), "0.8 s");
        assert_eq!(seconds(200.2), "3 min 20 s");
        assert_eq!((clock(s(75.4)), clock(s(3700.0))), ("1:15".into(), "1:01:40".into()));
    }
}
