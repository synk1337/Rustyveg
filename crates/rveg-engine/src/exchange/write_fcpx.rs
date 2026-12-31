//! Writing the XML of Final Cut Pro (`fcpxml`), the only one it opens.
//!
//! The lowest track of pictures becomes its storyline, with gaps where there is nothing; what is on the
//! others is attached to what is under it, on lanes above or below. [`fcpx`](super::fcpx) says how it counts:
//! each clip in a time of its own, which starts at `start`.

use std::collections::{HashMap, HashSet};
use std::fmt::Write;

use rveg_core::{Curve, Envelope, FLICKS_PER_SECOND, FrameRate, Keyframe, ParamValue, Time, VelocityMap};

use super::build::Facts;
use super::describe::{Described, points};
use super::laid::{Cut, apart, cuts, frame, heard, rate_of, told};
use super::write_fcp7::{escaped, number, number_fine};
use super::{Basis, Clip, Keys, Pace, Passage, Source, Title};
use crate::model::BlendMode;

const DISSOLVE: &str = "FxPlug:4731E73A-8DAC-4113-9A30-AE85B1761265";
const CROSSFADE: &str = "FFAudioTransition";
const WORDS: &str = ".../Titles.localized/Bumper:Opener.localized/Basic Title.localized/Basic Title.moti";
/// Where the place of a title is, among its settings.
const PLACE: &str = "9999/999166631/999166633/1/100/101";

/// The number it gives to a blend mode; `None`: it has none like it.
pub(super) fn blend(mode: BlendMode) -> Option<u32> {
    Some(match mode {
        BlendMode::SourceAlpha => 0,
        BlendMode::Subtract => 2,
        BlendMode::Darken => 3,
        BlendMode::Multiply => 4,
        BlendMode::ColorBurn => 5,
        BlendMode::LinearBurn => 6,
        BlendMode::Add => 8,
        BlendMode::Lighten => 9,
        BlendMode::Screen => 10,
        BlendMode::ColorDodge => 11,
        BlendMode::Overlay => 14,
        BlendMode::SoftLight => 15,
        BlendMode::HardLight => 16,
        BlendMode::VividLight => 17,
        BlendMode::LinearLight => 18,
        BlendMode::PinLight => 19,
        BlendMode::HardMix => 20,
        BlendMode::Difference => 22,
        BlendMode::Exclusion => 23,
        _ => return None,
    })
}

/// The document of an edit.
pub fn write(d: &Described) -> String {
    let mut w = Writer { d, resources: Vec::new(), known: HashMap::new(), styles: 0 };
    let main = &d.edit.sequences[d.edit.main];
    let sequence = w.sequence(d.edit.main);
    let mut out = String::from("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<!DOCTYPE fcpxml>\n\n<fcpxml version=\"1.9\">\n    <resources>\n");
    w.resources.iter().for_each(|r| indented(&mut out, r, 2));
    let name = escaped(&main.name);
    let _ = write!(out, "    </resources>\n    <event name=\"{name}\">\n        <project name=\"{name}\">\n");
    indented(&mut out, &sequence, 3);
    out.push_str("        </project>\n    </event>\n</fcpxml>\n");
    out
}

fn indented(out: &mut String, text: &str, deep: usize) {
    for line in text.lines() {
        out.extend(std::iter::repeat_n("    ", deep));
        out.push_str(line);
        out.push('\n');
    }
}

/// "1001/30000s".
fn time(t: Time) -> String {
    let (mut a, mut b) = (t.0.unsigned_abs(), FLICKS_PER_SECOND.unsigned_abs());
    while b != 0 {
        (a, b) = (b, a % b);
    }
    let (n, d) = (t.0 / a as i64, FLICKS_PER_SECOND / a as i64);
    if t.0 == 0 { "0s".to_owned() } else if d == 1 { format!("{n}s") } else { format!("{n}/{d}s") }
}

/// An element, its attributes, and what is in it, in the order these files want.
#[derive(Default)]
struct Element {
    tag: &'static str,
    attributes: String,
    settings: Vec<String>,
    attached: Vec<String>,
    markers: Vec<String>,
    after: Vec<String>,
    /// When it is on its storyline, and its own time then.
    span: (i64, i64),
    local: Time,
}

impl Element {
    fn text(&self) -> String {
        let inside: Vec<&String> = [&self.settings, &self.attached, &self.markers, &self.after].into_iter().flatten().collect();
        if inside.is_empty() {
            return format!("<{}{}/>", self.tag, self.attributes);
        }
        let mut out = format!("<{}{}>\n", self.tag, self.attributes);
        inside.iter().for_each(|text| indented(&mut out, text, 1));
        let _ = write!(out, "</{}>", self.tag);
        out
    }
}

struct Writer<'a> {
    d: &'a Described,
    resources: Vec<String>,
    /// The number of each resource, by what it is.
    known: HashMap<String, usize>,
    styles: usize,
}

/// How a clip goes through its media: its own time when it starts, and where its media is then.
struct Way {
    start: Time,
    map: Vec<(Time, Time)>,
}

impl<'a> Writer<'a> {
    /// The resource called `key`, made by `make` from its identifier.
    fn resource(&mut self, key: String, make: impl FnOnce(&mut Self, &str) -> String) -> String {
        if let Some(n) = self.known.get(&key) {
            return format!("r{n}");
        }
        let n = self.known.len() + 1;
        self.known.insert(key, n);
        let id = format!("r{n}");
        let made = make(self, &id);
        self.resources.push(made);
        id
    }

    fn format(&mut self, size: (u32, u32), rate: Option<FrameRate>) -> String {
        let lasts = rate.map(|r| time(rate_of(told(r)).frame_duration()));
        self.resource(format!("format {size:?} {lasts:?}"), |_, id| {
            let rate = lasts.map_or(" name=\"FFVideoFormatRateUndefined\"".to_owned(), |l| format!(" frameDuration=\"{l}\""));
            format!("<format id=\"{id}\"{rate} width=\"{}\" height=\"{}\" colorSpace=\"1-1-1 (Rec. 709)\"/>", size.0, size.1)
        })
    }

    fn effect(&mut self, name: &str, uid: &str) -> String {
        self.resource(format!("effect {uid}"), |_, id| format!("<effect id=\"{id}\" name=\"{name}\" uid=\"{uid}\"/>"))
    }

    fn asset(&mut self, i: usize) -> String {
        self.resource(format!("asset {i}"), |w, id| {
            let (m, f) = (&w.d.edit.media[i], w.d.facts[i].clone().unwrap_or_default());
            let format = m.size.map(|s| w.format(s, m.rate.filter(|_| !f.still)));
            let length = if f.still { Time::ZERO } else { m.length.unwrap_or_default() };
            let length = m.rate.filter(|_| m.size.is_some()).map_or(length, |r| r.time_of_frame(frame(r, length)));
            let mut text = format!("<asset id=\"{id}\" name=\"{}\" start=\"{}\" duration=\"{}\"", escaped(&m.name), time(begins(m.rate, &f)), time(length));
            if let Some(format) = format {
                let _ = write!(text, " hasVideo=\"1\" format=\"{format}\"");
            }
            if !f.sounds.is_empty() {
                let _ = write!(text, " hasAudio=\"1\" audioSources=\"1\" audioChannels=\"{}\" audioRate=\"48000\"", f.sounds.iter().sum::<usize>());
            }
            let _ = write!(text, ">\n    <media-rep kind=\"original-media\" src=\"{}\"/>\n</asset>", super::write_fcp7::url(&m.path).replacen("file://localhost", "file://", 1));
            text
        })
    }

    /// The timeline number `at`.
    fn sequence(&mut self, at: usize) -> String {
        let s = &self.d.edit.sequences[at];
        let rate = rate_of(told(s.rate.unwrap_or(FrameRate::FPS_30)));
        let size = s.size.unwrap_or((1920, 1080));
        let format = self.format(size, Some(rate));
        let with = heard(s, |_| true);
        let end = s.video.iter().chain(&s.audio).flat_map(|t| &t.clips).map(|c| frame(rate, c.end())).max().unwrap_or(1).max(1);
        let place = Place { rate, size, with: &with };
        // The storyline: what is on the lowest track, and nothing between.
        let main = s.video.iter().rposition(|t| !t.muted);
        let mut line: Vec<Element> = Vec::new();
        let mut passages: HashMap<usize, String> = HashMap::new();
        let gap = |from: i64, to: i64| Element { tag: "gap", attributes: format!(" name=\"Gap\" offset=\"{}\" start=\"0s\" duration=\"{}\"", time(rate.time_of_frame(from)), time(rate.time_of_frame(to - from))), span: (from, to), ..Element::default() };
        let mut last = 0;
        for cut in main.map(|m| cuts(&s.video[m], rate)).unwrap_or_default() {
            let Some(made) = self.clip(&cut, &place, false, None, rate.time_of_frame(cut.start)) else { continue };
            if cut.start > last {
                line.push(gap(last, cut.start));
            } else if let Some((_, n)) = cut.into.filter(|(_, n)| *n > 1) {
                passages.insert(line.len(), self.passage(cut.start, n, rate, Time::ZERO));
            }
            last = cut.end;
            line.push(made);
        }
        if last < end {
            line.push(gap(last, end));
        }
        // What is attached to the storyline is on what is there when it starts.
        let under = |line: &[Element], at: i64| line.iter().position(|e| at < e.span.1).unwrap_or(line.len() - 1);
        let local = |e: &Element, at: i64| e.local + rate.time_of_frame(at) - rate.time_of_frame(e.span.0);
        let above = main.unwrap_or(s.video.len());
        for (n, t) in s.video.iter().enumerate().filter(|(n, _)| Some(*n) != main) {
            // Those below it are not seen.
            let lane = above as i64 - n as i64;
            let all = cuts(t, rate);
            let mut k = 0;
            while k < all.len() {
                let more = all[k + 1..].iter().take_while(|c| c.into.is_some_and(|i| i.1 > 1)).count();
                let on = under(&line, all[k].start);
                let offset = local(&line[on], all[k].start);
                if more == 0 {
                    line[on].attached.extend(self.clip(&all[k], &place, t.muted, Some(lane), offset).map(|e| e.text()));
                } else {
                    // Those that a transition brings together have a storyline of their own.
                    let from = rate.time_of_frame(all[k].start);
                    let mut own = Element { tag: "spine", attributes: format!(" lane=\"{}\" offset=\"{}\"", lane, time(offset)), ..Element::default() };
                    for cut in &all[k..=k + more] {
                        if let Some((_, n)) = cut.into.filter(|_| !own.settings.is_empty()) {
                            own.settings.push(self.passage(cut.start, n, rate, from));
                        }
                        own.settings.extend(self.clip(cut, &place, t.muted, None, rate.time_of_frame(cut.start) - from).map(|e| e.text()));
                    }
                    line[on].attached.push(own.text());
                }
                k += more + 1;
            }
        }
        let mut lane = 0;
        let gone: HashSet<*const Clip> = with.values().map(|c| std::ptr::from_ref(*c)).collect();
        for t in &s.audio {
            for layer in apart(t, rate) {
                let layer: Vec<Cut> = layer.into_iter().filter(|c| !gone.contains(&std::ptr::from_ref(c.clip))).collect();
                if layer.is_empty() {
                    continue;
                }
                lane -= 1;
                for cut in &layer {
                    let on = under(&line, cut.start);
                    let offset = local(&line[on], cut.start);
                    line[on].attached.extend(self.sound(cut, &place, t.muted, t.pan, lane, offset));
                }
            }
        }
        for m in &s.markers {
            let (at, to) = (frame(rate, m.at), frame(rate, m.at + m.lasts));
            let on = under(&line, at);
            let text = format!("<marker start=\"{}\" duration=\"{}\" value=\"{}\"/>", time(local(&line[on], at)), time(rate.time_of_frame((to - at).max(1))), escaped(&m.label));
            line[on].markers.push(text);
        }
        let sound = match s.sample_rate {
            Some(44_100) => "44.1k",
            Some(88_200) => "88.2k",
            Some(96_000) => "96k",
            _ => "48k",
        };
        let mut out = format!("<sequence format=\"{format}\" duration=\"{}\" tcStart=\"0s\" tcFormat=\"NDF\" audioLayout=\"stereo\" audioRate=\"{sound}\">\n    <spine>\n", time(rate.time_of_frame(end)));
        for (k, e) in line.iter().enumerate() {
            passages.get(&k).into_iter().for_each(|p| indented(&mut out, p, 2));
            indented(&mut out, &e.text(), 2);
        }
        out.push_str("    </spine>\n</sequence>");
        out
    }

    /// The transition of `n` frames around frame `at`, on a storyline that starts at `from`.
    fn passage(&mut self, at: i64, n: i64, rate: FrameRate, from: Time) -> String {
        let (picture, sound) = (self.effect("Cross Dissolve", DISSOLVE), self.effect("Audio Crossfade", CROSSFADE));
        format!(
            "<transition name=\"Cross Dissolve\" offset=\"{}\" duration=\"{}\">\n    <filter-video ref=\"{picture}\" name=\"Cross Dissolve\"/>\n    <filter-audio ref=\"{sound}\" name=\"Audio Crossfade\"/>\n</transition>",
            time(rate.time_of_frame(at - n / 2) - from),
            time(rate.time_of_frame(n))
        )
    }

    /// The clip `cut`, at `offset` on its storyline or on what it is attached to.
    fn clip(&mut self, cut: &Cut, place: &Place, hidden: bool, lane: Option<i64>, offset: Time) -> Option<Element> {
        let c = cut.clip;
        let rate = place.rate;
        let begin = rate.time_of_frame(cut.start) - c.start;
        let sound = place.with.get(&std::ptr::from_ref(c)).copied();
        let (tag, resource, way, size, sounds) = match &c.source {
            Source::File(i) => {
                let (id, m, f) = (self.asset(*i), &self.d.edit.media[*i], self.d.facts[*i].clone().unwrap_or_default());
                let way = if f.still { Way { start: Time::ZERO, map: Vec::new() } } else { way(cut, begin, rate, m.rate, m.length, begins(m.rate, &f)) };
                (if f.still { "video" } else { "asset-clip" }, id, way, m.size, f.sounds.clone())
            }
            Source::Sequence(i) => {
                let inside = &self.d.edit.sequences[*i];
                let name = escaped(&inside.name);
                let id = self.resource(format!("timeline {i}"), |w, id| {
                    let mut text = format!("<media id=\"{id}\" name=\"{name}\">\n");
                    indented(&mut text, &w.sequence(*i), 1);
                    text.push_str("</media>");
                    text
                });
                let length = inside.video.iter().chain(&inside.audio).flat_map(|t| &t.clips).map(Clip::end).max();
                ("ref-clip", id, way(cut, begin, rate, Some(rate), length, Time::ZERO), inside.size, vec![2])
            }
            Source::Titles(titles) => {
                let id = self.effect("Basic Title", WORDS);
                let mut e = Element { tag: "title", span: (cut.start, cut.end), ..Element::default() };
                e.attributes = self.attributes(&id, c, cut, rate, hidden, lane, offset, Time::ZERO);
                self.styles += 1;
                e.settings.extend(titles.first().map(|t| words(t, self.styles, place.size)));
                self.dressed(&mut e, cut, place, begin, place.size, None);
                return Some(e);
            }
            _ => return None,
        };
        let mut e = Element { tag, span: (cut.start, cut.end), local: way.start, ..Element::default() };
        e.attributes = self.attributes(&resource, c, cut, rate, hidden, lane, offset, way.start);
        let has_sound = !sounds.is_empty();
        if tag != "video" && has_sound && sound.is_none() {
            e.attributes.push_str(" srcEnable=\"video\"");
        }
        e.settings.extend(timed(&way));
        self.dressed(&mut e, cut, place, begin, size.unwrap_or(place.size), sound.filter(|_| has_sound));
        if let Some(s) = sound.filter(|_| has_sound) {
            e.after.extend(channels(s, &sounds));
        }
        Some(e)
    }

    #[allow(clippy::too_many_arguments)]
    fn attributes(&self, id: &str, c: &Clip, cut: &Cut, rate: FrameRate, hidden: bool, lane: Option<i64>, offset: Time, start: Time) -> String {
        let mut out = format!(" ref=\"{id}\"");
        if let Some(lane) = lane {
            let _ = write!(out, " lane=\"{lane}\"");
        }
        let _ = write!(out, " offset=\"{}\" name=\"{}\" start=\"{}\" duration=\"{}\"", time(offset), escaped(&c.name), time(start), time(rate.time_of_frame(cut.end - cut.start)));
        if hidden || c.off {
            out.push_str(" enabled=\"0\"");
        }
        out
    }

    /// The place, the size, the opacity of `cut`, and the volume of the sound that goes with it.
    fn dressed(&mut self, e: &mut Element, cut: &Cut, place: &Place, begin: Time, size: (u32, u32), sound: Option<&Clip>) {
        let c = cut.clip;
        let local = e.local;
        let when = |t: Time| time(local + t - begin);
        let (w, h) = (f64::from(size.0), f64::from(size.1));
        let (out_w, out_h) = (f64::from(place.size.0), f64::from(place.size.1));
        if c.crop.iter().any(|k| !k.is_empty()) {
            // Its sides are parts of the height, all four.
            let side = |n: usize| f64::from(c.crop[n].first().map_or(0.0, |k| k.1)) * if n % 2 == 0 { w / h } else { 1.0 };
            e.settings.push(format!("<adjust-crop mode=\"trim\">\n    <trim-rect left=\"{}\" top=\"{}\" right=\"{}\" bottom=\"{}\"/>\n</adjust-crop>", number_fine(side(0)), number_fine(side(1)), number_fine(side(2)), number_fine(side(3))));
        }
        let f = &c.framing;
        // What it shows is counted from the whole picture in the frame.
        let whole = if f.basis == Basis::Native && !f.is_plain() { (out_w / w).min(out_h / h) } else { 1.0 };
        let flip = c.fx.iter().find(|r| r.plugin == "rveg.flip_picture").map_or((1.0, 1.0), |r| {
            let side = |name: &str| if matches!(r.params.get(name), Some(ParamValue::Toggle(true))) { -1.0 } else { 1.0 };
            (side("horizontal"), side("vertical"))
        });
        let mut moves = Vec::new();
        let two = |v: (f64, f64)| format!("{} {}", number_fine(v.0), number_fine(v.1));
        let place_of = |v: (f64, f64)| (100.0 * v.0 * w / out_h, -100.0 * v.1 * h / out_h);
        moves.extend(set("position", &f.place, &when, |v| two(place_of(*v))));
        let scale = if f.scale.is_empty() && flip != (1.0, 1.0) { vec![(Time::ZERO, (1.0, 1.0), Curve::Linear)] } else { f.scale.clone() };
        moves.extend(set("scale", &scale, &when, |v| two((v.0 / whole * flip.0, v.1 / whole * flip.1))));
        moves.extend(set("rotation", &f.turn, &when, |v| number_fine(-v)));
        if !moves.is_empty() {
            e.settings.push(adjusted("adjust-transform", String::new(), &moves));
        }
        let edges = (cut.fade_in, cut.fade_out);
        let mode = blend(c.blend).filter(|m| *m != 0).map_or_else(String::new, |m| format!(" mode=\"{m}\""));
        let seen = faded("amount", &c.opacity, edges, "1", &when, |v| number(f64::from(*v)));
        if seen.is_some() || !mode.is_empty() {
            let seen = seen.unwrap_or(Setting { attribute: " amount=\"1\"".to_owned(), inside: None });
            e.settings.push(adjusted("adjust-blend", mode, &[seen]));
        }
        if let Some(s) = sound {
            let edges = if cut.into.is_some() || cut.fade_out.is_none() && c.fade_out.is_some() { (None, None) } else { (s.fade_in.as_ref(), s.fade_out.as_ref()) };
            e.settings.extend(faded("amount", &s.gain, edges, "0dB", &when, |v| decibels(*v)).map(|v| adjusted("adjust-volume", String::new(), &[v])));
        }
    }

    /// A sound of its own.
    fn sound(&mut self, cut: &Cut, place: &Place, hidden: bool, pan: f32, lane: i64, offset: Time) -> Option<String> {
        let c = cut.clip;
        let rate = place.rate;
        let begin = rate.time_of_frame(cut.start) - c.start;
        let (tag, id, way, sounds, film) = match &c.source {
            Source::File(i) => {
                let (id, m, f) = (self.asset(*i), &self.d.edit.media[*i], self.d.facts[*i].clone().unwrap_or_default());
                let own = m.rate.filter(|_| m.size.is_some());
                ("asset-clip", id, way(cut, begin, rate, own, m.length, begins(m.rate, &f)), f.sounds, m.size.is_some())
            }
            Source::Sequence(i) => {
                let inside = &self.d.edit.sequences[*i];
                let name = escaped(&inside.name);
                let id = self.resource(format!("timeline {i}"), |w, id| {
                    let mut text = format!("<media id=\"{id}\" name=\"{name}\">\n");
                    indented(&mut text, &w.sequence(*i), 1);
                    text.push_str("</media>");
                    text
                });
                ("ref-clip", id, way(cut, begin, rate, Some(rate), None, Time::ZERO), vec![2], true)
            }
            _ => return None,
        };
        let mut e = Element { tag, local: way.start, ..Element::default() };
        e.attributes = self.attributes(&id, c, cut, rate, hidden, Some(lane), offset, way.start);
        if film {
            e.attributes.push_str(" srcEnable=\"audio\"");
        }
        e.settings.extend(timed(&way));
        let when = |t: Time| time(way.start + t - begin);
        e.settings.extend(faded("amount", &c.gain, (cut.fade_in, cut.fade_out), "0dB", &when, |v| decibels(*v)).map(|v| adjusted("adjust-volume", String::new(), &[v])));
        if pan != 0.0 {
            e.settings.push(format!("<adjust-panner mode=\"1\" amount=\"{}\"/>", number(f64::from(pan) * 100.0)));
        }
        e.after.extend(channels(c, &sounds));
        Some(e.text())
    }
}

struct Place<'a> {
    rate: FrameRate,
    size: (u32, u32),
    with: &'a HashMap<*const Clip, &'a Clip>,
}

/// When a file starts by its own clock.
fn begins(rate: Option<FrameRate>, f: &Facts) -> Time {
    let own = rate_of(told(rate.unwrap_or(FrameRate::FPS_30)));
    f.timecode.as_deref().filter(|_| !f.still).and_then(|t| super::edl::start_of(t, own)).unwrap_or_default()
}

/// How `cut`, which starts `begin` after its clip does, goes through a media of this rate and length that
/// starts at `zero`.
fn way(cut: &Cut, begin: Time, out: FrameRate, rate: Option<FrameRate>, length: Option<Time>, zero: Time) -> Way {
    let c = cut.clip;
    let nearest = |t: Time| rate.map_or(t, |r| r.time_of_frame(((t.seconds() * r.fps() + 1e-3).floor() as i64).max(0)));
    let long = out.time_of_frame(cut.end - cut.start);
    let speed = match &c.pace {
        Pace::Steady(s) if (*s - 1.0).abs() < 1e-6 => return Way { start: zero + nearest(c.take + begin), map: Vec::new() },
        Pace::Steady(s) if s.abs() < 1e-4 => {
            // The same picture all along.
            let at = zero + nearest(c.take);
            return Way { start: Time::ZERO, map: vec![(Time::ZERO, at), (long, at)] };
        }
        Pace::Steady(s) => Some(*s),
        Pace::Changing(_) => None,
    };
    let from = match (&c.pace, speed) {
        (_, Some(s)) => c.take + begin.scale(s),
        _ => c.take,
    };
    // Its own time covers the whole media, for what is before and after the clip to be there too.
    let end = length.unwrap_or_else(|| from + long.scale(speed.unwrap_or(1.0).abs()));
    if let Some(s) = speed {
        let before = if s > 0.0 { from } else { end - from };
        let start = out.time_of_frame(((before.seconds() / s.abs() * out.fps() + 1e-6).floor() as i64).max(0));
        let first = (from - start.scale(s)).clamp(Time::ZERO, end.max(Time::ZERO));
        let last = if s > 0.0 { end } else { Time::ZERO };
        let stop = start + (last - from).scale(1.0 / s);
        return Way { start, map: vec![(Time::ZERO, zero + first), (stop.max(start + long), zero + last.max(Time::ZERO))] };
    }
    let Pace::Changing(keys) = &c.pace else { return Way { start: zero, map: Vec::new() } };
    let map = VelocityMap::new(Envelope::from_keys(keys.iter().map(|k| Keyframe::new(k.0, k.1, k.2))));
    let times: Vec<Time> = (0..=cut.end - cut.start).map(|k| begin + out.time_of_frame(k)).collect();
    let near = 0.2 / rate.unwrap_or(out).fps();
    let there = points(&times, |t| [c.take.seconds() + map.source_offset(t)], |a, b| (a[0] - b[0]).abs() / near);
    let first = map.velocity_at(begin);
    let at = |s: f64| Time::from_seconds(s.max(0.0));
    let lead = if first > 0.01 { out.time_of_frame((there[0].1[0].max(0.0) / first * out.fps()).floor() as i64) } else { Time::ZERO };
    let mut all = Vec::new();
    if lead > Time::ZERO {
        all.push((Time::ZERO, zero + at(there[0].1[0] - lead.seconds() * first)));
    }
    all.extend(there.iter().map(|k| (lead + k.0 - begin, zero + at(k.1[0]))));
    let (last, speed) = (all[all.len() - 1], map.velocity_at(times[times.len() - 1] - Time(1)));
    if let Some(end) = length.filter(|e| speed > 0.01 && zero + *e > last.1) {
        all.push((last.0 + (zero + end - last.1).scale(1.0 / speed), zero + end));
    }
    Way { start: lead, map: all }
}

fn timed(way: &Way) -> Option<String> {
    if way.map.is_empty() {
        return None;
    }
    let mut out = String::from("<timeMap>\n");
    for (t, v) in &way.map {
        let _ = writeln!(out, "    <timept time=\"{}\" value=\"{}\" interp=\"linear\"/>", time(*t), time(*v));
    }
    out.push_str("</timeMap>");
    Some(out)
}

/// The sound that a clip plays, among those of its file: all of them otherwise.
fn channels(c: &Clip, sounds: &[usize]) -> Option<String> {
    let (first, n) = c.channels?;
    let all: usize = sounds.iter().sum();
    if first == 0 && n >= all {
        return None;
    }
    let list: Vec<String> = (first + 1..=first + n).map(|k| k.to_string()).collect();
    Some(format!("<audio-channel-source srcCh=\"{}\" role=\"dialogue.dialogue-1\"/>", list.join(", ")))
}

fn decibels(gain: f32) -> String {
    if gain < 1.6e-5 { "-96dB".to_owned() } else { format!("{}dB", number(20.0 * f64::from(gain).log10())) }
}

/// A setting of something: what it is as a whole, and what is said apart when it moves.
struct Setting {
    attribute: String,
    inside: Option<String>,
}

fn adjusted(tag: &str, more: String, settings: &[Setting]) -> String {
    let attributes: String = settings.iter().map(|s| s.attribute.as_str()).collect();
    let inside: Vec<&String> = settings.iter().filter_map(|s| s.inside.as_ref()).collect();
    if inside.is_empty() {
        return format!("<{tag}{attributes}{more}/>");
    }
    let mut out = format!("<{tag}{attributes}{more}>\n");
    inside.iter().for_each(|text| indented(&mut out, text, 1));
    let _ = write!(out, "</{tag}>");
    out
}

fn points_of<T>(keys: &Keys<T>, when: &dyn Fn(Time) -> String, value: impl Fn(&T) -> String) -> String {
    let mut out = String::from("<keyframeAnimation>\n");
    for k in keys {
        let _ = writeln!(out, "    <keyframe time=\"{}\" value=\"{}\" curve=\"linear\"/>", when(k.0), value(&k.1));
    }
    out.push_str("</keyframeAnimation>");
    out
}

fn set<T>(name: &str, keys: &Keys<T>, when: &dyn Fn(Time) -> String, value: impl Fn(&T) -> String) -> Option<Setting> {
    let first = keys.first()?;
    if keys.len() == 1 {
        return Some(Setting { attribute: format!(" {name}=\"{}\"", value(&first.1)), inside: None });
    }
    let mut inside = format!("<param name=\"{name}\">\n");
    indented(&mut inside, &points_of(keys, when, value), 1);
    inside.push_str("</param>");
    Some(Setting { attribute: String::new(), inside: Some(inside) })
}

/// A setting with the fades at its edges; `None`: it is as usual all along.
fn faded<T>(name: &str, keys: &Keys<T>, edges: (Option<&Passage>, Option<&Passage>), usual: &str, when: &dyn Fn(Time) -> String, value: impl Fn(&T) -> String) -> Option<Setting> {
    let first = keys.first().map_or(usual.to_owned(), |k| value(&k.1));
    let edge = |tag: &str, p: Option<&Passage>| {
        p.filter(|p| p.length > Time::ZERO).map(|p| {
            let kind = match p.curve {
                Curve::Fast => "easeOut",
                Curve::Slow => "easeIn",
                Curve::Smooth | Curve::Sharp => "easeInOut",
                Curve::Linear | Curve::Hold => "linear",
                // Whether it starts and stops gently is all there is to say.
                Curve::Free(h) => match (h.leave()[1] < 0.5 * h.leave()[0], -h.arrive()[1] < 0.5 * (1.0 - h.arrive()[0])) {
                    (true, true) => "easeInOut",
                    (true, false) => "easeIn",
                    (false, true) => "easeOut",
                    (false, false) => "linear",
                },
            };
            format!("<{tag} type=\"{kind}\" duration=\"{}\"/>", time(p.length))
        })
    };
    let inside: Vec<String> = [edge("fadeIn", edges.0), edge("fadeOut", edges.1), (keys.len() > 1).then(|| points_of(keys, when, value))].into_iter().flatten().collect();
    if keys.is_empty() && inside.is_empty() {
        return None;
    }
    let text = (!inside.is_empty()).then(|| {
        let mut out = format!("<param name=\"{name}\" value=\"{first}\">\n");
        inside.iter().for_each(|text| indented(&mut out, text, 1));
        out.push_str("</param>");
        out
    });
    Some(Setting { attribute: format!(" {name}=\"{first}\""), inside: text })
}

fn words(t: &Title, n: usize, (w, h): (u32, u32)) -> String {
    let mut out = String::new();
    if t.place != (0.0, 0.0) {
        let _ = writeln!(out, "<param name=\"Position\" key=\"{PLACE}\" value=\"{} {}\"/>", number(f64::from(t.place.0) / 100.0 * f64::from(w)), number(-f64::from(t.place.1) / 100.0 * f64::from(h)));
    }
    let align = ["left", "center", "right"][t.align.min(2) as usize];
    let color: Vec<String> = t.color.iter().map(|v| number(f64::from(*v))).collect();
    // A line ends as in any text here.
    let said = escaped(&t.text).replace("&#13;", "&#10;");
    let _ = write!(
        out,
        "<text>\n    <text-style ref=\"ts{n}\">{said}</text-style>\n</text>\n<text-style-def id=\"ts{n}\">\n    <text-style font=\"{}\" fontSize=\"{}\" fontColor=\"{}\"{}{} alignment=\"{align}\"/>\n</text-style-def>",
        escaped(t.font.as_deref().unwrap_or("Helvetica")),
        number(f64::from(t.size) * 1080.0),
        color.join(" "),
        if t.weight >= 600 { " bold=\"1\"" } else { "" },
        if t.italic { " italic=\"1\"" } else { "" },
    );
    out
}
