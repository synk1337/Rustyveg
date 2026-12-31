//! Proxies: light copies of heavy videos, read without FFmpeg.
//!
//! A proxy holds every frame of a video at a reduced size, each one compressed on its own (JPEG):
//! any of them is a few milliseconds away, forward, backward or far ahead, where a jump in the
//! original costs FFmpeg half a second to start, then the decoding from the last keyframe. It is
//! made in the background by a single run of FFmpeg, at a low priority, and serves from its first
//! frames on. Its frames are those of the original, number for number.
//!
//! It only stands for the original where speed matters (playback, moving the cursor, thumbnails):
//! see `Copies` in `rveg_engine`. Its 8 bits are not enough to judge a color grade.
//!
//! File: a header (magic, sizes, frame rate, number of frames expected), then for each frame its
//! length and its JPEG data, then the lengths again and a trailer. A file without a trailer was
//! interrupted: what it holds is found by its lengths, and making it goes on from there.

use std::fs::File;
use std::io::{self, BufReader, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, RwLock};

use rveg_core::i18n::tr;
use rveg_core::tr;
use rveg_video::Frame;

use crate::input::Input;
use crate::jpeg;
use crate::probe::VideoInfo;
use crate::tools::{NO_FFMPEG, background, first_error, tools};
use crate::video::EXACT;

const MAGIC: &[u8; 8] = b"RVPROXY1";
const END: &[u8; 8] = b"RVPROXYE";
const HEADER: u64 = 8 + 6 * 4 + 8;
const TRAILER: u64 = 8 + 8 + 8;
/// Longest side of a proxy.
const LONGEST: u32 = 1920;
/// Below this longest side, a video keeps its size: reducing it would only blur it.
const SMALL: u32 = 1280;

/// Extension of the proxies.
pub const EXTENSION: &str = "rvproxy";

/// Size of the proxy of this video: the original's halved until it fits, at least once.
pub fn size_for(info: &VideoInfo) -> (u32, u32) {
    let longest = info.width.max(info.height);
    let mut by = if longest > SMALL { 2 } else { 1 };
    while longest.div_ceil(by) > LONGEST {
        by *= 2;
    }
    (info.width.div_ceil(by), info.height.div_ceil(by))
}

/// Whether a proxy can stand for this video: not a still image, nor a video with transparency.
pub fn suits(info: &VideoInfo) -> bool {
    !info.still && !info.has_alpha() && info.frame_count() > 1
}

/// Whether playing this video is likely to stutter without a proxy: larger than Full HD, more than
/// 60 frames per second, or slow to decode (some codecs, and numbered pictures).
pub fn heavy(info: &VideoInfo) -> bool {
    let pixels = u64::from(info.width) * u64::from(info.height);
    let slow = info.deep() || info.series.is_some() || ["hevc", "av1", "vp9", "vvc"].contains(&info.codec.as_str());
    pixels > 1920 * 1200 || info.frame_rate.fps() > 61.0 || (slow && pixels > 1280 * 720)
}

/// Name of the proxy of a file, without its folder: it follows the file when it moves, and changes
/// with its contents and the way they are read. `None` if the file cannot be read.
pub fn name_for(source: &Path, info: &VideoInfo) -> Option<String> {
    let own = match &info.series {
        // All its pictures count: any of them may be rendered again.
        Some(series) => {
            let (bytes, date) = series.stamp();
            hash(&format!("{}|{bytes}|{}", series.name().to_lowercase(), since_1970(date?)))
        }
        None => identity(source)?,
    };
    let name = info.woven.map_or(own, |woven| hash(&format!("{own}|{woven:?}")));
    Some(format!("{name:016x}.{EXTENSION}"))
}

/// What tells a file from the others and from what it was before: its name, its size and its date.
pub(crate) fn identity(source: &Path) -> Option<u64> {
    let meta = std::fs::metadata(source).ok()?;
    let name = source.file_name()?.to_string_lossy().to_lowercase();
    Some(hash(&format!("{name}|{}|{}", meta.len(), since_1970(meta.modified().ok()?))))
}

fn since_1970(date: std::time::SystemTime) -> u128 {
    date.duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos())
}

/// FNV-1a.
fn hash(text: &str) -> u64 {
    text.bytes().fold(0xcbf2_9ce4_8422_2325u64, |h, b| (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3))
}

#[derive(Default)]
struct Index {
    /// Where the data of each frame ends (its length takes 4 bytes before it).
    ends: Vec<u64>,
    complete: bool,
}

/// A proxy open for reading, complete or being made.
pub struct Proxy {
    file: File,
    width: u32,
    height: u32,
    /// Frames expected: those the original announces.
    expected: i64,
    index: RwLock<Index>,
}

impl std::fmt::Debug for Proxy {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Proxy").field("size", &self.size()).field("frames", &self.frames()).field("expected", &self.expected).finish()
    }
}

fn header(info: &VideoInfo) -> Vec<u8> {
    let (w, h) = size_for(info);
    let mut out = MAGIC.to_vec();
    for v in [w, h, info.width, info.height, info.frame_rate.num, info.frame_rate.den] {
        out.extend(v.to_le_bytes());
    }
    out.extend(info.frame_count().to_le_bytes());
    out
}

#[cfg(windows)]
pub(crate) fn read_at(file: &File, buf: &mut [u8], mut at: u64) -> io::Result<()> {
    use std::os::windows::fs::FileExt;
    let mut done = 0;
    while done < buf.len() {
        match file.seek_read(&mut buf[done..], at)? {
            0 => return Err(io::ErrorKind::UnexpectedEof.into()),
            n => (done, at) = (done + n, at + n as u64),
        }
    }
    Ok(())
}

#[cfg(unix)]
pub(crate) fn read_at(file: &File, buf: &mut [u8], at: u64) -> io::Result<()> {
    std::os::unix::fs::FileExt::read_exact_at(file, buf, at)
}

impl Proxy {
    /// Opens the proxy at `path` if it is that of this video, complete or interrupted.
    pub fn open(path: &Path, info: &VideoInfo) -> Option<Proxy> {
        let file = File::open(path).ok()?;
        let len = file.metadata().ok()?.len();
        let mut head = vec![0; HEADER as usize];
        read_at(&file, &mut head, 0).ok()?;
        if head != header(info) {
            return None;
        }
        let (width, height) = size_for(info);
        let index = Proxy::complete_index(&file, len).unwrap_or_else(|| Proxy::found_index(&file, len));
        Some(Proxy { file, width, height, expected: info.frame_count(), index: RwLock::new(index) })
    }

    fn complete_index(file: &File, len: u64) -> Option<Index> {
        let mut t = [0; TRAILER as usize];
        read_at(file, &mut t, len.checked_sub(TRAILER)?).ok()?;
        let number = |i: usize| u64::from_le_bytes(t[i..i + 8].try_into().unwrap_or_default());
        let (start, n) = (number(0), number(8));
        if t[16..] != *END || n == 0 || start.checked_add(n.checked_mul(4)?)?.checked_add(TRAILER)? != len {
            return None;
        }
        let mut lens = vec![0; n as usize * 4];
        read_at(file, &mut lens, start).ok()?;
        let mut at = HEADER;
        let ends: Vec<u64> = lens
            .chunks_exact(4)
            .map(|b| {
                at += 4 + u64::from(u32::from_le_bytes([b[0], b[1], b[2], b[3]]));
                at
            })
            .collect();
        (at == start).then_some(Index { ends, complete: true })
    }

    /// Frames of an interrupted proxy: as far as their lengths lead, the last one whole.
    fn found_index(file: &File, len: u64) -> Index {
        let (mut ends, mut at) = (Vec::new(), HEADER);
        let mut b = [0; 4];
        while read_at(file, &mut b, at).is_ok() {
            let end = at + 4 + u64::from(u32::from_le_bytes(b));
            let mut last = [0; 2];
            if end < at + 8 || end > len || read_at(file, &mut last, end - 2).is_err() || last != [0xff, 0xd9] {
                break;
            }
            ends.push(end);
            at = end;
        }
        Index { ends, complete: false }
    }

    pub fn size(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    fn index(&self) -> std::sync::RwLockReadGuard<'_, Index> {
        self.index.read().unwrap_or_else(|e| e.into_inner())
    }

    /// Frames ready.
    pub fn frames(&self) -> i64 {
        self.index().ends.len() as i64
    }

    /// Its size on the disk.
    pub fn bytes(&self) -> u64 {
        self.index().ends.last().copied().unwrap_or(HEADER)
    }

    pub fn is_complete(&self) -> bool {
        self.index().complete
    }

    /// How much is ready, from 0 to 1.
    pub fn progress(&self) -> f32 {
        let index = self.index();
        if index.complete { 1.0 } else { (index.ends.len() as f32 / self.expected.max(1) as f32).min(0.99) }
    }

    /// Frame number `n` of the original, if it is ready. Past the last one, the last one.
    pub fn frame(&self, n: i64) -> Option<Frame> {
        self.frame_for(n, self.size())
    }

    /// The same, about to be reduced to `size`: read smaller if it can be, never smaller than that.
    pub fn frame_for(&self, n: i64, size: (u32, u32)) -> Option<Frame> {
        let (w, h) = self.size();
        // Whole pixels only: half a pixel left over would shift the framing.
        let fits = |by: &u32| w % by == 0 && h % by == 0 && w / by >= size.0 && h / by >= size.1;
        let by = [8, 4, 2].into_iter().find(fits).unwrap_or(1);
        let (from, to) = {
            let index = self.index();
            let n = usize::try_from(n).ok()?;
            let n = if index.complete { n.min(index.ends.len().checked_sub(1)?) } else { n };
            let to = *index.ends.get(n)?;
            (if n == 0 { HEADER } else { index.ends[n - 1] } + 4, to)
        };
        let mut data = vec![0; to.checked_sub(from)? as usize];
        read_at(&self.file, &mut data, from).ok()?;
        jpeg::decode(&data, by as usize).filter(|f| f.size() == (w / by, h / by))
    }
}

/// What to do between two frames while a proxy is made.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Pace {
    Go,
    /// Keep what is made, to go on later.
    Stop,
}

/// Makes the proxy of `source` at `to`, from where it was left if it was interrupted. `started`
/// receives it as soon as it can be read; `pace` is asked before each frame, and may wait.
/// `Ok(None)`: stopped by `pace`, or being made by another editor.
pub fn make(source: &Path, info: &VideoInfo, to: &Path, started: impl FnOnce(Arc<Proxy>), mut pace: impl FnMut() -> Pace) -> Result<Option<Arc<Proxy>>, String> {
    let tools = tools().ok_or_else(|| tr(NO_FFMPEG))?;
    let part = part_of(to);
    let failed = |e: io::Error| tr!("the proxy could not be written ({error})", error = e);
    let Some(mut out) = only_writer(&part).map_err(failed)? else { return Ok(None) };
    let proxy = match Proxy::open(&part, info) {
        Some(p) => p,
        None => {
            out.set_len(0).map_err(failed)?;
            out.write_all(&header(info)).map_err(failed)?;
            Proxy::open(&part, info).ok_or_else(|| failed(io::ErrorKind::InvalidData.into()))?
        }
    };
    let (first, mut at) = {
        let index = proxy.index();
        (index.ends.len() as i64, index.ends.last().copied().unwrap_or(HEADER))
    };
    // What follows the last whole frame is thrown away.
    out.set_len(at).map_err(failed)?;
    out.seek(SeekFrom::Start(at)).map_err(failed)?;
    let proxy = Arc::new(proxy);
    started(proxy.clone());

    let (w, h) = proxy.size();
    let mut cmd = background(&tools.ffmpeg);
    cmd.args(["-v", "error", "-nostdin"]);
    let input = Input::of(&mut cmd, source, info, first);
    cmd.args(["-map", "0:v:0", "-an", "-sn", "-dn"])
        .args(["-vf", &format!("{}{},scale={w}:{h}:flags=area+{EXACT}:out_color_matrix=bt601:out_range=tv,format=yuv420p", input.filter, info.as_seen())])
        // Video levels in a JPEG picture: unusual, hence "unofficial" (see `jpeg`).
        .args(["-strict", "unofficial", "-c:v", "mjpeg", "-q:v", "3", "-f", "mjpeg", "-"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = input.start(&mut cmd).map_err(|e| format!("ffmpeg: {e}"))?;
    // Closed on every way out.
    struct Running(std::process::Child);
    impl Drop for Running {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
    let (pipe, errors) = (child.stdout.take(), child.stderr.take());
    let mut child = Running(child);
    let mut pipe = BufReader::with_capacity(1 << 20, pipe.ok_or_else(|| tr!("ffmpeg: no output"))?);
    // Its messages are read apart: a full pipe would block it.
    let errors = std::thread::spawn(move || {
        let mut text = Vec::new();
        if let Some(mut e) = errors {
            let _ = e.by_ref().take(4096).read_to_end(&mut text);
            let _ = io::copy(&mut e, &mut io::sink());
        }
        text
    });
    loop {
        if pace() == Pace::Stop {
            return Ok(None);
        }
        // A stream cut in the middle of a frame ends there.
        let data = match jpeg::read_one(&mut pipe) {
            Ok(Some(data)) => data,
            Ok(None) | Err(_) => break,
        };
        out.write_all(&(data.len() as u32).to_le_bytes()).and_then(|()| out.write_all(&data)).map_err(failed)?;
        at += 4 + data.len() as u64;
        proxy.index.write().unwrap_or_else(|e| e.into_inner()).ends.push(at);
    }
    drop(pipe);
    let ended = child.0.wait().is_ok_and(|s| s.success());
    let errors = errors.join().unwrap_or_default();
    let frames = proxy.frames();
    // A damaged file ends early: the proxy is kept if it holds about what was announced.
    if frames == 0 || (!ended && frames < proxy.expected * 9 / 10) {
        drop((proxy, out));
        let _ = std::fs::remove_file(&part);
        return Err(tr!("unreadable file ({error})", error = first_error(&errors)));
    }
    let mut tail = Vec::with_capacity(frames as usize * 4 + TRAILER as usize);
    {
        let index = proxy.index();
        let mut from = HEADER;
        for end in &index.ends {
            tail.extend(((end - from - 4) as u32).to_le_bytes());
            from = *end;
        }
    }
    tail.extend(at.to_le_bytes());
    tail.extend((frames as u64).to_le_bytes());
    tail.extend(END);
    out.write_all(&tail).and_then(|()| out.sync_all()).map_err(failed)?;
    drop(out);
    std::fs::rename(&part, to).map_err(failed)?;
    proxy.index.write().unwrap_or_else(|e| e.into_inner()).complete = true;
    Ok(Some(proxy))
}

/// The file being written, before it takes its name.
pub fn part_of(to: &Path) -> PathBuf {
    to.with_extension(format!("{EXTENSION}-part"))
}

/// Opens a file for writing, alone: `None` if another editor is writing it.
fn only_writer(path: &Path) -> io::Result<Option<File>> {
    let mut o = File::options();
    o.read(true).write(true).create(true).truncate(false);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        const SHARE_READ_AND_DELETE: u32 = 1 | 4;
        const SHARING_VIOLATION: i32 = 32;
        o.share_mode(SHARE_READ_AND_DELETE);
        match o.open(path) {
            Err(e) if e.raw_os_error() == Some(SHARING_VIOLATION) => Ok(None),
            r => r.map(Some),
        }
    }
    #[cfg(not(windows))]
    o.open(path).map(Some)
}
