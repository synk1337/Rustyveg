//! What a file contains (`ffprobe`).

use std::path::Path;
use std::process::Stdio;
use std::sync::OnceLock;

use rveg_core::i18n::tr;
use rveg_core::{FrameRate, Time};
use rveg_video::frame::Light;
use rveg_video::yuv::{Layout, Matrix};
use rveg_video::{Fields, Reading};
use serde_json::Value;

use crate::numbered::Series;
use crate::tools::{NO_FFMPEG, command, first_error, tools};

#[derive(Clone, Debug, PartialEq)]
pub struct VideoInfo {
    /// Displayed size (phone video rotation already applied).
    pub width: u32,
    pub height: u32,
    pub frame_rate: FrameRate,
    pub duration: Option<Time>,
        /// Still image (PNG, JPEG…) rather than video.
    pub still: bool,
    pub codec: String,
        /// Declared transfer curve (FFmpeg's `color_transfer`: "arib-std-b67" = HLG…).
    pub transfer: String,
        /// Declared primaries (`color_primaries`: "bt2020"…).
    pub primaries: String,
    /// Declared Y'CbCr matrix (`color_space`: "bt709"…).
    pub matrix: String,
    /// Samples declared over the full range (`color_range`: "pc").
    pub full_range: bool,
        /// Decoded pixel format (`pix_fmt`: "yuv420p10le"…).
    pub pix_fmt: String,
        /// Declared bits per component (0: unknown).
    pub bits: u32,
    /// Size of the pictures in the file. Another than the one displayed: their pixels are not square
    /// (camcorders, DVD), they are stretched.
    pub stored: (u32, u32),
    /// Interlaced: each frame of the file holds two moments, that are two frames here. `frame_rate`
    /// counts these.
    pub woven: Option<Woven>,
    /// Numbered pictures, the file being the first of them.
    pub series: Option<Series>,
    /// What FFmpeg must be told before it reads the file.
    pub before: Vec<String>,
    /// How many frames before the one that is wanted it must be asked to go to, for that one to be exact.
    pub lead: u32,
}

/// Which lines of an interlaced frame are of its first moment.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Woven {
    /// Each frame says it.
    Flagged,
    /// The first line, for all of them.
    Top,
    /// The second one.
    Bottom,
}

impl VideoInfo {
    /// The frame rate as the file has it.
    pub fn file_rate(&self) -> FrameRate {
        let FrameRate { num, den } = self.frame_rate;
        match self.woven {
            Some(_) => FrameRate::reduced(u64::from(num), u64::from(den) * 2).unwrap_or(self.frame_rate),
            None => self.frame_rate,
        }
    }

    /// The pictures do not come out of the file at the size displayed, or may not.
    pub(crate) fn is_resized(&self) -> bool {
        self.series.is_some() || self.stored != (self.width, self.height)
    }

    /// The light of a renderer (OpenEXR, Radiance), as it is.
    pub(crate) fn light(&self) -> Option<Light> {
        let (planes, half) = match self.pix_fmt.as_str() {
            "grayf32le" => (1, false),
            "grayf16le" => (1, true),
            "gbrpf32le" => (3, false),
            "gbrpf16le" => (3, true),
            "gbrapf32le" => (4, false),
            "gbrapf16le" => (4, true),
            _ => return None,
        };
        Some(Light { planes, half })
    }

    /// The filter that makes FFmpeg show this light as a screen does, up to white, where it is about to be
    /// reduced to 8 bits.
    pub(crate) fn as_seen(&self) -> String {
        const CURVE: &str = "'maxval*if(gt(val/maxval,0.0031308),1.055*pow(val/maxval,1/2.4)-0.055,12.92*val/maxval)'";
        if self.light().is_some() { format!(",format=gbrp16le,lutrgb=r={CURVE}:g={CURVE}:b={CURVE}") } else { String::new() }
    }

        /// Color space from the file's tags (camera log footage is never tagged:
        /// it is picked by hand in the Color panel).
    pub fn color_space(&self) -> rveg_video::color::ColorSpace {
        use rveg_video::color::ColorSpace;
        match (self.transfer.as_str(), self.primaries.as_str()) {
            ("arib-std-b67", _) => ColorSpace::Hlg,
            ("smpte2084", _) => ColorSpace::Pq,
            (_, "bt2020") => ColorSpace::Rec2020,
            _ => ColorSpace::Rec709,
        }
    }
}

impl VideoInfo {
    /// For the tests: one that says nothing.
    #[cfg(test)]
    pub(crate) fn for_tests() -> VideoInfo {
        VideoInfo { width: 64, height: 48, frame_rate: FrameRate::FPS_30, duration: Some(Time::from_seconds(10.0)), still: false, bits: 8, pix_fmt: "yuv420p".into(), codec: "h264".into(), transfer: String::new(), primaries: String::new(), matrix: String::new(), full_range: false, stored: (64, 48), woven: None, series: None, before: Vec::new(), lead: 0 }
    }

        /// More than 8 bits per component (camera log, HDR, ProRes): to be decoded without reducing
        /// to 8 bits, which would cause banding in gradients once graded.
    pub fn deep(&self) -> bool {
        let f = self.pix_fmt.as_str();
        let core = f.strip_suffix("le").or_else(|| f.strip_suffix("be"));
        let bits = core.map_or(0, |c| {
            let n = c.len() - c.trim_end_matches(|ch: char| ch.is_ascii_digit()).len();
            c[c.len() - n..].parse::<u32>().unwrap_or(0)
        });
        self.bits > 8 || (9..=64).contains(&bits) || ["p21", "p41", "y21", "xv3", "v210", "x2rgb10", "x2bgr10"].iter().any(|k| f.starts_with(k))
    }

    /// How the samples of the file are laid out, for the formats the engine turns into RGB itself
    /// (nearly all videos); `None`: FFmpeg does it (RGB, transparency, rare layouts).
    pub fn layout(&self) -> Option<Layout> {
        let f = self.pix_fmt.as_str();
        let (name, bits) = match f {
            "nv12" => ("yuv420p", 8),
            "p010le" => ("yuv420p", 10),
            _ => match f.strip_suffix("10le").map(|n| (n, 10)).or_else(|| f.strip_suffix("12le").map(|n| (n, 12))) {
                Some(deep) => deep,
                None => (f, 8),
            },
        };
        let (across, down) = match name {
            "yuv420p" | "yuvj420p" => (2, 2),
            "yuv422p" | "yuvj422p" => (2, 1),
            "yuv444p" | "yuvj444p" => (1, 1),
            _ => return None,
        };
        // Without a declared matrix, that of standard definition, as FFmpeg does.
        let matrix = match self.matrix.as_str() {
            "bt709" => Matrix::Bt709,
            "bt2020nc" | "bt2020c" => Matrix::Bt2020,
            "fcc" => Matrix::Fcc,
            "smpte240m" => Matrix::Smpte240,
            "" | "unknown" | "reserved" | "smpte170m" | "bt470bg" => Matrix::Bt601,
            _ => return None,
        };
        Some(Layout { across, down, bits, matrix, full: self.full_range || name.starts_with("yuvj") })
    }

        /// The format carries transparency.
    pub fn has_alpha(&self) -> bool {
        let f = self.pix_fmt.as_str();
        ["yuva", "gbrap", "ya", "rgba", "bgra", "argb", "abgr"].iter().any(|k| f.starts_with(k))
    }

        /// Number of frames (at least 1).
    pub fn frame_count(&self) -> i64 {
        match self.duration {
            Some(d) if !self.still => ((d.seconds() * self.frame_rate.fps()).round() as i64).max(1),
            _ => 1,
        }
    }
}

/// One of the sound tracks of a file.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct AudioInfo {
    /// Its number among the sound tracks.
    pub index: usize,
    /// The name it was given, empty if it only has a number ([`own_name`]).
    pub name: String,
    /// Its language ("eng"), empty if it is not known.
    pub language: String,
    /// The one a player plays.
    pub default: bool,
    pub sample_rate: u32,
    pub channels: usize,
    pub duration: Option<Time>,
    pub codec: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct MediaInfo {
    pub video: Option<VideoInfo>,
    /// All its sound tracks, in order.
    pub audio: Vec<AudioInfo>,
    pub duration: Option<Time>,
    pub format: String,
    /// The timecode of its first picture ("01:00:00:00"), as cameras and editors write it.
    pub timecode: Option<String>,
}

pub fn probe(path: &Path) -> Result<MediaInfo, String> {
    probe_as(path, Reading::default())
}

/// The same for a file read as the user says.
pub fn probe_as(path: &Path, reading: Reading) -> Result<MediaInfo, String> {
    let Some((rate, series)) = reading.pictures.and_then(|rate| Some((rate, Series::from(path)?))) else {
        let mut info = look(path)?;
        if let Some(video) = info.video.as_mut().filter(|v| !v.still) {
            weave(video, reading.fields, || combed(path, info.duration));
        }
        return Ok(info);
    };
    let first = series.any().ok_or_else(|| rveg_core::tr!("file not found"))?;
    let mut info = look(&first)?;
    let video = info.video.as_mut().ok_or_else(|| tr("unreadable file"))?;
    let duration = Some(rate.time_of_frame(series.frames() as i64));
    if let Some(format) = crate::numbered::common_format(&series, &video.pix_fmt) {
        video.pix_fmt = format.into();
    }
    (video.still, video.frame_rate, video.duration, video.series) = (false, rate, duration, Some(series));
    (info.duration, info.audio, info.timecode) = (duration, Vec::new(), None);
    Ok(info)
}

/// The codecs whose frames say themselves whether they are interlaced, and how.
const SAY_FIELDS: [&str; 9] = ["h264", "mpeg2video", "mpeg1video", "mpeg4", "vc1", "wmv3", "dvvideo", "prores", "dnxhd"];

/// Sees two frames in each one of an interlaced video. `combed` looks at its pictures.
fn weave(video: &mut VideoInfo, fields: Fields, combed: impl FnOnce() -> Option<bool>) {
    let says = SAY_FIELDS.contains(&video.codec.as_str());
    let declared = video.woven.take();
    video.woven = match fields {
        Fields::Whole => None,
        Fields::Top => Some(Woven::Top),
        Fields::Bottom => Some(Woven::Bottom),
        Fields::Auto => match declared {
            Some(_) if says => Some(Woven::Flagged),
            Some(order) => Some(order),
            None if video.codec == "dvvideo" => Some(Woven::Flagged),
            // An old tape copied by a program that did not say it.
            None if is_from_tape(video) => combed().map(|top| if top { Woven::Top } else { Woven::Bottom }),
            None => None,
        },
    };
    let FrameRate { num, den } = video.frame_rate;
    if video.woven.is_some() {
        match FrameRate::reduced(u64::from(num) * 2, u64::from(den)) {
            Some(rate) => video.frame_rate = rate,
            None => video.woven = None,
        }
    }
}

/// The size and the frame rate of a television of before high definition.
fn is_from_tape(video: &VideoInfo) -> bool {
    let fps = video.frame_rate.fps();
    [480, 486, 576].contains(&video.stored.1) && (640..=768).contains(&video.stored.0) && ((fps - 25.0).abs() < 0.02 || (fps - 29.97).abs() < 0.02)
}

/// Looks for the comb that two moments make in one picture: `Some(true)`: it is there, and its first
/// line is of the first moment. In two seconds of its middle.
fn combed(path: &Path, duration: Option<Time>) -> Option<bool> {
    let middle = duration.map_or(0.0, |d| (d.seconds() / 2.0 - 1.0).max(0.0));
    let out = command(&tools()?.ffmpeg)
        .args(["-hide_banner", "-nostats", "-nostdin", "-ss", &format!("{middle:.3}"), "-i"])
        .arg(path)
        .args(["-map", "0:v:0", "-an", "-sn", "-dn", "-frames:v", "60", "-vf", "idet", "-f", "null", "-"])
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .output()
        .ok()?;
    counted(&String::from_utf8_lossy(&out.stderr))
}

/// What the filter `idet` found, if it is sure: many combed pictures, nearly all of the same order, and few
/// others.
fn counted(text: &str) -> Option<bool> {
    let line = text.lines().rev().find(|l| l.contains("Multi frame detection:"))?;
    let after = |word: &str| -> Option<u32> { line.split(word).nth(1)?.split_whitespace().next()?.parse().ok() };
    let (top, bottom, whole) = (after("TFF:")?, after("BFF:")?, after("Progressive:")?);
    let (most, least) = (top.max(bottom), top.min(bottom));
    (most >= 8 && most > least * 8 && most > whole * 3).then_some(top > bottom)
}

fn look(path: &Path) -> Result<MediaInfo, String> {
    let tools = tools().ok_or_else(|| tr(NO_FFMPEG))?;
    if !path.is_file() {
        return Err(rveg_core::tr!("file not found").into());
    }
    if path.metadata().is_ok_and(|m| m.len() == 0) {
        return Err(rveg_core::tr!("empty file").into());
    }
    let before = crate::exr::options(path);
    let out = command(&tools.ffprobe)
        .args(["-v", "error", "-print_format", "json", "-show_format", "-show_streams"])
        .args(&before)
        .arg(path)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .map_err(|e| format!("ffprobe: {e}"))?;
    if !out.status.success() {
        // An MP4 or MOV says where its pictures are at its very end.
        if String::from_utf8_lossy(&out.stderr).contains("moov atom not found") {
            return Err(rveg_core::tr!("incomplete file: its recording or its copy never finished").into());
        }
        return Err(rveg_core::tr!("unreadable file ({error})", error = first_error(&out.stderr)));
    }
    let v: Value = serde_json::from_slice(&out.stdout).map_err(|e| rveg_core::tr!("unreadable ffprobe output: {error}", error = e))?;
    let mut info = parse(&v)?;
    if let Some(video) = info.video.as_mut().filter(|v| !v.still) {
        video.lead = lead(&tools.ffprobe, path, &info.format, video);
    }
    if let Some(video) = &mut info.video {
        video.before = before;
        if let Some(reader) = clear_reader(video) {
            // The usual one leaves the transparency out.
            if knows(&tools.ffmpeg, reader) {
                video.before.extend(["-c:v".into(), reader.into()]);
            } else {
                video.pix_fmt = "yuv420p".into();
            }
        }
    }
    Ok(info)
}

/// The decoder of FFmpeg that reads the transparency of a WebM video, which is a second picture beside the first
/// one.
fn clear_reader(video: &VideoInfo) -> Option<&'static str> {
    let reader = match video.codec.as_str() {
        "vp9" => "libvpx-vp9",
        "vp8" => "libvpx",
        _ => return None,
    };
    video.has_alpha().then_some(reader)
}

/// Whether this FFmpeg has that decoder, asked once.
fn knows(ffmpeg: &Path, decoder: &str) -> bool {
    static ALL: OnceLock<String> = OnceLock::new();
    let all = ALL.get_or_init(|| {
        let out = command(ffmpeg).args(["-v", "quiet", "-decoders"]).stdin(Stdio::null()).output();
        out.map(|o| String::from_utf8_lossy(&o.stdout).into_owned()).unwrap_or_default()
    });
    all.split_whitespace().any(|word| word == decoder)
}

/// See [`VideoInfo::lead`]. A camcorder's file, or that of a television, says nowhere where its pictures are:
/// FFmpeg goes to one of about that time, and can only start at the next one that is whole.
fn lead(ffprobe: &Path, path: &Path, format: &str, video: &VideoInfo) -> u32 {
    /// Seconds: without any whole picture in what was read, and at most.
    const UNKNOWN: f64 = 5.0;
    const MOST: f64 = 12.0;
    let frames = |seconds: f64| (seconds.min(MOST) * video.frame_rate.fps()).ceil() as u32;
    let stream = matches!(format, "mpegts" | "mpeg") && matches!(video.codec.as_str(), "h264" | "hevc" | "vvc");
    if !stream {
        // The first frames of an FLV cannot be gone to: they are reached from its start.
        return if format == "flv" { frames(0.25) } else { 0 };
    }
    let out = command(ffprobe)
        .args(["-v", "quiet", "-select_streams", "v:0", "-read_intervals", "%+#500", "-show_entries", "packet=pts_time,flags", "-of", "csv=p=0"])
        .arg(path)
        .output();
    let text = out.map(|o| String::from_utf8_lossy(&o.stdout).into_owned()).unwrap_or_default();
    frames(between_whole(&text).map_or(UNKNOWN, |s| s * 1.1 + 0.3))
}

/// The longest time between two whole pictures, or since the last one: `1.480000,K__` for each packet.
fn between_whole(packets: &str) -> Option<f64> {
    let packets = packets.lines().filter_map(|l| l.split_once(',')).filter_map(|(at, flags)| Some((at.parse::<f64>().ok()?, flags.starts_with('K'))));
    let (mut last, mut most, mut whole) = (None, 0.0f64, 0);
    for (at, key) in packets {
        most = last.map_or(most, |from| most.max(at - from));
        if key {
            last = Some(at);
            whole += 1;
        }
    }
    (whole > 1).then_some(most)
}

fn num(v: &Value) -> Option<f64> {
    match v {
        Value::Number(n) => n.as_f64(),
        Value::String(s) => s.trim().parse().ok(),
        _ => None,
    }
    .filter(|x: &f64| x.is_finite())
}

fn seconds(v: &Value) -> Option<Time> {
    num(v).filter(|s| *s > 0.0).map(Time::from_seconds)
}

/// "30000/1001" → frame rate, if plausible (1 to 1000 fps).
fn rate(v: &Value) -> Option<FrameRate> {
    let s = v.as_str()?;
    let (n, d) = s.split_once('/').unwrap_or((s, "1"));
    FrameRate::reduced(n.trim().parse().ok()?, d.trim().parse().ok()?)
}

/// Frame rate of a video stream. `r_frame_rate` is the base rate; but when it is very
/// high and clearly above the average, it is the container's clock (1000 for a variable-rate
/// WebM, 90,000 for a phone) and not a real frame rate: we take the average. A real
/// 1000 fps video has both values equal.
fn stream_rate(s: &Value) -> FrameRate {
    match (rate(&s["r_frame_rate"]), rate(&s["avg_frame_rate"])) {
        (Some(r), Some(avg)) if r.fps() > 240.0 && r.fps() > avg.fps() * 1.5 => avg,
        (Some(r), _) => r,
        (None, Some(avg)) => avg,
        (None, None) => FrameRate::FPS_30,
    }
}

/// That of the frames of an interlaced stream: some say that of its moments, two for each frame.
fn frames_rate(s: &Value) -> FrameRate {
    let said = stream_rate(s);
    match rate(&s["avg_frame_rate"]) {
        Some(avg) if (said.fps() / avg.fps() - 2.0).abs() < 0.1 => FrameRate::reduced(u64::from(said.num), u64::from(said.den) * 2).unwrap_or(avg),
        _ => said,
    }
}

/// The name of a sound track, unless it says nothing: "Track1" (OBS, by default), "SoundHandler"
/// (most programs), "Stereo"…
fn own_name(title: &str) -> String {
    let letters: String = title.chars().filter(|c| c.is_alphabetic()).flat_map(char::to_lowercase).collect();
    const EMPTY: [&str; 17] = ["", "track", "audiotrack", "trackaudio", "audio", "sound", "piste", "pisteaudio", "spur", "tonspur", "pista", "stream", "stereo", "mono", "surround", "coremediaaudio", "aac"];
    let from_a_program = letters.contains("handler") || letters.starts_with("simpleaac") || letters.starts_with("advaac") || letters.contains("producedby");
    if from_a_program || EMPTY.contains(&letters.as_str()) { String::new() } else { title.chars().filter(|c| !c.is_control()).take(60).collect() }
}

const IMAGE_CODECS: [&str; 10] = ["png", "mjpeg", "jpegls", "bmp", "tiff", "webp", "targa", "jpeg2000", "exr", "dpx"];

pub(crate) fn parse(v: &Value) -> Result<MediaInfo, String> {
    let format = &v["format"];
    let format_name = format["format_name"].as_str().unwrap_or("").to_owned();
    let duration = seconds(&format["duration"]);
    let streams = v["streams"].as_array().cloned().unwrap_or_default();

    let video = streams
        .iter()
        .find(|s| s["codec_type"] == "video" && s["disposition"]["attached_pic"].as_i64() != Some(1))
        .map(|s| {
            let codec = s["codec_name"].as_str().unwrap_or("?").to_owned();
            let (mut w, mut h) = (num(&s["width"]).unwrap_or(0.0) as u32, num(&s["height"]).unwrap_or(0.0) as u32);
            // Phone video rotation: FFmpeg corrects it when decoding.
            let rotation = s["side_data_list"]
                .as_array()
                .and_then(|l| l.iter().find_map(|d| num(&d["rotation"])))
                .or_else(|| num(&s["tags"]["rotate"]))
                .unwrap_or(0.0);
            let mut stored = (w, h);
            // Pixels that are not square: as wide as the picture is to be seen.
            let shape = s["sample_aspect_ratio"].as_str().and_then(|r| r.split_once(':')).and_then(|(a, b)| Some(a.parse::<f64>().ok()? / b.parse::<f64>().ok()?));
            if let Some(shape) = shape.filter(|r| (0.2..5.0).contains(r) && (r - 1.0).abs() > 0.01) {
                w = ((f64::from(w) * shape / 2.0).round() as u32 * 2).max(2);
            }
            if (rotation.round() as i64).rem_euclid(180) == 90 {
                std::mem::swap(&mut w, &mut h);
                stored = (stored.1, stored.0);
            }
            let stream_duration = seconds(&s["duration"]).or(duration);
            let single = num(&s["nb_frames"]).is_some_and(|n| n <= 1.0);
            let still = format_name.contains("image2") || format_name.ends_with("_pipe") || (IMAGE_CODECS.contains(&codec.as_str()) && (single || stream_duration.is_none()));
            // The pixels of a photo are square: what it says is about the paper it is printed on.
            if still {
                (w, h) = stored;
            }
            let woven = match s["field_order"].as_str() {
                Some("tt" | "bt") => Some(Woven::Top),
                Some("bb" | "tb") => Some(Woven::Bottom),
                _ => None,
            };
            VideoInfo {
                width: w,
                height: h,
                frame_rate: if woven.is_some() { frames_rate(s) } else { stream_rate(s) },
                duration: if still { None } else { stream_duration },
                still,
                codec,
                transfer: s["color_transfer"].as_str().unwrap_or("").to_owned(),
                primaries: s["color_primaries"].as_str().unwrap_or("").to_owned(),
                matrix: s["color_space"].as_str().unwrap_or("").to_owned(),
                full_range: s["color_range"] == "pc",
                pix_fmt: match s["pix_fmt"].as_str().unwrap_or("") {
                    // Its transparency goes beside it, which the format does not tell.
                    "yuv420p" if ["alpha_mode", "ALPHA_MODE"].iter().any(|k| s["tags"][k] == "1") => "yuva420p",
                    own => own,
                }
                .to_owned(),
                bits: num(&s["bits_per_raw_sample"]).unwrap_or(0.0) as u32,
                stored,
                woven,
                series: None,
                before: Vec::new(),
                lead: 0,
            }
        })
        .filter(|v| v.width > 0 && v.height > 0);

    let sounds = streams.iter().filter(|s| s["codec_type"] == "audio");
    let audio: Vec<AudioInfo> = sounds
        .enumerate()
        .map(|(index, s)| {
            let tag = |names: [&str; 2]| names.iter().find_map(|n| s["tags"][n].as_str()).unwrap_or("").trim();
            let language = tag(["language", "LANGUAGE"]).to_ascii_lowercase();
            AudioInfo {
                index,
                name: [tag(["title", "TITLE"]), tag(["handler_name", "HANDLER_NAME"])].into_iter().map(own_name).find(|n| !n.is_empty()).unwrap_or_default(),
                language: if matches!(language.as_str(), "und" | "unknown" | "zxx" | "mul" | "mis") { String::new() } else { language },
                default: s["disposition"]["default"].as_i64() == Some(1),
                sample_rate: num(&s["sample_rate"]).unwrap_or(48_000.0) as u32,
                channels: num(&s["channels"]).unwrap_or(2.0) as usize,
                duration: seconds(&s["duration"]).or(duration),
                codec: s["codec_name"].as_str().unwrap_or("?").to_owned(),
            }
        })
        .collect();

    if video.is_none() && audio.is_empty() {
        return Err(rveg_core::tr!("no video or audio track").into());
    }
    let code = |tags: &Value| ["timecode", "TIMECODE"].iter().find_map(|n| tags[n].as_str()).map(|t| t.trim().to_owned()).filter(|t| !t.is_empty());
    let timecode = streams.iter().filter(|s| s["codec_type"] == "video").chain(&streams).find_map(|s| code(&s["tags"])).or_else(|| code(&format["tags"]));
    Ok(MediaInfo { video, audio, duration, format: format_name, timecode })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn phone_video_is_rotated_and_vfr_rate_falls_back() {
        let v: Value = serde_json::from_str(
            r#"{"format":{"format_name":"mov,mp4,m4a,3gp,3g2,mj2","duration":"12.5"},
                "streams":[
                  {"codec_type":"video","codec_name":"hevc","width":1920,"height":1080,
                   "r_frame_rate":"90000/1","avg_frame_rate":"30000/1001","duration":"12.48",
                   "side_data_list":[{"side_data_type":"Display Matrix","rotation":-90}]},
                  {"codec_type":"audio","codec_name":"aac","sample_rate":"48000","channels":2}]}"#,
        )
        .unwrap();
        let info = parse(&v).unwrap();
        let video = info.video.unwrap();
        assert_eq!((video.width, video.height), (1080, 1920));
        assert_eq!(video.color_space(), rveg_video::color::ColorSpace::Rec709);
        assert_eq!(video.frame_rate, FrameRate::FPS_29_97);
        assert!(!video.still);
        assert_eq!(info.audio[0].duration, Some(Time::from_seconds(12.5)));
        assert_eq!(info.timecode, None);
        let v: Value = serde_json::from_str(r#"{"format":{},"streams":[{"codec_type":"audio","codec_name":"aac"},{"codec_type":"data","tags":{"timecode":"01:02:03;04"}}]}"#).unwrap();
        assert_eq!(parse(&v).unwrap().timecode.as_deref(), Some("01:02:03;04"));
    }

    #[test]
    fn high_frame_rates_are_kept_but_container_clocks_are_not() {
        let stream = |r: &str, avg: &str| -> FrameRate {
            let v: Value = serde_json::from_str(&format!(
                r#"{{"format":{{"format_name":"matroska,webm","duration":"2.0"}},"streams":[{{"codec_type":"video","codec_name":"h264","width":1280,"height":720,"r_frame_rate":"{r}","avg_frame_rate":"{avg}"}}]}}"#
            ))
            .unwrap();
            parse(&v).unwrap().video.unwrap().frame_rate
        };
        // Real high frame rate: both values agree.
        assert_eq!(stream("1000/1", "1000/1"), FrameRate::new(1000, 1));
        assert_eq!(stream("600/1", "600/1"), FrameRate::new(600, 1));
        assert_eq!(stream("960/1", "0/0"), FrameRate::new(960, 1));
        // Container clock (variable-rate WebM): we keep the average.
        assert_eq!(stream("1000/1", "30/1"), FrameRate::FPS_30);
        // Ordinary variable rate: the base rate, as before.
        assert_eq!(stream("60/1", "24/1"), FrameRate::FPS_60);
        // Above 1000 fps: not a plausible frame rate.
        assert_eq!(stream("90000/1", "0/0"), FrameRate::FPS_30);
    }

    #[test]
    fn images_and_cover_art() {
        let png: Value = serde_json::from_str(r#"{"format":{"format_name":"png_pipe"},"streams":[{"codec_type":"video","codec_name":"png","width":40,"height":30,"r_frame_rate":"25/1"}]}"#).unwrap();
        let info = parse(&png).unwrap();
        assert!(info.video.as_ref().unwrap().still);
        assert_eq!(info.video.unwrap().frame_count(), 1);
        // An album cover is not a video.
        let mp3: Value = serde_json::from_str(r#"{"format":{"format_name":"mp3","duration":"3.0"},"streams":[{"codec_type":"audio","codec_name":"mp3","sample_rate":"44100","channels":2},{"codec_type":"video","codec_name":"mjpeg","width":500,"height":500,"disposition":{"attached_pic":1}}]}"#).unwrap();
        let info = parse(&mp3).unwrap();
        assert!(info.video.is_none());
        assert_eq!(info.audio[0].sample_rate, 44_100);
    }

    #[test]
    fn every_sound_track_is_read_with_its_own_name() {
        let v: Value = serde_json::from_str(
            r#"{"format":{"format_name":"matroska,webm","duration":"60.0"},
                "streams":[
                  {"codec_type":"video","codec_name":"h264","width":1920,"height":1080,"r_frame_rate":"60/1","tags":{"title":"Track1"}},
                  {"codec_type":"audio","codec_name":"aac","sample_rate":"48000","channels":2,"disposition":{"default":1},"tags":{"title":"Track1","language":"und"}},
                  {"codec_type":"audio","codec_name":"aac","sample_rate":"48000","channels":2,"tags":{"title":"Game"}},
                  {"codec_type":"audio","codec_name":"aac","sample_rate":"44100","channels":1,"tags":{"handler_name":"SoundHandler","title":" Mic 2 "}},
                  {"codec_type":"audio","codec_name":"opus","sample_rate":"48000","channels":2,"tags":{"handler_name":"Discord","language":"FRE"}},
                  {"codec_type":"audio","codec_name":"aac","sample_rate":"48000","channels":2}]}"#,
        )
        .unwrap();
        let audio = parse(&v).unwrap().audio;
        let names: Vec<(usize, &str)> = audio.iter().map(|a| (a.index, a.name.as_str())).collect();
        assert_eq!(names, [(0, ""), (1, "Game"), (2, "Mic 2"), (3, "Discord"), (4, "")]);
        assert_eq!((audio[2].channels, audio[2].sample_rate), (1, 44_100));
        assert_eq!((audio[0].language.as_str(), audio[3].language.as_str()), ("", "fre"));
        assert!(audio[0].default && !audio[1].default);
        for empty in ["Track 3", "simple_aac_recording0", "OBS Audio Handler", "Piste audio 2", "Stereo", "#1", "  "] {
            assert_eq!(own_name(empty), "", "{empty}");
        }
    }
}
