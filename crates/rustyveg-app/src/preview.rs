//! Video preview: background render threads, a frame cache and precomputation.
//!
//! The interface never renders itself: it asks for frame numbers (the cursor's, plus the
//! following ones during playback) and shows the most recent one available. A change to the
//! project opens a new "generation": outdated frames leave the cache, but stay displayed
//! until the new ones arrive (no flicker). During a drag, the project changes with every mouse
//! movement: the last finished frame, even from a barely outdated generation, is shown
//! immediately, so that the preview follows the gesture.
//!
//! HDR project: the editor screen is SDR, so highlights beyond white are softly
//! brought back ([`Hdr::to_sdr`]). Each rendered frame also keeps its "signal" —
//! the luminance of each component on the PQ scale —, read by the scopes and the
//! zebras: they measure the exported frame, not the softened preview.
//!
//! While the scopes are open, each frame also brings what they read on it, measured where it is
//! rendered ([`rveg_video::scope`]), on its floating-point pixels.
//!
//! Frames are computed on the GPU when it is available ([`crate::gpu`]),
//! otherwise on the CPU: the result is the same. Those of the GPU stay on it when the window can show
//! them from there ([`crate::direct`]); their pixels come back only if something reads them.
//!
//! Proxies: a frame whose originals would take a while to read (a jump in a heavy video) is first
//! rendered from their light copies, then, once the cursor rests, from the originals. Playback
//! uses the copies that have enough pixels for the quality; the frame it stops on is rendered
//! again from the originals.
//!
//! RAM preview (Shift+B, as in Vegas): all the frames of a range are computed in advance,
//! at the preview quality, and kept in memory; playback takes them as they are, without
//! stutter even when a frame takes longer than its duration to compute. They stay until they are
//! removed or another range is asked for: after a change to the project, those it does not touch
//! are still good ([`rveg_engine::frame_prints`]), the others are not shown any more and are
//! computed again once the editor is at rest. They never fill the memory: it is looked at while
//! they are computed and as long as they are kept, the range stops where too little would be left,
//! and gives its last frames back when another program needs them ([`crate::memory`]).

use std::collections::{BTreeMap, HashSet};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use rveg_core::{FrameRate, Time};
use rveg_engine::{Copies, GradeSlot, Project, Quality, Runtime, frame_prints};
use rveg_video::color::Hdr;
use rveg_video::scope::{Measure, Plan};
use rveg_video::secondary::MaskView;
use rveg_video::{Frame, Rgba};
use eframe::egui;

use crate::memory::{self, Budget, Memory};

/// The frame of the card that was played the longest ago, going from `first` toward `last`.
fn played_on_card(cache: &BTreeMap<i64, (Picture, bool)>, first: i64, last: i64) -> Option<i64> {
    let on_card = |(_, (p, _)): &(&i64, &(Picture, bool))| matches!(p.at, At::OnCard(_));
    if last < first { cache.range(first + 1..).rev().find(on_card) } else { cache.range(..first).find(on_card) }.map(|(k, _)| *k)
}

struct Snapshot {
    project: Arc<Project>,
    rt: Arc<Runtime>,
    quality: Quality,
    /// Size of the frames.
    pixels: usize,
    generation: u64,
}

impl Snapshot {
    /// Tells a RAM preview what its frames must now be; `own`: this is the project itself.
    fn tell(&self, ram: &mut Ram, own: bool) {
        let q = self.quality;
        let own = own && ram.view == (q.compare, q.mask_view);
        if own || ram.kept.is_empty() {
            ram.make_room(self.pixels * if self.project.settings.hdr.is_some() { 8 } else { 4 });
        }
        let prints = frame_prints(&self.project, &self.rt, q, ram.first, ram.step, ram.kept.len());
        ram.look(prints, own);
    }
}

/// What the originals must be for a frame to be worth rendering.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
enum From {
    /// The originals, whatever it takes.
    Originals,
    /// The originals if they are at hand, otherwise any copy: the cursor on the move.
    AtHand,
    /// The copies with enough pixels: playback.
    Copies,
    /// Any copy: playback backward, fast, or that does not follow.
    AnyCopy,
}

/// How long the cursor rests on a frame shown from copies before its originals are read: a jump
/// in them keeps a decoder busy, moving the cursor would pile them up.
const REST: Duration = Duration::from_millis(180);

/// What the frames asked of the preview are for.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Use {
    /// The frame at the cursor.
    Still,
    /// Those that follow it, in playback; `any_copy`: backward or fast, even the copies that have
    /// fewer pixels than the quality asks for; `each`: time a frame stays on screen (ms).
    Playing { any_copy: bool, each: f32 },
}

/// Which of the `frames` to come playback asks for, when the one on screen is not ready: those
/// that would be finished too late (a render takes `render` ms, a frame lasts `each`) are given up,
/// otherwise every one arrives late. `ready`: already there.
fn in_reach(frames: &[i64], render: f32, each: f32, ready: impl Fn(i64) -> bool) -> &[i64] {
    match frames.first() {
        Some(f) if !ready(*f) => &frames[((render / each.max(0.1)).ceil() as usize).min(frames.len() / 2)..],
        _ => frames,
    }
}

/// Whether playback follows. Once it has been late for [`Lateness::PATIENCE`], any copy will do until it
/// stops: a picture a little less sharp is worth more than one that does not move.
#[derive(Default)]
struct Lateness {
    last: Option<i64>,
    /// Time of the frames that were not ready, less half of that of those that were (ms).
    owed: f32,
    any_copy: bool,
}

impl Lateness {
    const PATIENCE: f32 = 400.0;

    /// Playback asks for `frame`, which stays `each` ms on screen.
    fn note(&mut self, frame: i64, each: f32, ready: bool) {
        if self.last != Some(frame) {
            self.last = Some(frame);
            self.owed = (self.owed + if ready { -each / 2.0 } else { each }).max(0.0);
            self.any_copy |= self.owed > Self::PATIENCE;
        }
    }
}

#[derive(Default)]
struct Jobs {
    snapshot: Option<Arc<Snapshot>>,
    wanted: Vec<(i64, From)>,
    in_flight: HashSet<(i64, From)>,
    /// Frames the RAM preview waits for that are already on the card: only to be read back.
    there: Vec<(i64, Picture)>,
    /// First and last frame of the RAM preview: those that are rendered will stay in the memory.
    kept: Option<(i64, i64)>,
    /// The scopes to measure on the frames ([`rveg_video::scope`]).
    scopes: u8,
    /// Frames being rendered, outdated ones too.
    rendering: usize,
    quit: bool,
}

/// Memory of the frames kept ready around the cursor, and of those being rendered at the same time:
/// a part of the computer's (bytes).
fn rooms() -> (usize, usize) {
    let total = memory::total().unwrap_or(8 << 30);
    ((total / 16).clamp(512 << 20, 2 << 30), (total / 8).clamp(1 << 30, 4 << 30))
}

/// Frames of `pixels` pixels kept ready at most.
fn most_ready(room: usize, pixels: usize, hdr: bool) -> usize {
    (room / (pixels * if hdr { 8 } else { 4 }).max(1)).max(4)
}

/// Frames of `pixels` pixels rendered at the same time at most: on the CPU, each one works on
/// several pictures of floating-point pixels; on the GPU, only the result comes back.
fn most_rendering(room: usize, pixels: usize, on_gpu: bool) -> usize {
    (room / (pixels * if on_gpu { 16 } else { 48 }).max(1)).max(1)
}

/// The frames to give up when only `most` are kept around `first`, playing toward `last`: those
/// already played, then the furthest.
fn too_many(ready: impl Iterator<Item = i64>, first: i64, last: i64, most: usize) -> Vec<i64> {
    let mut ready: Vec<i64> = ready.collect();
    let extra = ready.len().saturating_sub(most);
    ready.sort_by_key(|k| {
        let played = if last < first { *k > first } else { *k < first };
        (!played, -(k - first).abs())
    });
    ready.truncate(extra);
    ready
}

struct Shared {
    jobs: Mutex<Jobs>,
    cv: Condvar,
}

use crate::direct::{Screen, Shown};
use crate::gpu::{self, At, Picture};

struct Done {
    generation: u64,
    frame: i64,
    image: Picture,
    /// Made from the originals alone.
    exact: bool,
    /// Duration of its render (ms), and whether the GPU did it; `None`: it was there.
    made: Option<(f32, bool)>,
}

/// 8-bit RGB pixels to show on the editor's (SDR) screen: in HDR, highlights softened.
pub fn display_rgb(frame: &Frame, hdr: Option<&Hdr>) -> Vec<u8> {
    let Some(h) = hdr else { return frame.to_rgb8(Rgba::BLACK) };
    let q = |v: f32| (v.clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
    let mut out = Vec::with_capacity(frame.pixels().len() * 3);
    for p in frame.pixels() {
        // Composited over black: premultiplied colors as they are.
        let c = h.to_sdr([p.r, p.g, p.b]);
        out.extend_from_slice(&[q(c[0]), q(c[1]), q(c[2])]);
    }
    out
}

/// Displayable (8-bit) image of a rendered frame.
pub fn display_image(frame: &Frame, hdr: Option<&Hdr>) -> egui::ColorImage {
    egui::ColorImage::from_rgb([frame.width() as usize, frame.height() as usize], &display_rgb(frame, hdr))
}

/// Signal of an HDR frame for the scopes: the luminance of each component (cd/m²)
/// on the PQ scale (0..255 = 0..10,000 cd/m²), clipped at the peak as in the export.
pub fn signal_image(frame: &Frame, h: &Hdr) -> egui::ColorImage {
    const N: usize = 2048;
    let top = h.peak_value();
    let lut: Vec<u8> = (0..N).map(|i| (Hdr::pq_signal(Hdr::nits(i as f32 / (N - 1) as f32 * top)) * 255.0 + 0.5) as u8).collect();
    let code = |v: f32| lut[((v / top).clamp(0.0, 1.0) * (N - 1) as f32 + 0.5) as usize];
    let pixels = frame.pixels().iter().map(|p| egui::Color32::from_rgb(code(p.r), code(p.g), code(p.b))).collect();
    egui::ColorImage::new([frame.width() as usize, frame.height() as usize], pixels)
}

/// Nothing moved for this long: the frames of the RAM preview that a change has made outdated are
/// computed again.
const RAM_REST: Duration = Duration::from_millis(1000);

/// Frames of a RAM preview at most, however small they are.
const MOST_RAM: usize = 200_000;

/// Frames given back: how long before giving others, for the memory they took to count as free.
const GIVING: Duration = Duration::from_millis(300);

/// Why a RAM preview holds less than what it was asked for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Cut {
    /// Stopped before the end (Shift+B during the computation).
    Stopped,
    /// It has all the memory it may take.
    Most,
    /// The rest of the memory is for the other programs.
    Free,
}

/// Frames of a RAM preview: `asked` of them from `first` on a grid of `step` frames (one
/// in 9 at 1000 fps: the screen shows no more), as during playback.
struct Ram {
    first: i64,
    step: i64,
    asked: usize,
    rate: FrameRate,
    /// Memory a frame takes.
    size: usize,
    /// The frames kept and their prints, in order: fewer than asked for if the memory is short.
    kept: Vec<Option<(Picture, u64)>>,
    /// Prints of the frames of the project.
    own: Vec<u64>,
    /// Those of what the preview shows: the same, or an effect tried on a clip.
    shown: Vec<u64>,
    /// The comparison and the mask it was asked with; under others, it waits.
    view: (Option<f32>, Option<(GradeSlot, MaskView)>),
    /// The preview shows the project, in that view: the frames computed are those to keep.
    at_home: bool,
    bytes: usize,
    budget: Budget,
    /// Just asked for: computed at once. Later changes wait for a rest.
    building: bool,
    /// Shortened for good: it does not grow back until it is asked for again.
    cut: Option<Cut>,
    /// When it last gave frames back.
    gave: Option<Instant>,
    /// Since when nothing has changed.
    rest: Instant,
}

/// State of the RAM preview.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RamStatus {
    pub first: i64,
    /// Last frame of the range.
    pub last: i64,
    /// Frames ready, out of how many.
    pub ready: usize,
    pub total: usize,
    pub bytes: usize,
    /// First computation in progress.
    pub building: bool,
    /// Range shortened, and why.
    pub cut: Option<Cut>,
}

/// The RAM preview as the timeline shows it.
#[derive(Clone, Debug, PartialEq)]
pub struct RamBand {
    pub status: RamStatus,
    /// Its stretches, one after the other; `true`: in memory, `false`: to compute.
    pub spans: Vec<(Time, Time, bool)>,
}

/// Memory of a ready frame (displayed pixels, and HDR signal if there is one).
fn picture_bytes(p: &Picture) -> usize {
    let size = |i: &Arc<egui::ColorImage>| i.pixels().len() * 4;
    p.here().map_or(0, |(image, signal)| size(image) + signal.as_ref().map_or(0, size))
}

impl Ram {
    fn new(first: i64, last: i64, step: i64, rate: FrameRate, budget: Budget) -> Ram {
        let step = step.max(1);
        let first = first.div_euclid(step) * step;
        let asked = ((last.max(first) - first) / step + 1) as usize;
        Ram { first, step, asked, rate, size: 1, kept: Vec::new(), own: Vec::new(), shown: Vec::new(), view: (None, None), at_home: false, bytes: 0, budget, building: true, cut: None, gave: None, rest: Instant::now() }
    }

    /// As many frames as the memory holds, if each of them takes `size` bytes.
    fn make_room(&mut self, size: usize) {
        // What keeps a frame takes some memory too: very small ones count for more.
        self.size = size + 128;
        let most = (self.budget.now / self.size).clamp(1, MOST_RAM);
        self.resize(self.asked.min(most));
    }

    fn resize(&mut self, len: usize) {
        let gone = self.kept.iter().skip(len).flatten().map(|(p, _)| picture_bytes(p)).sum::<usize>();
        self.bytes -= gone;
        self.kept.resize_with(len, || None);
        // Not known yet: no frame is right.
        self.own.resize(len, 0);
        self.shown.resize(len, 0);
    }

    /// The preview shows something else. `own`: it is the project, which has changed.
    fn look(&mut self, prints: Vec<u64>, own: bool) {
        self.at_home = own;
        if own {
            self.own.clone_from(&prints);
            self.rest = Instant::now();
        }
        self.shown = prints;
    }

    /// Place of a frame on the grid.
    fn place(&self, frame: i64) -> Option<usize> {
        let from = usize::try_from(frame - self.first).ok()?;
        Some(from / self.step as usize).filter(|k| *k < self.kept.len())
    }

    fn frame(&self, k: usize) -> i64 {
        self.first + k as i64 * self.step
    }

    /// The frame kept at place `k` is that of the project.
    fn right(&self, k: usize) -> bool {
        self.kept[k].as_ref().is_some_and(|(_, print)| *print == self.own[k])
    }

    /// The frames to compute, in order.
    fn missing(&self) -> impl Iterator<Item = i64> + '_ {
        (0..self.kept.len()).filter(|k| !self.right(*k)).map(|k| self.frame(k))
    }

    /// Keeps a frame that has just been computed as the preview shows it, if its pixels are here.
    fn add(&mut self, frame: i64, image: &Picture) {
        let Some(pixels) = image.here() else { return };
        let Some(k) = self.place(frame).filter(|k| self.frame(*k) == frame && self.shown[*k] == self.own[*k] && !self.right(*k)) else { return };
        let print = self.own[k];
        // Without what the scopes read: its memory is counted for the pictures alone.
        self.put(k, Picture { at: At::Here(pixels.clone()), measure: None }, print);
    }

    fn put(&mut self, k: usize, image: Picture, print: u64) {
        self.bytes += picture_bytes(&image);
        if let Some((old, _)) = self.kept[k].replace((image, print)) {
            self.bytes -= picture_bytes(&old);
        }
    }

    /// Takes the frames of another range that are right in this one.
    fn take_from(&mut self, other: Ram) {
        if other.rate != self.rate {
            return;
        }
        let first = other.first;
        for (k, (image, print)) in other.kept.into_iter().enumerate().filter_map(|(k, kept)| Some((k, kept?))) {
            let frame = first + k as i64 * other.step;
            if let Some(k) = self.place(frame).filter(|k| self.frame(*k) == frame && self.own[*k] == print) {
                self.put(k, image, print);
            }
        }
    }

    /// Stops where the frames ready follow one another from the start.
    fn stop(&mut self) {
        let ready = (0..self.kept.len()).take_while(|k| self.right(*k)).count();
        self.resize(ready);
        (self.asked, self.cut, self.building) = (ready, Some(Cut::Stopped), false);
    }

    /// Frames are still to be added, not only computed again: it will take more memory.
    fn grows(&self) -> bool {
        self.kept.iter().any(Option::is_none)
    }

    /// Stays within the memory that is free: gives its last frames back if another program needs
    /// some, stops growing where too little would be left. The bytes given back.
    fn heed(&mut self, memory: &Memory) -> usize {
        let whole = self.kept.iter().position(Option::is_none).unwrap_or(self.kept.len());
        if memory.owed() > 0 && self.gave.is_none_or(|t| t.elapsed() > GIVING) {
            let (before, mut len, mut given) = (self.bytes, whole, 0);
            while len > 0 && given < memory.owed() {
                len -= 1;
                given += self.kept[len].as_ref().map_or(0, |(p, _)| picture_bytes(p));
            }
            self.shorten(len);
            self.gave = Some(Instant::now());
            return before - self.bytes;
        }
        if whole < self.kept.len() && memory.room() < self.size {
            self.shorten(whole);
        }
        0
    }

    /// Leaves the rest of the memory to the other programs.
    fn shorten(&mut self, len: usize) {
        self.resize(len);
        (self.asked, self.cut) = (len, Some(Cut::Free));
    }

    fn ready(&self) -> usize {
        (0..self.kept.len()).filter(|k| self.right(*k)).count()
    }

    fn cut(&self) -> Option<Cut> {
        let why = if self.budget.now < self.budget.most { Cut::Free } else { Cut::Most };
        if self.kept.len() < self.asked { Some(why) } else { self.cut }
    }

    fn status(&self) -> RamStatus {
        let (ready, total) = (self.ready(), self.kept.len());
        RamStatus { first: self.first, last: self.frame(total) - 1, ready, total, bytes: self.bytes, building: self.building, cut: self.cut() }
    }

    fn band(&self) -> RamBand {
        let mut spans: Vec<(Time, Time, bool)> = Vec::new();
        for k in 0..self.kept.len() {
            let (from, to) = (self.rate.time_of_frame(self.frame(k)), self.rate.time_of_frame(self.frame(k + 1)));
            match spans.last_mut() {
                Some((_, end, right)) if *right == self.right(k) => *end = to,
                _ => spans.push((from, to, self.right(k))),
            }
        }
        RamBand { status: self.status(), spans }
    }

    /// Frame to show for `frame`: the one on the grid just before (or itself).
    fn get(&self, frame: i64) -> Option<(i64, &Picture)> {
        let k = self.place(frame)?;
        self.kept[k].as_ref().filter(|(_, print)| *print == self.shown[k]).map(|(p, _)| (self.frame(k), p))
    }
}

/// How well the preview follows, for the automated checks: the frames playback went through and
/// those that were ready in time; for each move of the cursor, how long its picture took, then the
/// one made from the originals (ms).
#[derive(Default, Debug)]
pub struct Pace {
    pub played: usize,
    pub in_time: usize,
    pub waits: Vec<(f32, Option<f32>)>,
    last: Option<(u64, i64)>,
    asked: Option<Instant>,
}

impl Pace {
    /// `ready`: the picture of `frame` is there, made from the originals or not.
    fn note(&mut self, generation: u64, frame: i64, still: bool, ready: Option<bool>) {
        if self.last != Some((generation, frame)) {
            self.last = Some((generation, frame));
            self.asked = still.then(Instant::now);
            if !still {
                self.played += 1;
                self.in_time += usize::from(ready.is_some());
            } else if self.waits.len() < 100 {
                self.waits.push((f32::NAN, None));
            }
        }
        let (Some(asked), Some(exact), Some(wait)) = (self.asked, ready, self.waits.last_mut()) else { return };
        let ms = asked.elapsed().as_secs_f32() * 1000.0;
        if wait.0.is_nan() {
            wait.0 = ms;
        }
        if exact {
            wait.1 = Some(ms);
            self.asked = None;
        }
    }
}

pub struct Preview {
    shared: Arc<Shared>,
    rx: Receiver<Done>,
    generation: u64,
    key: Option<(u64, Quality)>,
    /// The frames ready; `true`: made from the originals alone.
    cache: BTreeMap<i64, (Picture, bool)>,
    /// How many are kept at most: they weigh what the project and the quality make them.
    most: usize,
    /// Its part of the memory for them: one out of so many.
    part: usize,
    of_copies: bool,
    /// Frame at the cursor made from copies, and since when.
    resting: Option<(u64, i64, Instant)>,
    /// What the preview shows, and whether it is the project itself.
    content: Option<(Arc<Snapshot>, bool)>,
    /// RAM preview (Shift+B).
    ram: Option<Ram>,
    /// Looks at the memory while there is one.
    watch: Option<memory::Watch>,
    /// What tells the memory that is free.
    memory: fn() -> Option<Memory>,
    /// Memory it gave back, not told yet (bytes).
    given: usize,
    /// Frame at the cursor, and since when it rests there.
    still: (i64, Instant),
    /// Last finished frame of an outdated generation: (generation, frame, pixels).
    late: Option<(u64, i64, Picture)>,
    /// Generation from which any late frame is good to show, whatever its number: see
    /// [`Preview::chase`].
    chased: Option<u64>,
    gpu: gpu::Shared,
    screen: Screen,
    /// Generation, number, made from the originals.
    shown: Option<(u64, i64, bool)>,
    /// The displayed frame (scopes, zebras, eyedropper) and its number, which changes with it.
    shown_image: Option<Picture>,
    stamp: u64,
    /// The scopes that are open.
    scopes: u8,
    /// What they read on the displayed frame (its number), from its 8-bit pixels: until it is rendered
    /// again with them.
    rough: Option<(u64, Arc<Measure>)>,
    pub pace: Pace,
    lateness: Lateness,
    /// Duration of a render lately (ms).
    usual_ms: f32,
    /// Duration of the last render (ms), for display.
    pub last_ms: f32,
    /// Was the last render done on the GPU?
    pub last_gpu: bool,
    workers: Vec<std::thread::JoinHandle<()>>,
}

impl Preview {
    pub fn new(ctx: &egui::Context, gpu: gpu::Shared) -> Preview {
        let shared = Arc::new(Shared { jobs: Mutex::new(Jobs::default()), cv: Condvar::new() });
        let (tx, rx) = channel();
        let n = std::thread::available_parallelism().map_or(4, |n| n.get()).clamp(2, 8);
        let workers = (0..n)
            .map(|i| {
                let (shared, tx, ctx, gpu) = (shared.clone(), tx.clone(), ctx.clone(), gpu.clone());
                std::thread::Builder::new().name(format!("preview-{i}")).spawn(move || worker(&shared, &tx, &ctx, &gpu)).expect("render thread")
            })
            .collect();
        Preview { shared, rx, generation: 0, key: None, cache: BTreeMap::new(), most: usize::MAX, part: 1, of_copies: false, resting: None, content: None, ram: None, watch: None, memory: Memory::now, given: 0, still: (0, Instant::now()), late: None, chased: None, gpu, screen: Screen::default(), shown: None, shown_image: None, stamp: 0, scopes: 0, rough: None, pace: Pace::default(), lateness: Lateness::default(), usual_ms: 0.0, last_ms: 0.0, last_gpu: false, workers }
    }

    /// Another one, beside that of the project: it keeps `part` times fewer frames.
    pub fn beside(ctx: &egui::Context, gpu: gpu::Shared, part: usize) -> Preview {
        let mut preview = Preview::new(ctx, gpu);
        preview.part = part;
        preview
    }

    /// Pictures too small for the originals to show more than the copies: those stay, even at rest.
    pub fn of_copies(mut self) -> Preview {
        self.of_copies = true;
        self
    }

    /// Sets the content to render; `revision` changes with every change to the project. `own`: it is
    /// the project itself, not something tried on it for a moment.
    pub fn set_content(&mut self, revision: u64, quality: Quality, own: bool, project: impl FnOnce() -> (Arc<Project>, Arc<Runtime>)) {
        if self.key == Some((revision, quality)) {
            return;
        }
        self.key = Some((revision, quality));
        self.generation += 1;
        self.cache.clear();
        let (project, rt) = project();
        let s = &project.settings;
        let pixels = (s.width as f64 * s.height as f64 * (quality.scale as f64).powi(2)) as usize;
        self.most = most_ready(rooms().0 / self.part, pixels, s.hdr.is_some());
        // Frames of another rate are not at the same times.
        self.ram.take_if(|r| r.rate != s.frame_rate);
        let content = Arc::new(Snapshot { project, rt, quality, pixels, generation: self.generation });
        if let Some(ram) = &mut self.ram {
            content.tell(ram, own);
        }
        self.content = Some((content.clone(), own));
        let mut jobs = self.shared.jobs.lock().expect("render queue");
        jobs.snapshot = Some(content);
        jobs.in_flight.clear();
        jobs.there.clear();
        // The frame asked for before is not the one to show of this content: a render thread that
        // wakes up before the next request would make a picture of another moment.
        if self.chased.is_some() {
            jobs.wanted.clear();
        }
        self.shared.cv.notify_all();
    }

    /// During a gesture that changes the frame shown along with the content (the edge of a clip that is
    /// trimmed): every picture that arrives is shown, even when the mouse has moved on. Otherwise
    /// none would be before it stops. To say before [`Preview::set_content`].
    pub fn chase(&mut self, on: bool) {
        self.chased = if on { self.chased.or(Some(self.generation + 1)) } else { None };
    }

    /// Nothing more to show: lets go of the project, its files and the last picture.
    pub fn clear(&mut self) {
        if self.key.take().is_none() {
            return;
        }
        self.generation += 1;
        self.cache.clear();
        (self.content, self.late, self.chased) = (None, None, None);
        (self.screen, self.shown, self.shown_image) = (Screen::default(), None, None);
        let mut jobs = self.shared.jobs.lock().expect("render queue");
        jobs.snapshot = None;
        jobs.wanted.clear();
        jobs.there.clear();
        jobs.in_flight.clear();
    }

    /// What it renders, and of which revision.
    fn content(&self) -> Option<(u64, Quality, &Arc<Project>, &Arc<Runtime>)> {
        let ((revision, quality), (snap, _)) = (self.key?, self.content.as_ref()?);
        Some((revision, quality, &snap.project, &snap.rt))
    }

    /// Recomputes the frames (same content: those on screen stay until the new ones).
    pub fn invalidate(&mut self) {
        self.key = None;
    }

    /// RAM preview of frames `first..=last`, one every `step`, to compute at the current quality; those
    /// already ready are kept.
    pub fn build_ram(&mut self, first: i64, last: i64, step: i64, budget: Budget) {
        let Some((content, own)) = self.content.clone() else { return };
        let mut ram = Ram::new(first, last, step, content.project.settings.frame_rate, budget);
        ram.view = (content.quality.compare, content.quality.mask_view);
        content.tell(&mut ram, own);
        if let Some(before) = self.ram.take() {
            ram.take_from(before);
        }
        for (f, (image, _)) in self.cache.iter().filter(|(_, (_, exact))| *exact) {
            ram.add(*f, image);
        }
        self.ram = Some(ram);
    }

    /// Stops the RAM preview computation: the contiguous ready start remains.
    pub fn stop_ram(&mut self) {
        if let Some(ram) = &mut self.ram {
            ram.stop();
        }
    }

    /// The memory the RAM preview has just given back to the other programs (bytes).
    pub fn take_given(&mut self) -> Option<usize> {
        Some(std::mem::take(&mut self.given)).filter(|b| *b > 0)
    }

    /// Keeps the RAM preview within the free memory: how many frames may be added to it.
    fn heed_memory(&mut self, ctx: &egui::Context) -> usize {
        let Some(ram) = &mut self.ram else {
            self.watch = None;
            return 0;
        };
        self.watch.get_or_insert_with(|| {
            let ctx = ctx.clone();
            memory::Watch::new(move || ctx.request_repaint())
        });
        let Some(memory) = (self.memory)() else { return usize::MAX };
        self.given += ram.heed(&memory);
        let room = if ram.grows() { memory.room() / ram.size } else { usize::MAX };
        if ram.kept.is_empty() {
            self.ram = None;
        }
        room
    }

    /// Frees the RAM preview.
    pub fn clear_ram(&mut self) {
        self.ram = None;
    }

    pub fn ram_status(&self) -> Option<RamStatus> {
        self.ram.as_ref().map(Ram::status)
    }

    /// The RAM preview, for the timeline.
    pub fn ram_band(&self) -> Option<RamBand> {
        self.ram.as_ref().map(Ram::band)
    }

    /// The frames of the RAM preview to compute now, a few ahead for each render thread: at once
    /// when it has just been asked for; those that a change has made outdated, once nothing moves
    /// any more. `busy`: something else comes first.
    fn ram_wanted(&mut self, ctx: &egui::Context, busy: bool) -> Vec<i64> {
        let ahead = self.heed_memory(ctx).min(2 * self.workers.len());
        let Some(ram) = self.ram.as_mut().filter(|r| r.at_home) else { return Vec::new() };
        let missing: Vec<i64> = ram.missing().take(ahead).collect();
        if missing.is_empty() {
            ram.building = false;
        }
        if missing.is_empty() || ram.building {
            return missing;
        }
        if busy || crate::windows::any_down(ctx) {
            return Vec::new();
        }
        match RAM_REST.checked_sub(ram.rest.max(self.still.1).elapsed()) {
            Some(left) if !left.is_zero() => {
                ctx.request_repaint_after(left);
                Vec::new()
            }
            _ => missing,
        }
    }

    /// Collects finished frames and requests `frames` (in priority order).
    pub fn request(&mut self, ctx: &egui::Context, frames: &[i64], used: Use) {
        while let Ok(done) = self.rx.try_recv() {
            if let Some((millis, on_gpu)) = done.made {
                self.last_ms = millis;
                self.usual_ms += (millis - self.usual_ms) * if self.usual_ms == 0.0 { 1.0 } else { 0.2 };
                self.last_gpu = on_gpu;
            }
            if done.generation == self.generation {
                if let Some(ram) = self.ram.as_mut().filter(|_| done.exact) {
                    ram.add(done.frame, &done.image);
                }
                // A copy that arrives after the original does not replace it.
                if done.exact || !self.cache.get(&done.frame).is_some_and(|(_, exact)| *exact) {
                    self.cache.insert(done.frame, (done.image, done.exact));
                }
            } else if self.late.as_ref().is_none_or(|(g, _, _)| done.generation >= *g) {
                self.late = Some((done.generation, done.frame, done.image));
            }
        }
        // The card stopped answering: what it kept is made again on the processor.
        self.cache.retain(|_, (p, _)| !p.is_lost());
        if let Some(f) = frames.first() {
            let ready = if self.in_ram(*f) { Some(true) } else { self.cache.get(f).map(|(_, exact)| *exact) };
            self.pace.note(self.generation, *f, used == Use::Still, ready);
            match used {
                Use::Playing { each, .. } => self.lateness.note(*f, each, ready.is_some()),
                Use::Still => self.lateness = Lateness::default(),
            }
        }
        // We keep a little lead and lag around the requested frames (spaced out at high
        // frame rates: one in 9 at 1000 fps).
        if let (Some(&first), Some(&last)) = (frames.first(), frames.last()) {
            let span = last - first;
            let keep = (first - 30.max(span / 4))..=(first + 120.max(span + 1));
            self.cache.retain(|k, _| keep.contains(k));
            for k in too_many(self.cache.keys().copied(), first, last, self.most) {
                self.cache.remove(&k);
            }
            // Short of room on the card: what was played makes way for what comes.
            while let Use::Playing { .. } = used
                && self.gpu.get().is_some_and(|g| g.is_crowded())
                && let Some(k) = played_on_card(&self.cache, first, last)
            {
                self.cache.remove(&k);
            }
        }
        let ram = self.ram.as_ref();
        let in_ram = |f: &i64| ram.is_some_and(|r| r.get(*f).is_some());
        let from = match used {
            Use::Still if self.of_copies => From::Copies,
            Use::Still => From::AtHand,
            Use::Playing { any_copy, .. } if any_copy || self.lateness.any_copy => From::AnyCopy,
            Use::Playing { .. } => From::Copies,
        };
        let reached = match used {
            Use::Playing { each, .. } => in_reach(frames, self.usual_ms, each, |f| self.cache.contains_key(&f) || in_ram(&f)),
            Use::Still => frames,
        };
        let reached = &reached[..reached.len().min(self.most)];
        let mut wanted: Vec<(i64, From)> = reached.iter().filter(|f| !self.cache.contains_key(f) && !in_ram(f)).map(|f| (*f, from)).collect();
        // The frame at rest, shown from copies: its originals.
        let copied = frames.first().copied().filter(|f| used == Use::Still && !self.of_copies && !in_ram(f) && self.cache.get(f).is_some_and(|(_, exact)| !exact));
        match (copied, self.resting) {
            (Some(f), Some((g, rest, since))) if (g, rest) == (self.generation, f) => match REST.checked_sub(since.elapsed()) {
                Some(left) if !left.is_zero() => ctx.request_repaint_after(left),
                _ => wanted.push((f, From::Originals)),
            },
            (Some(f), _) => {
                self.resting = Some((self.generation, f, Instant::now()));
                ctx.request_repaint_after(REST);
            }
            (None, _) => self.resting = None,
        }
        // The scopes have just been opened: the frame at rest again, with what they read.
        if let (Use::Still, Some(f)) = (used, frames.first().copied()) {
            let made = self.cache.get(&f).map(|(p, exact)| (p.measure.as_ref().is_some_and(|m| m.has(self.scopes)), *exact));
            match made {
                _ if self.scopes == 0 || wanted.iter().any(|(w, _)| *w == f) => {}
                Some((false, exact)) => wanted.push((f, if exact { From::Originals } else { from })),
                None if in_ram(&f) => wanted.push((f, From::Originals)),
                _ => {}
            }
        }
        // RAM preview: after the requested frames, the rest of the range.
        if let (Use::Still, Some(f)) = (used, frames.first().filter(|f| **f != self.still.0)) {
            self.still = (*f, Instant::now());
        }
        let busy = used != Use::Still && !wanted.is_empty();
        let kept = self.ram_wanted(ctx, busy);
        // Already on the card: they only have to come back.
        let there = kept.iter().filter_map(|f| self.cache.get(f).filter(|(_, exact)| *exact).map(|(p, _)| (*f, p.clone()))).collect();
        wanted.extend(kept.into_iter().map(|f| (f, From::Originals)));
        let mut jobs = self.shared.jobs.lock().expect("render queue");
        jobs.there = there;
        jobs.kept = self.ram.as_ref().filter(|r| r.at_home).map(|r| (r.first, r.frame(r.kept.len()) - 1));
        if jobs.wanted != wanted {
            jobs.wanted = wanted;
            self.shared.cv.notify_all();
        }
    }

    /// Texture of frame `frame`, or failing that of the nearest one already rendered before it.
    pub fn texture(&mut self, ctx: &egui::Context, frame: i64) -> Option<&Shown> {
        // RAM preview: the frame that is already ready.
        if let Some((k, image)) = self.ram.as_ref().and_then(|r| r.get(frame)) {
            if self.shown != Some((self.generation, k, true)) {
                let image = image.clone();
                self.show_image(ctx, image, (self.generation, k, true));
            }
            return self.screen.shown();
        }
        let best = self.cache.range(..=frame).next_back().map(|(k, _)| *k).or_else(|| self.cache.keys().next().copied());
        // The exact frame of the current generation first; otherwise a frame from a just-outdated
        // generation near this position, if it is more recent than the one on screen (drag in progress).
        let any = |g: u64| self.chased.is_some_and(|from| g >= from);
        let late = self.late.as_ref().filter(|(g, f, _)| (*f == frame || any(*g)) && self.shown.is_none_or(|(sg, ..)| *g > sg)).map(|(g, f, _)| (*g, *f));
        let pick = match (best, late) {
            (Some(k), _) if k == frame => Some((self.generation, k)),
            (_, Some(l)) => Some(l),
            (Some(k), None) => Some((self.generation, k)),
            (None, None) => None,
        };
        if let Some((g, k)) = pick {
            let exact = g != self.generation || self.cache[&k].1;
            if self.shown != Some((g, k, exact)) {
                let image = if g == self.generation { self.cache[&k].0.clone() } else { self.late.as_ref().map(|(_, _, i)| i.clone()).expect("late frame") };
                self.show_image(ctx, image, (g, k, exact));
            }
        }
        self.screen.shown()
    }

    /// Puts `image` on screen; `key`: its generation and number, whether it is made from the
    /// originals.
    fn show_image(&mut self, ctx: &egui::Context, image: Picture, key: (u64, i64, bool)) {
        self.screen.show(ctx, &image);
        self.shown_image = Some(image);
        self.stamp += 1;
        self.shown = Some(key);
        // The scopes may have been drawn already: they read it at the next turn, even if nothing moves.
        if self.scopes != 0 {
            ctx.request_repaint();
        }
    }

    /// The texture of a frame, as [`Preview::texture`], with the number of its image.
    pub fn picture(&mut self, ctx: &egui::Context, frame: i64) -> Option<(Shown, u64)> {
        let texture = self.texture(ctx, frame)?.clone();
        Some((texture, self.stamp))
    }

    /// Displayed frame and its number (it changes with every new one).
    pub fn shown(&self) -> Option<(u64, &Picture)> {
        self.shown_image.as_ref().map(|i| (self.stamp, i))
    }

    /// The scopes that are open (bits of [`rveg_video::scope`]): measured on the frames to come.
    pub fn set_scopes(&mut self, scopes: u8) {
        if self.scopes != scopes {
            self.scopes = scopes;
            self.rough = None;
            self.shared.jobs.lock().expect("render queue").scopes = scopes;
        }
    }

    /// What the scopes read on the displayed frame, and its number; a frame made before they were open
    /// is read from its 8-bit pixels until it is rendered again, once at rest.
    pub fn measured(&mut self) -> Option<(u64, Arc<Measure>)> {
        let shown = self.shown_image.as_ref()?;
        // Rendered again since it is on screen: the same image, with what was missing.
        let again = self.shown.filter(|(g, ..)| *g == self.generation).and_then(|(_, f, _)| self.cache.get(&f)).and_then(|(p, _)| p.measure.as_ref());
        // One bit more: the two are not the same picture of it.
        if let Some(m) = [shown.measure.as_ref(), again].into_iter().flatten().find(|m| m.has(self.scopes)) {
            return Some((self.stamp << 1, m.clone()));
        }
        let hdr = self.content.as_ref().and_then(|(snap, _)| snap.project.settings.hdr);
        let rough = match &self.rough {
            Some((stamp, m)) if *stamp == self.stamp => m.clone(),
            _ => {
                // One pixel out of two each way of a large picture: this is done on the interface's thread.
                let (image, signal) = shown.pixels()?;
                let hdr = hdr.as_ref().filter(|_| signal.is_some());
                let [whole, h] = image.resolution();
                let step = if whole * h > 400_000 { 2 } else { 1 };
                let w = whole / step;
                let plan = Plan::new(w as u32, (h / step) as u32, hdr, self.scopes);
                let (seen, levels) = (image.pixels(), signal.as_ref().unwrap_or(image).pixels());
                let value = |p: &egui::Color32| [p.r(), p.g(), p.b()].map(|v| v as f32 / 255.0);
                let m = Arc::new(plan.measure(&plan.count(|i| { let i = i / w * step * whole + i % w * step; (value(&levels[i]), value(&seen[i])) })));
                self.rough = Some((self.stamp, m.clone()));
                m
            }
        };
        Some((self.stamp << 1 | 1, rough))
    }

    /// Is frame `frame` of the current generation ready, made from the originals?
    pub fn is_ready(&self, frame: i64) -> bool {
        self.cache.get(&frame).is_some_and(|(_, exact)| *exact) || self.ram.as_ref().is_some_and(|r| r.get(frame).is_some_and(|(k, _)| k == frame))
    }

    /// Is the picture on screen made from proxies?
    pub fn shows_copies(&self) -> bool {
        self.shown.is_some_and(|(_, _, exact)| !exact)
    }

    /// Is frame `frame` in the RAM preview (playback without computation)?
    pub fn in_ram(&self, frame: i64) -> bool {
        self.ram.as_ref().is_some_and(|r| r.get(frame).is_some())
    }
}

/// The frame at the cursor, rendered with more pixels while the preview is looked at from closer
/// than they allow ([`crate::close_view`]). The preview itself keeps its quality, and its RAM
/// preview; this one works once everything is at rest.
#[derive(Default)]
pub struct Finer {
    preview: Option<Preview>,
    /// The revision, the quality and the frame, and since when they are the same.
    at: Option<((u64, Quality, i64), Instant)>,
}

/// The quality `q`, with enough pixels for a frame `wide` times as wide on screen as in the project.
fn closer(q: Quality, wide: f32) -> Option<Quality> {
    let scale = if wide <= 0.51 { 0.5 } else { 1.0 };
    (scale > q.scale).then_some(Quality { scale, ..q })
}

impl Finer {
    /// Renders `frame` of what `of` shows, once it is at rest; `wide`: how wide it is on screen, in
    /// project widths, when it is looked at from closer.
    pub fn follow(&mut self, ctx: &egui::Context, gpu: &gpu::Shared, of: &Preview, frame: i64, wide: Option<f32>) {
        let wanted = wide.and_then(|w| of.content().and_then(|(revision, q, project, rt)| Some((revision, closer(q, w)?, project, rt))));
        let Some((revision, quality, project, rt)) = wanted else {
            self.at = None;
            if let Some(p) = &mut self.preview {
                p.clear();
            }
            return;
        };
        let at = (revision, quality, frame);
        let since = match self.at {
            Some((was, since)) if was == at => since,
            _ => self.at.insert((at, Instant::now())).1,
        };
        let left = REST.saturating_sub(since.elapsed());
        if !left.is_zero() {
            ctx.request_repaint_after(left);
            return;
        }
        let preview = self.preview.get_or_insert_with(|| Preview::beside(ctx, gpu.clone(), 8));
        preview.set_content(revision, quality, false, || (project.clone(), rt.clone()));
        preview.request(ctx, &[frame], Use::Still);
    }

    /// The one to show in place of `of` at `frame`, once it is ready.
    pub fn over(&mut self, of: &Preview, frame: i64) -> Option<&mut Preview> {
        let ((revision, quality, _), _) = self.at?;
        let (r, q, ..) = of.content()?;
        let same = (revision, quality) == (r, Quality { scale: quality.scale, ..q });
        self.preview.as_mut().filter(|p| same && p.key == Some((revision, quality)) && p.is_ready(frame))
    }

    /// Recomputes the frame.
    pub fn invalidate(&mut self) {
        if let Some(p) = &mut self.preview {
            p.invalidate();
        }
    }
}

impl Drop for Preview {
    fn drop(&mut self) {
        self.shared.jobs.lock().expect("render queue").quit = true;
        self.shared.cv.notify_all();
        for w in self.workers.drain(..) {
            let _ = w.join();
        }
    }
}

fn worker(shared: &Shared, tx: &Sender<Done>, ctx: &egui::Context, gpu: &gpu::Shared) {
    let room = rooms().1;
    loop {
        let (snap, (frame, from), scopes, there, kept) = {
            let mut jobs = shared.jobs.lock().expect("render queue");
            loop {
                if jobs.quit {
                    return;
                }
                let next = jobs.wanted.iter().copied().find(|f| !jobs.in_flight.contains(f));
                if let (Some(f), Some(snap)) = (next, jobs.snapshot.clone())
                    && jobs.rendering < most_rendering(room, snap.pixels, gpu.get().is_some())
                {
                    jobs.in_flight.insert(f);
                    jobs.rendering += 1;
                    let there = jobs.there.iter().find(|(k, _)| f == (*k, From::Originals)).map(|(_, p)| p.clone());
                    break (snap, f, jobs.scopes, there, jobs.kept.is_some_and(|(first, last)| (first..=last).contains(&f.0)));
                }
                jobs = shared.cv.wait(jobs).expect("render queue");
            }
        };
        let t0 = Instant::now();
        // Motion blur is applied when the quality asks for it.
        let any = Quality { copies: Copies::Any, ..snap.quality };
        let quality = match from {
            From::Originals => snap.quality,
            From::Copies => Quality { copies: Copies::Enough, ..snap.quality },
            From::AnyCopy => any,
            // Reading the originals is worth a wait only if no copy can stand for them.
            From::AtHand if rveg_engine::reading(&snap.project, &snap.rt, frame, any).slow => any,
            From::AtHand => snap.quality,
        };
        let (image, exact, made) = match there.filter(|p| p.pixels().is_some()) {
            Some(image) => (image, true, None),
            None => {
                let exact = quality.copies == Copies::Never || !rveg_engine::reading(&snap.project, &snap.rt, frame, quality).copied;
                let (image, on_gpu) = gpu.render_display(&snap.project, &snap.rt, frame, quality, scopes, kept);
                (image, exact, Some((t0.elapsed().as_secs_f32() * 1000.0, on_gpu)))
            }
        };
        // Send before freeing the slot: the interface will not request a frame that is on its way again.
        if tx.send(Done { generation: snap.generation, frame, image, exact, made }).is_err() {
            return;
        }
        {
            let mut jobs = shared.jobs.lock().expect("render queue");
            jobs.rendering -= 1;
            shared.cv.notify_all();
            if jobs.snapshot.as_ref().is_some_and(|s| s.generation == snap.generation) {
                jobs.in_flight.remove(&(frame, from));
                jobs.wanted.retain(|w| *w != (frame, from));
            }
        }
        ctx.request_repaint();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A 10 × 10 frame: 400 bytes.
    fn picture() -> Picture {
        Picture { at: At::Here((egui::ColorImage::filled([10, 10], egui::Color32::WHITE).into(), None)), measure: None }
    }

    #[test]
    fn the_scopes_read_the_frame_on_screen_wherever_it_comes_from() {
        use rveg_engine::model::{MediaSource, ProjectSettings, VideoEvent, VideoTrack};
        use rveg_video::scope::{HISTOGRAM, WAVEFORM};
        let ctx = egui::Context::default();
        let mut p = Project::new(ProjectSettings { width: 64, height: 36, frame_rate: FrameRate::FPS_30, sample_rate: 48_000, channels: 2, motion_blur: None, hdr: None });
        let source = MediaSource::VideoGenerator { generator: rveg_core::PluginRef::new("rveg.gen.landscape", Default::default()), width: 64, height: 36 };
        let media = p.add_media("photo", source);
        let (tid, eid) = (p.new_id(), p.new_id());
        let mut track = VideoTrack::new(tid, "V1");
        track.add(VideoEvent::new(eid, media, rveg_core::Time::ZERO, rveg_core::Time::from_seconds(10.0)));
        p.video_tracks.push(track);
        let rt = Arc::new(Runtime::for_project(&p));
        let mut preview = Preview::new(&ctx, gpu::Shared::default());
        preview.set_content(1, Quality::FULL, true, || (Arc::new(p), rt));
        // Frame `f`, once it is there, and what the scopes read on it once `done`.
        let at = |preview: &mut Preview, f: i64, done: &dyn Fn(&mut Preview) -> bool| {
            let start = Instant::now();
            loop {
                preview.request(&ctx, &[f], Use::Still);
                if preview.is_ready(f) && preview.texture(&ctx, f).is_some() && done(preview) {
                    return;
                }
                assert!(start.elapsed().as_secs() < 120, "frame {f}");
                std::thread::sleep(Duration::from_millis(2));
            }
        };
        let measured = |p: &mut Preview| p.measured().map(|(stamp, m)| (stamp % 2 == 1, m));
        at(&mut preview, 0, &|_| true);
        // Opened on a frame that is already there: read at once from its 8-bit pixels, then for good.
        preview.set_scopes(WAVEFORM | HISTOGRAM);
        let (rough, first) = measured(&mut preview).unwrap();
        assert!(rough && first.has(WAVEFORM | HISTOGRAM));
        at(&mut preview, 0, &|p| measured(p).is_some_and(|(rough, _)| !rough));
        let (_, last) = measured(&mut preview).unwrap();
        for (a, b) in first.histogram.as_ref().unwrap().bins.iter().zip(&last.histogram.as_ref().unwrap().bins) {
            assert!(a.iter().zip(b).map(|(a, b)| a.abs_diff(*b)).sum::<u32>() < 64 * 36 / 4);
        }
        // And nothing more is asked for.
        preview.request(&ctx, &[0], Use::Still);
        assert!(preview.shared.jobs.lock().unwrap().wanted.is_empty());
        // The RAM preview keeps the pictures alone: at rest on one of them, it is rendered again.
        let budget = Budget { most: 1 << 28, now: 1 << 28 };
        preview.memory = || Some(Memory { free: 8 << 30, total: 16 << 30, spare: 1 << 30 });
        preview.build_ram(0, 250, 1, budget);
        at(&mut preview, 0, &|p| p.in_ram(250));
        assert!(!preview.cache.contains_key(&250));
        at(&mut preview, 250, &|p| measured(p).is_some_and(|(rough, _)| !rough));
        // Another scope: what was measured does not have it.
        preview.set_scopes(HISTOGRAM);
        assert!(!measured(&mut preview).unwrap().0);
        preview.set_scopes(rveg_video::scope::VECTOR);
        assert!(measured(&mut preview).unwrap().0);
        at(&mut preview, 250, &|p| measured(p).is_some_and(|(rough, m)| !rough && m.vector.is_some()));
    }

    #[test]
    fn a_playback_that_does_not_follow_takes_any_copy() {
        let each = 40.0;
        // A frame late now and then: nothing changes.
        let mut l = Lateness::default();
        (0..500).for_each(|f| l.note(f, each, f % 4 != 0));
        assert!(!l.any_copy);
        // The same frame asked for at every refresh of the screen counts once.
        (0..100).for_each(|_| l.note(1000, each, false));
        assert!(!l.any_copy);
        // Late every time: after less than half a second, and for good.
        (1001..1011).for_each(|f| l.note(f, each, false));
        assert!(l.any_copy);
        (1011..1100).for_each(|f| l.note(f, each, true));
        assert!(l.any_copy);
    }

    #[test]
    fn looked_at_from_close_the_frame_gets_its_pixels_once_at_rest() {
        let draft = Quality::preview(0.25);
        assert_eq!([0.2, 0.5, 0.8, 3.0].map(|w| closer(draft, w).map(|q| q.scale)), [Some(0.5), Some(0.5), Some(1.0), Some(1.0)]);
        assert_eq!(closer(Quality::preview(1.0), 3.0), None);

        let ctx = egui::Context::default();
        let gpu = gpu::Shared::default();
        let mut project = rveg_engine::demo::build();
        (project.settings.width, project.settings.height) = (320, 180);
        let (project, rt) = (Arc::new(project), Arc::new(Runtime::for_project(&rveg_engine::demo::build())));
        let mut shown = Preview::new(&ctx, gpu.clone());
        let mut finer = Finer::default();
        let width = |p: Option<&mut Preview>| p.and_then(|p| p.texture(&ctx, 60).map(|t| t.resolution()[0]));
        // Follows it until it is there.
        let wait = |finer: &mut Finer, shown: &Preview| {
            let start = Instant::now();
            while finer.over(shown, 60).is_none() {
                assert!(start.elapsed() < Duration::from_secs(60), "too long");
                finer.follow(&ctx, &gpu, shown, 60, Some(2.0));
                std::thread::sleep(Duration::from_millis(5));
            }
            start.elapsed()
        };
        shown.set_content(1, draft, true, || (project.clone(), rt.clone()));
        assert!(wait(&mut finer, &shown) >= REST);
        assert_eq!(width(finer.over(&shown, 60)), Some(320));
        // Another frame, a change, a comparison: not the one to show any more.
        assert!(finer.over(&shown, 61).is_none());
        shown.set_content(2, draft, true, || (project.clone(), rt.clone()));
        assert!(finer.over(&shown, 60).is_none());
        wait(&mut finer, &shown);
        shown.set_content(2, Quality { compare: Some(0.5), ..draft }, true, || (project.clone(), rt.clone()));
        assert!(finer.over(&shown, 60).is_none());
        wait(&mut finer, &shown);
        // The whole picture again: nothing is kept.
        finer.follow(&ctx, &gpu, &shown, 60, None);
        assert!(finer.over(&shown, 60).is_none());
    }

    #[test]
    fn large_frames_are_fewer() {
        let (hd, uhd, largest) = (1920 * 1080, 3840 * 2160, 8192 * 8192);
        // 2 GB of frames ready: four seconds in HD, two in 4K; a few always.
        assert_eq!([hd, uhd, largest].map(|n| most_ready(2 << 30, n, false)), [258, 64, 8]);
        assert_eq!(most_ready(512 << 20, largest, true), 4);
        assert_eq!([hd, uhd, largest].map(|n| most_rendering(4 << 30, n, false)), [43, 10, 1]);
        assert_eq!([hd, uhd, largest].map(|n| most_rendering(4 << 30, n, true)), [129, 32, 4]);
        // What was played goes first, then what is furthest ahead; backwards too.
        assert_eq!(too_many(5..=14, 10, 20, 6), [5, 6, 7, 8]);
        assert_eq!(too_many(8..=14, 10, 20, 3), [8, 9, 14, 13]);
        assert_eq!(too_many(5..=14, 10, 0, 7), [14, 13, 12]);
        assert!(too_many(5..=14, 10, 20, 10).is_empty());
    }

    /// A range of frames of 400 bytes, and the prints of the project: the numbers of the frames.
    fn range(first: i64, last: i64, step: i64, budget: usize) -> Ram {
        let budget = Budget { most: budget, now: budget };
        let mut ram = Ram::new(first, last, step, FrameRate::FPS_30, budget);
        ram.make_room(400);
        let prints = (0..ram.kept.len()).map(|k| 1000 + ram.frame(k) as u64).collect();
        ram.look(prints, true);
        ram
    }

    /// The project changes: the prints of these frames do.
    fn edit(ram: &mut Ram, frames: &[i64], own: bool) {
        let mut prints = ram.own.clone();
        for f in frames {
            prints[ram.place(*f).unwrap()] += 5000;
        }
        ram.look(prints, own);
    }

    fn numbers(ram: &Ram) -> Vec<i64> {
        (0..ram.kept.len()).filter(|k| ram.right(*k)).map(|k| ram.frame(k)).collect()
    }

    #[test]
    fn ram_fills_its_span_and_serves_every_frame_of_the_grid() {
        // 1000 fps: one frame in 9, the grid starting at a multiple of 9.
        let mut ram = range(20, 60, 9, usize::MAX);
        assert_eq!(ram.first, 18);
        assert_eq!(ram.missing().collect::<Vec<_>>(), [18, 27, 36, 45, 54]);
        for f in ram.missing().collect::<Vec<_>>() {
            ram.add(f, &picture());
        }
        assert_eq!(ram.missing().count(), 0);
        // Off the grid or off the range: nothing is kept.
        for f in [19, 9, 63, 90] {
            ram.add(f, &picture());
        }
        assert_eq!((ram.ready(), ram.bytes), (5, 5 * 400));
        // Each frame read takes the one on the grid just before.
        assert_eq!([17, 18, 26, 62, 63].map(|f| ram.get(f).map(|(k, _)| k)), [None, Some(18), Some(18), Some(54), None]);
        let s = ram.status();
        assert_eq!((s.first, s.last, s.ready, s.total, s.cut), (18, 62, 5, 5, None));
    }

    #[test]
    fn ram_short_of_memory_keeps_the_start_of_the_span() {
        // Room for three frames, with what it takes to keep them.
        let mut ram = range(0, 9, 1, 3 * (400 + 128) + 100);
        assert_eq!(ram.missing().collect::<Vec<_>>(), [0, 1, 2]);
        assert_eq!(ram.status().cut, Some(Cut::Most));
        for f in 0..10 {
            ram.add(f, &picture());
        }
        assert_eq!((numbers(&ram), ram.bytes), (vec![0, 1, 2], 3 * 400));
        // Larger frames: fewer of them; smaller ones: all of those asked for.
        ram.make_room(1000);
        assert_eq!((ram.kept.len(), ram.bytes), (1, 400));
        ram.make_room(1);
        assert_eq!(ram.kept.len(), 10);
        assert_eq!(ram.status().cut, None);
        // However small the frames are, and however long the project.
        let mut long = Ram::new(0, i64::MAX / 4, 1, FrameRate::FPS_30, Budget { most: usize::MAX, now: usize::MAX });
        long.make_room(1);
        assert_eq!(long.kept.len(), MOST_RAM);
    }

    #[test]
    fn ram_outlives_the_edits() {
        let mut ram = range(0, 9, 1, usize::MAX);
        (0..10).for_each(|f| ram.add(f, &picture()));
        // A clip changed from 3 to 5: those are neither shown nor counted, the others are.
        let before = ram.own.clone();
        edit(&mut ram, &[3, 4, 5], true);
        assert_eq!(ram.missing().collect::<Vec<_>>(), [3, 4, 5]);
        assert!(ram.get(4).is_none() && ram.get(6).is_some());
        let half = |a: i64, b: i64, right| (ram.rate.time_of_frame(a), ram.rate.time_of_frame(b), right);
        assert_eq!(ram.band().spans, [half(0, 3, true), half(3, 6, false), half(6, 10, true)]);
        // Undone: they are good again.
        ram.look(before, true);
        assert_eq!(ram.missing().count(), 0);
        // Computed again: they take the place of the old ones.
        edit(&mut ram, &[3, 4, 5], true);
        ram.add(4, &picture());
        assert_eq!((ram.missing().collect::<Vec<_>>(), ram.bytes), (vec![3, 5], 10 * 400));
        // An effect tried out on 7 and 8: they are not shown, what is computed meanwhile is only
        // kept where it is the project's.
        edit(&mut ram, &[7, 8], false);
        assert!(ram.get(7).is_none() && ram.get(6).is_some());
        assert_eq!(ram.missing().collect::<Vec<_>>(), [3, 5]);
        ram.add(3, &picture());
        ram.add(7, &picture());
        assert_eq!(ram.missing().collect::<Vec<_>>(), [5]);
        ram.look(ram.own.clone(), true);
        assert!(ram.get(7).is_some());
    }

    #[test]
    fn another_ram_preview_takes_the_frames_it_shares() {
        let mut before = range(0, 9, 1, usize::MAX);
        (0..10).for_each(|f| before.add(f, &picture()));
        edit(&mut before, &[7], true);
        let mut after = range(5, 14, 1, usize::MAX);
        after.take_from(before);
        // The picture of 7 is still that of the first content: right in this one.
        assert_eq!((numbers(&after), after.bytes), (vec![5, 6, 7, 8, 9], 5 * 400));
        let mut other = range(5, 14, 1, usize::MAX);
        other.rate = FrameRate::FPS_60;
        other.take_from(after);
        assert_eq!(other.ready(), 0);
    }

    #[test]
    fn playback_behind_asks_for_the_frames_it_can_reach() {
        let frames: Vec<i64> = (100..124).collect();
        // On time: all of them, in order.
        assert_eq!(in_reach(&frames, 50.0, 16.7, |f| f < 105)[0], 100);
        // Behind: a render of 50 ms ends three frames later.
        assert_eq!(in_reach(&frames, 50.0, 16.7, |_| false)[0], 103);
        // Very slow renders still leave frames to compute.
        assert_eq!(in_reach(&frames, 5000.0, 16.7, |_| false).len(), 12);
        assert!(in_reach(&[], 50.0, 16.7, |_| false).is_empty());
    }

    #[test]
    fn stopped_ram_keeps_what_is_ready() {
        let mut ram = range(0, 99, 1, usize::MAX);
        for f in [0, 1, 2, 5] {
            ram.add(f, &picture());
        }
        ram.stop();
        let s = ram.status();
        assert_eq!((s.last, s.ready, s.total, s.bytes, s.building, s.cut), (2, 3, 3, 3 * 400, false, Some(Cut::Stopped)));
        // It does not grow back.
        ram.make_room(1);
        assert_eq!(ram.kept.len(), 3);
    }

    #[test]
    fn ram_stops_where_too_little_memory_would_be_left() {
        let free = |free: usize| Memory { free, total: 1 << 30, spare: 100_000 };
        // The memory at the start already tells how far it will go.
        let mut ram = range(0, 99, 1, usize::MAX);
        ram.budget.now = 40 * 528;
        ram.make_room(400);
        assert_eq!((ram.kept.len(), ram.status().cut), (40, Some(Cut::Free)));
        // Another program takes some during the computation: what is ready stays, up to the first gap.
        [0, 1, 2, 5].iter().for_each(|f| ram.add(*f, &picture()));
        assert_eq!(ram.heed(&free(100_528)), 0);
        assert_eq!(ram.kept.len(), 40);
        assert_eq!(ram.heed(&free(100_527)), 0);
        let s = ram.status();
        assert_eq!((numbers(&ram), s.total, s.cut), (vec![0, 1, 2], 3, Some(Cut::Free)));
        // It does not grow back by itself, and what an edit changes takes no more memory.
        ram.make_room(400);
        assert_eq!(ram.kept.len(), 3);
        edit(&mut ram, &[1], true);
        assert_eq!((ram.heed(&free(80_000)), ram.kept.len(), ram.grows()), (0, 3, false));
    }

    #[test]
    fn ram_gives_back_what_the_other_programs_need() {
        let free = |free: usize| Memory { free, total: 1 << 30, spare: 100_000 };
        let mut ram = range(0, 99, 1, usize::MAX);
        (0..100).for_each(|f| ram.add(f, &picture()));
        // A little less than what must stay free is no reason to.
        assert_eq!(ram.heed(&free(76_000)), 0);
        // Its last frames, as many as it takes: 30,000 bytes missing, 400 each.
        assert_eq!(ram.heed(&free(70_000)), 75 * 400);
        let s = ram.status();
        assert_eq!((s.last, s.ready, s.total, s.bytes, s.cut), (24, 25, 25, 25 * 400, Some(Cut::Free)));
        // Not twice for the same need: Windows takes a moment to count them.
        assert_eq!(ram.heed(&free(70_000)), 0);
        ram.gave = None;
        assert_eq!((ram.heed(&free(0)), ram.kept.len(), ram.bytes), (25 * 400, 0, 0));
    }

    #[test]
    fn memory_running_out_ends_the_computation() {
        let mut ram = range(0, 99, 1, usize::MAX);
        [0, 1, 2, 3, 6].iter().for_each(|f| ram.add(*f, &picture()));
        // 900 bytes missing: what is after the gap goes, then the last frames before it.
        assert_eq!(ram.heed(&Memory { free: 2_300, total: 1 << 30, spare: 3_200 }), 4 * 400);
        assert_eq!((numbers(&ram), ram.missing().count()), (vec![0], 0));
    }
}
