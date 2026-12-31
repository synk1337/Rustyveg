//! Export: the timeline rendered at full quality (motion blur included) and encoded by FFmpeg.
//!
//! Audio is mixed first, into a file. Then frames are rendered by several threads at once while another
//! feeds them, in order, to the encoder in its own process: neither waits for the other as long as
//! there is work ahead ([`in_order`]). The export reads a copy of the project: you can keep editing
//! while it runs. [`export_with`] renders the frames with another engine (the editor passes the GPU).
//!
//! What comes out is an [`Order`]: a movie, numbered pictures, a GIF or the sound alone. The sound may come with its
//! [parts], in the same movie or as so many files. A movie that must fit in a given
//! size, and a GIF, are made in a second time from the movie of the first
//! ([`rveg_media::convert`]). Everything is written beside the file asked for, which is replaced at
//! the very end: a canceled export does not cost the one of the day before.

use std::path::{Path, PathBuf};
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU32, Ordering};
use std::sync::{Arc, OnceLock, Condvar, Mutex, MutexGuard};
use std::thread::{Scope, Thread};
use std::time::{Duration, Instant};

use rveg_audio::AudioBuffer;
use rveg_audio::fx::unless;
use rveg_audio::loud::{Fitted as Leveled, Leveler, Meter};
use rveg_core::i18n::{n_, tr};
use rveg_core::{FrameRate, Time, tr, trn};
use rveg_media::convert::{self, Fit, Fitted};
use rveg_media::words::Words;
use rveg_media::{Along, EncodeOptions, Encoder, Ender, Mix, Track};
pub use rveg_media::{Device, Grade, VideoCodec, cards};
use rveg_video::Coding;

use crate::{chapters, duck, loud, subtitles};
use crate::order::{Captions, Lines, Order, What};
use crate::parts::{self, Part};
use crate::render_audio::{AudioRenderer, render_with};
use crate::template::clean;
use crate::{Node, Project, Runtime, run};

/// Progress shared with the interface (read from another thread).
#[derive(Debug, Default)]
pub struct Progress {
    /// Frames of the movie: made, and to be made (0: none, the sound alone).
    pub done: AtomicI64,
    pub total: AtomicI64,
    pub cancel: AtomicBool,
    /// What follows, in thousandths: bringing the movie under its size, making the GIF, writing the
    /// sound.
    after: AtomicU32,
    /// There is something after the frames.
    twice: AtomicBool,
    /// When the first frame came out: what goes before says nothing of the pace.
    begun: OnceLock<Instant>,
}

/// What an export is doing.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum Stage {
    /// The sound is mixed.
    Sound,
    /// Its frames are made and encoded.
    Frames,
    /// The finished movie is brought under its size, or turned into a GIF.
    After,
}

impl Progress {
    /// Share of the frames in an export that goes on after them.
    const FRAMES: f32 = 0.6;

    pub fn stage(&self) -> Stage {
        let (done, total) = (self.done.load(Ordering::Relaxed), self.total.load(Ordering::Relaxed));
        if total > 0 && done >= total && self.twice.load(Ordering::Relaxed) {
            Stage::After
        } else if done > 0 {
            Stage::Frames
        } else {
            Stage::Sound
        }
    }

    pub fn fraction(&self) -> f32 {
        let total = self.total.load(Ordering::Relaxed);
        let frames = if total <= 0 { 0.0 } else { self.done.load(Ordering::Relaxed) as f32 / total as f32 };
        let after = self.after.load(Ordering::Relaxed) as f32 / 1000.0;
        match (total <= 0, self.twice.load(Ordering::Relaxed)) {
            (true, _) => after,
            (false, false) => frames,
            (false, true) => Progress::FRAMES * frames + (1.0 - Progress::FRAMES) * after,
        }
    }

    /// Seconds still to wait, once the pace is known.
    pub fn left(&self) -> Option<f64> {
        let (since, f) = (self.begun.get()?.elapsed().as_secs_f64(), f64::from(self.fraction()));
        (since > 1.0 && f > 0.01).then(|| since * (1.0 - f) / f)
    }

    /// Starts counting, up to `total`.
    pub(crate) fn begin(&self, total: i64) {
        self.twice.store(false, Ordering::Relaxed);
        self.done.store(0, Ordering::Relaxed);
        self.total.store(total, Ordering::Relaxed);
    }

    /// `n` more are made.
    pub(crate) fn add(&self, n: i64) {
        self.done.fetch_add(n, Ordering::Relaxed);
        self.begun.get_or_init(Instant::now);
    }

    pub(crate) fn is_cancelled(&self) -> bool {
        self.cancel.load(Ordering::Relaxed)
    }

    /// An error once it is canceled.
    pub(crate) fn go_on(&self) -> Result<(), String> {
        if self.is_cancelled() { Err(tr(CANCELLED).to_owned()) } else { Ok(()) }
    }

    /// For what follows the frames.
    fn tell(&self) -> impl FnMut(f32) -> bool {
        |p| {
            self.after.store((p * 1000.0) as u32, Ordering::Relaxed);
            self.begun.get_or_init(Instant::now);
            !self.cancel.load(Ordering::Relaxed)
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Report {
    /// Where it is: beside the file asked for, if that one could not be replaced. The folder of numbered pictures.
    pub path: PathBuf,
    /// The files written besides: the parts of a sound.
    pub others: Vec<PathBuf>,
    /// 0: the sound alone.
    pub frames: i64,
    pub seconds: f64,
    pub bytes: u64,
    /// Who encoded: a card asked for may have failed.
    pub device: Device,
    /// What the picture became to fit.
    pub size: (u32, u32),
    pub rate: FrameRate,
    /// Frames of slow motion asked of the AI engine, that the optical flow made ([`crate::between`]).
    pub without_ai: u64,
    /// What is to be said of the plug-ins of others ([`crate::plugins`]).
    pub plugins: Vec<String>,
    /// How its sound was brought to the loudness of the project.
    pub loud: Option<Leveled>,
}

impl Report {
    /// What is to be told besides, if anything did not go as asked.
    pub fn but(&self) -> Option<String> {
        let frames = (self.without_ai > 0).then(|| trn!("the AI engine could not make {n} frame of the slow motion, the optical flow did", "the AI engine could not make {n} frames of the slow motion, the optical flow did", self.without_ai));
        let all: Vec<String> = frames.into_iter().chain(self.plugins.iter().cloned()).collect();
        (!all.is_empty()).then(|| all.join(" · "))
    }
}

pub const CANCELLED: &str = convert::STOPPED;

/// Message when the export would replace a file the project is made of.
pub const IS_A_SOURCE: &str = n_("this file is used in the project, the export would erase it: choose another name");

/// `out` is one of the media of the project.
pub fn is_a_source(project: &Project, rt: &Runtime, out: &Path) -> bool {
    let Ok(out) = out.canonicalize() else { return false };
    let files = project.media.iter().flat_map(|m| m.files()).map(|path| rt.resolve(path));
    files.filter_map(|f| f.canonicalize().ok()).any(|f| f == out)
}

/// Frames to export: the whole project, or the frames covering `range` (start, end).
pub fn frame_range(project: &Project, range: Option<(Time, Time)>) -> std::ops::Range<i64> {
    let rate = project.settings.frame_rate;
    match range {
        Some((a, b)) => {
            let (a, b) = (a.min(b).max(Time::ZERO), a.max(b).max(Time::ZERO));
            let first = rate.frame_at(a);
            let mut last = rate.frame_at(b);
            if rate.time_of_frame(last) < b {
                last += 1;
            }
            first..last.max(first + 1)
        }
        None => 0..project.frame_count().max(1),
    }
}

/// Exports the whole project to `out`, or only `range` (the render region drawn on the
/// timeline). On failure or cancellation, nothing is left, and a file already there stays.
pub fn export(project: &Project, rt: &Runtime, out: &Path, order: &Order, range: Option<(Time, Time)>, progress: &Progress) -> Result<Report, String> {
    export_with(project, rt, out, order, range, progress, &render_coded)
}

/// The graph made by `plan`, computed on the processor as an encoder takes it. All those computed at the same
/// time, for one movie or for several, share a certain memory.
pub fn render_coded(plan: &dyn Fn() -> Node, coding: &Coding) -> Vec<u8> {
    static ROOM: Room = Room::new(WORKING);
    let node = plan();
    let _pass = ROOM.enter_with(node.working());
    coding.code(&run(node))
}

/// Renders the graph of a frame in the coding of an encoder. The graph is made on demand: an engine
/// that fails hands over to another.
pub type Render<'a> = dyn Fn(&dyn Fn() -> Node, &Coding) -> Vec<u8> + Sync + 'a;

/// Memory of the frames rendered ahead of the encoder (bytes).
const AHEAD: usize = 512 << 20;

/// Memory of the frames being made at the same time (bytes).
const MAKING: usize = 1 << 30;

/// Memory of what is computed on the processor at the same time, beside what these frames are made of (bytes). Enough
/// for four of them in 4K: fewer would leave some of it idle.
const WORKING: usize = 3 << 30;

/// Lets in as many frames as fit in a certain memory. What one weighs is only known once its graph is
/// made: until then it counts for as much as the last ones, and the very first goes alone. One is
/// always let in, whatever it weighs.
struct Room {
    size: usize,
    state: Mutex<Inside>,
    freed: Condvar,
}

struct Inside {
    frames: usize,
    weight: usize,
    expected: Option<usize>,
}

/// A frame let in, until it is dropped.
struct Pass<'a> {
    room: &'a Room,
    weight: std::cell::Cell<usize>,
}

impl Room {
    const fn new(size: usize) -> Room {
        Room { size, state: Mutex::new(Inside { frames: 0, weight: 0, expected: None }), freed: Condvar::new() }
    }

    fn lock(&self) -> MutexGuard<'_, Inside> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Waits for room for a frame of this weight.
    fn enter_with(&self, weight: usize) -> Pass<'_> {
        let mut s = self.lock();
        while s.frames > 0 && s.weight + weight > self.size {
            s = self.freed.wait(s).unwrap_or_else(|e| e.into_inner());
        }
        s.frames += 1;
        s.weight += weight;
        Pass { room: self, weight: weight.into() }
    }

    /// Waits for room for a frame as heavy as the last ones.
    fn enter(&self) -> Pass<'_> {
        let mut s = self.lock();
        while s.frames > 0 && s.expected.is_none_or(|e| s.weight + e > self.size) {
            s = self.freed.wait(s).unwrap_or_else(|e| e.into_inner());
        }
        let weight = s.expected.unwrap_or(0);
        s.frames += 1;
        s.weight += weight;
        Pass { room: self, weight: weight.into() }
    }
}

impl Pass<'_> {
    /// Says what the frame really weighs.
    fn weighs(&self, weight: usize) {
        let mut s = self.room.lock();
        s.weight = s.weight - self.weight.replace(weight) + weight;
        // A heavy passage is remembered for a while: the frames that follow are often like it.
        s.expected = Some(s.expected.map_or(weight, |e| weight.max(e - e / 8)));
        self.room.freed.notify_all();
    }
}

impl Drop for Pass<'_> {
    fn drop(&mut self) {
        let mut s = self.room.lock();
        s.frames -= 1;
        s.weight -= self.weight.get();
        self.room.freed.notify_all();
    }
}

/// Makes `total` items with `make` on several threads, and hands them in order to `take` on this
/// one, at the same time. At most `ahead` of them wait or are being made. Stops at the first error of
/// `take`.
pub(crate) fn in_order<T: Send, E>(total: i64, ahead: usize, make: &(dyn Fn(i64) -> T + Sync), mut take: impl FnMut(i64, T) -> Result<(), E>) -> Result<(), E> {
    #[derive(Default)]
    struct Line<T> {
        ready: BTreeMap<i64, T>,
        /// Next item to make, and to take.
        next: i64,
        taken: i64,
        over: bool,
    }
    let line = (Mutex::new(Line { ready: BTreeMap::new(), next: 0, taken: 0, over: false }), Condvar::new());
    fn lock<T>(line: &(Mutex<Line<T>>, Condvar)) -> MutexGuard<'_, Line<T>> {
        line.0.lock().unwrap_or_else(|e| e.into_inner())
    }
    /// Ends the work for everyone, even when a thread panics.
    struct Over<'a, T>(&'a (Mutex<Line<T>>, Condvar));
    impl<T> Drop for Over<'_, T> {
        fn drop(&mut self) {
            lock(self.0).over = true;
            self.0.1.notify_all();
        }
    }
    let ahead = ahead.max(1);
    let threads = std::thread::available_parallelism().map_or(8, |n| n.get()).min(ahead);
    std::thread::scope(|s| {
        for _ in 0..threads {
            s.spawn(|| {
                loop {
                    let i = {
                        let mut l = lock(&line);
                        while !l.over && l.next < total && l.next >= l.taken + ahead as i64 {
                            l = line.1.wait(l).unwrap_or_else(|e| e.into_inner());
                        }
                        if l.over || l.next >= total {
                            return;
                        }
                        l.next += 1;
                        l.next - 1
                    };
                    let crash = Over(&line);
                    let made = make(i);
                    std::mem::forget(crash);
                    lock(&line).ready.insert(i, made);
                    line.1.notify_all();
                }
            });
        }
        let _end = Over(&line);
        for i in 0..total {
            let item = {
                let mut l = lock(&line);
                loop {
                    if let Some(item) = l.ready.remove(&i) {
                        break item;
                    }
                    if l.over {
                        // A thread panicked: the scope passes it on.
                        return Ok(());
                    }
                    l = line.1.wait(l).unwrap_or_else(|e| e.into_inner());
                }
            };
            take(i, item)?;
            lock(&line).taken = i + 1;
            line.1.notify_all();
        }
        Ok(())
    })
}

/// Frames after which the failure of an encoder is no longer a refusal of the movie itself, for
/// which the next one is tried.
const SURE: i64 = 200;

/// A file that goes away unless it was put in its place.
pub(crate) struct Draft(pub PathBuf);

impl Draft {
    /// The same for a folder, which is made.
    fn folder(out: &Path) -> Result<Draft, String> {
        let stem = out.file_stem().unwrap_or_default().to_string_lossy();
        let path = out.with_file_name(format!("{stem}.partial-{}", std::process::id()));
        std::fs::create_dir(&path).map_err(|e| tr!("{path}: {error}", path = path.display(), error = e))?;
        Ok(Draft(path))
    }

    /// Puts a folder at `to`, or under a free name beside it: what is in the one that is there may be dear.
    fn settle_new(self, to: &Path) -> Result<PathBuf, String> {
        let name = to.file_name().unwrap_or_default().to_string_lossy().into_owned();
        let others = (2..10_000).map(|n| to.with_file_name(format!("{name} ({n})")));
        let free = std::iter::once(to.to_path_buf()).chain(others).find(|p| !p.exists()).ok_or_else(|| tr!("the file could not be written ({error})", error = name))?;
        std::fs::rename(&self.0, &free).map_err(|e| tr!("the file could not be written ({error})", error = e))?;
        Ok(free)
    }

    /// Beside `out`, for `what`.
    pub(crate) fn new(out: &Path, what: &str, extension: &str) -> Draft {
        let stem = out.file_stem().unwrap_or_default().to_string_lossy();
        Draft(out.with_file_name(format!("{stem}.{what}-{}.{extension}", std::process::id())))
    }

    /// Puts it at `out`, or beside it under a free name if that file is open somewhere.
    pub(crate) fn settle(self, out: &Path) -> Result<PathBuf, String> {
        let (stem, extension) = (out.file_stem().unwrap_or_default().to_string_lossy().into_owned(), out.extension().unwrap_or_default().to_string_lossy().into_owned());
        let others = (2..100).map(|n| out.with_file_name(format!("{stem} ({n}).{extension}"))).filter(|p| !p.exists());
        let mut failed = None;
        for to in std::iter::once(out.to_path_buf()).chain(others.take(3)) {
            match std::fs::rename(&self.0, &to) {
                Ok(()) => return Ok(to),
                Err(e) => failed = failed.or(Some(e)),
            }
        }
        Err(tr!("the file could not be written ({error})", error = failed.map_or_else(String::new, |e| e.to_string())))
    }
}

impl Drop for Draft {
    fn drop(&mut self) {
        // A folder only has what was put in it since it was made.
        let _ = if self.0.is_dir() { std::fs::remove_dir_all(&self.0) } else { std::fs::remove_file(&self.0) };
    }
}

/// The folder where the pictures of an export to `out` go: "Trip.png" gives "Trip/Trip_0001.png" and the others.
pub fn folder_of(out: &Path) -> PathBuf {
    out.with_extension("")
}

/// Whether the subtitles `file` were written with the movie `out`: the next ones can take their place. Those that
/// someone wrote, or corrected since, stay.
fn came_with(file: &Path, out: &Path) -> bool {
    let when = |p: &Path| std::fs::metadata(p).and_then(|m| m.modified()).ok();
    when(file).zip(when(out)).is_some_and(|(file, movie)| file.duration_since(movie).unwrap_or_else(|e| e.duration()) < Duration::from_secs(10))
}

/// `file`, or the first of "name (2)", "name (3)"… that is not there.
fn free(file: &Path) -> PathBuf {
    let (stem, extension) = (file.file_stem().unwrap_or_default().to_string_lossy(), file.extension().unwrap_or_default().to_string_lossy());
    let others = (2..10_000).map(|n| file.with_file_name(format!("{stem} ({n}).{extension}")));
    std::iter::once(file.to_path_buf()).chain(others).find(|f| !f.exists()).unwrap_or_else(|| file.to_path_buf())
}

/// The file of a part of the sound exported to `out`: "Trip - Voices.wav".
pub fn file_of(out: &Path, part: &Part) -> PathBuf {
    let (stem, extension) = (out.file_stem().unwrap_or_default().to_string_lossy(), out.extension().unwrap_or_default().to_string_lossy());
    out.with_file_name(format!("{stem} - {}", clean(&format!("{}.{extension}", part.name))))
}

/// The parts of the sound that an export of `range` has besides the mix.
pub fn parts_of(project: &Project, order: &Order, range: Option<(Time, Time)>) -> Vec<Part> {
    parts::of(project, order.parts(), range.map_or((Time::ZERO, project.ends()), |(a, b)| (a.min(b), a.max(b))))
}

/// Sounds mixed at the same time: beside their decoders, each takes one processor.
fn sounds_at_once() -> usize {
    std::thread::available_parallelism().map_or(4, |n| n.get() / 2).clamp(2, 8)
}

/// Mixes what is heard of `project` from `from` to `to`: the whole first, then each of `parts`, brought to its
/// loudness with it. On two speakers, a project on six is what they play of it.
fn sounds(project: &Project, rt: &Runtime, order: &Order, parts: &[Part], (from, to): (Time, Time), progress: &Progress) -> Result<(Vec<Track>, Option<Leveled>), String> {
    let s = &project.settings;
    let channels = order.channels(s);
    // What goes down while someone speaks: all the voices have to be known.
    let Some((spoken, voices)) = duck::ready(project, rt, &|_| !progress.is_cancelled()) else { return Err(tr(CANCELLED).to_owned()) };
    let spoken = loud::as_mixed(&spoken);
    // It is known once the sound is whole.
    let level = project.loudness.as_ref().filter(|l| l.on);
    let meter = Mutex::new(level.map(|_| Meter::new(s.sample_rate, channels)));
    let mixes = at_once(1 + parts.len(), sounds_at_once(), progress, &|n, stop| {
        let part = n.checked_sub(1).map(|n| &parts[n]);
        let renderer = part.map_or_else(AudioRenderer::new, |p| AudioRenderer::of_tracks(&p.tracks));
        let mut meter = if part.is_none() { Some(meter.lock().unwrap_or_else(|e| e.into_inner())) } else { None };
        unless(&|| stop.asked(), || {
            let mut laid = AudioBuffer::default();
            Mix::record(s.sample_rate, channels, |write| {
                render_with(renderer, &spoken, &voices, (from, to), |block| {
                    stop.go_on()?;
                    let block = if block.channels() == channels {
                        block
                    } else {
                        laid.resize(channels, block.frames());
                        rveg_audio::around::lay(block, &mut laid);
                        &laid
                    };
                    if let Some(m) = meter.as_mut().and_then(|m| m.as_mut()) {
                        m.push(block);
                    }
                    write(block)
                })
            })
        })
    })?;
    let fitted = level.zip(meter.into_inner().unwrap_or_else(|e| e.into_inner())).and_then(|(l, meter)| Some((meter.finish().fit(l.target, l.ceiling)?, l.ceiling)));
    if let Some((f, ceiling)) = &fitted {
        at_once(mixes.len(), sounds_at_once(), progress, &|n, stop| {
            let mut leveler = Leveler::new(s.sample_rate, channels);
            mixes[n].rework(leveler.late(), |block| {
                stop.go_on()?;
                leveler.level(block, f.gain_db, *ceiling);
                Ok(())
            })
        })?;
    }
    let names = std::iter::once(tr!("Mix").to_owned()).chain(parts.iter().map(|p| p.name.clone()));
    Ok((names.zip(mixes).map(|(name, sound)| Track { name, sound }).collect(), fitted.map(|(f, _)| f)))
}

/// Quality of the movie a GIF is made from.
const FOR_GIF: u8 = 12;

/// Like [`export`], with the frames rendered by `render`: the same graph run by another engine.
/// Called in parallel from several threads.
pub fn export_with(project: &Project, rt: &Runtime, out: &Path, order: &Order, range: Option<(Time, Time)>, progress: &Progress, render: &Render) -> Result<Report, String> {
    let started = Instant::now();
    let own = &order.project(project);
    let s = &own.settings;
    if let What::Video(codec) = order.what
        && order.is_hdr(&project.settings)
        && !codec.supports_hdr()
    {
        return Err(tr(rveg_media::NO_HDR_H264).into());
    }
    let pictures = order.what == What::Video(VideoCodec::Pictures);
    let parts = parts_of(project, order, range);
    let beside: Vec<PathBuf> = if matches!(order.what, What::Sound(_)) { parts.iter().map(|p| file_of(out, p)).collect() } else { Vec::new() };
    if !pictures && beside.iter().map(PathBuf::as_path).chain([out]).any(|file| is_a_source(project, rt, file)) {
        return Err(tr(IS_A_SOURCE).into());
    }
    // Its last subtitle may go on after everything else.
    let frames = frame_range(own, range.or_else(|| (order.captions() != Captions::Picture).then(|| (Time::ZERO, project.duration()))));
    let (from, to) = (s.frame_rate.time_of_frame(frames.start), s.frame_rate.time_of_frame(frames.end));
    let seconds = (to - from).seconds();
    let limit = order.limit();
    if limit.is_some_and(|l| order.what != What::Gif && !convert::can_fit(l, seconds)) {
        return Err(tr(convert::TOO_LONG).into());
    }
    let total = if matches!(order.what, What::Sound(_)) { 0 } else { frames.end - frames.start };
    progress.twice.store(limit.is_some() || order.what == What::Gif, Ordering::Relaxed);
    progress.after.store(0, Ordering::Relaxed);
    progress.done.store(0, Ordering::Relaxed);
    progress.total.store(total, Ordering::Relaxed);
    let cancelled = || progress.go_on();
    cancelled()?;
    let mut report = Report { path: out.to_path_buf(), others: Vec::new(), frames: total, seconds: 0.0, bytes: 0, device: Device::Processor, size: order.size(&project.settings), rate: s.frame_rate, without_ai: 0, plugins: Vec::new(), loud: None };
    let missed = crate::between::missed();
    // Nobody hears a GIF, nor pictures.
    let silent = order.what == What::Gif || pictures;
    let sounds = if silent {
        Vec::new()
    } else {
        let (sounds, loud) = sounds(own, rt, order, &parts, (from, to), progress)?;
        report.loud = loud;
        report.plugins = crate::plugins::told_since(own, started);
        sounds
    };
    if pictures {
        let folder = Draft::folder(out)?;
        let digits = total.to_string().len().max(4);
        let name = rveg_media::numbered::names(&folder.0, &out.file_stem().unwrap_or_default().to_string_lossy(), digits);
        film(own, rt, &name, order, frames.start, total, Along::default(), progress, render)?;
        report.path = folder.settle_new(&folder_of(out))?;
        let files = std::fs::read_dir(&report.path).into_iter().flatten().flatten();
        report.bytes = files.filter_map(|f| f.metadata().ok()).map(|m| m.len()).sum();
        report.seconds = started.elapsed().as_secs_f64();
        report.without_ai = crate::between::missed().saturating_sub(missed).min(total.max(0) as u64);
        return Ok(report);
    }
    let spoken = if order.captions() == Captions::Picture { Vec::new() } else { subtitles::streams(project, (from, to)) };
    // One alone says nothing.
    let marks = Some(chapters::of(project, order.chapters(), (from, to))).filter(|m| m.len() > 1).unwrap_or_default();
    let words = Words::write(&marks, if order.captions() == Captions::File { &spoken } else { &[] }, s.sample_rate)?;
    let told = if order.captions() == Captions::Beside { subtitles::files_beside(out, &spoken) } else { Vec::new() };
    let ours: Vec<bool> = told.iter().map(|to| came_with(to, out)).collect();
    let done = Draft::new(out, "partial", order.what.extension());
    let mut others = Vec::new();
    match order.what {
        What::Sound(codec) => {
            let all = sounds.len() as f32;
            for (n, track) in sounds.iter().enumerate() {
                let to = if n == 0 { &done } else { others.push(Draft::new(&beside[n - 1], "partial", codec.extension())); &others[n - 1] };
                let mut tell = progress.tell();
                convert::write_sound(&track.sound, &words, &to.0, codec, order.kbps(&project.settings), &mut |p| tell((n as f32 + p) / all))?;
            }
        }
        What::Gif => {
            // Made twice as large, for its colors, which a movie keeps at half its size.
            let (w, h) = report.size;
            let master = Order { what: What::Video(VideoCodec::H264), quality: FOR_GIF, fast: true, limit: None, lines: Lines::Exactly(w.min(h) * 2), ..*order };
            let movie = Draft::new(out, "master", "mp4");
            film(own, rt, &movie.0, &master, frames.start, total, Along::default(), progress, render)?;
            report.size = convert::gif(&movie.0, &done.0, report.size, limit, seconds, &mut progress.tell())?;
        }
        What::Video(codec) => {
            // First as if it could weigh anything, on the card if there is one: it may well fit.
            let first = Order { fast: order.fast || limit.is_some(), ..*order };
            report.device = film(own, rt, &done.0, &first, frames.start, total, Along { sounds: sounds.clone(), words: words.clone() }, progress, render)?;
            if let Some(limit) = limit.filter(|l| std::fs::metadata(&done.0).is_ok_and(|m| m.len() > *l)) {
                let movie = Draft::new(out, "master", codec.extension());
                std::fs::rename(&done.0, &movie.0).map_err(|e| e.to_string())?;
                let size = rveg_media::even(report.size);
                let maker = cards::encoders(codec, false, size, order.fast, &|| progress.go_on().is_err()).into_iter().next();
                progress.go_on()?;
                let maker = maker.ok_or_else(|| tr(cards::NO_AV1))?;
                let fit = Fit { from: &movie.0, to: &done.0, sound: &sounds[0].sound, words: &words, limit, size, rate: s.frame_rate, codec, maker };
                let Fitted { size, rate } = convert::fit(&fit, &mut progress.tell())?;
                (report.size, report.rate, report.device) = (size, rate, maker.device());
            }
        }
    }
    progress.after.store(1000, Ordering::Relaxed);
    report.path = done.settle(out)?;
    report.others = others.into_iter().zip(&beside).map(|(draft, to)| draft.settle(to)).collect::<Result<_, _>>()?;
    for ((to, s), ours) in told.iter().zip(&spoken).zip(ours) {
        let draft = Draft::new(to, "partial", "srt");
        std::fs::write(&draft.0, &s.text).map_err(|e| tr!("{path}: {error}", path = to.display(), error = e))?;
        report.others.push(draft.settle(&if ours { to.clone() } else { free(to) })?);
    }
    report.bytes = std::fs::metadata(&report.path).map_or(0, |m| m.len());
    report.seconds = started.elapsed().as_secs_f64();
    report.without_ai = crate::between::missed().saturating_sub(missed).min(total.max(0) as u64);
    Ok(report)
}

/// Makes the movie `order` of `total` frames of `project` from `first`, and says who encoded it.
#[allow(clippy::too_many_arguments)]
fn film(project: &Project, rt: &Runtime, out: &Path, order: &Order, first: i64, total: i64, along: Along, progress: &Progress, render: &Render) -> Result<Device, String> {
    let s = &project.settings;
    let What::Video(codec) = order.what else { return Err(tr!("nothing to encode").into()) };
    let opts = order.encoding(codec, s);
    let reel = Reel { out, size: order.size(s), rate: s.frame_rate, opts, total, along, may_stand: false, shared: false };
    // The last one is only done once the file is.
    let step = |made: i64| {
        progress.done.store(made.min(total - 1), Ordering::Relaxed);
        if made > 0 {
            progress.begun.get_or_init(Instant::now);
        }
    };
    let made = film_of(&reel, &|i| order.plan(project, rt, first + i), &step, &|| progress.cancel.load(Ordering::Relaxed), render)?;
    progress.done.store(total, Ordering::Relaxed);
    made.ok_or_else(|| tr!("nothing to encode").into())
}

/// Movies made at the same time, when there are many short ones: each waits for its files, then for its encoder, much
/// longer than it takes to make its pictures.
const LANES: usize = 3;

/// What ends several works at once.
pub(crate) struct Stop<'a> {
    progress: &'a Progress,
    /// The first that failed.
    failed: OnceLock<String>,
}

impl Stop<'_> {
    pub(crate) fn asked(&self) -> bool {
        self.progress.cancel.load(Ordering::Relaxed) || self.failed.get().is_some()
    }

    /// An error once it is.
    pub(crate) fn go_on(&self) -> Result<(), String> {
        if self.asked() { Err(tr(CANCELLED).to_owned()) } else { Ok(()) }
    }
}

/// What `make` makes of each number up to `total`, several movies at the same time. The first one that fails stops
/// the others.
pub(crate) fn together<T: Send>(total: usize, progress: &Progress, make: &(dyn Fn(usize, &Stop) -> Result<T, String> + Sync)) -> Result<Vec<T>, String> {
    at_once(total, LANES, progress, make)
}

/// The same with `lanes` of them at the same time.
fn at_once<T: Send>(total: usize, lanes: usize, progress: &Progress, make: &(dyn Fn(usize, &Stop) -> Result<T, String> + Sync)) -> Result<Vec<T>, String> {
    let stop = Stop { progress, failed: OnceLock::new() };
    let mut all = Vec::with_capacity(total);
    let one = |i: i64| stop.go_on().and_then(|()| make(i as usize, &stop)).map_err(|e| _ = stop.failed.set(e));
    match in_order(total as i64, lanes, &one, |_, made| made.map(|m| all.push(m))) {
        Ok(()) => Ok(all),
        Err(()) => Err(stop.failed.into_inner().unwrap_or_default()),
    }
}

/// A movie to make, one picture after another.
pub(crate) struct Reel<'a> {
    pub out: &'a Path,
    pub size: (u32, u32),
    pub rate: FrameRate,
    pub opts: EncodeOptions,
    pub total: i64,
    pub along: Along,
    /// Its pictures may well all be the same one: it is then not made.
    pub may_stand: bool,
    /// Others are made at the same time: it takes its share of the memory only.
    pub shared: bool,
}

/// Makes `reel` of the graphs of `plan`, and says who encoded it; `None`: all its pictures are the same, and
/// nothing is written. `step`: how many of them are made; it goes back to 0 when an encoder gives up and
/// another one starts again.
pub(crate) fn film_of(reel: &Reel, plan: &(dyn Fn(i64) -> Node + Sync), step: &dyn Fn(i64), cancel: &(dyn Fn() -> bool + Sync), render: &Render) -> Result<Option<Device>, String> {
    let (opts, codec, total, (w, h)) = (&reel.opts, reel.opts.codec, reel.total, reel.size);
    let coding = opts.coding();
    let share = if reel.shared { LANES } else { 1 };
    let ahead = (AHEAD / share / coding.bytes(w, h).max(1)).clamp(4, 3 * std::thread::available_parallelism().map_or(8, |n| n.get()).max(2));
    // Beside its sources, a frame takes at least a picture of the size of the output.
    let (room, working) = (Room::new(MAKING / share), w as usize * h as usize * size_of::<rveg_video::Rgba>());
    let mut encoders = cards::encoders(codec, opts.hdr.is_some(), reel.size, opts.fast, cancel).into_iter();
    if cancel() {
        return Err(tr(CANCELLED).to_owned());
    }
    let mut encoder = encoders.next().ok_or_else(|| tr(cards::NO_AV1))?;
    let guard = Guard::default();
    std::thread::scope(|s| loop {
        let _over = guard.watch(s, cancel);
        let start = || Encoder::start_with(encoder, reel.out, w, h, reel.rate, reel.along.clone(), opts).inspect(|e| guard.takes(e.ender()));
        let mut enc = if reel.may_stand { None } else { Some(start()?) };
        // The first picture, as long as those that follow are the same.
        let mut first: Option<Vec<u8>> = None;
        let mut made = 0;
        let make = |i| {
            let pass = room.enter();
            // Given up: nothing more is begun.
            if cancel() {
                return Vec::new();
            }
            let plan = || {
                let node = plan(i);
                pass.weighs(node.weight() + working);
                if cancel() { Node::Fill { width: w, height: h, color: rveg_video::Rgba::BLACK } } else { node }
            };
            render(&plan, &coding)
        };
        let result = in_order(total, ahead, &make, |i, frame| {
            if cancel() {
                return Err(tr(CANCELLED).to_owned());
            }
            match (&mut enc, &first) {
                (Some(enc), _) => enc.write(&frame)?,
                (None, None) => first = Some(frame),
                (None, Some(same)) if *same == frame => {}
                (None, Some(same)) => {
                    let mut e = start()?;
                    let all = (0..i).try_for_each(|_| e.write(same)).and_then(|()| e.write(&frame));
                    enc = Some(e);
                    first = None;
                    all?;
                }
            }
            made = i + 1;
            step(made);
            Ok(())
        });
        let result = match (result, enc) {
            (Ok(()), None) => return Ok(None),
            (Ok(()), Some(enc)) => enc.finish(),
            (Err(e), enc) => {
                enc.into_iter().for_each(Encoder::cancel);
                Err(e)
            }
        };
        let Err(e) = result else { return Ok(Some(encoder.device())) };
        // A card that refuses this size, or is busy elsewhere, says so at once: the next one. Of small pictures, many are
        // on their way to it by then, and it is only asked once those that are the same are over.
        let begun = std::fs::metadata(reel.out).is_ok_and(|m| m.len() > 0);
        let sure = cancel() || begun && made >= SURE;
        let _ = std::fs::remove_file(reel.out);
        let Some(next) = encoders.next().filter(|_| !sure) else { return Err(if cancel() { tr(CANCELLED).to_owned() } else { e }) };
        encoder = next;
        step(0);
    })
}

/// Ends the encoder at work as soon as the movie is given up: it may be a while before it takes another frame, or
/// before its file is finished.
#[derive(Default)]
struct Guard {
    encoder: Mutex<Option<Ender>>,
}

/// Whoever watches stops when this is dropped.
struct Watched(Arc<AtomicBool>, Thread);

impl Guard {
    fn takes(&self, encoder: Option<Ender>) {
        *self.encoder.lock().unwrap_or_else(|e| e.into_inner()) = encoder;
    }

    fn watch<'s>(&'s self, s: &'s Scope<'s, '_>, cancel: &'s (dyn Fn() -> bool + Sync)) -> Watched {
        const OFTEN: Duration = Duration::from_millis(20);
        let over = Arc::<AtomicBool>::default();
        let seen = over.clone();
        let watch = s.spawn(move || {
            while !seen.load(Ordering::Acquire) {
                if cancel() {
                    self.encoder.lock().unwrap_or_else(|e| e.into_inner()).iter().for_each(Ender::end);
                }
                std::thread::park_timeout(OFTEN);
            }
        });
        Watched(over, watch.thread().clone())
    }
}

impl Drop for Watched {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Release);
        self.1.unpark();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::*;
    use crate::{Quality, plan_frame};
    use crate::order::{Framing, Parts, Shape, SoundCodec};
    use rveg_core::PluginRef;
    use rveg_core::params::values;

    /// Takes this folder away once all that was made after it is gone: a file that is still read would stay.
    struct Gone(PathBuf);

    impl Drop for Gone {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn frames_made_at_once_fit_in_their_room() {
        let room = Room::new(100);
        let inside = || {
            let s = room.lock();
            (s.frames, s.weight, s.expected)
        };
        // The first one goes alone; those that follow count for as much.
        let first = room.enter();
        assert_eq!(inside(), (1, 0, None));
        first.weighs(30);
        let (second, third) = (room.enter(), room.enter());
        assert_eq!(inside(), (3, 90, Some(30)));
        second.weighs(5);
        assert_eq!(inside(), (3, 65, Some(27)));
        drop((first, second, third));
        assert_eq!(inside(), (0, 0, Some(27)));
        // One whose weight is known waits for as much.
        let known = Room::new(100);
        let heavy = known.enter_with(250);
        std::thread::scope(|s| {
            let light = s.spawn(|| drop(known.enter_with(60)));
            std::thread::sleep(std::time::Duration::from_millis(20));
            assert!(!light.is_finished());
            drop(heavy);
        });
        let (a, b) = (known.enter_with(60), known.enter_with(40));
        assert_eq!(known.lock().weight, 100);
        drop((a, b));
        // Never more than fits, but one always gets in; and a frame that panics leaves its place.
        let most = Mutex::new(0);
        let make = |i: i64| {
            let pass = room.enter();
            let weight = if i == 40 { 500 } else { 40 };
            pass.weighs(weight);
            std::thread::sleep(std::time::Duration::from_micros(200));
            let frames = inside().0;
            let mut most = most.lock().unwrap();
            *most = (*most).max(frames);
        };
        assert_eq!(in_order(200, 16, &make, |_, ()| Ok::<(), ()>(())), Ok(()));
        let most = most.into_inner().unwrap();
        assert!((1..=4).contains(&most), "{most}");
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _pass = room.enter();
            panic!("a frame");
        }));
        assert_eq!((inside().0, inside().1), (0, 0));
    }

    #[test]
    fn items_made_at_once_are_taken_in_order() {
        use std::sync::atomic::AtomicUsize;
        let (making, most) = (AtomicUsize::new(0), AtomicUsize::new(0));
        let taken = Mutex::new(0i64);
        let make = |i: i64| {
            most.fetch_max(making.fetch_add(1, Ordering::SeqCst) + 1, Ordering::SeqCst);
            // Never more than 6 ahead of what is taken.
            assert!(i < *taken.lock().unwrap() + 6, "item {i} made too early");
            std::thread::sleep(std::time::Duration::from_micros((i as u64 * 7919) % 900));
            making.fetch_sub(1, Ordering::SeqCst);
            i * i
        };
        let mut got = Vec::new();
        let all = in_order(300, 6, &make, |i, v| {
            got.push((i, v));
            *taken.lock().unwrap() = i + 1;
            Ok::<(), ()>(())
        });
        assert_eq!((all, got), (Ok(()), (0..300).map(|i| (i, i * i)).collect()));
        assert!(most.load(Ordering::SeqCst) > 1, "one at a time");
        // An error stops everything; a crash in a thread is passed on, it does not hang.
        assert_eq!(in_order(1000, 4, &|i| i, |i, _| if i == 7 { Err("full") } else { Ok(()) }), Err("full"));
        let crash = std::panic::catch_unwind(|| in_order(100, 4, &|i| assert!(i != 20), |_, ()| Ok::<(), ()>(())));
        assert!(crash.is_err());
        assert_eq!(in_order(0, 4, &|i| i, |_, _| Err("nothing to take")), Ok(()));
    }

    #[test]
    fn a_project_exports_to_mp4_and_reimports() {
        if rveg_media::tools().is_none() {
            return eprintln!("FFmpeg missing: test skipped");
        }
        // 1 s red then 1 s blue, a beep in the middle.
        let mut p = Project::new(ProjectSettings { width: 96, height: 54, ..Default::default() });
        let solid = |c: [f32; 4]| MediaSource::VideoGenerator { generator: PluginRef::new("rveg.gen.solid", values([("color", c.into())])), width: 96, height: 54 };
        let red = p.add_media("Red", solid([1.0, 0.0, 0.0, 1.0]));
        let blue = p.add_media("Blue", solid([0.0, 0.0, 1.0, 1.0]));
        let beep = p.add_media("Beep", MediaSource::AudioGenerator { generator: PluginRef::new("rveg.gen.tone", Default::default()) });
        p.add_video_track("V");
        p.add_audio_track("A");
        let (a, b, c) = (p.new_id(), p.new_id(), p.new_id());
        p.video_tracks[0].add(VideoEvent::new(a, red, Time::ZERO, Time::from_seconds(1.0)));
        p.video_tracks[0].add(VideoEvent::new(b, blue, Time::from_seconds(1.0), Time::from_seconds(1.0)));
        p.audio_tracks[0].add(AudioEvent::new(c, beep, Time::from_seconds(0.5), Time::from_seconds(1.0)));
        let rt = Runtime::for_project(&p);
        let dir = std::env::temp_dir().join(format!("rustyveg-export-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let _gone = Gone(dir.clone());
        let out = dir.join("film.mp4");
        let progress = Progress::default();
        let report = export(&p, &rt, &out, &Order::default(), None, &progress).unwrap();
        assert_eq!(report.frames, p.frame_count());
        assert_eq!(progress.fraction(), 1.0);

        // The file re-imports like any other video.
        let mut q = Project::new(ProjectSettings { width: 96, height: 54, ..Default::default() });
        let film = q.add_media("Film", MediaSource::File { path: out.clone() });
        let rt2 = Runtime::for_project(&q);
        assert!(rt2.error(film).is_none(), "{:?}", rt2.error(film));
        assert!((rt2.duration(film).unwrap().seconds() - 2.0).abs() < 0.05);
        // It is now a source: no export may replace it, however its path is written.
        let before = std::fs::metadata(&out).unwrap().len();
        for path in [out.clone(), dir.join(".").join("film.mp4")] {
            assert_eq!(export(&q, &rt2, &path, &Order::default(), None, &Progress::default()), Err(IS_A_SOURCE.into()));
        }
        assert_eq!(std::fs::metadata(&out).unwrap().len(), before);
        let v = rt2.video(film);
        assert_eq!(v.size(), (96, 54));
        // Tagged BT.709 end to end (otherwise players guess).
        let info = rveg_media::probe(&out).unwrap().video.unwrap();
        assert_eq!((info.transfer.as_str(), info.primaries.as_str(), info.pix_fmt.as_str()), ("bt709", "bt709", "yuv420p"));
        let px = |n: i64| v.frame(n).get(48, 27);
        assert!(px(10).r > 0.8 && px(10).b < 0.2, "red: {:?}", px(10));
        assert!(px(50).b > 0.8 && px(50).r < 0.2, "blue: {:?}", px(50));
        // The beep is there (between 0.5 and 1.5 s), silence around it.
        let audio = rt2.audio(film).unwrap();
        let mut buf = rveg_audio::AudioBuffer::new(2, 4800);
        audio.read(48_000, &mut buf);
        assert!(buf.rms() > 0.01, "beep missing");
        audio.read(4_800, &mut buf);
        assert!(buf.rms() < 0.001, "no silence before the beep");

        // Cancellation: nothing is left on disk.
        let cancelled = dir.join("annule.mp4");
        let progress = Progress::default();
        progress.cancel.store(true, Ordering::Relaxed);
        assert_eq!(export(&p, &rt, &cancelled, &Order::default(), None, &progress), Err(CANCELLED.into()));
        assert!(!cancelled.exists());

        // Render region from 0.5 to 1.5 s: one second, half red then half blue, beep throughout.
        let part = dir.join("region.mp4");
        let report = export(&p, &rt, &part, &Order::default(), Some((Time::from_seconds(1.5), Time::from_seconds(0.5))), &Progress::default()).unwrap();
        assert_eq!(report.frames, 30);
        let mut q = Project::new(ProjectSettings { width: 96, height: 54, ..Default::default() });
        let film = q.add_media("Region", MediaSource::File { path: part.clone() });
        let rt3 = Runtime::for_project(&q);
        assert!((rt3.duration(film).unwrap().seconds() - 1.0).abs() < 0.05);
        let v = rt3.video(film);
        let px = |n: i64| v.frame(n).get(48, 27);
        assert!(px(5).r > 0.8 && px(5).b < 0.2, "red at the start: {:?}", px(5));
        assert!(px(14).r > 0.8, "frame 14 = 0.966 s, still red: {:?}", px(14));
        assert!(px(15).b > 0.8, "frame 15 = 1.0 s, already blue: {:?}", px(15));
        assert!(px(25).b > 0.8 && px(25).r < 0.2, "blue at the end: {:?}", px(25));
        let audio = rt3.audio(film).unwrap();
        audio.read(2_400, &mut buf);
        assert!(buf.rms() > 0.01, "the beep starts with the region");
    }

    #[test]
    fn an_hdr_project_exports_10_bit_pq_and_hlg_with_its_metadata_and_reimports() {
        use rveg_video::color::{ColorSpace, Hdr, HdrTransfer};
        let Some(tools) = rveg_media::tools() else {
            return eprintln!("FFmpeg missing: test skipped");
        };
        let dir = std::env::temp_dir().join(format!("rustyveg-hdr-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let _gone = Gone(dir.clone());
        let grey = [0.5, 0.35, 0.65, 1.0];
        for (transfer, codec, fast, file, trc, pix) in [
            (HdrTransfer::Pq, VideoCodec::Hevc, false, "pq.mp4", "smpte2084", "yuv420p10le"),
            (HdrTransfer::Pq, VideoCodec::Hevc, true, "pq-fast.mp4", "smpte2084", "yuv420p10le"),
            (HdrTransfer::Pq, VideoCodec::Av1, false, "pq-av1.mp4", "smpte2084", "yuv420p10le"),
            (HdrTransfer::Pq, VideoCodec::Av1, true, "pq-av1-fast.mp4", "smpte2084", "yuv420p10le"),
            (HdrTransfer::Hlg, VideoCodec::ProRes, false, "hlg.mov", "arib-std-b67", "yuv422p10le"),
        ] {
            if cards::encoders(codec, true, (256, 144), fast, &|| false).is_empty() {
                eprintln!("{codec:?}: no encoder here");
                continue;
            }
            let hdr = Some(Hdr { transfer, peak: 1000.0 });
            let settings = ProjectSettings { width: 256, height: 144, hdr, ..Default::default() };
            let mut p = Project::new(settings.clone());
            let solid = p.add_media("Grey", MediaSource::VideoGenerator { generator: PluginRef::new("rveg.gen.solid", values([("color", grey.into())])), width: 256, height: 144 });
            p.add_video_track("V");
            let id = p.new_id();
            p.video_tracks[0].add(VideoEvent::new(id, solid, Time::ZERO, Time::from_seconds(0.5)));
            let rt = Runtime::for_project(&p);
            let out = dir.join(file);
            // H.264 can't carry HDR: refused before any rendering.
            let h264 = Order { what: What::Video(VideoCodec::H264), ..Default::default() };
            assert_eq!(export(&p, &rt, &out, &h264, None, &Progress::default()), Err(rveg_media::NO_HDR_H264.into()));
            export(&p, &rt, &out, &Order { what: What::Video(codec), fast, ..Default::default() }, None, &Progress::default()).unwrap();
            // Color tags and 10-bit.
            let info = rveg_media::probe(&out).unwrap().video.unwrap();
            assert_eq!((info.transfer.as_str(), info.primaries.as_str(), info.pix_fmt.as_str()), (trc, "bt2020", pix));
            assert!(info.deep());
            // HDR10: mastering display and MaxCLL in the stream.
            if transfer == HdrTransfer::Pq {
                let side = rveg_media::command(&tools.ffprobe)
                    .args(["-v", "error", "-select_streams", "v:0", "-read_intervals", "%+#1", "-show_frames", "-show_entries", "frame=side_data_list", "-of", "json"])
                    .arg(&out)
                    .output()
                    .unwrap();
                let text = String::from_utf8_lossy(&side.stdout);
                assert!(text.contains("Mastering display metadata"), "{text}");
                assert!(text.contains("\"max_content\": 1000"), "{file}: {text}");
            }
            // Re-imported into a project with the same output, it comes out as it went in.
            let mut q = Project::new(settings);
            let film = q.add_media("Film", MediaSource::File { path: out.clone() });
            q.add_video_track("V");
            let id = q.new_id();
            q.video_tracks[0].add(VideoEvent::new(id, film, Time::ZERO, Time::from_seconds(0.5)));
            let rt2 = Runtime::for_project(&q);
            let expected = if transfer == HdrTransfer::Pq { ColorSpace::Pq } else { ColorSpace::Hlg };
            assert_eq!(rt2.video(film).color_space(), expected);
            let px = crate::render_at(&q, &rt2, Time::from_seconds(0.2), Quality::FULL).get(64, 36);
            for (got, want) in [px.r, px.g, px.b].into_iter().zip(grey) {
                assert!((got - want).abs() < 0.012, "{transfer:?}: {px:?} instead of {grey:?}");
            }
        }
    }

    #[test]
    fn a_movie_too_wide_for_the_card_goes_to_the_processor() {
        if rveg_media::tools().is_none() {
            return eprintln!("FFmpeg missing: test skipped");
        }
        // No card takes H.264 beyond 4096 pixels.
        let mut p = Project::new(ProjectSettings { width: 4160, height: 160, ..Default::default() });
        let red = p.add_media("R", MediaSource::VideoGenerator { generator: PluginRef::new("rveg.gen.solid", Default::default()), width: 16, height: 16 });
        p.add_video_track("V");
        let id = p.new_id();
        p.video_tracks[0].add(VideoEvent::new(id, red, Time::ZERO, Time::from_seconds(1.0)));
        let out = std::env::temp_dir().join(format!("rustyveg-wide-{}.mp4", std::process::id()));
        let progress = Progress::default();
        let report = export(&p, &Runtime::for_project(&p), &out, &Order { fast: true, ..Default::default() }, None, &progress).unwrap();
        assert_eq!((report.device, report.frames, progress.fraction()), (Device::Processor, 30, 1.0));
        let film = rveg_media::probe(&out).unwrap().video.unwrap();
        assert_eq!((film.width, film.height, film.frame_count()), (4160, 160, 30));
        std::fs::remove_file(out).ok();
    }

    /// Four seconds that move all the time, with a beep, at 60 fps.
    fn busy(dir: &Path) -> (Project, Runtime) {
        let film = dir.join("busy.mkv");
        let made = rveg_media::command(&rveg_media::tools().unwrap().ffmpeg)
            .args(["-v", "error", "-y", "-f", "lavfi", "-i", "testsrc2=s=640x360:r=60:d=4,noise=alls=14:allf=t", "-c:v", "libx264", "-preset", "ultrafast", "-crf", "10", "-pix_fmt", "yuv420p"])
            .arg(&film)
            .status();
        assert!(made.unwrap().success());
        let mut p = Project::new(ProjectSettings { width: 640, height: 360, frame_rate: FrameRate::FPS_60, ..Default::default() });
        let film = p.add_media("Busy", MediaSource::File { path: film });
        let beep = p.add_media("Beep", MediaSource::AudioGenerator { generator: PluginRef::new("rveg.gen.tone", Default::default()) });
        p.add_video_track("V");
        p.add_audio_track("A");
        let (a, b) = (p.new_id(), p.new_id());
        p.video_tracks[0].add(VideoEvent::new(a, film, Time::ZERO, Time::from_seconds(4.0)));
        p.audio_tracks[0].add(AudioEvent::new(b, beep, Time::from_seconds(1.0), Time::from_seconds(3.0)));
        let rt = Runtime::for_project(&p);
        (p, rt)
    }

    /// What is left in `dir`.
    fn names(dir: &Path) -> Vec<String> {
        let mut all: Vec<String> = std::fs::read_dir(dir).unwrap().flatten().map(|f| f.file_name().to_string_lossy().into_owned()).collect();
        all.sort();
        all
    }

    #[test]
    fn a_movie_never_weighs_more_than_allowed() {
        if rveg_media::tools().is_none() {
            return eprintln!("FFmpeg missing: test skipped");
        }
        let dir = std::env::temp_dir().join(format!("rustyveg-limit-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let _gone = Gone(dir.clone());
        let (p, rt) = busy(&dir);
        let out = dir.join("small.mp4");
        // The one of the day before, that a canceled export leaves alone.
        std::fs::write(&out, "yesterday").unwrap();
        let progress = Progress::default();
        let order = Order { limit: Some(400_000), ..Default::default() };
        let render = |plan: &dyn Fn() -> Node, coding: &Coding| {
            progress.cancel.store(true, Ordering::Relaxed);
            render_coded(plan, coding)
        };
        assert_eq!(export_with(&p, &rt, &out, &order, None, &progress, &render), Err(CANCELLED.into()));
        assert_eq!(std::fs::read(&out).unwrap(), b"yesterday");
        assert_eq!(export(&p, &rt, &out, &Order { limit: Some(9_000), ..order }, None, &Progress::default()), Err(convert::TOO_LONG.into()));
        assert_eq!(names(&dir), ["busy.mkv", "small.mp4"]);

        for (limit, codec) in [(1_500_000, VideoCodec::H264), (400_000, VideoCodec::H264), (120_000, VideoCodec::H264), (400_000, VideoCodec::Hevc)] {
            let progress = Progress::default();
            let report = export(&p, &rt, &out, &Order { what: What::Video(codec), limit: Some(limit), ..order }, None, &progress).unwrap();
            let bytes = std::fs::metadata(&out).unwrap().len();
            let what = format!("{limit}: {report:?}");
            assert!(bytes == report.bytes && bytes <= limit && bytes as f64 > limit as f64 * 0.7, "{what}");
            assert_eq!((progress.fraction(), progress.stage()), (1.0, Stage::After));
            let info = rveg_media::probe(&out).unwrap();
            let film = info.video.unwrap();
            assert_eq!((film.width, film.height), report.size, "{what}");
            assert!((film.frame_count() as f64 - 4.0 * report.rate.fps()).abs() <= 1.0, "{what}: {} frames", film.frame_count());
            assert!(!info.audio.is_empty(), "{what}");
        }
        // Room to spare: made once, as it is.
        let report = export(&p, &rt, &out, &Order { limit: Some(500_000_000), ..order }, None, &Progress::default()).unwrap();
        assert_eq!((report.size, report.rate), ((640, 360), FrameRate::FPS_60));
        assert_eq!(names(&dir), ["busy.mkv", "small.mp4"]);
    }

    /// Cards refuse the pictures that are not as wide as this, and only say it once they are given one.
    #[test]
    fn a_small_film_is_made_whatever_a_card_says_and_when() {
        if rveg_media::tools().is_none() {
            return eprintln!("FFmpeg missing: test skipped");
        }
        let dir = std::env::temp_dir().join(format!("rustyveg-small-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let _gone = Gone(dir.clone());
        for ((width, height), still, may_stand) in [((144, 144), 400, true), ((144, 144), 10, false), ((2, 2), 3000, false)] {
            let mut p = Project::new(ProjectSettings { width, height, ..Default::default() });
            p.add_video_track("V");
            let rate = p.settings.frame_rate;
            for (k, color) in [[1.0, 0.0, 0.0, 1.0], [0.0, 0.0, 1.0, 1.0f32]].into_iter().enumerate() {
                let solid = PluginRef::new("rveg.gen.solid", values([("color", color.into())]));
                let (media, id) = (p.add_media("Solid", MediaSource::VideoGenerator { generator: solid, width, height }), p.new_id());
                p.video_tracks[0].add(VideoEvent::new(id, media, rate.time_of_frame(k as i64 * still), rate.time_of_frame(still)));
            }
            let (rt, total, out) = (Runtime::for_project(&p), 2 * still, dir.join("small.mp4"));
            let opts = EncodeOptions { fast: true, ..Default::default() };
            let reel = Reel { out: &out, size: (width, height), rate, opts, total, along: Along::default(), may_stand, shared: false };
            let made = film_of(&reel, &|i| plan_frame(&p, &rt, i, Quality::FULL), &|_| {}, &|| false, &render_coded);
            assert!(matches!(made, Ok(Some(_))), "{width} x {height}: {made:?}");
            assert_eq!(rveg_media::probe(&out).unwrap().video.unwrap().frame_count(), total);
        }
    }

    #[test]
    fn a_project_comes_out_as_a_gif_or_as_its_sound() {
        if rveg_media::tools().is_none() {
            return eprintln!("FFmpeg missing: test skipped");
        }
        let dir = std::env::temp_dir().join(format!("rustyveg-gif-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let _gone = Gone(dir.clone());
        let (p, rt) = busy(&dir);
        let out = dir.join("loop.gif");
        let gif = Order { what: What::Gif, lines: Lines::Exactly(180), rate: Some(FrameRate::FPS_25), ..Default::default() };
        let second = Some((Time::from_seconds(1.0), Time::from_seconds(2.0)));
        let whole = export(&p, &rt, &out, &gif, second, &Progress::default()).unwrap();
        assert_eq!((whole.size, whole.frames, whole.rate), ((320, 180), 25, FrameRate::FPS_25));
        let read = |path: &Path| rveg_media::probe(path).unwrap().video.unwrap();
        let film = read(&out);
        assert_eq!((film.width, film.height, film.frame_count()), (320, 180, 25));
        assert!(std::fs::read(&out).unwrap().windows(11).any(|w| w == b"NETSCAPE2.0"), "it does not loop");
        // Under a size: smaller, but whole.
        let less = export(&p, &rt, &out, &Order { limit: Some(whole.bytes / 2), ..gif }, second, &Progress::default()).unwrap();
        assert!(less.bytes <= whole.bytes / 2 && less.size.1 < 180 && read(&out).frame_count() == 25, "{less:?}");
        // Upright.
        let tall = Order { shape: Shape::Tall, framing: Framing::Blur, ..gif };
        assert_eq!(export(&p, &rt, &out, &tall, second, &Progress::default()).unwrap().size, (180, 320));

        for codec in SoundCodec::ALL {
            let out = dir.join("sound").with_extension(codec.extension());
            let progress = Progress::default();
            let report = export(&p, &rt, &out, &Order { what: What::Sound(codec), ..Default::default() }, None, &progress).unwrap();
            assert_eq!((report.frames, progress.fraction()), (0, 1.0));
            let mut q = Project::new(ProjectSettings::default());
            let sound = q.add_media("S", MediaSource::File { path: out });
            let rt = Runtime::for_project(&q);
            assert!((rt.duration(sound).unwrap().seconds() - 4.0).abs() < 0.08, "{codec:?}: {:?}", rt.duration(sound));
            let (audio, mut buf) = (rt.audio(sound).unwrap(), rveg_audio::AudioBuffer::new(2, 4800));
            audio.read(24_000, &mut buf);
            assert!(buf.rms() < 0.001, "{codec:?}: no silence");
            audio.read(96_000, &mut buf);
            assert!(buf.rms() > 0.01, "{codec:?}: no beep");
        }
        // Brought to a loudness: that of what is exported, whatever was found for the whole.
        let mut p = p;
        p.loudness = Some(crate::loud::Loudness { target: -18.0, ceiling: -2.0, on: true, found: Some(crate::loud::Found { print: 0, target: -18.0, ceiling: -2.0, gain_db: 25.0 }) });
        for (what, name) in [(What::Sound(SoundCodec::Wav), "loud.wav"), (What::Video(rveg_media::VideoCodec::H264), "loud.mp4")] {
            let out = dir.join(name);
            let report = export(&p, &rt, &out, &Order { what, ..Default::default() }, Some((Time::from_seconds(1.5), Time::from_seconds(4.0))), &Progress::default()).unwrap();
            assert!((report.loud.unwrap().after.loudness + 18.0).abs() < 0.1);
            let mut q = Project::new(ProjectSettings::default());
            let sound = q.add_media("S", MediaSource::File { path: out });
            let audio = Runtime::for_project(&q).audio(sound).unwrap();
            let mut whole = rveg_audio::AudioBuffer::new(2, 120_000);
            audio.read(0, &mut whole);
            let mut meter = Meter::new(48_000, 2);
            meter.push(&whole);
            let r = meter.finish().reading();
            assert!((r.loudness + 18.0).abs() < 0.3 && r.peak < -1.5, "{name}: {r:?}");
        }
        assert_eq!(export(&p, &rt, &dir.join("loud.gif"), &gif, second, &Progress::default()).unwrap().loud, None);
    }

    /// Two sounds under a picture that is transparent on its right half, half a second long.
    fn overlay() -> (Project, Runtime) {
        let mut p = Project::new(ProjectSettings { width: 256, height: 144, ..Default::default() });
        p.add_video_track("V");
        let solid = PluginRef::new("rveg.gen.solid", values([("color", [0.2, 0.8, 0.4, 0.6].into())]));
        let m = p.add_media("Solid", MediaSource::VideoGenerator { generator: solid, width: 128, height: 144 });
        let id = p.new_id();
        let mut e = VideoEvent::new(id, m, Time::ZERO, Time::from_seconds(0.5));
        e.pan_crop = Some(rveg_video::PanCrop::new(rveg_core::Envelope::constant(rveg_video::CropRect::full(256, 144).centered_at(128.0, 72.0))));
        p.video_tracks[0].add(e);
        for (i, (name, freq)) in [("Voices", 300.0), ("Game", 900.0)].into_iter().enumerate() {
            let tone = p.add_media(name, MediaSource::AudioGenerator { generator: PluginRef::new("rveg.gen.tone", values([("freq", freq.into()), ("level", (-12.0).into())])) });
            p.add_audio_track(name);
            let id = p.new_id();
            p.audio_tracks[i].add(AudioEvent::new(id, tone, Time::ZERO, Time::from_seconds(0.5)));
        }
        let rt = Runtime::for_project(&p);
        (p, rt)
    }

    fn place(name: &str) -> Option<(PathBuf, Gone)> {
        if rveg_media::tools().is_none() {
            eprintln!("FFmpeg missing: test skipped");
            return None;
        }
        let dir = std::env::temp_dir().join(format!("rustyveg-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        Some((dir.clone(), Gone(dir)))
    }

    #[test]
    fn a_transparent_movie_comes_back_transparent_with_its_sounds() {
        let Some((dir, _gone)) = place("clear") else { return };
        let (p, rt) = overlay();
        std::thread::scope(|s| {
            for (codec, clear) in [(VideoCodec::ProRes, true), (VideoCodec::WebM, true), (VideoCodec::WebM, false), (VideoCodec::DnxHr, true)] {
                let (dir, p, rt) = (&dir, &p, &rt);
                s.spawn(move || {
                    let what = format!("{codec:?} {clear}");
                    let out = dir.join(format!("{clear}-{codec:?}.{}", codec.extension()));
                    let order = Order { what: What::Video(codec), clear, parts: Parts::Tracks, lines: Lines::Exactly(144), ..Default::default() };
                    let report = export(p, rt, &out, &order, None, &Progress::default()).unwrap_or_else(|e| panic!("{what}: {e}"));
                    assert_eq!((report.path.as_path(), report.frames, report.others.len()), (out.as_path(), 15, 0), "{what}");
                    let back = rveg_media::open(&out, 48_000, 2, p.settings.frame_rate).unwrap();
                    let video = back.video.unwrap();
                    let kept = clear && codec != VideoCodec::DnxHr;
                    assert_eq!(rveg_media::probe(&out).unwrap().video.unwrap().has_alpha(), kept, "{what}");
                    let (f, want) = (video.frame(7), run(order.plan(&order.project(p), rt, 7)));
                    for (x, y) in [(90, 72), (100, 20), (10, 72), (250, 100)] {
                        let (a, b) = (f.get(x, y), want.get(x, y));
                        let near = |a: f32, b: f32| (a - b).abs() < 0.02;
                        assert!(near(a.a, if kept { b.a } else { 1.0 }) && near(a.r, b.r) && near(a.g, b.g) && near(a.b, b.b), "{what} at {x}, {y}: {a:?} instead of {b:?}");
                    }
                    assert_eq!(f.get(250, 100).a, if kept { 0.0 } else { 1.0 }, "{what}");
                    // The mix, which players take, then each track.
                    let info = rveg_media::probe(&out).unwrap();
                    assert_eq!(info.audio.iter().map(|a| (a.name.as_str(), a.default)).collect::<Vec<_>>(), [("Mix", true), ("Voices", false), ("Game", false)], "{what}");
                    let level = |n: usize| {
                        let mut b = rveg_audio::AudioBuffer::new(back.sounds[n].audio.channels(), 9600);
                        back.sounds[n].audio.read(4800, &mut b);
                        b.channel(0).iter().fold(0.0f32, |m, x| m.max(x.abs()))
                    };
                    assert!((level(1) - 0.25).abs() < 0.03 && (level(2) - 0.25).abs() < 0.03 && (level(0) - 0.385).abs() < 0.03, "{what}: {} {} {}", level(0), level(1), level(2));
                });
            }
        });
        assert_eq!(names(&dir).len(), 4, "{:?}", names(&dir));
    }

    #[test]
    fn numbered_pictures_go_in_a_folder_of_their_own() {
        let Some((dir, _gone)) = place("numbered") else { return };
        let (p, rt) = overlay();
        // A folder of that name is there already, and something is in it.
        std::fs::create_dir(dir.join("50% off")).unwrap();
        std::fs::write(dir.join("50% off").join("dear.txt"), "dear").unwrap();
        for (grade, clear, folder, format) in [(Grade::High, true, "50% off (2)", "rgba"), (Grade::Full, false, "50% off (3)", "rgb48be")] {
            let order = Order { what: What::Video(VideoCodec::Pictures), grade, clear, parts: Parts::Tracks, ..Default::default() };
            let report = export(&p, &rt, &dir.join("50% off.png"), &order, None, &Progress::default()).unwrap();
            assert_eq!((report.path.clone(), report.frames), (dir.join(folder), 15));
            let files = names(&report.path);
            assert_eq!((files.len(), files[0].as_str(), files[14].as_str()), (15, "50% off_0001.png", "50% off_0015.png"));
            assert!(report.bytes > 15 * 100);
            let first = report.path.join(&files[0]);
            assert_eq!(rveg_media::probe(&first).unwrap().video.unwrap().pix_fmt, format);
            let still = rveg_media::open(&first, 48_000, 2, p.settings.frame_rate).unwrap().video.unwrap().frame(0);
            let want = run(order.plan(&p, &rt, 0));
            for (x, y) in [(128, 72), (250, 100)] {
                let (a, b) = (still.get(x, y), want.get(x, y));
                assert!([a.r - b.r, a.g - b.g, a.b - b.b, a.a - b.a].iter().all(|d| d.abs() < 0.004), "{folder} at {x}, {y}: {a:?} instead of {b:?}");
            }
        }
        assert_eq!(names(&dir), ["50% off", "50% off (2)", "50% off (3)"]);
        assert_eq!(names(&dir.join("50% off")), ["dear.txt"]);
        // Given up, nothing of it stays.
        let progress = Progress::default();
        let render: &Render = &|plan, coding| {
            progress.cancel.store(true, Ordering::Relaxed);
            render_coded(plan, coding)
        };
        let order = Order { what: What::Video(VideoCodec::Pictures), ..Default::default() };
        assert_eq!(export_with(&p, &rt, &dir.join("gone.png"), &order, None, &progress, render), Err(tr(CANCELLED).to_owned()));
        assert_eq!(names(&dir).len(), 3);
    }

    /// What ffprobe says of `file`, in lines.
    fn told(file: &Path, what: &[&str]) -> Vec<String> {
        let said = rveg_media::command(&rveg_media::tools().unwrap().ffprobe).args(["-v", "error", "-of", "csv=p=0"]).args(what).arg(file).output().unwrap().stdout;
        String::from_utf8_lossy(&said).lines().map(|l| l.trim().to_owned()).collect()
    }

    #[test]
    fn chapters_and_subtitles_go_in_the_file_or_beside_it() {
        let Some((dir, _gone)) = place("words") else { return };
        let (mut p, _) = overlay();
        let end = p.duration();
        let s = Time::from_seconds;
        let cue = |a: f64, b: f64, text: &str| crate::subtitles::Cue { start: s(a), end: s(b), text: text.into() };
        for (name, language, words) in [("Subtitles", "fr", "Déjà <vu> & 🎬"), ("Other", "", "Seen\nbefore")] {
            let i = crate::subtitles::place(&mut p, &[cue(0.1, 0.3, words), cue(0.3, 2.0, "End")], FrameRate::FPS_30, "Title", name, |_, text| {
                let mut title = PluginRef::new(crate::subtitles::TITLE, Default::default());
                title.params.insert("text".into(), rveg_core::ParamValue::Text(text.into()));
                vec![title]
            });
            p.video_tracks[i].subtitles = Some(crate::SubtitleTrack { on: true, language: language.into() });
        }
        p.add_marker(crate::Marker::new(s(0.2), "Déjà = 1; 2"));
        let rt = Runtime::for_project(&p);
        let order = Order { chapters: chapters::Chapters::Named, captions: Captions::File, ..Default::default() };
        let streams = ["-select_streams", "s", "-show_entries", "stream=codec_name:stream_tags=language:stream_disposition=default"];
        let marks = ["-show_chapters", "-show_entries", "chapter=start_time:chapter_tags=title"];
        let film = |name: &str, order: Order, range| {
            let out = dir.join(name);
            export(&p, &rt, &out, &order, range, &Progress::default()).map(|r| (out, r)).unwrap()
        };
        for (name, codec, kind) in [("a.mp4", VideoCodec::H264, "mov_text"), ("a.mov", VideoCodec::ProRes, "mov_text"), ("a.webm", VideoCodec::WebM, "webvtt")] {
            let (out, report) = film(name, Order { what: What::Video(codec), ..order }, None);
            let found = told(&out, &streams);
            assert!(found.len() == 2 && found.iter().all(|l| l.starts_with(kind)), "{name}: {found:?}");
            assert!(found[0].contains("1") != found[1].contains("1") && found.iter().filter(|l| l.contains("fra")).count() == 1, "{name}: {found:?}");
            let found = told(&out, &marks);
            assert!(found.len() == 2 && found[0].starts_with("0.000000") && found[1].starts_with("0.200000") && found[1].contains("Déjà = 1; 2"), "{name}: {found:?}");
            // The last subtitle, out of the picture, still makes the movie last as long.
            assert_eq!((report.frames, report.others.len()), (p.frame_count(), 0));
            let text = rveg_media::command(&rveg_media::tools().unwrap().ffmpeg).args(["-v", "error", "-i"]).arg(&out).args(["-map", "0:s:1", "-f", "srt", "-"]).output().unwrap().stdout;
            let cues = crate::subtitles::parse(&String::from_utf8_lossy(&text));
            assert_eq!(cues.len(), 2, "{name}");
            assert!(cues[0].text.contains("🎬") && cues[0].text.contains('&') && (cues[0].start - s(0.1)).0.abs() < Time::from_millis(2).0, "{name}: {cues:?}");
        }
        assert!(p.duration() > end);
        // They are not in the picture any more.
        let own = order.project(&p);
        assert!(own.video_tracks.iter().take(2).all(|t| t.events.is_empty()) && Order::default().project(&p) == p);

        // Under a size, they come along; a sound has the chapters alone.
        let (out, _) = film("small.mp4", Order { limit: Some(300_000), ..order }, Some((Time::ZERO, end)));
        assert_eq!((told(&out, &streams).len(), told(&out, &marks).len()), (2, 2));
        for codec in SoundCodec::ALL {
            let (out, _) = film(&format!("s.{}", codec.extension()), Order { what: What::Sound(codec), ..order }, None);
            assert_eq!(told(&out, &marks).len(), if codec.has_chapters() { 2 } else { 0 }, "{codec:?}");
        }

        // Beside it: those written with the last one are replaced, those of someone stay.
        std::fs::write(dir.join("b.fr.srt"), "mine").unwrap();
        let beside = Order { captions: Captions::Beside, ..order };
        let (out, report) = film("b.mp4", beside, Some((s(0.2), s(0.4))));
        assert_eq!(report.others, [dir.join("b.Other.srt"), dir.join("b.fr (2).srt")]);
        assert!(told(&out, &streams).is_empty() && std::fs::read_to_string(dir.join("b.fr.srt")).unwrap() == "mine");
        let cues = crate::subtitles::parse(&std::fs::read_to_string(&report.others[1]).unwrap());
        assert_eq!(cues.iter().map(|c| (c.start, c.end)).collect::<Vec<_>>(), [(s(0.0), s(0.1)), (s(0.1), s(0.2))]);
        assert_eq!(film("b.mp4", beside, None).1.others[0], dir.join("b.Other.srt"));
        assert!(!names(&dir).iter().any(|n| n.contains("partial")));
    }

    #[test]
    fn the_parts_of_a_sound_are_files_beside_it_as_loud_as_in_the_mix() {
        let Some((dir, _gone)) = place("parts") else { return };
        let (mut p, _) = overlay();
        p.audio_tracks[1].name = "Game: 2".into();
        p.loudness = Some(crate::loud::Loudness { target: -20.0, ..Default::default() });
        let rt = Runtime::for_project(&p);
        let order = Order { what: What::Sound(SoundCodec::Wav), parts: Parts::Tracks, ..Default::default() };
        let report = export(&p, &rt, &dir.join("trip.wav"), &order, None, &Progress::default()).unwrap();
        assert_eq!(names(&dir), ["trip - Game_ 2.wav", "trip - Voices.wav", "trip.wav"]);
        assert_eq!(report.others, [dir.join("trip - Voices.wav"), dir.join("trip - Game_ 2.wav")]);
        let gain = f64::from(rveg_audio::db_to_gain(report.loud.unwrap().gain_db));
        let sound = |name: &str| rveg_media::open(&dir.join(name), 48_000, 2, p.settings.frame_rate).unwrap().sounds[0].audio.clone();
        let mut all = ["trip.wav", "trip - Voices.wav", "trip - Game_ 2.wav"].map(|name| {
            let mut b = rveg_audio::AudioBuffer::new(2, 12_000);
            sound(name).read(6000, &mut b);
            b
        });
        let peak = |b: &rveg_audio::AudioBuffer| b.channel(0).iter().fold(0.0f32, |m, x| m.max(x.abs()));
        assert!((f64::from(peak(&all[1])) - 0.2512 * gain).abs() < 0.005, "{} with a gain of {gain}", peak(&all[1]));
        let (parts, whole) = { let [whole, a, b] = &mut all; a.add_from(b, 1.0); (a, whole) };
        let apart = parts.channel(0).iter().zip(whole.channel(0)).map(|(a, b)| (a - b).abs()).fold(0.0f32, f32::max);
        assert!(apart < 1e-3, "{apart} apart");
        // A part that would take the place of a file of the project.
        p.add_media("used", MediaSource::File { path: dir.join("trip - Voices.wav") });
        assert_eq!(export(&p, &rt, &dir.join("trip.wav"), &order, None, &Progress::default()), Err(tr(IS_A_SOURCE).to_owned()));
    }

    #[test]
    fn export_ranges_cover_whole_frames() {
        let mut p = Project::new(ProjectSettings::default());
        let red = p.add_media("R", MediaSource::VideoGenerator { generator: PluginRef::new("rveg.gen.solid", Default::default()), width: 16, height: 16 });
        p.add_video_track("V");
        let id = p.new_id();
        p.video_tracks[0].add(VideoEvent::new(id, red, Time::ZERO, Time::from_seconds(2.0)));
        let s = Time::from_seconds;
        assert_eq!(frame_range(&p, None), 0..60);
        assert_eq!(frame_range(&p, Some((s(0.5), s(1.5)))), 15..45);
        // Reversed bounds, mid-frame, or outside the project: we cover the whole frame.
        assert_eq!(frame_range(&p, Some((s(1.5), s(0.5)))), 15..45);
        assert_eq!(frame_range(&p, Some((s(0.51), s(0.52)))), 15..16);
        assert_eq!(frame_range(&p, Some((s(-1.0), s(0.1)))), 0..3);
        assert_eq!(frame_range(&p, Some((s(1.0), s(1.0)))), 30..31);
    }
}
