//! The XML of Final Cut Pro 7 (`xmeml`), which Premiere, Resolve and Vegas write.
//!
//! Times are counted in frames: those of the timeline at the rate of the sequence, those of the
//! media at the rate of the clip. The place of a picture is given from the center of the frame, as a
//! part of the size of its source; a stereo sound is two clips, one on each of two tracks.

use std::collections::HashMap;

use rveg_core::{Curve, FrameRate, ParamValue, PluginRef, Time};

use super::names::{self, Look};
use super::report::count;
use super::xml::{Node, number};
use super::{Basis, Clip, Edit, Framing, Keys, Mark, Media, Pace, Passage, Sequence, Source, Title, Track, Unit, files, frames, seconds, speeds};

/// Ticks of Premiere in a second.
const TICKS: f64 = 254_016_000_000.0;

struct Reader<'a> {
    /// The files, the sequences and the links of the clips, by their identifiers: each is described
    /// once, and only named afterwards.
    files: HashMap<&'a str, &'a Node>,
    sequences: HashMap<&'a str, &'a Node>,
    links: HashMap<&'a str, u64>,
    media_at: HashMap<String, usize>,
    sequence_at: HashMap<&'a str, usize>,
    /// The sequences being read, one inside another.
    reading: Vec<usize>,
    /// It comes from Resolve, which counts the scale from the picture fitted in the frame.
    resolve: bool,
    edit: Edit,
}

/// The edit of the document `root`.
pub fn read(root: &Node) -> Edit {
    let mut r = Reader { files: HashMap::new(), sequences: HashMap::new(), links: HashMap::new(), media_at: HashMap::new(), sequence_at: HashMap::new(), reading: Vec::new(), resolve: false, edit: Edit::default() };
    let mut next = 0;
    for n in root.everything() {
        let id = n.attr("id");
        match (n.name.as_str(), id) {
            ("file", Some(id)) if !n.children.is_empty() => {
                r.files.entry(id).or_insert(n);
            }
            ("sequence", Some(id)) if n.child("media").is_some() => {
                r.sequences.entry(id).or_insert(n);
            }
            ("clipitem", _) => {
                let with: Vec<&str> = n.all("link").filter_map(|l| l.text_at("linkclipref")).collect();
                if with.len() > 1 {
                    let link = with.iter().find_map(|w| r.links.get(w).copied()).unwrap_or_else(|| {
                        next += 1;
                        next
                    });
                    r.links.extend(with.iter().map(|w| (*w, link)));
                }
            }
            _ => {}
        }
        r.resolve |= n.name == "sequence" && n.text_at("name").is_some_and(|name| name.ends_with("(Resolve)"));
    }
    let mut outer = Vec::new();
    outermost(root, &mut outer);
    if outer.is_empty() {
        outer = root.everything().filter(|n| n.name == "sequence" && n.child("media").is_some()).collect();
    }
    let first = outer.into_iter().filter_map(|n| r.sequence(n)).collect::<Vec<_>>();
    r.edit.main = first.iter().copied().find(|s| !r.edit.sequences[*s].inner).or(first.first().copied()).unwrap_or(0);
    r.edit
}

/// The sequences that are in the project or its bins, not only in another one.
fn outermost<'a>(n: &'a Node, out: &mut Vec<&'a Node>) {
    for c in &n.children {
        match c.name.as_str() {
            "sequence" if c.child("media").is_some() => out.push(c),
            "project" | "bin" | "children" => outermost(c, out),
            _ => {}
        }
    }
}

fn is(n: &Node, path: &str, word: &str) -> bool {
    n.text_at(path).is_some_and(|t| t.eq_ignore_ascii_case(word))
}

/// The frames per second of a `<rate>`: 30 "ntsc" is 29.97.
fn rate(n: &Node) -> Option<FrameRate> {
    let r = n.child("rate").or_else(|| n.at("samplecharacteristics/rate"))?;
    let base = r.number_at("timebase").filter(|b| (1.0..=1000.0).contains(b))?.round() as u64;
    if is(r, "ntsc", "TRUE") { FrameRate::reduced(base * 1000, 1001) } else { FrameRate::reduced(base, 1) }
}

fn size(n: Option<&Node>) -> Option<(u32, u32)> {
    let n = n?;
    let at = |name: &str| n.number_at(name).filter(|x| (1.0..=100_000.0).contains(x)).map(|x| x as u32);
    Some((at("width")?, at("height")?))
}

/// Something on a track, with its times in frames of the sequence.
struct Piece<'a> {
    node: &'a Node,
    start: f64,
    end: f64,
    /// How much of it lies under transitions its file only tells the place of.
    hidden: f64,
}

/// How a clip goes through its media.
#[derive(Default)]
struct Remap {
    /// 1: its own speed.
    speed: f64,
    varies: bool,
    /// Which frame of the media is shown at each frame of the clip.
    graph: Vec<(f64, f64)>,
}

impl Remap {
    fn read(n: &Node) -> Option<Remap> {
        let effect = effects(n).find(|e| is(e, "effectid", "timeremap"))?;
        let value = |id: &str| setting(effect, id).and_then(|p| p.number_at("value"));
        let speed = value("speed").unwrap_or(100.0);
        let backward = setting(effect, "reverse").is_some_and(|p| is(p, "value", "TRUE"));
        let mut graph: Vec<(f64, f64)> = setting(effect, "graphdict").into_iter().flat_map(|p| p.all("keyframe")).filter_map(|k| Some((k.number_at("when")?, k.number_at("value")?))).collect();
        graph.sort_by(|a, b| a.0.total_cmp(&b.0));
        graph.dedup_by(|b, a| b.0 <= a.0);
        // A hundredth of the speed makes little sense: some programs write 0.25 for 25 %. What it plays
        // says it for sure.
        let played = graph.first().zip(graph.last()).filter(|(a, b)| b.0 > a.0).map(|(a, b)| ((b.1 - a.1) / (b.0 - a.0)).abs());
        let percent = match played {
            Some(played) if played > 0.0 => (speed.abs() / 100.0 - played).abs() < (speed.abs() - played).abs(),
            _ => speed.abs() > 2.0,
        };
        let speed = if percent { speed / 100.0 } else { speed };
        Some(Remap { speed: if backward { -speed.abs() } else { speed }, varies: value("variablespeed").is_some_and(|v| v != 0.0) && graph.len() > 1, graph })
    }

    /// The frame of the media shown at frame `when` of the clip.
    fn frame_at(&self, when: f64) -> Option<f64> {
        let i = self.graph.partition_point(|k| k.0 <= when).clamp(1, self.graph.len().max(2) - 1);
        let (a, b) = (self.graph.get(i - 1)?, self.graph.get(i)?);
        Some(a.1 + (b.1 - a.1) * (when - a.0) / (b.0 - a.0))
    }
}

/// The effects of a clip that are on.
fn effects(n: &Node) -> impl Iterator<Item = &Node> {
    let on = |f: &&Node| !is(f, "enabled", "FALSE");
    n.all("filter").filter(on).filter_map(|f| f.child("effect")).filter(|e| !is(e, "pproBypass", "true"))
}

/// The setting `id` of an effect, by its identifier or by its name.
fn setting<'a>(effect: &'a Node, id: &str) -> Option<&'a Node> {
    let of = |name: &'static str| effect.all("parameter").find(move |p| is(p, name, id));
    of("parameterid").or_else(|| of("name"))
}

/// The points of a setting; `at`: the time in the clip of a frame of its media.
fn keys<T>(p: Option<&Node>, at: impl Fn(f64) -> Time, value: impl Fn(&Node) -> Option<T>) -> Keys<T> {
    let Some(p) = p else { return Vec::new() };
    let curve = |k: &Node| match k.text_at("interpolation/name").map(str::to_lowercase).as_deref() {
        Some("hold" | "stepped" | "constant") => Curve::Hold,
        Some(name) if name.contains("bezier") || name.contains("curve") || name.contains("ease") || name.contains("smooth") => Curve::Smooth,
        _ => Curve::Linear,
    };
    let points: Keys<T> = p.all("keyframe").filter_map(|k| Some((at(k.number_at("when")?), value(k.child("value")?)?, curve(k)))).collect();
    if points.is_empty() { p.child("value").and_then(value).map(|v| (Time::ZERO, v, Curve::Linear)).into_iter().collect() } else { points }
}

fn plain(n: &Node) -> Option<f64> {
    number(&n.text)
}

/// A color, in 0..255 for each of its parts.
fn color(n: &Node) -> Option<[f32; 4]> {
    let part = |name: &str| n.number_at(name).map(|x| (x / 255.0).clamp(0.0, 1.0) as f32);
    Some([part("red")?, part("green")?, part("blue")?, 1.0])
}

impl<'a> Reader<'a> {
    /// The place of sequence `n` among those read; `None`: it is inside itself, or never described.
    fn sequence(&mut self, n: &'a Node) -> Option<usize> {
        let id = n.attr("id");
        if let Some(at) = id.and_then(|id| self.sequence_at.get(id)).copied() {
            return (!self.reading.contains(&at)).then_some(at);
        }
        let n = if n.child("media").is_some() { n } else { self.sequences.get(id?).copied()? };
        if self.reading.len() >= crate::timelines::DEEPEST {
            return None;
        }
        let at = self.edit.sequences.len();
        let format = n.at("media/video/format/samplecharacteristics");
        let own = rate(n).or_else(|| format.and_then(rate)).unwrap_or(FrameRate::FPS_30);
        self.edit.sequences.push(Sequence {
            name: n.text_at("name").unwrap_or_default().trim_end_matches("(Resolve)").trim_end().to_owned(),
            size: size(format),
            rate: Some(own),
            sample_rate: n.number_at("media/audio/format/samplecharacteristics/samplerate").map(|r| r as u32),
            inner: !self.reading.is_empty(),
            ..Sequence::default()
        });
        if let Some(id) = id {
            self.sequence_at.insert(id, at);
        }
        self.reading.push(at);
        let tracks = |kind: &str| n.child("media").and_then(|m| m.child(kind)).into_iter().flat_map(|m| m.all("track")).collect::<Vec<_>>();
        let mut video: Vec<Track> = tracks("video").into_iter().map(|t| self.track(t, own, false)).collect();
        // They are written from the bottom up.
        video.reverse();
        let mut audio: Vec<Track> = tracks("audio").into_iter().map(|t| self.track(t, own, true)).collect();
        self.reading.pop();
        sides(&mut audio);
        video.retain(|t| !t.clips.is_empty());
        audio.retain(|t| !t.clips.is_empty());
        let marker = |m: &Node| {
            let label = m.text_at("name").or_else(|| m.text_at("comment")).unwrap_or_default();
            let from = m.number_at("in").filter(|t| *t >= 0.0)?;
            // −1: it marks a moment.
            let to = m.number_at("out").filter(|t| *t > from).unwrap_or(from);
            Some(Mark { lasts: frames(own, to) - frames(own, from), ..Mark::new(frames(own, from), label) })
        };
        let s = &mut self.edit.sequences[at];
        (s.video, s.audio, s.markers) = (video, audio, n.all("marker").filter_map(marker).collect());
        s.markers.sort_by_key(|m| m.at);
        Some(at)
    }

    fn track(&mut self, t: &'a Node, own: FrameRate, sound: bool) -> Track {
        let mut track = Track { name: t.attr("MZ.TrackName").or_else(|| t.text_at("name")).unwrap_or_default().to_owned(), muted: is(t, "enabled", "FALSE"), ..Track::default() };
        if let Some(pan) = t.attr("PannerCurrentValue").and_then(number).filter(|_| sound) {
            track.pan = (2.0 * pan - 1.0).clamp(-1.0, 1.0) as f32;
        }
        let there: Vec<&Node> = t.children.iter().filter(|c| matches!(c.name.as_str(), "clipitem" | "generatoritem" | "transitionitem")).collect();
        let edge = |i: Option<usize>, side: &str| i.and_then(|i| there.get(i)).filter(|n| n.name == "transitionitem").and_then(|n| n.number_at(side)).filter(|x| *x >= 0.0);
        // The transition before each clip, and that after it.
        let mut before: Option<&Node> = None;
        for (i, &node) in there.iter().enumerate() {
            if node.name == "transitionitem" {
                before = Some(node);
                continue;
            }
            let given = |side: &str| node.number_at(side).filter(|x| *x >= 0.0);
            let clip_rate = rate(node).unwrap_or(own);
            let as_long = node.number_at("out").zip(node.number_at("in")).map(|(o, i)| (o - i) * own.fps() / clip_rate.fps()).filter(|d| *d > 0.0);
            // −1: as far as the transition beside it goes.
            let start = given("start").or_else(|| edge(i.checked_sub(1), "start"));
            let end = given("end").or_else(|| edge(Some(i + 1), "end"));
            let (start, end) = match (start, end) {
                (Some(s), Some(e)) => (s, e),
                (Some(s), None) => (s, s + as_long.unwrap_or(0.0)),
                (None, Some(e)) => (e - as_long.unwrap_or(0.0), e),
                (None, None) => continue,
            };
            let start = start.max(0.0);
            if end <= start {
                before = None;
                continue;
            }
            let under = |side: &str, i: Option<usize>| if given(side).is_none() { edge(i, "end").zip(edge(i, "start")).map_or(0.0, |(e, s)| (e - s).max(0.0)) } else { 0.0 };
            let hidden = under("start", i.checked_sub(1)) + under("end", Some(i + 1));
            let mut clip = self.clip(&Piece { node, start, end, hidden }, own, clip_rate, sound);
            if let Some(t) = before.take() {
                self.passage(t, track.clips.last_mut(), Some(&mut clip), own, sound);
            }
            track.clips.push(clip);
            if there.get(i + 1).is_some_and(|n| n.name == "transitionitem") && there.get(i + 2).is_none_or(|n| n.name == "transitionitem") {
                self.passage(there[i + 1], track.clips.last_mut(), None, own, sound);
            }
        }
        track
    }

    /// The transition `t` between two clips that follow each other, or at the edge of one.
    fn passage(&mut self, t: &Node, from: Option<&mut Clip>, to: Option<&mut Clip>, own: FrameRate, sound: bool) {
        let (Some(start), Some(end)) = (t.number_at("start"), t.number_at("end")) else { return };
        let (start, end) = (frames(own, start.max(0.0)), frames(own, end));
        if end <= start {
            return;
        }
        let name = t.text_at("effect/name").or_else(|| t.text_at("effect/effectid")).unwrap_or_default();
        let lower = name.to_lowercase();
        let look = if sound { Look::Dissolve } else { self.look(t, name) };
        let look = match look {
            Look::Known(p) => Some(p),
            Look::Dissolve => None,
            Look::Foreign => {
                count(&mut self.edit.report.transitions, name);
                None
            }
        };
        let even = lower.contains("0db") || lower.contains("constant gain");
        let curve = |fade_in: bool| match (sound, even) {
            (true, false) if fade_in => Curve::Fast,
            (true, false) => Curve::Slow,
            _ => Curve::Linear,
        };
        let passage = |length: Time, fade_in: bool| Passage { length, look: look.clone(), curve: curve(fade_in) };
        let near = frames(own, 1.0);
        // It may be that of one clip only, whatever is on the other side of the cut.
        let (from, to) = match t.text_at("alignment").unwrap_or_default().to_lowercase().as_str() {
            "end-black" if from.is_some() => (from, None),
            "start-black" if to.is_some() => (None, to),
            _ => (from, to),
        };
        match (from, to) {
            // Both go on as far as the transition does.
            (Some(a), Some(b)) if a.end() + near > start && b.start < end + near && b.start <= a.end() + near => {
                a.length = a.length.max(end - a.start);
                if b.start > start {
                    let more = b.start - start;
                    let speed = if let Pace::Steady(s) = b.pace { s } else { 1.0 };
                    (b.start, b.length, b.take) = (start, b.length + more, (b.take - more.scale(speed)).max(Time::ZERO));
                }
                b.into = Some(passage(end - start, true));
            }
            (from, to) => {
                if let Some(a) = from.filter(|a| a.end() > start && a.end() <= end + near) {
                    a.fade_out = Some(passage((a.end() - start).min(a.length), false));
                }
                if let Some(b) = to.filter(|b| b.start < end && b.start + near >= start) {
                    b.fade_in = Some(passage((end - b.start).min(b.length), true));
                }
            }
        }
    }

    fn look(&self, t: &Node, name: &str) -> Look {
        let through = t.child("effect").into_iter().flat_map(|e| e.all("parameter")).filter_map(|p| p.child("value")).find_map(color);
        // The number of a wipe says its way, which few names do.
        let wipe = t.number_at("effect/wipecode").filter(|c| *c > 0.0).map_or(Look::Foreign, |c| names::wipe(c as u32));
        match (names::transition(name, through), wipe) {
            (Look::Known(named), Look::Known(wipe)) if named.plugin == wipe.plugin => Look::Known(wipe),
            (Look::Foreign, wipe) => wipe,
            (look, _) => look,
        }
    }

    fn clip(&mut self, piece: &Piece<'a>, own: FrameRate, clip_rate: FrameRate, sound: bool) -> Clip {
        let n = piece.node;
        let name = n.text_at("name").unwrap_or_default();
        let source = self.source(n, name, sound);
        let start = frames(own, piece.start);
        let mut clip = Clip::new(name, source, start, frames(own, piece.end) - start);
        clip.off = is(n, "enabled", "FALSE");
        clip.link = n.attr("id").and_then(|id| self.links.get(id)).copied();
        let first = self.paced(&mut clip, n, clip_rate, piece.hidden * clip_rate.fps() / own.fps());
        // The points of the settings count from the beginning of the media.
        let at = |when: f64| frames(clip_rate, when - first);
        if let Some(track) = n.number_at("sourcetrack/trackindex").filter(|_| sound) {
            clip.channels = Some(((track.max(1.0) as usize - 1).min(255), 1));
        }
        clip.framing = Framing { unit: Unit::Sources, ..Framing::new(if self.resolve { Basis::Fit } else { Basis::Native }) };
        if let Some(mode) = n.text_at("compositemode").filter(|_| !sound) {
            match names::blend(mode) {
                Some(b) => clip.blend = b,
                None => count(&mut self.edit.report.effects, mode),
            }
        }
        for e in effects(n) {
            let id = e.text_at("effectid").unwrap_or_default().to_lowercase();
            match id.as_str() {
                "basic" => {
                    let pair = |v: &Node| Some((v.number_at("horiz")?, v.number_at("vert")?));
                    let f = &mut clip.framing;
                    f.scale = keys(setting(e, "scale"), at, |v| plain(v).map(|s| (s / 100.0, s / 100.0)));
                    f.place = keys(setting(e, "center"), at, pair);
                    f.turn = keys(setting(e, "rotation"), at, plain);
                    f.anchor = keys(setting(e, "centerOffset"), at, pair);
                }
                "crop" => {
                    for (side, name) in ["left", "top", "right", "bottom"].into_iter().enumerate() {
                        clip.crop[side] = keys(setting(e, name), at, |v| plain(v).map(|x| x as f32));
                    }
                }
                "opacity" => clip.opacity = keys(setting(e, "opacity"), at, |v| plain(v).map(|x| (x / 100.0) as f32)),
                "audiolevels" => clip.gain = keys(setting(e, "level"), at, |v| plain(v).map(|x| x.max(0.0) as f32)),
                "audiopan" => clip.pan = setting(e, "pan").and_then(|p| p.number_at("value")).unwrap_or(0.0).clamp(-1.0, 1.0) as f32,
                "timeremap" | "graphicandtype" => {}
                _ => {
                    let name = e.text_at("name").or_else(|| e.text_at("effectid")).unwrap_or_default();
                    match names::effect(name).filter(|_| !sound) {
                        Some(fx) => clip.fx.push(fx),
                        None => count(&mut self.edit.report.effects, name),
                    }
                }
            }
        }
        clip
    }

    /// Where `clip` starts in its media and how fast it goes. Returns the frame of the clip it starts
    /// at, which its other settings count from. `hidden`: how many of its frames are under transitions.
    fn paced(&mut self, clip: &mut Clip, n: &Node, rate: FrameRate, hidden: f64) -> f64 {
        let length = clip.length.seconds() * rate.fps();
        let first = n.number_at("in").filter(|x| *x >= 0.0).unwrap_or(0.0);
        let spent = n.number_at("out").map(|out| out - first).filter(|x| *x > 0.0).unwrap_or(length);
        let place = |frame: f64| if (frame - frame.round()).abs() < 1e-4 { frames(rate, frame) } else { seconds(frame / rate.fps()) };
        if is(n, "stillframe", "TRUE") {
            clip.pace = Pace::Steady(0.0);
            clip.take = place(first);
            return first;
        }
        let Some(remap) = Remap::read(n) else {
            // Without a word on its speed, a clip that takes more or less of its media than it lasts. Not
            // one counted as far as its cuts only, while it goes on under the transitions.
            let speed = spent / length;
            if (spent - length).abs() > 2.5 + hidden && (speed - 1.0).abs() > 0.03 {
                clip.pace = Pace::Steady(speed);
            }
            // Premiere says it to the sample.
            let precise = n.number_at("pproTicksIn").map(|t| t / TICKS).filter(|t| (t - first / rate.fps()).abs() * rate.fps() < 0.5 && n.number_at("in").is_some());
            clip.take = precise.map_or(place(first), |t| if (t * rate.fps() - first).abs() < 0.01 { place(first) } else { seconds(t) });
            return first;
        };
        let speed = remap.speed;
        // Its in and out points are counted in the clip once slowed down, or in its media.
        let slowed = (spent - length).abs() <= (spent - length * speed.abs()).abs();
        let whole = || {
            let file = n.child("file").map(|f| f.attr("id").and_then(|id| self.files.get(id)).copied().unwrap_or(f));
            let file = file.and_then(|f| Some(f.number_at("duration")? * rate.fps() / super::fcp7::rate(f)?.fps()));
            file.or_else(|| n.number_at("duration").map(|d| d * speed.abs())).unwrap_or(0.0)
        };
        if remap.varies {
            let mut whens = vec![first];
            whens.extend(remap.graph.iter().map(|k| k.0).filter(|w| *w > first && *w < first + length));
            whens.push(first + length);
            let there: Vec<(Time, f64)> = whens.iter().filter_map(|w| Some((frames_part(rate, w - first), remap.frame_at(*w)? / rate.fps()))).collect();
            let speeds = speeds(&there);
            let backward = speeds.first().is_some_and(|v| v.1 < 0.0);
            let first_shown = there.first().map_or(0.0, |k| k.1 * rate.fps());
            // Backward, the end of the picture shown.
            clip.take = place(if backward { (first_shown + 1e-6).floor() + 1.0 } else { first_shown });
            clip.pace = Pace::of(speeds);
            return first;
        }
        clip.pace = Pace::Steady(speed);
        let shown = remap.frame_at(first).filter(|_| slowed);
        clip.take = place(match (speed < 0.0, slowed) {
            (false, true) => shown.unwrap_or(first * speed),
            (false, false) => first,
            // The end of the first picture that shows: a clip that goes backward all along is given by
            // the ends of its pictures.
            (true, true) => shown.unwrap_or_else(|| whole() - first * speed.abs()),
            (true, false) => first + spent,
        })
        .max(Time::ZERO);
        first
    }

    fn source(&mut self, n: &'a Node, name: &str, sound: bool) -> Source {
        if let Some(s) = n.child("sequence") {
            return self.sequence(s).map_or_else(|| self.unknown(name), Source::Sequence);
        }
        if n.name == "generatoritem" {
            return self.generator(n.child("effect"), name);
        }
        // Several cameras: the one that is seen.
        if let Some(m) = n.child("multiclip") {
            let seen = m.number_at("activevideoangle").map_or(0, |a| (a.max(1.0) - 1.0) as usize);
            let angle = m.all("angle").nth(seen).or_else(|| m.child("angle"));
            if let Some(f) = angle.into_iter().flat_map(Node::everything).find(|x| x.name == "file") {
                return self.file(f, name);
            }
        }
        let titles: Vec<&Node> = effects(n).filter(|e| is(e, "effectid", "GraphicAndType")).collect();
        if !titles.is_empty() && !sound {
            let size = self.reading.last().and_then(|s| self.edit.sequences[*s].size).unwrap_or((1920, 1080));
            let titles: Vec<Title> = titles.into_iter().filter_map(|e| premiere_title(e, size)).collect();
            if titles.is_empty() {
                self.edit.report.wordless += 1;
            } else {
                self.edit.report.titles += 1;
            }
            return Source::Titles(titles);
        }
        match n.child("file") {
            Some(f) => self.file(f, name),
            None => self.unknown(name),
        }
    }

    fn unknown(&mut self, name: &str) -> Source {
        let lower = name.to_lowercase();
        match () {
            _ if lower.contains("adjustment") => Source::Adjustment,
            _ if lower.contains("black video") || lower == "slug" => Source::Color([0.0, 0.0, 0.0, 1.0]),
            _ if lower.contains("transparent") => Source::Color([0.0; 4]),
            _ => {
                count(&mut self.edit.report.generators, name);
                Source::Unknown(name.to_owned())
            }
        }
    }

    fn file(&mut self, f: &'a Node, name: &str) -> Source {
        let f = f.attr("id").and_then(|id| self.files.get(id)).copied().unwrap_or(f);
        let own = f.text_at("name").unwrap_or(name);
        let path = f.text_at("pathurl").map(files::of_url).unwrap_or_default();
        let nothing = path.as_os_str().is_empty();
        // Made by the program: it has no file.
        if nothing && (f.child("mediaSource").is_some() || own.trim_matches('/').is_empty()) {
            return self.unknown(if own.trim_matches('/').is_empty() { name } else { own });
        }
        let key = if nothing { own.to_owned() } else { path.to_string_lossy().to_lowercase() };
        if let Some(at) = self.media_at.get(&key) {
            return Source::File(*at);
        }
        let named = if nothing { None } else { path.file_name().map(|n| n.to_string_lossy().into_owned()) };
        let rate = rate(f);
        self.edit.media.push(Media {
            name: named.unwrap_or_else(|| own.to_owned()),
            size: size(f.at("media/video/samplecharacteristics")),
            length: f.number_at("duration").filter(|d| *d > 0.0).zip(rate).map(|(d, r)| frames(r, d)),
            path,
            rate,
            by_timecode: None,
        });
        let at = self.edit.media.len() - 1;
        self.media_at.insert(key, at);
        Source::File(at)
    }

    /// A picture that the program draws itself.
    fn generator(&mut self, effect: Option<&Node>, name: &str) -> Source {
        let Some(effect) = effect else { return self.unknown(name) };
        let kind = effect.text_at("effectid").or_else(|| effect.text_at("name")).unwrap_or_default().to_lowercase();
        let filled = || effect.all("parameter").filter_map(|p| p.child("value")).find_map(color);
        if kind.contains("text") || kind.contains("title") || kind.contains("crawl") || kind.contains("lower third") {
            let text = ["str", "str1", "text"].into_iter().find_map(|id| setting(effect, id)?.child("value").map(|v| v.text.clone()));
            let Some(text) = text.filter(|t| !t.trim().is_empty()) else {
                self.edit.report.wordless += 1;
                return Source::Titles(Vec::new());
            };
            let value = |id: &str| setting(effect, id).and_then(|p| p.number_at("value"));
            let font = setting(effect, "fontname").and_then(|p| p.text_at("value")).map(str::to_owned);
            let style = value("fontstyle").unwrap_or(1.0) as i32;
            let place = setting(effect, "origin").or_else(|| setting(effect, "center")).and_then(|p| p.child("value")).and_then(|v| v.number_at("horiz").zip(v.number_at("vert")));
            self.edit.report.titles += 1;
            return Source::Titles(vec![Title {
                text: lines(&text),
                font,
                // For a picture of standard definition, whose lines are 480.
                size: value("fontsize").map_or(0.08, |s| (s / 480.0) as f32),
                weight: if matches!(style, 2 | 4) { 700 } else { 400 },
                italic: matches!(style, 3 | 4),
                align: value("fontalign").map_or(1, |a| (a.clamp(1.0, 3.0) - 1.0) as u32),
                color: setting(effect, "fontcolor").and_then(|p| p.child("value")).and_then(color).unwrap_or([1.0; 4]),
                place: place.map_or((0.0, 0.0), |(x, y)| (100.0 * x as f32, 100.0 * y as f32)),
                by_line: false,
                ..Title::default()
            }]);
        }
        if kind.contains("color") || kind.contains("matte") {
            return Source::Color(filled().unwrap_or([0.0, 0.0, 0.0, 1.0]));
        }
        self.unknown(name)
    }
}

/// Time of a place between two frames too.
fn frames_part(rate: FrameRate, n: f64) -> Time {
    if (n - n.round()).abs() < 1e-6 { frames(rate, n) } else { seconds(n / rate.fps()) }
}

/// The lines of a text, whatever ends them.
fn lines(text: &str) -> String {
    text.replace("\r\n", "\n").replace('\r', "\n").trim_matches('\n').to_owned()
}

/// A text of Premiere: its words and their look are in the first setting, a coded JSON; at worst its
/// layer is called by its words.
fn premiere_title(effect: &Node, size: (u32, u32)) -> Option<Title> {
    let raw = effect.all("parameter").filter_map(|p| p.text_at("value")).find(|v| v.len() > 100 && v.bytes().all(|b| b.is_ascii_alphanumeric() || b"+/=".contains(&b)));
    let mut title = Title { by_line: true, align: 0, ..Title::default() };
    if let Some(style) = raw.and_then(from_base64).and_then(|b| words_of(&b)) {
        title = style.0;
        title.size = (style.1 / size.1.max(1) as f64) as f32;
    }
    if title.text.trim().is_empty() {
        title.text = lines(effect.text_at("name")?);
    }
    // "ticks, x:y, …", as parts of the frame.
    let place = effect.all("parameter").find(|p| is(p, "name", "Position")).and_then(|p| p.text_at("value")).and_then(|v| v.split(',').nth(1)?.split_once(':'));
    match place.and_then(|(x, y)| number(x).zip(number(y))) {
        Some((x, y)) => title.place = ((100.0 * (x - 0.5)) as f32, (100.0 * (y - 0.5)) as f32),
        None => (title.by_line, title.align) = (false, 1),
    }
    (!title.text.trim().is_empty() && !title.text.trim().eq_ignore_ascii_case("Graphic")).then_some(title)
}

/// The words of a text of Premiere, their look, and the height of the letters in pixels.
fn words_of(bytes: &[u8]) -> Option<(Title, f64)> {
    let units: Vec<u16> = bytes.get(8..)?.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
    let text = String::from_utf16_lossy(&units);
    let json: serde_json::Value = serde_json::from_str(text.get(text.find('{')?..=text.rfind('}')?)?).ok()?;
    let p = &json["mTextParam"];
    let sheet = &p["mStyleSheet"];
    let first = |name: &str| &sheet[name]["mParamValues"][0][1];
    let number = |v: &serde_json::Value| v.as_f64();
    let font = first("mFontName").as_str().unwrap_or_default();
    let (family, style) = font.split_once('-').unwrap_or((font, ""));
    let style = style.to_lowercase();
    let fill = number(first("mFillColor")).unwrap_or(16_777_215.0) as u32;
    let part = |shift: u32| ((fill >> shift) & 255) as f32 / 255.0;
    let title = Title {
        text: lines(sheet["mText"].as_str()?),
        font: (!family.is_empty()).then(|| spaced(family)),
        size: 0.0,
        weight: if style.contains("bold") || style.contains("black") || style.contains("heavy") || first("mFauxBold").as_bool() == Some(true) { 700 } else { 400 },
        italic: style.contains("italic") || style.contains("oblique") || first("mFauxItalic").as_bool() == Some(true),
        align: match number(&p["mAlignment"]).unwrap_or(0.0) as i32 {
            1 => 2,
            2 => 1,
            _ => 0,
        },
        color: [part(16), part(8), part(0), 1.0],
        place: (0.0, 0.0),
        by_line: true,
        ..Title::default()
    };
    Some((title, number(first("mFontSize")).filter(|s| *s > 0.0).unwrap_or(100.0)))
}

/// "MinionPro" → "Minion Pro".
fn spaced(name: &str) -> String {
    let mut out = String::new();
    let mut last = ' ';
    for c in name.chars() {
        if c.is_uppercase() && last.is_lowercase() {
            out.push(' ');
        }
        out.push(c);
        last = c;
    }
    out
}

fn from_base64(text: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(text.len() * 3 / 4);
    let (mut held, mut bits) = (0u32, 0);
    for b in text.bytes().filter(|b| *b != b'=') {
        let value = match b {
            b'A'..=b'Z' => b - b'A',
            b'a'..=b'z' => b - b'a' + 26,
            b'0'..=b'9' => b - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => return None,
        };
        held = held << 6 | u32::from(value);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((held >> bits) as u8);
            held &= (1 << bits) - 1;
        }
    }
    Some(out)
}

/// Puts the two sides of each stereo sound back into one clip: they are on two tracks, from two
/// channels that follow each other.
fn sides(tracks: &mut [Track]) {
    tracks.iter_mut().for_each(|t| t.clips.sort_by_key(|c| c.start));
    for i in 0..tracks.len() {
        let mut k = 0;
        while k < tracks[i].clips.len() {
            let left = &tracks[i].clips[k];
            // Those of a nested timeline do not say which side they are.
            let nested = left.channels.is_none() && matches!(left.source, Source::Sequence(_));
            let channel = match left.channels {
                Some((channel, 1)) if channel % 2 == 0 => channel,
                None if nested => 0,
                _ => {
                    k += 1;
                    continue;
                }
            };
            let away = left.length.scale(0.25);
            let near = |a: Time, b: Time| a < b + away && b < a + away;
            let other = |c: &Clip, next: bool| {
                c.length > Time::ZERO && c.source == left.source && c.channels == (!nested).then_some((channel + 1, 1)) && near(c.start, left.start) && near(c.end(), left.end()) && if next { c.link == left.link } else { c.link.is_some() && c.link == left.link }
            };
            let found = (i + 1..tracks.len()).find_map(|j| {
                let clips = &tracks[j].clips;
                let from = clips.partition_point(|c| c.start + away <= left.start);
                clips[from..].iter().take_while(|c| c.start < left.start + away).position(|c| other(c, j == i + 1)).map(|m| (j, from + m))
            });
            if let Some((j, m)) = found {
                // Taken away with the others, at the end.
                let start = tracks[j].clips[m].start;
                let right = std::mem::replace(&mut tracks[j].clips[m], Clip::new("", Source::Adjustment, start, Time::ZERO));
                let left = &mut tracks[i].clips[k];
                // Where they differ, the one that ends first is right: the other one overlaps its neighbor.
                if right.length < left.length && right.start == left.start {
                    (left.length, left.take) = (right.length, right.take);
                }
                (left.channels, left.pan) = ((!nested).then_some((channel, 2)), (left.pan + right.pan) / 2.0);
            }
            k += 1;
        }
    }
    tracks.iter_mut().for_each(|t| t.clips.retain(|c| c.length > Time::ZERO));
}

/// What a crop of the picture leaves, as the effect that does it.
pub(super) fn cropped(sides: [ParamValue; 4]) -> PluginRef {
    let [left, top, right, bottom] = sides;
    let params = [("left", left), ("top", top), ("right", right), ("bottom", bottom), ("radius", 0.0.into()), ("feather", 0.0.into())];
    PluginRef::new("rveg.crop", params.into_iter().map(|(n, v)| (n.to_owned(), v)).collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::exchange::xml;

    const RATE: &str = "<rate><timebase>25</timebase><ntsc>FALSE</ntsc></rate>";
    const FILE: &str = "<file id=\"file-1\"><name>A.mp4</name><pathurl>file://localhost/D%3a/Clips/A.mp4</pathurl><rate><timebase>25</timebase><ntsc>FALSE</ntsc></rate><duration>500</duration><media><video><samplecharacteristics><width>1280</width><height>720</height></samplecharacteristics></video></media></file>";

    /// An edit of 1920×1080 at 25 fps with these tracks.
    fn edit(video: &str, audio: &str) -> Edit {
        read(&xml::parse(&format!("<!DOCTYPE xmeml><xmeml version=\"4\"><project><name>P</name><children><sequence id=\"s\"><name>Mine</name>{RATE}<media><video><format><samplecharacteristics><width>1920</width><height>1080</height></samplecharacteristics></format>{video}</video><audio>{audio}</audio></media><marker><name>Late</name><in>50</in></marker><marker><comment>Soon</comment><in>25</in></marker></sequence></children></project></xmeml>")).unwrap())
    }

    fn clip(id: &str, places: [i64; 4], more: &str) -> String {
        let [start, end, from, to] = places;
        format!("<clipitem id=\"{id}\"><name>{id}</name>{RATE}<start>{start}</start><end>{end}</end><in>{from}</in><out>{to}</out>{more}</clipitem>")
    }

    fn effect(id: &str, parameters: &str) -> String {
        format!("<filter><effect><name>{id}</name><effectid>{id}</effectid>{parameters}</effect></filter>")
    }

    fn parameter(id: &str, value: &str) -> String {
        format!("<parameter><parameterid>{id}</parameterid><value>{value}</value></parameter>")
    }

    fn s(x: f64) -> Time {
        Time::from_seconds(x)
    }

    #[test]
    fn clips_overlap_under_a_transition_and_fade_beside_nothing() {
        let to = |start: i64, end: i64, name: &str| format!("<transitionitem>{RATE}<start>{start}</start><end>{end}</end><alignment>center</alignment><effect><name>{name}</name><effectid>{name}</effectid></effect></transitionitem>");
        let e = edit(
            &format!(
                "<track>{}{}{}{}{}</track><track>{}</track>",
                clip("a", [0, -1, 50, 175], FILE),
                to(100, 125, "Cross Dissolve"),
                clip("b", [-1, -1, 0, 100], "<file id=\"file-1\"/>"),
                to(180, 200, "Zorglub"),
                clip("over", [300, 325, 0, 25], "<enabled>FALSE</enabled><file id=\"file-1\"/>"),
                clip("top", [0, 25, 0, 25], "<file id=\"file-1\"/>"),
            ),
            "",
        );
        let q = &e.sequences[0];
        assert_eq!((q.name.as_str(), q.size, q.rate), ("Mine", Some((1920, 1080)), Some(FrameRate::FPS_25)));
        assert_eq!(q.markers, [Mark::new(s(1.0), "Soon"), Mark::new(s(2.0), "Late")]);
        // The last track written is over the others.
        assert_eq!(q.video[0].clips[0].name, "top");
        let [a, b, off] = &q.video[1].clips[..] else { panic!() };
        assert_eq!((a.start, a.end(), a.take), (s(0.0), s(5.0), s(2.0)));
        assert_eq!((b.start, b.end(), b.take, b.into.as_ref().map(|p| p.length)), (s(4.0), s(8.0), s(0.0), Some(s(1.0))));
        assert_eq!(b.fade_out.as_ref().map(|p| p.length), Some(s(0.8)));
        assert!(off.off && e.media.len() == 1 && e.media[0].size == Some((1280, 720)));
        assert_eq!(e.report.transitions.keys().collect::<Vec<_>>(), ["Zorglub"]);
        // Counted as far as the cut, not as far as the transition: it is not slowed down for that.
        let e = edit(&format!("<track>{}{}{}</track>", clip("a", [0, -1, 50, 162], FILE), to(100, 125, "Cross Dissolve"), clip("b", [-1, 200, 0, 88], "<file id=\"file-1\"/>")), "");
        assert!(e.sequences[0].video[0].clips.iter().all(|c| c.pace == Pace::Steady(1.0)));
    }

    #[test]
    fn the_place_of_a_picture_and_its_points() {
        let moving = "<parameter><parameterid>scale</parameterid><value>100</value><keyframe><when>50</when><value>100</value></keyframe><keyframe><when>75</when><value>200</value></keyframe></parameter>";
        let motion = effect("basic", &(moving.to_owned() + &parameter("rotation", "15") + &parameter("center", "<horiz>0.25</horiz><vert>-0.5</vert>")));
        let opacity = effect("opacity", &parameter("opacity", "40"));
        let foreign = effect("Lumetri Color", "");
        let e = edit(&format!("<track>{}</track>", clip("a", [0, 100, 50, 150], &format!("{FILE}{motion}{opacity}{foreign}<compositemode>screen</compositemode>"))), "");
        let c = &e.sequences[0].video[0].clips[0];
        // Counted from the beginning of the media.
        assert_eq!(c.framing.scale, [(s(0.0), (1.0, 1.0), Curve::Linear), (s(1.0), (2.0, 2.0), Curve::Linear)]);
        assert_eq!((c.framing.basis, c.framing.unit, c.framing.turn[0].1, c.framing.place[0].1), (Basis::Native, Unit::Sources, 15.0, (0.25, -0.5)));
        assert_eq!((c.opacity[0].1, c.blend), (0.4, rveg_video::blend::BlendMode::Screen));
        assert_eq!(e.report.effects.keys().collect::<Vec<_>>(), ["Lumetri Color"]);
    }

    #[test]
    fn speeds_steady_backward_frozen_and_changing() {
        let remap = |more: &str| FILE.to_owned() + &effect("timeremap", more);
        // The frames of the media at the frames of the clip.
        let graph = |points: &[(i64, i64)]| format!("{}<parameter><parameterid>graphdict</parameterid>{}</parameter>", parameter("variablespeed", "1"), points.iter().map(|(w, v)| format!("<keyframe><when>{w}</when><value>{v}</value></keyframe>")).collect::<String>());
        let one = |places: [i64; 4], more: &str| edit(&format!("<track>{}</track>", clip("a", places, more)), "").sequences[0].video[0].clips[0].clone();
        // Twice as fast: its frame 50 is the 100th of its media.
        let c = one([0, 100, 50, 150], &remap(&parameter("speed", "200")));
        assert_eq!((c.take, c.pace), (s(4.0), Pace::Steady(2.0)));
        // Counted in the media.
        let c = one([0, 100, 50, 250], &remap(&parameter("speed", "200")));
        assert_eq!((c.take, c.pace), (s(2.0), Pace::Steady(2.0)));
        // Backward: the end of its media is at its beginning.
        let c = one([0, 100, 100, 200], &remap(&(parameter("speed", "100") + &parameter("reverse", "TRUE"))));
        assert_eq!((c.take, c.pace), (s(16.0), Pace::Steady(-1.0)));
        let c = one([0, 100, 30, 130], &format!("{FILE}<stillframe>TRUE</stillframe>"));
        assert_eq!((c.take, c.pace), (s(1.2), Pace::Steady(0.0)));
        // At its own speed for 2 s, then half of it.
        let c = one([0, 100, 0, 100], &remap(&graph(&[(0, 0), (50, 50), (150, 100)])));
        let Pace::Changing(keys) = c.pace else { panic!("{:?}", c.pace) };
        assert_eq!(c.take, Time::ZERO);
        let at = |t: f64| keys.iter().rev().find(|k| k.0 <= s(t)).map(|k| k.1).unwrap();
        assert!((at(1.0) - 1.0).abs() < 1e-9 && (at(3.0) - 0.5).abs() < 1e-9, "{keys:?}");
    }

    #[test]
    fn the_two_sides_of_a_sound_are_one_with_its_picture() {
        let link = "<link><linkclipref>v</linkclipref></link><link><linkclipref>l</linkclipref></link><link><linkclipref>r</linkclipref></link>";
        let side = |id: &str, n: u32, level: &str| clip(id, [0, 100, 0, 100], &format!("<file id=\"file-1\"/><sourcetrack><mediatype>audio</mediatype><trackindex>{n}</trackindex></sourcetrack>{link}{}", effect("audiolevels", &parameter("level", level))));
        let e = edit(&format!("<track>{}</track>", clip("v", [0, 100, 0, 100], &format!("{FILE}{link}"))), &format!("<track>{}</track><track>{}</track>", side("l", 1, "0.5"), side("r", 2, "0.5")));
        let q = &e.sequences[0];
        assert_eq!((q.audio.len(), q.audio[0].clips.len()), (1, 1));
        let sound = &q.audio[0].clips[0];
        assert_eq!((sound.channels, sound.gain[0].1), (Some((0, 2)), 0.5));
        assert!(sound.link.is_some() && sound.link == q.video[0].clips[0].link);
    }

    #[test]
    fn sequences_inside_others_end_even_when_they_turn_in_circles() {
        let inner = format!("<sequence id=\"n\"><name>Inner</name>{RATE}<media><video><track>{}</track></video></media></sequence>", clip("again", [0, 50, 0, 50], "<sequence id=\"s\"/>"));
        let e = edit(&format!("<track>{}{}</track>", clip("in", [0, 50, 0, 50], &inner), clip("twice", [50, 100, 0, 50], "<sequence id=\"n\"/>")), "");
        assert_eq!(e.sequences.iter().map(|q| (q.name.as_str(), q.inner)).collect::<Vec<_>>(), [("Mine", false), ("Inner", true)]);
        assert_eq!((e.main, &e.sequences[0].video[0].clips[1].source), (0, &Source::Sequence(1)));
        assert_eq!(e.sequences[1].video[0].clips[0].source, Source::Unknown("again".to_owned()));
    }
}
