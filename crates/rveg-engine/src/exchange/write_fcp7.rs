//! Writing the XML of Final Cut Pro 7 (`xmeml`), the way Premiere does: it is the one that Premiere,
//! Resolve and Vegas all open.
//!
//! What [`fcp7`](super::fcp7) says of how it counts holds here too. Next to a transition, a clip has
//! no edge of its own (−1), and its in and out points go as far as the transition does. A clip at
//! another speed is counted once slowed down or sped up, with the picture of its media that each of
//! its frames shows.

use std::collections::HashMap;
use std::fmt::Write;
use std::path::Path;

use rveg_core::{Curve, Envelope, FrameRate, Keyframe, Time, VelocityMap};

use super::build::Facts;
use super::describe::{Described, points};
use super::names;
use super::{Clip, Keys, Pace, Passage, Sequence, Source, Title, Track};
use crate::model::BlendMode;

/// Ticks of Premiere in a second.
const TICKS: f64 = 254_016_000_000.0;

/// The document of an edit.
pub fn write(d: &Described) -> String {
    let mut w = Writer { d, out: String::from("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<!DOCTYPE xmeml>\n"), deep: 0, clips: 0, ties: HashMap::new(), files: vec![false; d.edit.media.len()], sequences: vec![false; d.edit.sequences.len()] };
    w.open("xmeml version=\"4\"");
    w.sequence(d.edit.main);
    w.close("xmeml");
    w.out
}

/// A clip on its track, in frames of the sequence.
pub(super) struct Item<'a> {
    pub clip: &'a Clip,
    pub start: i64,
    pub end: i64,
    /// It starts, it ends under a transition.
    pub under: (bool, bool),
    /// By its identifier in the document, and its place among those of its track, from 1.
    pub id: usize,
    pub nth: usize,
}

/// Something on a track.
pub(super) enum Thing<'a> {
    Clip(Item<'a>),
    Passage { start: i64, end: i64, place: &'static str, passage: &'a Passage },
}

/// A track of the document: the two sides of a sound are on two of them.
struct Row<'a> {
    track: &'a Track,
    /// Which side, of how many.
    side: usize,
    sides: usize,
    things: Vec<Thing<'a>>,
}

impl<'a> Row<'a> {
    fn clips(&self) -> impl Iterator<Item = &Item<'a>> {
        self.things.iter().filter_map(|t| if let Thing::Clip(c) = t { Some(c) } else { None })
    }
}

/// What the clips that go together have in common: the number of their link, or that they are the
/// two sides of a clip that has none.
fn tie(c: &Clip) -> (bool, u64) {
    c.link.map_or((false, std::ptr::from_ref(c) as u64), |l| (true, l))
}

/// A clip among those that go together: whether it is a sound, its track, its identifier, its place there.
type Tie = (bool, usize, usize, usize);

struct Writer<'a> {
    d: &'a Described,
    out: String,
    deep: usize,
    clips: usize,
    /// The clips that go together, by [`tie`].
    ties: HashMap<(bool, u64), Vec<Tie>>,
    /// Those that are described already: they are only named afterwards.
    files: Vec<bool>,
    sequences: Vec<bool>,
}

/// The rate these files can say that is the nearest to `rate`: so many frames, or a thousandth less.
pub(super) fn told(rate: FrameRate) -> (u64, bool) {
    let fps = rate.fps();
    let (whole, less) = (fps.round().max(1.0), (fps * 1.001).round().max(1.0));
    if (less / 1.001 - fps).abs() < (whole - fps).abs() { (less as u64, true) } else { (whole as u64, false) }
}

pub(super) fn rate_of((base, less): (u64, bool)) -> FrameRate {
    if less { FrameRate::reduced(base * 1000, 1001) } else { FrameRate::reduced(base, 1) }.unwrap_or(FrameRate::FPS_30)
}

/// A number, without useless zeros.
fn number(x: f64) -> String {
    let text = format!("{x:.4}");
    let text = text.trim_end_matches('0').trim_end_matches('.');
    if text == "-0" { "0".to_owned() } else { text.to_owned() }
}

fn escaped(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            // A line ends as in the texts of that program.
            '\n' => out.push_str("&#13;"),
            // No XML may hold them.
            c if (c as u32) < 0x20 && c != '\t' || matches!(c, '\u{fffe}' | '\u{ffff}') => {}
            c => out.push(c),
        }
    }
    out
}

/// Where a file is, as a URL.
pub fn url(path: &Path) -> String {
    let text = path.to_string_lossy();
    let text = text.strip_prefix(r"\\?\").unwrap_or(&text).replace('\\', "/");
    let mut out = String::from("file://localhost");
    if !text.starts_with('/') {
        out.push('/');
    }
    for b in text.bytes() {
        if b.is_ascii_alphanumeric() || b"/-_.~()!',".contains(&b) { out.push(b as char) } else { let _ = write!(out, "%{b:02x}"); }
    }
    out
}

impl<'a> Writer<'a> {
    fn line(&mut self, text: &str) {
        self.out.extend(std::iter::repeat_n('\t', self.deep));
        self.out.push_str(text);
        self.out.push('\n');
    }

    /// `tag`: with its attributes.
    fn open(&mut self, tag: &str) {
        self.line(&format!("<{tag}>"));
        self.deep += 1;
    }

    fn close(&mut self, name: &str) {
        self.deep -= 1;
        self.line(&format!("</{name}>"));
    }

    fn leaf(&mut self, name: &str, value: &str) {
        self.line(&format!("<{name}>{}</{name}>", escaped(value)));
    }

    fn whole(&mut self, name: &str, value: i64) {
        self.line(&format!("<{name}>{value}</{name}>"));
    }

    fn rate(&mut self, (base, less): (u64, bool)) {
        self.open("rate");
        self.leaf("timebase", &base.to_string());
        self.leaf("ntsc", if less { "TRUE" } else { "FALSE" });
        self.close("rate");
    }

    fn sequence(&mut self, at: usize) {
        self.sequences[at] = true;
        let d = self.d;
        let s = &d.edit.sequences[at];
        let own = told(s.rate.unwrap_or(FrameRate::FPS_30));
        let rate = rate_of(own);
        let mut video: Vec<Row> = s.video.iter().rev().map(|t| Row { track: t, side: 0, sides: 1, things: laid(t, rate, &mut self.clips) }).collect();
        video.retain(|r| !r.things.is_empty());
        let mut audio = Vec::new();
        for track in &s.audio {
            // Those of another timeline have two sides, as all that is mixed.
            let two = track.clips.iter().any(|c| c.channels.is_none_or(|c| c.1 == 2));
            for side in 0..if two { 2 } else { 1 } {
                let mut things = laid(track, rate, &mut self.clips);
                if side == 1 {
                    drop_single(&mut things);
                }
                audio.push(Row { track, side, sides: if two { 2 } else { 1 }, things });
            }
        }
        let mut ties: HashMap<_, Vec<_>> = HashMap::new();
        for (sound, rows) in [(false, &video), (true, &audio)] {
            for (n, row) in rows.iter().enumerate() {
                row.clips().for_each(|i| ties.entry(tie(i.clip)).or_default().push((sound, n + 1, i.id, i.nth)));
            }
        }
        // Those of the timeline it is in come back afterwards.
        let outer = std::mem::replace(&mut self.ties, ties);
        let end = video.iter().chain(&audio).flat_map(Row::clips).map(|c| c.end).max().unwrap_or(0);
        self.open(&format!("sequence id=\"sequence-{}\" explodedTracks=\"true\"", at + 1));
        self.whole("duration", end);
        self.rate(own);
        self.leaf("name", &s.name);
        self.open("media");
        self.open("video");
        self.open("format");
        self.picture_format(s.size.unwrap_or((1920, 1080)), Some(own));
        self.close("format");
        for (n, row) in video.iter().enumerate() {
            let named = if row.track.name.is_empty() { String::new() } else { format!(" MZ.TrackName=\"{}\"", escaped(&row.track.name)) };
            self.open(&format!("track TL.SQTrackShy=\"0\" TL.SQTrackExpandedHeight=\"25\" TL.SQTrackExpanded=\"0\" MZ.TrackTargeted=\"{}\"{named}", u8::from(n == 0)));
            self.things(row, s, own, false);
            self.leaf("enabled", if row.track.muted { "FALSE" } else { "TRUE" });
            self.leaf("locked", "FALSE");
            self.close("track");
        }
        self.close("video");
        self.open("audio");
        self.leaf("numOutputChannels", "2");
        self.open("format");
        self.sound_format(s.sample_rate.unwrap_or(48_000));
        self.close("format");
        self.open("outputs");
        for n in 1..=2 {
            self.open("group");
            self.whole("index", n);
            self.leaf("numchannels", "1");
            self.leaf("downmix", "0");
            self.open("channel");
            self.whole("index", n);
            self.close("channel");
            self.close("group");
        }
        self.close("outputs");
        for (n, row) in audio.iter().enumerate() {
            let named = if row.track.name.is_empty() { String::new() } else { format!(" MZ.TrackName=\"{}\"", escaped(&row.track.name)) };
            let pan = number(f64::from(row.track.pan + 1.0) / 2.0);
            let kind = if row.sides == 2 { "Stereo" } else { "Mono" };
            self.open(&format!(
                "track TL.SQTrackAudioKeyframeStyle=\"0\" TL.SQTrackShy=\"0\" TL.SQTrackExpandedHeight=\"25\" TL.SQTrackExpanded=\"0\" MZ.TrackTargeted=\"{}\" PannerCurrentValue=\"{pan}\" PannerIsInverted=\"true\" PannerStartKeyframe=\"-91445760000000000,{pan},0,0,0,0,0,0\" PannerName=\"{}\" currentExplodedTrackIndex=\"{}\" totalExplodedTrackCount=\"{}\" premiereTrackType=\"{kind}\"{named}",
                u8::from(n < row.sides),
                if row.sides == 2 { "Balance" } else { "Pan" },
                row.side,
                row.sides
            ));
            self.things(row, s, own, true);
            self.leaf("enabled", if row.track.muted { "FALSE" } else { "TRUE" });
            self.leaf("locked", "FALSE");
            self.whole("outputchannelindex", row.side as i64 + 1);
            self.close("track");
        }
        self.close("audio");
        self.close("media");
        self.timecode(own, None);
        for (time, label) in &s.markers {
            self.open("marker");
            self.leaf("comment", "");
            self.leaf("name", label);
            self.whole("in", frame(rate, *time));
            self.leaf("out", "-1");
            self.close("marker");
        }
        self.close("sequence");
        self.ties = outer;
    }

    /// The timecode of a sequence, or that of a file.
    fn timecode(&mut self, rate: (u64, bool), start: Option<&str>) {
        let start = start.unwrap_or("00:00:00:00");
        let own = rate_of(rate);
        self.open("timecode");
        self.rate(rate);
        self.leaf("string", start);
        self.whole("frame", super::edl::start_of(start, own).map_or(0, |t| frame(own, t)));
        self.leaf("displayformat", if start.contains(';') { "DF" } else { "NDF" });
        self.close("timecode");
    }

    fn picture_format(&mut self, size: (u32, u32), rate: Option<(u64, bool)>) {
        self.open("samplecharacteristics");
        if let Some(rate) = rate {
            self.rate(rate);
        }
        self.whole("width", size.0.into());
        self.whole("height", size.1.into());
        self.leaf("anamorphic", "FALSE");
        self.leaf("pixelaspectratio", "square");
        self.leaf("fielddominance", "none");
        self.close("samplecharacteristics");
    }

    fn sound_format(&mut self, rate: u32) {
        self.open("samplecharacteristics");
        self.leaf("depth", "16");
        self.whole("samplerate", rate.into());
        self.close("samplecharacteristics");
    }

    fn things(&mut self, row: &Row<'a>, s: &'a Sequence, own: (u64, bool), sound: bool) {
        for thing in &row.things {
            match thing {
                Thing::Passage { start, end, place, passage } => self.passage((*start, *end), place, passage, own, sound),
                Thing::Clip(item) => self.clip(item, row, s, own, sound),
            }
        }
    }

    fn passage(&mut self, (start, end): (i64, i64), place: &str, p: &Passage, own: (u64, bool), sound: bool) {
        self.open("transitionitem");
        self.whole("start", start);
        self.whole("end", end);
        self.leaf("alignment", place);
        self.rate(own);
        self.open("effect");
        if sound {
            // At the same power for two different sounds, or at the same level.
            let even = p.curve != if place == "end-black" { Curve::Slow } else { Curve::Fast };
            self.leaf("name", if even { "Cross Fade ( 0dB)" } else { "Cross Fade (+3dB)" });
            self.leaf("effectid", if even { "KGAudioTransCrossFade0dB" } else { "KGAudioTransCrossFade3dB" });
            self.leaf("effecttype", "transition");
            self.leaf("mediatype", "audio");
        } else {
            let (name, family) = p.look.as_ref().and_then(names::said).unwrap_or(names::DISSOLVE);
            self.leaf("name", name);
            self.leaf("effectid", name);
            self.leaf("effectcategory", family);
            self.leaf("effecttype", "transition");
            self.leaf("mediatype", "video");
            self.whole("wipecode", p.look.as_ref().and_then(names::wipe_code).unwrap_or(0).into());
            self.leaf("wipeaccuracy", "100");
            self.leaf("startratio", "0");
            self.leaf("endratio", "1");
            self.leaf("reverse", "FALSE");
        }
        self.close("effect");
        self.close("transitionitem");
    }

    fn clip(&mut self, item: &Item<'a>, row: &Row<'a>, s: &'a Sequence, own: (u64, bool), sound: bool) {
        let c = item.clip;
        let d = self.d;
        let file = if let Source::File(i) = c.source { Some((i, &d.edit.media[i], d.facts[i].as_ref())) } else { None };
        let still = file.is_some_and(|f| f.2.is_some_and(|f| f.still));
        let rate = file.and_then(|f| f.1.rate).map_or(own, told);
        let length = match &c.source {
            Source::File(i) => d.edit.media[*i].length,
            Source::Sequence(i) => {
                let inside = &d.edit.sequences[*i];
                inside.video.iter().chain(&inside.audio).flat_map(|t| &t.clips).map(Clip::end).max()
            }
            _ => None,
        };
        let way = Way::of(c, (item.start, item.end), rate_of(own), rate_of(rate), length.filter(|_| !still), still || file.is_none() && !matches!(c.source, Source::Sequence(_)));
        let drawn = matches!(c.source, Source::Color(_) | Source::Titles(_));
        let tag = if drawn { "generatoritem" } else { "clipitem" };
        let kind = if !sound {
            String::new()
        } else {
            format!(" premiereChannelType=\"{}\"", if c.channels.is_none_or(|c| c.1 == 2) { "stereo" } else { "mono" })
        };
        self.open(&format!("{tag} id=\"clipitem-{}\"{kind}", item.id));
        match c.source {
            Source::File(i) => self.leaf("masterclipid", &format!("masterclip-{}", i + 1)),
            Source::Sequence(i) => self.leaf("masterclipid", &format!("masterclip-{}", d.edit.media.len() + i + 1)),
            _ => {}
        }
        self.leaf("name", &c.name);
        self.leaf("enabled", if c.off { "FALSE" } else { "TRUE" });
        self.whole("duration", way.duration);
        if !drawn {
            self.rate(rate);
        }
        self.whole("start", if item.under.0 { -1 } else { item.start });
        self.whole("end", if item.under.1 { -1 } else { item.end });
        self.whole("in", way.from);
        self.whole("out", way.to);
        if drawn {
            self.rate(rate);
        } else {
            self.leaf("pproTicksIn", &format!("{:.0}", way.ticks.0));
            self.leaf("pproTicksOut", &format!("{:.0}", way.ticks.1));
        }
        if !sound {
            if still {
                self.leaf("stillframe", "TRUE");
            }
            self.leaf("alphatype", if drawn { "straight" } else { "none" });
            self.leaf("pixelaspectratio", "square");
            self.leaf("anamorphic", "FALSE");
        }
        match &c.source {
            Source::File(i) => self.file(*i, s),
            Source::Sequence(i) if self.sequences[*i] => self.line(&format!("<sequence id=\"sequence-{}\"/>", i + 1)),
            Source::Sequence(i) => self.sequence(*i),
            Source::Color(color) => self.color(*color),
            Source::Titles(titles) => titles.first().into_iter().for_each(|t| self.title(t)),
            Source::Adjustment | Source::Unknown(_) => {}
        }
        if !sound {
            if c.blend != BlendMode::SourceAlpha {
                self.leaf("compositemode", names::blend_said(c.blend));
            }
        } else if let Some((first, _)) = c.channels {
            self.open("sourcetrack");
            self.leaf("mediatype", "audio");
            self.whole("trackindex", (first + row.side) as i64 + 1);
            self.close("sourcetrack");
        }
        self.settings(c, &way, rate_of(rate), sound);
        self.links(c);
        self.close(tag);
    }

    /// The clips that go with this one, itself among them.
    fn links(&mut self, c: &Clip) {
        let with = self.ties.get(&tie(c)).filter(|w| w.len() > 1).cloned();
        for (sound, track, id, nth) in with.into_iter().flatten() {
            self.open("link");
            self.leaf("linkclipref", &format!("clipitem-{id}"));
            self.leaf("mediatype", if sound { "audio" } else { "video" });
            self.whole("trackindex", track as i64);
            self.whole("clipindex", nth as i64);
            if sound {
                self.leaf("groupindex", "1");
            }
            self.close("link");
        }
    }

    fn file(&mut self, i: usize, s: &Sequence) {
        if std::mem::replace(&mut self.files[i], true) {
            return self.line(&format!("<file id=\"file-{}\"/>", i + 1));
        }
        let (m, nothing) = (&self.d.edit.media[i], Facts::default());
        let f = self.d.facts[i].as_ref().unwrap_or(&nothing);
        let rate = told(m.rate.or(s.rate).unwrap_or(FrameRate::FPS_30));
        self.open(&format!("file id=\"file-{}\"", i + 1));
        let name = m.path.file_name().map_or_else(|| m.name.clone(), |n| n.to_string_lossy().into_owned());
        self.leaf("name", &name);
        self.leaf("pathurl", &url(&m.path));
        self.rate(rate);
        if let Some(length) = m.length {
            self.whole("duration", frame(rate_of(rate), length));
        }
        if !f.still {
            self.timecode(rate, f.timecode.as_deref());
        }
        self.open("media");
        if let Some(size) = m.size {
            self.open("video");
            self.picture_format(size, Some(rate));
            self.close("video");
        }
        for channels in &f.sounds {
            self.open("audio");
            self.sound_format(s.sample_rate.unwrap_or(48_000));
            self.whole("channelcount", *channels as i64);
            self.close("audio");
        }
        self.close("media");
        self.close("file");
    }

    fn effect(&mut self, name: &str, id: &str, [category, kind, media]: [&str; 3]) {
        self.open("effect");
        self.leaf("name", name);
        self.leaf("effectid", id);
        self.leaf("effectcategory", category);
        self.leaf("effecttype", kind);
        self.leaf("mediatype", media);
    }

    fn parameter(&mut self, id: &str, name: &str, bounds: Option<(f64, f64)>, value: impl FnOnce(&mut Self)) {
        self.open("parameter authoringApp=\"PremierePro\"");
        self.leaf("parameterid", id);
        self.leaf("name", name);
        if let Some((least, most)) = bounds {
            self.leaf("valuemin", &number(least));
            self.leaf("valuemax", &number(most));
        }
        value(self);
        self.close("parameter");
    }

    fn color(&mut self, color: [f32; 4]) {
        self.effect("Color", "Color", ["Matte", "generator", "video"]);
        self.parameter("fillcolor", "Color", None, |w| w.color_value(color));
        self.close("effect");
    }

    fn color_value(&mut self, color: [f32; 4]) {
        self.open("value");
        self.leaf("alpha", "255");
        for (name, v) in ["red", "green", "blue"].into_iter().zip(color) {
            self.whole(name, (v.clamp(0.0, 1.0) * 255.0).round() as i64);
        }
        self.close("value");
    }

    fn title(&mut self, t: &Title) {
        self.effect("Text", "Text", ["Text", "generator", "video"]);
        self.parameter("str", "Text", None, |w| w.leaf("value", &t.text));
        self.parameter("fontname", "Font", None, |w| w.leaf("value", t.font.as_deref().unwrap_or("Arial")));
        self.parameter("fontsize", "Size", Some((0.0, 1000.0)), |w| w.leaf("value", &number(f64::from(t.size) * 480.0)));
        self.parameter("fontstyle", "Style", Some((1.0, 4.0)), |w| w.whole("value", 1 + i64::from(t.bold) + 2 * i64::from(t.italic)));
        self.parameter("fontalign", "Alignment", Some((1.0, 3.0)), |w| w.whole("value", i64::from(t.align) + 1));
        self.parameter("fontcolor", "Font Color", None, |w| w.color_value(t.color));
        self.parameter("origin", "Origin", None, |w| w.pair("value", (f64::from(t.place.0) / 100.0, f64::from(t.place.1) / 100.0)));
        self.close("effect");
    }

    fn pair(&mut self, name: &str, (x, y): (f64, f64)) {
        self.open(name);
        self.line(&format!("<horiz>{}</horiz>", number_fine(x)));
        self.line(&format!("<vert>{}</vert>", number_fine(y)));
        self.close(name);
    }

    /// The speed, the place, the opacity or the volume of a clip.
    fn settings(&mut self, c: &Clip, way: &Way, rate: FrameRate, sound: bool) {
        // The points count from the beginning of the media, as its in point does.
        let when = |t: Time| way.from + ((t.seconds() - way.late) * rate.fps()).round() as i64;
        if let Some(remap) = &way.remap {
            self.open("filter");
            self.effect("Time Remap", "timeremap", ["motion", "motion", if sound { "audio" } else { "video" }]);
            self.parameter("variablespeed", "variablespeed", Some((0.0, 1.0)), |w| w.whole("value", remap.varies.into()));
            self.parameter("speed", "speed", Some((-100_000.0, 100_000.0)), |w| w.leaf("value", &number(remap.speed)));
            self.parameter("reverse", "reverse", None, |w| w.leaf("value", if remap.reverse { "TRUE" } else { "FALSE" }));
            self.parameter("frameblending", "frameblending", None, |w| w.leaf("value", "FALSE"));
            let most = remap.graph.iter().map(|k| k.1).fold(0.0, f64::max);
            self.parameter("graphdict", "graphdict", Some((0.0, most)), |w| {
                w.leaf("value", "0");
                for (when, value, mark) in &remap.graph {
                    w.open("keyframe");
                    w.whole("when", *when);
                    w.leaf("value", &number(*value));
                    if let Some(mark) = mark {
                        w.leaf("speedvirtualkf", "TRUE");
                        w.leaf(mark, "TRUE");
                    }
                    w.close("keyframe");
                }
                w.open("interpolation");
                w.leaf("name", "FCPCurve");
                w.close("interpolation");
            });
            self.close("effect");
            self.close("filter");
        }
        if sound {
            if !c.gain.is_empty() {
                self.open("filter");
                self.effect("Audio Levels", "audiolevels", ["audiolevels", "audiolevels", "audio"]);
                self.keyed("level", "Level", Some((0.0, 3.98109)), &c.gain, when, |w, v| w.leaf("value", &number(f64::from(*v))));
                self.close("effect");
                self.close("filter");
            }
            return;
        }
        for fx in &c.fx {
            // Its own effects have the names of what they do.
            let on = |name: &str| matches!(fx.params.get(name), Some(rveg_core::ParamValue::Toggle(true)));
            for name in [("horizontal", "Horizontal Flip"), ("vertical", "Vertical Flip")].into_iter().filter(|n| on(n.0)).map(|n| n.1) {
                self.open("filter");
                self.effect(name, name, ["Transform", "filter", "video"]);
                self.close("effect");
                self.close("filter");
            }
        }
        if c.crop.iter().any(|k| !k.is_empty()) {
            self.open("filter");
            self.effect("Crop", "crop", ["motion", "motion", "video"]);
            for (name, side) in [("left", 0), ("right", 2), ("top", 1), ("bottom", 3)] {
                let nothing = vec![(Time::ZERO, 0.0, Curve::Linear)];
                let keys = if c.crop[side].is_empty() { &nothing } else { &c.crop[side] };
                self.keyed(name, name, Some((0.0, 100.0)), keys, when, |w, v| w.leaf("value", &number(f64::from(*v))));
            }
            self.close("effect");
            self.close("filter");
        }
        let f = &c.framing;
        if !(f.scale.is_empty() && f.place.is_empty() && f.turn.is_empty()) {
            self.open("filter");
            self.effect("Basic Motion", "basic", ["motion", "motion", "video"]);
            let scale = if f.scale.is_empty() { vec![(Time::ZERO, (1.0, 1.0), Curve::Linear)] } else { f.scale.clone() };
            // One number for both ways: the larger, that leaves no hole.
            self.keyed("scale", "Scale", Some((0.0, 1000.0)), &scale, when, |w, v| w.leaf("value", &number(100.0 * v.0.max(v.1))));
            let turn = if f.turn.is_empty() { vec![(Time::ZERO, 0.0, Curve::Linear)] } else { f.turn.clone() };
            self.keyed("rotation", "Rotation", Some((-8640.0, 8640.0)), &turn, when, |w, v| w.leaf("value", &number(*v)));
            let place = if f.place.is_empty() { vec![(Time::ZERO, (0.0, 0.0), Curve::Linear)] } else { f.place.clone() };
            self.keyed("center", "Center", None, &place, when, |w, v| w.pair("value", *v));
            self.parameter("centerOffset", "Anchor Point", None, |w| w.pair("value", (0.0, 0.0)));
            self.close("effect");
            self.close("filter");
        }
        if !c.opacity.is_empty() {
            self.open("filter");
            self.effect("Opacity", "opacity", ["motion", "motion", "video"]);
            self.keyed("opacity", "opacity", Some((0.0, 100.0)), &c.opacity, when, |w, v| w.leaf("value", &number(100.0 * f64::from(*v))));
            self.close("effect");
            self.close("filter");
        }
    }

    /// A setting, with its points when it moves.
    fn keyed<T>(&mut self, id: &str, name: &str, bounds: Option<(f64, f64)>, keys: &Keys<T>, when: impl Fn(Time) -> i64, value: impl Fn(&mut Self, &T)) {
        self.parameter(id, name, bounds, |w| {
            value(w, &keys[0].1);
            if keys.len() < 2 {
                return;
            }
            let mut last = None;
            for k in keys {
                let at = when(k.0);
                // Two points in the same picture are one.
                if at < 0 || last.replace(at) == Some(at) {
                    continue;
                }
                w.open("keyframe");
                w.whole("when", at);
                value(w, &k.1);
                w.close("keyframe");
            }
        });
    }
}

/// A place, that a small part of a large picture may count for.
fn number_fine(x: f64) -> String {
    let text = format!("{x:.6}");
    let text = text.trim_end_matches('0').trim_end_matches('.');
    if text == "-0" { "0".to_owned() } else { text.to_owned() }
}

pub(super) fn frame(rate: FrameRate, t: Time) -> i64 {
    (t.seconds() * rate.fps()).round() as i64
}

/// The clips of a track in frames, with the transitions between them and at their edges.
pub(super) fn laid<'a>(track: &'a Track, rate: FrameRate, ids: &mut usize) -> Vec<Thing<'a>> {
    let mut items: Vec<Item> = Vec::with_capacity(track.clips.len());
    for clip in track.clips.iter().filter(|c| !matches!(c.source, Source::Adjustment | Source::Unknown(_))) {
        let (mut start, end) = (frame(rate, clip.start).max(0), frame(rate, clip.end()));
        if let Some(last) = items.last() {
            start = start.max(last.start + 1);
        }
        // Less than a frame.
        if end <= start {
            continue;
        }
        *ids += 1;
        items.push(Item { clip, start, end, under: (false, false), id: *ids, nth: items.len() + 1 });
    }
    let mut out = Vec::with_capacity(2 * items.len());
    let edges: Vec<(i64, i64)> = items.iter().map(|i| (i.start, i.end)).collect();
    for (k, mut item) in items.into_iter().enumerate() {
        let clip = item.clip;
        let (before, after) = (k.checked_sub(1).map(|b| edges[b]), edges.get(k + 1));
        // The part that is its own: what no transition with a neighbor holds.
        let from = before.map_or(item.start, |b| b.1.clamp(item.start, item.end));
        let to = after.map_or(item.end, |a| a.0.clamp(item.start, item.end));
        let mut free = (from, to);
        let length = |p: &Passage| frame(rate, p.length);
        match (&clip.into, &clip.fade_in) {
            (Some(passage), _) if from > item.start => {
                item.under.0 = true;
                out.push(Thing::Passage { start: item.start, end: from, place: "center", passage });
            }
            (_, Some(passage)) if length(passage) > 0 && free.0 == item.start => {
                let end = (item.start + length(passage)).min(free.1);
                if end > item.start {
                    (item.under.0, free.0) = (true, end);
                    out.push(Thing::Passage { start: item.start, end, place: "start-black", passage });
                }
            }
            _ => {}
        }
        item.under.1 = to < item.end;
        let mut leaving = None;
        if to == item.end && let Some(passage) = clip.fade_out.as_ref().filter(|p| length(p) > 0) {
            let start = (item.end - length(passage)).max(free.0);
            if start < item.end {
                item.under.1 = true;
                leaving = Some(Thing::Passage { start, end: item.end, place: "end-black", passage });
            }
        }
        out.push(Thing::Clip(item));
        out.extend(leaving);
    }
    out
}

/// Takes away the clips that have one side only, with the transitions beside them, from the track of
/// the second sides.
fn drop_single(things: &mut Vec<Thing>) {
    let single = |t: &Thing| matches!(t, Thing::Clip(i) if i.clip.channels.is_some_and(|c| c.1 == 1));
    let gone: Vec<bool> = things.iter().map(single).collect();
    let mut k = 0;
    let mut nth = 0;
    things.retain_mut(|t| {
        let here = k;
        k += 1;
        match t {
            Thing::Clip(i) => {
                nth += usize::from(!gone[here]);
                i.nth = nth;
                !gone[here]
            }
            // It stays with a clip that is there on one side of it.
            Thing::Passage { .. } => ![here.checked_sub(1), Some(here + 1)].into_iter().flatten().any(|n| gone.get(n) == Some(&true)),
        }
    });
}

/// How a clip goes through its media, in frames of its media.
struct Way {
    from: i64,
    to: i64,
    duration: i64,
    ticks: (f64, f64),
    /// How much later than the clip its first frame is, in seconds: its edges are brought to the
    /// nearest frame.
    late: f64,
    remap: Option<Remap>,
}

struct Remap {
    /// Percent.
    speed: f64,
    reverse: bool,
    varies: bool,
    /// The frame of the media at each frame of the clip, and what the point is there for.
    graph: Vec<(i64, f64, Option<&'static str>)>,
}

impl Way {
    /// `own`: the rate of the sequence; `rate`: that of the clip; `endless`: it is the same picture
    /// at every instant.
    fn of(c: &Clip, (start, end): (i64, i64), own: FrameRate, rate: FrameRate, length: Option<Time>, endless: bool) -> Way {
        let fps = rate.fps();
        let late = start as f64 / own.fps() - c.start.seconds();
        let long = (((end - start) as f64 / own.fps() * fps).round() as i64).max(1);
        let ticks = |a: f64, b: i64| (a * TICKS, (a + (b as f64) / fps) * TICKS);
        let whole = length.map(|l| frame(rate, l).max(1));
        if endless {
            return Way { from: 0, to: long, duration: long, ticks: ticks(0.0, long), late, remap: None };
        }
        let take = c.take.seconds();
        let plain = |first: f64| {
            let from = (first * fps).round().max(0.0) as i64;
            let to = whole.map_or(from + long, |w| (from + long).min(w)).max(from + 1);
            Way { from, to, duration: whole.unwrap_or(to), ticks: ticks(first.max(0.0), to - from), late, remap: None }
        };
        let speed = match &c.pace {
            Pace::Steady(s) if (s - 1.0).abs() < 1e-6 => return plain(take + late),
            Pace::Steady(s) if s.abs() >= 1e-4 => *s,
            Pace::Steady(_) => {
                // The same picture all along.
                let at = (take * fps + 1e-3).floor().max(0.0);
                let graph = vec![(0, at, Some("speedkfin")), (long, at, Some("speedkfout"))];
                return Way { from: 0, to: long, duration: long, ticks: ticks(0.0, long), late, remap: Some(Remap { speed: 0.0, reverse: false, varies: true, graph }) };
            }
            Pace::Changing(keys) => return Way::changing(keys, take, late, long, rate, whole),
        };
        let slow = speed.abs();
        // Backward, it is counted from the end of the media.
        let all = whole.map_or_else(|| take * fps + if speed > 0.0 { long as f64 * slow } else { 0.0 }, |w| w as f64);
        let first = if speed > 0.0 { (take + late * speed) * fps / slow } else { (all - (take + late * speed) * fps) / slow };
        let from = first.round().max(0.0) as i64;
        let duration = ((all / slow).round() as i64).max(1);
        let to = (from + long).min(duration.max(from + 1));
        let at = |w: i64| if speed > 0.0 { w as f64 * slow } else { all - w as f64 * slow };
        let mut graph = Vec::new();
        if from > 0 {
            graph.push((0, at(0), Some("speedkfstart")));
        }
        graph.push((from, at(from), Some("speedkfin")));
        graph.push((to, at(to), Some("speedkfout")));
        if duration > to {
            graph.push((duration, at(duration).max(0.0), Some("speedkfend")));
        }
        Way { from, to, duration: duration.max(to), ticks: ticks(from as f64 / fps, to - from), late, remap: Some(Remap { speed: 100.0 * slow, reverse: speed < 0.0, varies: false, graph }) }
    }

    /// The same for speeds that change: the pictures it shows are given by points close enough for
    /// the way between them to be straight.
    fn changing(keys: &Keys<f64>, take: f64, late: f64, long: i64, rate: FrameRate, whole: Option<i64>) -> Way {
        let fps = rate.fps();
        let map = VelocityMap::new(Envelope::from_keys(keys.iter().map(|(t, v, c)| Keyframe::new(*t, *v, *c))));
        let first = map.velocity_at(Time::ZERO);
        // Backward, `take` is the end of the picture shown.
        let zero = take * fps - if first < 0.0 { 0.01 } else { 0.0 };
        let most = whole.map_or(f64::MAX, |w| w as f64);
        let at = |t: Time| (zero + fps * map.source_offset(t)).clamp(0.0, most);
        let local = |w: i64| Time::from_seconds(w as f64 / fps + late);
        let times: Vec<Time> = (0..=long).map(local).collect();
        let kept = points(&times, |t| [at(t)], |a, b| (a[0] - b[0]).abs() / 0.1);
        let frame_of = |t: Time| ((t.seconds() - late) * fps).round() as i64;
        // What there is of the media before it goes at its first speed, as in the whole of a clip.
        let start = kept[0].1[0];
        let from = if first > 0.05 { (start / first).round() as i64 } else { 0 };
        let mut graph: Vec<(i64, f64, Option<&'static str>)> = Vec::new();
        if from > 0 {
            graph.push((0, 0.0, Some("speedkfstart")));
        }
        graph.extend(kept.iter().map(|(t, [v])| (from + frame_of(*t), *v, None)));
        if kept.len() == 1 {
            graph.push((from + long, at(local(long)), None));
        }
        let n = graph.len();
        graph[usize::from(from > 0)].2 = Some("speedkfin");
        graph[n - 1].2 = Some("speedkfout");
        let (to, end) = (from + long, graph[n - 1].1);
        let last = map.velocity_at(local(long));
        let mut duration = to;
        if let Some(w) = whole.map(|w| w as f64).filter(|w| last > 0.05 && *w > end + last) {
            duration = to + ((w - end) / last).round() as i64;
            graph.push((duration, w, Some("speedkfend")));
        }
        let mean = 100.0 * (end - start).abs() / long as f64;
        let ticks = (from as f64 / fps * TICKS, to as f64 / fps * TICKS);
        Way { from, to, duration, ticks, late, remap: Some(Remap { speed: mean, reverse: false, varies: true, graph }) }
    }
}
