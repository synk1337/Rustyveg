//! Speech: a sound cut into the pieces a speech recognizer takes ([`pieces`]), and each word it heard
//! put back where it is said ([`place`]).
//!
//! A recognizer such as Whisper listens to half a minute at a time. It writes the sentences well and
//! says well when each one starts, but it is off by half a second or more on the words inside. They
//! are placed here by the sound itself: a word lasts about as long as its syllables, falls where the
//! voice is, and changes where the voice dips. Measured on voices whose words are known, alone and
//! under music, a word lands 0.1 s from its place on average, against 0.6 to 0.8 s.

use rveg_core::Time;

use crate::effects::fft;
use crate::{AudioBuffer, AudioSource};

/// The longest piece (seconds): recognizers take 30.
pub const PIECE: f64 = 28.0;
/// Between two measures of the voice (seconds).
pub const STEP: f64 = 0.02;
/// A piece may be cut this long before its longest length.
const SEARCH: f64 = 10.0;
/// Under this level (dB of full scale), nobody speaks.
const SILENCE: f32 = -55.0;
/// A silence as long as this one (seconds) ends a piece, once it has [`ENOUGH`].
const PAUSE: f64 = 1.0;
const ENOUGH: f64 = 10.0;
/// Kept of the silence before a voice and after it (seconds).
const MARGIN: f64 = 0.3;
/// How long a unit of [`weight`] is said (seconds).
const UNIT: f64 = 0.165;

/// A part of a sound, to listen to in one go.
#[derive(Clone, Debug)]
pub struct Piece {
    /// Its first sample in the source.
    pub from: i64,
    /// Its sound, in mono.
    pub samples: Vec<f32>,
    /// How loud a voice would be, every [`STEP`] (dB).
    pub voice: Vec<f32>,
}

/// What a recognizer heard: a sentence or a part of one (seconds from the start of its piece).
#[derive(Clone, Debug, PartialEq)]
pub struct Phrase {
    pub start: f64,
    pub end: f64,
    pub text: String,
}

/// A word, with its punctuation (seconds from the start of its piece).
#[derive(Clone, Debug, PartialEq)]
pub struct Word {
    pub start: f64,
    pub end: f64,
    pub text: String,
    /// Written against the word before, without a space (Japanese, Chinese).
    pub glued: bool,
}

/// The pieces of `src` between two instants: each at most [`PIECE`] long, cut in a silence or at the
/// quietest moment. The silences between them are left out.
pub fn pieces(src: &dyn AudioSource, from: Time, to: Time) -> impl Iterator<Item = Piece> + '_ {
    let rate = src.sample_rate();
    let (mut at, end) = (from.to_samples(rate).max(0), to.to_samples(rate));
    let hop = ((f64::from(rate) * STEP) as usize).max(1);
    let longest = (f64::from(rate) * PIECE) as i64;
    std::iter::from_fn(move || {
        while at < end {
            let len = longest.min(end - at) as usize;
            let samples = mono(src, at, len);
            let levels: Vec<f32> = samples.chunks(hop).map(|c| db(c.iter().map(|x| x * x).sum::<f32>() / c.len() as f32)).collect();
            let steps = |s: f64| (s / STEP) as usize;
            let Some(first) = levels.iter().position(|l| *l > SILENCE) else {
                at += len as i64;
                continue;
            };
            let first = first.saturating_sub(steps(MARGIN));
            if first > steps(1.0) && at + (len as i64) < end {
                // A long silence first: the piece starts with the voice.
                at += (first * hop) as i64;
                continue;
            }
            let stop = cut(&levels[first..], at + len as i64 >= end) + first;
            let (a, b) = (first * hop, (stop * hop).min(len));
            let from = at + a as i64;
            at += b.max(hop) as i64;
            let samples = samples[a..b].to_vec();
            let voice = voice(&samples, rate);
            return Some(Piece { from, samples, voice });
        }
        None
    })
}

/// Where to end a piece that has these levels (`last`: nothing comes after).
fn cut(levels: &[f32], last: bool) -> usize {
    let steps = |s: f64| (s / STEP) as usize;
    let (pause, enough, margin) = (steps(PAUSE), steps(ENOUGH), steps(MARGIN));
    let mut quiet = 0;
    for (i, l) in levels.iter().enumerate() {
        quiet = if *l <= SILENCE { quiet + 1 } else { 0 };
        if quiet >= pause && i + 1 - quiet >= enough {
            return i + 1 - quiet + margin;
        }
    }
    if last {
        // Without the silence at its end.
        let end = levels.iter().rposition(|l| *l > SILENCE).map_or(levels.len(), |i| i + 1 + margin);
        return end.min(levels.len());
    }
    // The quietest fifth of a second near the end.
    let from = levels.len().saturating_sub(steps(SEARCH));
    let half = steps(0.1);
    let around = |i: usize| levels[i.saturating_sub(half)..(i + half).min(levels.len())].iter().map(|l| l.max(-80.0)).sum::<f32>();
    let quietest = (from + half..levels.len().saturating_sub(half)).min_by(|a, b| around(*a).total_cmp(&around(*b)));
    quietest.unwrap_or(levels.len())
}

/// The `len` samples of a piece that starts at `from`, to listen to it again.
pub fn sound(src: &dyn AudioSource, from: i64, len: usize) -> Vec<f32> {
    mono(src, from, len)
}

/// `len` samples of `src` from `at`, all channels together.
fn mono(src: &dyn AudioSource, at: i64, len: usize) -> Vec<f32> {
    let n = src.channels().max(1);
    let mut buf = AudioBuffer::new(n, len);
    src.read(at, &mut buf);
    (0..len).map(|i| (0..n).map(|c| buf.channel(c)[i]).sum::<f32>() / n as f32).collect()
}

fn db(power: f32) -> f32 {
    10.0 * power.max(1e-12).log10()
}

/// The level of the band where voices are (250 to 3800 Hz), every [`STEP`].
fn voice(samples: &[f32], rate: u32) -> Vec<f32> {
    let hop = (f64::from(rate) * STEP) as usize;
    let size = (2 * hop).next_power_of_two();
    let window: Vec<f32> = (0..size).map(|i| 0.5 - 0.5 * (std::f32::consts::TAU * i as f32 / size as f32).cos()).collect();
    let bin = |hz: f32| ((hz * size as f32 / rate as f32) as usize).clamp(1, size / 2 - 1);
    let (low, high) = (bin(250.0), bin(3800.0));
    let (mut re, mut im) = (vec![0.0; size], vec![0.0; size]);
    (0..samples.len() / hop)
        .map(|k| {
            let middle = (k * hop + hop / 2) as i64 - size as i64 / 2;
            for (i, w) in window.iter().enumerate() {
                re[i] = usize::try_from(middle + i as i64).ok().and_then(|j| samples.get(j)).copied().unwrap_or(0.0) * w;
                im[i] = 0.0;
            }
            fft(&mut re, &mut im, false);
            db((low..=high).map(|i| re[i] * re[i] + im[i] * im[i]).sum::<f32>() / (size * size) as f32)
        })
        .collect()
}

// ---------------------------------------------------------------------------------------------
// The text

/// What is said in a line written by a recognizer: without its remarks (`[Music]`, `(applause)`,
/// `♪`) and the credits it makes up in a silence. `None`: nothing.
pub fn clean(text: &str) -> Option<String> {
    let mut out = String::new();
    let mut inside = 0usize;
    for c in text.chars() {
        match c {
            '[' | '(' | '（' | '【' => inside += 1,
            ']' | ')' | '）' | '】' => inside = inside.saturating_sub(1),
            '♪' | '♫' | '*' => {}
            c if inside == 0 => out.push(c),
            _ => {}
        }
    }
    let out = out.split_whitespace().collect::<Vec<_>>().join(" ");
    // Learned from the subtitles of films: nobody says them.
    const CREDITS: [&str; 10] =
        ["amara.org", "sous-titrage st", "sous-titrage société", "sous-titres réalisés", "subtitles by", "untertitel von", "untertitelung", "субтитры", "字幕by", "字幕由"];
    let low = out.to_lowercase();
    let made_up = CREDITS.iter().any(|c| low.contains(c)) && out.chars().count() < 80;
    (!made_up && out.chars().any(char::is_alphanumeric)).then_some(out)
}

/// Written without spaces between the words.
fn is_dense(c: char) -> bool {
    matches!(c, '\u{3040}'..='\u{30ff}' | '\u{31f0}'..='\u{31ff}' | '\u{3400}'..='\u{4dbf}' | '\u{4e00}'..='\u{9fff}' | '\u{f900}'..='\u{faff}' | '\u{0e00}'..='\u{0e7f}')
}

/// The words of `text`, with their punctuation, and whether each is glued to the one before.
fn split(text: &str) -> Vec<(String, bool)> {
    let mut out: Vec<(String, bool)> = Vec::new();
    // Signs that open a word: they wait for it.
    let mut opening = String::new();
    for token in text.split_whitespace() {
        if !token.chars().any(char::is_alphanumeric) {
            match out.last_mut() {
                // "Attention !" in French: the mark stays with its word.
                Some(last) if !token.starts_with(['«', '“', '„', '-', '–', '—', '¿', '¡']) => last.0 += &format!("\u{a0}{token}"),
                _ => opening += &format!("{token}\u{a0}"),
            }
            continue;
        }
        let word = std::mem::take(&mut opening) + token;
        if !word.chars().any(is_dense) {
            out.push((word, false));
            continue;
        }
        // Japanese: a word starts where kana give way to a kanji. Chinese: two characters at a time.
        let kana = word.chars().any(|c| matches!(c, '\u{3040}'..='\u{30ff}'));
        let (mut part, mut before, mut first) = (String::new(), None::<char>, true);
        for c in word.chars() {
            let starts = match before {
                _ if !c.is_alphanumeric() => false,
                None => false,
                Some(b) if !b.is_alphanumeric() => true,
                Some(b) if kana => matches!(b, '\u{3040}'..='\u{309f}') && !matches!(c, '\u{3040}'..='\u{309f}'),
                Some(b) => is_dense(b) != is_dense(c) || (is_dense(c) && part.chars().filter(|c| c.is_alphanumeric()).count() >= 2),
            };
            if starts {
                out.push((std::mem::take(&mut part), !std::mem::take(&mut first)));
            }
            part.push(c);
            before = Some(c);
        }
        out.push((part, !first));
    }
    if let (Some(last), false) = (out.last_mut(), opening.is_empty()) {
        last.0 += opening.trim_end();
    }
    out
}

/// How long a word is said, in [`UNIT`]s: its syllables count, then its letters.
fn weight(word: &str) -> f64 {
    let (mut syllables, mut letters, mut digits, mut dense, mut vowel) = (0, 0, 0, 0, false);
    for c in word.chars().flat_map(char::to_lowercase).filter(|c| c.is_alphanumeric()) {
        let now = "aeiouyàáâãäåæèéêëìíîïòóôõöøùúûüýœąęıаеёиоуыэюяіїє".contains(c);
        syllables += usize::from(now && !vowel);
        vowel = now;
        letters += 1;
        digits += usize::from(c.is_numeric());
        dense += usize::from(is_dense(c) || matches!(c, '\u{ac00}'..='\u{d7a3}'));
    }
    if dense > 0 {
        return 0.35 + 0.9 * letters as f64;
    }
    0.35 + 0.55 * syllables.max(usize::from(digits == 0)) as f64 + 0.09 * letters as f64 + 0.75 * digits as f64
}

/// The words of `phrases`, heard in a piece whose voice is `voice` ([`Piece::voice`]).
pub fn place(phrases: &[Phrase], voice: &[f32]) -> Vec<Word> {
    let mut out = Vec::new();
    for (i, phrase) in phrases.iter().enumerate() {
        let words = split(&phrase.text);
        if words.is_empty() || voice.len() < 4 {
            continue;
        }
        let next = phrases.get(i + 1).map_or(f64::MAX, |n| n.start);
        let from = (((phrase.start - 0.2) / STEP).max(0.0) as usize).min(voice.len() - 3);
        let to = (((phrase.end + 0.3).min(next + 0.1) / STEP) as usize).clamp(from + 2, voice.len() - 1);
        let spans = spread(&words, &voice[from..=to]);
        for ((text, glued), (a, b)) in words.into_iter().zip(spans) {
            let at = |s: usize| (from + s) as f64 * STEP;
            out.push(Word { start: at(a), end: at(b), text, glued });
        }
    }
    // A sentence may start a little before the one it follows ends.
    for i in 1..out.len() {
        let start = out[i].start;
        let before = &mut out[i - 1];
        before.end = before.end.min(start.max(before.start));
    }
    out
}

/// Where each of `words` is said over the levels `voice`: its first step and the one after its last.
/// The cheapest way to share the steps between the words, the pauses between them and the silence
/// around, for each of a few speeds of speech.
fn spread(words: &[(String, bool)], voice: &[f32]) -> Vec<(usize, usize)> {
    const RATES: [f64; 6] = [0.8, 0.9, 1.0, 1.1, 1.25, 1.4];
    // The quietest and the loudest, but for a few steps: from no voice (0) to a voice (1).
    let mut sorted = voice.to_vec();
    sorted.sort_by(f32::total_cmp);
    let rank = |q: f64| sorted[((sorted.len() - 1) as f64 * q) as usize];
    let (low, range) = (rank(0.08), (rank(0.92) - rank(0.08)).max(4.0));
    let said: Vec<f64> = voice.iter().map(|v| f64::from(((v - low) / range).clamp(0.0, 1.0))).collect();
    let (n, len) = (words.len(), voice.len());
    let sum = |f: &dyn Fn(f64) -> f64| {
        let mut total = vec![0.0; len + 1];
        for (i, s) in said.iter().enumerate() {
            total[i + 1] = total[i] + f(*s);
        }
        total
    };
    // Up to each step: what it costs to leave the voice out of the words, and the silence in them.
    let (left, hollow) = (sum(&|s| 0.18 * (1.2 * s + 0.03)), sum(&|s| 0.18 * (1.0 - s)));
    let ends = |w: &str| w.ends_with(|c: char| !c.is_alphanumeric());
    let mut best: Option<(f64, Vec<(usize, usize)>)> = None;
    for rate in RATES {
        // The cost of the words so far when they, and the pause after them, end at each step.
        let mut before = left.clone();
        let mut from = vec![vec![0u32; len + 1]; n];
        let mut stop = vec![vec![0u32; len + 1]; n];
        for (k, (word, _)) in words.iter().enumerate() {
            let expected = (weight(word) * UNIT / rate / STEP).max(1.0);
            let longest = (expected * 3.2) as usize + 4;
            let lasting: Vec<f64> = (0..=longest).map(|d| (d.max(1) as f64 / expected).ln().powi(2)).collect();
            let last = k + 1 == n;
            let pause = if last || ends(word) { 0.25 } else { 1.4 };
            let mut now = vec![f64::MAX; len + 1];
            // The best end of the word for a pause that goes on.
            let (mut quiet, mut quiet_at) = (f64::MAX, 0);
            for t in 1..=len {
                let mut cost = f64::MAX;
                for (d, lasting) in lasting.iter().enumerate().take(t + 1).skip(1) {
                    let s = t - d;
                    let c = before[s] + lasting + hollow[t] - hollow[s];
                    if c < cost {
                        (cost, from[k][t]) = (c, s as u32);
                    }
                }
                // Two words meet where the voice dips.
                if !last {
                    cost += 0.8 * said[t.min(len - 1)];
                }
                if cost - left[t] < quiet {
                    (quiet, quiet_at) = (cost - left[t], t);
                }
                let paused = quiet + left[t] + pause;
                (now[t], stop[k][t]) = if cost <= paused { (cost, t as u32) } else { (paused, quiet_at as u32) };
            }
            before = now;
        }
        let total = before[len] + rate.ln().powi(2) * n as f64;
        if best.as_ref().is_none_or(|(b, _)| total < *b) {
            let mut spans = vec![(0, 0); n];
            let mut t = len;
            for k in (0..n).rev() {
                let end = stop[k][t] as usize;
                let start = from[k][end] as usize;
                spans[k] = (start, end);
                t = start;
            }
            best = Some((total, spans));
        }
    }
    best.map(|b| b.1).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::source::Clip;

    const RATE: u32 = 48_000;

    /// A voice-like buzz during each of `spans` (seconds), silence elsewhere.
    fn buzz(spans: &[(f64, f64)], length: f64) -> Clip {
        let mut data = AudioBuffer::new(1, (length * f64::from(RATE)) as usize);
        for &(a, b) in spans {
            for i in (a * f64::from(RATE)) as usize..(b * f64::from(RATE)) as usize {
                let t = i as f32 / RATE as f32;
                data.channel_mut(0)[i] = (1..12).map(|h| (std::f32::consts::TAU * 180.0 * h as f32 * t).sin() / h as f32).sum::<f32>() * 0.1;
            }
        }
        Clip { sample_rate: RATE, data }
    }

    fn seconds(p: &Piece) -> (f64, f64) {
        let at = p.from as f64 / f64::from(RATE);
        (at, at + p.samples.len() as f64 / f64::from(RATE))
    }

    #[test]
    fn pieces_are_cut_in_the_silences_and_leave_them_out() {
        // Speech with a dip at 24 s, a long silence, then speech again.
        let src = buzz(&[(2.0, 24.0), (24.2, 40.0), (70.0, 75.0)], 90.0);
        let list: Vec<Piece> = pieces(&src, Time::ZERO, Time::from_seconds(90.0)).collect();
        let spans: Vec<(f64, f64)> = list.iter().map(seconds).collect();
        assert_eq!(spans.len(), 3, "{spans:?}");
        assert!((spans[0].0 - 1.7).abs() < 0.05 && (spans[0].1 - 24.1).abs() < 0.12, "cut in the dip: {spans:?}");
        assert!((spans[1].1 - 40.3).abs() < 0.1, "stops with the voice: {spans:?}");
        assert!((spans[2].0 - 69.7).abs() < 0.05 && (spans[2].1 - 75.3).abs() < 0.1, "{spans:?}");
        assert!(list.iter().all(|p| p.samples.len() as f64 <= PIECE * f64::from(RATE)));
        assert!(pieces(&buzz(&[], 60.0), Time::ZERO, Time::from_seconds(60.0)).next().is_none(), "nothing to hear");
        // A sound without a silence is cut all the same, and nothing of it is lost.
        let long = buzz(&[(0.0, 100.0)], 100.0);
        let spans: Vec<(f64, f64)> = pieces(&long, Time::ZERO, Time::from_seconds(100.0)).map(|p| seconds(&p)).collect();
        assert!(spans.windows(2).all(|w| (w[0].1 - w[1].0).abs() < 1e-6), "{spans:?}");
        assert!(spans[0].0 == 0.0 && (spans.last().unwrap().1 - 100.0).abs() < 1e-6);
    }

    #[test]
    fn words_fall_where_the_voice_is() {
        // "Watch out" at 1 s, a pause, "behind the wall" at 3 s; the sentence is said to last 6 s.
        let src = buzz(&[(1.0, 1.25), (1.3, 1.55), (3.0, 3.35), (3.4, 3.5), (3.55, 3.85)], 6.0);
        let piece = pieces(&src, Time::ZERO, Time::from_seconds(6.0)).next().unwrap();
        let at = piece.from as f64 / f64::from(RATE);
        let phrase = Phrase { start: 0.8 - at, end: 6.0 - at, text: "Watch out, behind the wall.".into() };
        let words = place(&[phrase], &piece.voice);
        assert_eq!(words.iter().map(|w| w.text.as_str()).collect::<Vec<_>>(), ["Watch", "out,", "behind", "the", "wall."]);
        for (w, start) in words.iter().zip([1.0, 1.3, 3.0, 3.4, 3.55]) {
            assert!((w.start + at - start).abs() < 0.12, "{} at {}, said at {start}", w.text, w.start + at);
        }
        assert!((words[4].end + at - 3.85).abs() < 0.12, "ends with the voice: {}", words[4].end + at);
        assert!(words.windows(2).all(|w| w[0].end <= w[1].start && w[0].start < w[0].end));
    }

    #[test]
    fn remarks_and_made_up_credits_go() {
        assert_eq!(clean(" [Music] ").as_deref(), None);
        assert_eq!(clean("(electronic music)"), None);
        assert_eq!(clean("."), None);
        assert_eq!(clean("Sous-titres réalisés par la communauté d'Amara.org"), None);
        assert_eq!(clean("♪ Hello (laughs) there ♪").as_deref(), Some("Hello there"));
    }

    #[test]
    fn words_keep_their_signs() {
        let of = |t: &str| split(t).into_iter().map(|(w, g)| if g { format!("+{w}") } else { w }).collect::<Vec<_>>();
        assert_eq!(of("Attention ! « Derrière » toi"), ["Attention\u{a0}!", "«\u{a0}Derrière\u{a0}»", "toi"]);
        assert_eq!(of("j'ai gagné, dites-moi"), ["j'ai", "gagné,", "dites-moi"]);
        assert_eq!(of("今日は新しい動画です。"), ["今日は", "+新しい", "+動画です。"]);
        assert_eq!(of("大家好，欢迎回来"), ["大家", "+好，", "+欢迎", "+回来"]);
        assert!(of("").is_empty() && of("...").is_empty());
        assert!(weight("aujourd'hui") > weight("le") && weight("2026") > weight("on"));
    }
}
