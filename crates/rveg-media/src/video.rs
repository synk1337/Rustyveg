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
//!
//! A picture that is about to be reduced (preview at ½ or ¼) is reduced by FFmpeg: half as much
//! work per frame in 4K, most of it being the transfer and the conversion of the pixels. And a
//! light copy ([`crate::Proxy`]) can stand for the file where speed matters.
//!
//! The frame rate is made constant (`fps`): frame *n* is always the one at time n / rate, even for
//! a variable-rate phone video.

use std::collections::VecDeque;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdout, Stdio};
use std::sync::{Arc, Mutex, OnceLock, RwLock};

use rveg_core::i18n::tr;
use rveg_core::{FrameRate, Time};
use rveg_video::yuv::Layout;
use rveg_video::{Frame, Picture, Planes, VideoSource};

use crate::probe::VideoInfo;
use crate::proxy::Proxy;
use crate::tools::{NO_FFMPEG, command, first_error, tools};

/// Maximum memory of a media's frame cache.
const CACHE_BYTES: usize = 384 << 20;
/// Beyond this forward gap, restarting with a seek costs less than decoding.
const MAX_FORWARD: i64 = 90;
/// Frames decoded before the requested one after a seek.
const PREROLL: i64 = 8;
/// Frames a decoder already open goes through in no time.
const NEAR: i64 = 2;
/// Frames kept whatever their size.
const LEAST_KEPT: usize = 4;
/// Simultaneous read positions of the same file.
pub const MAX_DECODERS: usize = 4;

/// Seek to frame `index`, plus a frame-rate filter that makes the first output frame exactly
/// that one.
///
/// The seek aims ¼ frame before the target (FFmpeg then shifts the timestamps so that this point
/// becomes 0) and the output grid is anchored on the target (`start_time` = ¼ frame): grid slot
/// *k* is the file's time (index + k) / rate, as with decoding from the start. Aiming half a
/// frame would leave the filter's rounding hesitating between two frames.
pub(crate) fn seek_args(cmd: &mut std::process::Command, index: i64, rate: FrameRate) -> String {
    let frame = 1.0 / rate.fps();
    if index > 0 {
        cmd.args(["-ss", &format!("{:.6}", (index as f64 - 0.25) * frame)]);
        format!("fps={}/{}:start_time={:.6}", rate.num, rate.den, 0.25 * frame)
    } else {
        format!("fps={}/{}:start_time=0", rate.num, rate.den)
    }
}

/// Flags of FFmpeg's conversion to RGB: by default it rounds down, one to two levels of 255 darker
/// than the file. Exact, it takes no longer.
pub(crate) const EXACT: &str = "accurate_rnd+full_chroma_int";

struct Decoder {
    child: Child,
    out: ChildStdout,
    next: i64,
    /// Its frames are reduced this many times.
    by: u32,
    /// Last use (the oldest is closed first).
    used: u64,
}

/// A decoded frame, reduced `by` times.
struct Kept {
    n: i64,
    by: u32,
    data: Arc<Vec<u8>>,
}

impl Drop for Decoder {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl State {
    /// Frame `n`, reduced `by` times or less: the smallest one kept.
    fn kept(&self, n: i64, by: u32) -> Option<(Arc<Vec<u8>>, u32)> {
        self.cache.iter().filter(|k| k.n == n && k.by <= by).max_by_key(|k| k.by).map(|k| (k.data.clone(), k.by))
    }

    fn keep(&mut self, n: i64, by: u32, data: Arc<Vec<u8>>) {
        if self.cache.iter().any(|k| k.n == n && k.by == by) {
            return;
        }
        self.cache.push_back(Kept { n, by, data });
        let mut bytes: usize = self.cache.iter().map(|k| k.data.len()).sum();
        while self.cache.len() > LEAST_KEPT && bytes > CACHE_BYTES {
            bytes -= self.cache.pop_front().map_or(0, |k| k.data.len());
        }
    }
}

#[derive(Default)]
struct State {
    decoders: Vec<Decoder>,
    clock: u64,
    cache: VecDeque<Kept>,
    /// Last frame actually present (the announced duration may be a bit optimistic).
    end: Option<i64>,
    error: Option<String>,
    spawns: u32,
}

/// Pixels requested from FFmpeg: the samples of the file as they are, whenever the engine can turn
/// them into RGB itself (FFmpeg takes several times longer over it than over decoding), otherwise
/// 8 bits, or 10 bits packed into 32 (same bit rate, no transparency), or 16 bits with transparency.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Pixels {
    Rgba8,
    Rgb10,
    Rgba16,
    Yuv(Layout),
}

impl Pixels {
    fn of(info: &VideoInfo) -> Pixels {
        match (info.layout(), info.deep(), info.has_alpha()) {
            (Some(layout), ..) => Pixels::Yuv(layout),
            (_, false, _) => Pixels::Rgba8,
            (_, true, false) => Pixels::Rgb10,
            (_, true, true) => Pixels::Rgba16,
        }
    }

    /// Those of a frame reduced `by` times: its chroma, reduced less, is then full size.
    fn reduced(self, by: u32) -> Pixels {
        match self {
            Pixels::Yuv(layout) if by > 1 => Pixels::Yuv(Layout { across: 1, down: 1, ..layout }),
            pixels => pixels,
        }
    }

    fn ffmpeg(self) -> &'static str {
        match self {
            Pixels::Rgba8 => "rgba",
            Pixels::Rgb10 => "x2rgb10le",
            Pixels::Rgba16 => "rgba64le",
            Pixels::Yuv(l) => match (l.across, l.down, l.bits) {
                (2, 2, 8) => "yuv420p",
                (2, 1, 8) => "yuv422p",
                (_, _, 8) => "yuv444p",
                (2, 2, 10) => "yuv420p10le",
                (2, 1, 10) => "yuv422p10le",
                (_, _, 10) => "yuv444p10le",
                (2, 2, _) => "yuv420p12le",
                (2, 1, _) => "yuv422p12le",
                _ => "yuv444p12le",
            },
        }
    }

    /// Bytes of a frame.
    fn bytes(self, width: u32, height: u32) -> usize {
        let pixels = width as usize * height as usize;
        match self {
            Pixels::Rgba8 | Pixels::Rgb10 => pixels * 4,
            Pixels::Rgba16 => pixels * 8,
            Pixels::Yuv(layout) => layout.bytes(width, height),
        }
    }

    fn picture(self, width: u32, height: u32, data: &Arc<Vec<u8>>) -> Picture {
        match self {
            Pixels::Rgba8 => Picture::Rgb(Frame::from_rgba8(width, height, data)),
            Pixels::Rgb10 => Picture::Rgb(Frame::from_x2rgb10(width, height, data)),
            Pixels::Rgba16 => Picture::Rgb(Frame::from_rgba16(width, height, data)),
            Pixels::Yuv(layout) => Picture::Yuv(Planes::new(width, height, layout, data.clone())),
        }
    }
}

pub struct FfmpegVideo {
    path: PathBuf,
    info: VideoInfo,
    pixels: Pixels,
    frames: i64,
    state: Mutex<State>,
    proxy: RwLock<Option<Arc<Proxy>>>,
}

impl std::fmt::Debug for FfmpegVideo {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FfmpegVideo").field("path", &self.path).field("info", &self.info).finish()
    }
}

impl FfmpegVideo {
    pub fn new(path: &Path, info: VideoInfo) -> FfmpegVideo {
        let pixels = Pixels::of(&info);
        FfmpegVideo {
            path: path.to_path_buf(),
            pixels,
            frames: info.frame_count(),
            info,
            state: Mutex::new(State::default()),
            proxy: RwLock::new(None),
        }
    }

    pub fn info(&self) -> &VideoInfo {
        &self.info
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Gives the video its light copy, or takes it away.
    pub fn set_proxy(&self, proxy: Option<Arc<Proxy>>) {
        *self.proxy.write().unwrap_or_else(|e| e.into_inner()) = proxy;
    }

    pub fn proxy(&self) -> Option<Arc<Proxy>> {
        self.proxy.read().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// Size of the frames reduced `by` times.
    fn reduced(&self, by: u32) -> (u32, u32) {
        (self.info.width.div_ceil(by), self.info.height.div_ceil(by))
    }

    /// How many times the frames can be reduced for a picture shown at `size`. With transparency,
    /// never: FFmpeg would mix the color of what is transparent into the edges.
    fn reduction(&self, size: (u32, u32)) -> u32 {
        let fits = |by: u32| {
            let (w, h) = self.reduced(by);
            w >= size.0 && h >= size.1
        };
        if self.pixels == Pixels::Rgba16 || self.info.has_alpha() { 1 } else { [8, 4, 2].into_iter().find(|by| fits(*by)).unwrap_or(1) }
    }

    fn decoded(&self, n: i64, by: u32) -> Picture {
        match self.data(n, by) {
            Some((data, by)) => {
                let (w, h) = self.reduced(by);
                self.pixels.reduced(by).picture(w, h, &data)
            }
            None => Picture::Rgb(Frame::new(self.info.width, self.info.height)),
        }
    }

        /// Number of FFmpeg launches (for performance tests).
    pub fn spawns(&self) -> u32 {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).spawns
    }

        /// Last decoding error, if there was one.
    pub fn error(&self) -> Option<String> {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).error.clone()
    }

    fn spawn(&self, index: i64, by: u32) -> Result<Decoder, String> {
        let tools = tools().ok_or_else(|| tr(NO_FFMPEG))?;
        let rate = self.info.frame_rate;
        let mut cmd = command(&tools.ffmpeg);
        cmd.args(["-v", "error", "-nostdin"]);
        let mut filter = seek_args(&mut cmd, index, rate);
        if by > 1 {
            let (w, h) = self.reduced(by);
            filter += &format!(",scale={w}:{h}:flags=area+{EXACT}");
        } else if !matches!(self.pixels, Pixels::Yuv(_)) {
            filter += &format!(",scale=flags=bicubic+{EXACT}");
        }
        let pixels = self.pixels.reduced(by);
        cmd.arg("-i")
            .arg(&self.path)
            .args(["-map", "0:v:0", "-an", "-sn", "-dn"])
            .args(["-vf", &filter])
            .args(["-pix_fmt", pixels.ffmpeg(), "-f", "rawvideo", "-"])
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        let mut child = cmd.spawn().map_err(|e| format!("ffmpeg: {e}"))?;
        let out = child.stdout.take().ok_or_else(|| rveg_core::tr!("ffmpeg: no output"))?;
        Ok(Decoder { child, out, next: index, by, used: 0 })
    }

    /// Pixels of frame `n` (already clamped) reduced `by` times, or less if it was already
    /// decoded: with the reduction found.
    fn data(&self, n: i64, by: u32) -> Option<(Arc<Vec<u8>>, u32)> {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let n = st.end.map_or(n, |end| n.min(end));
        if let Some(kept) = st.kept(n, by) {
            return Some(kept);
        }
        st.clock += 1;
        let clock = st.clock;
        // The nearest decoder upstream of the wanted frame, otherwise a new one.
        let best = st.decoders.iter().enumerate().filter(|(_, d)| d.by == by && d.next <= n && n - d.next <= MAX_FORWARD).max_by_key(|(_, d)| d.next).map(|(i, _)| i);
        let mut decoder = match best {
            Some(i) => st.decoders.swap_remove(i),
            None => {
                if st.decoders.len() >= MAX_DECODERS {
                    if let Some(oldest) = st.decoders.iter().enumerate().min_by_key(|(_, d)| d.used).map(|(i, _)| i) {
                        st.decoders.swap_remove(oldest);
                    }
                }
                // A few frames ahead: render threads ask for frames out of order.
                match self.spawn((n - PREROLL).max(0), by) {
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
        let (w, h) = self.reduced(by);
        let size = self.pixels.reduced(by).bytes(w, h);
        loop {
            let mut buf = vec![0u8; size];
            match decoder.out.read_exact(&mut buf) {
                Ok(()) => {
                    let i = decoder.next;
                    decoder.next += 1;
                    let data = Arc::new(buf);
                    st.keep(i, by, data.clone());
                    if i >= n {
                        st.decoders.push(decoder);
                        return Some((data, by));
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
                    return self.data(end, by);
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
        self.decoded(index.clamp(0, self.frames - 1), 1).into_frame()
    }

    fn frame_for(&self, index: i64, size: (u32, u32), copy: bool) -> Frame {
        self.picture_for(index, size, copy).into_frame()
    }

    fn picture_for(&self, index: i64, size: (u32, u32), copy: bool) -> Picture {
        let n = index.clamp(0, self.frames - 1);
        let copied = self.proxy().filter(|p| copy && p.size().0 >= size.0 && p.size().1 >= size.1).and_then(|p| p.frame_for(n, size));
        copied.map_or_else(|| self.decoded(n, self.reduction(size)), Picture::Rgb)
    }

    fn read_size(&self, size: (u32, u32)) -> (u32, u32) {
        // Whole pixels only: half a pixel left over would shift the framing.
        let (w, h) = self.size();
        let by = self.reduction(size);
        if w % by == 0 && h % by == 0 { (w / by, h / by) } else { (w, h) }
    }

    fn copy_size(&self) -> Option<(u32, u32)> {
        self.proxy().map(|p| p.size())
    }

    fn at_hand(&self, index: i64, size: (u32, u32)) -> bool {
        let n = index.clamp(0, self.frames - 1);
        let by = self.reduction(size);
        // Busy decoding: not in no time.
        let Ok(st) = self.state.try_lock() else { return false };
        let n = st.end.map_or(n, |end| n.min(end));
        st.kept(n, by).is_some() || st.decoders.iter().any(|d| d.by == by && (0..=NEAR).contains(&(n - d.next)))
    }

    fn thumbnail(&self, index: i64, width: u32, height: u32) -> Frame {
        let (width, height) = (width.max(1), height.max(1));
        let n = index.clamp(0, self.frames - 1);
        if let Some(f) = self.proxy().and_then(|p| p.frame_for(n, (width, height))) {
            return f.downscale(width, height);
        }
        // Already decoded for playback: we shrink it. (While it decodes, its lock is held.)
        let cached = self.state.try_lock().ok().and_then(|st| st.kept(n, u32::MAX));
        if let Some((data, by)) = cached {
            let (w, h) = self.reduced(by);
            return self.pixels.reduced(by).picture(w, h, &data).into_frame().downscale(width, height);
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
            .args(["-vf", &format!("{filter},scale={width}:{height}:flags=area+{EXACT}")])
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
    /// Reduced 2, 4 and 8 times, made when first asked for.
    smaller: [OnceLock<Frame>; 3],
    rate: FrameRate,
}

impl StillImage {
    pub fn load(path: &Path, info: &VideoInfo, rate: FrameRate) -> Result<StillImage, String> {
        let tools = tools().ok_or_else(|| tr(NO_FFMPEG))?;
        // Each depth in its own: FFmpeg darkens what it turns from 8 to 16 bits, by up to a level.
        let pixels = if info.deep() { Pixels::Rgba16 } else { Pixels::Rgba8 };
        let out = command(&tools.ffmpeg)
            .args(["-v", "error", "-nostdin", "-i"])
            .arg(path)
            .args(["-map", "0:v:0", "-frames:v", "1", "-vf", &format!("scale=flags=bicubic+{EXACT}"), "-pix_fmt", pixels.ffmpeg(), "-f", "rawvideo", "-"])
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .output()
            .map_err(|e| format!("ffmpeg: {e}"))?;
        let expected = pixels.bytes(info.width, info.height);
        if !out.status.success() || out.stdout.len() != expected {
            return Err(rveg_core::tr!("unreadable image ({error})", error = first_error(&out.stderr)));
        }
        Ok(StillImage { frame: pixels.picture(info.width, info.height, &Arc::new(out.stdout)).into_frame(), smaller: Default::default(), rate })
    }

    /// How many times it can be reduced for a picture shown at `size`, in whole pixels, as a power of
    /// two.
    fn reduction(&self, size: (u32, u32)) -> u32 {
        let (w, h) = self.frame.size();
        let fits = |n: &u32| w % (1 << n) == 0 && h % (1 << n) == 0 && w >> n >= size.0 && h >> n >= size.1;
        (1..=3).rev().find(fits).unwrap_or(0)
    }
}

impl VideoSource for StillImage {
    fn is_still(&self) -> bool {
        true
    }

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

    fn frame_for(&self, _: i64, size: (u32, u32), _: bool) -> Frame {
        match self.reduction(size) {
            0 => self.frame.clone(),
            n => self.smaller[n as usize - 1].get_or_init(|| self.frame.downscale(self.frame.width() >> n, self.frame.height() >> n)).clone(),
        }
    }

    fn read_size(&self, size: (u32, u32)) -> (u32, u32) {
        let n = self.reduction(size);
        (self.frame.width() >> n, self.frame.height() >> n)
    }
}
