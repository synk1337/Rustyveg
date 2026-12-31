//! What is said in a media: finding it ([`listen`]), knowing it again on the timeline ([`said`]) and
//! writing it as captions ([`captions`]).
//!
//! What is said belongs to the **media** ([`MediaItem::transcripts`](crate::MediaItem)), in its own
//! time, as the beat does: the clips that play it carry it along, cut, moved, slowed down or sped up.
//! A recording is listened to once.

use std::ops::Range;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use rveg_audio::AudioSource;
use rveg_audio::speech::{self as voice, Phrase};
use rveg_core::params::{ParamValue, Params};
use rveg_core::{Curve, Envelope, Keyframe, PluginRef, Time};
use rveg_media::speech::{Heard, MODELS, hear};
use rveg_video::title::{self, Title};
use serde::{Deserialize, Serialize};

use crate::subtitles::{self, Cue, TITLE};
use crate::{AudioEvent, Id, Project, ProjectSettings};

/// A word, with its punctuation, in the time of its media. In a project file:
/// `[start, end, " text"]`, in milliseconds, without the space if it is glued to the one before.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(from = "(i64, i64, String)", into = "(i64, i64, String)")]
pub struct Word {
    pub start: Time,
    pub end: Time,
    pub text: String,
    /// Written against the word before (Japanese, Chinese).
    pub glued: bool,
}

impl From<(i64, i64, String)> for Word {
    fn from((start, end, text): (i64, i64, String)) -> Word {
        let glued = !text.starts_with(' ');
        Word { start: Time::from_millis(start), end: Time::from_millis(end), text: text.trim_start().to_owned(), glued }
    }
}

impl From<Word> for (i64, i64, String) {
    fn from(w: Word) -> Self {
        let ms = |t: Time| (t.seconds() * 1000.0).round() as i64;
        (ms(w.start), ms(w.end), if w.glued { w.text } else { format!(" {}", w.text) })
    }
}

/// Something heard between the words, in the time of its media. In a project file:
/// `[start, end, hesitation]`, in milliseconds.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(from = "(i64, i64, bool)", into = "(i64, i64, bool)")]
pub struct Sound {
    pub start: Time,
    pub end: Time,
    /// "Euh", "um". Otherwise a laugh, a breath, a shout, a noise.
    pub hesitation: bool,
}

impl From<(i64, i64, bool)> for Sound {
    fn from((start, end, hesitation): (i64, i64, bool)) -> Sound {
        Sound { start: Time::from_millis(start), end: Time::from_millis(end), hesitation }
    }
}

impl From<Sound> for (i64, i64, bool) {
    fn from(s: Sound) -> Self {
        let ms = |t: Time| (t.seconds() * 1000.0).round() as i64;
        (ms(s.start), ms(s.end), s.hesitation)
    }
}

/// What is said in a part of a sound.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Spoken {
    pub language: String,
    pub words: Vec<Word>,
    pub sounds: Vec<Sound>,
}

/// How speech is listened to nowadays: what was heard before is heard again when it is needed.
pub const EDITION: u32 = 1;

/// What is said in a part of one of the sounds of a media. Those of the same sound never cover each
/// other.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Transcript {
    /// Which of its sounds, when it has several.
    #[serde(default, skip_serializing_if = "is_first")]
    pub stream: usize,
    /// The code of its language (`fr`).
    pub language: String,
    /// The model that heard it ([`rveg_media::speech::Model::id`]).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub model: String,
    /// The part of the media listened to.
    pub from: Time,
    pub to: Time,
    pub words: Vec<Word>,
    /// What is heard between them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sounds: Vec<Sound>,
    /// The [`EDITION`] that heard it.
    #[serde(default)]
    pub edition: u32,
}

fn is_first(n: &usize) -> bool {
    *n == 0
}

/// A part of a sound to listen to.
#[derive(Clone)]
pub struct Part {
    pub src: Arc<dyn AudioSource>,
    pub from: Time,
    pub to: Time,
}

/// A piece already listened to: of which part, where it is in it, its voice, and what was heard.
struct Told {
    part: usize,
    from: i64,
    samples: usize,
    voice: voice::Voice,
    language: String,
    phrases: Vec<Phrase>,
}

/// What is said in each of `parts` (of sounds at the same rate), written down with the model `model`
/// in `language` (`None`: the one they are in). `done` is told how far it
/// is, from 0 to 1.
pub fn listen(parts: &[Part], model: &Path, language: Option<&str>, done: &(dyn Fn(f32) + Sync), stop: &AtomicBool) -> Result<Vec<Spoken>, String> {
    let Some(rate) = parts.first().map(|p| p.src.sample_rate()) else { return Ok(Vec::new()) };
    let whole = parts.iter().map(|p| (p.to - p.from).seconds()).sum::<f64>().max(1e-3);
    // The seconds of the parts before each one.
    let before: Vec<f64> = parts.iter().scan(0.0, |sum, p| Some(std::mem::replace(sum, *sum + (p.to - p.from).seconds()))).collect();
    let told = Mutex::new(Vec::<Told>::new());
    let mut pieces = parts.iter().enumerate().flat_map(|(i, p)| voice::pieces(p.src.as_ref(), p.from, p.to).map(move |piece| (i, piece)));
    let next = || {
        let (part, p) = pieces.next()?;
        done(((before[part] + p.from as f64 / f64::from(rate) - parts[part].from.seconds()) / whole).clamp(0.0, 1.0) as f32);
        told.lock().expect("pieces").push(Told { part, from: p.from, samples: p.samples.len(), voice: p.voice, language: String::new(), phrases: Vec::new() });
        Some(p.samples)
    };
    let mut heard = Vec::new();
    hear(model, language, rate, next, |h| heard.push(h), stop)?;
    let mut told = told.into_inner().expect("pieces");
    let fill = |told: &mut Vec<Told>, heard: Vec<Heard>, of: &dyn Fn(usize) -> usize| {
        for h in heard {
            let Some(t) = told.get_mut(of(h.piece)) else { continue };
            // Past the end of the sound of its piece, only silence follows: what is heard there is made up.
            let length = t.samples as f64 / f64::from(rate);
            if let Some(text) = voice::clean(&h.phrase.text).filter(|_| h.phrase.start < length - 0.1) {
                t.phrases.push(Phrase { end: h.phrase.end.min(length), text, ..h.phrase });
                t.language = h.language;
            }
        }
    };
    fill(&mut told, heard, &|i| i);
    let main = language.map(str::to_owned).or_else(|| main_language(&told)).unwrap_or_default();
    // A few words may be taken for another language: they are heard again in that of the others.
    let doubt = |t: &Told| t.language != main && !t.phrases.is_empty() && letters(t) < 60;
    let again: Vec<usize> = (0..told.len()).filter(|&i| language.is_none() && doubt(&told[i])).collect();
    if !again.is_empty() && !stop.load(Ordering::Relaxed) {
        let mut sounds = Vec::new();
        for &i in &again {
            let t = &mut told[i];
            t.phrases.clear();
            sounds.push((t.part, t.from, t.samples));
        }
        let mut sounds = sounds.into_iter();
        let next = || {
            let (part, from, len) = sounds.next()?;
            Some(voice::sound(parts[part].src.as_ref(), from, len))
        };
        let mut heard = Vec::new();
        hear(model, Some(&main), rate, next, |h| heard.push(h), stop)?;
        fill(&mut told, heard, &|i| again.get(i).copied().unwrap_or(usize::MAX));
    }
    forget_echoes(&mut told);
    let mut out: Vec<Spoken> = parts.iter().map(|_| Spoken { language: main.clone(), ..Spoken::default() }).collect();
    for (i, Spoken { language, words, sounds }) in out.iter_mut().enumerate() {
        let of = || told.iter().filter(|t| t.part == i);
        if let Some(own) = main_language(of()) {
            *language = own;
        }
        for t in of() {
            let start = t.from as f64 / f64::from(rate);
            let at = |s: f64| Time::from_seconds(start + s);
            let (said, between) = voice::place(&t.phrases, &t.voice);
            sounds.extend(between.into_iter().map(|s| Sound { start: at(s.start), end: at(s.end), hesitation: s.hesitation }));
            words.extend(said.into_iter().map(|w| Word { start: at(w.start), end: at(w.end), text: w.text, glued: w.glued }));
        }
    }
    Ok(out)
}

fn letters(t: &Told) -> usize {
    t.phrases.iter().map(|p| p.text.chars().filter(|c| c.is_alphanumeric()).count()).sum()
}

/// The language most is said in.
fn main_language<'a>(told: impl IntoIterator<Item = &'a Told>) -> Option<String> {
    let mut count: Vec<(&str, usize)> = Vec::new();
    for t in told.into_iter().filter(|t| !t.phrases.is_empty()) {
        match count.iter_mut().find(|c| c.0 == t.language) {
            Some(c) => c.1 += letters(t),
            None => count.push((&t.language, letters(t))),
        }
    }
    count.into_iter().max_by_key(|c| c.1).map(|c| c.0.to_owned())
}

/// A recognizer lost in a noise says the same sentence over and over: beyond twice in a row, it goes.
fn forget_echoes(told: &mut [Told]) {
    let mut last = String::new();
    let mut times = 0;
    for p in told.iter_mut().map(|t| &mut t.phrases) {
        p.retain(|p| {
            times = if p.text == last { times + 1 } else { 1 };
            last.clone_from(&p.text);
            times <= 2
        });
    }
}

// ---------------------------------------------------------------------------------------------
// On the timeline

/// A word as it is heard on the timeline.
#[derive(Clone, Debug, PartialEq)]
pub struct Said {
    pub start: Time,
    pub end: Time,
    pub text: String,
    pub glued: bool,
    /// The media it is said in, and when.
    pub of: (Id, Time),
}

/// A part of a media whose words are not known yet.
#[derive(Clone, Debug, PartialEq)]
pub struct Unheard {
    pub media: Id,
    pub stream: usize,
    pub from: Time,
    pub to: Time,
}

/// Whether what was heard answers to these wishes: the language, and a model at least as good.
fn answers(t: &Transcript, language: Option<&str>, model: &str) -> bool {
    let rank = |id: &str| MODELS.iter().position(|m| m.id == id).unwrap_or(usize::MAX);
    t.edition >= EDITION && language.is_none_or(|l| l == t.language) && rank(&t.model) <= rank(model)
}

/// What is to be listened to before the words of `events` are known, in `language` (`None`: any) and
/// with a model as good as `model`. `length`: how long a sound of a media is.
pub fn unheard<'a>(p: &Project, events: impl IntoIterator<Item = &'a AudioEvent>, language: Option<&str>, model: &str, length: impl Fn(Id, usize) -> Option<Time>) -> Vec<Unheard> {
    // A little around what a clip plays: a word cut by its edge is heard whole. Parts near each other
    // make one: they are heard better together.
    let (around, near, least) = (Time::from_seconds(1.0), Time::from_seconds(5.0), Time::from_seconds(0.3));
    let mut parts: Vec<Unheard> = events
        .into_iter()
        .filter_map(|e| {
            let (a, b) = e.played();
            let (from, to) = ((a - around).max(Time::ZERO), (b + around).min(length(e.media, e.stream)?));
            (to - from > least).then_some(Unheard { media: e.media, stream: e.stream, from, to })
        })
        .collect();
    parts.sort_by_key(|u| (u.media, u.stream, u.from));
    parts.dedup_by(|b, a| {
        let together = (a.media, a.stream) == (b.media, b.stream) && b.from <= a.to + near;
        if together {
            a.to = a.to.max(b.to);
        }
        together
    });
    let mut out = Vec::new();
    for u in parts {
        let mut known: Vec<&Transcript> = p.media_item(u.media).map_or(&[][..], |m| &m.transcripts).iter().filter(|t| t.stream == u.stream && answers(t, language, model)).collect();
        known.sort_by_key(|t| t.from);
        let mut at = u.from;
        for (from, to) in known.iter().map(|t| (t.from, t.to)).chain([(u.to, Time::MAX)]) {
            let gap = Unheard { from: at, to: from.min(u.to), ..u.clone() };
            // Between two parts already heard, the second around an edge is no reason to listen again.
            if gap.to - gap.from > if at == u.from && from >= u.to { least } else { around } {
                out.push(gap);
            }
            at = at.max(to);
        }
    }
    out
}

/// Keeps what was heard in a media, in place of what was known of the same part.
pub fn learn(p: &mut Project, media: Id, heard: Transcript) {
    if let Some(m) = p.media.iter_mut().find(|m| m.id == media) {
        add(&mut m.transcripts, heard);
    }
}

/// [`learn`] for the transcripts of a media.
pub fn add(all: &mut Vec<Transcript>, heard: Transcript) {
    let mut kept = Vec::new();
    for t in all.drain(..) {
        if t.stream != heard.stream || t.to <= heard.from || t.from >= heard.to {
            kept.push(t);
            continue;
        }
        for (from, to) in [(t.from, heard.from), (heard.to, t.to)] {
            if to > from {
                let words = t.words.iter().filter(|w| (from..to).contains(&w.middle())).cloned().collect();
                let sounds = t.sounds.iter().filter(|s| (from..to).contains(&middle(s.start, s.end))).copied().collect();
                kept.push(Transcript { from, to, words, sounds, ..t.clone() });
            }
        }
    }
    kept.push(heard);
    kept.sort_by_key(|t| (t.stream, t.from));
    *all = kept;
}

/// Whether `all` (the transcripts of a media) hold what `t` heard, in one part or several.
pub fn holds(all: &[Transcript], t: &Transcript) -> bool {
    let near = Time::from_millis(50);
    let alike = |k: &&Transcript| (k.stream, &k.language, &k.model, k.edition) == (t.stream, &t.language, &t.model, t.edition);
    // They are in order.
    let reached = all.iter().filter(alike).fold(t.from, |at, k| if k.from <= at + near { at.max(k.to) } else { at });
    reached + near >= t.to
}

/// Writes `text` in place of the word that starts at `start` in the sound `stream` of a media.
pub fn correct(p: &mut Project, (media, stream, start): (Id, usize, Time), text: &str) {
    let words = p.media.iter_mut().filter(|m| m.id == media).flat_map(|m| &mut m.transcripts).filter(|t| t.stream == stream).flat_map(|t| &mut t.words);
    let text = text.trim();
    for w in words.filter(|w| w.start == start && !text.is_empty()) {
        text.clone_into(&mut w.text);
    }
}

impl Word {
    fn middle(&self) -> Time {
        middle(self.start, self.end)
    }
}

fn middle(start: Time, end: Time) -> Time {
    start + (end - start).scale(0.5)
}

/// When the event `e` plays each of `spans` of its media (sorted), on the timeline: those whose
/// middle it plays, forward.
pub(crate) fn heard_at(e: &AudioEvent, spans: &[(Time, Time)]) -> Vec<(usize, Time, Time)> {
    let middles: Vec<Time> = spans.iter().map(|s| middle(s.0, s.1)).collect();
    let mut out: Vec<(usize, Time, Time)> = e
        .locals_of(&middles)
        .into_iter()
        .filter_map(|(i, at)| {
            let speed = e.playback_rate * e.velocity.as_ref().map_or(1.0, |v| v.value_at(at));
            let half = (spans[i].1 - spans[i].0).scale(0.5 / speed.max(0.05));
            (speed > 0.0).then(|| (i, e.start + (at - half).max(Time::ZERO), e.start + (at + half).min(e.length)))
        })
        .collect();
    out.sort_by_key(|s| s.1);
    out
}

/// The words the event `e` says, where it says them: those whose middle it plays, forward.
pub fn said(p: &Project, e: &AudioEvent) -> Vec<Said> {
    let known = p.media_item(e.media).map_or(&[][..], |m| &m.transcripts).iter().filter(|t| t.stream == e.stream);
    let words: Vec<&Word> = known.flat_map(|t| &t.words).collect();
    let spans: Vec<(Time, Time)> = words.iter().map(|w| (w.start, w.end)).collect();
    let word = |(i, start, end): (usize, Time, Time)| Said { start, end, text: words[i].text.clone(), glued: words[i].glued, of: (e.media, words[i].start) };
    heard_at(e, &spans).into_iter().map(word).collect()
}

/// The words of several events, in order. One that two clips share, on each side of a cut or in a
/// crossfade, is said once.
pub fn said_by<'a>(p: &Project, events: impl IntoIterator<Item = &'a AudioEvent>) -> Vec<Said> {
    let mut out: Vec<Said> = events.into_iter().flat_map(|e| said(p, e)).collect();
    out.sort_by_key(|w| w.start);
    out.dedup_by(|b, a| {
        let same = a.of == b.of && b.start <= a.end + Time::from_seconds(0.05);
        if same {
            a.end = a.end.max(b.end);
        }
        same
    });
    out
}

/// The language of most of what `events` say; empty: they say nothing.
pub fn language_of<'a>(p: &Project, events: impl IntoIterator<Item = &'a AudioEvent>) -> String {
    let mut said: Vec<(&str, usize)> = Vec::new();
    for e in events {
        let (a, b) = e.played();
        for t in p.media_item(e.media).map_or(&[][..], |m| &m.transcripts).iter().filter(|t| t.stream == e.stream) {
            let words = t.words.iter().filter(|w| (a..b).contains(&w.middle())).count();
            match said.iter_mut().find(|s| s.0 == t.language) {
                Some(s) => s.1 += words,
                None => said.push((&t.language, words)),
            }
        }
    }
    said.into_iter().filter(|s| s.1 > 0).max_by_key(|s| s.1).map(|s| s.0.to_owned()).unwrap_or_default()
}

// ---------------------------------------------------------------------------------------------
// Captions

/// `text` as if it were said in `seconds`, to show a style on it.
pub fn example(text: &str, seconds: f64) -> Vec<Said> {
    let words = voice::place(&[Phrase { start: 0.0, end: seconds, text: text.to_owned() }], &voice::Voice::even((seconds / voice::STEP) as usize)).0;
    // Each as long as it is written.
    let long = |w: &voice::Word| width(&w.text) as f64 + 2.0;
    let (whole, mut at) = (words.iter().map(long).sum::<f64>().max(1.0), 0.0);
    let mut next = |w: &voice::Word| {
        let start = Time::from_seconds(at);
        at += seconds * long(w) / whole;
        (start, Time::from_seconds(at))
    };
    let said = |w: voice::Word| {
        let (start, end) = next(&w);
        Said { start, end, text: w.text, glued: w.glued, of: (Id(0), start) }
    };
    words.into_iter().map(said).collect()
}

/// How much a caption shows at a time.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Pace {
    /// Sentences, on two lines at most.
    #[default]
    Lines,
    /// A few words, on one line.
    Few,
    /// One word.
    Word,
}

/// Words shown together.
#[derive(Clone, Debug, PartialEq)]
pub struct Caption {
    pub start: Time,
    pub end: Time,
    pub words: Vec<Said>,
    /// The word its second line starts with (0: it has one line).
    pub turn: usize,
}

/// The room a word takes, in letters: a kanji is as wide as two.
fn width(text: &str) -> usize {
    text.chars().map(|c| if matches!(c, '\u{1100}'..='\u{115f}' | '\u{2e80}'..='\u{9fff}' | '\u{ac00}'..='\u{d7a3}' | '\u{f900}'..='\u{faff}' | '\u{ff00}'..='\u{ff60}') { 2 } else { 1 }).sum()
}

fn length(words: &[Said]) -> usize {
    words.iter().enumerate().map(|(i, w)| width(&w.text) + usize::from(i > 0 && !w.glued)).sum()
}

fn ends_sentence(w: &str) -> bool {
    w.ends_with(['.', '?', '!', '…', '。', '？', '！'])
}

fn pauses(w: &str) -> bool {
    w.ends_with([',', ';', ':', '、', '，', '；', '：'])
}

/// The captions of `words` (in order), whose lines hold `line` letters. They end where a sentence, a
/// phrase or a breath does, rather than after a small word, and stay until the next one comes when it
/// comes soon.
pub fn captions(words: &[Said], pace: Pace, line: usize) -> Vec<Caption> {
    let cuts: Vec<Range<usize>> = match pace {
        Pace::Word => (0..words.len()).map(|i| i..i + 1).collect(),
        Pace::Few => groups(words, line.min(18), 4, 0.35, 2.5),
        Pace::Lines => groups(words, 2 * line, 24, 0.8, 6.5),
    };
    let mut out: Vec<Caption> = cuts
        .into_iter()
        .map(|r| {
            let w = &words[r];
            let turn = if pace == Pace::Lines && length(w) > line { turn(w, line) } else { 0 };
            Caption { start: w[0].start, end: w[w.len() - 1].end, words: w.to_vec(), turn }
        })
        .collect();
    let s = Time::from_seconds;
    for i in 0..out.len() {
        let next = out.get(i + 1).map_or(Time::MAX, |n| n.start);
        let c = &mut out[i];
        // Long enough to be read; no blink before the next one.
        let end = (c.end + s(0.25)).max(c.start + s(if pace == Pace::Lines { 1.0 } else { 0.4 }));
        c.end = if next <= end + s(0.4) { next.max(c.start) } else { end };
    }
    out.retain(|c| c.end > c.start);
    out
}

/// The words cut into groups of at most `room` letters and `most` words, without a pause of `breath`
/// seconds inside, nor longer than `long`: the cuts that cost the least all together.
fn groups(words: &[Said], room: usize, most: usize, breath: f64, long: f64) -> Vec<Range<usize>> {
    let n = words.len();
    let gap = |i: usize| (words[i].start - words[i - 1].end).seconds();
    let mut cost = vec![f64::MAX; n + 1];
    let mut from = vec![0; n + 1];
    cost[0] = 0.0;
    for end in 1..=n {
        let last = &words[end - 1];
        // How good a place this is to stop.
        let stop = if end == n || ends_sentence(&last.text) {
            0.0
        } else if gap(end) > breath {
            0.1
        } else if pauses(&last.text) {
            0.25
        } else if words[end].glued {
            0.8
        } else {
            // Not after a small word, which belongs with the next one.
            match last.text.chars().count() {
                0..=2 => 1.5,
                3 => 1.1,
                _ => 0.8,
            }
        };
        let (mut letters, mut sentences, mut commas) = (0, 0, 0);
        for start in (end.saturating_sub(most)..end).rev() {
            let w = &words[start];
            letters += width(&w.text) + usize::from(start + 1 < end && !words[start + 1].glued);
            let inside = start + 1 < end;
            sentences += usize::from(inside && ends_sentence(&w.text));
            commas += usize::from(inside && most <= 4 && pauses(&w.text));
            let alone = start + 1 == end;
            if !alone && (letters > room || gap(start + 1) > breath) {
                break;
            }
            let lasts = (last.end - w.start).seconds();
            let fill = letters as f64 / room as f64;
            let short = (0.6 - fill).max(0.0);
            let c = cost[start] + 0.3 + stop + 1.5 * short * short + 0.7 * sentences as f64 + 0.6 * f64::from(commas > 0) + (lasts - long).max(0.0);
            if c < cost[end] {
                (cost[end], from[end]) = (c, start);
            }
        }
    }
    let mut out = Vec::new();
    let mut end = n;
    while end > 0 {
        out.push(from[end]..end);
        end = from[end];
    }
    out.reverse();
    out
}

/// The word that starts the second line: both lines about as long, the first one ending well.
fn turn(words: &[Said], line: usize) -> usize {
    let cost = |i: usize| {
        let (a, b) = (length(&words[..i]), length(&words[i..]));
        let over = a.saturating_sub(line) + b.saturating_sub(line);
        let before = &words[i - 1].text;
        let place = if ends_sentence(before) || pauses(before) { -6 } else if before.chars().count() <= 3 { 5 } else { 0 };
        100 * over as i64 + a.abs_diff(b) as i64 + place
    };
    (1..words.len()).min_by_key(|&i| cost(i)).unwrap_or(0)
}

impl Caption {
    /// Its words, on its lines.
    pub fn text(&self) -> String {
        let mut out = String::new();
        for (i, w) in self.words.iter().enumerate() {
            if i > 0 && i == self.turn {
                out.push('\n');
            } else if i > 0 && !w.glued {
                out.push(' ');
            }
            out += &w.text;
        }
        out
    }

    /// Where the highlight of a title is, in percent of its letters, so that each word lights up when
    /// it is said, from the start of the caption. `along`: it goes through the letters.
    pub fn highlight(&self, along: bool) -> Envelope<f32> {
        // Glued words are one for a title: its letters light up all the same.
        let letters: Vec<usize> = self.words.iter().map(|w| w.text.chars().filter(|c| !c.is_whitespace()).count()).collect();
        let whole = letters.iter().sum::<usize>().max(1) as f32;
        let mut before = 0;
        let mut keys: Vec<Keyframe<f32>> = Vec::new();
        for (w, n) in self.words.iter().zip(&letters) {
            let percent = |x: f32| 100.0 * x / whole;
            let at = (w.start - self.start).max(Time::ZERO);
            // At the same moment, what comes next wins: a word that follows without a pause still
            // fills up.
            keys.retain(|k| k.time < at);
            if along {
                keys.push(Keyframe::new(at, percent(before as f32), Curve::Linear));
                keys.push(Keyframe::new((w.end - self.start).max(at), percent((before + n) as f32), Curve::Hold));
            } else {
                // In the middle of its first letter: the title lights the whole word.
                keys.push(Keyframe::new(at, percent(before as f32 + 0.5), Curve::Hold));
            }
            before += n;
        }
        keys.dedup_by(|b, a| b.time <= a.time);
        Envelope::from_keys(keys).animated()
    }

    fn cue(&self) -> Cue {
        Cue { start: self.start, end: self.end, text: self.text() }
    }
}

/// How captions are written.
#[derive(Clone, Debug, PartialEq)]
pub struct Writing {
    /// The effects of their clips, whose first title shows them.
    pub style: Vec<PluginRef>,
    pub pace: Pace,
    pub capitals: bool,
    /// Without it, only question and exclamation marks stay.
    pub punctuation: bool,
}

/// The share of the width of the picture that a caption may fill.
const WIDEST: f32 = 0.9;

impl Writing {
    fn title(&self) -> Option<&PluginRef> {
        self.style.iter().find(|f| f.plugin == TITLE)
    }

    fn dress(&self, word: &str) -> String {
        let word = if self.punctuation { word } else { word.trim_matches(['.', ',', ';', ':', '…', '、', '，', '。', '；', '：', '"', '«', '»', '“', '”', '„', '\u{a0}', '\u{202f}']) };
        if self.capitals { word.to_uppercase() } else { word.to_owned() }
    }

    /// The width of `text` in this style, over that of a picture of `w` × `h` pixels.
    fn width(&self, text: &str, (w, h): (u32, u32)) -> f32 {
        let Some(f) = self.title() else { return 0.0 };
        let p = Params::new(Title::INFO.params, &f.params);
        let at = title::placement_of(&p, text, w, h);
        2.0 * at.half[0] / w.max(1) as f32
    }

    /// The letters a line holds, for these words.
    fn line(&self, words: &[Said], size: (u32, u32)) -> usize {
        let sample: String = words.iter().take(60).map(|w| self.dress(&w.text) + " ").collect();
        let (letters, room) = (width(sample.trim_end()), self.width(sample.trim_end(), size));
        if letters == 0 || room <= 0.0 { 42 } else { ((WIDEST * letters as f32 / room) as usize).clamp(6, 42) }
    }

    /// The same for a picture narrower than 16:9, for which the styles are made: a little smaller, for
    /// a line to hold a few words, and in an upright one above what the applications write at the
    /// bottom.
    fn narrowed(&self, (w, h): (u32, u32)) -> Writing {
        let mut own = self.clone();
        let shape = w as f32 / h.max(1) as f32 / (16.0 / 9.0);
        if let Some(f) = own.style.iter_mut().find(|f| f.plugin == TITLE && shape < 0.99) {
            let p = Params::new(Title::INFO.params, &f.params);
            let (size, y) = (p.float("size", Time::ZERO), p.float("center_y", Time::ZERO));
            f.params.insert("size".to_owned(), (size * shape.powf(0.38)).into());
            if shape < 0.45 && y > 22.0 {
                f.params.insert("center_y".to_owned(), 22.0.into());
            }
        }
        own
    }

    /// The captions of `words` for a picture of this size, each with the effects of its clip.
    pub fn write(&self, words: &[Said], settings: &ProjectSettings) -> Vec<(Caption, Vec<PluginRef>)> {
        let size = (settings.width, settings.height);
        self.narrowed(size).write_at(words, size)
    }

    fn write_at(&self, words: &[Said], size: (u32, u32)) -> Vec<(Caption, Vec<PluginRef>)> {
        let mut list = captions(words, self.pace, self.line(words, size));
        for c in &mut list {
            // A sign alone goes with its punctuation.
            let turn = c.words.get(c.turn).map(|w| w.start).filter(|_| c.turn > 0);
            c.words.iter_mut().for_each(|w| w.text = self.dress(&w.text));
            c.words.retain(|w| !w.text.is_empty());
            c.turn = turn.and_then(|t| c.words.iter().position(|w| w.start >= t)).unwrap_or(0);
        }
        list.retain(|c| !c.words.is_empty());
        list.into_iter().map(|c| (self.chain(&c, size), c)).map(|(chain, c)| (c, chain)).collect()
    }

    fn chain(&self, c: &Caption, size: (u32, u32)) -> Vec<PluginRef> {
        let mut chain = self.style.clone();
        let Some(f) = chain.iter_mut().find(|f| f.plugin == TITLE) else { return chain };
        let text = c.text();
        let p = Params::new(Title::INFO.params, &f.params);
        let (lit, length) = (p.choice("highlight"), (c.end - c.start).seconds() as f32);
        let mut set = Vec::new();
        // Words written against each other are one for a title: the light goes through their letters.
        let glued = c.words.iter().skip(1).any(|w| w.glued);
        let light = match (self.pace, lit) {
            (_, 0) | (Pace::Word, 1 | 2) => 0,
            (_, 1 | 2) if glued => 3,
            (_, l) => l,
        };
        if lit != 0 {
            set.push(("highlight", ParamValue::Choice(light)));
        }
        if light != 0 {
            set.push(("highlight_at", c.highlight(light == 3).into()));
        }
        // It comes in and goes out fast enough to be read.
        for (kind, id, share) in [("anim_in", "in_duration", 0.4), ("anim_out", "out_duration", 0.25)] {
            if p.choice(kind) != 0 && p.float(id, Time::ZERO) > share * length {
                set.push((id, (share * length).max(0.1).into()));
            }
        }
        // A word longer than the picture is wide.
        let room = self.width(&text, size);
        if room > WIDEST {
            set.push(("size", (p.float("size", Time::ZERO) * WIDEST / room).into()));
        }
        set.push(("text", ParamValue::Text(text)));
        f.params.extend(set.into_iter().map(|(id, v)| (id.to_owned(), v)));
        chain
    }
}

/// Puts `list` on a new video track at the top, one title clip each. Returns the track's id.
pub fn place(p: &mut Project, list: &[(Caption, Vec<PluginRef>)], picture: &str, track: &str) -> Id {
    let cues: Vec<Cue> = list.iter().map(|(c, _)| c.cue()).collect();
    let index = subtitles::place(p, &cues, p.settings.frame_rate, picture, track, |i, _| list[i].1.clone());
    p.video_tracks[index].id
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::MediaSource;

    fn s(t: f64) -> Time {
        Time::from_seconds(t)
    }

    /// The words of `text`, one every 0.3 s, with a pause of a second at each `|`.
    fn say(text: &str) -> Vec<Said> {
        let mut at = 0.0;
        let mut out = Vec::new();
        for w in text.split_whitespace() {
            if w == "|" {
                at += 1.0;
                continue;
            }
            out.push(Said { start: s(at), end: s(at + 0.28), text: w.into(), glued: false, of: (Id(1), s(at)) });
            at += 0.3;
        }
        out
    }

    fn texts(c: &[Caption]) -> Vec<String> {
        c.iter().map(Caption::text).collect()
    }

    #[test]
    fn captions_stop_where_sentences_do() {
        let words = say("Today I want to show you how I won this round in under ten minutes. | Watch out, there is an enemy right behind the wall.");
        let lines = captions(&words, Pace::Lines, 38);
        assert_eq!(texts(&lines), ["Today I want to show you how I won\nthis round in under ten minutes.", "Watch out, there is an enemy\nright behind the wall."].map(str::to_owned).to_vec());
        assert!(lines[0].end < lines[1].start, "the pause shows nothing");
        let few = captions(&words, Pace::Few, 38);
        assert!(few.iter().all(|c| length(&c.words) <= 18 && c.words.len() <= 4 && c.turn == 0), "{:?}", texts(&few));
        assert!(few.windows(2).all(|c| c[0].end <= c[1].start));
        assert_eq!(few.iter().map(|c| c.words.len()).sum::<usize>(), words.len(), "every word is shown");
        assert_eq!(texts(&few)[..5], ["Today I want", "to show you", "how I won this", "round in under", "ten minutes."].map(str::to_owned), "not cut after a small word");
        assert!(few.iter().any(|c| c.text() == "Watch out,"), "{:?}", texts(&few));
        let one = captions(&words, Pace::Word, 38);
        assert_eq!(one.len(), words.len());
        assert_eq!(one[0].end, one[1].start, "no blink between two words");
        assert!(captions(&[], Pace::Lines, 38).is_empty());
    }

    #[test]
    fn each_word_lights_up_when_it_is_said() {
        let c = &captions(&say("one two three"), Pace::Lines, 38)[0];
        let at = c.highlight(false);
        // 11 letters: the words start at 0, 3 and 6.
        for (t, letter) in [(0.1, 0.5), (0.31, 3.5), (0.65, 6.5), (0.9, 6.5)] {
            assert!((at.value_at(s(t)) * 0.11 - letter).abs() < 1e-3, "at {t}: {}", at.value_at(s(t)));
        }
        let along = c.highlight(true);
        assert!((along.value_at(s(0.14)) * 0.11 - 1.5).abs() < 0.02 && along.value_at(s(0.88)) > 99.9);
        // Without a pause between them, each word still fills up while it is said.
        let word = |start: f64, text: &str| Said { start: s(start), end: s(start + 1.0), text: text.into(), glued: false, of: (Id(1), s(start)) };
        let c = Caption { start: s(0.0), end: s(2.0), words: vec![word(0.0, "one"), word(1.0, "two")], turn: 0 };
        let along = c.highlight(true);
        for (t, percent) in [(0.5, 25.0), (1.0, 50.0), (1.5, 75.0), (2.0, 100.0)] {
            assert!((along.value_at(s(t)) - percent).abs() < 0.1, "at {t}: {}", along.value_at(s(t)));
        }
    }

    #[test]
    fn words_follow_their_clip() {
        let mut p = Project::new(Default::default());
        let media = p.add_media("voice", MediaSource::File { path: "voice.wav".into() });
        let words = (0..10).map(|i| Word { start: s(i as f64), end: s(i as f64 + 0.5), text: i.to_string(), glued: false }).collect();
        p.media[0].transcripts.push(Transcript { stream: 0, language: "en".into(), model: "light".into(), from: s(0.0), to: s(10.0), words, sounds: Vec::new(), edition: EDITION });
        let id = p.new_id();
        let mut e = AudioEvent::new(id, media, s(20.0), s(3.0));
        e.take_offset = s(4.0);
        let list = said(&p, &e);
        assert_eq!(list.iter().map(|w| w.text.as_str()).collect::<Vec<_>>(), ["4", "5", "6"]);
        assert!((list[1].start - s(21.0)).seconds().abs() < 1e-6 && (list[1].end - s(21.5)).seconds().abs() < 1e-6);
        // Twice as fast: twice as many words, half as long.
        e.playback_rate = 2.0;
        let list = said(&p, &e);
        assert_eq!(list.len(), 6);
        assert!((list[1].start - s(20.5)).seconds().abs() < 1e-6 && (list[1].end - s(20.75)).seconds().abs() < 1e-6);
        assert_eq!(language_of(&p, [&e]), "en");
        // Another sound of the same recording was not listened to.
        e.stream = 1;
        assert!(said(&p, &e).is_empty() && language_of(&p, [&e]).is_empty());
        // Saved small, and read back the same.
        let json = serde_json::to_string(&p.media[0].transcripts).unwrap();
        assert!(json.contains(r#"[1000,1500," 1"]"#), "{json}");
        assert_eq!(serde_json::from_str::<Vec<Transcript>>(&json).unwrap(), p.media[0].transcripts);
    }

    #[test]
    fn a_recording_is_listened_to_once() {
        let mut p = Project::new(Default::default());
        let media = p.add_media("voice", MediaSource::File { path: "voice.wav".into() });
        let clip = |start: f64, from: f64, length: f64| AudioEvent { take_offset: s(from), ..AudioEvent::new(Id(90), media, s(start), s(length)) };
        let ask = |p: &Project, clips: &[AudioEvent], language: Option<&str>, model: &str| unheard(p, clips, language, model, |_, _| Some(s(100.0))).iter().map(|u| (u.from.seconds(), u.to.seconds())).collect::<Vec<_>>();
        // Two clips near each other are heard together, with a second around; not past the ends.
        let clips = [clip(0.0, 0.5, 4.0), clip(4.0, 8.0, 2.0), clip(6.0, 97.0, 3.0)];
        assert_eq!(ask(&p, &clips, None, "precise"), [(0.0, 11.0), (96.0, 100.0)]);
        let heard = |from: f64, to: f64, model: &str, words: &[f64]| Transcript {
            stream: 0,
            language: "fr".into(),
            model: model.into(),
            from: s(from),
            to: s(to),
            words: words.iter().map(|t| Word { start: s(*t), end: s(t + 0.4), text: format!("{model}{t}"), glued: false }).collect(),
            sounds: Vec::new(),
            edition: EDITION,
        };
        learn(&mut p, media, heard(0.0, 11.0, "precise", &[1.0, 6.0, 10.0]));
        assert_eq!(ask(&p, &clips, None, "precise"), [(96.0, 100.0)]);
        assert_eq!(ask(&p, &clips, Some("fr"), "light"), [(96.0, 100.0)], "heard better than asked");
        assert_eq!(ask(&p, &clips, Some("en"), "precise").len(), 2, "another language");
        // A clip that goes further: only the rest.
        assert_eq!(ask(&p, &[clip(0.0, 2.0, 18.0)], None, "precise"), [(11.0, 21.0)]);
        // Heard again in the middle: each word once.
        learn(&mut p, media, heard(5.0, 8.0, "light", &[6.0]));
        let t = &p.media[0].transcripts;
        assert_eq!(t.iter().map(|t| (t.from.seconds(), t.to.seconds(), t.words.len())).collect::<Vec<_>>(), [(0.0, 5.0, 1), (5.0, 8.0, 1), (8.0, 11.0, 1)]);
        assert_eq!(ask(&p, &clips, None, "precise"), [(5.0, 8.0), (96.0, 100.0)]);
        // A word on a cut belongs to both clips: it is said once.
        let cut = [clip(0.0, 0.0, 1.2), clip(1.2, 1.2, 9.0)];
        assert_eq!(said_by(&p, &cut).iter().map(|w| w.text.as_str()).collect::<Vec<_>>(), ["precise1", "light6", "precise10"]);
    }

    #[test]
    fn captions_are_dressed_in_a_title() {
        let mut p = Project::new(Default::default());
        let style = |id: &str| rveg_video::fx::FX_PRESETS.iter().find(|x| x.id == id).unwrap().plugins();
        let mut w = Writing { style: style("fxpreset.title_word_captions"), pace: Pace::Few, capitals: true, punctuation: false };
        let words = say("Well, this is how it goes: right? | Extraordinarily-long-words-do-not-fit-in-a-narrow-picture.");
        let list = w.write(&words, &p.settings);
        let texts: Vec<String> = list.iter().map(|(c, _)| c.text()).collect();
        assert_eq!(texts.join(" "), "WELL THIS IS HOW IT GOES RIGHT? EXTRAORDINARILY-LONG-WORDS-DO-NOT-FIT-IN-A-NARROW-PICTURE");
        let track = place(&mut p, &list, "Title", "Subtitles");
        assert!(p.video_tracks[0].id == track && p.video_tracks[0].events.len() == list.len());
        let params = |i: usize| p.video_tracks[0].events[i].fx[0].params.clone();
        assert!(matches!(&params(0)["highlight_at"], ParamValue::Float(e) if e.is_animated()));
        // Too wide a word is written smaller.
        let size = |i: usize| Params::new(Title::INFO.params, &params(i)).float("size", Time::ZERO);
        assert!(size(list.len() - 1) < size(0) || w.width("M", (1920, 1080)) == 0.0);
        // Upright, the lines hold a few words all the same, above the bottom of the picture.
        let upright = ProjectSettings { width: 1080, height: 1920, ..p.settings.clone() };
        let list = w.write(&words, &upright);
        let title = |f: &[PluginRef], id: &str| Params::new(Title::INFO.params, &f[0].params).float(id, Time::ZERO);
        assert!(title(&list[0].1, "size") < size(0) && title(&list[0].1, "center_y") <= 22.0);
        // Alone, a word is not lit: all of them would be.
        w.pace = Pace::Word;
        assert!(w.write(&words, &p.settings).iter().all(|(_, f)| Params::new(Title::INFO.params, &f[0].params).choice("highlight") == 0));
    }

    /// The real recognizer, when its model is there (`RUSTYVEG_MODELS`: its folder; `RUSTYVEG_VOICE`: a
    /// sound to listen to). Prints what it hears.
    #[test]
    #[ignore = "needs a model of several hundred megabytes"]
    fn the_real_recognizer() {
        let (Some(folder), Some(sound)) = (std::env::var_os("RUSTYVEG_MODELS"), std::env::var_os("RUSTYVEG_VOICE")) else { return };
        let model = rveg_media::speech::MODELS.iter().find_map(|m| m.in_folder(Path::new(&folder))).expect("a model");
        let src = crate::sounds::open(Path::new(&sound), 48_000).expect("a sound");
        let to = src.duration().unwrap();
        let start = std::time::Instant::now();
        let heard = listen(&[Part { src, from: Time::ZERO, to }], &model, None, &|_| {}, &AtomicBool::new(false)).expect("heard");
        let Spoken { language, words, sounds } = &heard[0];
        println!("{} words in “{language}”, {:.1} s for {:.1} s", words.len(), start.elapsed().as_secs_f64(), to.seconds());
        for s in sounds {
            println!("S\t{}\t{}\t{}", (s.start.seconds() * 1000.0).round(), (s.end.seconds() * 1000.0).round(), s.hesitation);
        }
        for w in words {
            println!("{}\t{}\t{}", (w.start.seconds() * 1000.0).round(), (w.end.seconds() * 1000.0).round(), w.text);
        }
    }
}
