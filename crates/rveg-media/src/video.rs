//! Random-access video decoding through an `ffmpeg` process.
//!
//! The engine asks for frame *n* in any order. Decoder processes are kept open while requests move
//! forward (playback, rendering); a request backwards or far ahead starts FFmpeg with a precise
//! seek (`-ss` before `-i`: jump to the keyframe, then decode up to the wanted frame). Up to
//! [`MAX_DECODERS`] decoders per file: the same file is often read at several places at once (a
//! clip cut in two with a transition between the pieces, an export while the preview runs).
//! Decoded frames stay in a small cache: in 8 bits, or in 10 bits for sources that have more
//! (camera log, HDR, ProRes), at the same bit rate.
//!
//! The frame rate is made constant (`fps`): frame *n* is always the one at time n / rate, even for
//! a variable-rate phone video.

use std::collections::VecDeque;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdout, Stdio};
use std::sync::{Arc, Mutex};

use rveg_core::i18n::tr;
use rveg_core::{FrameRate, Time};
use rveg_video::{Frame, VideoSource};

use crate::probe::VideoInfo;
use crate::tools::{NO_FFMPEG, command, first_error, tools};

/// Maximum memory of a media's frame cache.
const CACHE_BYTES: usize = 384 << 20;
/// Beyond this forward gap, restarting with a seek costs less than decoding.
const MAX_FORWARD: i64 = 90;
/// Frames decoded before the requested one after a seek.
const PREROLL: i64 = 8;
/// Simultaneous read positions of the same file.
pub const MAX_DECODERS: usize = 4;

/// Seek to frame `index`, plus a frame-rate filter that makes the first output frame exactly
/// that one.
///
/// The seek aims ¼ frame before the target (FFmpeg then shifts the timestamps so that this point
/// becomes 0) and the output grid is anchored on the target (`start_time` = ¼ frame): grid slot
/// *k* is the file's time (index + k) / rate, as with decoding from the start. Aiming half a
/// frame would leave the filter's rounding hesitating between two frames.
fn seek_args(cmd: &mut std::process::Command, index: i64, rate: FrameRate) -> String {
    let frame = 1.0 / rate.fps();
    if index > 0 {
        cmd.args(["-ss", &format!("{:.6}", (index as f64 - 0.25) * frame)]);
        format!("fps={}/{}:start_time={:.6}", rate.num, rate.den, 0.25 * frame)
    } else {
        format!("fps={}/{}:start_time=0", rate.num, rate.den)
    }
}

struct Decoder {
    child: Child,
    out: ChildStdout,
    next: i64,
        /// Last use (the oldest is closed first).
    used: u64,
}

impl Drop for Decoder {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[derive(Default)]
struct State {
    decoders: Vec<Decoder>,
    clock: u64,
    cache: VecDeque<(i64, Arc<Vec<u8>>)>,
        /// Last frame actually present (the announced duration may be a bit optimistic).
    end: Option<i64>,
    error: Option<String>,
    spawns: u32,
}

/// Pixels requested from FFmpeg: 8 bits, or 10 bits packed into 32 (same bit rate, no
/// transparency), or 16 bits with transparency.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Pixels {
    Rgba8,
    Rgb10,
    Rgba16,
}

impl Pixels {
    fn of(info: &VideoInfo) -> Pixels {
        match (info.deep(), info.has_alpha()) {
            (false, _) => Pixels::Rgba8,
            (true, false) => Pixels::Rgb10,
            (true, true) => Pixels::Rgba16,
        }
    }

    fn ffmpeg(self) -> &'static str {
        match self {
            Pixels::Rgba8 => "rgba",
            Pixels::Rgb10 => "x2rgb10le",
            Pixels::Rgba16 => "rgba64le",
        }
    }

    fn bytes(self) -> usize {
        match self {
            Pixels::Rgba8 | Pixels::Rgb10 => 4,
            Pixels::Rgba16 => 8,
        }
    }

    fn frame(self, width: u32, height: u32, data: &[u8]) -> Frame {
        match self {
            Pixels::Rgba8 => Frame::from_rgba8(width, height, data),
            Pixels::Rgb10 => Frame::from_x2rgb10(width, height, data),
            Pixels::Rgba16 => Frame::from_rgba16(width, height, data),
        }
    }
}

pub struct FfmpegVideo {
    path: PathBuf,
    info: VideoInfo,
    pixels: Pixels,
    frames: i64,
    cache_frames: usize,
    state: Mutex<State>,
}

impl std::fmt::Debug for FfmpegVideo {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FfmpegVideo").field("path", &self.path).field("info", &self.info).finish()
    }
}

impl FfmpegVideo {
    pub fn new(path: &Path, info: VideoInfo) -> FfmpegVideo {
        let pixels = Pixels::of(&info);
        let bytes = info.width as usize * info.height as usize * pixels.bytes();
        FfmpegVideo {
            path: path.to_path_buf(),
            pixels,
            frames: info.frame_count(),
            cache_frames: (CACHE_BYTES / bytes.max(1)).clamp(4, 240),
            info,
            state: Mutex::new(State::default()),
        }
    }

    pub fn info(&self) -> &VideoInfo {
        &self.info
    }

        /// Number of FFmpeg launches (for performance tests).
    pub fn spawns(&self) -> u32 {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).spawns
    }

        /// Last decoding error, if there was one.
    pub fn error(&self) -> Option<String> {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).error.clone()
    }

    fn frame_bytes(&self) -> usize {
        self.info.width as usize * self.info.height as usize * self.pixels.bytes()
    }

    fn spawn(&self, index: i64) -> Result<Decoder, String> {
        let tools = tools().ok_or_else(|| tr(NO_FFMPEG))?;
        let rate = self.info.frame_rate;
        let mut cmd = command(&tools.ffmpeg);
        cmd.args(["-v", "error", "-nostdin"]);
        let filter = seek_args(&mut cmd, index, rate);
        cmd.arg("-i")
            .arg(&self.path)
            .args(["-map", "0:v:0", "-an", "-sn", "-dn"])
            .args(["-vf", &filter])
            .args(["-pix_fmt", self.pixels.ffmpeg(), "-f", "rawvideo", "-"])
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        let mut child = cmd.spawn().map_err(|e| format!("ffmpeg: {e}"))?;
        let out = child.stdout.take().ok_or_else(|| rveg_core::tr!("ffmpeg: no output"))?;
        Ok(Decoder { child, out, next: index, used: 0 })
    }

        /// RGBA pixels of frame `n` (already clamped).
    fn rgba(&self, n: i64) -> Option<Arc<Vec<u8>>> {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let n = st.end.map_or(n, |end| n.min(end));
        if let Some((_, data)) = st.cache.iter().find(|(i, _)| *i == n) {
            return Some(data.clone());
        }
        st.clock += 1;
        let clock = st.clock;
        // The nearest decoder upstream of the wanted frame, otherwise a new one.
        let best = st.decoders.iter().enumerate().filter(|(_, d)| d.next <= n && n - d.next <= MAX_FORWARD).max_by_key(|(_, d)| d.next).map(|(i, _)| i);
        let mut decoder = match best {
            Some(i) => st.decoders.swap_remove(i),
            None => {
                if st.decoders.len() >= MAX_DECODERS {
                    if let Some(oldest) = st.decoders.iter().enumerate().min_by_key(|(_, d)| d.used).map(|(i, _)| i) {
                        st.decoders.swap_remove(oldest);
                    }
                }
                // A few frames ahead: render threads ask for frames out of order.
                match self.spawn((n - PREROLL).max(0)) {
                    Ok(d) => {
                        st.spawns += 1;
                        d
                    }
                    Err(e) => {
                        st.error = Some(e);
                        return None;
                    }
                }
            }
        };
        decoder.used = clock;
        let size = self.frame_bytes();
        loop {
            let mut buf = vec![0u8; size];
            match decoder.out.read_exact(&mut buf) {
                Ok(()) => {
                    let i = decoder.next;
                    decoder.next += 1;
                    let data = Arc::new(buf);
                    if !st.cache.iter().any(|(j, _)| *j == i) {
                        st.cache.push_back((i, data.clone()));
                        while st.cache.len() > self.cache_frames {
                            st.cache.pop_front();
                        }
                    }
                    if i >= n {
                        st.decoders.push(decoder);
                        return Some(data);
                    }
                }
                Err(_) => {
                    // End of file before the wanted frame: the video is shorter than announced.
                    let last = decoder.next - 1;
                    drop(decoder);
                    if last < 0 {
                        st.error.get_or_insert_with(|| rveg_core::tr!("decoding failed").into());
                        return None;
                    }
                    let end = st.end.map_or(last, |e| e.min(last));
                    st.end = Some(end);
                    drop(st);
                    return self.rgba(end);
                }
            }
        }
    }
}

impl VideoSource for FfmpegVideo {
    fn size(&self) -> (u32, u32) {
        (self.info.width, self.info.height)
    }

    fn frame_rate(&self) -> FrameRate {
        self.info.frame_rate
    }

    fn duration(&self) -> Option<Time> {
        Some(self.info.frame_rate.time_of_frame(self.frames))
    }

    fn color_space(&self) -> rveg_video::color::ColorSpace {
        self.info.color_space()
    }

    fn frame(&self, index: i64) -> Frame {
        let n = index.clamp(0, self.frames - 1);
        match self.rgba(n) {
            Some(data) => self.pixels.frame(self.info.width, self.info.height, &data),
            None => Frame::new(self.info.width, self.info.height),
        }
    }

    fn thumbnail(&self, index: i64, width: u32, height: u32) -> Frame {
        let (width, height) = (width.max(1), height.max(1));
        let n = index.clamp(0, self.frames - 1);
        // Already decoded for playback: we shrink it.
        let cached = self.state.lock().unwrap_or_else(|e| e.into_inner()).cache.iter().find(|(i, _)| *i == n).map(|(_, d)| d.clone());
        if let Some(data) = cached {
            return self.pixels.frame(self.info.width, self.info.height, &data).downscale(width, height);
        }
        // Otherwise, a separate decode, shrunk by FFmpeg: playback is not disturbed.
        let Some(tools) = tools() else { return Frame::new(width, height) };
        let mut cmd = command(&tools.ffmpeg);
        cmd.args(["-v", "error", "-nostdin"]);
        let filter = seek_args(&mut cmd, n, self.info.frame_rate);
        let out = cmd
            .arg("-i")
            .arg(&self.path)
            .args(["-map", "0:v:0", "-an", "-frames:v", "1"])
            .args(["-vf", &format!("{filter},scale={width}:{height}:flags=area")])
            .args(["-pix_fmt", "rgba", "-f", "rawvideo", "-"])
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .output();
        match out {
            Ok(o) if o.stdout.len() == width as usize * height as usize * 4 => Frame::from_rgba8(width, height, &o.stdout),
            _ => Frame::new(width, height),
        }
    }
}

/// Still image (PNG, JPEG…), transparency included.
#[derive(Debug)]
pub struct StillImage {
    frame: Frame,
    rate: FrameRate,
}

impl StillImage {
    pub fn load(path: &Path, info: &VideoInfo, rate: FrameRate) -> Result<StillImage, String> {
        let tools = tools().ok_or_else(|| tr(NO_FFMPEG))?;
        let out = command(&tools.ffmpeg)
            .args(["-v", "error", "-nostdin", "-i"])
            .arg(path)
            .args(["-map", "0:v:0", "-frames:v", "1", "-pix_fmt", "rgba64le", "-f", "rawvideo", "-"])
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .output()
            .map_err(|e| format!("ffmpeg: {e}"))?;
        let expected = info.width as usize * info.height as usize * 8;
        if !out.status.success() || out.stdout.len() != expected {
            return Err(rveg_core::tr!("unreadable image ({error})", error = first_error(&out.stderr)));
        }
        Ok(StillImage { frame: Frame::from_rgba16(info.width, info.height, &out.stdout), rate })
    }
}

impl VideoSource for StillImage {
    fn size(&self) -> (u32, u32) {
        self.frame.size()
    }

    fn frame_rate(&self) -> FrameRate {
        self.rate
    }

    fn duration(&self) -> Option<Time> {
        None
    }

    fn frame(&self, _: i64) -> Frame {
        self.frame.clone()
    }
}
