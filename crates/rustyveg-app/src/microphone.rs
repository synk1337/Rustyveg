//! A microphone: how loud it is, and what it hears, written in a file while the montage plays.
//!
//! Three threads, as for the sound that is played ([`crate::playback`]):
//! - the **interface** asks ([`Microphone::record`], [`Microphone::stop`]) and reads what there is to show; it
//!   never waits for the microphone, which may take seconds to answer (Bluetooth), or never do;
//! - the thread of the **microphone** opens it, looks at what comes in, and writes the file ([`rveg_audio::recording`]);
//! - the **audio** thread only puts what it is given in a ring ([`Inbox`]): no lock, no allocation.
//!
//! Where it stops working, what was said until then is kept.
//!
//! In a robot, in a capture and in the tests, no real microphone is ever opened: another one speaks in its place
//! ([`Source::Made`]).

use std::cell::Cell;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{ErrorKind, FromSample, SampleFormat, SizedSample};
use rveg_audio::recording::{Clock, Gaps, Sides, Writer, settle};
use rveg_core::tr;

use crate::playback::clock;

/// Seconds of sound that wait at most: a disk may be asleep.
const WAITING: usize = 4;
/// Buffers that wait at most.
const BUFFERS: usize = 1024;
/// The waveform of what is being said has one value for so many of these per second.
const PEAKS: u32 = 100;
/// A microphone that answers takes less than this.
const ANSWER: Duration = Duration::from_secs(6);
/// Nothing at all for that long: it is turned off.
const MUTED: Duration = Duration::from_millis(2500);

/// What goes wrong with a microphone.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Trouble {
    /// There is none.
    Absent,
    /// Windows does not let programs use it.
    Refused,
    Unplugged,
    /// Another program keeps it for itself.
    Busy,
    /// It does not answer.
    Mute,
    /// The file cannot be written.
    Disk(String),
    Other(String),
}

impl Trouble {
    pub fn text(&self) -> String {
        match self {
            Trouble::Absent => tr!("No microphone is plugged in").into(),
            Trouble::Refused => tr!("Windows does not let programs use the microphone").into(),
            Trouble::Unplugged => tr!("The microphone was unplugged").into(),
            Trouble::Busy => tr!("Another program keeps the microphone for itself").into(),
            Trouble::Mute => tr!("The microphone does not answer").into(),
            Trouble::Disk(e) => tr!("The recording cannot be written: {error}", error = e),
            Trouble::Other(e) => tr!("The microphone does not work: {error}", error = e),
        }
    }

    fn of(e: &cpal::Error) -> Trouble {
        let said = e.to_string();
        // The refusal of Windows has no kind of its own.
        if e.kind() == ErrorKind::PermissionDenied || said.contains("-2147024891") || said.contains("80070005") {
            return Trouble::Refused;
        }
        match e.kind() {
            ErrorKind::DeviceNotAvailable => Trouble::Unplugged,
            ErrorKind::DeviceBusy => Trouble::Busy,
            _ => Trouble::Other(said),
        }
    }
}

/// How it is written.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Shape {
    pub rate: u32,
    pub channels: usize,
}

/// What was recorded.
#[derive(Debug)]
pub struct Taken {
    pub path: PathBuf,
    pub rate: u32,
    pub frames: u64,
    /// When each of its samples was heard ([`clock`], in seconds).
    pub clock: Clock,
    /// It stopped by itself.
    pub broke: Option<Trouble>,
    /// Nothing at all was heard.
    pub silent: bool,
}

/// One that is made up: what is heard at an instant ([`clock`], in seconds), and what goes wrong with it.
#[derive(Clone)]
pub struct Made {
    pub shape: Shape,
    pub hear: Arc<dyn Fn(f64) -> f32 + Send + Sync>,
    /// How wrong its quartz is.
    pub quartz: f64,
    /// It is unplugged after this many seconds.
    pub unplugged: Option<f64>,
    /// It never works.
    pub trouble: Option<Trouble>,
}

impl Made {
    /// Somebody who speaks, more or less.
    pub fn voice() -> Made {
        let hear = |t: f64| {
            // Sentences, syllables, and the tone of a voice.
            let (sentence, word) = (t.rem_euclid(3.1) / 3.1, (t * 3.7).rem_euclid(1.0));
            let loud = if sentence < 0.72 { (word * std::f64::consts::PI).sin().powi(2) * (0.55 + 0.45 * (t * 1.9).sin()) } else { 0.004 };
            let tone = (1..=6).map(|k| (std::f64::consts::TAU * (138.0 + 9.0 * (t * 2.3).sin()) * f64::from(k) * t).sin() / f64::from(k)).sum::<f64>();
            (0.3 * loud * tone) as f32
        };
        Made { shape: Shape { rate: 48_000, channels: 1 }, hear: Arc::new(hear), quartz: 0.0, unplugged: None, trouble: None }
    }
}

#[derive(Clone)]
pub enum Source {
    /// The one of this name for the system; the default one if there is no name, or if it is not there.
    Real(Option<String>),
    Made(Made),
}

/// What there is to show.
#[derive(Default)]
struct Seen {
    /// The microphones there are: how the system calls them, and their name.
    list: Vec<(String, String)>,
    /// The name of this one, once it works.
    name: Option<String>,
    trouble: Option<Trouble>,
    shape: Option<Shape>,
    /// The loudest since the interface last looked.
    peak: f32,
    /// It has given nothing but zeros for a while.
    muted: bool,
    /// Under way: the loudest of each hundredth of a second, and when the first of them was heard.
    peaks: Vec<f32>,
    began: Option<f64>,
    taken: Option<Taken>,
}

enum Ask {
    Record(PathBuf),
    Stop,
    Forget,
    List,
}

/// Opened when it is made; it goes with it.
pub struct Microphone {
    asks: Sender<Ask>,
    seen: Arc<Mutex<Seen>>,
    asked: Instant,
    /// How loud it is shown, and when.
    shown: Cell<(f32, Instant)>,
}

fn held<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Microphone {
    pub fn open(source: Source) -> Microphone {
        let (asks, asked) = channel();
        let seen = Arc::new(Mutex::new(Seen::default()));
        let shared = seen.clone();
        // Never waited for: some never answer.
        let worker = std::thread::Builder::new().name("rustyveg-microphone".into()).spawn(move || work(source, &asked, &shared));
        if let Err(e) = worker {
            held(&seen).trouble = Some(Trouble::Other(e.to_string()));
        }
        Microphone { asks, seen, asked: Instant::now(), shown: Cell::new((0.0, Instant::now())) }
    }

    /// The microphones there are, looked for again if `again`.
    pub fn list(&self, again: bool) -> Vec<(String, String)> {
        if again {
            let _ = self.asks.send(Ask::List);
        }
        held(&self.seen).list.clone()
    }

    pub fn name(&self) -> Option<String> {
        held(&self.seen).name.clone()
    }

    /// It works: a recording can start.
    pub fn is_ready(&self) -> bool {
        let seen = held(&self.seen);
        seen.name.is_some() && seen.trouble.is_none()
    }

    pub fn trouble(&self) -> Option<Trouble> {
        let seen = held(&self.seen);
        seen.trouble.clone().or_else(|| (seen.name.is_none() && self.asked.elapsed() > ANSWER).then_some(Trouble::Mute))
    }

    /// It gives nothing but silence: a button on it, or in the system, turns it off.
    pub fn is_muted(&self) -> bool {
        held(&self.seen).muted
    }

    /// How loud it is, from 0 to 1 (full scale): it falls slowly, to be seen.
    pub fn level(&self) -> f32 {
        let peak = std::mem::take(&mut held(&self.seen).peak);
        let (was, when) = self.shown.get();
        // 24 dB a second.
        let level = peak.max(was * 10f32.powf(-1.2 * when.elapsed().as_secs_f32()));
        self.shown.set((level, Instant::now()));
        level
    }

    /// What it hears goes to the new file `path`, from now on.
    pub fn record(&self, path: &Path) {
        let _ = self.asks.send(Ask::Record(path.to_owned()));
    }

    /// The recording ends; it comes from [`Microphone::taken`].
    pub fn stop(&self) {
        let _ = self.asks.send(Ask::Stop);
    }

    /// The recording ends, and nothing is kept of it.
    pub fn forget(&self) {
        let _ = self.asks.send(Ask::Forget);
    }

    /// What was recorded, once.
    pub fn taken(&self) -> Option<Taken> {
        held(&self.seen).taken.take()
    }

    /// The waveform of what is being said, from its first sample on: `false` until there is one.
    pub fn hears(&self) -> bool {
        held(&self.seen).began.is_some()
    }

    /// It can be looked at from elsewhere.
    pub fn ear(&self) -> Ear {
        Ear(self.seen.clone())
    }
}

/// The waveform of what is being said.
pub struct Ear(Arc<Mutex<Seen>>);

impl Ear {
    /// The loudest between two instants ([`clock`], in seconds).
    pub fn loudest(&self, from: f64, to: f64) -> f32 {
        let seen = held(&self.0);
        let Some(began) = seen.began else { return 0.0 };
        let place = |t: f64| ((t - began) * f64::from(PEAKS)).max(0.0) as usize;
        let (a, b) = (place(from), place(to));
        seen.peaks.get(a..(b.max(a + 1)).min(seen.peaks.len())).map_or(0.0, |p| p.iter().copied().fold(0.0, f32::max))
    }
}

/// What the audio thread puts, and the thread of the microphone takes.
struct Inbox {
    /// Samples, bits of `f32`s.
    data: Box<[AtomicU32]>,
    /// Per buffer: samples in it, and the instant of the first one ([`clock`]).
    sizes: Box<[AtomicUsize]>,
    instants: Box<[AtomicU64]>,
    /// Samples and buffers put, then taken, since the start.
    put: AtomicUsize,
    head: AtomicUsize,
    taken: AtomicUsize,
    tail: AtomicUsize,
}

impl Inbox {
    fn new(shape: Shape) -> Inbox {
        Inbox {
            data: (0..shape.rate as usize * shape.channels * WAITING).map(|_| AtomicU32::new(0)).collect(),
            sizes: (0..BUFFERS).map(|_| AtomicUsize::new(0)).collect(),
            instants: (0..BUFFERS).map(|_| AtomicU64::new(0)).collect(),
            put: AtomicUsize::new(0),
            head: AtomicUsize::new(0),
            taken: AtomicUsize::new(0),
            tail: AtomicUsize::new(0),
        }
    }

    /// One buffer. Where there is no room, it is lost: the file will have a silence there.
    fn push(&self, at: u64, samples: impl ExactSizeIterator<Item = f32>) {
        let (put, head, n) = (self.put.load(Ordering::Relaxed), self.head.load(Ordering::Relaxed), samples.len());
        if put + n - self.taken.load(Ordering::Acquire) > self.data.len() || head - self.tail.load(Ordering::Acquire) >= BUFFERS {
            return;
        }
        for (i, v) in samples.enumerate() {
            self.data[(put + i) % self.data.len()].store(v.to_bits(), Ordering::Relaxed);
        }
        self.sizes[head % BUFFERS].store(n, Ordering::Relaxed);
        self.instants[head % BUFFERS].store(at, Ordering::Relaxed);
        self.put.store(put + n, Ordering::Relaxed);
        self.head.store(head + 1, Ordering::Release);
    }

    fn pop(&self) -> Option<(f64, Vec<f32>)> {
        let tail = self.tail.load(Ordering::Relaxed);
        if tail == self.head.load(Ordering::Acquire) {
            return None;
        }
        let (n, taken) = (self.sizes[tail % BUFFERS].load(Ordering::Relaxed), self.taken.load(Ordering::Relaxed));
        let at = self.instants[tail % BUFFERS].load(Ordering::Relaxed);
        let samples = (taken..taken + n).map(|i| f32::from_bits(self.data[i % self.data.len()].load(Ordering::Relaxed))).collect();
        self.taken.store(taken + n, Ordering::Release);
        self.tail.store(tail + 1, Ordering::Release);
        Some((at as f64 / 1e9, samples))
    }
}

/// A microphone that works, whatever it is.
struct Open {
    name: String,
    shape: Shape,
    inbox: Arc<Inbox>,
    /// What goes wrong once it works.
    broke: Arc<Mutex<Option<Trouble>>>,
    _stream: Stream,
}

enum Stream {
    Real(#[allow(dead_code)] cpal::Stream),
    Made(Arc<AtomicBool>),
}

impl Drop for Stream {
    fn drop(&mut self) {
        if let Stream::Made(quit) = self {
            quit.store(true, Ordering::Relaxed);
        }
    }
}

fn listed() -> Vec<(String, String)> {
    let host = cpal::default_host();
    let name = |d: cpal::Device| Some((d.id().ok()?.to_string(), d.description().ok()?.name().to_owned()));
    host.input_devices().map(|all| all.filter_map(name).collect()).unwrap_or_default()
}

fn open_wanted(wanted: Option<&str>) -> Result<Open, Trouble> {
    let host = cpal::default_host();
    let chosen = wanted.and_then(|w| w.parse().ok()).and_then(|id| host.device_by_id(&id));
    let device = chosen.or_else(|| host.default_input_device()).or_else(|| host.input_devices().ok()?.next()).ok_or(Trouble::Absent)?;
    let config = device.default_input_config().map_err(|e| Trouble::of(&e))?;
    open_real(&device, &config)
}

fn open_real(device: &cpal::Device, config: &cpal::SupportedStreamConfig) -> Result<Open, Trouble> {
    let shape = Shape { rate: config.sample_rate(), channels: usize::from(config.channels()).max(1) };
    let format = config.sample_format();
    let mut wished = config.config();
    // How much the system keeps for us if we are late; what it gives comes as soon as ever.
    wished.buffer_size = cpal::BufferSize::Fixed(shape.rate / 5);
    let (inbox, broke) = (Arc::new(Inbox::new(shape)), Arc::new(Mutex::new(None)));
    let build = |config: cpal::StreamConfig| {
        let (to, trouble) = (inbox.clone(), broke.clone());
        let failed = move |e: cpal::Error| {
            // A few samples lost, or another device in its place: it goes on.
            if !matches!(e.kind(), ErrorKind::Xrun | ErrorKind::DeviceChanged | ErrorKind::RealtimeDenied) {
                held(&trouble).get_or_insert(Trouble::of(&e));
            }
        };
        fn listen<T: SizedSample>(device: &cpal::Device, config: cpal::StreamConfig, to: Arc<Inbox>, failed: impl FnMut(cpal::Error) + Send + 'static) -> Result<cpal::Stream, cpal::Error>
        where
            f32: FromSample<T>,
        {
            let hear = move |data: &[T], info: &cpal::InputCallbackInfo| {
                let when = info.timestamp();
                let ago = when.callback.duration_since(when.capture).as_nanos() as u64;
                to.push(clock().saturating_sub(ago), data.iter().map(|v| f32::from_sample_(*v)));
            };
            device.build_input_stream::<T, _, _>(config, hear, failed, None)
        }
        match format {
            SampleFormat::F64 => listen::<f64>(device, config, to, failed),
            SampleFormat::I16 => listen::<i16>(device, config, to, failed),
            SampleFormat::I24 => listen::<cpal::I24>(device, config, to, failed),
            SampleFormat::I32 => listen::<i32>(device, config, to, failed),
            SampleFormat::U8 => listen::<u8>(device, config, to, failed),
            _ => listen::<f32>(device, config, to, failed),
        }
    };
    let usual = cpal::StreamConfig { buffer_size: cpal::BufferSize::Default, ..wished };
    let stream = build(wished).or_else(|e| if e.kind() == ErrorKind::UnsupportedConfig { build(usual) } else { Err(e) }).map_err(|e| Trouble::of(&e))?;
    stream.play().map_err(|e| Trouble::of(&e))?;
    let name = device.description().map_or_else(|_| tr!("Microphone").to_owned(), |d| d.name().to_owned());
    Ok(Open { name, shape, inbox, broke, _stream: Stream::Real(stream) })
}

/// It gives a buffer every 10 ms, as a real one.
fn open_made(made: Made) -> Result<Open, Trouble> {
    if let Some(t) = &made.trouble {
        return Err(t.clone());
    }
    let (inbox, broke, quit) = (Arc::new(Inbox::new(made.shape)), Arc::new(Mutex::new(None)), Arc::new(AtomicBool::new(false)));
    let (to, trouble, over, shape) = (inbox.clone(), broke.clone(), quit.clone(), made.shape);
    let speak = move || {
        let start = clock() as f64 / 1e9;
        let n = (shape.rate / 100) as usize;
        let at = |i: usize| start + i as f64 * (1.0 + made.quartz) / f64::from(shape.rate);
        let mut sent = 0;
        while !over.load(Ordering::Relaxed) {
            let now = clock() as f64 / 1e9;
            if made.unplugged.is_some_and(|s| now - start > s) {
                *held(&trouble) = Some(Trouble::Unplugged);
                return;
            }
            while at(sent + n) < now {
                let samples: Vec<f32> = (sent..sent + n).flat_map(|i| std::iter::repeat_n((made.hear)(at(i)), shape.channels)).collect();
                to.push((at(sent) * 1e9) as u64, samples.into_iter());
                sent += n;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    };
    std::thread::Builder::new().name("rustyveg-made-voice".into()).spawn(speak).map_err(|e| Trouble::Other(e.to_string()))?;
    Ok(Open { name: tr!("Microphone").into(), shape, inbox, broke, _stream: Stream::Made(quit) })
}

/// The file under way.
struct Under {
    writer: Writer,
    gaps: Gaps,
    clock: Clock,
    sides: Sides,
    loudest: f32,
    /// The peak being measured: frames in it, and how loud.
    peak: (u32, f32),
    trouble: Option<Trouble>,
    /// Its folder was made for it.
    folder: Option<PathBuf>,
}

impl Under {
    fn new(path: &Path, shape: Shape) -> Result<Under, Trouble> {
        let folder = path.parent().filter(|f| !f.exists()).map(Path::to_owned);
        let made = path.parent().map_or(Ok(()), std::fs::create_dir_all).and_then(|()| Writer::create(path, shape.rate, shape.channels));
        let writer = made.map_err(|e| Trouble::Disk(e.to_string()))?;
        Ok(Under { writer, gaps: Gaps::new(shape.rate, shape.channels), clock: Clock::default(), sides: Sides::new(shape.channels), loudest: 0.0, peak: (0, 0.0), trouble: None, folder })
    }

    fn hear(&mut self, at: f64, samples: Vec<f32>, shape: Shape, seen: &Mutex<Seen>) {
        self.write(|gaps, give| gaps.push(at, samples, give), shape, seen);
    }

    fn write(&mut self, what: impl FnOnce(&mut Gaps, &mut dyn FnMut(f64, &[f32])), shape: Shape, seen: &Mutex<Seen>) {
        let Under { writer, gaps, clock, sides, loudest, peak, trouble, .. } = self;
        let mut give = |at: f64, samples: &[f32]| {
            clock.note(writer.frames() as f64, at);
            sides.hear(samples);
            let mut seen = held(seen);
            seen.began.get_or_insert(at);
            for frame in samples.chunks_exact(shape.channels) {
                peak.1 = frame.iter().fold(peak.1, |m, v| m.max(v.abs()));
                peak.0 += 1;
                if peak.0 >= shape.rate / PEAKS {
                    *loudest = loudest.max(peak.1);
                    seen.peaks.push(peak.1);
                    *peak = (0, 0.0);
                }
            }
            drop(seen);
            if trouble.is_none() {
                *trouble = writer.write(samples).err().map(|e| Trouble::Disk(e.to_string()));
            }
        };
        what(gaps, &mut give);
        if self.writer.is_full() {
            self.trouble.get_or_insert(Trouble::Disk(tr!("the file has reached 4 GB").into()));
        }
    }

    fn end(mut self, shape: Shape, broke: Option<Trouble>, seen: &Mutex<Seen>) -> Taken {
        self.write(|gaps, give| gaps.end(give), shape, seen);
        let (frames, only) = (self.writer.frames(), self.sides.only());
        let mut broke = broke.or(self.trouble);
        let path = match self.writer.finish() {
            Ok(path) => path,
            Err(e) => {
                broke.get_or_insert(Trouble::Disk(e.to_string()));
                PathBuf::new()
            }
        };
        if let Some(only) = only {
            // It stays as it is if that cannot be done: it can be heard all the same.
            let _ = settle(&path, only);
        }
        Taken { path, rate: shape.rate, frames, clock: self.clock, broke, silent: self.loudest == 0.0 }
    }
}

/// The thread of the microphone.
fn work(source: Source, asks: &Receiver<Ask>, seen: &Mutex<Seen>) {
    let real = matches!(source, Source::Real(_));
    let list = move || if real { listed() } else { vec![("made".to_owned(), tr!("Microphone").to_owned())] };
    held(seen).list = list();
    let opened = match source {
        Source::Real(wanted) => open_wanted(wanted.as_deref()),
        Source::Made(made) => open_made(made),
    };
    let mut mic = match opened {
        Ok(mic) => {
            let mut s = held(seen);
            (s.name, s.shape) = (Some(mic.name.clone()), Some(mic.shape));
            Some(mic)
        }
        Err(e) => {
            held(seen).trouble = Some(e);
            None
        }
    };
    let mut under: Option<(Under, Shape)> = None;
    let mut heard = Instant::now();
    let finish = |under: &mut Option<(Under, Shape)>, broke: Option<Trouble>| {
        if let Some((u, shape)) = under.take() {
            let taken = u.end(shape, broke, seen);
            let mut s = held(seen);
            (s.taken, s.began) = (Some(taken), None);
            s.peaks.clear();
        }
    };
    loop {
        match asks.recv_timeout(Duration::from_millis(8)) {
            Ok(Ask::List) => held(seen).list = list(),
            Ok(Ask::Record(path)) => {
                finish(&mut under, None);
                let start = mic.as_ref().map_or(Err(Trouble::Absent), |m| Under::new(&path, m.shape).map(|u| (u, m.shape)));
                match start {
                    Ok(u) => under = Some(u),
                    Err(e) => held(seen).taken = Some(Taken { path: PathBuf::new(), rate: 1, frames: 0, clock: Clock::default(), broke: Some(e), silent: true }),
                }
            }
            Ok(Ask::Stop) => {
                // What was said until now is still on its way.
                if let Some((m, u)) = mic.as_ref().zip(under.as_mut()) {
                    let until = clock() as f64 / 1e9;
                    let limit = Instant::now() + Duration::from_millis(400);
                    while Instant::now() < limit && held(&m.broke).is_none() {
                        match m.inbox.pop() {
                            Some((at, samples)) => {
                                u.0.hear(at, samples, u.1, seen);
                                if at > until {
                                    break;
                                }
                            }
                            None => std::thread::sleep(Duration::from_millis(4)),
                        }
                    }
                }
                finish(&mut under, None);
            }
            Ok(Ask::Forget) => {
                if let Some((u, _)) = under.take() {
                    let _ = u.writer.finish().and_then(std::fs::remove_file);
                    // Only if nothing else is in it.
                    let _ = u.folder.map(std::fs::remove_dir);
                }
                let mut s = held(seen);
                (s.taken, s.began) = (None, None);
                s.peaks.clear();
            }
            Err(RecvTimeoutError::Timeout) => {}
            // The interface has closed it: what was being said is not lost.
            Err(RecvTimeoutError::Disconnected) => {
                finish(&mut under, None);
                return;
            }
        }
        let Some(m) = &mic else { continue };
        while let Some((at, samples)) = m.inbox.pop() {
            let peak = samples.iter().fold(0f32, |m, v| m.max(v.abs()));
            if peak > 0.0 {
                heard = Instant::now();
            }
            {
                let mut s = held(seen);
                s.peak = s.peak.max(peak);
                s.muted = heard.elapsed() > MUTED;
            }
            if let Some((u, shape)) = &mut under {
                u.hear(at, samples, *shape, seen);
            }
        }
        let broke = held(&m.broke).take();
        if let Some(e) = broke {
            held(seen).trouble = Some(e.clone());
            finish(&mut under, Some(e));
            mic = None;
        } else if let Some(e) = under.as_ref().and_then(|u| u.0.trouble.clone()) {
            finish(&mut under, Some(e));
        }
    }
}

#[cfg(test)]
mod tests {
    /// What the sound card plays comes back, as if a microphone had heard it: it is where it was played. A very low
    /// hiss; what comes back stays in memory. To be run alone, with `RUSTYVEG_REAL_SOUND=1`.
    #[test]
    #[ignore]
    fn what_the_sound_card_plays_comes_back_in_its_place() {
        use rveg_core::Time;
        use rveg_engine::{AudioEvent, MediaSource, Project, Runtime};

        assert!(std::env::var_os("RUSTYVEG_REAL_SOUND").is_some());
        // A hiss that never repeats, 55 dB under what is loud.
        let mut x = 1u64;
        let hiss: Vec<f32> = std::iter::repeat_with(|| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            ((x >> 40) as f32 / (1 << 24) as f32 - 0.5) * 0.4
        })
        .take(48_000 * 12)
        .collect();
        let file = std::env::temp_dir().join(format!("rustyveg-hiss-{}.wav", std::process::id()));
        std::fs::write(&file, rveg_audio::wav::encode_wav16(&rveg_audio::AudioBuffer::from_channels(vec![hiss.clone()]), 48_000)).unwrap();
        let mut p = Project::default();
        let media = p.add_media("hiss", MediaSource::File { path: file.clone() });
        let id = p.new_id();
        p.add_audio_track("Hiss").add(AudioEvent { gain_db: -40.0, ..AudioEvent::new(id, media, Time::ZERO, Time::from_seconds(12.0)) });
        let rt = Arc::new(Runtime::for_project(&p));
        let p = Arc::new(p);
        let mut playback = crate::playback::Playback::new(p.clone(), rt.clone());
        let device = cpal::default_host().default_output_device().expect("a sound card");
        let mic = open_real(&device, &device.default_output_config().unwrap()).expect("it can be listened to");
        println!("{:?}", mic.shape);
        playback.play(Time::from_seconds(1.0));
        let (mut heard, mut played, mut own) = (Clock::default(), Clock::default(), Vec::new());
        let start = Instant::now();
        while start.elapsed().as_secs_f64() < 6.0 {
            playback.sounding().iter().for_each(|s| played.note(s.place, s.at));
            while let Some((at, samples)) = mic.inbox.pop() {
                heard.note(own.len() as f64, at);
                own.extend(samples.chunks_exact(mic.shape.channels).map(|c| c[0]));
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        let (played, heard) = (played.line(1.0).unwrap(), heard.line(1.0 / f64::from(mic.shape.rate)).unwrap());
        let sample = |t: f64| {
            let i = heard.count(t).max(0.0);
            let (a, b) = (own.get(i as usize).copied().unwrap_or(0.0), own.get(i as usize + 1).copied().unwrap_or(0.0));
            f64::from(a) + f64::from(b - a) * i.fract()
        };
        let mut late = Vec::new();
        for place in [2.0, 3.5, 5.0] {
            let from = (place * 48_000.0) as usize;
            let like = |shift: i64| (0..24_000).map(|k| f64::from(hiss[from + k]) * sample(played.at((from + k) as f64 / 48_000.0) + shift as f64 / 48_000.0)).sum::<f64>();
            let all: Vec<(i64, f64)> = (-4800..4800).map(|s| (s, like(s))).collect();
            let best = all.iter().copied().max_by(|a, b| a.1.total_cmp(&b.1)).unwrap();
            let usual = (all.iter().map(|a| a.1 * a.1).sum::<f64>() / all.len() as f64).sqrt();
            println!("at {place} s: {:.2} ms late ({:.0} times the rest)", best.0 as f64 / 48.0, best.1 / usual);
            // Something else may be playing on this computer.
            if best.1 > 8.0 * usual {
                late.push(best.0 as f64 / 48.0);
            }
        }
        // The card goes away: the one there is goes on from there.
        let (was, before) = (playback.position(), playback.generation());
        playback.lose();
        playback.update(p, rt);
        std::thread::sleep(Duration::from_millis(500));
        println!("{} → {} s, {}", was.seconds(), playback.position().seconds(), playback.device);
        assert!(playback.generation() > before && playback.position() > was && playback.sounding().is_some());
        let _ = std::fs::remove_file(file);
        // It is listened to before the last buffer of the card, about 10 ms sooner than it is heard.
        assert!(!late.is_empty() && late.iter().all(|l| l.abs() < 12.0), "{late:?}");
    }

    use super::*;
    use rveg_audio::wav::decode_wav;

    fn folder(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("rustyveg-microphone-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    fn wait<T>(mut what: impl FnMut() -> Option<T>) -> T {
        let limit = Instant::now() + Duration::from_secs(20);
        loop {
            if let Some(t) = what() {
                return t;
            }
            assert!(Instant::now() < limit, "nothing came");
            std::thread::sleep(Duration::from_millis(3));
        }
    }

    /// A click every half second of the clock.
    fn clicks() -> Made {
        Made { hear: Arc::new(|t: f64| if t.rem_euclid(0.5) < 0.002 { 0.5 } else { 0.01 }), ..Made::voice() }
    }

    fn ready(m: &Microphone) {
        wait(|| m.is_ready().then_some(()));
    }

    #[test]
    fn what_is_said_is_where_it_was_said() {
        let dir = folder("said");
        for (channels, quartz) in [(1, 0.0), (2, 3e-4)] {
            let m = Microphone::open(Source::Made(Made { shape: Shape { rate: 44_100, channels }, quartz, ..clicks() }));
            ready(&m);
            assert_eq!(m.list(false).len(), 1);
            let path = dir.join("Recordings").join(format!("Voice {channels}.wav"));
            m.record(&path);
            std::thread::sleep(Duration::from_millis(1300));
            assert!(m.level() > 0.3, "it is heard meanwhile");
            let now = clock() as f64 / 1e9;
            assert!(m.hears() && m.ear().loudest(now - 0.9, now - 0.1) > 0.4 && m.ear().loudest(now + 1.0, now + 2.0) == 0.0);
            m.stop();
            let taken = wait(|| m.taken());
            assert!(taken.broke.is_none() && !taken.silent && !m.hears());
            let clip = decode_wav(&std::fs::read(&taken.path).unwrap()).unwrap();
            assert_eq!((clip.sample_rate, clip.data.channels(), clip.data.frames() as u64), (44_100, 1, taken.frames), "the same on both sides: mono");
            let line = taken.clock.line(1.0 / 44_100.0).unwrap();
            let sound = clip.data.channel(0);
            let starts: Vec<usize> = (1..sound.len()).filter(|i| sound[*i] > 0.4 && sound[*i - 1] < 0.4).collect();
            assert!((2..=3).contains(&starts.len()), "{starts:?}");
            for i in starts {
                let at = line.at(i as f64);
                let wrong = at - (at * 2.0).round() / 2.0;
                assert!(wrong.abs() < 0.0005, "{channels}: {wrong}");
            }
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_microphone_that_fails_loses_nothing() {
        let dir = folder("fails");
        // Unplugged: what was said is there.
        let m = Microphone::open(Source::Made(Made { unplugged: Some(0.6), ..clicks() }));
        ready(&m);
        m.record(&dir.join("a.wav"));
        let taken = wait(|| m.taken());
        assert_eq!((taken.broke.clone(), m.trouble()), (Some(Trouble::Unplugged), Some(Trouble::Unplugged)));
        assert!(taken.frames > 15_000 && decode_wav(&std::fs::read(&taken.path).unwrap()).unwrap().data.frames() as u64 == taken.frames);
        // Asked again: it says so, and nothing is written.
        m.record(&dir.join("b.wav"));
        assert_eq!(wait(|| m.taken()).broke, Some(Trouble::Absent));
        // It never worked.
        let m = Microphone::open(Source::Made(Made { trouble: Some(Trouble::Refused), ..clicks() }));
        assert_eq!(wait(|| m.trouble()), Trouble::Refused);
        assert!(!m.is_ready());
        // Turned off: that is told, and a recording knows it.
        let m = Microphone::open(Source::Made(Made { hear: Arc::new(|_| 0.0), ..clicks() }));
        ready(&m);
        m.record(&dir.join("c.wav"));
        wait(|| m.is_muted().then_some(()));
        m.stop();
        assert!(wait(|| m.taken()).silent);
        // There is a file already: it stays as it is. A folder that cannot be made is told too.
        m.record(&dir.join("a.wav"));
        assert!(matches!(wait(|| m.taken()).broke, Some(Trouble::Disk(_))));
        m.record(&dir.join("a.wav").join("d.wav"));
        assert!(matches!(wait(|| m.taken()).broke, Some(Trouble::Disk(_))));
        // Forgotten: no file is left.
        m.record(&dir.join("e.wav"));
        wait(|| dir.join("e.wav").exists().then_some(()));
        m.forget();
        wait(|| (!dir.join("e.wav").exists()).then_some(()));
        // Closed while it records: what was said is there.
        m.record(&dir.join("f.wav"));
        wait(|| dir.join("f.wav").exists().then_some(()));
        std::thread::sleep(Duration::from_millis(300));
        drop(m);
        wait(|| (std::fs::metadata(dir.join("f.wav")).unwrap().len() > 20_000).then_some(()));
        std::thread::sleep(Duration::from_millis(100));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_ring_that_is_full_loses_what_comes() {
        let inbox = Inbox::new(Shape { rate: 100, channels: 1 });
        (0..50).for_each(|k| inbox.push(k, (0..10u16).map(|i| f32::from(k as u16 * 10 + i))));
        let all: Vec<_> = std::iter::from_fn(|| inbox.pop()).collect();
        assert_eq!((all.len(), all[39].1[9]), (40, 399.0));
        inbox.push(7_000_000_000, [1.0, 2.0].into_iter());
        assert_eq!(inbox.pop(), Some((7.0, vec![1.0, 2.0])));
        assert_eq!(inbox.pop(), None);
    }
}
