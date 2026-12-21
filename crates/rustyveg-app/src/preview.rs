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
//! Frames are computed on the GPU when it is available ([`crate::gpu`]),
//! otherwise on the CPU: the result is the same.
//!
//! RAM preview (Shift+B, as in Vegas): all the frames of a range are computed in advance,
//! at the preview quality, and kept in memory; playback takes them as they are, without
//! stutter even when a frame takes longer than its duration to compute. The slightest change
//! to the project (or to the quality) erases them.

use std::collections::{BTreeMap, HashSet};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Instant;

use rveg_engine::{Project, Quality, Runtime};
use rveg_video::color::Hdr;
use rveg_video::{Frame, Rgba};
use eframe::egui;

struct Snapshot {
    project: Arc<Project>,
    rt: Arc<Runtime>,
    quality: Quality,
    generation: u64,
}

#[derive(Default)]
struct Jobs {
    snapshot: Option<Arc<Snapshot>>,
    wanted: Vec<i64>,
    in_flight: HashSet<i64>,
    quit: bool,
}

struct Shared {
    jobs: Mutex<Jobs>,
    cv: Condvar,
}

use crate::gpu::{self, Picture};

struct Done {
    generation: u64,
    frame: i64,
    image: Picture,
    millis: f32,
    on_gpu: bool,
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

/// Frames of a RAM preview: those of `first..=last` on a grid of `step` frames (one
/// in 9 at 1000 fps: the screen shows no more), as during playback.
struct Ram {
    first: i64,
    /// Last frame of the range (inclusive); moved earlier if the allocated memory is not enough.
    last: i64,
    step: i64,
    frames: BTreeMap<i64, Picture>,
    bytes: usize,
    budget: usize,
    /// The allocated memory ran out: the range was shortened.
    full: bool,
    /// Stopped before the end (Shift+B during the computation).
    stopped: bool,
}

/// State of the RAM preview.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RamStatus {
    pub first: i64,
    pub last: i64,
    /// Frames ready, out of how many.
    pub ready: usize,
    pub total: usize,
    pub bytes: usize,
    /// Computation in progress.
    pub building: bool,
    /// Range shortened for lack of memory.
    pub full: bool,
    /// Range shortened: memory full, or computation stopped before the end.
    pub cut: bool,
}

/// Memory of a ready frame (displayed pixels, and HDR signal if there is one).
fn picture_bytes(p: &Picture) -> usize {
    let size = |i: &egui::ColorImage| i.pixels().len() * 4;
    size(&p.0) + p.1.as_ref().map_or(0, size)
}

impl Ram {
    fn new(first: i64, last: i64, step: i64, budget: usize) -> Ram {
        let step = step.max(1);
        let first = first.div_euclid(step) * step;
        Ram { first, last: last.max(first), step, frames: BTreeMap::new(), bytes: 0, budget, full: false, stopped: false }
    }

    /// The frames of the range, in order.
    fn grid(&self) -> impl Iterator<Item = i64> + use<> {
        (self.first..=self.last).step_by(self.step as usize)
    }

    fn total(&self) -> usize {
        ((self.last - self.first) / self.step + 1) as usize
    }

    fn add(&mut self, frame: i64, image: &Picture) {
        if frame < self.first || frame > self.last || (frame - self.first) % self.step != 0 || self.frames.contains_key(&frame) {
            return;
        }
        let size = picture_bytes(image);
        if self.bytes + size > self.budget {
            // Memory full: we keep the start as one contiguous run.
            self.full = true;
            self.cut_to_ready();
            return;
        }
        self.bytes += size;
        self.frames.insert(frame, image.clone());
    }

    /// The range stops at its last ready frame that is contiguous from the start.
    fn cut_to_ready(&mut self) {
        let mut end = self.first - self.step;
        while end + self.step <= self.last && self.frames.contains_key(&(end + self.step)) {
            end += self.step;
        }
        self.last = end;
        self.frames.retain(|f, _| *f <= end);
        self.bytes = self.frames.values().map(picture_bytes).sum();
    }

    fn building(&self) -> bool {
        !self.stopped && !self.full && self.frames.len() < self.total()
    }

    /// Frame to show for `frame`: the one on the grid just before (or itself).
    fn get(&self, frame: i64) -> Option<(i64, &Picture)> {
        if frame < self.first || frame >= self.last + self.step {
            return None;
        }
        self.frames.range(..=frame).next_back().filter(|(k, _)| frame - **k < self.step).map(|(k, p)| (*k, p))
    }
}

/// Memory allocated to the RAM preview: `chosen_mb` (at most 90 % of the computer's memory), or
/// with 0, half of the free memory, between 256 MB and 16 GB.
pub fn ram_budget(chosen_mb: u32) -> usize {
    if chosen_mb == 0 {
        return auto_ram_budget();
    }
    let most = os::total_memory().map_or(usize::MAX, |t| t / 10 * 9);
    ((chosen_mb as usize) << 20).min(most).max(256 << 20)
}

/// The automatic memory of the RAM preview: half of the free memory, between 256 MB and 16 GB.
pub fn auto_ram_budget() -> usize {
    (os::available_memory().unwrap_or(4 << 30) / 2).clamp(256 << 20, 16 << 30)
}

/// The computer's memory: free and in all (bytes), if known.
pub fn memory() -> (Option<usize>, Option<usize>) {
    (os::available_memory(), os::total_memory())
}

#[cfg(windows)]
mod os {
    #[repr(C)]
    struct MemoryStatusEx {
        length: u32,
        memory_load: u32,
        total_phys: u64,
        avail_phys: u64,
        total_page_file: u64,
        avail_page_file: u64,
        total_virtual: u64,
        avail_virtual: u64,
        avail_extended_virtual: u64,
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GlobalMemoryStatusEx(status: *mut MemoryStatusEx) -> i32;
    }

    fn status() -> Option<MemoryStatusEx> {
        let mut s = MemoryStatusEx { length: std::mem::size_of::<MemoryStatusEx>() as u32, memory_load: 0, total_phys: 0, avail_phys: 0, total_page_file: 0, avail_page_file: 0, total_virtual: 0, avail_virtual: 0, avail_extended_virtual: 0 };
        // SAFETY: valid MEMORYSTATUSEX, its size filled in as Windows requires.
        (unsafe { GlobalMemoryStatusEx(&mut s) } != 0).then_some(s)
    }

    /// Free physical memory (bytes).
    pub fn available_memory() -> Option<usize> {
        status().map(|s| s.avail_phys as usize)
    }

    /// Physical memory in all (bytes).
    pub fn total_memory() -> Option<usize> {
        status().map(|s| s.total_phys as usize)
    }
}

#[cfg(not(windows))]
mod os {
    pub fn available_memory() -> Option<usize> {
        None
    }

    pub fn total_memory() -> Option<usize> {
        None
    }
}

pub struct Preview {
    shared: Arc<Shared>,
    rx: Receiver<Done>,
    generation: u64,
    key: Option<(u64, Quality)>,
    cache: BTreeMap<i64, Picture>,
    /// RAM preview (Shift+B) of the current generation.
    ram: Option<Ram>,
    /// Last finished frame of an outdated generation: (generation, frame, pixels).
    late: Option<(u64, i64, Picture)>,
    texture: Option<egui::TextureHandle>,
    shown: Option<(u64, i64)>,
    /// Copy of the displayed frame (scopes, eyedropper) and its number, which changes with it.
    shown_image: Option<Picture>,
    stamp: u64,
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
        Preview { shared, rx, generation: 0, key: None, cache: BTreeMap::new(), ram: None, late: None, texture: None, shown: None, shown_image: None, stamp: 0, last_ms: 0.0, last_gpu: false, workers }
    }

    /// Sets the content to render; `revision` changes with every change to the project.
    pub fn set_content(&mut self, revision: u64, quality: Quality, project: impl FnOnce() -> (Arc<Project>, Arc<Runtime>)) {
        if self.key == Some((revision, quality)) {
            return;
        }
        self.key = Some((revision, quality));
        self.generation += 1;
        self.cache.clear();
        self.ram = None;
        let (project, rt) = project();
        let mut jobs = self.shared.jobs.lock().expect("render queue");
        jobs.snapshot = Some(Arc::new(Snapshot { project, rt, quality, generation: self.generation }));
        jobs.in_flight.clear();
        self.shared.cv.notify_all();
    }

    /// Recomputes the frames (same content: those on screen stay until the new ones).
    pub fn invalidate(&mut self) {
        self.key = None;
    }

    /// RAM preview of frames `first..=last`, one every `step` (at most `budget` bytes),
    /// to compute at the current quality; those already ready are kept.
    pub fn build_ram(&mut self, first: i64, last: i64, step: i64, budget: usize) {
        let mut ram = Ram::new(first, last, step, budget);
        for (f, image) in self.cache.range(ram.first..=ram.last) {
            ram.add(*f, image);
        }
        self.ram = Some(ram);
    }

    /// Stops the RAM preview computation: the contiguous ready start remains.
    pub fn stop_ram(&mut self) {
        if let Some(ram) = &mut self.ram {
            ram.stopped = true;
            ram.cut_to_ready();
        }
    }

    /// Frees the RAM preview.
    pub fn clear_ram(&mut self) {
        self.ram = None;
    }

    pub fn ram_status(&self) -> Option<RamStatus> {
        self.ram.as_ref().map(|r| RamStatus { first: r.first, last: r.last, ready: r.frames.len(), total: r.total(), bytes: r.bytes, building: r.building(), full: r.full, cut: r.full || r.stopped })
    }

    /// Collects finished frames and requests `frames` (in priority order).
    pub fn request(&mut self, frames: &[i64]) {
        while let Ok(done) = self.rx.try_recv() {
            self.last_ms = done.millis;
            self.last_gpu = done.on_gpu;
            if done.generation == self.generation {
                if let Some(ram) = &mut self.ram {
                    ram.add(done.frame, &done.image);
                }
                self.cache.insert(done.frame, done.image);
            } else if self.late.as_ref().is_none_or(|(g, _, _)| done.generation >= *g) {
                self.late = Some((done.generation, done.frame, done.image));
            }
        }
        // We keep a little lead and lag around the requested frames (spaced out at high
        // frame rates: one in 9 at 1000 fps).
        if let (Some(&first), Some(&last)) = (frames.first(), frames.last()) {
            let span = last - first;
            let keep = (first - 30.max(span / 4))..=(first + 120.max(span + 1));
            self.cache.retain(|k, _| keep.contains(k));
        }
        let ram = self.ram.as_ref();
        let in_ram = |f: &i64| ram.is_some_and(|r| r.get(*f).is_some());
        let mut wanted: Vec<i64> = frames.iter().copied().filter(|f| !self.cache.contains_key(f) && !in_ram(f)).collect();
        // RAM preview: after the requested frames, the rest of the range, a few
        // ahead for each render thread.
        if let Some(r) = ram.filter(|r| r.building()) {
            let ahead: Vec<i64> = r.grid().filter(|f| !r.frames.contains_key(f) && !wanted.contains(f)).take(2 * self.workers.len()).collect();
            wanted.extend(ahead);
        }
        let mut jobs = self.shared.jobs.lock().expect("render queue");
        if jobs.wanted != wanted {
            jobs.wanted = wanted;
            self.shared.cv.notify_all();
        }
    }

    /// Texture of frame `frame`, or failing that of the nearest one already rendered before it.
    pub fn texture(&mut self, ctx: &egui::Context, frame: i64) -> Option<&egui::TextureHandle> {
        // RAM preview: the frame that is already ready.
        if let Some((k, image)) = self.ram.as_ref().and_then(|r| r.get(frame)) {
            if self.shown != Some((self.generation, k)) {
                let image = image.clone();
                self.show_image(ctx, image, (self.generation, k));
            }
            return self.texture.as_ref();
        }
        let best = self.cache.range(..=frame).next_back().map(|(k, _)| *k).or_else(|| self.cache.keys().next().copied());
        // The exact frame of the current generation first; otherwise a frame from a just-outdated
        // generation near this position, if it is more recent than the one on screen (drag in progress).
        let late = self.late.as_ref().filter(|(g, f, _)| *f == frame && self.shown.is_none_or(|(sg, _)| *g > sg)).map(|(g, f, _)| (*g, *f));
        let pick = match (best, late) {
            (Some(k), _) if k == frame => Some((self.generation, k)),
            (_, Some(l)) => Some(l),
            (Some(k), None) => Some((self.generation, k)),
            (None, None) => None,
        };
        if let Some((g, k)) = pick {
            if self.shown != Some((g, k)) {
                let image = if g == self.generation { self.cache[&k].clone() } else { self.late.as_ref().map(|(_, _, i)| i.clone()).expect("late frame") };
                self.show_image(ctx, image, (g, k));
            }
        }
        self.texture.as_ref()
    }

    /// Puts `image` on screen; `key`: its generation and number.
    fn show_image(&mut self, ctx: &egui::Context, image: Picture, key: (u64, i64)) {
        self.shown_image = Some(image.clone());
        self.stamp += 1;
        match &mut self.texture {
            Some(t) => t.set(image.0, egui::TextureOptions::LINEAR),
            None => self.texture = Some(ctx.load_texture("preview", image.0, egui::TextureOptions::LINEAR)),
        }
        self.shown = Some(key);
    }

    /// Displayed image and its number (it changes with every new frame).
    pub fn shown(&self) -> Option<(u64, &egui::ColorImage)> {
        self.shown_image.as_ref().map(|i| (self.stamp, &i.0))
    }

    /// HDR signal of the displayed frame (luminances on the PQ scale); `None` in SDR.
    pub fn shown_signal(&self) -> Option<&egui::ColorImage> {
        self.shown_image.as_ref().and_then(|i| i.1.as_ref())
    }

    /// Is frame `frame` of the current generation ready?
    pub fn is_ready(&self, frame: i64) -> bool {
        self.cache.contains_key(&frame) || self.ram.as_ref().is_some_and(|r| r.frames.contains_key(&frame))
    }

    /// Is frame `frame` in the RAM preview (playback without computation)?
    pub fn in_ram(&self, frame: i64) -> bool {
        self.ram.as_ref().is_some_and(|r| r.get(frame).is_some())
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
    loop {
        let (snap, frame) = {
            let mut jobs = shared.jobs.lock().expect("render queue");
            loop {
                if jobs.quit {
                    return;
                }
                let next = jobs.wanted.iter().copied().find(|f| !jobs.in_flight.contains(f));
                if let (Some(f), Some(snap)) = (next, jobs.snapshot.clone()) {
                    jobs.in_flight.insert(f);
                    break (snap, f);
                }
                jobs = shared.cv.wait(jobs).expect("render queue");
            }
        };
        let t0 = Instant::now();
        // Motion blur is applied when the quality asks for it.
        let (image, on_gpu) = gpu.render_display(&snap.project, &snap.rt, frame, snap.quality);
        let millis = t0.elapsed().as_secs_f32() * 1000.0;
        // Send before freeing the slot: the interface will not request a frame that is on its way again.
        if tx.send(Done { generation: snap.generation, frame, image, millis, on_gpu }).is_err() {
            return;
        }
        {
            let mut jobs = shared.jobs.lock().expect("render queue");
            if jobs.snapshot.as_ref().is_some_and(|s| s.generation == snap.generation) {
                jobs.in_flight.remove(&frame);
                jobs.wanted.retain(|f| *f != frame);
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
        (egui::ColorImage::filled([10, 10], egui::Color32::WHITE), None)
    }

    #[test]
    fn ram_fills_its_span_and_serves_every_frame_of_the_grid() {
        // 1000 fps: one frame in 9, the grid starting at a multiple of 9.
        let mut ram = Ram::new(20, 60, 9, usize::MAX);
        assert_eq!(ram.first, 18);
        assert_eq!(ram.grid().collect::<Vec<_>>(), [18, 27, 36, 45, 54]);
        assert_eq!(ram.total(), 5);
        for f in ram.grid().collect::<Vec<_>>() {
            assert!(ram.building());
            ram.add(f, &picture());
        }
        assert!(!ram.building());
        // Off the grid or off the range: nothing is kept.
        ram.add(19, &picture());
        ram.add(90, &picture());
        assert_eq!(ram.frames.len(), 5);
        assert_eq!(ram.bytes, 5 * 400);
        // Each frame read takes the one on the grid just before.
        assert_eq!(ram.get(18).map(|(k, _)| k), Some(18));
        assert_eq!(ram.get(26).map(|(k, _)| k), Some(18));
        assert_eq!(ram.get(62).map(|(k, _)| k), Some(54));
        assert_eq!(ram.get(63).map(|(k, _)| k), None);
        assert_eq!(ram.get(17).map(|(k, _)| k), None);
    }

    #[test]
    fn ram_full_keeps_the_ready_start_of_the_span() {
        // Room for 3 frames: the 4th overflows.
        let mut ram = Ram::new(0, 9, 1, 3 * 400);
        // Render threads finish out of order: 0, 1, 3, then 2 no longer fits.
        for f in [0, 1, 3] {
            ram.add(f, &picture());
        }
        ram.add(2, &picture());
        assert!(ram.full);
        assert!(!ram.building());
        assert_eq!(ram.last, 1, "the span stops at the last frame ready without a gap");
        assert_eq!(ram.frames.keys().copied().collect::<Vec<_>>(), [0, 1]);
        assert_eq!(ram.bytes, 2 * 400);
        assert!(ram.get(2).is_none());
    }

    #[test]
    fn stopped_ram_keeps_what_is_ready() {
        let mut ram = Ram::new(0, 99, 1, usize::MAX);
        for f in [0, 1, 2, 5] {
            ram.add(f, &picture());
        }
        ram.stopped = true;
        ram.cut_to_ready();
        assert!(!ram.building());
        assert_eq!(ram.last, 2);
        assert_eq!(ram.total(), 3);
        assert_eq!(ram.frames.len(), 3);
    }
}
