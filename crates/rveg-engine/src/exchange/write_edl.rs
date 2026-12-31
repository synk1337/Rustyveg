//! Writing edit decision lists (CMX 3600). One holds a single track of pictures and four channels of
//! sound: an edit with more is written as several of them, the lowest pictures first, since they are
//! what the edit is built on.

use rveg_core::FrameRate;

use super::describe::Described;
use super::edl::start_of;
use super::names;
use super::laid::{Item, Thing, frame, laid, rate_of, told};
use super::{Clip, Pace, Passage, Source, Track};

/// The reel of a file, which has none.
const FILE: &str = "AX";
const BLACK: &str = "BL";

/// A cut, or what comes in over what was there.
struct Event {
    at: i64,
    picture: bool,
    text: String,
}

struct List<'a> {
    d: &'a Described,
    rate: FrameRate,
    /// Whole frames in a second of timecode.
    base: i64,
}

/// The lists of an edit called `name`.
pub fn write(d: &Described, name: &str) -> Vec<String> {
    let s = &d.edit.sequences[d.edit.main];
    let rate = rate_of(told(s.rate.unwrap_or(FrameRate::FPS_30)));
    let list = List { d, rate, base: rate.fps().ceil() as i64 };
    // What is off has no place here.
    let there = |t: &&Track| !t.muted && !t.clips.is_empty();
    let video: Vec<&Track> = s.video.iter().rev().filter(there).collect();
    let audio: Vec<&Track> = s.audio.iter().filter(there).collect();
    let n = video.len().max(audio.len().div_ceil(2)).max(1);
    let title: String = name.chars().filter(|c| !c.is_control()).collect();
    (0..n)
        .map(|k| {
            let mut ids = 0;
            let pictures = video.get(k).map_or(Vec::new(), |t| laid(t, rate, &mut ids));
            let sounds: Vec<Vec<Thing>> = audio.iter().skip(2 * k).take(2).map(|t| laid(t, rate, &mut ids)).collect();
            let mut events = Vec::new();
            // A cut of the first sounds that is one of the pictures too is said with it.
            let mut said = vec![false; sounds.first().map_or(0, Vec::len)];
            for (i, thing) in pictures.iter().enumerate() {
                let Thing::Clip(item) = thing else { continue };
                let same = |t: &Thing| matches!(t, Thing::Clip(a) if a.clip.link.is_some() && list.alike(item, a));
                let with = sounds.first().and_then(|s| s.iter().position(same));
                let channels = match with {
                    Some(at) => {
                        said[at] = true;
                        if sides(sounds[0].get(at)) == 1 { "A/V" } else { "AA/V" }
                    }
                    None => "V",
                };
                events.extend(list.event(&pictures, i, item, channels, None));
            }
            for (n, things) in sounds.iter().enumerate() {
                for (i, thing) in things.iter().enumerate() {
                    let Thing::Clip(item) = thing else { continue };
                    if n == 0 && said[i] {
                        continue;
                    }
                    let (channels, more) = match (n, sides(Some(thing))) {
                        (0, 1) => ("A", None),
                        (0, _) => ("AA", None),
                        (_, 1) => ("NONE", Some("AUD   3")),
                        _ => ("NONE", Some("AUD   3    4")),
                    };
                    events.extend(list.event(things, i, item, channels, more));
                }
            }
            events.sort_by_key(|e| (e.at, !e.picture));
            let mut marks: Vec<(i64, &str, &str)> = if k == 0 { s.markers.iter().map(|m| (frame(rate, m.at), m.color.said(true), m.label.as_str())).collect() } else { Vec::new() };
            marks.sort_by_key(|m| m.0);
            let mut marks = marks.into_iter().peekable();
            let mut out = format!("TITLE: {title}\r\nFCM: NON-DROP FRAME\r\n");
            for (i, e) in events.iter().enumerate() {
                out += "\r\n";
                out += &e.text.replace("{n}", &format!("{:03}", i + 1));
                // Nothing else says how many frames these numbers count, and it is a comment to those who
                // do not know it.
                if i == 0 {
                    out += &format!("* FRAME RATE: {}\r\n", (rate.fps() * 100.0).round() / 100.0);
                }
                // The markers until the next one.
                let next = events.get(i + 1).map_or(i64::MAX, |e| e.at);
                while let Some((at, color, label)) = marks.next_if(|m| m.0 < next) {
                    let label: String = label.chars().map(|c| if c.is_control() { ' ' } else { c }).collect();
                    out += &format!("* LOC: {} {color:<7} {label}\r\n", list.record(at));
                }
            }
            out
        })
        .collect()
}

fn sides(thing: Option<&Thing>) -> usize {
    if let Some(Thing::Clip(i)) = thing { i.clip.channels.map_or(2, |c| c.1) } else { 2 }
}

impl List<'_> {
    fn code(&self, frames: i64) -> String {
        let n = frames.max(0);
        let (seconds, f) = (n / self.base, n % self.base);
        format!("{:02}:{:02}:{:02}:{f:02}", seconds / 3600, seconds / 60 % 60, seconds % 60)
    }

    /// The tape starts at one o'clock.
    fn record(&self, at: i64) -> String {
        self.code(at + 3600 * self.base)
    }

    /// Whether the picture and the sound of a clip are cut together.
    fn alike(&self, a: &Item, b: &Item) -> bool {
        let plain = |i: &Item| i.under == (false, false);
        a.clip.link == b.clip.link && (a.start, a.end) == (b.start, b.end) && plain(a) && plain(b) && a.clip.source == b.clip.source && a.clip.pace == b.clip.pace && self.source(a, a.start) == self.source(b, b.start)
    }

    fn speed(c: &Clip) -> f64 {
        if let Pace::Steady(s) = c.pace { s } else { 1.0 }
    }

    /// The frame of its tape that `item` shows at frame `at` of the edit.
    fn source(&self, item: &Item, at: i64) -> i64 {
        let c = item.clip;
        let Source::File(i) = c.source else { return 0 };
        let facts = self.d.facts[i].as_ref();
        let own = facts.and_then(|f| f.rate).unwrap_or(self.rate);
        let start = facts.and_then(|f| f.timecode.as_deref()).and_then(|t| start_of(t, own)).unwrap_or_default();
        let inside = c.take.seconds() + (at as f64 / self.rate.fps() - c.start.seconds()) * List::speed(c);
        ((start.seconds() + inside) * self.rate.fps()).round() as i64
    }

    fn name(&self, c: &Clip) -> String {
        let Source::File(i) = c.source else { return c.name.clone() };
        let m = &self.d.edit.media[i];
        m.path.file_name().map_or_else(|| m.name.clone(), |n| n.to_string_lossy().into_owned())
    }

    /// The cut to `item`, the one at `i` of its track, and the one to black when it fades out.
    fn event(&self, things: &[Thing], i: usize, item: &Item, channels: &str, more: Option<&str>) -> Vec<Event> {
        let c = item.clip;
        let picture = channels.contains('V');
        let passage = |at: Option<usize>| at.and_then(|k| things.get(k)).and_then(|t| if let Thing::Passage { start, end, passage, .. } = t { Some((*start, *end, *passage)) } else { None });
        let neighbor = |at: Option<usize>| at.and_then(|k| things.get(k)).and_then(|t| if let Thing::Clip(i) = t { Some(i) } else { None });
        let before = passage(i.checked_sub(1)).filter(|_| item.under.0);
        // One frame at least is there before it goes away.
        let from = before.map_or(item.start + 1, |b| b.1);
        let after = passage(Some(i + 1)).filter(|a| item.under.1 && a.1 > from).map(|a| (a.0.max(from), a.1, a.2));
        // It goes on beneath what comes next, which has its own line.
        let end = after.map_or(item.end, |a| a.0);
        let speed = List::speed(c);
        let line = |reel: &str, way: &str, over: Option<i64>, source: [i64; 2], record: [i64; 2]| {
            let over = over.map_or(String::new(), |n| format!("{n:03}"));
            let [a, b] = source.map(|f| self.code(f));
            let [from, to] = record.map(|f| self.record(f));
            let also = more.map_or(String::new(), |m| format!("{m}\r\n"));
            format!("{{n}}  {reel:<8} {channels:<5} {way:<4} {over:>3} {a} {b} {from} {to}\r\n{also}")
        };
        let way = |p: &Passage| p.look.as_ref().filter(|_| picture).and_then(names::wipe_code).map_or("D".to_owned(), |code| format!("W{code:03}"));
        // Backward, its in and out points are still in the order of the tape.
        let of = |from: i64, to: i64| {
            let long = (((to - from) as f64) * speed.abs()).round() as i64;
            let at = self.source(item, from);
            if speed < 0.0 { [at - long, at] } else { [at, at + if speed == 0.0 { 1 } else { long.max(1) }] }
        };
        let mut text = String::new();
        let own = self.name(c);
        let mut names = format!("* FROM CLIP NAME: {own}\r\n");
        match before {
            None => text += &line(FILE, "C", None, of(item.start, end.max(item.start + 1)), [item.start, end]),
            Some((start, over, p)) => {
                // From what was there, or from black.
                let from = neighbor(i.checked_sub(2)).filter(|b| b.end > start && b.under.1);
                match from {
                    Some(b) => {
                        let at = self.source(b, start);
                        text += &line(FILE, "C", None, [at, at], [start, start]);
                        names = format!("* FROM CLIP NAME: {}\r\n* TO CLIP NAME: {own}\r\n", self.name(b.clip));
                    }
                    None => {
                        text += &line(BLACK, "C", None, [0, 0], [start, start]);
                        names = format!("* TO CLIP NAME: {own}\r\n");
                    }
                }
                text += &line(FILE, &way(p), Some(over - start), of(start, end), [start, end]);
            }
        }
        if (speed - 1.0).abs() > 1e-4 {
            let fps = speed * self.rate.fps();
            let at = of(item.start, end.max(item.start + 1))[0];
            text += &format!("M2   {FILE:<8}      {}{:05.1}                {}\r\n", if fps < 0.0 { "-" } else { " " }, fps.abs(), self.code(at));
        }
        text += &names;
        if let Source::File(i) = c.source {
            text += &format!("* SOURCE FILE: {}\r\n", self.d.edit.media[i].path.display());
        }
        let mut out = vec![Event { at: item.start, picture, text }];
        // To nothing: black comes in over it.
        if let Some((start, over, p)) = after.filter(|_| !matches!(things.get(i + 2), Some(Thing::Clip(n)) if n.start < item.end)) {
            let at = self.source(item, start);
            let text = line(FILE, "C", None, [at, at], [start, start]) + &line(BLACK, &way(p), Some(over - start), [0, over - start], [start, over]) + &format!("* FROM CLIP NAME: {own}\r\n");
            out.push(Event { at: start, picture, text });
        }
        out
    }
}
