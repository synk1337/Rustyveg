//! Export: rendered frames go into `ffmpeg`'s input pipe, audio into a temporary file; FFmpeg
//! encodes (H.264, HEVC, AV1, VP9, ProRes, DNxHR, or numbered PNG pictures) and muxes.
//!
//! Frames arrive as the encoders take them ([`Coding`]): converted by the engine that rendered
//! them, they are only repacked here. SDR: Rec.709, 8 bits (AV1 and ProRes: 10). HDR: Rec.2020 PQ or
//! HLG in 10 bits, with color tags; in PQ, the HDR10 metadata (mastering display, MaxCLL) is written
//! into the stream.
//!
//! The same quality setting stands for the same picture whoever encodes, the processor or a graphics
//! card: each encoder has its own scale, matched by measure ([`level`]). The formats made to go on editing
//! have no such scale, but names for what they weigh ([`Grade`]).
//!
//! A movie may keep what is transparent in it, and carry several sounds: the whole mix first, which is the one
//! that players take, then its parts.

use std::io::{BufReader, BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex, MutexGuard};
use std::sync::atomic::{AtomicU32, Ordering};
use std::thread::JoinHandle;

use rveg_audio::AudioBuffer;
use rveg_core::FrameRate;
use rveg_core::i18n::{n_, tr};
use rveg_video::color::{Hdr, HdrTransfer};
use rveg_video::{Coding, Colors, Frame};

use crate::cards::{self, Device, Maker};
use crate::tools::{NO_FFMPEG, command, first_error, tools};
use crate::words::Words;

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum VideoCodec {
        /// H.264: plays everywhere.
    H264,
        /// HEVC: smaller files at equal quality.
    Hevc,
    /// AV1: the smallest files, for recent devices and the web.
    Av1,
    /// VP9 in a WebM file: for web pages, and what is laid over a stream, for it can be transparent.
    WebM,
        /// ProRes: to continue editing elsewhere (large files).
    ProRes,
    /// DNxHR: the same, in the format of Avid, that every program of editing reads on Windows too.
    DnxHr,
    /// One PNG picture for each frame, numbered, in a folder.
    Pictures,
}

/// How much is kept, and what it weighs, in the formats that have no quality to set: each has its own names for
/// them ([`VideoCodec::grades`]).
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub enum Grade {
    Proxy,
    Light,
    Normal,
    #[default]
    High,
    /// All the colors of each pixel, where the others keep those of one pixel out of two.
    Full,
}

impl VideoCodec {
    pub const ALL: [VideoCodec; 7] = [VideoCodec::H264, VideoCodec::Hevc, VideoCodec::Av1, VideoCodec::WebM, VideoCodec::ProRes, VideoCodec::DnxHr, VideoCodec::Pictures];

    pub fn label(self) -> &'static str {
        match self {
            VideoCodec::H264 => "MP4 — H.264",
            VideoCodec::Hevc => "MP4 — HEVC (H.265)",
            VideoCodec::Av1 => "MP4 — AV1",
            VideoCodec::WebM => "WebM — VP9",
            VideoCodec::ProRes => "MOV — ProRes",
            VideoCodec::DnxHr => "MOV — DNxHR",
            VideoCodec::Pictures => tr(n_("PNG — image sequence")),
        }
    }

    pub fn extension(self) -> &'static str {
        match self {
            VideoCodec::ProRes | VideoCodec::DnxHr => "mov",
            VideoCodec::WebM => "webm",
            VideoCodec::Pictures => "png",
            _ => "mp4",
        }
    }

        /// The codec carries HDR output (10 bits).
    pub fn supports_hdr(self) -> bool {
        !matches!(self, VideoCodec::H264 | VideoCodec::WebM | VideoCodec::Pictures)
    }

    /// It can keep what is transparent.
    pub fn supports_clear(self) -> bool {
        matches!(self, VideoCodec::WebM | VideoCodec::ProRes | VideoCodec::Pictures)
    }

    /// Graphics cards may know how to encode it.
    pub fn on_cards(self) -> bool {
        matches!(self, VideoCodec::H264 | VideoCodec::Hevc | VideoCodec::Av1)
    }

    /// What can be chosen instead of a quality, from the lightest, and its name in this format; empty: it has a
    /// quality ([`EncodeOptions::crf`]).
    pub fn grades(self) -> &'static [(Grade, &'static str)] {
        match self {
            VideoCodec::ProRes => &[(Grade::Proxy, "422 Proxy"), (Grade::Light, "422 LT"), (Grade::Normal, "422"), (Grade::High, "422 HQ"), (Grade::Full, "4444")],
            VideoCodec::DnxHr => &[(Grade::Proxy, "LB"), (Grade::Light, "SQ"), (Grade::Normal, "HQ"), (Grade::High, "HQX"), (Grade::Full, "444")],
            VideoCodec::Pictures => &[(Grade::High, "8-bit"), (Grade::Full, "16-bit")],
            _ => &[],
        }
    }

    /// The grade it has when `asked` is: only one keeps the transparency, and HDR needs 10 bits.
    pub fn grade(self, asked: Grade, hdr: bool, clear: bool) -> Grade {
        match self {
            VideoCodec::ProRes if clear => Grade::Full,
            VideoCodec::DnxHr if hdr => asked.max(Grade::High),
            VideoCodec::Pictures => asked.max(Grade::High),
            _ => asked,
        }
    }

    /// Bytes of a second of a movie of this grade, about; `None`: it depends on its picture.
    pub fn weight(self, grade: Grade, (w, h): (u32, u32), fps: f64) -> Option<f64> {
        let blocks = f64::from(w.div_ceil(16)) * f64::from(h.div_ceil(16));
        let of = |all: [f64; 5]| all[grade as usize];
        match self {
            // What Apple says of a Full HD movie of 30 frames per second (megabits per second).
            VideoCodec::ProRes => Some(of([45.0, 102.0, 147.0, 220.0, 330.0]) * 1e6 / 8.0 * blocks * fps / (120.0 * 67.5 * 29.97)),
            // Every frame weighs the same.
            VideoCodec::DnxHr => Some(blocks * of([5888.0, 18944.0, 28672.0, 28672.0, 57344.0]) / 255.0 * fps),
            _ => None,
        }
    }
}

/// Message when HDR is requested with H.264.
pub const NO_HDR_H264: &str = n_("HDR exports to HEVC, AV1, ProRes or DNxHR (H.264 stays 8-bit SDR)");

/// The most channels a movie has: those of a home cinema, in the order every format has them (left, right,
/// center, low effects, left and right behind).
pub const SURROUND: usize = 6;

#[derive(Copy, Clone, Debug, PartialEq)]
pub struct EncodeOptions {
    pub codec: VideoCodec,
    /// For the formats that have no quality to set.
    pub grade: Grade,
    /// What is transparent stays so, if the format can keep it; otherwise it is over black.
    pub clear: bool,
        /// Constant quality, on the scale of x264 (0 = lossless, 18 ≈ transparent, 23 = its default):
    /// the other encoders give the same picture for the same number.
    pub crf: u8,
    /// Encode on a graphics card, if one can; otherwise on the processor.
    pub fast: bool,
    /// For two channels: those of a home cinema get twice as much.
    pub audio_kbps: u32,
    /// The sound of a home cinema in AC-3, which its amplifiers know, instead of AAC.
    pub ac3: bool,
        /// HDR output (the project's); `None`: SDR Rec.709.
    pub hdr: Option<Hdr>,
}

impl Default for EncodeOptions {
    fn default() -> Self {
        EncodeOptions { codec: VideoCodec::H264, grade: Grade::High, clear: false, crf: 18, fast: false, audio_kbps: 320, ac3: false, hdr: None }
    }
}

impl EncodeOptions {
    /// What is transparent stays so.
    pub fn is_clear(&self) -> bool {
        self.clear && self.codec.supports_clear()
    }

    fn grade(&self) -> Grade {
        self.codec.grade(self.grade, self.hdr.is_some(), self.is_clear())
    }

    /// What its encoders take for each frame.
    pub fn coding(&self) -> Coding {
        let (codec, grade) = (self.codec, self.grade());
        let whole = codec == VideoCodec::Pictures || !codec.grades().is_empty() && grade == Grade::Full;
        let colors = if self.is_clear() { Colors::Clear } else if whole { Colors::Whole } else { Colors::Halved };
        // AV1 is always decoded in 10 bits where it is at all: smoother skies, for no larger a file.
        let deep = self.hdr.is_some() || matches!(codec, VideoCodec::Av1 | VideoCodec::ProRes) || codec == VideoCodec::DnxHr && grade >= Grade::High;
        Coding { deep, tall: matches!(codec, VideoCodec::ProRes | VideoCodec::DnxHr), hdr: self.hdr, colors }
    }

    /// What FFmpeg is told of a sound of so many channels.
    pub(crate) fn sound_args(&self, channels: usize) -> Vec<String> {
        let kbps = if channels > 2 { 2 * self.audio_kbps } else { self.audio_kbps };
        let args = match self.codec {
            VideoCodec::ProRes | VideoCodec::DnxHr | VideoCodec::Pictures => "-c:a pcm_s24le".to_owned(),
            // Beyond, it only gets heavier.
            VideoCodec::WebM => format!("-c:a libopus -b:a {}k", if channels > 2 { kbps.min(510) } else { kbps.min(256) }),
            _ if self.ac3 && channels > 2 => format!("-c:a ac3 -b:a {}k", kbps.clamp(320, 640)),
            _ => format!("-c:a aac -b:a {kbps}k"),
        };
        args.split(' ').map(str::to_owned).collect()
    }
}

/// What the end of a file is told: an MP4 begins by its index, to play while it comes.
pub(crate) fn ending(codec: VideoCodec) -> &'static [&'static str] {
    if codec.extension() == "mp4" { &["-movflags", "+faststart"] } else { &[] }
}

/// `size` as the encoders take it: whole pairs of pixels, the last column or line doubled.
pub fn even(size: (u32, u32)) -> (u32, u32) {
    (size.0.next_multiple_of(2), size.1.next_multiple_of(2))
}

/// The setting of an encoder that gives the picture x264 gives at `crf`.
///
/// Matched by measure (VMAF and PSNR, on photos moved slowly, whipped and shaken, with grain and
/// titles): the level each needs at 18, then its slope toward the better and the lighter. Not
/// measured: AV1 on AMD, and Intel (no such card at hand); they follow their makers' scales.
fn level(codec: VideoCodec, device: Device, crf: f32) -> f32 {
    let (at_18, better, lighter, most) = match (codec, device) {
        (VideoCodec::Av1, Device::Processor) => (20.0, 1.5, 2.25, 63.0),
        (VideoCodec::WebM, _) => (24.0, 1.5, 1.75, 63.0),
        (_, Device::Processor) => return crf,
        (VideoCodec::H264, Device::Nvidia) => (16.0, 1.0, 1.5, 51.0),
        (VideoCodec::Av1, Device::Nvidia) => (18.0, 1.5, 2.5, 63.0),
        (_, Device::Nvidia) => (18.0, 1.0, 1.75, 51.0),
        (VideoCodec::H264, Device::Amd) => (21.0, 1.0, 1.2, 51.0),
        (VideoCodec::Av1, Device::Amd) => (50.0, 5.0, 10.0, 255.0),
        (_, Device::Amd) => (22.0, 1.0, 1.0, 51.0),
        (VideoCodec::Av1, Device::Intel) => (22.0, 1.5, 1.75, 51.0),
        (_, Device::Intel) => (18.0, 1.0, 1.0, 51.0),
    };
    let d = crf - 18.0;
    (at_18 + d * if d < 0.0 { better } else { lighter }).round().clamp(1.0, most)
}

/// Mastering display (P3-D65) and MaxCLL of an HDR10 file: the peak, which the picture never exceeds
/// (it is clipped there). In units of 0.00002 and 0.0001 cd/m².
fn hdr10(h: &Hdr) -> (String, u32) {
    let peak = h.peak.round() as u32;
    (format!("G(13250,34500)B(7500,3000)R(34000,16000)WP(15635,16450)L({},1)", peak * 10_000), peak)
}

/// What FFmpeg is told before its input: the HDR10 metadata, for the encoders of the cards.
pub(crate) fn input_args(maker: Maker, hdr: Option<&Hdr>) -> Vec<String> {
    match hdr {
        Some(h) if maker.device != Device::Processor && h.transfer == HdrTransfer::Pq => {
            let (display, peak) = hdr10(h);
            ["-mastering_display".into(), display, "-content_light".into(), format!("{peak},0")].into()
        }
        _ => Vec::new(),
    }
}

/// The encoder and its settings, for `size` frames at `fps`. `crf`: finer than that of `opts`, whose place it
/// takes.
pub(crate) fn video_args(opts: &EncodeOptions, maker: Maker, crf: f32, size: (u32, u32), fps: f64) -> Vec<String> {
    let (codec, hdr, grade) = (opts.codec, opts.hdr.as_ref(), opts.grade());
    let q = level(codec, maker.device, crf).to_string();
    let rate = f64::from(size.0) * f64::from(size.1) * fps;
    let mut args;
    match maker.device {
        Device::Processor => match codec {
            VideoCodec::H264 => args = format!("-c:v libx264 -preset medium -crf {q}"),
            VideoCodec::Hevc => {
                let (primaries, trc, matrix) = tags(hdr);
                args = format!("-c:v libx265 -preset medium -crf {q} -x265-params log-level=error:colorprim={primaries}:transfer={trc}:colormatrix={matrix}:range=limited");
                if let Some(h) = hdr {
                    args += ":repeat-headers=1";
                    if h.transfer == HdrTransfer::Pq {
                        let (display, peak) = hdr10(h);
                        args += &format!(":hdr10=1:master-display={display}:max-cll={peak},0");
                    }
                }
            }
            VideoCodec::Av1 => {
                args = format!("-c:v libsvtav1 -preset 6 -crf {q}");
                if let Some(h) = hdr.filter(|h| h.transfer == HdrTransfer::Pq) {
                    let peak = h.peak.round();
                    args += &format!(" -svtav1-params mastering-display=G(0.265,0.69)B(0.15,0.06)R(0.68,0.32)WP(0.3127,0.329)L({peak},0.0001):content-light={peak},0");
                }
            }
            VideoCodec::WebM => {
                args = format!("-c:v libvpx-vp9 -deadline good -cpu-used 3 -row-mt 1 -tile-columns 3 -b:v 0 -crf {q} -g 240");
                if opts.is_clear() {
                    // It does not know how to look ahead in both of its pictures, the colors and the transparency.
                    args += " -auto-alt-ref 0";
                }
            }
            VideoCodec::ProRes => {
                args = format!("-c:v prores_ks -profile:v {} -vendor apl0", grade as usize);
                if opts.is_clear() {
                    args += " -alpha_bits 16";
                }
            }
            VideoCodec::DnxHr => args = format!("-c:v dnxhd -profile:v {}", ["dnxhr_lb", "dnxhr_sq", "dnxhr_hq", "dnxhr_hqx", "dnxhr_444"][grade as usize]),
            VideoCodec::Pictures => args = "-c:v png -compression_level 4 -pred up".to_owned(),
        },
        Device::Nvidia => {
            let name = match codec {
                VideoCodec::H264 => "h264_nvenc",
                VideoCodec::Av1 => "av1_nvenc",
                _ => "hevc_nvenc",
            };
            // Without a ceiling of our own, the card keeps to that of its lowest level (20 Mb/s in
            // Full HD) and spoils what moves; this one is that of a level all devices read.
            let most = if crf >= 18.0 && rate <= 1920.0 * 1088.0 * 60.5 { 60 } else { 240 };
            args = format!("-c:v {name} -rc vbr -cq {q} -b:v 0 -maxrate {most}M -bufsize {most}M");
            args += match (codec, maker.plain) {
                (_, true) => " -preset p5 -tune hq",
                // Its best mode: half as fast, and it loses the HDR10 metadata.
                (VideoCodec::Hevc | VideoCodec::Av1, false) if hdr.is_none() && rate <= 2560.0 * 1440.0 * 60.5 => " -preset p4 -tune uhq",
                _ => " -preset p5 -tune hq -bf 3 -b_ref_mode middle",
            };
        }
        Device::Amd => {
            args = match codec {
                VideoCodec::H264 => format!("-c:v h264_amf -rc cqp -qp_i {q} -qp_p {q} -qp_b {q} -profile:v high"),
                VideoCodec::Av1 => format!("-c:v av1_amf -rc cqp -qp_i {q} -qp_p {q}"),
                _ => format!("-c:v hevc_amf -rc cqp -qp_i {q} -qp_p {q} -profile:v {}", if hdr.is_some() { "main10" } else { "main" }),
            };
            if !maker.plain {
                args += " -usage transcoding -quality quality";
                // Otherwise it announces the highest level there is.
                if codec == VideoCodec::Hevc && rate <= 3840.0 * 2160.0 * 60.5 {
                    args += " -level 5.1";
                }
            }
        }
        Device::Intel => {
            let name = match codec {
                VideoCodec::H264 => "h264_qsv",
                VideoCodec::Av1 => "av1_qsv",
                _ => "hevc_qsv",
            };
            args = format!("-c:v {name} -global_quality {q}");
            if !maker.plain {
                args += " -preset slow";
            }
        }
    }
    if codec == VideoCodec::Hevc {
        args += " -tag:v hvc1";
    }
    args.split(' ').map(str::to_owned).collect()
}

/// Color tags: primaries, transfer, matrix.
fn tags(hdr: Option<&Hdr>) -> (&'static str, &'static str, &'static str) {
    match hdr.map(|h| h.transfer) {
        None => ("bt709", "bt709", "bt709"),
        Some(HdrTransfer::Pq) => ("bt2020", "smpte2084", "bt2020nc"),
        Some(HdrTransfer::Hlg) => ("bt2020", "arib-std-b67", "bt2020nc"),
    }
}

/// The filters between the pipe and the encoder. Color tags are set on the frames themselves
/// (`setparams`): output options alone are overridden by those of the filtered frames ("unknown").
/// The encoders of the processor take their planes apart: the same samples, in another order.
pub(crate) fn filters(opts: &EncodeOptions, maker: Maker) -> String {
    let (hdr, coding) = (opts.hdr.as_ref(), opts.coding());
    let (primaries, trc, matrix) = tags(hdr);
    let mut f = format!("setparams=color_primaries={primaries}:color_trc={trc}:colorspace={matrix}:range=tv");
    if opts.codec == VideoCodec::Pictures {
        let layout = match (opts.grade(), opts.is_clear()) {
            (Grade::Full, true) => "rgba64be",
            (Grade::Full, false) => "rgb48be",
            (_, true) => "rgba",
            (_, false) => "rgb24",
        };
        return format!("format={layout}");
    }
    if coding.colors != Colors::Halved {
        // Its colors are turned into those of a video first.
        let named = if hdr.is_some() { "bt2020" } else { "bt709" };
        let layout = match (opts.codec, opts.is_clear()) {
            (VideoCodec::WebM, _) => "yuva420p",
            (_, true) => "yuva444p10le",
            (_, false) => "yuv444p10le",
        };
        return format!("scale=out_color_matrix={named}:out_range=tv:sws_dither=none:flags=bicubic+accurate_rnd+full_chroma_inp,format={layout},{f}");
    }
    if maker.device == Device::Processor {
        f += match (coding.tall, coding.deep) {
            (false, false) => ",format=yuv420p",
            (false, true) => ",format=yuv420p10le",
            (true, false) => ",format=yuv422p",
            (true, true) => ",format=yuv422p10le",
        };
    }
    f
}

/// Ends an encoder from another thread, even while it is given a frame or finishes its file.
pub struct Ender(Arc<Mutex<Child>>);

impl Ender {
    pub fn end(&self) {
        let _ = lock(&self.0).kill();
    }
}

fn lock(child: &Mutex<Child>) -> MutexGuard<'_, Child> {
    child.lock().unwrap_or_else(|e| e.into_inner())
}

pub struct Encoder {
    child: Option<Arc<Mutex<Child>>>,
    stdin: Option<crate::pipe::To>,
    stderr: Option<JoinHandle<Vec<u8>>>,
    size: (u32, u32),
    coding: Coding,
    /// Kept while FFmpeg reads them.
    _along: Along,
    out: PathBuf,
}

/// One of the sounds of a movie.
#[derive(Clone)]
pub struct Track {
    /// What it is called in the file; empty: nothing.
    pub name: String,
    pub sound: Arc<Mix>,
}

impl Track {
    /// The only one, which needs no name.
    pub fn only(sound: Arc<Mix>) -> Track {
        Track { name: String::new(), sound }
    }
}

/// What goes in a movie with its picture.
#[derive(Clone, Default)]
pub struct Along {
    /// What is heard, the full mix first.
    pub sounds: Vec<Track>,
    /// Its chapters and its subtitles.
    pub words: Arc<Words>,
}

impl From<Vec<Track>> for Along {
    fn from(sounds: Vec<Track>) -> Along {
        Along { sounds, ..Along::default() }
    }
}

/// The sound of an export, complete, waiting in a file: an hour of it takes more than a gigabyte.
/// The file goes with it.
pub struct Mix {
    path: PathBuf,
    sample_rate: u32,
    channels: usize,
}

impl Mix {
    /// Writes the blocks `render` gives, one after the other.
    pub fn record(sample_rate: u32, channels: usize, render: impl FnOnce(&mut dyn FnMut(&AudioBuffer) -> Result<(), String>) -> Result<(), String>) -> Result<Arc<Mix>, String> {
        static NUMBER: AtomicU32 = AtomicU32::new(0);
        let failed = |e: std::io::Error| rveg_core::tr!("temporary audio file: {error}", error = e);
        let path = std::env::temp_dir().join(format!("rustyveg-export-{}-{}.f32", std::process::id(), NUMBER.fetch_add(1, Ordering::Relaxed)));
        let file = std::fs::File::create(&path).map_err(failed)?;
        let mix = Mix { path, sample_rate, channels };
        let mut to = BufWriter::with_capacity(1 << 20, file);
        render(&mut |block| {
            for i in 0..block.frames() {
                for ch in 0..channels {
                    to.write_all(&block.channel(ch)[i].to_le_bytes()).map_err(failed)?;
                }
            }
            Ok(())
        })?;
        to.flush().map_err(failed)?;
        Ok(Arc::new(mix))
    }

    pub fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    pub fn channels(&self) -> usize {
        self.channels
    }

    pub fn seconds(&self) -> f64 {
        let bytes = std::fs::metadata(&self.path).map_or(0, |m| m.len());
        bytes as f64 / 4.0 / self.channels.max(1) as f64 / f64::from(self.sample_rate.max(1))
    }

    /// Everything goes through `work`, block after block, in its place; what comes out of it is `late` samples
    /// late.
    pub fn rework(&self, late: usize, mut work: impl FnMut(&mut AudioBuffer) -> Result<(), String>) -> Result<(), String> {
        const BLOCK: usize = 1 << 14;
        let failed = |e: std::io::Error| rveg_core::tr!("temporary audio file: {error}", error = e);
        let (from, to) = (std::fs::File::open(&self.path).map_err(failed)?, std::fs::File::options().write(true).open(&self.path).map_err(failed)?);
        let (mut from, mut to) = (BufReader::with_capacity(1 << 20, from), BufWriter::with_capacity(1 << 20, to));
        let step = 4 * self.channels.max(1);
        let frames = std::fs::metadata(&self.path).map_err(failed)?.len() as usize / step;
        let (mut block, mut bytes, mut at) = (AudioBuffer::default(), Vec::new(), 0);
        while at < frames + late {
            let n = BLOCK.min(frames + late - at);
            // After its end, silence: until the last sample is out.
            bytes.clear();
            bytes.resize(n * step, 0);
            from.read_exact(&mut bytes[..n.min(frames.saturating_sub(at)) * step]).map_err(failed)?;
            block.resize(self.channels, n);
            for (i, x) in bytes.chunks_exact(4).enumerate() {
                block.channel_mut(i % self.channels)[i / self.channels] = f32::from_le_bytes([x[0], x[1], x[2], x[3]]);
            }
            work(&mut block)?;
            // It is written behind what is read.
            for i in late.saturating_sub(at).min(n)..n {
                for ch in 0..self.channels {
                    to.write_all(&block.channel(ch)[i].to_le_bytes()).map_err(failed)?;
                }
            }
            at += n;
        }
        to.flush().map_err(failed)
    }

    /// Gives it to FFmpeg, as its next input.
    pub(crate) fn input(&self, cmd: &mut Command) {
        cmd.args(["-f", "f32le", "-ar", &self.sample_rate.to_string(), "-ac", &self.channels.to_string()]);
        if self.channels == SURROUND {
            cmd.args(["-channel_layout", "5.1"]);
        }
        cmd.arg("-i").arg(&self.path);
    }

    /// A sound that is in memory.
    pub fn of(sound: &AudioBuffer, sample_rate: u32) -> Result<Arc<Mix>, String> {
        Mix::record(sample_rate, sound.channels(), |write| write(sound))
    }
}

impl Drop for Mix {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

impl Encoder {
    /// Starts encoding `out` with the first of [`cards::encoders`]; `along`: what is heard, and the rest. For
    /// [`VideoCodec::Pictures`], `out` says where the number goes ("Trip_%04d.png"), and there is nothing else.
    pub fn start(out: &Path, width: u32, height: u32, rate: FrameRate, along: impl Into<Along>, opts: &EncodeOptions) -> Result<Encoder, String> {
        let maker = cards::encoders(opts.codec, opts.hdr.is_some(), (width, height), opts.fast, &|| false).first().copied().ok_or_else(|| tr(cards::NO_AV1))?;
        Encoder::start_with(maker, out, width, height, rate, along, opts)
    }

    /// Like [`Encoder::start`], with this encoder.
    #[allow(clippy::too_many_arguments)]
    pub fn start_with(maker: Maker, out: &Path, width: u32, height: u32, rate: FrameRate, along: impl Into<Along>, opts: &EncodeOptions) -> Result<Encoder, String> {
        let tools = tools().ok_or_else(|| tr(NO_FFMPEG))?;
        if opts.hdr.is_some() && !opts.codec.supports_hdr() {
            return Err(tr(NO_HDR_H264).into());
        }
        let hdr = opts.hdr.as_ref();
        let coding = opts.coding();
        let (w, h) = coding.size(width, height);
        let mut cmd = command(&tools.ffmpeg);
        // SVT-AV1 writes its settings on the error output whatever FFmpeg is told.
        cmd.env("SVT_LOG", "1");
        cmd.args(["-y", "-v", "error"])
            .args(input_args(maker, hdr))
            .args(["-f", "rawvideo", "-pix_fmt", coding.ffmpeg(), "-s", &format!("{w}x{h}"), "-framerate", &format!("{}/{}", rate.num, rate.den), "-i", "-"]);
        let pictures = opts.codec == VideoCodec::Pictures;
        let along = if pictures { Along::default() } else { along.into() };
        let (sounds, words) = (&along.sounds, &along.words);
        sounds.iter().for_each(|t| t.sound.input(&mut cmd));
        words.inputs(&mut cmd);
        cmd.args(["-map", "0:v:0"]);
        for i in 0..sounds.len() {
            cmd.args(["-map", &format!("{}:a:0", i + 1)]);
        }
        cmd.args(["-vf", &filters(opts, maker)]);
        cmd.args(video_args(opts, maker, f32::from(opts.crf), (w, h), rate.fps()));
        if pictures {
            cmd.args(["-f", "image2", "-start_number", "1"]);
        } else {
            let (primaries, trc, matrix) = tags(hdr);
            cmd.args(["-colorspace", matrix, "-color_primaries", primaries, "-color_trc", trc, "-color_range", "tv"]);
        }
        cmd.args(sounds.first().map_or(Vec::new(), |t| opts.sound_args(t.sound.channels)));
        if sounds.len() > 1 {
            for (i, t) in sounds.iter().enumerate() {
                // Some programs read one of them, some the other.
                cmd.args([format!("-metadata:s:a:{i}"), format!("title={}", t.name), format!("-metadata:s:a:{i}"), format!("handler_name={}", t.name)]);
                // Players that play all those that are on would play the mix and its parts together.
                cmd.args([format!("-disposition:a:{i}"), if i == 0 { "default" } else { "0" }.to_owned()]);
            }
        }
        words.outputs(&mut cmd, 1 + sounds.len(), opts.codec);
        cmd.args(ending(opts.codec)).arg(out).stdout(Stdio::null()).stderr(Stdio::piped());
        let (mut child, stdin) = crate::pipe::write(&mut cmd).map_err(|e| format!("ffmpeg: {e}"))?;
        let mut err = child.stderr.take().ok_or_else(|| rveg_core::tr!("ffmpeg: no error output"))?;
        // The error output is drained continuously, otherwise FFmpeg could block.
        let stderr = std::thread::spawn(move || {
            let mut v = Vec::new();
            let _ = err.read_to_end(&mut v);
            v
        });
        Ok(Encoder { child: Some(Arc::new(Mutex::new(child))), stdin: Some(stdin), stderr: Some(stderr), size: (width, height), coding, _along: along, out: out.to_path_buf() })
    }

    pub fn ender(&self) -> Option<Ender> {
        self.child.clone().map(Ender)
    }

    /// What it takes for each frame ([`Encoder::write`]).
    pub fn coding(&self) -> &Coding {
        &self.coding
    }

    /// The next frame, already in the encoder's coding.
    pub fn write(&mut self, coded: &[u8]) -> Result<(), String> {
        let expected = self.coding.bytes(self.size.0, self.size.1);
        if coded.len() != expected {
            return Err(rveg_core::tr!("frame of {got} instead of {expected}", got = coded.len(), expected = expected));
        }
        let stdin = self.stdin.as_mut().ok_or_else(|| rveg_core::tr!("encoder closed"))?;
        if stdin.write_all(coded).is_err() {
            // FFmpeg stopped: its error message says why.
            self.stdin = None;
            return Err(self.wait().err().unwrap_or_else(|| rveg_core::tr!("FFmpeg stopped").into()));
        }
        Ok(())
    }

    /// The next frame, converted here.
    pub fn write_frame(&mut self, frame: &Frame) -> Result<(), String> {
        if frame.size() != self.size {
            return Err(rveg_core::tr!("frame of {got} instead of {expected}", got = format!("{:?}", frame.size()), expected = format!("{:?}", self.size)));
        }
        self.write(&self.coding.code(frame))
    }

    fn wait(&mut self) -> Result<(), String> {
        self.stdin = None;
        // This ends with FFmpeg, and leaves it to an [`Ender`] meanwhile.
        let stderr = self.stderr.take().and_then(|h| h.join().ok()).unwrap_or_default();
        let status = self.child.take().map(|c| lock(&c).wait());
        match status {
            Some(Ok(s)) if s.success() => Ok(()),
            Some(Ok(_)) => Err(format!("FFmpeg: {}", first_error(&stderr))),
            Some(Err(e)) => Err(format!("FFmpeg: {e}")),
            None => Err(rveg_core::tr!("encoder already closed").into()),
        }
    }

        /// Finishes the file.
    pub fn finish(mut self) -> Result<(), String> {
        self.wait()
    }

        /// Aborts: stops FFmpeg and deletes the incomplete file.
    pub fn cancel(mut self) {
        self.stop();
        let _ = std::fs::remove_file(&self.out);
    }

    fn stop(&mut self) {
        self.stdin = None;
        if let Some(c) = self.child.take() {
            let mut c = lock(&c);
            let _ = c.kill();
            let _ = c.wait();
        }
    }
}

impl Drop for Encoder {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_mix_goes_through_something_that_answers_late() {
        let n = 40_000;
        let x = AudioBuffer::from_channels(vec![(0..n).map(|i| i as f32).collect(), (0..n).map(|i| -(i as f32)).collect()]);
        let mix = Mix::of(&x, 48_000).unwrap();
        let late = 700;
        let mut line = std::collections::VecDeque::from(vec![[0.0f32; 2]; late]);
        mix.rework(late, |b| {
            for i in 0..b.frames() {
                line.push_back([b.channel(0)[i], b.channel(1)[i]]);
                let [l, r] = line.pop_front().unwrap();
                (b.channel_mut(0)[i], b.channel_mut(1)[i]) = (l * 2.0, r);
            }
            Ok(())
        })
        .unwrap();
        let bytes = std::fs::read(&mix.path).unwrap();
        let all: Vec<f32> = bytes.chunks_exact(4).map(|b| f32::from_le_bytes([b[0], b[1], b[2], b[3]])).collect();
        assert_eq!(all.len(), 2 * n);
        assert!(all.chunks_exact(2).enumerate().all(|(i, x)| x == [2.0 * i as f32, -(i as f32)]));
        assert!(mix.rework(0, |_| Err("no".into())).is_err());
    }

    #[test]
    fn an_encoder_is_ended_from_elsewhere_while_it_is_at_work() {
        if tools().is_none() {
            return eprintln!("FFmpeg missing: test skipped");
        }
        let out = std::env::temp_dir().join(format!("rustyveg-ended-{}.mov", std::process::id()));
        let opts = EncodeOptions { codec: VideoCodec::ProRes, ..Default::default() };
        let mut enc = Encoder::start(&out, 1920, 1080, FrameRate::FPS_30, Vec::new(), &opts).unwrap();
        let frame = vec![0; enc.coding().bytes(1920, 1080)];
        let ender = enc.ender().unwrap();
        // Frames for ever: only its end stops them.
        let written = std::thread::scope(|s| {
            let work = s.spawn(|| while enc.write(&frame).is_ok() {});
            std::thread::sleep(std::time::Duration::from_millis(100));
            ender.end();
            work.join()
        });
        written.unwrap();
        assert!(enc.finish().is_err());
        ender.end();
        std::fs::remove_file(&out).ok();
    }

    #[test]
    fn a_quality_setting_is_one_picture_for_all() {
        for codec in [VideoCodec::H264, VideoCodec::Hevc, VideoCodec::Av1] {
            for device in [Device::Processor, Device::Nvidia, Device::Amd, Device::Intel] {
                let levels: Vec<f32> = (0..=51).map(|crf| level(codec, device, crf as f32)).collect();
                assert!(levels.is_sorted() && levels[12..=30].windows(2).all(|w| w[0] < w[1]), "{codec:?} {device:?}: {levels:?}");
            }
        }
        assert_eq!(level(VideoCodec::H264, Device::Processor, 0.0), 0.0, "lossless stays so");
        assert_eq!((level(VideoCodec::H264, Device::Nvidia, 18.0), level(VideoCodec::H264, Device::Nvidia, 26.0)), (16.0, 28.0));
        assert_eq!(level(VideoCodec::H264, Device::Nvidia, 0.0), 1.0, "never the encoder's own choice (0)");
    }
}
