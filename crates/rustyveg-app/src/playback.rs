//! Real-time playback: the audio is the master clock.
//!
//! Three threads share the work:
//! - the **interface** requests play, stop and speed (`J` / `K` / `L`), and reads the position;
//! - the **render** thread mixes the project block by block, resamples it to the sound card's
//!   rate and to the requested speed (slow motion, fast forward, reverse), then puts the
//!   result into a ring of preallocated slices;
//! - the **audio** thread (cpal) only copies these slices: no lock, no allocation, no
//!   computation. A project that is too heavy misses slices (a silence); it never blocks the
//!   sound card.
//!
//! The playback position is that of the sound. The card asks for it by buffers of about 10 ms: between
//! two of them, the position goes on with the time that passes ([`follow`]), otherwise the frames of
//! the video would stay on screen for 8 ms, then for 22. The video follows it (and drops frames if
//! the preview cannot keep up), never the other way round.
//!
//! Without a usable sound card, a wall clock takes over (silent playback). One that goes away (unplugged, or a
//! wireless headset that changes its mode for its microphone) is replaced by the one there is then
//! ([`Playback::mend`]).
//!
//! What the card is given is heard a little later: it says when ([`Playback::sounding`]). A voice that is
//! recorded meanwhile is placed by what was heard, not by what was given.

use std::cell::Cell;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU32, AtomicU64, AtomicUsize, Ordering, fence};
use std::sync::{Arc, LazyLock, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use rveg_audio::{AudioBuffer, around};
use rveg_audio::loud::Live;
use rveg_core::{Time, tr, trn};
use rveg_engine::render_audio::BLOCK;
use rveg_engine::{AudioRenderer, Levels, Project, Runtime};

/// Output frames per slice of the ring.
const CHUNK: usize = 256;
/// Slices of the ring: ~85 ms ahead at 48 kHz, the delay before a setting is heard.
const SLOTS: usize = 16;
/// Beyond this speed, shuttle is muted: mixing would be costly for a sound that is
/// inaudible.
pub const MAX_AUDIBLE_SPEED: f64 = 2.0;

/// A sound card that has asked for nothing for so long, in nanoseconds, while the project plays: it is gone.
const SILENT: u64 = 1_500_000_000;
/// Time between two attempts at another sound card.
const AGAIN: Duration = Duration::from_secs(2);

/// The clock of everything that is played and recorded, in nanoseconds since the program started. That of
/// the film, when the editor is being filmed.
pub fn clock() -> u64 {
    if let Some(now) = crate::film::now() {
        return now;
    }
    static EPOCH: LazyLock<Instant> = LazyLock::new(Instant::now);
    EPOCH.elapsed().as_nanos() as u64
}

/// A place of the timeline, and when it was heard.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Sounding {
    /// In seconds, both; the instant is that of [`clock`].
    pub place: f64,
    pub at: f64,
}

/// Ring with one producer (the render thread writes slice `head`) and one consumer (the audio
/// thread reads slice `tail`), lock-free. Everything is atomic: no `unsafe` code.
struct Ring {
    /// Channels of the sound card.
    channels: usize,
    /// `SLOTS` slices of `CHUNK` interleaved frames (bits of the `f32`s).
    data: Box<[AtomicU32]>,
    /// Per slice: project position (samples, bits of an `f64`) of its first frame.
    start: Box<[AtomicU64]>,
    /// Per slice: advance per frame in project samples (negative when reversing).
    step: Box<[AtomicU64]>,
    /// Per slice: playback generation. A slice of an outdated generation is discarded.
    generation: Box<[AtomicU64]>,
    /// Slices written since the start (counter, never reset).
    head: AtomicUsize,
    /// Slices fully read.
    tail: AtomicUsize,
}

impl Ring {
    fn new(channels: usize) -> Ring {
        let atomics64 = || (0..SLOTS).map(|_| AtomicU64::new(0)).collect();
        Ring {
            channels,
            data: (0..SLOTS * CHUNK * channels).map(|_| AtomicU32::new(0)).collect(),
            start: atomics64(),
            step: atomics64(),
            generation: atomics64(),
            head: AtomicUsize::new(0),
            tail: AtomicUsize::new(0),
        }
    }

    /// Can the producer write one more slice?
    fn has_room(&self) -> bool {
        self.head.load(Ordering::Relaxed) - self.tail.load(Ordering::Acquire) < SLOTS
    }

    /// Publishes a slice (render side): `samples` = `CHUNK` interleaved frames.
    fn push(&self, samples: &[f32], start: f64, step: f64, generation: u64) {
        let head = self.head.load(Ordering::Relaxed);
        let slot = head % SLOTS;
        let base = slot * CHUNK * self.channels;
        for (d, s) in self.data[base..base + CHUNK * self.channels].iter().zip(samples) {
            d.store(s.to_bits(), Ordering::Relaxed);
        }
        self.start[slot].store(start.to_bits(), Ordering::Relaxed);
        self.step[slot].store(step.to_bits(), Ordering::Relaxed);
        self.generation[slot].store(generation, Ordering::Relaxed);
        self.head.store(head + 1, Ordering::Release);
    }
}

/// The buffer the sound card has just been given. One writer, the audio thread, and readers that try
/// again when it was writing (`turn` is then odd, or has changed): no lock.
#[derive(Default)]
struct Given {
    turn: AtomicU64,
    generation: AtomicU64,
    /// When, by the [`clock`].
    at: AtomicU64,
    /// When its start is heard.
    heard: AtomicU64,
    /// The project position (samples, bits of `f64`s) at its start and at its end.
    from: AtomicU64,
    to: AtomicU64,
}

impl Given {
    fn write(&self, generation: u64, (at, heard): (u64, u64), from: f64, to: f64) {
        let turn = self.turn.load(Ordering::Relaxed);
        self.turn.store(turn + 1, Ordering::Relaxed);
        fence(Ordering::Release);
        self.generation.store(generation, Ordering::Relaxed);
        self.at.store(at, Ordering::Relaxed);
        self.heard.store(heard, Ordering::Relaxed);
        self.from.store(from.to_bits(), Ordering::Relaxed);
        self.to.store(to.to_bits(), Ordering::Relaxed);
        self.turn.store(turn + 2, Ordering::Release);
    }

    /// Generation, instants (given, heard), start and end; `None`: being written each time.
    fn read(&self) -> Option<(u64, (u64, u64), f64, f64)> {
        (0..100).find_map(|_| {
            let turn = self.turn.load(Ordering::Acquire);
            let read = |a: &AtomicU64| a.load(Ordering::Relaxed);
            let all = (read(&self.generation), (read(&self.at), read(&self.heard)), f64::from_bits(read(&self.from)), f64::from_bits(read(&self.to)));
            fence(Ordering::Acquire);
            (turn % 2 == 0 && self.turn.load(Ordering::Relaxed) == turn).then_some(all)
        })
    }
}

/// Where the interface is in what is heard, all in seconds of playback since the start of its
/// generation.
#[derive(Clone, Copy)]
struct Heard {
    generation: u64,
    at: Instant,
    place: f64,
}

/// The sound card does not ask for its buffers to the exact millisecond: a gap is made up for over
/// this time, unseen.
const MADE_UP: f64 = 0.25;
/// Beyond this lead of the sound, the position joins it at once.
const LOST: f64 = 0.05;
/// How far the position goes past the sound given: the card may be a little late, or the mix may have
/// missed its turn, and the sound then waits.
const PAST: f64 = 0.01;

/// The place in what is heard, `dt` after it was `was`: it goes on with the time, held by the last
/// buffer given (`from` a place `to` another, `ago`). It never goes back.
fn follow(was: f64, dt: f64, (from, to, ago): (f64, f64, f64)) -> f64 {
    let sound = (from + ago).min(to);
    let next = was + dt;
    let gap = sound - next;
    if gap > LOST {
        return sound;
    }
    (next + gap * (dt / MADE_UP).min(1.0)).min(to + PAST).max(was)
}

/// What the interface, the render thread and the audio thread share.
struct Shared {
    ring: Ring,
    playing: AtomicBool,
    /// Changes at every start, jump or speed change.
    generation: AtomicU64,
    /// Start (project samples) and speed (bits of an `f64`) of the current generation.
    from: AtomicI64,
    speed: AtomicU64,
    /// The last position given to the sound card, or where playback stopped, in project samples.
    position: AtomicI64,
    given: Given,
    /// Nothing is sent to the speakers: the playback goes on.
    silent: AtomicBool,
    /// The sound card is gone: it said so, or (its last sign, by the [`clock`]) it asks for nothing any more.
    lost: AtomicBool,
    asked: AtomicU64,
    quit: AtomicBool,
    /// Project to play: only the interface and the render thread touch it, never the audio thread.
    content: Mutex<(Arc<Project>, Arc<Runtime>)>,
    /// Peaks mixed since the last read by the interface (VU meters).
    levels: Mutex<Levels>,
}

impl Shared {
    fn new(channels: usize, project: Arc<Project>, rt: Arc<Runtime>) -> Shared {
        Shared {
            ring: Ring::new(channels),
            playing: AtomicBool::new(false),
            generation: AtomicU64::new(0),
            from: AtomicI64::new(0),
            speed: AtomicU64::new(1f64.to_bits()),
            position: AtomicI64::new(0),
            given: Given::default(),
            silent: AtomicBool::new(false),
            lost: AtomicBool::new(false),
            asked: AtomicU64::new(clock()),
            quit: AtomicBool::new(false),
            content: Mutex::new((project, rt)),
            levels: Mutex::new(Levels::default()),
        }
    }
}

pub struct Playback {
    shared: Arc<Shared>,
    stream: Option<cpal::Stream>,
    render: Option<JoinHandle<()>>,
    pub device: String,
    /// Fallback wall clock: (start instant, start position).
    wall: Option<(u64, i64)>,
    heard: Cell<Option<Heard>>,
    sample_rate: u32,
    /// Speed of the current playback (1 = normal, negative = reverse).
    speed: f64,
    /// When it started, by the [`clock`], and the last attempt at another sound card.
    since: u64,
    mended: Option<Instant>,
    /// Where playback started (Space brings the cursor back here, as in Vegas).
    pub started_at: Time,
}

impl Playback {
    pub fn new(project: Arc<Project>, rt: Arc<Runtime>) -> Playback {
        clock();
        let sample_rate = project.settings.sample_rate;
        let output = pick_output(sample_rate);
        let channels = output.as_ref().map_or(2, |(_, config, _)| config.channels as usize);
        let shared = Arc::new(Shared::new(channels, project, rt));
        let started = output.and_then(|(device, config, name)| {
            let device_rate = config.sample_rate;
            let stream = build_stream(&device, config, shared.clone())?;
            let worker = shared.clone();
            let render = std::thread::Builder::new()
                .name("rustyveg-audio-render".into())
                .spawn(move || render_loop(&worker, device_rate))
                .map_err(|e| e.to_string())?;
            Ok((stream, render, name))
        });
        let (stream, render, device) = match started {
            Ok((s, r, name)) => (Some(s), Some(r), name),
            Err(e) => (None, None, tr!("no audio output ({error}): silent playback", error = e)),
        };
        Playback { shared, stream, render, device, wall: None, heard: Cell::new(None), sample_rate, speed: 1.0, since: 0, mended: None, started_at: Time::ZERO }
    }

    pub fn is_playing(&self) -> bool {
        self.shared.playing.load(Ordering::Relaxed)
    }

    /// Speed of the current playback.
    pub fn speed(&self) -> f64 {
        self.speed
    }

    /// A sound card that is gone, or that was not there, is replaced by the one there is now: playback goes on from
    /// the same place.
    fn mend(&mut self, starts: bool) {
        let sh = &self.shared;
        let quiet = self.is_playing() && clock().saturating_sub(sh.asked.load(Ordering::Relaxed).max(self.since)) > SILENT;
        let lost = if self.stream.is_some() { sh.lost.load(Ordering::Relaxed) || quiet } else { starts };
        if !lost || self.mended.is_some_and(|t| t.elapsed() < AGAIN) {
            return;
        }
        let (place, playing) = (self.position(), self.is_playing());
        let (project, rt) = sh.content.lock().expect("audio content").clone();
        let mut new = Playback::new(project, rt);
        new.mended = Some(Instant::now());
        new.shared.generation.store(sh.generation.load(Ordering::Relaxed) + 1, Ordering::Relaxed);
        new.shared.silent.store(sh.silent.load(Ordering::Relaxed), Ordering::Relaxed);
        new.shared.position.store(place.to_samples(new.sample_rate), Ordering::Relaxed);
        if playing {
            new.shuttle(place, self.speed);
        }
        new.started_at = self.started_at;
        *self = new;
    }

    /// New project content (modified during playback: heard ~85 ms later).
    pub fn update(&mut self, project: Arc<Project>, rt: Arc<Runtime>) {
        self.mend(false);
        let rate = project.settings.sample_rate;
        {
            let mut content = self.shared.content.lock().expect("audio content");
            if Arc::ptr_eq(&content.0, &project) && Arc::ptr_eq(&content.1, &rt) {
                return;
            }
            *content = (project, rt);
        }
        // Other sample rate: the position in samples changes scale; we restart from the same instant.
        if rate != self.sample_rate {
            let (t, playing) = (self.position(), self.is_playing());
            self.sample_rate = rate;
            if playing {
                let started_at = self.started_at;
                self.shuttle(t, self.speed);
                self.started_at = started_at;
            }
        }
    }

    /// Playback at normal speed from `from`.
    pub fn play(&mut self, from: Time) {
        self.shuttle(from, 1.0);
        self.started_at = from;
    }

    /// Playback from `from` at speed `speed` (2 = twice as fast, −1 = reverse).
    pub fn shuttle(&mut self, from: Time, speed: f64) {
        self.mend(true);
        let pos = from.to_samples(self.sample_rate);
        if !self.is_playing() {
            self.started_at = from;
        }
        let sh = &self.shared;
        sh.from.store(pos, Ordering::Relaxed);
        sh.speed.store(speed.to_bits(), Ordering::Relaxed);
        sh.position.store(pos, Ordering::Relaxed);
        // The new generation publishes start and speed (Release); what was already in
        // the ring is discarded by the audio thread.
        sh.generation.fetch_add(1, Ordering::Release);
        sh.playing.store(true, Ordering::Release);
        (self.speed, self.since) = (speed, clock());
        self.wall = if self.stream.is_some() { None } else { Some((clock(), pos)) };
        if let Some(r) = &self.render {
            r.thread().unpark();
        }
    }

    pub fn stop(&mut self) {
        // It stays where it was seen.
        if self.is_playing() && self.wall.is_none() {
            self.shared.position.store(self.position().to_samples(self.sample_rate), Ordering::Relaxed);
        }
        self.shared.playing.store(false, Ordering::Release);
        self.wall = None;
    }

    /// Peaks (master and tracks) since the previous call, for the mixer's VU meters.
    pub fn take_levels(&self) -> Levels {
        self.shared.levels.lock().map(|mut l| std::mem::take(&mut *l)).unwrap_or_default()
    }

    /// Current playback position.
    pub fn position(&self) -> Time {
        let samples = match self.wall {
            Some((t0, p0)) => p0 + (clock().saturating_sub(t0) as f64 / 1e9 * self.sample_rate as f64 * self.speed) as i64,
            None if self.is_playing() => self.heard(),
            None => self.shared.position.load(Ordering::Relaxed),
        };
        Time::from_samples(samples, self.sample_rate)
    }

    /// The last buffer given to the sound card: where it starts, and when that is heard. `None`: nothing was
    /// given since the last start.
    pub fn sounding(&self) -> Option<Sounding> {
        let generation = self.shared.generation.load(Ordering::Relaxed);
        let (at, place) = match self.wall {
            Some((t0, p0)) => (t0, p0 as f64),
            None => self.shared.given.read().filter(|g| self.is_playing() && g.0 == generation).map(|g| (g.1.1, g.2))?,
        };
        Some(Sounding { place: place / f64::from(self.sample_rate), at: at as f64 / 1e9 })
    }

    /// Changes at every start, jump or speed change, and with the sound card.
    pub fn generation(&self) -> u64 {
        self.shared.generation.load(Ordering::Relaxed)
    }

    /// As if the sound card were unplugged.
    #[cfg(test)]
    pub fn lose(&self) {
        self.shared.lost.store(true, Ordering::Relaxed);
    }

    /// The speakers are silent (a microphone would hear them), but the playback goes on.
    pub fn silence(&self, silent: bool) {
        self.shared.silent.store(silent, Ordering::Relaxed);
    }

    /// The position of what is heard, in project samples.
    fn heard(&self) -> i64 {
        let sh = &self.shared;
        let (generation, now) = (sh.generation.load(Ordering::Relaxed), Instant::now());
        let start = sh.from.load(Ordering::Relaxed);
        // Samples of the project per second of playback.
        let pace = f64::from(self.sample_rate) * self.speed;
        let was = self.heard.get().filter(|h| h.generation == generation).unwrap_or(Heard { generation, at: now, place: 0.0 });
        let mut place = was.place;
        if let Some((_, (at, _), from, to)) = sh.given.read().filter(|g| g.0 == generation && pace != 0.0) {
            let played = |p: f64| (p - start as f64) / pace;
            let ago = clock().saturating_sub(at) as f64 / 1e9;
            place = follow(place, now.duration_since(was.at).as_secs_f64(), (played(from), played(to), ago));
        }
        self.heard.set(Some(Heard { generation, at: now, place }));
        start + (place * pace) as i64
    }
}

impl Drop for Playback {
    fn drop(&mut self) {
        self.shared.playing.store(false, Ordering::Release);
        self.shared.quit.store(true, Ordering::Release);
        if let Some(s) = &self.stream {
            let _ = s.pause();
        }
        if let Some(r) = self.render.take() {
            r.thread().unpark();
            let _ = r.join();
        }
    }
}

/// Output device and configuration: the project's rate if possible, otherwise the device's
/// (with resampling).
fn pick_output(project_rate: u32) -> Result<(cpal::Device, cpal::StreamConfig, String), String> {
    if crate::robot::is_on() || crate::film::is_wanted() || (cfg!(test) && std::env::var_os("RUSTYVEG_REAL_SOUND").is_none()) {
        return Err("robot".into());
    }
    let host = cpal::default_host();
    let device = host.default_output_device().ok_or(tr!("no output device"))?;
    let name = device.description().map(|d| d.name().to_string()).unwrap_or_else(|_| tr!("audio output").into());
    let default = device.default_output_config().map_err(|e| e.to_string())?;
    let config = device
        .supported_output_configs()
        .ok()
        .and_then(|mut it| {
            it.find(|c| c.sample_format() == cpal::SampleFormat::F32 && c.min_sample_rate() <= project_rate && project_rate <= c.max_sample_rate())
        })
        .map(|c| c.with_sample_rate(project_rate))
        .unwrap_or(default);
    let mut config = config.config();
    config.buffer_size = cpal::BufferSize::Default;
    let label = trn!("{name} — {rate} Hz, {n} channel", "{name} — {rate} Hz, {n} channels", config.channels, name = name, rate = config.sample_rate);
    Ok((device, config, label))
}

fn build_stream(device: &cpal::Device, config: cpal::StreamConfig, shared: Arc<Shared>) -> Result<cpal::Stream, String> {
    // Automated tests: we advance without sending anything to the speakers (read once here: the
    // audio thread itself allocates nothing).
    let mute = std::env::var_os("RUSTYVEG_MUTE").is_some();
    let mut offset = 0usize;
    let gone = shared.clone();
    let failed = move |e: cpal::Error| {
        // A few samples late, or the sound that now comes out elsewhere: it goes on.
        if !matches!(e.kind(), cpal::ErrorKind::Xrun | cpal::ErrorKind::DeviceChanged | cpal::ErrorKind::RealtimeDenied) {
            eprintln!("audio error: {e}");
            gone.lost.store(true, Ordering::Relaxed);
        }
    };
    // What it is given now waits for what it already has.
    let play = move |data: &mut [f32], info: &cpal::OutputCallbackInfo| {
        let when = info.timestamp();
        let ahead = when.playback.duration_since(when.callback).as_nanos() as u64;
        fill(data, &shared, &mut offset, mute, ahead);
    };
    let stream = device
        .build_output_stream::<f32, _, _>(config, play, failed, None)
        .map_err(|e| e.to_string())?;
    stream.play().map_err(|e| e.to_string())?;
    Ok(stream)
}

/// Fills the sound card buffer (audio thread): copies ready slices, nothing else.
/// `offset`: frames already read in the current slice; `ahead`: nanoseconds before its start is heard.
fn fill(data: &mut [f32], shared: &Shared, offset: &mut usize, mute: bool, ahead: u64) {
    data.fill(0.0);
    let now = clock();
    shared.asked.store(now, Ordering::Relaxed);
    if !shared.playing.load(Ordering::Acquire) {
        return;
    }
    let ring = &shared.ring;
    let ch = ring.channels;
    let generation = shared.generation.load(Ordering::Acquire);
    let frames = data.len() / ch;
    let mut done = 0;
    let mut first = None;
    let mut heard = None;
    while done < frames {
        let tail = ring.tail.load(Ordering::Relaxed);
        if tail == ring.head.load(Ordering::Acquire) {
            break; // nothing ready: the rest is silence
        }
        let slot = tail % SLOTS;
        if ring.generation[slot].load(Ordering::Relaxed) != generation {
            // Slice from before a jump or a speed change.
            *offset = 0;
            ring.tail.store(tail + 1, Ordering::Release);
            continue;
        }
        let n = (CHUNK - *offset).min(frames - done);
        let src = &ring.data[(slot * CHUNK + *offset) * ch..(slot * CHUNK + *offset + n) * ch];
        for (d, s) in data[done * ch..(done + n) * ch].iter_mut().zip(src) {
            *d = f32::from_bits(s.load(Ordering::Relaxed)).clamp(-1.0, 1.0);
        }
        let start = f64::from_bits(ring.start[slot].load(Ordering::Relaxed));
        let step = f64::from_bits(ring.step[slot].load(Ordering::Relaxed));
        first.get_or_insert(start + *offset as f64 * step);
        *offset += n;
        done += n;
        heard = Some(start + *offset as f64 * step);
        if *offset == CHUNK {
            *offset = 0;
            ring.tail.store(tail + 1, Ordering::Release);
        }
    }
    if mute || shared.silent.load(Ordering::Relaxed) {
        data.fill(0.0);
    }
    // No stale position if the interface has just restarted playback elsewhere.
    if let (Some(from), Some(to)) = (first, heard.filter(|_| shared.generation.load(Ordering::Acquire) == generation)) {
        shared.position.store(to.round() as i64, Ordering::Relaxed);
        shared.given.write(generation, (now, now + ahead), from, to);
    }
}

/// Render thread: keeps the ring full while playback lasts.
fn render_loop(shared: &Shared, device_rate: u32) {
    // A plug-in that is late is not waited for.
    rveg_audio::fx::listen();
    let ring = &shared.ring;
    let mut mixdown = Mixdown { renderer: AudioRenderer::of_the_editor(), ..Mixdown::default() };
    let mut chunk = vec![0.0f32; CHUNK * ring.channels];
    let mut generation = u64::MAX;
    let (mut pos, mut speed) = (0.0f64, 1.0f64);
    while !shared.quit.load(Ordering::Acquire) {
        if !shared.playing.load(Ordering::Acquire) {
            std::thread::park_timeout(Duration::from_millis(20));
            continue;
        }
        let g = shared.generation.load(Ordering::Acquire);
        if g != generation {
            generation = g;
            pos = shared.from.load(Ordering::Relaxed) as f64;
            speed = f64::from_bits(shared.speed.load(Ordering::Relaxed));
            mixdown.forget();
        }
        if !ring.has_room() {
            std::thread::park_timeout(Duration::from_millis(2));
            continue;
        }
        let (project, rt) = {
            let c = shared.content.lock().expect("audio content");
            (c.0.clone(), c.1.clone())
        };
        let step = speed * project.settings.sample_rate as f64 / device_rate as f64;
        let start = pos;
        let mut levels = Levels::default();
        mixdown.measured = speed == 1.0;
        mixdown.chunk(&project, &rt, &mut pos, step, speed.abs() <= MAX_AUDIBLE_SPEED, &mut chunk, ring.channels, &mut levels);
        if let Ok(mut l) = shared.levels.lock() {
            l.merge(&levels);
        }
        ring.push(&chunk, start, step, generation);
    }
}

/// Mixes the project at any fractional position, in both directions: keeps the
/// last rendered blocks (aligned on `BLOCK`) and interpolates between two samples.
#[derive(Default)]
struct Mixdown {
    renderer: AudioRenderer,
    /// The block that comes out of the mix.
    mix: AudioBuffer,
    /// (first sample, what the speakers there are play of it), the most recent last.
    blocks: Vec<(i64, AudioBuffer)>,
    /// Last rendered block: is the next one contiguous (effects without a cut)?
    last: Option<i64>,
    /// How loud it is since playback started; `measured`: it plays at its speed, forward.
    live: Option<Live>,
    measured: bool,
}

impl Mixdown {
    /// Forgets the rendered blocks (jump or speed change). A setting changed during
    /// playback, however, is heard from the next block: the kept blocks cover a few ms.
    fn forget(&mut self) {
        self.blocks.clear();
        self.last = None;
        self.live = None;
    }

    /// Sample `i` of what the speaker `ch`, of `speakers`, plays of the mix (silence before the start).
    fn sample(&mut self, project: &Project, rt: &Runtime, levels: &mut Levels, i: i64, (ch, speakers): (usize, usize)) -> f32 {
        if i < 0 {
            return 0.0;
        }
        let start = i.div_euclid(BLOCK as i64) * BLOCK as i64;
        let k = match self.blocks.iter().position(|(s, _)| *s == start) {
            Some(k) => k,
            None => {
                // Non-contiguous block (reverse, jump): effects restart from zero.
                if self.last != Some(start - BLOCK as i64) {
                    self.renderer.reset();
                }
                self.mix.resize(project.settings.channels, BLOCK);
                self.renderer.render(project, rt, start, &mut self.mix);
                levels.merge(&self.renderer.take_levels());
                if self.measured {
                    let (rate, channels) = (project.settings.sample_rate, self.mix.channels());
                    let live = self.live.take().filter(|l| l.fits(rate, channels)).unwrap_or_else(|| Live::new(rate, channels));
                    levels.loud = Some(self.live.insert(live).push(&self.mix));
                }
                self.last = Some(start);
                let mut heard = if self.blocks.len() >= 3 { self.blocks.remove(0).1 } else { AudioBuffer::default() };
                heard.resize(speakers, BLOCK);
                around::lay(&self.mix, &mut heard);
                self.blocks.push((start, heard));
                self.blocks.len() - 1
            }
        };
        self.blocks[k].1.channel(ch)[(i - start) as usize]
    }

    /// Fills `out` (interleaved frames over `out_channels`) from `pos`, which advances by `step`
    /// project samples per frame. Silent if `audible` is false (fast shuttle).
    #[allow(clippy::too_many_arguments)]
    fn chunk(&mut self, project: &Project, rt: &Runtime, pos: &mut f64, step: f64, audible: bool, out: &mut [f32], out_channels: usize, levels: &mut Levels) {
        self.renderer.scrub(step < 0.0);
        for frame in out.chunks_exact_mut(out_channels) {
            if audible {
                let i = pos.floor() as i64;
                let t = (*pos - i as f64) as f32;
                let mut at = |ch: usize| {
                    let a = self.sample(project, rt, levels, i, (ch, out_channels));
                    let b = self.sample(project, rt, levels, i + 1, (ch, out_channels));
                    a + (b - a) * t
                };
                frame.iter_mut().enumerate().for_each(|(ch, v)| *v = at(ch));
            } else {
                frame.fill(0.0);
            }
            *pos += step;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shared(channels: usize) -> Shared {
        let project = Arc::new(Project::new(Default::default()));
        let rt = Arc::new(Runtime::new(Arc::new(rveg_engine::Registry::builtin())));
        let sh = Shared::new(channels, project, rt);
        sh.playing.store(true, Ordering::Relaxed);
        sh.generation.store(1, Ordering::Relaxed);
        sh
    }

    #[test]
    fn audio_thread_copies_ready_chunks_and_drops_stale_ones() {
        let sh = shared(2);
        let mut offset = 0;
        let mut out = vec![1.0f32; 2 * 100];
        // Nothing ready: silence, position unchanged.
        fill(&mut out, &sh, &mut offset, false, 5_000_000);
        assert!(out.iter().all(|v| *v == 0.0));
        // A stale slice (generation 0) then a good one (generation 1), in reverse.
        sh.ring.push(&[0.9; CHUNK * 2], 0.0, 1.0, 0);
        sh.ring.push(&[0.25; CHUNK * 2], 1000.0, -2.0, 1);
        fill(&mut out, &sh, &mut offset, false, 5_000_000);
        assert!(out.iter().all(|v| *v == 0.25), "the stale chunk is dropped");
        assert_eq!(sh.position.load(Ordering::Relaxed), 1000 - 200, "reverse: the position goes back");
        assert_eq!(offset, 100);
        let (generation, (at, heard), from, to) = sh.given.read().unwrap();
        assert_eq!((generation, heard - at, from, to), (1, 5_000_000, 1000.0, 800.0));
        // The rest of the same slice, then nothing: silence beyond.
        let mut long = vec![1.0f32; 2 * 300];
        fill(&mut long, &sh, &mut offset, false, 5_000_000);
        assert!(long[..2 * (CHUNK - 100)].iter().all(|v| *v == 0.25));
        assert!(long[2 * (CHUNK - 100)..].iter().all(|v| *v == 0.0));
        assert_eq!(sh.ring.tail.load(Ordering::Relaxed), 2, "both chunks are given back to the ring");
        // Playback stopped: silence, even with ready slices.
        sh.ring.push(&[0.5; CHUNK * 2], 0.0, 1.0, 1);
        sh.playing.store(false, Ordering::Relaxed);
        fill(&mut out, &sh, &mut offset, false, 5_000_000);
        assert!(out.iter().all(|v| *v == 0.0));
    }

    /// Asks for the position at every refresh of a screen while a card takes buffers of 10 ms, `late` by
    /// so many ms each. Returns (time, place), in seconds.
    fn listened(refresh: f64, late: impl Fn(i64) -> f64) -> Vec<(f64, f64)> {
        let (mut place, mut out) = (0.0, Vec::new());
        for i in 0..(2.0 / refresh) as i64 {
            let t = i as f64 * refresh;
            let given = |k: i64| k as f64 * 0.01 + late(k) / 1000.0;
            if let Some(k) = (0..=(t * 100.0) as i64 + 1).rev().find(|k| given(*k) <= t) {
                place = follow(place, if i == 0 { 0.0 } else { refresh }, (k as f64 * 0.01, (k + 1) as f64 * 0.01, t - given(k)));
            }
            out.push((t, place));
        }
        out
    }

    #[test]
    fn the_position_goes_on_between_two_buffers() {
        for refresh in [1.0 / 60.0, 1.0 / 144.0, 1.0 / 240.0] {
            // A card that asks at uneven times, up to 3 ms late.
            let steps = listened(refresh, |k| ((k * 7919) % 31) as f64 / 10.0);
            for pair in steps.windows(2).filter(|p| p[0].0 > 0.5) {
                let pace = (pair[1].1 - pair[0].1) / refresh;
                assert!((0.97..1.03).contains(&pace), "{refresh}: {pace} at {}", pair[0].0);
            }
            assert!(steps.iter().all(|(t, p)| (t - p).abs() < 0.01), "it stays with the sound");
        }
        // The mix misses its turn for 0.3 s: the position waits for the sound, then goes on with it.
        let held = listened(1.0 / 240.0, |k| if k < 100 { 0.0 } else { 300.0 });
        assert!(held.windows(2).all(|p| p[1].1 >= p[0].1), "never back");
        let at = |t: f64| held[(t * 240.0) as usize].1;
        assert!(at(1.29) <= 1.0 + PAST + 1e-9 && (at(1.9) - 1.6).abs() < 0.01, "{} {}", at(1.29), at(1.9));
        // The sound is far ahead (the interface was stopped by something else): joined at once.
        assert_eq!(follow(1.0, 0.004, (1.5, 1.51, 0.002)), 1.502);
    }

    #[test]
    fn the_ring_never_overwrites_unread_chunks() {
        let sh = shared(1);
        for k in 0..SLOTS {
            assert!(sh.ring.has_room());
            sh.ring.push(&[k as f32; CHUNK], 0.0, 1.0, 1);
        }
        assert!(!sh.ring.has_room(), "ring full: rendering waits");
        let mut offset = 0;
        let mut out = vec![9.0f32; CHUNK];
        fill(&mut out, &sh, &mut offset, false, 5_000_000);
        assert!(sh.ring.has_room());
        assert!(out.iter().all(|v| *v == 0.0), "first chunk: zeros, untouched");
        fill(&mut out, &sh, &mut offset, false, 5_000_000);
        assert!(out.iter().all(|v| *v == 1.0), "second chunk, in order");
    }

    #[test]
    fn shuttle_mixes_forward_backward_and_fast() {
        let mut project = rveg_engine::demo::build();
        // Without effects (whose state depends on the playback direction), reverse is the forward mix flipped.
        project.master_fx.clear();
        project.audio_tracks.iter_mut().for_each(|t| t.fx.clear());
        let mut rt = Runtime::new(Arc::new(rveg_engine::Registry::builtin()));
        rt.sync(&project);
        let (ch, sr) = (project.settings.channels, project.settings.sample_rate);
        let start = sr as f64 * 1.5;
        let reference = rveg_engine::render_audio::render_audio(&project, &rt, Time::from_samples(start as i64, sr), Time::from_samples(start as i64 + 2 * CHUNK as i64, sr));
        assert!(reference.channel(0).iter().any(|v| v.abs() > 1e-3), "the demo has sound at 1.5 s");
        let run = |pos: f64, step: f64, audible: bool| {
            let mut out = vec![7.0; CHUNK * ch];
            let mut p = pos;
            Mixdown::default().chunk(&project, &rt, &mut p, step, audible, &mut out, ch, &mut Levels::default());
            (out, p)
        };

        // Forward, speed 1: the mix itself.
        let (fwd, end) = run(start, 1.0, true);
        assert_eq!(end, start + CHUNK as f64);
        for (f, frame) in fwd.chunks_exact(ch).enumerate() {
            assert!((frame[0] - reference.channel(0)[f]).abs() < 1e-5, "frame {f}");
        }
        // Reverse: the same samples, in the other direction.
        let (back, _) = run(start + (CHUNK - 1) as f64, -1.0, true);
        for f in 0..CHUNK {
            assert!((back[f * ch] - fwd[(CHUNK - 1 - f) * ch]).abs() < 1e-5, "frame {f} reversed");
        }
        // Twice as fast: every other sample.
        let (fast, _) = run(start, 2.0, true);
        for f in 0..CHUNK {
            assert!((fast[f * ch] - reference.channel(0)[2 * f]).abs() < 1e-5);
        }
        // Fast shuttle: muted, but the position advances.
        let (silent, end) = run(start, 8.0, false);
        assert!(silent.iter().all(|v| *v == 0.0));
        assert_eq!(end, start + 8.0 * CHUNK as f64);
        // Before the start of the project: silence.
        let (before, _) = run(-300.0, 1.0, true);
        assert!(before[..ch * 200].iter().all(|v| *v == 0.0));
    }

    #[test]
    fn how_loud_it_is_is_measured_from_where_playback_started() {
        let mut p = Project::new(Default::default());
        let tone = p.add_media("beep", rveg_engine::MediaSource::AudioGenerator { generator: rveg_core::PluginRef::new("rveg.gen.tone", rveg_core::params::values([("level", (-12.0).into()), ("length", 20.0.into())])) });
        let id = p.new_id();
        p.add_audio_track("A1").add(rveg_engine::AudioEvent::new(id, tone, Time::ZERO, Time::from_seconds(20.0)));
        let rt = Runtime::for_project(&p);
        let mut m = Mixdown::default();
        let play = |m: &mut Mixdown, from: f64, seconds: f64, speed: f64| {
            let (mut pos, mut loud) = (from * 48_000.0, None);
            let mut out = vec![0.0; CHUNK * 2];
            m.measured = speed == 1.0;
            for _ in 0..(seconds * 48_000.0) as usize / CHUNK {
                let mut levels = Levels::default();
                m.chunk(&p, &rt, &mut pos, speed, true, &mut out, 2, &mut levels);
                loud = levels.loud.or(loud);
            }
            loud
        };
        let heard = play(&mut m, 0.0, 4.0, 1.0).expect("measured");
        assert!((heard.seconds - 4.0).abs() < 0.15 && (heard.lately - heard.whole).abs() < 0.2, "{heard:?}");
        // The same as listening to those seconds.
        let whole = rveg_engine::loud::listen(&p, &rt, Time::ZERO, Time::from_seconds(4.0), &|_| true).unwrap().reading();
        assert!((heard.whole - whole.loudness).abs() < 0.2, "{heard:?}, {whole:?}");
        // Started again: from there. Faster or backward: not measured.
        m.forget();
        assert!((play(&mut m, 9.0, 1.0, 1.0).unwrap().seconds - 1.0).abs() < 0.15);
        m.forget();
        assert_eq!((play(&mut m, 9.0, 1.0, 2.0), play(&mut m, 9.0, 1.0, -1.0)), (None, None));
    }
}
