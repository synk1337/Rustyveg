//! The program of a plug-in: the editor starts itself again with the library of one, which is loaded there
//! and nowhere else. It answers until the editor closes its end of the pipe.
//!
//! The first thread does all that plug-ins ask of the thread of the windows: they are made, set and described
//! there, and their timers run. Each one at work has a thread for its sound, always the same.

use std::collections::HashMap;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use rveg_core::program;

use crate::pump::Pump;
use crate::wire::{Answer, Ask, Block, Card, Format, Message, Sound, hear, play, say};
use crate::wiring::MOST;
use crate::{clap_host, toy, vst3_host};

/// How the editor starts itself for a plug-in: this, its version, and the library.
pub(crate) const FLAG: &str = "--plug-in";
pub(crate) const VERSION: &str = env!("CARGO_PKG_VERSION");

/// A list longer than that is a slider.
const MOST_CHOICES: u32 = 256;

/// To be called before anything else in `main`: when the program was started for a plug-in, it is its own
/// until the end.
pub fn serve_if_asked() {
    let mut args = std::env::args_os().skip(1);
    if args.next().is_none_or(|a| a != FLAG) {
        return;
    }
    let same = args.next().is_some_and(|a| a == VERSION);
    let path = args.next().map(PathBuf::from).unwrap_or_default();
    program::settle();
    if let Ok(back) = program::way_back() {
        let back = Arc::new(Back { to: Mutex::new((back, Vec::new())) });
        // Its file was replaced while the editor was open.
        let library = if same { open(&path) } else { Err(format!("the editor on the disk is version {VERSION}")) };
        match library {
            Ok((format, library)) => {
                back.say(0, &Answer::Ready(format));
                serve(library, back);
            }
            Err(why) => back.say(0, &Answer::Failed(why)),
        }
    }
    program::leave(0)
}

/// A library of plug-ins, loaded.
pub trait Library {
    fn list(&self) -> Vec<Card>;
    fn create(&self, key: &str) -> Result<Box<dyn Plugin>, String>;
}

/// A plug-in; everything here is asked on the first thread.
pub trait Plugin {
    fn describe(&self) -> Card;
    fn text(&self, setting: u32, value: f64) -> Option<String>;
    fn value(&self, setting: u32, text: &str) -> Option<f64>;
    /// How many channels its main input and its main output have, once asked for two.
    fn channels(&mut self) -> Result<(usize, usize), String>;
    /// Ready for the sound, with these values. `only`: the one channel of the project it is there for.
    fn start(&mut self, sound: Sound, only: Option<usize>, values: &[(u32, f64)]) -> Result<Box<dyn Player>, String>;
    /// Stops, and starts again from nothing: its player has been paused.
    fn renew(&mut self) -> Result<(), String>;
    /// Its timers, and what it asked to be called for. `true`: it asks to be started again.
    fn tend(&mut self) -> bool;
    /// How long it may be left alone.
    fn rest(&self) -> Duration;
}

/// What a plug-in does with the sound, on the thread of the sound.
pub trait Player: Send {
    /// The samples `at..at + n` of the block go through it.
    fn play(&mut self, block: &mut Block, at: usize, n: usize) -> Result<(), String>;
    /// Forgets what it heard. `false`: it can only be started again ([`Plugin::renew`]).
    fn forget(&mut self) -> bool;
    /// Before it is started again, or ended.
    fn pause(&mut self);
    /// By how many samples it is late.
    fn late(&self) -> u32;
}

/// What a plug-in and its player both know.
#[derive(Default)]
pub struct State {
    /// By how many samples it is late.
    pub late: AtomicU32,
    /// It can no longer be given a sound.
    pub broken: AtomicBool,
}

impl State {
    pub fn check(&self) -> Result<(), String> {
        if self.broken.load(Ordering::Acquire) { Err("it did not start again".into()) } else { Ok(()) }
    }
}

fn open(path: &Path) -> Result<(Format, Box<dyn Library>), String> {
    let format = match path.extension().map(|e| e.to_ascii_lowercase()) {
        Some(e) if e == "clap" => Format::Clap,
        Some(e) if e == "vst3" => Format::Vst3,
        _ => return Err("not a plug-in".into()),
    };
    let toy = toy::asked(path);
    Ok((format, match format {
        Format::Clap => Box::new(clap_host::Library::open(path, toy)?),
        Format::Vst3 => Box::new(vst3_host::Library::open(path, toy)?),
    }))
}

/// The way back to the editor, of all the threads.
struct Back {
    to: Mutex<(std::fs::File, Vec<u8>)>,
}

impl Back {
    fn say(&self, number: u64, answer: &Answer) {
        let (to, room) = &mut *lock(&self.to);
        // Closed, the reader sees it too, and the program ends.
        let _ = say(to, room, number, answer);
    }

    fn play(&self, block: &Block) {
        let (to, room) = &mut *lock(&self.to);
        let _ = play(to, room, block);
    }
}

pub fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// What the first thread has to do.
enum Task {
    Ask(u64, Ask),
    /// The players of a voice, paused, to be started again; then they go back.
    Renew(u32, Sender<()>),
    /// The thread of a voice is over: its plug-ins may go.
    Ended(u32),
}

/// What the thread of a voice has to do.
enum Work {
    Block(Block),
    /// To pause its players, for them to be started again.
    Renew,
}

/// A plug-in at work: as many as it takes for all the channels.
struct Voice {
    plugins: Vec<Box<dyn Plugin>>,
    /// `None`: it is ending.
    work: Option<Sender<Work>>,
}

type Works = Arc<Mutex<HashMap<u32, Sender<Work>>>>;

fn serve(library: Box<dyn Library>, back: Arc<Back>) {
    let pump = Pump::new();
    let (tasks, to_do) = channel();
    let works = Works::default();
    let (seen, wake, first) = (works.clone(), pump.waker(), tasks.clone());
    let reader = std::thread::Builder::new().name("requests".into()).spawn(move || {
        let (mut from, mut room) = (io::stdin().lock(), Vec::new());
        loop {
            match hear::<Ask>(&mut from, &mut room) {
                Ok(Message::Words(number, ask)) => {
                    let _ = first.send(Task::Ask(number, ask));
                    wake.wake();
                }
                Ok(Message::Block(block)) => {
                    if let Some(work) = lock(&seen).get(&block.voice) {
                        let _ = work.send(Work::Block(block));
                    }
                }
                // The editor closed, or was closed: nobody waits for an answer any more.
                Err(_) => program::leave(0),
            }
        }
    });
    if reader.is_err() {
        return;
    }
    let mut desk = Desk { library, back, pump, tasks, works, voices: HashMap::new(), models: HashMap::new() };
    loop {
        desk.work(&to_do);
        let all = desk.voices.values_mut().flat_map(|v| &mut v.plugins).chain(desk.models.values_mut());
        let rest = all.map(|p| p.rest()).min().unwrap_or(Duration::from_secs(3600));
        desk.pump.wait(rest);
    }
}

/// The first thread.
struct Desk {
    library: Box<dyn Library>,
    back: Arc<Back>,
    pump: Pump,
    tasks: Sender<Task>,
    works: Works,
    voices: HashMap<u32, Voice>,
    /// Those that only say what they are and how their values are written.
    models: HashMap<String, Box<dyn Plugin>>,
}

impl Desk {
    fn work(&mut self, to_do: &Receiver<Task>) {
        while let Ok(task) = to_do.try_recv() {
            match task {
                Task::Ask(number, ask) => {
                    let answer = self.answer(ask).unwrap_or_else(Answer::Failed);
                    self.back.say(number, &answer);
                }
                Task::Renew(voice, done) => {
                    for p in self.voices.get_mut(&voice).into_iter().flat_map(|v| &mut v.plugins) {
                        if let Err(why) = p.renew() {
                            eprintln!("{why}");
                        }
                    }
                    let _ = done.send(());
                }
                Task::Ended(voice) => drop(self.voices.remove(&voice)),
            }
        }
        for v in self.voices.values_mut() {
            // All of them: one that asks must not hide the others.
            let asks = v.plugins.iter_mut().fold(false, |asks, p| p.tend() | asks);
            if let Some(work) = v.work.as_ref().filter(|_| asks) {
                let _ = work.send(Work::Renew);
            }
        }
        for p in self.models.values_mut() {
            p.tend();
        }
    }

    fn model(&mut self, key: String) -> Result<&mut Box<dyn Plugin>, String> {
        Ok(match self.models.entry(key) {
            std::collections::hash_map::Entry::Occupied(e) => e.into_mut(),
            std::collections::hash_map::Entry::Vacant(e) => {
                let made = self.library.create(e.key())?;
                e.insert(made)
            }
        })
    }

    fn answer(&mut self, ask: Ask) -> Result<Answer, String> {
        Ok(match ask {
            Ask::List => Answer::Listed(self.library.list()),
            Ask::Describe { key } => {
                let model = self.model(key)?;
                // It must have a sound to work on, or it is not an effect.
                model.channels()?;
                let mut card = model.describe();
                for s in card.settings.iter_mut().filter(|s| (1..=MOST_CHOICES).contains(&s.steps)) {
                    let value = |k: u32| s.min + (s.max - s.min) * f64::from(k) / f64::from(s.steps);
                    let names: Vec<String> = (0..=s.steps).map(|k| model.text(s.id, value(k)).unwrap_or_default()).collect();
                    // Numbers are better on a slider.
                    let number = |t: &String| t.trim_end_matches(|c: char| !c.is_ascii_digit()).trim().parse::<f64>().is_ok();
                    if !names.iter().any(String::is_empty) && !names.iter().all(number) {
                        s.choices = names;
                    }
                }
                Answer::Described(card)
            }
            Ask::Texts { key, setting, values } => {
                let model = self.model(key)?;
                Answer::Texts(values.iter().map(|v| model.text(setting, *v).unwrap_or_default()).collect())
            }
            Ask::Value { key, setting, text } => Answer::Value(self.model(key)?.value(setting, &text)),
            Ask::Start { voice, key, format, values } => Answer::Started(self.start(voice, &key, format, &values)?),
            Ask::End { voice } => {
                // Nothing more to do, its thread ends and says so: it is not waited for here, the others
                // would wait too.
                lock(&self.works).remove(&voice);
                self.voices.get_mut(&voice).and_then(|v| v.work.take());
                Answer::Started(0)
            }
        })
    }

    fn start(&mut self, voice: u32, key: &str, sound: Sound, values: &[(u32, f64)]) -> Result<u32, String> {
        let mut first = self.library.create(key)?;
        let (inputs, outputs) = first.channels()?;
        let mut plugins = vec![first];
        let copies = crate::wiring::copies(inputs, outputs, sound.channels);
        while plugins.len() < copies {
            let mut other = self.library.create(key)?;
            other.channels()?;
            plugins.push(other);
        }
        let mut players = Vec::new();
        for (k, p) in plugins.iter_mut().enumerate() {
            players.push(p.start(sound, (copies > 1).then_some(k), values)?);
        }
        let late = players[0].late();
        let (work, to_do) = channel();
        let (back, tasks, wake) = (self.back.clone(), self.tasks.clone(), self.pump.waker());
        let thread = move || {
            let tell = |task| {
                let _ = tasks.send(task);
                wake.wake();
            };
            run(players, &to_do, &back, &|| {
                let (done, wait) = channel();
                tell(Task::Renew(voice, done));
                let _ = wait.recv();
            });
            tell(Task::Ended(voice));
        };
        std::thread::Builder::new().name("sound".into()).stack_size(8 << 20).spawn(thread).map_err(|e| e.to_string())?;
        lock(&self.works).insert(voice, work.clone());
        self.voices.insert(voice, Voice { plugins, work: Some(work) });
        Ok(late)
    }
}

/// The thread of a voice.
fn run(mut players: Vec<Box<dyn Player>>, to_do: &Receiver<Work>, back: &Back, renew: &dyn Fn()) {
    let again = |players: &mut Vec<Box<dyn Player>>| {
        players.iter_mut().for_each(|p| p.pause());
        renew();
    };
    while let Ok(work) = to_do.recv() {
        let mut block = match work {
            Work::Block(b) => b,
            Work::Renew => {
                again(&mut players);
                continue;
            }
        };
        if block.anew && !players.iter_mut().fold(true, |all, p| p.forget() & all) {
            again(&mut players);
        }
        for at in (0..block.sound.frames()).step_by(MOST) {
            let n = MOST.min(block.sound.frames() - at);
            for p in &mut players {
                if let Err(why) = p.play(&mut block, at, n) {
                    if !block.failed {
                        eprintln!("{why}");
                    }
                    block.failed = true;
                }
            }
        }
        block.late = players[0].late();
        block.changes.clear();
        back.play(&block);
    }
    players.iter_mut().for_each(|p| p.pause());
}

/// Numbers too small to be heard take the processor a hundred times longer: they are zero, for as long as a
/// plug-in works.
pub fn without_tiny_numbers<R>(work: impl FnOnce() -> R) -> R {
    #[cfg(target_arch = "x86_64")]
    // SAFETY: the settings of the numbers of this thread; bits 6 and 15 are "small numbers are zero", on
    // the way in and on the way out. They are put back.
    unsafe {
        let mut before = 0u32;
        std::arch::asm!("stmxcsr [{}]", in(reg) &mut before, options(nostack));
        let during = before | 1 << 6 | 1 << 15;
        std::arch::asm!("ldmxcsr [{}]", in(reg) &during, options(nostack, readonly));
        let done = work();
        std::arch::asm!("ldmxcsr [{}]", in(reg) &before, options(nostack, readonly));
        done
    }
    #[cfg(not(target_arch = "x86_64"))]
    work()
}
