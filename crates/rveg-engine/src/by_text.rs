//! Editing by the text: what a track says, read as words, hesitations and pauses ([`read`]), and time
//! taken out of the whole project where some of them are ([`take_out`]).
//!
//! The clips of the voice, and those that go with them, are cut. The others stay whole: a music goes on
//! playing, a picture laid over the voice hides the cut, a title is shortened.

use std::collections::{HashMap, HashSet};
use std::ops::Range;

use rveg_core::{Curve, Time};

use crate::speech::{Transcript, heard_at};
use crate::{AudioEvent, AudioTrack, Fade, Id, Project, VideoEvent, edit};

/// The shortest pause worth showing (seconds). Shorter ones are the rhythm of the words.
pub const PAUSE: f64 = 0.3;
/// Where a word starts and ends is known to about this (seconds): that much is taken out around it
/// when there is a pause, so that nothing of it stays.
const DOUBT: f64 = 0.12;
/// A piece of a clip shorter than this (seconds) would only flash by: it goes with its neighbour.
const SPLINTER: f64 = 0.1;
/// The sound comes in and goes out this fast (seconds) at a cut, so that it does not click.
const SOFT: f64 = 0.01;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum What {
    Word,
    /// "Euh", "um".
    Hesitation,
    /// A laugh, a breath, a noise.
    Noise,
    /// The voice is silent.
    Pause,
}

/// Something heard on a track, on the timeline.
#[derive(Clone, Debug, PartialEq)]
pub struct Piece {
    pub what: What,
    pub start: Time,
    pub end: Time,
    /// The word, with its punctuation. A hesitation that the recognizer did not write is written
    /// here as one does in its language.
    pub text: String,
    /// Written against the word before (Japanese, Chinese).
    pub glued: bool,
    /// The media it comes from, which of its sounds, and where it starts in it.
    pub of: (Id, usize, Time),
}

impl Piece {
    pub fn length(&self) -> Time {
        self.end - self.start
    }

    pub fn ends_sentence(&self) -> bool {
        self.what == What::Word && self.text.trim_end_matches(['"', '»', '”', '\u{a0}']).ends_with(['.', '?', '!', '…', '。', '？', '！'])
    }
}

/// How one writes a hesitation, by language: the usual way first.
const HESITATIONS: [(&str, &[&str]); 14] = [
    ("fr", &["euh", "euu", "heu", "hum", "hm", "hem", "mh"]),
    ("en", &["uh", "um", "uhm", "erm", "er", "hm", "mm"]),
    ("es", &["eh", "ehm", "em", "mm", "hm"]),
    ("pt", &["hum", "hã", "ãh", "ahn", "hm"]),
    ("de", &["äh", "ähm", "öh", "öhm", "ehm", "hm", "mh"]),
    ("it", &["ehm", "eh", "uhm", "mm", "hm"]),
    ("nl", &["eh", "ehm", "uh", "uhm", "hm"]),
    ("pl", &["yy", "ee", "hm", "mm", "ym"]),
    ("tr", &["ıı", "ee", "hm"]),
    ("ru", &["э", "эм", "мм", "хм"]),
    ("uk", &["е", "ем", "мм", "хм"]),
    ("ja", &["えーと", "えー", "えっと", "ええと", "うーん", "んー", "あのー"]),
    ("ko", &["음", "어", "흠", "으음"]),
    ("zh", &["嗯", "呃", "额"]),
];

fn hesitations(language: &str) -> &'static [&'static str] {
    HESITATIONS.iter().find(|h| h.0 == language).map_or(&["uh", "um", "uhm", "eh", "hm", "mm"], |h| h.1)
}

/// Whether a word written by a recognizer is one ("Euh," but not "eh ?", a question).
fn hesitates(word: &str, language: &str) -> bool {
    let plain = word.to_lowercase();
    let plain = plain.trim_matches(|c: char| !c.is_alphanumeric() && c != 'ー');
    // As long as one likes: "euuuh".
    let short = |w: &str| w.chars().fold(String::new(), |s, c| if s.ends_with(c) { s } else { s + c.encode_utf8(&mut [0; 4]) });
    let alike = |h: &str| plain == h || (plain.len() > h.len() && short(plain) == short(h));
    !word.contains(['?', '!', '？', '！']) && hesitations(language).iter().any(|h| alike(h))
}

/// What is heard on `track`, in order, as far as its media were listened to. The pauses are those of
/// its clips: where there is no clip, there is nothing to take out.
pub fn read(p: &Project, track: &AudioTrack) -> Vec<Piece> {
    let mut out: Vec<Piece> = Vec::new();
    let mut known: Vec<(Time, Time)> = Vec::new();
    for e in &track.events {
        let Some(m) = p.media_item(e.media) else { continue };
        let backwards = e.velocity.as_ref().is_some_and(|v| v.keys().iter().any(|k| k.value <= 0.0));
        for t in m.transcripts.iter().filter(|t| t.stream == e.stream) {
            let spans: Vec<(Time, Time)> = t.words.iter().map(|w| (w.start, w.end)).collect();
            out.extend(heard_at(e, &spans).into_iter().map(|(i, start, end)| {
                let w = &t.words[i];
                let what = if hesitates(&w.text, &t.language) { What::Hesitation } else { What::Word };
                Piece { what, start, end, text: w.text.clone(), glued: w.glued, of: (e.media, e.stream, w.start) }
            }));
            let spans: Vec<(Time, Time)> = t.sounds.iter().map(|s| (s.start, s.end)).collect();
            out.extend(heard_at(e, &spans).into_iter().map(|(i, start, end)| {
                let s = t.sounds[i];
                let (what, text) = if s.hesitation { (What::Hesitation, hesitations(&t.language)[0]) } else { (What::Noise, "") };
                Piece { what, start, end, text: text.to_owned(), glued: false, of: (e.media, e.stream, s.start) }
            }));
            known.extend(listened(e, t).filter(|_| !backwards));
        }
    }
    out.sort_by_key(|x| x.start);
    // What two clips share, on each side of a cut or in a crossfade, is heard once.
    out.dedup_by(|b, a| {
        let same = a.of == b.of && b.start <= a.end + Time::from_seconds(0.05);
        if same {
            a.end = a.end.max(b.end);
        }
        same
    });
    let mut pauses = Vec::new();
    let mut heard = out.iter().peekable();
    for (from, to) in joined(known, Time::from_seconds(0.02)) {
        let mut at = from;
        while let Some(x) = heard.next_if(|x| x.start < to) {
            pauses.push((at, x.start));
            at = at.max(x.end);
        }
        pauses.push((at, to));
    }
    let pause = |(start, end): (Time, Time)| Piece { what: What::Pause, start, end, text: String::new(), glued: false, of: (Id(0), 0, Time::ZERO) };
    out.extend(pauses.into_iter().filter(|(a, b)| *b - *a >= Time::from_seconds(PAUSE)).map(pause));
    out.sort_by_key(|x| x.start);
    out
}

/// When `e` plays what `t` listened to. Of a clip whose speed changes, only if it is all of it.
fn listened(e: &AudioEvent, t: &Transcript) -> Option<(Time, Time)> {
    let near = Time::from_seconds(0.05);
    let (a, b) = e.played();
    if t.from <= a + near && t.to + near >= b {
        return Some((e.start, e.end()));
    }
    let at = |source: Time| e.start + (source - e.take_offset).scale(1.0 / e.playback_rate.max(1e-6));
    let (from, to) = (at(t.from.max(a)), at(t.to.min(b)));
    (e.velocity.is_none() && to > from).then_some((from, to))
}

/// `spans` in order, those less than `near` apart joined.
fn joined(mut spans: Vec<(Time, Time)>, near: Time) -> Vec<(Time, Time)> {
    spans.sort();
    let mut out: Vec<(Time, Time)> = Vec::new();
    for (a, b) in spans {
        match out.last_mut() {
            Some(last) if a <= last.1 + near => last.1 = last.1.max(b),
            _ => out.push((a, b)),
        }
    }
    out
}

/// The paragraphs of a text, to read it: one ends with a sentence before a pause, or once it is long.
pub fn paragraphs(pieces: &[Piece]) -> Vec<Range<usize>> {
    let mut out = Vec::new();
    let (mut from, mut letters, mut sentence) = (0, 0, false);
    for (i, x) in pieces.iter().enumerate() {
        let pause = if x.what == What::Pause { x.length().seconds() } else { 0.0 };
        letters += x.text.chars().count() + 1;
        if x.what == What::Word {
            sentence = x.ends_sentence();
        }
        // A hole between two clips parts them too.
        let hole = pieces.get(i + 1).is_some_and(|n| (n.start - x.end).seconds() > 1.0);
        let ends = hole || pause >= 2.5 || (sentence && (pause >= 0.8 || letters > 260)) || letters > 700;
        if ends && letters > 1 {
            out.push(from..i + 1);
            (from, letters, sentence) = (i + 1, 0, false);
        }
    }
    if from < pieces.len() {
        out.push(from..pieces.len());
    }
    out
}

/// The time to take out so that the `chosen` pieces are no longer heard. Of the pauses on each side
/// about the longer one stays, and the cut is made in them, away from the words.
pub fn without(pieces: &[Piece], chosen: impl Fn(usize) -> bool) -> Vec<(Time, Time)> {
    let mut out = Vec::new();
    let follows = |i: usize| i > 0 && i < pieces.len() && follows(&pieces[i - 1], &pieces[i]);
    let mut i = 0;
    while i < pieces.len() {
        if !chosen(i) {
            i += 1;
            continue;
        }
        let mut j = i + 1;
        while j < pieces.len() && chosen(j) && follows(j) {
            j += 1;
        }
        let (first, last) = (&pieces[i], &pieces[j - 1]);
        // How long the voice is silent before and after; a pause that is chosen too is no longer one.
        let quiet = |near: Option<&Piece>, gap: Time| near.filter(|x| x.what == What::Pause).map_or(gap, |x| x.length() + gap).seconds().max(0.0);
        let before = if first.what == What::Pause { 0.0 } else if follows(i) { quiet(pieces.get(i - 1), first.start - pieces[i - 1].end) } else { PAUSE };
        let after = if last.what == What::Pause { 0.0 } else if follows(j) { quiet(pieces.get(j), pieces[j].start - last.end) } else { PAUSE };
        let shorter = before.min(after) / (before + after).max(1e-9);
        let taken = |gap: f64| Time::from_seconds((gap * shorter).max((gap / 2.0).min(DOUBT)));
        // Of a pause, a breath stays on each side that goes on.
        let breath = |x: &Piece, on: bool| if x.what == What::Pause && on { x.length().scale(0.25).min(Time::from_seconds(0.1)) } else { Time::ZERO };
        let from = if follows(i) || first.what != What::Pause { first.start - taken(before) + breath(first, follows(i)) } else { first.start };
        let to = last.end + taken(after) - breath(last, follows(j));
        if to > from {
            out.push((from.max(Time::ZERO), to));
        }
        i = j;
    }
    out
}

/// Whether `b` comes right after `a`: neither a hole between two clips, nor a part not listened to.
fn follows(a: &Piece, b: &Piece) -> bool {
    b.start - a.end < Time::from_seconds(PAUSE)
}

/// How silences are taken out.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Silences {
    /// Only those longer than this.
    pub longer: Time,
    /// What stays of each.
    pub leave: Time,
}

/// The time to take out of a voice to tidy it: its silences, its hesitations, or both, one next to the
/// other then counting as a single silence.
pub fn tidied(pieces: &[Piece], silences: Option<Silences>, hesitations: bool) -> Vec<(Time, Time)> {
    let Some(silences) = silences else { return without(pieces, |i| hesitations && pieces[i].what == What::Hesitation) };
    let goes = |x: &Piece| x.what == What::Pause || (hesitations && x.what == What::Hesitation);
    let mut out = Vec::new();
    let mut i = 0;
    while i < pieces.len() {
        if !goes(&pieces[i]) {
            i += 1;
            continue;
        }
        let mut j = i + 1;
        while j < pieces.len() && goes(&pieces[j]) && follows(&pieces[j - 1], &pieces[j]) {
            j += 1;
        }
        let before = i.checked_sub(1).filter(|b| follows(&pieces[*b], &pieces[i])).map(|b| pieces[b].end);
        let after = pieces.get(j).filter(|n| follows(&pieces[j - 1], n)).map(|n| n.start);
        let (from, to) = (before.unwrap_or(pieces[i].start), after.unwrap_or(pieces[j - 1].end));
        let said = pieces[i..j].iter().filter(|x| x.what == What::Hesitation).fold(Time::ZERO, |sum, x| sum + x.length());
        let quiet = (to - from - said).max(Time::ZERO);
        if quiet > silences.longer || said > Time::ZERO {
            let leave = if quiet > silences.longer { silences.leave } else { silences.leave.max(quiet.scale(0.5)) };
            let half = leave.min(quiet).scale(0.5);
            // Where nothing is said before, or after, nothing is to be left there.
            let (a, b) = (before.map_or(from, |_| from + half), after.map_or(to, |_| to - half));
            if b > a {
                out.push((a, b));
            }
        }
        i = j;
    }
    out
}

/// The clips that are cut with the voice of `track`: its own, those grouped with them, what the same
/// recordings show and play at the same time, and the pictures of a camera that filmed it (`filmed`:
/// the media is one that moves).
pub fn cut_with(p: &Project, track: Id, filmed: impl Fn(Id) -> bool) -> HashSet<Id> {
    let Some(voice) = p.audio_tracks.iter().find(|t| t.id == track) else { return HashSet::new() };
    let near = |a: Time, b: Time, by: f64| (a - b).seconds().abs() < by;
    // Whether what is at `t` in the timeline is the same moment of the same recording.
    let same = |media: Id, start: Time, end: Time, source: &dyn Fn(Time) -> Time| {
        voice.events.iter().any(|v| {
            let t = v.start.max(start);
            v.media == media && t < v.end().min(end) && near(v.source_time(t - v.start), source(t - start), 0.1)
        })
    };
    let mut ids: Vec<Id> = voice.events.iter().map(|e| e.id).collect();
    let sounds = p.audio_tracks.iter().filter(|t| t.id != track).flat_map(|t| &t.events);
    ids.extend(sounds.filter(|e| same(e.media, e.start, e.end(), &|t| e.source_time(t))).map(|e| e.id));
    // A camera apart from the microphone starts and ends with it. Once cut in pieces, it is known by
    // two of them, which are as far from the voice in both recordings.
    let frame = p.settings.frame_rate.frame_duration().seconds();
    let mut pairs: HashMap<(Id, Id), Vec<(Time, Time)>> = HashMap::new();
    let mut maybe: Vec<(Id, (Id, Id), Time)> = Vec::new();
    for e in p.video_tracks.iter().flat_map(|t| &t.events) {
        if same(e.media, e.start, e.end(), &|t| Time::from_seconds(e.source_seconds(t))) {
            ids.push(e.id);
        } else if filmed(e.media) {
            let by = if e.length.seconds() > 20.0 { 1.5 } else { 1.5 * frame };
            if let Some(v) = voice.events.iter().find(|v| near(v.start, e.start, by) && near(v.end(), e.end(), by)) {
                if by > 1.0 {
                    ids.push(e.id);
                }
                let (key, apart) = ((e.media, v.media), e.take_offset - v.take_offset);
                pairs.entry(key).or_default().push((e.take_offset, apart));
                maybe.push((e.id, key, apart));
            }
        }
    }
    let sure = |key: &(Id, Id), apart: Time| {
        let alike: Vec<Time> = pairs[key].iter().filter(|x| near(x.1, apart, 2.0 * frame)).map(|x| x.0).collect();
        alike.iter().any(|t| *t != alike[0])
    };
    ids.extend(maybe.iter().filter(|(_, key, apart)| sure(key, *apart)).map(|m| m.0));
    edit::with_groups(p, &ids)
}

/// `spans` on frames, in order, apart from each other, only where there is a clip of `track`, and
/// without leaving splinters of the clips of `cut`.
pub fn neat(p: &Project, track: Id, cut: &HashSet<Id>, spans: &[(Time, Time)]) -> Vec<(Time, Time)> {
    let rate = p.settings.frame_rate;
    let frame = |t: Time| rate.time_of_frame(rate.frame_at(t + rate.frame_duration().scale(0.5)));
    let small = Time::from_seconds(SPLINTER).max(rate.frame_duration());
    let voice = p.audio_tracks.iter().find(|t| t.id == track).map_or(&[][..], |t| &t.events);
    let voice = joined(voice.iter().map(|e| (e.start, e.end())).collect(), rate.frame_duration());
    let inside = |(a, b): (Time, Time)| voice.iter().map(|v| (frame(a).max(v.0), frame(b).min(v.1))).filter(|s| s.1 > s.0).collect::<Vec<_>>();
    let mut out = joined(spans.iter().flat_map(|s| inside(*s)).collect(), Time::ZERO);
    let video = p.video_tracks.iter().flat_map(|t| &t.events).map(|e| (e.id, e.start, e.end()));
    let clips: Vec<(Time, Time)> = video.chain(p.audio_tracks.iter().flat_map(|t| &t.events).map(|e| (e.id, e.start, e.end()))).filter(|c| cut.contains(&c.0)).map(|c| (c.1, c.2)).collect();
    for s in &mut out {
        for (start, end) in &clips {
            if s.0 > *start && s.0 - *start <= small && s.1 > *start {
                s.0 = *start;
            }
            if s.1 < *end && *end - s.1 <= small && s.0 < *end {
                s.1 = *end;
            }
        }
    }
    // Two cuts near each other make one.
    joined(out, small)
}

/// Where a moment of the timeline goes once `gone` (in order, apart from each other) is taken out.
pub fn moved(gone: &[(Time, Time)], t: Time) -> Time {
    gone.iter().take_while(|g| g.0 < t).fold(t, |at, (a, b)| at - (t.min(*b) - *a))
}

/// Takes the time `gone` ([`neat`]) out of the whole project: everything after comes closer. The clips
/// of `cut` ([`cut_with`]) lose what they played then; the others go on playing from their start, and end
/// sooner.
pub fn take_out(p: &mut Project, gone: &[(Time, Time)], cut: &HashSet<Id>) {
    if gone.is_empty() {
        return;
    }
    let mut tracks: (Vec<Vec<VideoEvent>>, Vec<Vec<AudioEvent>>) =
        (p.video_tracks.iter_mut().map(|t| std::mem::take(&mut t.events)).collect(), p.audio_tracks.iter_mut().map(|t| std::mem::take(&mut t.events)).collect());
    // The clips of a group that are not cut keep their distance.
    let mut firsts: HashMap<Id, Time> = HashMap::new();
    let clips = tracks.0.iter().flatten().map(|e| (e.group, e.start)).chain(tracks.1.iter().flatten().map(|e| (e.group, e.start)));
    for (group, start) in clips {
        if let Some(g) = group {
            firsts.entry(g).and_modify(|t| *t = start.min(*t)).or_insert(start);
        }
    }
    let whole = |group: Option<Id>, start: Time, end: Time| {
        let first = group.and_then(|g| firsts.get(&g)).copied().unwrap_or(start);
        let new = moved(gone, first) + (start - first);
        (new, moved(gone, end) - new)
    };
    // The parts of a group between the same cuts make a group again; the first ones keep theirs.
    let mut groups: HashMap<(Id, usize), Id> = HashMap::new();
    let mut lead: HashMap<Id, usize> = HashMap::new();
    let spans = tracks.0.iter().flatten().map(|e| (e.id, e.group, e.start, e.end())).chain(tracks.1.iter().flatten().map(|e| (e.id, e.group, e.start, e.end())));
    for (_, group, start, end) in spans.filter(|s| cut.contains(&s.0)) {
        if let (Some(g), Some((k, ..))) = (group, kept(gone, start, end).first()) {
            lead.entry(g).and_modify(|l| *l = (*l).min(*k)).or_insert(*k);
        }
    }
    let least = p.settings.frame_rate.frame_duration().scale(0.5);
    let mut group_of = |p: &mut Project, group: Option<Id>, k: usize| {
        let g = group?;
        Some(if lead.get(&g) == Some(&k) { g } else { *groups.entry((g, k)).or_insert_with(|| p.new_id()) })
    };
    for (i, events) in std::mem::take(&mut tracks.0).into_iter().enumerate() {
        for mut e in events {
            if !cut.contains(&e.id) {
                let (start, length) = whole(e.group, e.start, e.end());
                if length > least {
                    (e.start, e.length) = (start, length);
                    (e.fade_in.length, e.fade_out.length) = fitted(e.fade_in.length, e.fade_out.length, length);
                    p.video_tracks[i].events.push(e);
                }
                continue;
            }
            let (group, id) = (e.group, e.id);
            for (n, (k, a, b)) in kept(gone, e.start, e.end()).into_iter().enumerate().rev() {
                let mut part = edit::part_of_video(&mut e, a, b, if n == 0 { id } else { p.new_id() });
                part.group = group_of(p, group, k);
                part.start = moved(gone, a);
                (part.fade_in.length, part.fade_out.length) = fitted(part.fade_in.length, part.fade_out.length, part.length);
                p.video_tracks[i].events.push(part);
            }
        }
        p.video_tracks[i].sort();
    }
    for (i, events) in std::mem::take(&mut tracks.1).into_iter().enumerate() {
        for mut e in events {
            if !cut.contains(&e.id) {
                let (start, length) = whole(e.group, e.start, e.end());
                if length > least {
                    (e.start, e.length) = (start, length);
                    (e.fade_in.length, e.fade_out.length) = fitted(e.fade_in.length, e.fade_out.length, length);
                    p.audio_tracks[i].events.push(e);
                }
                continue;
            }
            let (group, id, start, end) = (e.group, e.id, e.start, e.end());
            for (n, (k, a, b)) in kept(gone, start, end).into_iter().enumerate().rev() {
                let mut part = edit::part_of_audio(&mut e, a, b, if n == 0 { id } else { p.new_id() });
                part.group = group_of(p, group, k);
                part.start = moved(gone, a);
                let soft = Fade::new(Time::from_seconds(SOFT), Curve::Linear);
                if a > start {
                    part.fade_in = soft;
                }
                if b < end {
                    part.fade_out = soft;
                }
                (part.fade_in.length, part.fade_out.length) = fitted(part.fade_in.length, part.fade_out.length, part.length);
                p.audio_tracks[i].events.push(part);
            }
        }
        p.audio_tracks[i].sort();
    }
    for (a, b) in gone.iter().rev() {
        edit::close_lanes(p, *a, *b);
    }
}

/// What stays of a clip between `start` and `end`: how many cuts come before each part, and the part.
fn kept(gone: &[(Time, Time)], start: Time, end: Time) -> Vec<(usize, Time, Time)> {
    let first = gone.partition_point(|g| g.1 <= start);
    let mut out = Vec::new();
    let mut at = start;
    let mut k = first;
    for (a, b) in gone[first..].iter().take_while(|g| g.0 < end) {
        if *a > at {
            out.push((k, at, *a));
        }
        at = *b;
        k += 1;
    }
    if at < end {
        out.push((k, at, end));
    }
    out
}

/// Fades that a clip of this length can hold.
fn fitted(fade_in: Time, fade_out: Time, length: Time) -> (Time, Time) {
    let fade_in = fade_in.min(length);
    (fade_in, fade_out.min(length - fade_in))
}

#[cfg(test)]
mod tests {
    use rveg_core::{Envelope, PluginRef};

    use super::*;
    use crate::speech::{EDITION, Sound, Word};
    use crate::{Marker, MediaSource, ProjectSettings};

    fn s(x: f64) -> Time {
        Time::from_seconds(x)
    }

    fn near(a: Time, b: f64) -> bool {
        (a.seconds() - b).abs() < 0.021
    }

    /// A new track, and where it is.
    fn pictures_on(p: &mut Project, name: &str) -> usize {
        let id = p.add_video_track(name).id;
        p.video_tracks.iter().position(|t| t.id == id).unwrap()
    }

    fn sounds_on(p: &mut Project, name: &str) -> usize {
        let id = p.add_audio_track(name).id;
        p.audio_tracks.iter().position(|t| t.id == id).unwrap()
    }

    /// Words (start, end, text) and sounds (start, end, hesitation) heard in 0..`to` of a media.
    fn heard(to: f64, words: &[(f64, f64, &str)], sounds: &[(f64, f64, bool)]) -> Transcript {
        Transcript {
            stream: 0,
            language: "fr".into(),
            model: "precise".into(),
            from: Time::ZERO,
            to: s(to),
            words: words.iter().map(|w| Word { start: s(w.0), end: s(w.1), text: w.2.into(), glued: false }).collect(),
            sounds: sounds.iter().map(|x| Sound { start: s(x.0), end: s(x.1), hesitation: x.2 }).collect(),
            edition: EDITION,
        }
    }

    const WORDS: [(f64, f64, &str); 6] = [(0.5, 0.9, "Bonjour"), (0.95, 1.4, "tout"), (1.4, 1.9, "le"), (4.0, 4.4, "monde."), (5.4, 5.8, "Euh,"), (6.0, 6.5, "voilà.")];

    /// A recording of 10 s, its picture and its voice grouped, a game apart, a music and a title.
    fn project() -> (Project, Id) {
        let mut p = Project::new(ProjectSettings::default());
        let film = p.add_media("film", MediaSource::File { path: "film.mp4".into() });
        let music = p.add_media("music", MediaSource::File { path: "music.mp3".into() });
        let title = p.add_media("title", MediaSource::VideoGenerator { generator: PluginRef::new("rveg.gen.solid", Default::default()), width: 64, height: 36 });
        p.media[0].transcripts.push(heard(10.0, &WORDS, &[(1.95, 2.3, true), (7.0, 7.4, false)]));
        let group = p.new_id();
        let titles = pictures_on(&mut p, "titles");
        let pictures = pictures_on(&mut p, "pictures");
        let voice = sounds_on(&mut p, "voice");
        let songs = sounds_on(&mut p, "songs");
        let mut e = VideoEvent::new(p.new_id(), film, s(0.0), s(10.0));
        e.group = Some(group);
        p.video_tracks[pictures].add(e);
        let mut e = AudioEvent::new(p.new_id(), film, s(0.0), s(10.0));
        e.group = Some(group);
        p.audio_tracks[voice].add(e);
        let e = AudioEvent::new(p.new_id(), music, s(1.0), s(8.0));
        p.audio_tracks[songs].add(e);
        for (a, b) in [(2.2, 3.0), (3.5, 5.0)] {
            let e = VideoEvent::new(p.new_id(), title, s(a), s(b - a));
            p.video_tracks[titles].add(e);
        }
        (p, Id(0))
    }

    fn voice(p: &Project) -> &AudioTrack {
        p.audio_tracks.iter().find(|t| t.name == "voice").unwrap()
    }

    fn shown(pieces: &[Piece]) -> String {
        let one = |x: &Piece| match x.what {
            What::Word => x.text.clone(),
            What::Hesitation => format!("({})", x.text),
            What::Noise => "*".to_owned(),
            What::Pause => format!("{:.1}", x.length().seconds()),
        };
        pieces.iter().map(one).collect::<Vec<_>>().join(" ")
    }

    #[test]
    fn a_track_is_read_with_its_hesitations_and_pauses() {
        let (mut p, _) = project();
        assert_eq!(shown(&read(&p, voice(&p))), "0.5 Bonjour tout le (euh) 1.7 monde. 1.0 (Euh,) voilà. 0.5 * 2.6");
        // Cut in two in the middle of a pause, then moved apart: the hole is not a pause.
        let id = voice(&p).events[0].id;
        edit::split(&mut p, id, s(3.0));
        let second = voice(&p).events[1].id;
        edit::move_by(&mut p, &[second], s(5.0));
        assert_eq!(shown(&read(&p, voice(&p))), "0.5 Bonjour tout le (euh) 0.7 1.0 monde. 1.0 (Euh,) voilà. 0.5 * 2.6");
        // Only what was listened to is known.
        p.media[0].transcripts[0].to = s(5.0);
        assert_eq!(shown(&read(&p, voice(&p))), "0.5 Bonjour tout le (euh) 0.7 1.0 monde. 0.6 (Euh,) voilà. *", "nothing is silent beyond");
        assert!(paragraphs(&read(&p, voice(&p))).len() == 2);
    }

    #[test]
    fn written_hesitations_are_known() {
        let yes = [("Euh,", "fr"), ("euuuh…", "fr"), ("euu", "fr"), ("Um,", "en"), ("Hmmm.", "en"), ("yyy", "pl"), ("Эээ,", "ru"), ("えーと、", "ja"), ("えーーと", "ja"), ("嗯，", "zh"), ("uhm", "")];
        assert!(yes.iter().all(|(w, l)| hesitates(w, l)));
        let no = [("eu", "fr"), ("heure", "fr"), ("eh ?", "fr"), ("Hmm?", "en"), ("e", "pl"), ("eu", "pt"), ("", "en"), ("...", "en")];
        assert!(!no.iter().any(|(w, l)| hesitates(w, l)));
    }

    #[test]
    fn what_is_chosen_goes_and_the_longer_pause_stays() {
        let (p, _) = project();
        let pieces = read(&p, voice(&p));
        let at = |text: &str| pieces.iter().position(|x| x.text == text).unwrap();
        // Between two words without a pause: at the middle of what separates them.
        let gone = without(&pieces, |i| i == at("tout"));
        assert!(gone.len() == 1 && near(gone[0].0, 0.925) && near(gone[0].1, 1.4), "{gone:?}");
        // Between a pause of 1.7 s and one of 1 s: 1.7 s stay.
        let gone = without(&pieces, |i| i == at("monde."));
        let left = 4.0 - 2.3 + 5.4 - 4.4 - (gone[0].1 - gone[0].0).seconds() + 0.4;
        assert!(gone.len() == 1 && (left - 1.7).abs() < 0.01 && gone[0].0 < s(3.88) && gone[0].1 > s(4.52), "{gone:?}");
        // A pause: a breath stays.
        let gone = without(&pieces, |i| pieces[i].what == What::Pause && pieces[i].start > s(2.0) && pieces[i].start < s(4.0));
        assert!(gone.len() == 1 && near(gone[0].0, 2.4) && near(gone[0].1, 3.9), "{gone:?}");
        // All of it, and nothing.
        let gone = without(&pieces, |_| true);
        assert!(gone.len() == 1 && gone[0] == (s(0.0), s(10.0)), "{gone:?}");
        assert!(without(&pieces, |_| false).is_empty());
    }

    #[test]
    fn silences_and_hesitations_go_at_once() {
        let (p, _) = project();
        let pieces = read(&p, voice(&p));
        let rule = Silences { longer: s(0.8), leave: s(0.3) };
        // The "euh" that the recognizer left out, then the one it wrote.
        let gone = tidied(&pieces, None, true);
        assert!(gone.len() == 2 && near(gone[0].0, 1.925) && gone[0].1 >= s(2.3), "{gone:?}");
        let gone = tidied(&pieces, Some(rule), false);
        let expected = [(2.45, 3.85), (4.55, 5.25), (7.55, 10.0)];
        assert!(gone.len() == 3 && gone.iter().zip(expected).all(|(g, e)| near(g.0, e.0) && near(g.1, e.1)), "{gone:?}");
        // Both: a silence cut by a hesitation is one.
        let gone = tidied(&pieces, Some(rule), true);
        let expected = [(2.05, 3.85), (4.55, 5.85), (7.55, 10.0)];
        assert!(gone.len() == 3 && gone.iter().zip(expected).all(|(g, e)| near(g.0, e.0) && near(g.1, e.1)), "{gone:?}");
        assert!(tidied(&pieces, None, false).is_empty());
    }

    /// What each clip plays at `t`: its media, and where in it.
    fn playing(p: &Project, t: Time, only: impl Fn(Id) -> bool) -> Vec<(Id, i64)> {
        let ms = |x: f64| (x * 1000.0).round() as i64;
        let on = |start: Time, end: Time| start <= t && t < end;
        let video = p.video_tracks.iter().flat_map(|t| &t.events).filter(|e| on(e.start, e.end())).map(|e| (e.media, ms(e.source_seconds(t - e.start))));
        let audio = p.audio_tracks.iter().flat_map(|t| &t.events).filter(|e| on(e.start, e.end())).map(|e| (e.media, ms(e.source_time(t - e.start).seconds())));
        video.chain(audio).filter(|x| only(x.0)).collect()
    }

    #[test]
    fn time_goes_from_every_track_and_everything_stays_in_sync() {
        let (mut p, _) = project();
        let track = voice(&p).id;
        p.audio_tracks[0].volume_db = Envelope::ramp(s(0.0), 0.0, s(9.0), -6.0, Curve::Linear);
        p.markers.extend([2.0, 3.0, 8.0].map(|t| Marker { time: s(t), label: String::new() }));
        let v = p.video_tracks.iter_mut().flat_map(|t| &mut t.events).find(|e| e.group.is_some()).unwrap();
        v.velocity = Some(Envelope::ramp(s(0.0), 1.0, s(10.0), 2.0, Curve::Linear));
        let before = p.clone();
        let cut = cut_with(&p, track, |_| true);
        assert_eq!(cut.len(), 2, "the voice and its picture; neither the music nor the titles");
        let gone = neat(&p, track, &cut, &tidied(&read(&p, voice(&p)), Some(Silences { longer: s(0.8), leave: s(0.3) }), true));
        take_out(&mut p, &gone, &cut);
        p.validate().unwrap();
        let film = p.media[0].id;
        for k in 0..500 {
            let t = s(f64::from(k) * 0.02 + 0.001);
            if !gone.iter().any(|g| g.0 <= t && t < g.1) {
                assert_eq!(playing(&p, moved(&gone, t), |m| m == film), playing(&before, t, |m| m == film), "at {t}");
            }
        }
        let clips = &voice(&p).events;
        assert_eq!(clips.len(), 3);
        assert!(clips.windows(2).all(|w| w[0].end() == w[1].start), "no hole");
        assert!(clips[0].fade_out.length > Time::ZERO && clips[1].fade_in.length > Time::ZERO && clips[0].fade_in.length == Time::ZERO);
        // Each piece of the picture is grouped with its own sound only.
        for e in clips {
            assert_eq!(edit::with_group(&p, e.id).len(), 2);
        }
        // The music plays on, from its start; the title in the silence is gone, the other is shorter.
        let songs = &p.audio_tracks.iter().find(|t| t.name == "songs").unwrap().events;
        assert!(songs.len() == 1 && songs[0].start == s(1.0) && songs[0].take_offset == Time::ZERO && songs[0].end() == moved(&gone, s(9.0)));
        let titles = &p.video_tracks.iter().find(|t| t.name == "titles").unwrap().events;
        assert!(titles.len() == 1 && titles[0].start == moved(&gone, s(3.5)) && titles[0].end() == moved(&gone, s(5.0)), "{titles:?}");
        let marks: Vec<Time> = p.markers.iter().map(|m| m.time).collect();
        assert_eq!(marks, [2.0, 3.0, 8.0].map(|t| moved(&gone, s(t))));
    }

    #[test]
    fn a_camera_apart_from_the_microphone_is_cut_again_and_again() {
        let mut p = Project::new(ProjectSettings::default());
        let [camera, microphone, landscape] = ["camera", "microphone", "landscape"].map(|n| p.add_media(n, MediaSource::File { path: format!("{n}.mp4").into() }));
        let (above, below, voice) = (pictures_on(&mut p, "above"), pictures_on(&mut p, "below"), sounds_on(&mut p, "voice"));
        let mut e = VideoEvent::new(p.new_id(), camera, s(0.0), s(60.4));
        e.take_offset = s(3.0);
        p.video_tracks[below].add(e);
        let e = VideoEvent::new(p.new_id(), landscape, s(20.0), s(12.0));
        p.video_tracks[above].add(e);
        let e = AudioEvent::new(p.new_id(), microphone, s(0.0), s(60.0));
        p.audio_tracks[voice].add(e);
        let track = p.audio_tracks[voice].id;
        for gone in [(10.0, 12.0), (25.0, 26.0), (2.0, 3.0), (40.0, 44.0)] {
            let cut = cut_with(&p, track, |_| true);
            let on = |t: usize| p.video_tracks[t].events.iter().filter(|e| cut.contains(&e.id)).count();
            assert_eq!((on(below), on(above)), (p.video_tracks[below].events.len(), 0));
            let gone = neat(&p, track, &cut, &[(s(gone.0), s(gone.1))]);
            take_out(&mut p, &gone, &cut);
        }
        assert_eq!(p.video_tracks[below].events.len(), 5);
        assert_eq!(p.video_tracks[above].events[0].length, s(11.0));
        let apart = |t: f64| (p.video_tracks[below].events.iter().find(|e| e.start <= s(t) && s(t) < e.end()).unwrap().source_seconds(Time::ZERO) - p.audio_tracks[voice].events.iter().find(|e| e.start <= s(t) && s(t) < e.end()).unwrap().take_offset.seconds()).round();
        assert!([1.0, 5.0, 15.0, 30.0, 50.0].iter().all(|t| apart(*t) == 3.0));
    }

    #[test]
    fn nothing_flashes_by() {
        let (p, _) = project();
        let track = voice(&p).id;
        let cut = cut_with(&p, track, |_| true);
        // 40 ms at the start and at the end, 50 ms between two cuts; past the clip, nothing to cut.
        let gone = neat(&p, track, &cut, &[(s(0.04), s(1.0)), (s(1.05), s(2.0)), (s(9.0), s(9.95)), (s(11.0), s(12.0))]);
        assert_eq!(gone, [(s(0.0), s(2.0)), (s(9.0), s(10.0))]);
        assert_eq!(moved(&gone, s(1.0)), s(0.0));
        assert_eq!(moved(&gone, s(9.5)), s(7.0));
        assert_eq!(moved(&gone, s(20.0)), s(17.0));
    }

    #[test]
    fn an_hour_is_tidied_at_once() {
        let mut p = Project::new(ProjectSettings::default());
        let film = p.add_media("film", MediaSource::File { path: "film.mp4".into() });
        let words: Vec<(f64, f64, &str)> = (0..9000).map(|k| f64::from(k) * 0.4).map(|t| (t, t + if (t / 2.0) as i64 % 2 == 0 { 0.4 } else { 0.05 }, "mot")).collect();
        let words: Vec<_> = words.into_iter().enumerate().filter(|(i, _)| i % 5 != 0).map(|(_, w)| w).collect();
        p.media[0].transcripts.push(heard(3600.0, &words, &[]));
        let (pictures, voice) = (pictures_on(&mut p, "pictures"), sounds_on(&mut p, "voice"));
        let group = p.new_id();
        let mut e = VideoEvent::new(p.new_id(), film, s(0.0), s(3600.0));
        e.group = Some(group);
        p.video_tracks[pictures].add(e);
        let mut e = AudioEvent::new(p.new_id(), film, s(0.0), s(3600.0));
        e.group = Some(group);
        p.audio_tracks[voice].add(e);
        let track = p.audio_tracks[voice].id;
        let clock = std::time::Instant::now();
        let cut = cut_with(&p, track, |_| true);
        let gone = neat(&p, track, &cut, &tidied(&read(&p, &p.audio_tracks[voice]), Some(Silences { longer: s(0.3), leave: s(0.1) }), true));
        take_out(&mut p, &gone, &cut);
        let again = cut_with(&p, track, |_| true);
        assert_eq!(again.len(), 2 * p.audio_tracks[voice].events.len());
        let took = clock.elapsed();
        assert!(gone.len() > 1500 && took.as_secs_f64() < 1.0, "{} cuts in {took:?}", gone.len());
        p.validate().unwrap();
    }
}
