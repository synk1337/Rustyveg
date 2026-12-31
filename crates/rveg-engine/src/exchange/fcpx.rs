//! The XML of Final Cut Pro (`fcpxml`), which Resolve writes too.
//!
//! Clips follow each other in a storyline, and others are attached to them, on lanes above or below.
//! A clip counts time from its own beginning, `start`: what is inside it or attached to it is placed
//! in that time. Distances are parts of the height of the frame, upward.

use std::collections::{BTreeMap, HashMap};

use rveg_core::{Curve, FLICKS_PER_SECOND, FrameRate, Time};
use rveg_video::blend::BlendMode;

use super::names::{self, Look};
use super::report::count;
use super::xml::{Node, number};
use super::{Basis, Clip, Edit, Keys, LONGEST, Mark, Media, Pace, Passage, Sequence, Source, Title, Track, files, lasting, seconds, speeds};

/// Storylines and clips one inside another, at most.
const DEEPEST: usize = 40;

struct Reader<'a> {
    /// Formats, files, effects and nested timelines, by their identifiers.
    resources: HashMap<&'a str, &'a Node>,
    media_at: HashMap<&'a str, usize>,
    sequence_at: HashMap<&'a str, usize>,
    /// The timelines being read, one inside another.
    reading: Vec<usize>,
    depth: usize,
    links: u64,
    edit: Edit,
}

/// A clip made of what was read, and the lane it is on.
struct Made {
    sound: bool,
    lane: i32,
    clip: Clip,
}

/// What a clip shares with those beside it.
#[derive(Clone, Default)]
struct Edges {
    fade_in: Option<Passage>,
    fade_out: Option<Passage>,
    into: Option<Passage>,
}

/// Where something is on the timeline.
#[derive(Clone)]
struct Spot {
    from: Time,
    to: Time,
    /// Its own time at `from`.
    local: Time,
    lane: i32,
}

impl Spot {
    fn length(&self) -> Time {
        self.to - self.from
    }

    /// When its own time is `t`.
    fn at(&self, t: Time) -> Time {
        self.from + (t - self.local)
    }
}

pub fn read(root: &Node) -> Edit {
    let mut r = Reader { resources: HashMap::new(), media_at: HashMap::new(), sequence_at: HashMap::new(), reading: Vec::new(), depth: 0, links: 0, edit: Edit::default() };
    r.resources = root.child("resources").into_iter().flat_map(|n| &n.children).filter_map(|n| Some((n.attr("id")?, n))).collect();
    let projects: Vec<&Node> = root.everything().filter(|n| n.name == "project").collect();
    for p in &projects {
        if let Some(s) = p.child("sequence") {
            r.sequence(s, p.attr("name").unwrap_or_default());
        }
    }
    // Only pieces: the timelines that are there to be placed in others.
    if projects.is_empty() {
        for n in root.child("resources").into_iter().flat_map(|n| n.all("media")) {
            r.nested(n.attr("id").unwrap_or_default());
        }
    }
    r.edit
}

/// "1001/30000s", "3600s", "2.5s".
fn time(text: &str) -> Option<Time> {
    let text = text.trim().strip_suffix('s')?;
    let out = match text.split_once('/') {
        Some((a, b)) => {
            let (a, b): (i64, i64) = (a.trim().parse().ok()?, b.trim().parse().ok()?);
            (b > 0).then(|| (i128::from(a) * i128::from(FLICKS_PER_SECOND) + i128::from(b) / 2).div_euclid(i128::from(b)))?
        }
        None => i128::from(seconds(number(text)?).0),
    };
    let most = i128::from(LONGEST.0);
    Some(Time(out.clamp(-most, most) as i64))
}

fn time_of(n: &Node, name: &str) -> Option<Time> {
    n.attr(name).and_then(time)
}

/// The numbers of "1 0.5".
fn numbers(text: &str) -> Vec<f64> {
    text.split_whitespace().filter_map(number).collect()
}

fn pair(text: &str) -> Option<(f64, f64)> {
    let n = numbers(text);
    Some((*n.first()?, *n.get(1).or(n.first())?))
}

fn color(text: &str) -> Option<[f32; 4]> {
    let n = numbers(text);
    let part = |i: usize| n.get(i).map(|x| x.clamp(0.0, 1.0) as f32);
    Some([part(0)?, part(1)?, part(2)?, part(3).unwrap_or(1.0)])
}

fn param<'a>(n: &'a Node, name: &str) -> Option<&'a Node> {
    n.all("param").find(|p| p.attr("name").is_some_and(|x| x.eq_ignore_ascii_case(name)))
}

/// The points of the setting `name` of `n`: an attribute, or a setting of its own when it moves.
fn keys<T>(n: &Node, name: &str, at: &dyn Fn(Time) -> Time, value: impl Fn(&str) -> Option<T>) -> Keys<T> {
    let moving = param(n, name).and_then(|p| p.child("keyframeAnimation"));
    let curve = |k: &Node| match k.attr("curve").or(k.attr("interp")) {
        Some("linear") => Curve::Linear,
        Some("ease") | Some("smooth") => Curve::Smooth,
        Some("easeIn") => Curve::Slow,
        Some("easeOut") => Curve::Fast,
        _ => Curve::Linear,
    };
    let points: Keys<T> = moving.into_iter().flat_map(|k| k.all("keyframe")).filter_map(|k| Some((at(time_of(k, "time")?), value(k.attr("value")?)?, curve(k)))).collect();
    if !points.is_empty() {
        return points;
    }
    let fixed = n.attr(name).or_else(|| param(n, name).and_then(|p| p.attr("value")));
    fixed.and_then(value).map(|v| (Time::ZERO, v, Curve::Linear)).into_iter().collect()
}

/// "−6dB", as what the sound is multiplied by.
fn level(text: &str) -> Option<f32> {
    let db = text.trim().trim_end_matches(|c: char| c.is_alphabetic()).trim();
    let db = if text.contains("inf") { -200.0 } else { number(db)? };
    Some(if db <= -96.0 { 0.0 } else { 10f64.powf(db.min(48.0) / 20.0) as f32 })
}

/// The blend modes, by their numbers.
fn blend(mode: &str) -> Option<BlendMode> {
    let code: String = mode.chars().take_while(char::is_ascii_digit).collect();
    Some(match code.parse::<u32>().ok()? {
        0 => BlendMode::SourceAlpha,
        2 => BlendMode::Subtract,
        3 => BlendMode::Darken,
        4 => BlendMode::Multiply,
        5 => BlendMode::ColorBurn,
        6 => BlendMode::LinearBurn,
        8 => BlendMode::Add,
        9 => BlendMode::Lighten,
        10 => BlendMode::Screen,
        11 => BlendMode::ColorDodge,
        12 => BlendMode::Add,
        14 => BlendMode::Overlay,
        15 => BlendMode::SoftLight,
        16 => BlendMode::HardLight,
        17 => BlendMode::VividLight,
        18 => BlendMode::LinearLight,
        19 => BlendMode::PinLight,
        20 => BlendMode::HardMix,
        22 => BlendMode::Difference,
        23 => BlendMode::Exclusion,
        _ => return None,
    })
}

/// Where the media is at each instant of a clip: points of its own time, and of its content's.
type Map = Vec<(Time, Time)>;

fn mapped(map: &Map, t: Time) -> Time {
    if map.len() < 2 {
        return t;
    }
    let i = map.partition_point(|k| k.0 <= t).clamp(1, map.len() - 1);
    let (a, b) = (map[i - 1], map[i]);
    a.1 + (b.1 - a.1).scale((t - a.0).0 as f64 / (b.0 - a.0).0.max(1) as f64)
}

impl<'a> Reader<'a> {
    /// The size and the rate of a format.
    fn format(&self, n: &Node) -> (Option<(u32, u32)>, Option<FrameRate>) {
        let Some(f) = n.attr("format").and_then(|id| self.resources.get(id)) else { return (None, None) };
        let side = |name: &str| f.attr(name).and_then(|x| x.parse::<u32>().ok()).filter(|x| (1..=100_000).contains(x));
        let rate = f.attr("frameDuration").and_then(|d| {
            let (a, b) = d.trim_end_matches('s').split_once('/').unwrap_or((d.trim_end_matches('s'), "1"));
            FrameRate::reduced(b.trim().parse().ok()?, a.trim().parse().ok()?)
        });
        (side("width").zip(side("height")), rate)
    }

    fn open(&mut self, n: &Node, name: &str) -> usize {
        let (size, rate) = self.format(n);
        let sample_rate = n.attr("audioRate").and_then(|r| number(r.trim_end_matches('k'))).map(|k| (k * 1000.0) as u32);
        self.edit.sequences.push(Sequence { name: name.to_owned(), size, rate, sample_rate, inner: !self.reading.is_empty(), ..Sequence::default() });
        self.edit.sequences.len() - 1
    }

    fn sequence(&mut self, n: &'a Node, name: &str) -> usize {
        let at = self.open(n, name);
        self.reading.push(at);
        let made: Vec<Made> = n.all("spine").flat_map(|s| self.spine(s, Time::ZERO, time_of(n, "tcStart").unwrap_or_default(), 0, None)).collect();
        self.reading.pop();
        let s = &mut self.edit.sequences[at];
        (s.video, s.audio) = laid(made);
        s.markers.sort_by_key(|m| m.at);
        at
    }

    /// The timeline that is the resource `id`; `None`: it is inside itself, or missing.
    fn nested(&mut self, id: &'a str) -> Option<usize> {
        if let Some(at) = self.sequence_at.get(id).copied() {
            return (!self.reading.contains(&at)).then_some(at);
        }
        if self.reading.len() >= crate::timelines::DEEPEST {
            return None;
        }
        let n = self.resources.get(id).copied()?;
        let name = n.attr("name").unwrap_or_default();
        let at = self.edit.sequences.len();
        if let Some(s) = n.child("sequence") {
            self.sequence_at.insert(id, at);
            return Some(self.sequence(s, name));
        }
        // Several cameras: a track for each.
        let m = n.child("multicam")?;
        self.sequence_at.insert(id, at);
        self.open(m, name);
        self.reading.push(at);
        for angle in m.all("mc-angle") {
            let made = self.spine(angle, Time::ZERO, time_of(m, "tcStart").unwrap_or_default(), 0, None);
            let (video, audio) = laid(made);
            let named = |tracks: Vec<Track>| Track { name: angle.attr("name").unwrap_or_default().to_owned(), ..tracks.into_iter().next().unwrap_or_default() };
            // Their sounds are heard once a clip asks for them.
            let (picture, sound) = (named(video), Track { muted: true, ..named(audio) });
            let s = &mut self.edit.sequences[at];
            s.video.push(picture);
            s.audio.push(sound);
        }
        self.reading.pop();
        Some(at)
    }

    /// What is on the storyline `n`, which starts at `start`; its clips are placed from `zero` in it.
    fn spine(&mut self, n: &'a Node, start: Time, zero: Time, lane: i32, within: Option<(Time, Time)>) -> Vec<Made> {
        if self.depth >= DEEPEST {
            return Vec::new();
        }
        self.depth += 1;
        let items: Vec<&Node> = n.children.iter().filter(|c| is_item(&c.name)).collect();
        // They follow each other; most say where they are too.
        let first = items.iter().find_map(|c| time_of(c, "offset"));
        let zero = if first.is_some_and(|f| f < zero) { Time::ZERO } else { zero };
        let mut next = start;
        let mut places: Vec<(&Node, Time, Time)> = Vec::new();
        for c in items {
            let at = time_of(c, "offset").map_or(next, |o| start + (o - zero)).max(Time::ZERO);
            let length = self.length(c);
            if c.name != "transition" {
                next = at + length;
            }
            if length > Time::ZERO {
                places.push((c, at, at + length));
            }
        }
        let mut out = Vec::new();
        for (i, &(c, from, to)) in places.iter().enumerate() {
            if c.name == "transition" {
                continue;
            }
            let beside = |k: Option<usize>| k.and_then(|k| places.get(k)).copied();
            let shows = |p: Option<(&Node, Time, Time)>| p.is_some_and(|p| p.0.name != "gap" && p.0.name != "transition");
            let (before, after) = (beside(i.checked_sub(1)).filter(|p| p.0.name == "transition"), beside(Some(i + 1)).filter(|p| p.0.name == "transition"));
            let mut edges = Edges::default();
            let local = time_of(c, "start").unwrap_or_else(|| self.own_start(c));
            let (mut a, mut b) = (from, to);
            if let Some((t, ts, te)) = before {
                a = ts.min(from).max(Time::ZERO);
                let passage = self.passage(t, te - a, true);
                if shows(beside(i.checked_sub(2))) { edges.into = passage } else { edges.fade_in = passage }
            }
            if let Some((t, ts, te)) = after {
                b = te.max(to);
                if !shows(beside(Some(i + 2))) {
                    edges.fade_out = self.passage(t, b - ts.max(a), false);
                }
            }
            if let Some((least, most)) = within {
                (a, b) = (a.max(least), b.min(most));
            }
            if b > a {
                let spot = Spot { from: a, to: b, local: local + (a - from), lane };
                out.extend(self.item(c, &spot, &edges, within));
            }
        }
        self.depth -= 1;
        out
    }

    /// How long an item lasts; without a word on it, as long as what it shows.
    fn length(&self, n: &Node) -> Time {
        let asked = time_of(n, "duration");
        asked.or_else(|| self.resources.get(n.attr("ref")?).and_then(|r| time_of(r, "duration").or_else(|| time_of(r.child("sequence")?, "duration")))).or_else(|| Some(self.length(n.children.iter().find(|c| is_item(&c.name))?))).unwrap_or_default()
    }

    /// The time a clip starts at when it does not say: that of its file, often a timecode.
    fn own_start(&self, n: &Node) -> Time {
        n.attr("ref").and_then(|id| self.resources.get(id)).filter(|r| r.name == "asset").and_then(|r| time_of(r, "start")).unwrap_or_default()
    }

    fn passage(&mut self, t: &Node, length: Time, fade_in: bool) -> Option<Passage> {
        let name = t.attr("name").or_else(|| t.child("filter-video").and_then(|f| f.attr("name"))).unwrap_or_default();
        let through = t.child("filter-video").and_then(|f| param(f, "Color")).and_then(|p| p.attr("value")).and_then(color);
        let look = match names::transition(name, through) {
            Look::Known(p) => Some(p),
            Look::Dissolve => None,
            Look::Foreign => {
                if fade_in {
                    count(&mut self.edit.report.transitions, name);
                }
                None
            }
        };
        (length > Time::ZERO).then_some(Passage { length, look, curve: Curve::Linear })
    }

    /// Something of a storyline or attached to it, with what is attached to it in turn.
    fn item(&mut self, n: &'a Node, spot: &Spot, edges: &Edges, within: Option<(Time, Time)>) -> Vec<Made> {
        // A gap is empty: what is in it is attached to it.
        let mut made = if n.name == "gap" { Vec::new() } else { self.content(n, spot, &Vec::new()) };
        self.links += 1;
        for m in &mut made {
            m.clip.link = Some(self.links);
            let plain = |p: &Option<Passage>, fade_in: bool| p.clone().map(|p| if m.sound { Passage { look: None, curve: if fade_in { Curve::Fast } else { Curve::Slow }, ..p } } else { p });
            // What is inside a clip and does not reach its edge has nothing to do with it.
            if m.clip.start == spot.from {
                (m.clip.into, m.clip.fade_in) = (plain(&edges.into, true), plain(&edges.fade_in, true).or(m.clip.fade_in.take()));
            }
            if m.clip.end() == spot.to {
                m.clip.fade_out = plain(&edges.fade_out, false).or(m.clip.fade_out.take());
            }
        }
        for k in n.children.iter().filter(|c| c.name == "marker" || c.name == "chapter-marker") {
            let at = spot.at(time_of(k, "start").unwrap_or_default());
            if let Some(s) = self.reading.last().filter(|_| at >= spot.from && at < spot.to) {
                let s = &mut self.edit.sequences[*s];
                s.markers.push(Mark { lasts: lasting(time_of(k, "duration"), s.rate), ..Mark::new(at, k.attr("value").unwrap_or_default()) });
            }
        }
        for c in n.children.iter().filter(|c| is_item(&c.name) && lane(c) != 0) {
            let mut with = self.attached(c, spot, within);
            // Its own sound, moved apart from its picture.
            let own = !made.is_empty() && made.iter().all(|m| !m.sound) && with.iter().all(|w| w.sound && w.clip.source == made[0].clip.source);
            if own {
                with.iter_mut().for_each(|w| w.clip.link = made[0].clip.link);
            }
            made.extend(with);
        }
        made
    }

    /// `n`, attached to what is at `spot`.
    fn attached(&mut self, n: &'a Node, spot: &Spot, within: Option<(Time, Time)>) -> Vec<Made> {
        let from = spot.at(time_of(n, "offset").unwrap_or(spot.local));
        let lane = spot.lane + lane(n);
        if n.name == "spine" {
            return self.spine(n, from, Time::ZERO, lane, within);
        }
        let mut place = Spot { from, to: from + self.length(n), local: time_of(n, "start").unwrap_or_else(|| self.own_start(n)), lane };
        let (least, most) = within.unwrap_or((Time::ZERO, LONGEST));
        if place.from < least {
            place = Spot { from: least, local: place.local + (least - place.from), ..place };
        }
        place.to = place.to.min(most);
        if place.to > place.from { self.item(n, &place, &Edges::default(), within) } else { Vec::new() }
    }

    /// What `n` itself shows and plays at `spot`; `map`: the speed of the clip it is inside.
    fn content(&mut self, n: &'a Node, spot: &Spot, map: &Map) -> Vec<Made> {
        if self.depth >= DEEPEST {
            return Vec::new();
        }
        self.depth += 1;
        let own: Map = n.child("timeMap").into_iter().flat_map(|m| m.all("timept")).filter_map(|p| Some((time_of(p, "time")?, time_of(p, "value")?))).collect();
        let map = if own.len() > 1 { &own } else { map };
        let name = n.attr("name").unwrap_or_default();
        let enabled = |what: &str| n.attr("srcEnable").is_none_or(|s| s == "all" || s == what);
        let mut made = Vec::new();
        let mut add = |sound: bool, clip: Clip| made.push(Made { sound, lane: spot.lane, clip });
        match n.name.as_str() {
            "asset-clip" | "video" | "audio" => {
                let id = n.attr("ref").unwrap_or_default();
                let resource = self.resources.get(id).copied();
                match resource {
                    Some(asset) if asset.name == "asset" => {
                        let media = self.asset(id, asset);
                        // One that only says it has sound has no picture.
                        let heard = asset.attr("hasAudio").is_some_and(|h| h == "1");
                        let has = |what: &str| asset.attr(what).map_or(!heard, |h| h != "0");
                        let begin = time_of(asset, "start").unwrap_or_default();
                        if n.name != "audio" && enabled("video") && has("hasVideo") {
                            add(false, paced(Clip::new(name, Source::File(media), spot.from, spot.length()), spot.local, begin, map));
                        }
                        if n.name != "video" && enabled("audio") && has("hasAudio") && asset.attr("hasAudio").is_some_and(|h| h == "1") {
                            // Its sound may start before its picture, and end after.
                            let (from, local) = time_of(n, "audioStart").map_or((spot.from, spot.local), |t| (spot.at(t), t));
                            let length = time_of(n, "audioDuration").unwrap_or(spot.length());
                            let mut clip = paced(Clip::new(name, Source::File(media), from.max(Time::ZERO), length), local + (from.max(Time::ZERO) - from), begin, map);
                            let channels: Vec<usize> = n.attr("srcCh").unwrap_or_default().split(',').filter_map(|c| c.trim().parse::<usize>().ok()).filter(|c| (1..=256).contains(c)).collect();
                            clip.channels = channels.first().map(|c| (c - 1, channels.len()));
                            add(true, clip);
                        }
                    }
                    // Drawn by the program.
                    _ => {
                        let kind = resource.and_then(|r| r.attr("name")).unwrap_or(name);
                        let filled = param(n, "Color").and_then(|p| p.attr("value")).and_then(color);
                        let solid = ["solid", "custom", "color", "matte"].iter().any(|w| kind.to_lowercase().contains(w));
                        let source = match filled.or_else(|| (kind.to_lowercase().contains("black") || kind.to_lowercase() == "slug").then_some([0.0, 0.0, 0.0, 1.0])) {
                            Some(c) if solid || c[..3] == [0.0; 3] => Source::Color(c),
                            _ if kind.to_lowercase().contains("adjustment") => Source::Adjustment,
                            _ => {
                                count(&mut self.edit.report.generators, if name.is_empty() { kind } else { name });
                                Source::Unknown(name.to_owned())
                            }
                        };
                        if n.name != "audio" {
                            add(false, Clip::new(name, source, spot.from, spot.length()));
                        }
                    }
                }
            }
            "ref-clip" | "mc-clip" => {
                let id = n.attr("ref").unwrap_or_default();
                match self.nested(id) {
                    Some(s) => {
                        let inside = self.resources.get(id).and_then(|r| r.child("sequence").or_else(|| r.child("multicam")));
                        let begin = inside.and_then(|i| time_of(i, "tcStart")).unwrap_or_default();
                        let angles: Vec<&str> = inside.into_iter().flat_map(|i| i.all("mc-angle")).filter_map(|a| a.attr("angleID")).collect();
                        let chosen = |what: &str| n.all("mc-source").find(|m| m.attr("srcEnable").is_none_or(|e| e == "all" || e == what)).and_then(|m| angles.iter().position(|a| Some(*a) == m.attr("angleID")));
                        let clip = |camera: Option<usize>| Clip { camera, ..paced(Clip::new(name, Source::Sequence(s), spot.from, spot.length()), spot.local, begin, map) };
                        if enabled("video") {
                            add(false, clip(chosen("video").or((!angles.is_empty()).then_some(0))));
                        }
                        if enabled("audio") {
                            add(true, clip(None));
                            if let Some(t) = chosen("audio").or((!angles.is_empty()).then_some(0)).and_then(|a| self.edit.sequences[s].audio.get_mut(a)) {
                                t.muted = false;
                            }
                        }
                    }
                    None => {
                        count(&mut self.edit.report.generators, name);
                        add(false, Clip::new(name, Source::Unknown(name.to_owned()), spot.from, spot.length()));
                    }
                }
            }
            "title" => {
                let titles: Vec<Title> = title(n, self.reading.last().and_then(|s| self.edit.sequences[*s].size)).into_iter().collect();
                *if titles.is_empty() { &mut self.edit.report.wordless } else { &mut self.edit.report.titles } += 1;
                add(false, Clip::new(name, Source::Titles(titles), spot.from, spot.length()));
            }
            "audition" => {
                if let Some(chosen) = n.children.iter().find(|c| is_item(&c.name)) {
                    let local = time_of(chosen, "start").unwrap_or_else(|| self.own_start(chosen)) + (spot.local - time_of(n, "start").unwrap_or(spot.local));
                    made = self.content(chosen, &Spot { local, ..spot.clone() }, map);
                }
            }
            "clip" | "sync-clip" | "gap" | "spine" => {
                // Inside a clip, a gap holds its sounds.
                let inside = |c: &&Node| is_item(&c.name) && c.name != "transition" && (lane(c) == 0 || n.name == "gap");
                for c in n.children.iter().filter(inside) {
                    let offset = time_of(c, "offset").unwrap_or_default();
                    let begin = time_of(c, "start").unwrap_or_else(|| self.own_start(c));
                    if c.name == "spine" {
                        made.extend(self.spine(c, spot.at(offset), Time::ZERO, spot.lane, Some((spot.from, spot.to))));
                        continue;
                    }
                    if map.len() > 1 {
                        // Slowed down as a whole: the times of what is inside are those of the content.
                        let map: Map = map.iter().map(|(t, v)| (*t, *v - offset + begin)).collect();
                        made.extend(self.inner(c, spot, &map));
                        continue;
                    }
                    let (from, to) = (spot.at(offset).max(spot.from), (spot.at(offset) + self.length(c)).min(spot.to));
                    if to > from {
                        let place = Spot { from, to, local: begin + (from - spot.at(offset)), lane: spot.lane };
                        made.extend(self.inner(c, &place, map));
                    }
                }
            }
            _ => {}
        }
        self.depth -= 1;
        self.dressed(n, spot, &mut made);
        made
    }

    /// Something inside a clip, with the sounds that go with it.
    fn inner(&mut self, n: &'a Node, spot: &Spot, map: &Map) -> Vec<Made> {
        let mut made = self.content(n, spot, map);
        if n.name == "gap" {
            return made;
        }
        for c in n.children.iter().filter(|c| is_item(&c.name) && lane(c) != 0) {
            let place = Spot { local: time_of(c, "start").unwrap_or_else(|| self.own_start(c)) + (spot.local - time_of(c, "offset").unwrap_or_default()), ..spot.clone() };
            // Its sound is with it, not on a lane of the timeline.
            made.extend(self.inner(c, &place, map));
        }
        made
    }

    /// The settings of `n` on what it is made of.
    fn dressed(&mut self, n: &Node, spot: &Spot, made: &mut [Made]) {
        let sizes = self.reading.last().and_then(|s| self.edit.sequences[*s].size).unwrap_or((1920, 1080));
        let high = f64::from(sizes.1) / 100.0;
        for f in n.children.iter().filter(|c| (c.name == "filter-video" || c.name == "filter-audio") && c.attr("enabled") != Some("0")) {
            let name = f.attr("name").or_else(|| f.attr("ref").and_then(|r| self.resources.get(r)).and_then(|r| r.attr("name"))).unwrap_or_default();
            match names::effect(name).filter(|_| f.name == "filter-video") {
                Some(fx) => made.iter_mut().filter(|m| !m.sound).for_each(|m| m.clip.fx.push(fx.clone())),
                None => count(&mut self.edit.report.effects, name),
            }
        }
        for m in made.iter_mut() {
            m.clip.off |= n.attr("enabled") == Some("0");
            let begin = spot.local + (m.clip.start - spot.from);
            let at = |t: Time| t - begin;
            if m.sound {
                if let Some(v) = n.child("adjust-volume") {
                    let own = keys(v, "amount", &at, level);
                    if !own.is_empty() {
                        m.clip.gain = own;
                    }
                    let fade = |name: &str| param(v, "amount").and_then(|p| p.child(name)).and_then(|f| time_of(f, "duration"));
                    let passage = |length: Time, curve: Curve| Passage { length: length.min(m.clip.length), look: None, curve };
                    m.clip.fade_in = fade("fadeIn").map(|l| passage(l, Curve::Fast)).or(m.clip.fade_in.take());
                    m.clip.fade_out = fade("fadeOut").map(|l| passage(l, Curve::Slow)).or(m.clip.fade_out.take());
                }
                if let Some(p) = n.child("adjust-panner").and_then(|p| p.attr("amount")).and_then(number) {
                    m.clip.pan = (p / 100.0).clamp(-1.0, 1.0) as f32;
                }
                continue;
            }
            let c = &mut m.clip;
            match n.child("adjust-conform").and_then(|a| a.attr("type")) {
                Some("fill") => c.framing.basis = Basis::Fill,
                Some("none") => c.framing.basis = Basis::Native,
                _ => {}
            }
            if let Some(t) = n.child("adjust-transform").filter(|a| a.attr("enabled") != Some("0")) {
                let place = |v: &str| pair(v).map(|(x, y)| (x * high, -y * high));
                let f = &mut c.framing;
                f.scale = keys(t, "scale", &at, pair);
                f.place = keys(t, "position", &at, place);
                f.anchor = keys(t, "anchor", &at, place);
                f.turn = keys(t, "rotation", &at, |v| number(v).map(|a| -a));
            }
            if let Some(b) = n.child("adjust-blend") {
                c.opacity = keys(b, "amount", &at, |v| number(v).map(|x| x.clamp(0.0, 1.0) as f32));
                let fade = |name: &str| {
                    let f = param(b, "amount")?.child(name)?;
                    let curve = match f.attr("type") {
                        Some("linear") => Curve::Linear,
                        Some("easeIn") => Curve::Slow,
                        Some("easeOut") => Curve::Fast,
                        _ => Curve::Smooth,
                    };
                    Some(Passage { length: time_of(f, "duration")?.min(c.length), look: None, curve })
                };
                let (fade_in, fade_out) = (fade("fadeIn"), fade("fadeOut"));
                (c.fade_in, c.fade_out) = (fade_in.or(c.fade_in.take()), fade_out.or(c.fade_out.take()));
                if let Some(mode) = b.attr("mode") {
                    match blend(mode).or_else(|| names::blend(mode)) {
                        Some(b) => c.blend = b,
                        None => count(&mut self.edit.report.effects, mode),
                    }
                }
            }
            if let Some(a) = n.child("adjust-crop").filter(|a| a.attr("enabled") != Some("0")) {
                let size = match c.source {
                    Source::File(i) => self.edit.media[i].size,
                    Source::Sequence(i) => self.edit.sequences[i].size,
                    _ => None,
                };
                let (w, h) = size.unwrap_or(sizes);
                // Its sides are parts of the height, all four.
                let across = f64::from(h) / f64::from(w);
                let rect = |r: &Node| [("left", across), ("top", 1.0), ("right", across), ("bottom", 1.0)].map(|(side, k)| r.attr(side).and_then(number).unwrap_or(0.0) * k / 100.0);
                let part = |r: &Node| {
                    let [l, t, r, b] = rect(r);
                    [l, t, 1.0 - r, 1.0 - b]
                };
                match a.attr("mode") {
                    Some("crop") => c.framing.part = a.child("crop-rect").map(|r| (Time::ZERO, part(r), Curve::Linear)).into_iter().collect(),
                    Some("pan") => {
                        let ends = [Time::ZERO, c.length];
                        c.framing.part = a.all("pan-rect").zip(ends).map(|(r, t)| (t, part(r), Curve::Smooth)).collect();
                    }
                    _ => {
                        if let Some(r) = a.child("trim-rect") {
                            for (side, v) in rect(r).into_iter().enumerate().filter(|(_, v)| *v > 0.0) {
                                c.crop[side] = vec![(Time::ZERO, (100.0 * v) as f32, Curve::Linear)];
                            }
                        }
                    }
                }
            }
        }
    }

    fn asset(&mut self, id: &'a str, asset: &Node) -> usize {
        if let Some(at) = self.media_at.get(id) {
            return *at;
        }
        let kept = || asset.all("media-rep").find(|m| m.attr("kind").is_none_or(|k| k == "original-media")).or_else(|| asset.child("media-rep"));
        let path = asset.attr("src").or_else(|| kept().and_then(|m| m.attr("src"))).map(files::of_url).unwrap_or_default();
        let (size, rate) = self.format(asset);
        let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).or_else(|| asset.attr("name").map(str::to_owned)).unwrap_or_default();
        self.edit.media.push(Media { name, path, size, rate, length: time_of(asset, "duration").filter(|d| *d > Time::ZERO), by_timecode: None });
        let at = self.edit.media.len() - 1;
        self.media_at.insert(id, at);
        at
    }
}

fn is_item(name: &str) -> bool {
    matches!(name, "asset-clip" | "clip" | "video" | "audio" | "ref-clip" | "mc-clip" | "sync-clip" | "title" | "audition" | "gap" | "spine" | "transition")
}

fn lane(n: &Node) -> i32 {
    n.attr("lane").and_then(|l| l.trim().parse::<i32>().ok()).unwrap_or(0).clamp(-1000, 1000)
}

/// `clip`, whose own time is `local` when it starts, on a content whose time starts at `begin`.
fn paced(mut clip: Clip, local: Time, begin: Time, map: &Map) -> Clip {
    if map.len() < 2 {
        // The handles of a transition may not be there: it then starts later in it.
        clip.take = (local - begin).max(Time::ZERO);
        return clip;
    }
    let mut times = vec![local];
    times.extend(map.iter().map(|k| k.0).filter(|t| *t > local && *t < local + clip.length));
    times.push(local + clip.length);
    let there: Vec<(Time, f64)> = times.iter().map(|t| (*t - local, (mapped(map, *t) - begin).seconds())).collect();
    clip.take = (mapped(map, local) - begin).max(Time::ZERO);
    let speeds = speeds(&there);
    clip.pace = Pace::of(speeds);
    clip
}

/// The words of a title, and what is known of their look.
fn title(n: &Node, size: Option<(u32, u32)>) -> Option<Title> {
    let words: String = n.all("text").map(|t| t.children.iter().map(|s| s.text.as_str()).chain([t.text.trim()]).collect::<String>()).filter(|t| !t.trim().is_empty()).collect::<Vec<_>>().join("\n");
    if words.trim().is_empty() {
        return None;
    }
    let style = n.child("text-style-def").and_then(|d| d.child("text-style"));
    let get = |name: &str| style.and_then(|s| s.attr(name));
    let place = param(n, "Position").and_then(|p| p.attr("value")).and_then(pair).unwrap_or((0.0, 0.0));
    let (w, h) = size.map_or((1920.0, 1080.0), |(w, h)| (f64::from(w), f64::from(h)));
    let heavy = get("fontFace").is_some_and(|f| f.contains("Bold") || f.contains("Black") || f.contains("Heavy"));
    Some(Title {
        text: words.trim_matches('\n').to_owned(),
        font: get("font").map(str::to_owned),
        size: get("fontSize").and_then(number).map_or(0.08, |s| (s / 1080.0) as f32),
        weight: if get("bold") == Some("1") || heavy { 700 } else { 400 },
        italic: get("italic") == Some("1") || get("fontFace").is_some_and(|f| f.contains("Italic")),
        align: match get("alignment") {
            Some("left") => 0,
            Some("right") => 2,
            _ => 1,
        },
        color: get("fontColor").and_then(color).unwrap_or([1.0; 4]),
        place: ((100.0 * place.0 / w) as f32, (-100.0 * place.1 / h) as f32),
        by_line: false,
        ..Title::default()
    })
}

/// The clips on tracks: the pictures by lane, the highest first; the sounds under their pictures,
/// each on the first track of its lane where there is room.
fn laid(made: Vec<Made>) -> (Vec<Track>, Vec<Track>) {
    let mut video: BTreeMap<i32, Vec<Track>> = BTreeMap::new();
    let mut audio: BTreeMap<(i32, bool), Vec<Track>> = BTreeMap::new();
    for m in made {
        let tracks = if m.sound { audio.entry((m.lane.abs(), m.lane > 0)).or_default() } else { video.entry(-m.lane).or_default() };
        let free = |t: &Track| t.clips.iter().all(|c| c.end() <= m.clip.start || c.start >= m.clip.end() || m.clip.into.is_some() && c.start < m.clip.start && c.end() < m.clip.end());
        match tracks.iter_mut().find(|t| free(t)) {
            Some(t) => t.clips.push(m.clip),
            None => tracks.push(Track { clips: vec![m.clip], ..Track::default() }),
        }
    }
    let sorted = |mut t: Track| {
        t.clips.sort_by_key(|c| c.start);
        t
    };
    // Of two pictures on a lane, the second is over the first.
    (video.into_values().flat_map(|l| l.into_iter().rev()).map(sorted).collect(), audio.into_values().flatten().map(sorted).collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::exchange::xml;

    fn edit(body: &str) -> Edit {
        let resources = r#"<resources>
            <format id="f" width="1920" height="1080" frameDuration="1001/30000s"/>
            <asset id="a" name="A" start="3600s" duration="20s" hasVideo="1" hasAudio="1" format="f"><media-rep kind="original-media" src="file:///D:/My%20clips/A.mp4"/></asset>
            <asset id="b" name="B" src="file:///D:/B.mp4" start="0s" duration="20s" hasVideo="1" format="f"/>
            <effect id="e" name="Cross Dissolve"/>
            <media id="m" name="Cameras"><multicam format="f" tcStart="0s">
                <mc-angle name="Left" angleID="L"><asset-clip ref="a" offset="0s" start="3600s" duration="20s"/></mc-angle>
                <mc-angle name="Right" angleID="R"><gap offset="0s" duration="1s"/><asset-clip ref="b" offset="1s" duration="19s"/></mc-angle>
            </multicam></media>
            <media id="n" name="Nested"><sequence format="f" duration="5s"><spine><asset-clip ref="b" offset="0s" duration="5s"/></spine></sequence></media>
        </resources>"#;
        let text = format!("<fcpxml version=\"1.10\">{resources}<library><event><project name=\"Mine\"><sequence format=\"f\" tcStart=\"3600s\" audioRate=\"48k\"><spine>{body}</spine></sequence></project></event></library></fcpxml>");
        read(&xml::parse(&text).unwrap())
    }

    fn s(x: f64) -> Time {
        Time::from_seconds(x)
    }

    #[test]
    fn a_storyline_with_what_is_attached_to_it() {
        let e = edit(
            r#"<asset-clip name="One" ref="a" offset="3600s" start="3602s" duration="5s">
                <marker start="3603s" value="Here"/>
                <asset-clip name="Over" ref="b" lane="1" offset="3604s" start="1s" duration="2s"><adjust-transform position="10 20" scale="0.5 0.5" rotation="30"/><adjust-blend amount="0.5" mode="10"/></asset-clip>
            </asset-clip>
            <transition name="Cross Dissolve" offset="3604.5s" duration="1s"><filter-video ref="e" name="Cross Dissolve"/></transition>
            <asset-clip name="Two" ref="b" offset="3605s" start="4s" duration="5s"/>
            <gap offset="3610s" start="3600s" duration="2s"><asset-clip name="Music" ref="a" lane="-1" offset="3600.5s" start="3600s" duration="4s" srcEnable="audio"><adjust-volume amount="-6dB"><param name="amount"><fadeIn type="easeIn" duration="1s"/></param></adjust-volume></asset-clip></gap>"#,
        );
        let q = &e.sequences[0];
        assert_eq!((q.name.as_str(), q.size, q.rate, q.sample_rate), ("Mine", Some((1920, 1080)), Some(FrameRate::FPS_29_97), Some(48_000)));
        assert_eq!(q.markers, [Mark::new(s(1.0), "Here")]);
        assert_eq!(q.video.len(), 2);
        let over = &q.video[0].clips[0];
        assert_eq!((over.name.as_str(), over.start, over.length, over.take), ("Over", s(2.0), s(2.0), s(1.0)));
        assert_eq!((over.opacity[0].1, over.blend, over.framing.turn[0].1, over.framing.scale[0].1), (0.5, BlendMode::Screen, -30.0, (0.5, 0.5)));
        let (x, y) = over.framing.place[0].1;
        assert!((x - 108.0).abs() < 1e-9 && (y + 216.0).abs() < 1e-9);
        // Both go on under the transition.
        let [one, two] = &q.video[1].clips[..] else { panic!() };
        assert_eq!((one.start, one.end(), one.take), (s(0.0), s(5.5), s(2.0)));
        assert_eq!((two.start, two.end(), two.take), (s(4.5), s(10.0), s(3.5)));
        assert_eq!(two.into, Some(Passage { length: s(1.0), look: None, curve: Curve::Linear }));
        assert_eq!(e.media[0].path, std::path::Path::new("D:/My clips/A.mp4"));
        // The sound of One, with it; the music, under the gap.
        let sounds: Vec<&Clip> = q.audio.iter().flat_map(|t| &t.clips).collect();
        assert_eq!((sounds[0].link, sounds.len()), (one.link, 2));
        assert_eq!((sounds[1].start, sounds[1].fade_in.as_ref().map(|f| f.length)), (s(10.5), Some(s(1.0))));
        assert!((sounds[1].gain[0].1 - 0.501).abs() < 0.001);
        assert!(e.report.is_empty());
    }

    #[test]
    fn a_change_of_speed_moves_the_place_in_the_media() {
        let e = edit(
            r#"<asset-clip name="Fast" ref="a" offset="3600s" start="0s" duration="4s"><timeMap><timept time="0s" value="3600s" interp="linear"/><timept time="10s" value="3620s" interp="linear"/></timeMap></asset-clip>
            <asset-clip name="Back" ref="b" offset="3604s" start="0s" duration="5s"><timeMap><timept time="0s" value="10s" interp="linear"/><timept time="10s" value="0s" interp="linear"/></timeMap></asset-clip>
            <clip name="Inside" offset="3609s" start="1s" duration="2s"><video ref="b" offset="0s" duration="10s"/></clip>"#,
        );
        let [fast, back, inside] = &e.sequences[0].video[0].clips[..] else { panic!() };
        assert_eq!((fast.take, &fast.pace), (Time::ZERO, &Pace::Steady(2.0)));
        assert_eq!((back.take, &back.pace), (s(10.0), &Pace::Steady(-1.0)));
        assert_eq!((inside.start, inside.length, inside.take), (s(9.0), s(2.0), s(1.0)));
    }

    #[test]
    fn cameras_and_nested_timelines_are_sequences() {
        let e = edit(
            r#"<mc-clip name="Cut 1" ref="m" offset="3600s" start="2s" duration="3s"><mc-source angleID="R" srcEnable="video"/><mc-source angleID="L" srcEnable="audio"/></mc-clip>
            <mc-clip name="Cut 2" ref="m" offset="3603s" start="5s" duration="3s"><mc-source angleID="L" srcEnable="all"/></mc-clip>
            <ref-clip name="Inside" ref="n" offset="3606s" duration="2s" enabled="0"/>
            <title name="Words" offset="3608s" duration="2s"><param name="Position" value="0 -270"/><text><text-style ref="t">Hello</text-style></text><text-style-def id="t"><text-style font="Arial" fontSize="108" fontFace="Bold" fontColor="1 0 0 1" alignment="left"/></text-style-def></title>"#,
        );
        assert_eq!(e.sequences.iter().map(|q| (q.name.as_str(), q.inner, q.video.len())).collect::<Vec<_>>(), [("Mine", false, 1), ("Cameras", true, 2), ("Nested", true, 1)]);
        let v = &e.sequences[0].video[0].clips;
        assert_eq!(v.iter().map(|c| (c.camera, c.take, c.off)).collect::<Vec<_>>(), [(Some(1), s(2.0), false), (Some(0), s(5.0), false), (None, s(0.0), true), (None, s(0.0), false)]);
        // Only the microphone that was chosen is heard.
        assert_eq!(e.sequences[1].audio.iter().map(|t| t.muted).collect::<Vec<_>>(), [false, true]);
        let Source::Titles(t) = &v[3].source else { panic!() };
        assert_eq!((t[0].text.as_str(), t[0].weight, t[0].align, t[0].color, t[0].place), ("Hello", 700, 0, [1.0, 0.0, 0.0, 1.0], (0.0, 25.0)));
        assert!((t[0].size - 0.1).abs() < 1e-6);
    }

    #[test]
    fn a_timeline_inside_itself_and_absurd_numbers_end() {
        let loops = r#"<fcpxml version="1.9"><resources><format id="f" width="0" height="7" frameDuration="0/0s"/><media id="n" name="N"><sequence format="f"><spine><ref-clip ref="n" duration="5s"/><asset-clip ref="none" duration="99999999999999999999s" offset="-5/0s"/></spine></sequence></media></resources><project name="P"><sequence format="f"><spine><ref-clip ref="n" duration="1/3s"/></spine></sequence></project></fcpxml>"#;
        let e = read(&xml::parse(loops).unwrap());
        assert_eq!((e.sequences.len(), e.sequences[0].size, e.sequences[0].rate), (2, None, None));
        let deep = format!("<fcpxml><project><sequence><spine>{}{}</spine></sequence></project></fcpxml>", "<clip duration=\"1s\">".repeat(200), "</clip>".repeat(200));
        assert_eq!(read(&xml::parse(&deep).unwrap()).sequences.len(), 1);
    }
}
