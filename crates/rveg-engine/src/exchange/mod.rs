//! Opening the edits of other programs, and writing ours for them, in the files they exchange: the
//! XML of Final Cut Pro 7 (Premiere, Resolve and Vegas write it), that of Final Cut Pro
//! (`.fcpxml`), edit decision lists (`.edl`) and the text list of Vegas (`.txt`).
//!
//! Each format is read into the same description ([`Edit`]), which only says what these files can
//! say: tracks, clips, where they come from, their speed, their frame, their fades, their volume.
//! It then becomes a project ([`build`]). The effects of each program are its own: they are left
//! out, and what was is said ([`Report`]).
//!
//! The other way round, a project becomes the same description ([`describe`]), which is written as
//! an XML or as a list ([`write`]).

mod bake;
mod bends;
pub mod build;
mod capcut;
mod clips;
mod describe;
mod edl;
mod fcp7;
mod fcpx;
pub mod files;
mod laid;
mod names;
mod otio;
mod program;
mod report;
mod send;
mod vegas;
mod write;
mod write_capcut;
mod write_edl;
mod write_fcp7;
mod write_fcpx;
mod write_otio;
pub mod xml;

use std::path::{Path, PathBuf};

use rveg_core::{Curve, FrameRate, PluginRef, Time, tr};
use rveg_video::blend::BlendMode;

use crate::markers::MarkerColor;

pub use build::{Facts, Opened, open};
pub use describe::{Described, Need, Poor, describe};
pub use program::{FCP7, Form, LIST, Program, Skills};
pub use report::{Left, Report};
pub use send::{Sending, send};
pub use write::{Written, follows, settled};
pub use write_capcut::homes;

/// The files these edits come in.
pub const EXTENSIONS: [&str; 5] = ["xml", "fcpxml", "fcpxmld", "edl", "otio"];

/// The file a project of CapCut is in, in its folder.
pub const CAPCUT: &str = "draft_content.json";

/// Two weeks, much more than any edit: what a damaged file says past it is not believed.
const LONGEST: Time = Time(14 * 24 * 3600 * rveg_core::time::FLICKS_PER_SECOND);

/// Points of a setting along a clip, in its time. Empty: the setting is as usual.
pub type Keys<T> = Vec<(Time, T, Curve)>;

/// An edit made in another program, as its file describes it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Edit {
    pub sequences: Vec<Sequence>,
    /// The sequence to open first.
    pub main: usize,
    pub media: Vec<Media>,
    /// Where it comes from, a sound in mono is heard lower by [`MIDDLE_DB`].
    pub mono_low: bool,
    pub report: Report,
}

/// What a sound in mono loses in some programs once it is on both sides (dB): it is meant to be as strong as if
/// it came from the middle. Here it comes out as it is.
const MIDDLE_DB: f32 = 3.0103;

/// A file of the edit.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Media {
    pub name: String,
    /// Where it was when the edit was written; empty: only its name is known.
    pub path: PathBuf,
    pub size: Option<(u32, u32)>,
    pub rate: Option<FrameRate>,
    pub length: Option<Time>,
    /// The clips say where they start by the timecode of the file, which is written in the file
    /// itself: to be taken off, once it is read. This is how long an hour of it lasts.
    pub by_timecode: Option<Time>,
}

/// A marker.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Mark {
    pub at: Time,
    /// Zero: it marks a moment.
    pub lasts: Time,
    pub label: String,
    pub color: MarkerColor,
}

impl Mark {
    fn new(at: Time, label: impl Into<String>) -> Mark {
        Mark { at, label: label.into(), ..Mark::default() }
    }
}

/// How long a marker lasts, from what a file says: a moment is often one picture long there.
fn lasting(said: Option<Time>, rate: Option<FrameRate>) -> Time {
    let picture = rate.unwrap_or(FrameRate::FPS_30).frame_duration();
    said.filter(|t| t.0 > picture.0 * 3 / 2).unwrap_or_default()
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Sequence {
    pub name: String,
    pub size: Option<(u32, u32)>,
    pub rate: Option<FrameRate>,
    pub sample_rate: Option<u32>,
    /// The first is over the others.
    pub video: Vec<Track>,
    pub audio: Vec<Track>,
    pub markers: Vec<Mark>,
    /// It is only a part of the others.
    pub inner: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Track {
    pub name: String,
    pub muted: bool,
    /// Its level: opacity (0..1) or volume (dB).
    pub level: Option<f32>,
    pub pan: f32,
    pub clips: Vec<Clip>,
}

impl Default for Track {
    fn default() -> Track {
        Track { name: String::new(), muted: false, level: None, pan: 0.0, clips: Vec::new() }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Source {
    /// One of the files.
    File(usize),
    Sequence(usize),
    Color([f32; 4]),
    /// Texts over nothing.
    Titles(Vec<Title>),
    /// Effects for what is beneath.
    Adjustment,
    /// Something of that program alone, by its name.
    Unknown(String),
}

#[derive(Clone, Debug, PartialEq)]
pub struct Title {
    pub text: String,
    pub font: Option<String>,
    /// Height of the letters, as a part of that of the picture.
    pub size: f32,
    /// 400: regular; 700: bold.
    pub weight: u16,
    pub italic: bool,
    /// Added between the letters, in parts of their height.
    pub tracking: f32,
    /// The space from a line to the next one, in parts of what the font asks for.
    pub leading: f32,
    /// Left, center, right.
    pub align: u32,
    pub color: [f32; 4],
    /// From the center of the picture, in percent of its size, to the right and down.
    pub place: (f32, f32),
    /// `place` is that of its first line, by the side it is aligned on, not that of its middle.
    pub by_line: bool,
}

impl Default for Title {
    fn default() -> Title {
        Title { text: String::new(), font: None, size: 0.08, weight: 400, italic: false, tracking: 0.0, leading: 1.0, align: 1, color: [1.0; 4], place: (0.0, 0.0), by_line: false }
    }
}

/// How fast a clip goes through its media.
#[derive(Clone, Debug, PartialEq)]
pub enum Pace {
    /// 1: at its own speed; below 0: backward; 0: a frozen picture.
    Steady(f64),
    Changing(Keys<f64>),
}

impl Pace {
    /// That of these speeds, one after another.
    fn of(speeds: Keys<f64>) -> Pace {
        match speeds.as_slice() {
            [] => Pace::Steady(1.0),
            [one] => Pace::Steady(one.1),
            _ => Pace::Changing(speeds),
        }
    }
}

/// How a clip comes or goes.
#[derive(Clone, Debug, PartialEq)]
pub struct Passage {
    pub length: Time,
    /// `None`: a plain fade.
    pub look: Option<PluginRef>,
    pub curve: Curve,
}

/// What the scale of a picture is counted from.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub enum Basis {
    /// Its own pixels: 100 % shows each on one of the output.
    Native,
    /// The whole picture in the output.
    #[default]
    Fit,
    /// The output full of it.
    Fill,
}

/// What a distance is counted in.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum Unit {
    /// Pixels of the output.
    Pixels,
    /// The size of the source, in pixels of the output.
    Sources,
}

/// Where a picture is in the output.
#[derive(Clone, Debug, PartialEq)]
pub struct Framing {
    pub basis: Basis,
    /// The part of the source that counts as the whole of it, as fractions of its size: left, top,
    /// right, bottom.
    pub part: Keys<[f64; 4]>,
    /// Across and down, 1: as `basis` puts it. Below 0: mirrored.
    pub scale: Keys<(f64, f64)>,
    /// Of its anchor, from the center of the output, to the right and down.
    pub place: Keys<(f64, f64)>,
    pub unit: Unit,
    /// Degrees, clockwise.
    pub turn: Keys<f64>,
    /// The point placed, that it also turns around, from its center, in pixels of the source.
    pub anchor: Keys<(f64, f64)>,
}

impl Framing {
    pub fn new(basis: Basis) -> Framing {
        Framing { basis, part: Vec::new(), scale: Vec::new(), place: Vec::new(), unit: Unit::Pixels, turn: Vec::new(), anchor: Vec::new() }
    }

    fn is_plain(&self) -> bool {
        self.part.is_empty() && self.scale.is_empty() && self.place.is_empty() && self.turn.is_empty() && self.anchor.is_empty()
    }
}

/// The instants of the keyframes a clip has here: where a program with handles puts its points.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Stops {
    /// Of what moves its picture.
    pub place: Vec<Time>,
    /// Of how much of it is seen, or heard.
    pub level: Vec<Time>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Clip {
    pub name: String,
    pub source: Source,
    /// With the parts that it shares with its neighbors.
    pub start: Time,
    pub length: Time,
    /// Where it starts in its source; backward, the end of the first picture it shows.
    pub take: Time,
    pub pace: Pace,
    pub fade_in: Option<Passage>,
    pub fade_out: Option<Passage>,
    /// Its transition with the one before, for as long as both are there.
    pub into: Option<Passage>,
    pub off: bool,
    pub framing: Framing,
    pub stops: Stops,
    /// Cut off its left, top, right and bottom, in percent.
    pub crop: [Keys<f32>; 4],
    pub fx: Vec<PluginRef>,
    /// 0..1.
    pub opacity: Keys<f32>,
    pub blend: BlendMode,
    /// What its sound is multiplied by.
    pub gain: Keys<f32>,
    /// −1 (left) .. 1 (right).
    pub pan: f32,
    /// The channels of its media it plays, counted through all its sounds: the first, and how many.
    /// `None`: its first sound.
    pub channels: Option<(usize, usize)>,
    /// Those of the same number go together.
    pub link: Option<u64>,
    /// The track of its sequence it shows, among its pictures.
    pub camera: Option<usize>,
    /// Its media starts again when it ends before it.
    pub looped: bool,
}

impl Clip {
    pub fn new(name: &str, source: Source, start: Time, length: Time) -> Clip {
        Clip {
            name: name.to_owned(),
            source,
            start,
            length,
            take: Time::ZERO,
            pace: Pace::Steady(1.0),
            fade_in: None,
            fade_out: None,
            into: None,
            off: false,
            framing: Framing::new(Basis::Fit),
            stops: Stops::default(),
            crop: [const { Vec::new() }; 4],
            fx: Vec::new(),
            opacity: Vec::new(),
            blend: BlendMode::SourceAlpha,
            gain: Vec::new(),
            pan: 0.0,
            channels: None,
            link: None,
            camera: None,
            looped: false,
        }
    }

    pub fn end(&self) -> Time {
        self.start + self.length
    }
}

/// Time of frame `n` at `rate`, however wild the number.
fn frames(rate: FrameRate, n: f64) -> Time {
    let most = LONGEST.seconds() * rate.fps();
    rate.time_of_frame(n.round().clamp(-most, most) as i64)
}

fn seconds(s: f64) -> Time {
    Time::from_seconds(s.clamp(-LONGEST.seconds(), LONGEST.seconds()))
}

/// The speeds that bring a clip through `keys` (time in the clip, seconds of media): the media moves
/// evenly between two of them, or speeds up from one side to the other when that covers as much.
fn speeds(keys: &[(Time, f64)]) -> Keys<f64> {
    let slopes: Vec<(Time, f64)> = keys.windows(2).filter(|k| k[1].0 > k[0].0).map(|k| (k[0].0, (k[1].1 - k[0].1) / (k[1].0 - k[0].0).seconds())).collect();
    let mut out: Keys<f64> = Vec::new();
    for (i, &(at, v)) in slopes.iter().enumerate() {
        // From a speed that holds to another: two ramps in a row would each start late.
        let before = i.checked_sub(1).and_then(|b| slopes.get(b)).filter(|_| out.last().is_some_and(|k| k.2 == Curve::Hold));
        match before.zip(slopes.get(i + 1)) {
            Some((a, b)) if (a.1 - b.1).abs() > 0.05 && (v - (a.1 + b.1) / 2.0).abs() <= 0.02 * (a.1 - b.1).abs() + 1e-6 => out.push((at, a.1, Curve::Linear)),
            _ if out.last().is_some_and(|(_, last, c)| *c == Curve::Hold && (last - v).abs() < 1e-6) => {}
            _ => out.push((at, v, Curve::Hold)),
        }
    }
    out
}

/// Whether the file at `path` may be such an edit, by its name.
pub fn is_edit(path: &Path) -> bool {
    path.file_name().is_some_and(|n| n.eq_ignore_ascii_case(CAPCUT)) || path.extension().and_then(|e| e.to_str()).is_some_and(|e| EXTENSIONS.iter().any(|x| x.eq_ignore_ascii_case(e)))
}

/// Whether the text file at `path` is the list of an edit of Vegas.
pub fn is_vegas_list(path: &Path) -> bool {
    use std::io::Read;
    let mut start = Vec::new();
    let text = path.extension().is_some_and(|e| e.eq_ignore_ascii_case("txt"));
    text && std::fs::File::open(path).and_then(|f| f.take(4096).read_to_end(&mut start)).is_ok() && vegas::is_list(&xml::decode(&start))
}

/// The edit written in the file at `path`. `rate`: as for [`of_text`].
pub fn read(path: &Path, rate: Option<FrameRate>) -> Result<Edit, String> {
    // Final Cut Pro may put its file in a folder of its own, and CapCut always does.
    let inside = [CAPCUT, "Info.fcpxml"].map(|name| path.join(name)).into_iter().find(|p| p.is_file());
    let file = inside.as_deref().unwrap_or(path);
    let bytes = std::fs::read(file).map_err(|e| tr!("{path}: {error}", path = path.display(), error = e))?;
    let folder = file.parent().filter(|_| file.file_name().is_some_and(|n| n.eq_ignore_ascii_case(CAPCUT)));
    let name = folder.and_then(Path::file_name).or(path.file_stem()).map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let mut edit = of_text(&xml::decode(&bytes), &name, rate)?;
    if let Some(folder) = folder {
        capcut::placed(&mut edit, folder);
    }
    Ok(edit)
}

/// The edit described by `text`, called `name` where it has no name of its own. `rate`: the frames
/// per second it counts in, for a format that does not say it.
pub fn of_text(text: &str, name: &str, rate: Option<FrameRate>) -> Result<Edit, String> {
    let start = text.trim_start_matches(['\u{feff}', ' ', '\t', '\r', '\n']);
    let mut edit = if start.starts_with('<') {
        let root = xml::parse(text)?;
        match root.name.as_str() {
            "xmeml" => fcp7::read(&root),
            "fcpxml" => fcpx::read(&root),
            other => return Err(tr!("this XML file (“{name}”) is not an edit", name = other)),
        }
    } else if start.starts_with('{') {
        let root: serde_json::Value = serde_json::from_str(start).map_err(|e| tr!("this file cannot be read: {error}", error = e))?;
        match () {
            _ if otio::is(&root) => otio::read(&root),
            _ if capcut::is(&root) => capcut::read(&root),
            _ => return Err(tr!("no edit was found in this file").to_owned()),
        }
    } else if vegas::is_list(start) {
        vegas::read(start)
    } else {
        edl::read(start, rate)
    };
    edit.sequences.iter_mut().filter(|s| s.name.is_empty()).for_each(|s| s.name = name.to_owned());
    let clips = |s: &Sequence| s.video.iter().chain(&s.audio).map(|t| t.clips.len()).sum::<usize>();
    if edit.sequences.iter().all(|s| clips(s) == 0) {
        return Err(tr!("no edit was found in this file").to_owned());
    }
    // An empty one is not worth being shown first.
    if edit.sequences.get(edit.main).is_none_or(|s| clips(s) == 0) {
        edit.main = edit.sequences.iter().position(|s| !s.inner && clips(s) > 0).or(edit.sequences.iter().position(|s| clips(s) > 0)).unwrap_or(0);
    }
    Ok(edit)
}

/// Writes the edit of `p` at `to`, whose name says in which way, with nothing rendered.
#[cfg(test)]
pub(crate) fn sent(p: &crate::Project, to: &Path) -> Result<Written, String> {
    let to = Sending { program: Program::Other, form: Form::of(to).unwrap(), to: to.to_owned(), base: None, render: false, texts: true };
    send(p, &crate::Runtime::for_project(p), &to, &Default::default(), &|_, _| {}, &|_, _| unreachable!())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn speeds_follow_the_places_in_the_media() {
        let t = Time::from_seconds;
        // One second at 100 %, two at 50 %.
        assert_eq!(speeds(&[(t(0.0), 3.0), (t(1.0), 4.0), (t(3.0), 5.0)]), [(t(0.0), 1.0, Curve::Hold), (t(1.0), 0.5, Curve::Hold)]);
        // From 100 % to 50 % over a second.
        assert_eq!(speeds(&[(t(0.0), 0.0), (t(1.0), 1.0), (t(2.0), 1.75), (t(4.0), 2.75)]), [(t(0.0), 1.0, Curve::Hold), (t(1.0), 1.0, Curve::Linear), (t(2.0), 0.5, Curve::Hold)]);
        // The same speed all along, backward.
        assert_eq!(speeds(&[(t(0.0), 9.0), (t(1.0), 8.0), (t(2.0), 7.0)]), [(t(0.0), -1.0, Curve::Hold)]);
        assert!(speeds(&[(t(1.0), 1.0), (t(1.0), 2.0)]).is_empty());
        // Faster and faster: it stays on every point.
        let points: Vec<(Time, f64)> = (0..20).map(|k| (t(f64::from(k)), f64::from(k * k) / 10.0)).collect();
        let map = rveg_core::VelocityMap::new(rveg_core::Envelope::from_keys(speeds(&points).into_iter().map(|(t, v, c)| rveg_core::Keyframe::new(t, v, c))));
        assert!(points.iter().all(|(t, x)| (map.source_offset(*t) - x).abs() < 1e-6));
    }

    #[test]
    fn what_is_not_an_edit_is_refused() {
        for text in ["", "hello", "<svg></svg>", "<xmeml/>", "<fcpxml version=\"1.8\"/>", "TITLE: Nothing\nFCM: NON-DROP FRAME\n", "1\n00:00:01,000 --> 00:00:02,000\nHi\n"] {
            assert!(of_text(text, "x", None).is_err(), "{text}");
        }
    }

    /// Edits that hold most of what the readers know.
    fn samples() -> Vec<String> {
        let rate = "<rate><timebase>30</timebase><ntsc>TRUE</ntsc></rate>";
        let effect = |id: &str, more: &str| format!("<filter><effect><name>{id}</name><effectid>{id}</effectid>{more}</effect></filter>");
        let parameter = |id: &str, more: &str| format!("<parameter><parameterid>{id}</parameterid>{more}</parameter>");
        let clip = |id: &str, places: [i32; 4], more: &str| {
            let [start, end, from, to] = places;
            format!("<clipitem id=\"{id}\"><name>{id}</name>{rate}<start>{start}</start><end>{end}</end><in>{from}</in><out>{to}</out>{more}</clipitem>")
        };
        let file = "<file id=\"f\"><name>A.mp4</name><pathurl>file://localhost/D%3a/A.mp4</pathurl><duration>500</duration><media><video><samplecharacteristics><width>1280</width><height>720</height></samplecharacteristics></video></media></file>";
        let moves = effect("basic", &(parameter("scale", "<value>150</value><keyframe><when>10</when><value>100</value></keyframe><keyframe><when>60</when><value>-250</value></keyframe>") + &parameter("rotation", "<value>20</value>") + &parameter("center", "<value><horiz>0.2</horiz><vert>-0.1</vert></value>")));
        let remap = effect("timeremap", &(parameter("speed", "<value>100</value>") + &parameter("variablespeed", "<value>1</value>") + &parameter("graphdict", "<keyframe><when>0</when><value>90</value></keyframe><keyframe><when>50</when><value>40</value></keyframe><keyframe><when>200</when><value>400</value></keyframe>")));
        let levels = effect("audiolevels", &parameter("level", "<keyframe><when>0</when><value>0</value></keyframe><keyframe><when>30</when><value>1</value></keyframe><keyframe><when>90</when><value>0.2</value></keyframe>"));
        let passage = format!("<transitionitem>{rate}<start>90</start><end>110</end><effect><name>Push</name><effectid>Push</effectid></effect></transitionitem>");
        let nested = format!("<sequence id=\"n\"><name>Inner</name>{rate}<media><video><track>{}</track></video></media></sequence>", clip("i", [0, 90, 0, 90], "<file id=\"f\"/>"));
        let side = |n: u32| clip(&format!("s{n}"), [0, 100, 0, 100], &format!("<file id=\"f\"/><sourcetrack><trackindex>{n}</trackindex></sourcetrack><link><linkclipref>s1</linkclipref></link><link><linkclipref>s2</linkclipref></link>{levels}"));
        let xmeml = format!(
            "<!DOCTYPE xmeml><xmeml version=\"5\"><sequence id=\"s\"><name>One</name>{rate}<media><video><format><samplecharacteristics><width>1920</width><height>1080</height></samplecharacteristics></format><track>{}{passage}{}{}</track><track>{}</track></video><audio><track>{}</track><track>{}</track></audio></media><marker><name>m</name><in>5</in></marker></sequence></xmeml>",
            clip("a", [0, -1, 10, 120], &(file.to_owned() + &moves)),
            clip("b", [-1, 200, 0, 110], &("<file id=\"f\"/>".to_owned() + &remap)),
            clip("c", [250, 300, 5, 55], &format!("<enabled>FALSE</enabled><file id=\"f\"/>{}", effect("crop", &parameter("left", "<value>10</value>")))),
            clip("n", [20, 80, 10, 70], &nested),
            side(1),
            side(2),
        );
        let fcpxml = r#"<fcpxml version="1.10"><resources><format id="f" width="1920" height="1080" frameDuration="1001/30000s"/><asset id="a" start="3600s" duration="20s" hasVideo="1" hasAudio="1" format="f" src="file:///D:/A.mp4"/>
            <media id="m"><multicam format="f"><mc-angle angleID="L"><asset-clip ref="a" offset="0s" duration="20s"/></mc-angle><mc-angle angleID="R"><gap duration="1s"/><asset-clip ref="a" duration="19s"/></mc-angle></multicam></media>
            <media id="n"><sequence format="f"><spine><asset-clip ref="a" offset="0s" duration="5s"/></spine></sequence></media></resources>
            <project name="P"><sequence format="f" tcStart="3600s"><spine>
            <asset-clip name="One" ref="a" offset="3600s" start="3602s" duration="5s"><marker start="3603s" value="Here"/><asset-clip ref="a" lane="1" offset="3604s" duration="2s"><adjust-transform position="10 20" scale="0.5 -0.5" rotation="30"><param name="scale"><keyframeAnimation><keyframe time="3600s" value="1 1"/><keyframe time="3601s" value="2 2" curve="smooth"/></keyframeAnimation></param></adjust-transform><adjust-crop mode="trim"><trim-rect left="10" top="5"/></adjust-crop><adjust-blend amount="0.5" mode="10"/></asset-clip></asset-clip>
            <transition name="Slide" offset="3604.5s" duration="1s"/><mc-clip ref="m" offset="3605s" start="1s" duration="5s"><mc-source angleID="R" srcEnable="all"/></mc-clip>
            <ref-clip ref="n" offset="3610s" duration="2s"><timeMap><timept time="0s" value="4s"/><timept time="1s" value="1s"/><timept time="9s" value="5s"/></timeMap></ref-clip>
            <title offset="3612s" duration="2s"><text><text-style>Hello</text-style></text></title><asset-clip ref="a" offset="3614s" duration="2s" srcEnable="audio"><adjust-volume amount="-6dB"/></asset-clip></spine></sequence></project></fcpxml>"#;
        let edl = "TITLE: E\nFCM: DROP FRAME\n001  AX  AA/V  C        00:00:01;00 00:00:05;00 01:00:00;00 01:00:04;00\n* FROM CLIP NAME: a.mov\n* LOC: 01:00:02;00 RED x\n002  AX  V  C        00:00:05;00 00:00:05;00 01:00:04;00 01:00:04;00\n002  T2  V  D  024 00:01:00;00 00:01:04;00 01:00:04;00 01:00:08;00\n* TO CLIP NAME: b.mov\nM2 T2 -045.0 00:01:00;00\n003  AX  V  W001 012 00:00:00;00 00:00:02;00 01:00:08;00 01:00:10;00\n";
        let list = "\"ID\";\"Track\";\"StartTime\";\"Length\";\"PlayRate\";\"MediaType\";\"FileName\";\"Stream\";\"StreamStart\";\"FadeTimeIn\";\"FadeTimeOut\";\"SustainGain\";\"CurveIn\"\n1; 0; 0.0; 5000.0; 1.0; VIDEO; \"D:\\A.mp4\"; 0; 200.0; 500.0; 0.0; 1.0; 4\n2; 0; 4000.0; 5000.0; 2.0; VIDEO; \"D:\\B.mp4\"; 0; 0.0; 1000.0; 0.0; 0.5; 1\n3; 1; 0.0; 5000.0; 1.0; AUDIO; \"D:\\A.mp4\"; 1; 200.0; 0.0; 100.0; 0.5; -2\n";
        vec![xmeml, fcpxml.to_owned(), edl.to_owned(), list.to_owned()]
    }

    /// Whatever is in a file, it is a project that holds together, or a refusal. `RUSTYVEG_EDITS`: a
    /// folder of other files to damage, `RUSTYVEG_EDITS_TIMES`: how many times each.
    #[test]
    fn damaged_edits_are_refused_or_open_soundly() {
        let mut texts = samples();
        for text in &texts {
            let edit = of_text(text, "x", None).expect("a whole edit");
            assert!(edit.sequences[edit.main].video.iter().map(|t| t.clips.len()).sum::<usize>() >= 2);
        }
        let folder = std::env::var_os("RUSTYVEG_EDITS").map(PathBuf::from);
        texts.extend(folder.into_iter().flat_map(|f| std::fs::read_dir(f).unwrap()).filter_map(|f| Some(xml::decode(&std::fs::read(f.ok()?.path()).ok()?))));
        let times = std::env::var("RUSTYVEG_EDITS_TIMES").ok().and_then(|n| n.parse().ok()).unwrap_or(3000);
        const ODD: [&str; 16] = ["-1", "0", "1e300", "NaN", "inf", "99999999999999999999", "-0.0001", "", "<", "</", ">", "\"", "&#0;", ";", "TRUE", "1/0s"];
        let mut state = 0x2545_f491_4f6c_dd1d_u64;
        let mut below = |n: usize| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            (state % n.max(1) as u64) as usize
        };
        let mut opened = 0;
        for text in &texts {
            let whole: Vec<char> = text.chars().collect();
            for round in 0..times {
                let mut t = whole.clone();
                for _ in 0..1 + below(4) {
                    let at = below(t.len());
                    let end = (at + below(40)).min(t.len());
                    match below(6) {
                        // A number, or a word, becomes something else.
                        0..=2 => {
                            let numbers: Vec<usize> = (1..t.len()).filter(|i| t[*i].is_ascii_digit() && !t[*i - 1].is_ascii_digit()).collect();
                            let Some(from) = numbers.get(below(numbers.len())).copied() else { continue };
                            let to = (from..t.len()).find(|i| !t[*i].is_ascii_digit()).unwrap_or(t.len());
                            t.splice(from..to, ODD[below(ODD.len())].chars());
                        }
                        3 => drop(t.drain(at..end)),
                        4 => {
                            let part: Vec<char> = t[at..end].to_vec();
                            t.splice(at..at, part);
                        }
                        _ => t.truncate(at.max(1)),
                    }
                    if t.is_empty() {
                        break;
                    }
                }
                let t: String = t.into_iter().collect();
                let Ok(edit) = of_text(&t, "x", None) else { continue };
                let facts = |k: usize| build::Facts { numbered: false, alpha: false, size: Some((1280, 720)), rate: Some(FrameRate::FPS_60), still: k % 4 == 3, length: Some(Time::from_seconds(20.0)), sounds: vec![2; k % 3], timecode: None };
                let found: Vec<build::Found> = edit.media.iter().enumerate().map(|(k, _)| if k % 5 == 4 { (None, None) } else { (Some(PathBuf::from("a.mp4")), Some(facts(k + round))) }).collect();
                let made = build::project(edit, &found);
                if let Err(e) = made.project.validate() {
                    panic!("{e:?}\n{t}");
                }
                assert!(!made.project.video_tracks.is_empty() && !made.project.audio_tracks.is_empty());
                let _ = made.report.lines();
                opened += 1;
                // It can be written, and what is written is an edit.
                if round % 12 > 1 {
                    continue;
                }
                let known: std::collections::HashMap<_, _> = made.project.media.iter().enumerate().filter(|(k, _)| k % 7 != 6).map(|(k, m)| (m.id, facts(k + round))).collect();
                let list = round % 2 == 1;
                let d = describe(&made.project, &known, &Default::default(), None, if list { &LIST } else { &FCP7 });
                let _ = d.left.lines();
                let written = if list { write_edl::write(&d, "x") } else { vec![write_fcp7::write(&d)] };
                let clips = d.edit.sequences[d.edit.main].video.iter().filter(|t| !list || !t.muted).flat_map(|t| &t.clips).filter(|c| c.length.seconds() > 0.1 && !matches!(c.source, Source::Adjustment)).count();
                let again: usize = written.iter().map(|w| if list || clips > 0 { of_text(w, "x", None).ok() } else { None }).map(|e| e.map_or(0, |e| e.sequences[e.main].video.iter().map(|t| t.clips.len()).sum())).sum();
                assert!(again >= clips.min(1), "{clips} {again}\n{t}\n{}", written[0]);
                for w in written.iter().filter(|_| !list) {
                    xml::parse(w).unwrap_or_else(|e| panic!("{e}\n{w}"));
                }
            }
        }
        assert!(opened > times / 2, "{opened}");
    }
}
