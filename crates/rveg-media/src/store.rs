//! The sounds of the media, decoded once and kept on the disk.
//!
//! An hour of stereo takes 1.4 GB once decoded, and a recording may hold four such sounds: they
//! wait in files and only the part being played is in memory. A file is found again at the next
//! opening of the project, or by another project: nothing is decoded twice.
//!
//! A sound is cut in blocks of [`BLOCK`] samples. In each one, every channel is written as whole
//! numbers on a scale of its own, the smallest power of two that holds its loudest sample: 16 bits
//! for a compressed sound or a 16-bit one, 24 for the others. Files of 16 and 24 bits come back
//! exactly; what is rounded elsewhere is 90 dB (or 138) below the loudest sample of the block. A
//! silent block takes no room: a microphone that speaks from time to time is a small file.
//!
//! File: a header, the blocks, then their index (the place and the loudest sample of each), the
//! waveform of the sound ([`rveg_audio::outline`], made meanwhile) and a trailer. It takes its name once finished: what bears it is complete. The system still takes a
//! while to put it on the disk; that is noted when it is done, and without that note a file from
//! before the computer started is not trusted: the power may have been cut.
//!
//! Sounds of a few seconds stay in memory, and so do the others when the disk is full.

use std::collections::HashMap;
use std::fs::File;
use std::io::{self, Write};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicI64, AtomicU64, Ordering};
use std::sync::mpsc::{Sender, SyncSender, channel, sync_channel};
use std::sync::{Arc, LazyLock, Mutex, OnceLock, PoisonError, RwLock, Weak};
use std::time::{Duration, Instant, SystemTime};

use rveg_audio::outline::{self, CELL, Cell};
use rveg_audio::source::Clip;
use rveg_audio::together::WINDOW;
use rveg_audio::{Aside, AudioBuffer, AudioSource, Outline};
use rveg_core::Time;

use crate::probe::AudioInfo;
use crate::proxy::{identity, read_at};
use crate::tools::free_space;

const MAGIC: &[u8; 8] = b"RVSOUND2";
const END: &[u8; 8] = b"RVSOUNDE";
const HEADER: usize = 64;
/// Where the header says why the sound is left aside, and that the disk has it all.
const ASIDE: u64 = 44;
const SAFE: u64 = 52;
const EXTENSION: &str = "rvsound";

/// Samples in a block: 85 ms. One instant of the search for a mix ([`rveg_audio::together`]).
const BLOCK: usize = WINDOW;
/// The place of a block with nothing in it (below −140 dB).
const SILENT: u32 = u32::MAX;
const SILENCE: f32 = 1e-7;
/// Cells of the waveform in a block, and the bytes of the index and of the waveform for each one.
const CELLS: usize = BLOCK / CELL;
const INDEX: usize = 8;
const DRAWN: usize = 4 * CELLS;

/// Sounds up to this long (s) stay in memory.
const SHORT: f64 = 5.0;
/// Blocks kept in memory for all the sounds together (bytes): several minutes.
const CACHED: usize = 64 << 20;
/// A longer read (blocks) goes straight to the file: waveforms, beats. It would only drive what is
/// being played out of memory.
const BULK: usize = 8;
/// Blocks read ahead of the one being played: two seconds.
const AHEAD: i64 = 24;
/// Room the disk always keeps.
const SPARE: u64 = 2 << 30;

/// Where the decoded sounds are kept.
#[derive(Clone, Debug, Default)]
pub(crate) struct Store {
    /// `None`: in the temporary folder, only while they are open.
    dir: Option<PathBuf>,
    /// Space they may take (bytes).
    limit: u64,
}

static STORE: RwLock<Store> = RwLock::new(Store { dir: None, limit: 0 });
/// Space taken in the folder.
static USED: AtomicU64 = AtomicU64::new(0);
/// The files open in this program.
static OPEN: LazyLock<Mutex<HashMap<PathBuf, Weak<Inner>>>> = LazyLock::new(Mutex::default);

/// Keeps the decoded sounds in this folder from now on: at most `limit` bytes, those unused for
/// the longest go first. Without it, they are only kept while they are open.
pub fn keep_sounds_in(dir: PathBuf, limit: u64) {
    let store = Store { dir: Some(dir), limit };
    *STORE.write().unwrap_or_else(PoisonError::into_inner) = store.clone();
    std::thread::spawn(move || store.tidy());
}

/// Space taken by the sounds kept (bytes).
pub fn kept_sounds() -> u64 {
    USED.load(Ordering::Relaxed)
}

/// Deletes the sounds kept that are not open: they are decoded again when needed.
pub fn forget_sounds() {
    Store { limit: 0, ..Store::current() }.trim();
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Store {
    pub fn current() -> Store {
        STORE.read().unwrap_or_else(PoisonError::into_inner).clone()
    }

    #[cfg(test)]
    pub fn new(dir: &Path, limit: u64) -> Store {
        Store { dir: Some(dir.to_path_buf()), limit }
    }

    /// The file of a sound track once decoded; `None` if none is kept.
    fn path_for(&self, source: &Path, info: &AudioInfo, sample_rate: u32, channels: usize) -> Option<PathBuf> {
        Some(self.dir.as_ref()?.join(format!("{:016x}-{}-{sample_rate}-{channels}.{EXTENSION}", identity(source)?, info.index)))
    }

    /// The sounds kept: path, size, last use; oldest first.
    fn files(&self) -> Vec<(PathBuf, u64, SystemTime)> {
        let ours = |p: &Path| p.extension().is_some_and(|e| e == EXTENSION);
        let entries = self.dir.iter().filter_map(|d| std::fs::read_dir(d).ok()).flatten().flatten();
        let mut list: Vec<_> = entries
            .filter(|f| ours(&f.path()))
            .filter_map(|f| {
                let m = f.metadata().ok()?;
                Some((f.path(), m.len(), m.modified().ok()?))
            })
            .collect();
        list.sort_by_key(|f| f.2);
        list
    }

    /// Deletes the sounds unused for the longest until they take no more than the limit, except
    /// those that are open.
    fn trim(&self) {
        let list = self.files();
        let mut used: u64 = list.iter().map(|f| f.1).sum();
        for (path, size, _) in list {
            if used <= self.limit {
                break;
            }
            let open = lock(&OPEN).get(&path).is_some_and(|s| s.strong_count() > 0);
            if !open && std::fs::remove_file(&path).is_ok() {
                used -= size;
            }
        }
        USED.store(used, Ordering::Relaxed);
    }

    /// Clears what an editor that crashed was writing, a decoded sound or that of an export, then
    /// keeps to the limit.
    fn tidy(&self) {
        let old = |f: &std::fs::DirEntry| f.metadata().and_then(|m| m.modified()).is_ok_and(|t| t.elapsed().is_ok_and(|e| e > Duration::from_secs(24 * 3600)));
        let clear = |dir: &Path, left: &dyn Fn(&str) -> bool| {
            for f in std::fs::read_dir(dir).into_iter().flatten().flatten().filter(|f| left(&f.file_name().to_string_lossy()) && old(f)) {
                let _ = std::fs::remove_file(f.path());
            }
        };
        if let Some(dir) = &self.dir {
            clear(dir, &|name| name.contains(&format!(".{EXTENSION}-")));
        }
        clear(&std::env::temp_dir(), &|name| name.starts_with("rustyveg-export-") && name.ends_with(".f32"));
        self.trim();
    }

    /// The sound track of a file, if it has been decoded already.
    pub fn find(&self, source: &Path, info: &AudioInfo, sample_rate: u32, channels: usize) -> Option<Stored> {
        let path = self.path_for(source, info, sample_rate, channels)?;
        if let Some(open) = lock(&OPEN).get(&path).and_then(Weak::upgrade) {
            return Some(Stored(open));
        }
        let shape = Shape { sample_rate, channels, bytes: bytes_for(info) };
        let (found, safe) = Inner::open(&path, shape, computer_started())?;
        // Noted as used today.
        let _ = found.file.set_modified(SystemTime::now());
        let found = Arc::new(found);
        lock(&OPEN).insert(path.clone(), Arc::downgrade(&found));
        if !safe {
            let _ = SETTLER.send((path, Instant::now()));
        }
        Some(Stored(found))
    }

    /// Ready to receive the samples of a sound track.
    pub fn keeper(&self, source: &Path, info: &AudioInfo, sample_rate: u32, channels: usize) -> Keeper {
        let to = self.path_for(source, info, sample_rate, channels);
        let expected = info.duration.map_or(0.0, |d| d.seconds());
        let mut keeper = Keeper::in_memory(Shape { sample_rate, channels, bytes: bytes_for(info) });
        keeper.store = Some((self.clone(), to, expected));
        keeper
    }

    /// A new file for `needed` bytes, and where it is; `None`: there is no room for it.
    fn create(&self, to: Option<&Path>, needed: u64) -> io::Result<Option<(File, Option<PathBuf>)>> {
        static NUMBER: AtomicU64 = AtomicU64::new(0);
        let unique = format!("{}-{}", std::process::id(), NUMBER.fetch_add(1, Ordering::Relaxed));
        let has_room = |dir: &Path| free_space(dir).is_none_or(|f| f > needed + SPARE);
        let mut options = File::options();
        options.read(true).write(true).create_new(true);
        let Some(to) = to else {
            let dir = std::env::temp_dir();
            let path = dir.join(format!("rustyveg-{unique}.{EXTENSION}"));
            if !has_room(&dir) {
                return Ok(None);
            }
            // It goes with the last who has it open, whatever the way.
            #[cfg(windows)]
            {
                use std::os::windows::fs::OpenOptionsExt;
                const TEMPORARY: u32 = 0x100;
                const DELETE_ON_CLOSE: u32 = 0x0400_0000;
                options.custom_flags(TEMPORARY | DELETE_ON_CLOSE);
            }
            let file = options.open(&path)?;
            #[cfg(unix)]
            std::fs::remove_file(&path)?;
            return Ok(Some((file, None)));
        };
        let dir = to.parent().unwrap_or(to);
        std::fs::create_dir_all(dir)?;
        if !has_room(dir) {
            let missing = needed + SPARE - free_space(dir).unwrap_or(0);
            Store { limit: kept_sounds().saturating_sub(missing), ..self.clone() }.trim();
            if !has_room(dir) {
                return Ok(None);
            }
        }
        let part = to.with_extension(format!("{EXTENSION}-{unique}"));
        Ok(Some((options.open(&part)?, Some(part))))
    }
}

/// When the computer started; `None` if it is not known.
#[cfg(windows)]
fn computer_started() -> Option<SystemTime> {
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetTickCount64() -> u64;
    }
    // SAFETY: no argument, no failure.
    SystemTime::now().checked_sub(Duration::from_millis(unsafe { GetTickCount64() }))
}

#[cfg(not(windows))]
fn computer_started() -> Option<SystemTime> {
    None
}

/// Bytes that hold a sample of this sound track: compression loses far more than 16 bits do.
fn bytes_for(info: &AudioInfo) -> usize {
    let c = info.codec.as_str();
    let fine = ["pcm_s24", "pcm_s32", "pcm_s64", "pcm_u24", "pcm_u32", "pcm_f", "flac", "alac", "wavpack", "truehd", "mlp", "tta", "ape", "dts"];
    if fine.iter().any(|f| c.starts_with(f)) { 3 } else { 2 }
}

/// How the samples of a sound are written.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Shape {
    sample_rate: u32,
    channels: usize,
    /// Bytes of a sample.
    bytes: usize,
}

impl Shape {
    /// Size of a block: the scale of each channel, then its samples, channel after channel.
    fn block(self) -> usize {
        self.channels * (1 + BLOCK * self.bytes)
    }

    fn header(self, frames: u64, blocks: usize, places: u32) -> [u8; HEADER] {
        let mut head = [0; HEADER];
        head[..8].copy_from_slice(MAGIC);
        for (i, v) in [self.sample_rate, self.channels as u32, self.bytes as u32, BLOCK as u32].into_iter().enumerate() {
            head[8 + 4 * i..12 + 4 * i].copy_from_slice(&v.to_le_bytes());
        }
        head[24..32].copy_from_slice(&frames.to_le_bytes());
        head[32..40].copy_from_slice(&(blocks as u64).to_le_bytes());
        head[40..44].copy_from_slice(&places.to_le_bytes());
        head
    }

    /// Writes a block at the end of `out`: `BLOCK` samples of each channel (less at the end of the
    /// sound), one channel after the other.
    fn encode(self, channels: &[&[f32]], out: &mut Vec<u8>) {
        let bits = 8 * self.bytes as i32;
        let scales: Vec<i32> = channels.iter().map(|samples| scale_for(samples, bits)).collect();
        out.extend(scales.iter().map(|e| *e as i8 as u8));
        for (samples, e) in channels.iter().zip(scales) {
            let by = 2f32.powi(bits - 1 - e);
            let whole = |s: &f32| {
                let v = s * by;
                (if v < 0.0 { v - 0.5 } else { v + 0.5 }) as i32
            };
            let from = out.len();
            out.resize(from + BLOCK * self.bytes, 0);
            if self.bytes == 2 {
                out[from..].chunks_exact_mut(2).zip(samples.iter()).for_each(|(o, s)| o.copy_from_slice(&(whole(s) as i16).to_le_bytes()));
            } else {
                out[from..].chunks_exact_mut(3).zip(samples.iter()).for_each(|(o, s)| o.copy_from_slice(&whole(s).to_le_bytes()[..3]));
            }
        }
    }

    /// Reads a block again, into `BLOCK` samples of each channel, one channel after the other.
    fn decode(self, block: &[u8], out: &mut [f32]) {
        let (scales, data) = block.split_at(self.channels);
        for ((e, data), out) in scales.iter().zip(data.chunks_exact(BLOCK * self.bytes)).zip(out.chunks_exact_mut(BLOCK)) {
            let by = 2f32.powi(i32::from(*e as i8) - (8 * self.bytes as i32 - 1));
            if self.bytes == 2 {
                out.iter_mut().zip(data.chunks_exact(2)).for_each(|(s, b)| *s = f32::from(i16::from_le_bytes([b[0], b[1]])) * by);
            } else {
                out.iter_mut().zip(data.chunks_exact(3)).for_each(|(s, b)| *s = (i32::from_le_bytes([0, b[0], b[1], b[2]]) >> 8) as f32 * by);
            }
        }
    }
}

/// The smallest power of two that holds these samples as whole numbers of `bits` bits.
fn scale_for(samples: &[f32], bits: i32) -> i32 {
    let (lo, hi) = samples.iter().fold((0.0f32, 0.0f32), |(lo, hi), s| (lo.min(*s), hi.max(*s)));
    let most = 2f32.powi(bits - 1);
    let mut e = (hi.max(-lo).max(1e-15).log2().floor() as i32).clamp(-60, 60);
    while e < 100 {
        let by = 2f32.powi(bits - 1 - e);
        if (hi * by).round() <= most - 1.0 && (lo * by).round() >= -most {
            break;
        }
        e += 1;
    }
    e
}

/// Receives the samples of a sound as they are decoded, and puts them on the disk.
pub(crate) struct Keeper {
    shape: Shape,
    /// What is not on the disk, channel by channel: everything, for a short sound.
    held: Vec<Vec<f32>>,
    /// Samples received (of each channel).
    frames: u64,
    /// Where the sound goes once it is long enough, under which name, and its length expected (s).
    /// `None`: it stays in memory.
    store: Option<(Store, Option<PathBuf>, f64)>,
    file: Option<Writing>,
}

struct Writing {
    file: File,
    part: Option<PathBuf>,
    places: Vec<u32>,
    loudness: Vec<f32>,
    cells: Vec<Cell>,
    /// Blocks written, silent ones left out.
    written: u32,
}

impl Keeper {
    fn in_memory(shape: Shape) -> Keeper {
        Keeper { shape, held: vec![Vec::new(); shape.channels], frames: 0, store: None, file: None }
    }

    /// For a sound that stays in memory.
    pub fn for_now(sample_rate: u32, channels: usize) -> Keeper {
        Keeper::in_memory(Shape { sample_rate, channels, bytes: 3 })
    }

    /// The next samples, channels interleaved.
    pub fn push(&mut self, samples: &[u8]) {
        let channels = self.shape.channels;
        for frame in samples.chunks_exact(4 * channels) {
            for (held, b) in self.held.iter_mut().zip(frame.chunks_exact(4)) {
                let v = f32::from_le_bytes([b[0], b[1], b[2], b[3]]);
                held.push(if v.is_finite() { v } else { 0.0 });
            }
        }
        self.frames += (samples.len() / (4 * channels)) as u64;
        if self.file.is_none() && self.frames as f64 > SHORT * f64::from(self.shape.sample_rate) {
            self.start();
        }
        self.write(false);
    }

    /// The sound is long: it goes to the disk if there is room for it.
    fn start(&mut self) {
        let Some((store, to, expected)) = &self.store else { return };
        let samples = expected * f64::from(self.shape.sample_rate) * (self.shape.channels * self.shape.bytes) as f64;
        let Ok(Some((file, part))) = store.create(to.as_deref(), samples as u64) else {
            self.store = None;
            return;
        };
        let mut writing = Writing { file, part, places: Vec::new(), loudness: Vec::new(), cells: Vec::new(), written: 0 };
        let begun = writing.file.write_all(&[0; HEADER]).is_ok();
        self.file = Some(writing);
        if !begun {
            self.give_up();
        }
    }

    /// Puts the whole blocks held on the disk, `all` of them at the end of the sound.
    fn write(&mut self, all: bool) {
        let Some(to) = &mut self.file else { return };
        let held = self.held[0].len();
        let count = if all { held.div_ceil(BLOCK) } else { held / BLOCK };
        let mut out = Vec::with_capacity(count * self.shape.block());
        for i in 0..count {
            let channels: Vec<&[f32]> = self.held.iter().map(|h| &h[i * BLOCK..((i + 1) * BLOCK).min(held)]).collect();
            let mut loudest = 0.0f32;
            for i in 0..CELLS {
                let of = |c: &&[f32]| outline::extent(&c[(i * CELL).min(c.len())..((i + 1) * CELL).min(c.len())]);
                let (lo, hi) = channels.iter().map(of).fold((0.0f32, 0.0f32), |m, c| (m.0.min(c.0), m.1.max(c.1)));
                loudest = loudest.max(hi).max(-lo);
                to.cells.push(outline::cell(lo, hi));
            }
            to.loudness.push(loudest);
            if loudest < SILENCE {
                to.places.push(SILENT);
            } else {
                to.places.push(to.written);
                to.written += 1;
                self.shape.encode(&channels, &mut out);
            }
        }
        if to.file.write_all(&out).is_ok() {
            self.held.iter_mut().for_each(|h| drop(h.drain(..(count * BLOCK).min(held))));
        } else {
            to.places.truncate(to.places.len() - count);
            to.loudness.truncate(to.places.len());
            to.cells.truncate(to.places.len() * CELLS);
            self.give_up();
        }
    }

    /// The disk is full: what is there comes back to memory, and the rest stays in it.
    fn give_up(&mut self) {
        self.store = None;
        let Some(w) = self.file.take() else { return };
        let part = w.part.clone();
        let frames = (w.places.len() * BLOCK) as u64;
        let done = Inner::new(w.file, self.shape, frames, w.places, w.loudness);
        let blocks = 0..done.places.len();
        let mut before = vec![Vec::with_capacity(frames as usize + self.held[0].len()); self.shape.channels];
        for from in blocks.step_by(64) {
            let blocks = from..(from + 64).min(done.places.len());
            let samples = done.load(blocks.clone()).unwrap_or_else(|| vec![0.0; blocks.len() * self.shape.channels * BLOCK]);
            for block in samples.chunks_exact(self.shape.channels * BLOCK) {
                before.iter_mut().zip(block.chunks_exact(BLOCK)).for_each(|(b, s)| b.extend_from_slice(s));
            }
        }
        before.iter_mut().zip(&self.held).for_each(|(b, h)| b.extend_from_slice(h));
        self.held = before;
        drop(done);
        if let Some(part) = part {
            let _ = std::fs::remove_file(part);
        }
    }

    /// The end of the sound.
    pub fn finish(mut self) -> Kept {
        self.write(true);
        if let Some(w) = self.file.take() {
            match self.close(w) {
                Ok(stored) => return Kept::Stored(stored),
                // Rare: the disk is full to the very last bytes.
                Err(w) => {
                    self.file = Some(w);
                    self.give_up();
                    // Its last block is longer than the sound.
                    self.held.iter_mut().for_each(|h| h.truncate(self.frames as usize));
                }
            }
        }
        Kept::Memory(Arc::new(Clip { sample_rate: self.shape.sample_rate, data: AudioBuffer::from_channels(std::mem::take(&mut self.held)) }))
    }

    /// Writes the index, then gives the file its name.
    fn close(&self, mut w: Writing) -> Result<Stored, Writing> {
        let mut tail: Vec<u8> = w.places.iter().zip(&w.loudness).flat_map(|(p, l)| [p.to_le_bytes(), l.to_le_bytes()]).flatten().collect();
        tail.extend(w.cells.iter().flatten().flat_map(|v| v.to_le_bytes()));
        tail.extend(END);
        let head = self.shape.header(self.frames, w.places.len(), w.written);
        if w.file.write_all(&tail).and_then(|()| write_at(&w.file, &head, 0)).is_err() {
            return Err(w);
        }
        let to = self.store.as_ref().and_then(|(store, to, _)| Some((store.clone(), to.clone()?)));
        let stored = Arc::new(Inner::new(w.file, self.shape, self.frames, w.places, w.loudness));
        if let (Some(part), Some((store, to))) = (w.part, to) {
            if std::fs::rename(&part, &to).is_ok() {
                lock(&OPEN).insert(to.clone(), Arc::downgrade(&stored));
                let _ = SETTLER.send((to, Instant::now()));
                std::thread::spawn(move || store.trim());
            } else {
                // The file it replaces is held by another program: it serves this time only.
                let _ = std::fs::remove_file(&part);
            }
        }
        Ok(Stored(stored))
    }
}

impl Drop for Keeper {
    /// Interrupted (the file is unreadable): what was written is of no use.
    fn drop(&mut self) {
        if let Some(Writing { file, part: Some(part), .. }) = self.file.take() {
            drop(file);
            let _ = std::fs::remove_file(part);
        }
    }
}

#[cfg(windows)]
fn write_at(file: &File, data: &[u8], at: u64) -> io::Result<()> {
    let n = std::os::windows::fs::FileExt::seek_write(file, data, at)?;
    if n == data.len() { Ok(()) } else { Err(io::ErrorKind::WriteZero.into()) }
}

#[cfg(unix)]
fn write_at(file: &File, data: &[u8], at: u64) -> io::Result<()> {
    std::os::unix::fs::FileExt::write_all_at(file, data, at)
}

/// A sound once decoded.
#[derive(Clone, Debug)]
pub(crate) enum Kept {
    Memory(Arc<Clip>),
    Stored(Stored),
}

impl Kept {
    pub fn source(&self) -> Arc<dyn AudioSource> {
        match self {
            Kept::Memory(clip) => clip.clone(),
            Kept::Stored(s) => Arc::new(s.clone()),
        }
    }

    /// Why it is left aside among the sounds of its file ([`rveg_audio::asides`]), if that was
    /// looked for already.
    pub fn aside(&self) -> Option<Option<Aside>> {
        match self {
            Kept::Memory(_) => None,
            Kept::Stored(s) => s.0.aside.get().copied(),
        }
    }

    pub fn note_aside(&self, aside: Option<Aside>) {
        if let Kept::Stored(s) = self
            && s.0.aside.set(aside).is_ok()
        {
            let (kind, number) = match aside {
                None => (1u32, 0),
                Some(Aside::Silent) => (2, 0),
                Some(Aside::Mix) => (3, 0),
                Some(Aside::Same(k)) => (4, k as u32),
                Some(Aside::Within(k)) => (5, k as u32),
                // Known without listening.
                Some(Aside::Language | Aside::Part(_)) => return,
            };
            let _ = write_at(&s.0.file, &[kind.to_le_bytes(), number.to_le_bytes()].concat(), ASIDE);
        }
    }
}

/// A sound on the disk.
#[derive(Clone, Debug)]
pub(crate) struct Stored(Arc<Inner>);

/// The same, shared by all those who have it open.
struct Inner {
    /// Its name in the memory of the blocks.
    id: u64,
    file: File,
    shape: Shape,
    frames: u64,
    /// For each block, its place in the file ([`SILENT`]: none) and its loudest sample.
    places: Vec<u32>,
    loudness: Vec<f32>,
    aside: OnceLock<Option<Aside>>,
    /// The last block read, to know where the next one is.
    last: AtomicI64,
}

impl std::fmt::Debug for Inner {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Stored").field("shape", &self.shape).field("frames", &self.frames).finish()
    }
}

impl Inner {
    fn new(file: File, shape: Shape, frames: u64, places: Vec<u32>, loudness: Vec<f32>) -> Inner {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        Inner { id: NEXT.fetch_add(1, Ordering::Relaxed), file, shape, frames, places, loudness, aside: OnceLock::new(), last: AtomicI64::new(-10) }
    }

    /// Opens a finished file, if it is the one expected, and says whether the disk has it all. One
    /// left on its way there before the computer `started` is refused.
    fn open(path: &Path, shape: Shape, started: Option<SystemTime>) -> Option<(Inner, bool)> {
        let file = File::options().read(true).write(true).open(path).or_else(|_| File::open(path)).ok()?;
        let mut head = [0; HEADER];
        read_at(&file, &mut head, 0).ok()?;
        let u32_at = |at: usize| u32::from_le_bytes(head[at..at + 4].try_into().expect("four bytes"));
        let u64_at = |at: usize| u64::from_le_bytes(head[at..at + 8].try_into().expect("eight bytes"));
        let (frames, blocks, written) = (u64_at(24), u64_at(32), u32_at(40));
        if head[..ASIDE as usize] != shape.header(frames, blocks as usize, written)[..ASIDE as usize] || blocks != frames.div_ceil(BLOCK as u64) {
            return None;
        }
        let safe = u32_at(SAFE as usize) == 1;
        if !safe && started.is_some_and(|s| file.metadata().and_then(|m| m.modified()).is_ok_and(|m| m < s)) {
            return None;
        }
        let index = HEADER as u64 + u64::from(written) * shape.block() as u64;
        let drawn = index.checked_add(blocks.checked_mul(INDEX as u64)?)?;
        let end = drawn.checked_add(blocks.checked_mul(DRAWN as u64)?)?;
        let mut trailer = [0; 8];
        if file.metadata().ok()?.len() != end.checked_add(8)? || read_at(&file, &mut trailer, end).is_err() || trailer != *END {
            return None;
        }
        let mut list = vec![0; blocks as usize * INDEX];
        read_at(&file, &mut list, index).ok()?;
        let word = |b: &[u8]| [b[0], b[1], b[2], b[3]];
        let places: Vec<u32> = list.chunks_exact(INDEX).map(|b| u32::from_le_bytes(word(b))).collect();
        let loudness = list.chunks_exact(INDEX).map(|b| f32::from_le_bytes(word(&b[4..]))).collect();
        // In order: a silent block aside, each one follows the one before.
        if !places.iter().filter(|p| **p != SILENT).copied().eq(0..written) {
            return None;
        }
        let found = Inner::new(file, shape, frames, places, loudness);
        let aside = match (u32_at(44), u32_at(48) as usize) {
            (1, _) => Some(None),
            (2, _) => Some(Some(Aside::Silent)),
            (3, _) => Some(Some(Aside::Mix)),
            (4, k) => Some(Some(Aside::Same(k))),
            (5, k) => Some(Some(Aside::Within(k))),
            _ => None,
        };
        if let Some(aside) = aside {
            let _ = found.aside.set(aside);
        }
        Some((found, safe))
    }

    /// The waveform, read from the file: only what is shown needs it.
    fn outline(&self) -> Option<Outline> {
        let blocks = self.places.len();
        let written = self.places.iter().filter(|p| **p != SILENT).count();
        let mut drawn = vec![0; blocks * DRAWN];
        read_at(&self.file, &mut drawn, (HEADER + written * self.shape.block() + blocks * INDEX) as u64).ok()?;
        let mut cells: Vec<Cell> = drawn.chunks_exact(4).map(|c| [i16::from_le_bytes([c[0], c[1]]), i16::from_le_bytes([c[2], c[3]])]).collect();
        cells.truncate(self.frames.div_ceil(CELL as u64) as usize);
        Some(Outline::new(self.shape.sample_rate, cells))
    }

    /// Reads blocks from the disk: `BLOCK` samples of each channel for each one.
    fn load(&self, blocks: Range<usize>) -> Option<Vec<f32>> {
        let (block, samples) = (self.shape.block(), self.shape.channels * BLOCK);
        let mut out = vec![0.0; blocks.len() * samples];
        // Without the silent ones, they follow each other in the file.
        let places = &self.places[blocks];
        let mut there = places.iter().filter(|p| **p != SILENT);
        let Some(&first) = there.next() else { return Some(out) };
        let count = 1 + there.count();
        let mut data = vec![0; count * block];
        read_at(&self.file, &mut data, HEADER as u64 + u64::from(first) * block as u64).ok()?;
        for (place, out) in places.iter().zip(out.chunks_exact_mut(samples)).filter(|(p, _)| **p != SILENT) {
            let at = (place - first) as usize * block;
            self.shape.decode(&data[at..at + block], out);
        }
        Some(out)
    }

    /// Block `at`, from memory if it is there. `None`: silence.
    fn block(&self, at: usize) -> Option<Arc<[f32]>> {
        if self.places[at] == SILENT {
            return None;
        }
        let key = (self.id, at as u32);
        if let Some(known) = lock(&BLOCKS).get(key) {
            return Some(known);
        }
        let read: Arc<[f32]> = self.load(at..at + 1)?.into();
        lock(&BLOCKS).put(key, read.clone());
        Some(read)
    }

    /// Block `at` is being played: those that come next are read in the background. Not after a
    /// jump: the next read tells which way it goes.
    fn follow(self: &Arc<Inner>, at: usize) {
        const NEAR: i64 = BULK as i64;
        const FAR_BACK: i64 = -NEAR;
        let at = at as i64;
        let last = self.last.swap(at, Ordering::Relaxed);
        let next = match at - last {
            1..=NEAR => at + 1..at + 1 + AHEAD,
            FAR_BACK..=-1 => at - AHEAD..at,
            _ => return,
        };
        let next = next.start.clamp(0, self.places.len() as i64) as usize..next.end.clamp(0, self.places.len() as i64) as usize;
        if !next.is_empty() {
            // When it is late, one request less changes nothing.
            let _ = READER.try_send((Arc::downgrade(self), next, at > last));
        }
    }

    /// Puts in memory those of `blocks` that are missing, if half of the way there is not.
    fn read_ahead(&self, blocks: Range<usize>, forward: bool) {
        let missing: Vec<usize> = {
            let known = lock(&BLOCKS);
            blocks.clone().filter(|b| self.places[*b] != SILENT && !known.blocks.contains_key(&(self.id, *b as u32))).collect()
        };
        let (Some(first), Some(last)) = (missing.first(), missing.last()) else { return };
        let away = if forward { first - blocks.start } else { blocks.end - 1 - last };
        if away > blocks.len() / 2 && blocks.len() == AHEAD as usize {
            return;
        }
        let run = *first..last + 1;
        let Some(read) = self.load(run.clone()) else { return };
        let mut known = lock(&BLOCKS);
        for (b, samples) in run.zip(read.chunks_exact(self.shape.channels * BLOCK)).filter(|(b, _)| self.places[*b] != SILENT) {
            known.put((self.id, b as u32), samples.into());
        }
    }
}

impl AudioSource for Stored {
    fn sample_rate(&self) -> u32 {
        self.0.shape.sample_rate
    }

    fn channels(&self) -> usize {
        self.0.shape.channels
    }

    fn duration(&self) -> Option<Time> {
        Some(Time::from_samples(self.0.frames as i64, self.0.shape.sample_rate))
    }

    fn loudness(&self) -> Option<&[f32]> {
        Some(&self.0.loudness)
    }

    fn outline(&self) -> Option<Outline> {
        self.0.outline()
    }

    fn read(&self, start: i64, out: &mut AudioBuffer) {
        out.clear();
        let (from, to) = (start.max(0), (start + out.frames() as i64).min(self.0.frames as i64));
        if from >= to {
            return;
        }
        let blocks = from as usize / BLOCK..(to - 1) as usize / BLOCK + 1;
        // The part of block `b` that was asked for.
        let mut copy = |b: usize, samples: &[f32]| {
            let (a, z) = (from.max((b * BLOCK) as i64), to.min(((b + 1) * BLOCK) as i64));
            for (ch, samples) in (0..out.channels()).zip(samples.chunks_exact(BLOCK)) {
                let inside = (a as usize - b * BLOCK)..(z as usize - b * BLOCK);
                out.channel_mut(ch)[(a - start) as usize..(z - start) as usize].copy_from_slice(&samples[inside]);
            }
        };
        if blocks.len() > BULK {
            for from in blocks.clone().step_by(64) {
                let run = from..(from + 64).min(blocks.end);
                let Some(read) = self.0.load(run.clone()) else { continue };
                run.zip(read.chunks_exact(self.0.shape.channels * BLOCK)).for_each(|(b, samples)| copy(b, samples));
            }
            return;
        }
        self.0.follow(blocks.start);
        for b in blocks {
            if let Some(samples) = self.0.block(b) {
                copy(b, &samples);
            }
        }
    }
}

struct Block {
    samples: Arc<[f32]>,
    /// The moment it was last used.
    used: u64,
}

/// The blocks read lately, of all the sounds: by the sound and the number of the block.
#[derive(Default)]
struct Blocks {
    blocks: HashMap<(u64, u32), Block>,
    now: u64,
    bytes: usize,
}

static BLOCKS: LazyLock<Mutex<Blocks>> = LazyLock::new(Mutex::default);

impl Blocks {
    fn get(&mut self, key: (u64, u32)) -> Option<Arc<[f32]>> {
        self.now += 1;
        let block = self.blocks.get_mut(&key)?;
        block.used = self.now;
        Some(block.samples.clone())
    }

    fn put(&mut self, key: (u64, u32), samples: Arc<[f32]>) {
        self.now += 1;
        self.bytes += 4 * samples.len();
        if let Some(old) = self.blocks.insert(key, Block { samples, used: self.now }) {
            self.bytes -= 4 * old.samples.len();
        }
        if self.bytes > CACHED {
            // A quarter at once: it does not have to be done again for each block.
            let mut uses: Vec<u64> = self.blocks.values().map(|b| b.used).collect();
            let quarter = uses.len() / 4;
            let oldest = *uses.select_nth_unstable(quarter).1;
            self.blocks.retain(|_, b| b.used > oldest);
            self.bytes = self.blocks.values().map(|b| 4 * b.samples.len()).sum();
        }
    }
}

type Request = (Weak<Inner>, Range<usize>, bool);

/// Reads ahead of what is played: the disk may take its time, the sound does not wait.
static READER: LazyLock<SyncSender<Request>> = LazyLock::new(|| {
    let (tx, rx) = sync_channel::<Request>(64);
    let _ = std::thread::Builder::new().name("sound read ahead".into()).spawn(move || {
        while let Ok((sound, blocks, forward)) = rx.recv() {
            if let Some(sound) = sound.upgrade() {
                sound.read_ahead(blocks, forward);
            }
        }
    });
    tx
});

/// Has the disk write finished files down to the last byte, one at a time, and notes it. A while
/// later only: the system has done most of it by then, and reading them does not have to wait.
static SETTLER: LazyLock<Sender<(PathBuf, Instant)>> = LazyLock::new(|| {
    const LATER: Duration = Duration::from_secs(30);
    let (tx, rx) = channel::<(PathBuf, Instant)>();
    let _ = std::thread::Builder::new().name("sounds settled".into()).spawn(move || {
        while let Ok((path, finished)) = rx.recv() {
            std::thread::sleep((finished + LATER).saturating_duration_since(Instant::now()));
            settle(&path);
        }
    });
    tx
});

fn settle(path: &Path) {
    let Ok(file) = File::options().write(true).open(path) else { return };
    if file.sync_all().is_ok() {
        let _ = write_at(&file, &1u32.to_le_bytes(), SAFE);
    }
}

impl Drop for Inner {
    fn drop(&mut self) {
        let mut known = lock(&BLOCKS);
        let id = self.id;
        known.blocks.retain(|key, _| key.0 != id);
        known.bytes = known.blocks.values().map(|b| 4 * b.samples.len()).sum();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Folder(PathBuf);

    impl Folder {
        fn new(name: &str) -> Folder {
            let dir = std::env::temp_dir().join(format!("rustyveg-store-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            Folder(dir)
        }

        fn names(&self) -> Vec<String> {
            let mut names: Vec<_> = std::fs::read_dir(&self.0).unwrap().flatten().map(|f| f.file_name().to_string_lossy().into_owned()).collect();
            names.sort();
            names
        }
    }

    impl Drop for Folder {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    const SR: u32 = 48_000;

    fn track(codec: &str, channels: usize) -> AudioInfo {
        AudioInfo { sample_rate: SR, channels, codec: codec.into(), duration: Some(Time::from_seconds(10.0)), ..Default::default() }
    }

    fn random(seed: &mut u32) -> u32 {
        *seed ^= *seed << 13;
        *seed ^= *seed >> 17;
        *seed ^= *seed << 5;
        *seed
    }

    /// Ten seconds and a bit: whole numbers of `bits` bits, louder and quieter, silent from 3 to 6 s.
    fn sound(channels: usize, bits: i32) -> AudioBuffer {
        let mut data = AudioBuffer::new(channels, SR as usize * 10 + 123);
        let mut seed = 7;
        for ch in 0..channels {
            for (i, s) in data.channel_mut(ch).iter_mut().enumerate() {
                let quieter = (i / 9_000 + ch) % 12;
                let whole = random(&mut seed) as i32 >> (32 - bits) >> quieter;
                *s = if (SR as usize * 3..SR as usize * 6).contains(&i) { 0.0 } else { whole as f32 / 2f32.powi(bits - 1) };
            }
        }
        data
    }

    fn fill(mut keeper: Keeper, data: &AudioBuffer) -> Kept {
        let bytes: Vec<u8> = data.interleaved().iter().flat_map(|s| s.to_le_bytes()).collect();
        let frame = 4 * data.channels();
        bytes.chunks(frame * 30_011).for_each(|c| keeper.push(c));
        keeper.finish()
    }

    fn stored(kept: &Kept) -> &Stored {
        match kept {
            Kept::Stored(s) => s,
            Kept::Memory(_) => panic!("in memory"),
        }
    }

    /// Waits for the file to have its name.
    fn find(store: &Store, source: &Path, info: &AudioInfo, channels: usize) -> Stored {
        for _ in 0..500 {
            if let Some(found) = store.find(source, info, SR, channels) {
                return found;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        panic!("not found");
    }

    #[test]
    fn a_sound_comes_back_from_the_disk_to_the_bit() {
        for (codec, bits, channels, bytes) in [("pcm_s16le", 16, 2, 2), ("aac", 16, 1, 2), ("pcm_s24le", 24, 2, 3), ("flac", 24, 3, 3)] {
            let data = sound(channels, bits);
            let kept = fill(Store::default().keeper(Path::new("nowhere"), &track(codec, channels), SR, channels), &data);
            let (src, clip) = (stored(&kept), Clip { sample_rate: SR, data: data.clone() });
            assert_eq!((src.0.shape.bytes, src.channels(), src.duration()), (bytes, channels, clip.duration()));
            // Three seconds of silence take no room.
            let there = src.0.places.iter().filter(|p| **p != SILENT).count();
            assert!(src.0.places.len() == 118 && (83..=85).contains(&there), "{there} of {}", src.0.places.len());
            assert!(src.outline().unwrap() == Outline::of(&clip).unwrap(), "{codec}: the waveform");
            // Short and long reads, over the edges, forward and backward.
            let mut seed = 99;
            let length = data.frames() as i64;
            for (from, n) in (0..300).map(|_| (i64::from(random(&mut seed)) % (length + 4000) - 2000, random(&mut seed) as usize % 9000 + 1)).chain([(-100, length as usize + 500), (0, 40_000), (length - 5, 10), (length, 10), (-10, 10)]) {
                let (mut a, mut b) = (AudioBuffer::new(channels, n), AudioBuffer::new(channels, n));
                src.read(from, &mut a);
                clip.read(from, &mut b);
                assert!(a == b, "{codec}: {n} samples from {from}");
            }
            let loudest = src.loudness().unwrap().iter().fold(0.0f32, |m, s| m.max(*s));
            assert_eq!(loudest, data.peak());
        }
    }

    #[test]
    fn what_is_rounded_is_far_below_the_sound() {
        // Louder than full scale, as compressed music may be, then very quiet.
        let mut data = AudioBuffer::new(1, SR as usize * 6);
        for (i, s) in data.channel_mut(0).iter_mut().enumerate() {
            *s = (i as f32 * 0.05).sin() * if i < SR as usize * 3 { 1.7 } else { 0.0003 };
        }
        for (codec, below) in [("aac", 88.0), ("pcm_f32le", 135.0)] {
            let kept = fill(Store::default().keeper(Path::new("nowhere"), &track(codec, 1), SR, 1), &data);
            let mut out = AudioBuffer::new(1, data.frames());
            stored(&kept).read(0, &mut out);
            for (from, peak) in [(0, 1.7), (SR as usize * 4, 0.0003f32)] {
                let worst = (from..from + SR as usize).map(|i| (out.channel(0)[i] - data.channel(0)[i]).abs()).fold(0.0, f32::max);
                assert!(20.0 * (worst / peak).log10() < -below, "{codec}: {worst} for {peak}");
            }
        }
    }

    #[test]
    fn a_sound_is_found_again_and_a_damaged_one_is_not() {
        let dir = Folder::new("again");
        let source = dir.0.join("match.mkv");
        std::fs::write(&source, "a recording").unwrap();
        let (store, info, data) = (Store::new(&dir.0.join("kept"), 1 << 30), track("aac", 2), sound(2, 16));
        assert!(store.find(&source, &info, SR, 2).is_none());
        let kept = fill(store.keeper(&source, &info, SR, 2), &data);
        assert_eq!(kept.aside(), None);
        kept.note_aside(Some(Aside::Within(3)));
        // Open twice: the same.
        let again = find(&store, &source, &info, 2);
        assert!(Arc::ptr_eq(&again.0, &stored(&kept).0));
        assert!(store.find(&source, &info, 44_100, 2).is_none() && store.find(&source, &AudioInfo { index: 1, ..info.clone() }, SR, 2).is_none());
        drop((kept, again));
        // Closed, then opened again.
        let again = find(&store, &source, &info, 2);
        assert!(again.outline().is_some_and(|o| o == Outline::of(&again).unwrap()));
        assert_eq!(Kept::Stored(again.clone()).aside(), Some(Some(Aside::Within(3))));
        let mut out = AudioBuffer::new(2, data.frames());
        again.read(0, &mut out);
        assert!(out == data);
        drop(again);
        // Cut short, or another sound under its name.
        let path = store.path_for(&source, &info, SR, 2).unwrap();
        let whole = std::fs::read(&path).unwrap();
        for bad in [&whole[..whole.len() - 1], &whole[..100], &[&whole[..8], &[9; 4][..], &whole[12..]].concat(), &[]] {
            std::fs::write(&path, bad).unwrap();
            assert!(store.find(&source, &info, SR, 2).is_none());
        }
        std::fs::write(&path, &whole).unwrap();
        assert!(store.find(&source, &info, SR, 2).is_some());
        // The power was cut before the disk had it all.
        let shape = Shape { sample_rate: SR, channels: 2, bytes: 2 };
        let later = Some(SystemTime::now() + Duration::from_secs(60));
        let safe = |bytes: [u8; 4], started| {
            std::fs::write(&path, [&whole[..SAFE as usize], &bytes[..], &whole[SAFE as usize + 4..]].concat()).unwrap();
            Inner::open(&path, shape, started).map(|f| f.1)
        };
        assert_eq!(safe([0; 4], None), Some(false));
        settle(&path);
        assert_eq!(Inner::open(&path, shape, later).map(|f| f.1), Some(true));
        assert_eq!([safe([1, 0, 0, 0], later), safe([0; 4], later), safe([0; 4], computer_started()), safe([0; 4], None)], [Some(true), None, Some(false), Some(false)]);
        // The recording has changed: its old sound is not its own.
        std::fs::write(&source, "another recording").unwrap();
        assert!(store.find(&source, &info, SR, 2).is_none());
    }

    #[test]
    fn a_short_sound_and_a_full_disk_stay_in_memory() {
        let dir = Folder::new("memory");
        let source = dir.0.join("shot.wav");
        std::fs::write(&source, "bang").unwrap();
        let store = Store::new(&dir.0, 1 << 30);
        let mut short = AudioBuffer::new(1, SR as usize * 2);
        short.channel_mut(0)[5] = 0.5;
        let Kept::Memory(clip) = fill(store.keeper(&source, &track("aac", 1), SR, 1), &short) else { panic!("on the disk") };
        assert!(clip.data == short);
        assert_eq!(dir.names(), ["shot.wav"]);
        // The disk fills up in the middle: nothing is lost.
        let data = sound(2, 16);
        let bytes: Vec<u8> = data.interleaved().iter().flat_map(|s| s.to_le_bytes()).collect();
        let mut keeper = store.keeper(&source, &track("aac", 2), SR, 2);
        let (first, rest) = bytes.split_at(8 * 300_000);
        first.chunks(8 * 10_000).for_each(|c| keeper.push(c));
        assert!(keeper.file.is_some() && dir.names().len() == 2);
        keeper.give_up();
        rest.chunks(8 * 10_000).for_each(|c| keeper.push(c));
        let Kept::Memory(clip) = keeper.finish() else { panic!("on the disk") };
        assert!(clip.data == data);
        assert_eq!(dir.names(), ["shot.wav"]);
        // No disk has this much room.
        let endless = AudioInfo { duration: Some(Time::from_seconds(1e8)), ..track("aac", 2) };
        assert!(matches!(fill(store.keeper(&source, &endless, SR, 2), &data), Kept::Memory(_)) || free_space(&dir.0).is_none());
        // An unreadable file leaves nothing behind.
        let mut keeper = store.keeper(&source, &track("aac", 2), SR, 2);
        first.chunks(8 * 10_000).for_each(|c| keeper.push(c));
        drop(keeper);
        assert_eq!(dir.names(), ["shot.wav"]);
    }

    #[test]
    fn the_folder_keeps_to_its_size() {
        let dir = Folder::new("size");
        let store = Store::new(&dir.0.join("kept"), 3_200_000);
        let info = track("aac", 2);
        let data = sound(2, 16);
        let sources: Vec<PathBuf> = (0..3).map(|i| dir.0.join(format!("{i}.mkv"))).collect();
        let mut open = Vec::new();
        for (i, source) in sources.iter().enumerate() {
            std::fs::write(source, "x").unwrap();
            let kept = fill(store.keeper(source, &info, SR, 2), &data);
            find(&store, source, &info, 2);
            // The first one stays open.
            if i == 0 {
                open.push(kept);
            }
            std::thread::sleep(Duration::from_millis(30));
        }
        // 1.4 MB each: two fit, not three. The oldest that is not open goes.
        let there = |i: usize| store.path_for(&sources[i], &info, SR, 2).unwrap().is_file();
        for _ in 0..200 {
            if !there(1) {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!([there(0), there(1), there(2)], [true, false, true]);
        Store { limit: 0, ..store.clone() }.trim();
        assert_eq!([there(0), there(2)], [true, false], "all but what is open");
    }

    #[test]
    fn what_comes_next_is_read_before_it_is_asked_for() {
        let kept = fill(Store::default().keeper(Path::new("nowhere"), &track("pcm_s16le", 2), SR, 2), &sound(2, 16));
        let inner = &stored(&kept).0;
        let known = |b: usize| lock(&BLOCKS).blocks.contains_key(&(inner.id, b as u32));
        let mut out = AudioBuffer::new(2, 512);
        let mut read = |b: usize| stored(&kept).read((b * BLOCK) as i64, &mut out);
        read(2);
        std::thread::sleep(Duration::from_millis(50));
        assert!(known(2) && !known(3), "a jump: nothing yet");
        // Played from `a` to `b`, until `next` and what follows are there. Asked again from time to time, as
        // playback does at each block: a request is dropped when the sounds of the other tests fill the queue.
        let mut played = |a: usize, b: usize, next: [usize; 2]| {
            (0..300).any(|i| {
                if i % 50 == 0 {
                    read(a);
                    read(b);
                }
                next.iter().all(|b| known(*b)) || {
                    std::thread::sleep(Duration::from_millis(10));
                    false
                }
            })
        };
        assert!(played(2, 3, [4, 3 + AHEAD as usize]));
        // Backward.
        assert!(played(110, 109, [108, 109 - AHEAD as usize]));
        // A long read leaves what is played in peace.
        let mut long = AudioBuffer::new(2, BLOCK * 12);
        stored(&kept).read((BLOCK * 80) as i64, &mut long);
        assert!(!known(80) || !known(81));
        let id = inner.id;
        drop(kept);
        assert!(lock(&BLOCKS).blocks.keys().all(|k| k.0 != id));
    }
}
