//! Edit decision lists (CMX 3600): one line of text for each cut, with timecodes, and the names of
//! the clips in the comments below it.
//!
//! ```text
//! 002  A001     V     D    024 01:00:10:00 01:00:14:00 01:00:04:00 01:00:08:00
//! M2   A001            048.0       01:00:10:00
//! * FROM CLIP NAME: First.mov
//! * TO CLIP NAME: Second.mov
//! ```

use std::collections::HashMap;

use rveg_core::{Curve, FrameRate, Time};

use super::names::{self, Look};
use super::report::count;
use super::{Clip, Edit, Mark, Media, Pace, Passage, Sequence, Source, Track, files, frames};
use crate::markers::MarkerColor;

/// A place in a tape: hours, minutes, seconds, frames, and whether it skips numbers to stay on time.
#[derive(Copy, Clone, Debug, Default, PartialEq)]
struct Code {
    hms: [u32; 3],
    frame: u32,
    drop: bool,
}

impl Code {
    fn read(text: &str) -> Option<Code> {
        let drop = text.contains([';', ',', '.']);
        let parts: Vec<&str> = text.split([':', ';', ',', '.']).collect();
        let n = |i: usize| parts.get(i).filter(|p| (1..=3).contains(&p.len()) && p.bytes().all(|b| b.is_ascii_digit())).and_then(|p| p.parse::<u32>().ok());
        (parts.len() == 4).then_some(())?;
        Some(Code { hms: [n(0)?, n(1)?, n(2)?], frame: n(3)?, drop })
    }

    /// Frames since zero, for `base` frames in a second.
    fn frames(self, base: u32, drop: bool) -> i64 {
        let [h, m, s] = self.hms.map(i64::from);
        let minutes = h * 60 + m;
        // Two numbers are skipped each minute (four at 60), but every tenth one.
        let skipped = if drop && base % 30 == 0 { i64::from(base / 15) * (minutes - minutes / 10) } else { 0 };
        (minutes * 60 + s) * i64::from(base) + i64::from(self.frame) - skipped
    }
}

/// How a line comes after the one before.
#[derive(Clone, Debug, PartialEq)]
enum Way {
    Cut,
    /// Over so many frames.
    Dissolve(u32),
    Wipe(u32, u32),
}

/// A line of the list, with what the comments below it say.
#[derive(Clone, Debug, Default)]
struct Line {
    number: String,
    reel: String,
    picture: bool,
    /// The numbers of its sounds, from 1.
    sounds: Vec<u32>,
    way: Option<Way>,
    source: [Code; 2],
    record: [Code; 2],
    name: Option<String>,
    to: Option<String>,
    path: Option<String>,
    /// Frames per second, below 0 backward.
    speed: Option<f64>,
    frozen: bool,
    marks: Vec<(Code, MarkerColor, String)>,
}

/// "V", "A2", "AA/V", "B", "A12"… → picture, sounds.
fn channels(text: &str) -> Option<(bool, Vec<u32>)> {
    let upper = text.to_uppercase();
    let mut out = (false, Vec::new());
    for part in upper.split('/').flat_map(|p| p.split(',')) {
        match part.trim() {
            "V" | "VA1" => out.0 = true,
            "B" => out = (true, vec![1]),
            "NONE" | "" => {}
            "AA" => out.1.extend([1, 2]),
            "A" => out.1.push(1),
            p => match p.strip_prefix('A').map(|n| n.trim_end_matches('V')).and_then(|n| n.parse::<u32>().ok()) {
                Some(n) if (1..=99).contains(&n) => {
                    out.0 |= p.ends_with('V');
                    out.1.push(n);
                }
                _ => return None,
            },
        }
    }
    Some(out)
}

/// A cut: its number, its reel, its channels, its way, then four timecodes.
fn cut(text: &str) -> Option<Line> {
    let words: Vec<&str> = text.split_whitespace().collect();
    let first = words.iter().position(|w| Code::read(w).is_some())?;
    let codes: Vec<Code> = words[first..].iter().map_while(|w| Code::read(w)).collect();
    let [a, b, c, d] = *codes.get(..4)? else { return None };
    let head = &words[..first];
    if head.len() < 3 || !head[0].starts_with(|c: char| c.is_ascii_digit()) {
        return None;
    }
    // The way is last, with its length; a reel may have spaces in its name.
    let last = *head.last()?;
    let (kind, over, before) = match head[head.len() - 2].to_uppercase().as_str() {
        kind if last.bytes().all(|b| b.is_ascii_digit()) && (kind == "D" || kind.starts_with(['W', 'K'])) => (kind.to_owned(), last.parse().ok()?, head.len() - 2),
        _ => (last.to_uppercase(), 0, head.len() - 1),
    };
    let way = match kind.as_str() {
        "C" => Way::Cut,
        "D" => Way::Dissolve(over),
        k if k.starts_with('W') => Way::Wipe(k[1..].trim_end_matches('*').parse().unwrap_or(1), over),
        // A key: over the picture below, which only the machine knew.
        k if k.starts_with('K') => Way::Cut,
        _ => return None,
    };
    let (picture, sounds) = channels(head.get(before.checked_sub(1)?)?)?;
    let reel = head.get(1..before - 1)?.join(" ");
    Some(Line { number: head[0].to_owned(), reel, picture, sounds, way: Some(way), source: [a, b], record: [c, d], ..Line::default() })
}

/// How long after zero the timecode `text` of a file at `rate` is.
pub fn start_of(text: &str, rate: FrameRate) -> Option<Time> {
    let code = Code::read(text)?;
    Some(frames(rate, code.frames(rate.fps().ceil() as u32, code.drop) as f64))
}

fn is_black(reel: &str) -> bool {
    ["BL", "BLK", "BLACK"].iter().any(|b| reel.eq_ignore_ascii_case(b))
}

/// Whether the reel says which file it is: "AX" and the like are for all those that are not tapes.
fn says(reel: &str) -> bool {
    !["AX", "UNKNOWN", "NONE", "UNKNOWNR", ""].iter().any(|n| reel.eq_ignore_ascii_case(n))
}

/// `known`: the frames per second it counts in, when something else says it.
pub fn read(text: &str, known: Option<FrameRate>) -> Edit {
    let mut title = String::new();
    let mut lines: Vec<Line> = Vec::new();
    let mut drop_frame = None;
    let mut told = None;
    for raw in text.lines() {
        let line = raw.trim();
        let upper = line.to_uppercase();
        if let Some(line) = cut(line) {
            lines.push(line);
            continue;
        }
        if upper.starts_with("TITLE:") {
            title = line[6..].trim().to_owned();
            continue;
        }
        if upper.starts_with("FCM:") {
            drop_frame = drop_frame.or(Some(!upper.contains("NON")));
            // Vegas says how many frames there are.
            told = told.or_else(|| upper.split_whitespace().filter_map(|w| w.parse::<f64>().ok()).find(|n| (10.0..=240.0).contains(n)));
            continue;
        }
        let Some(last) = lines.last_mut() else { continue };
        if upper.starts_with("M2") {
            let words: Vec<&str> = line.split_whitespace().skip(1).collect();
            if let Some(at) = words.iter().position(|w| Code::read(w).is_some()).filter(|at| *at > 0) {
                let speed = words[at - 1].parse().ok();
                let reel = words[..at - 1].join(" ");
                // In a dissolve, it says which of the two it speaks of.
                let len = lines.len();
                let two = len > 1 && lines[len - 2].number == lines[len - 1].number && lines[len - 1].reel != reel && lines[len - 2].reel == reel;
                lines[if two { len - 2 } else { len - 1 }].speed = speed;
            }
            continue;
        }
        if upper.starts_with("AUD") {
            last.sounds.extend(line.split_whitespace().skip(1).filter_map(|w| w.parse::<u32>().ok()).filter(|n| (1..=99).contains(n)));
            continue;
        }
        let said = line.trim_start_matches('*').trim_start();
        let Some((what, value)) = said.split_once(':') else {
            last.frozen |= upper.contains("FREEZE FRAME");
            continue;
        };
        let value = Some(value.trim()).filter(|v| !v.is_empty()).map(str::to_owned);
        match what.trim().to_uppercase().as_str() {
            "FROM CLIP NAME" | "CLIP NAME" => last.name = value.or(last.name.take()),
            "TO CLIP NAME" | "TO CLIP" => last.to = value.or(last.to.take()),
            "FROM CLIP" | "FROM FILE" | "SOURCE FILE" | "FILE" | "FILE PATH" | "MEDIA FILE" | "SOURCE FILE PATH" => last.path = value.or(last.path.take()),
            "LOC" => {
                let mut words = value.as_deref().unwrap_or_default().split_whitespace();
                if let Some(code) = words.next().and_then(Code::read) {
                    let color = MarkerColor::named(words.next().unwrap_or_default());
                    last.marks.push((code, color, words.collect::<Vec<_>>().join(" ")));
                }
            }
            // Ours say it.
            "FRAME RATE" => told = told.or_else(|| value?.parse().ok().filter(|n| (1.0..=1000.0).contains(n))),
            _ => last.frozen |= upper.contains("FREEZE FRAME"),
        }
    }
    let drop = drop_frame == Some(true) || lines.iter().any(|l| l.record[0].drop);
    let mut edit = Edit::default();
    let rate = known.unwrap_or_else(|| rate_of(&lines, drop, told, &mut edit));
    edit.sequences.push(Sequence { name: title, rate: Some(rate), ..Sequence::default() });
    laid(&mut edit, &lines, rate, drop, told.is_some());
    edit
}

/// The frames per second of a list, which does not say it: enough for the largest of the numbers it
/// gives to frames.
fn rate_of(lines: &[Line], drop: bool, told: Option<f64>, edit: &mut Edit) -> FrameRate {
    let largest = lines.iter().flat_map(|l| l.record).map(|c| c.frame).max().unwrap_or(0);
    if let Some(rate) = told.and_then(|t| [FrameRate::FPS_23_976, FrameRate::FPS_29_97, FrameRate::FPS_59_94].into_iter().find(|r| (r.fps() - t).abs() < 0.02).or(FrameRate::reduced(t.round() as u64, 1))) {
        return rate;
    }
    if drop {
        return if largest >= 30 { FrameRate::FPS_59_94 } else { FrameRate::FPS_29_97 };
    }
    let whole = |r: FrameRate| largest < r.fps().ceil() as u32;
    let rate = [FrameRate::FPS_24, FrameRate::FPS_25, FrameRate::FPS_30, FrameRate::FPS_50, FrameRate::FPS_60, FrameRate::FPS_120].into_iter().find(|r| whole(*r)).unwrap_or(FrameRate::FPS_240);
    edit.report.guessed_rate = Some(rate.fps());
    rate
}

/// The clips of the list, on a track for the pictures and one for each of its sounds.
fn laid(edit: &mut Edit, lines: &[Line], rate: FrameRate, drop: bool, ours: bool) {
    let base = rate.fps().ceil() as u32;
    let place = |c: Code| c.frames(base, drop);
    // Tapes start at one o'clock.
    let cuts = lines.iter().filter(|l| place(l.record[1]) > place(l.record[0])).map(|l| place(l.record[0]));
    let first = cuts.chain(lines.iter().flat_map(|l| &l.marks).map(|m| place(m.0))).min().unwrap_or(0);
    let hour = i64::from(base) * 3600;
    let zero = match first / hour * hour {
        // Ours always do, however late their first cut is.
        z if ours && (hour..10 * hour).contains(&z) => hour,
        z if first - z <= hour / 12 => z,
        _ => first,
    };
    let at = |c: Code| frames(rate, (place(c) - zero) as f64);
    let mut video = Track::default();
    let mut audio: HashMap<u32, Track> = HashMap::new();
    let mut media: HashMap<String, usize> = HashMap::new();
    // Where a file is may be said below one of its lines only.
    let mut paths: HashMap<String, &String> = HashMap::new();
    for (l, path) in lines.iter().filter_map(|l| Some((l, l.path.as_ref()?))) {
        if let Some(name) = l.to.as_ref().or(l.name.as_ref()).filter(|n| files::of_url(path).file_name().is_some_and(|f| f.to_string_lossy().eq_ignore_ascii_case(n))) {
            paths.entry(name.to_lowercase()).or_insert(path);
        }
    }
    let mut link = 0;
    for (i, l) in lines.iter().enumerate() {
        let (start, end) = (at(l.record[0]), at(l.record[1]));
        for (code, color, label) in &l.marks {
            edit.sequences[0].markers.push(Mark { color: *color, ..Mark::new(at(*code), label) });
        }
        if end <= start {
            continue;
        }
        // The second line of a dissolve: its own name is the one it goes to.
        let before = i.checked_sub(1).map(|b| &lines[b]).filter(|b| b.number == l.number);
        let coming = l.way != Some(Way::Cut) && before.is_some();
        // The names are below the second line, for both of them.
        let after = lines.get(i + 1).filter(|n| n.number == l.number && n.to.is_some());
        let name = if coming { l.to.as_ref().or(l.name.as_ref()) } else { l.name.as_ref().or(after.and_then(|n| n.name.as_ref())) };
        let path = l.path.as_ref().filter(|_| !coming || l.to.is_none()).or_else(|| paths.get(&name?.to_lowercase()).copied());
        let source = if is_black(&l.reel) {
            None
        } else {
            let path = path.map(|p| files::of_url(p)).unwrap_or_default();
            let own = name.cloned().or_else(|| path.file_name().map(|n| n.to_string_lossy().into_owned())).unwrap_or_else(|| l.reel.clone());
            let key = format!("{}|{}", if says(&l.reel) { l.reel.as_str() } else { "" }, if path.as_os_str().is_empty() { own.to_lowercase() } else { path.to_string_lossy().to_lowercase() });
            let index = *media.entry(key).or_insert_with(|| {
                edit.media.push(Media { name: own.clone(), path, by_timecode: Some(frames(rate, Code { hms: [1, 0, 0], ..Code::default() }.frames(base, drop) as f64)), ..Media::default() });
                edit.media.len() - 1
            });
            Some((own, index))
        };
        let Some((name, index)) = source else {
            // Black comes in over what is there: it goes away.
            if let Some(Way::Dissolve(n) | Way::Wipe(_, n)) = l.way.as_ref().filter(|_| before.is_some()) {
                let length = frames(rate, f64::from(*n));
                let tracks = l.picture.then_some(&mut video).into_iter().chain(audio.iter_mut().filter(|(n, _)| l.sounds.contains(n)).map(|(_, t)| t));
                for c in tracks.filter_map(|t| t.clips.last_mut()).filter(|c| (c.end() - start).seconds().abs() < 0.002) {
                    c.length += length;
                    c.fade_out = Some(Passage { length: length.min(c.length), look: None, curve: Curve::Linear });
                }
            }
            continue;
        };
        let mut clip = Clip::new(&name, Source::File(index), start, end - start);
        let source = [place(l.source[0]), place(l.source[1])];
        clip.take = frames(rate, source[0] as f64);
        let spent = (source[1] - source[0]) as f64 / (place(l.record[1]) - place(l.record[0])) as f64;
        let speed = l.speed.map(|s| s / rate.fps()).filter(|s| s.is_finite());
        clip.pace = Pace::Steady(match speed {
            Some(s) if s.abs() < 1e-3 => 0.0,
            Some(s) if (s - 1.0).abs() < 2e-3 => 1.0,
            // Over a long clip, what it plays says it better than a number with one decimal.
            Some(s) if s > 0.0 && (spent - s).abs() < 0.01 && place(l.record[1]) - place(l.record[0]) > 20 * i64::from(base) => spent,
            Some(s) => s,
            None if l.frozen => 0.0,
            // Without a word on it, only a clear difference is one of speed.
            None if spent > 0.0 && (spent - 1.0).abs() > 0.05 && (source[1] - source[0] - place(l.record[1]) + place(l.record[0])).abs() > 2 => spent,
            None => 1.0,
        });
        if let Pace::Steady(s) = clip.pace
            && s < 0.0
        {
            // Backward, from the end of what it plays.
            clip.take = frames(rate, source[1].max(source[0]) as f64);
        }
        let over = match &l.way {
            Some(Way::Dissolve(n)) if *n > 0 => Some((frames(rate, f64::from(*n)), None)),
            Some(Way::Wipe(code, n)) if *n > 0 => Some((
                frames(rate, f64::from(*n)),
                match names::wipe(*code) {
                    Look::Known(p) => Some(p),
                    _ => {
                        count(&mut edit.report.transitions, &format!("W{code:03}"));
                        None
                    }
                },
            )),
            _ => None,
        };
        let sounds: Vec<u32> = l.sounds.clone();
        link += 1;
        clip.link = Some(link);
        if l.picture {
            let mut clip = clip.clone();
            if let Some((length, look)) = &over {
                come_in(&mut video, &mut clip, *length, Passage { length: *length, look: look.clone(), curve: Curve::Linear });
            }
            video.clips.push(clip);
        }
        let mut taken = 0;
        for (k, n) in sounds.iter().enumerate() {
            if k < taken {
                continue;
            }
            // Two channels that follow each other are the sides of one sound.
            let both = n % 2 == 1 && sounds.get(k + 1) == Some(&(n + 1));
            taken = k + if both { 2 } else { 1 };
            let mut clip = Clip { channels: Some(((*n as usize - 1).min(255), if both { 2 } else { 1 })), ..clip.clone() };
            let track = audio.entry(*n).or_default();
            if let Some((length, _)) = &over {
                come_in(track, &mut clip, *length, Passage { length: *length, look: None, curve: Curve::Fast });
            }
            track.clips.push(clip);
        }
    }
    let mut audio: Vec<(u32, Track)> = audio.into_iter().collect();
    audio.sort_by_key(|a| a.0);
    audio.iter_mut().map(|a| &mut a.1).chain([&mut video]).for_each(whole);
    paired(&mut audio);
    let s = &mut edit.sequences[0];
    s.video = Some(video).filter(|v| !v.clips.is_empty()).into_iter().collect();
    s.audio = audio.into_iter().map(|a| a.1).filter(|t| !t.clips.is_empty()).collect();
    s.markers.sort_by_key(|m| m.at);
}

/// `clip` comes in over `length` from what is before it on `track`, which goes on until then.
fn come_in(track: &mut Track, clip: &mut Clip, length: Time, passage: Passage) {
    let length = length.min(clip.length);
    match track.clips.last_mut().filter(|a| a.end() + Time::from_millis(1) >= clip.start && a.start < clip.start) {
        Some(from) => {
            from.length = from.length.max(clip.start + length - from.start);
            clip.into = Some(Passage { length, ..passage });
        }
        None => clip.fade_in = Some(Passage { length, ..passage }),
    }
}

/// Some programs write a transition as an event of its own, that lasts as long as it, then the rest
/// of the clip: they are one.
fn whole(track: &mut Track) {
    let mut i = 1;
    while i < track.clips.len() {
        let [a, b] = &track.clips[i - 1..=i] else { break };
        let Pace::Steady(speed) = a.pace else { break };
        let near = |a: Time, b: Time| (a - b).seconds().abs() < 0.002;
        let is_rest = a.into.as_ref().is_some_and(|p| p.length >= a.length)
            && (b.into.is_none() && b.fade_in.is_none())
            && (&a.source, &a.pace, a.channels) == (&b.source, &b.pace, b.channels)
            && near(a.end(), b.start)
            && near(a.take + a.length.scale(speed), b.take);
        if is_rest {
            track.clips[i - 1].length = b.end() - a.start;
            track.clips.remove(i);
        } else {
            i += 1;
        }
    }
}

/// The two sides of a sound written on two lines, A and A2, become one.
fn paired(tracks: &mut [(u32, Track)]) {
    for i in 1..tracks.len() {
        if tracks[i].0 % 2 != 0 || tracks[i - 1].0 + 1 != tracks[i].0 {
            continue;
        }
        let (left, right) = tracks.split_at_mut(i);
        let left = &mut left[i - 1].1;
        right[0].1.clips.retain(|r| {
            let same = left.clips.iter_mut().find(|l| l.source == r.source && l.start == r.start && l.length == r.length && l.take == r.take && l.channels.is_some_and(|c| c.1 == 1));
            match same {
                Some(l) => {
                    l.channels = l.channels.map(|c| (c.0, 2));
                    false
                }
                None => true,
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LIST: &str = "TITLE: My edit\r\nFCM: NON-DROP FRAME\r\n\r\n\
        001  AX       AA/V  C        00:00:01:00 00:00:05:00 01:00:00:00 01:00:04:00\r\n* FROM CLIP NAME: First.mov\r\n* LOC: 01:00:02:00 RED     Look here\r\n\
        002  AX       V     C        00:00:05:00 00:00:05:00 01:00:04:00 01:00:04:00\r\n\
        002  TAPE 2   V     D    024 00:01:00:00 00:01:04:00 01:00:04:00 01:00:08:00\r\n* FROM CLIP NAME: First.mov\r\n* TO CLIP NAME: Second.mov\r\n\
        003  AX       V     C        00:00:00:00 00:00:02:00 01:00:08:00 01:00:12:00\r\nM2   AX            012.0                00:00:00:00\r\n*FROM CLIP NAME:Slow.mov\r\n\
        004  BL       V     C        00:00:00:00 00:00:01:00 01:00:12:00 01:00:13:00\r\n\
        005  AX       V     W001 012 00:00:00:00 00:00:02:00 01:00:13:00 01:00:15:00\r\n* FROM CLIP NAME: Wiped.mov\r\n";

    fn seconds(t: Time) -> f64 {
        (t.seconds() * 1000.0).round() / 1000.0
    }

    #[test]
    fn a_list_becomes_clips_with_their_dissolves_and_speeds() {
        let e = read(LIST, None);
        let s = &e.sequences[0];
        assert_eq!((s.name.as_str(), s.rate, e.report.guessed_rate), ("My edit", Some(FrameRate::FPS_24), Some(24.0)));
        assert_eq!(s.markers, [Mark { color: MarkerColor::Red, ..Mark::new(Time::from_seconds(2.0), "Look here") }]);
        let clips: Vec<(&str, f64, f64, f64, &Pace)> = s.video[0].clips.iter().map(|c| (c.name.as_str(), seconds(c.start), seconds(c.end()), seconds(c.take), &c.pace)).collect();
        let own = Pace::Steady(1.0);
        assert_eq!(clips, [("First.mov", 0.0, 5.0, 1.0, &own), ("Second.mov", 4.0, 8.0, 60.0, &own), ("Slow.mov", 8.0, 12.0, 0.0, &Pace::Steady(0.5)), ("Wiped.mov", 13.0, 15.0, 0.0, &own)]);
        assert_eq!(s.video[0].clips[1].into.as_ref().map(|p| (p.length, p.look.is_none())), Some((Time::from_seconds(1.0), true)));
        // After black, a wipe comes from nothing.
        assert_eq!(s.video[0].clips[3].fade_in.as_ref().and_then(|p| p.look.as_ref()).map(|l| l.plugin.as_str()), Some("rveg.linear_wipe"));
        assert_eq!(s.audio.len(), 1);
        assert_eq!((s.audio[0].clips.len(), s.audio[0].clips[0].channels, s.audio[0].clips[0].link), (1, Some((0, 2)), s.video[0].clips[0].link));
        assert_eq!(e.media.iter().map(|m| m.name.as_str()).collect::<Vec<_>>(), ["First.mov", "Second.mov", "Slow.mov", "Wiped.mov"]);
    }

    #[test]
    fn a_dissolve_written_apart_is_the_start_of_its_clip() {
        let e = read(
            "1 T V C 01:00:04:05 01:00:04:14 01:00:00:00 01:00:00:09\n* FROM CLIP NAME: A\n2 T V C 01:00:04:14 01:00:04:14 01:00:00:09 01:00:00:09\n\
            2 T V D 010 01:00:08:08 01:00:08:18 01:00:00:09 01:00:00:19\n* FROM CLIP NAME: A\n* TO CLIP NAME: B\n3 T V C 01:00:08:18 01:00:09:04 01:00:00:19 01:00:01:05\n* FROM CLIP NAME: B\n",
            None,
        );
        let [a, b] = &e.sequences[0].video[0].clips[..] else { panic!("{:?}", e.sequences[0].video[0].clips) };
        let frame = |n: i64| frames(FrameRate::FPS_24, n as f64);
        assert_eq!((a.start, a.end(), b.start, b.end()), (Time::ZERO, frame(19), frame(9), frame(29)));
        assert_eq!(b.into.as_ref().map(|p| p.length), Some(frame(10)));
    }

    #[test]
    fn drop_frame_timecodes_stay_on_time() {
        assert_eq!(Code::read("00:01:00;02").unwrap().frames(30, true), 1800);
        assert_eq!(Code::read("00:10:00;00").unwrap().frames(30, true), 17_982);
        assert_eq!(Code::read("01:00:00;00").unwrap().frames(60, true), 215_784);
        assert_eq!((Code::read("1:2:3"), Code::read("aa:00:00:00"), Code::read("00:00:00:")), (None, None, None));
        let e = read("001 AX V C 00:00:00;00 00:10:00;00 01:00:00;00 01:10:00;00\n* FROM CLIP NAME: a\n", None);
        let s = &e.sequences[0];
        assert_eq!((s.rate, e.report.guessed_rate), (Some(FrameRate::FPS_29_97), None));
        assert!((s.video[0].clips[0].length.seconds() - 600.0).abs() < 0.02);
    }

    #[test]
    fn sounds_on_two_lines_are_one_and_a_reverse_starts_from_the_end() {
        let e = read("1 AX A C 00:00:00:00 00:00:02:00 01:00:00:00 01:00:02:00\n* FROM CLIP NAME: a.wav\n2 AX A2 C 00:00:00:00 00:00:02:00 01:00:00:00 01:00:02:00\n* FROM CLIP NAME: a.wav\n\
            3 AX V C 00:00:04:00 00:00:06:00 01:00:02:00 01:00:04:00\nM2 AX -024.0 00:00:04:00\n* FROM CLIP NAME: back.mov\n4 AX V C 00:00:09:00 00:00:09:01 01:00:04:00 01:00:06:00\nM2 AX 000.0 00:00:09:00\n* FROM CLIP NAME: still.mov\n", None);
        let s = &e.sequences[0];
        assert_eq!((s.audio.len(), s.audio[0].clips[0].channels), (1, Some((0, 2))));
        let v = &s.video[0].clips;
        assert_eq!((&v[0].pace, v[0].take), (&Pace::Steady(-1.0), Time::from_seconds(6.0)));
        assert_eq!((&v[1].pace, v[1].take), (&Pace::Steady(0.0), Time::from_seconds(9.0)));
    }

    #[test]
    fn channels_and_ways_are_read_as_programs_write_them() {
        assert_eq!(channels("V"), Some((true, vec![])));
        assert_eq!(channels("AA/V"), Some((true, vec![1, 2])));
        assert_eq!(channels("A2/V"), Some((true, vec![2])));
        assert_eq!(channels("B"), Some((true, vec![1])));
        assert_eq!(channels("A12"), Some((false, vec![12])));
        assert_eq!((channels("NONE"), channels("XYZ")), (Some((false, vec![])), None));
        for no in ["", "FCM: DROP FRAME", "001 AX V C 00:00:00:00 00:00:01:00", "* 001 AX V C 00:00:00:00 00:00:01:00 00:00:00:00 00:00:01:00", "001 V C 00:00:00:00 00:00:01:00 00:00:00:00 00:00:01:00 "] {
            assert!(cut(no).is_none_or(|l| l.reel.is_empty()), "{no}");
        }
    }
}
