//! The program of a plug-in: the editor starts itself again with the library of one, which is loaded there
//! and nowhere else. It answers until the editor closes its end of the pipe.
//!
//! The first thread does all that plug-ins ask of the thread of the windows: they are made, set and described
//! there, their windows open ([`window`]) and their timers run. Each one at work has a thread for its sound,
//! always the same.

use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::io;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use rveg_core::{Chunk, program};

use crate::hands::{Hands, Said, same};
use crate::pump::{Pump, Waker};
use crate::window::{self, Eyes, Face, Frame, TICK, Wanted};
use crate::wire::{Answer, Ask, Block, Card, Change, Deed, Format, Kept, MOST_KEPT, Message, Opening, Sound, Start, Whose, hear, play, say};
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
    /// `true`: it asks to be started again.
    fn tend(&mut self) -> bool;
    /// Its timers, and what it asked to be called for: done once nothing here is held, for one of them may
    /// open a menu, or ask something, and only come back much later.
    fn chores(&self) -> Option<Box<dyn FnOnce()>> {
        None
    }
    /// How long it may be left alone.
    fn rest(&self) -> Duration;
    /// Who moves its settings.
    fn hands(&self) -> &Arc<Hands>;
    /// The values of the settings that it described.
    fn values(&self) -> Vec<(u32, f64)>;
    /// All that it keeps, its settings among the rest. `None`: it does not say.
    fn save(&self) -> Option<Vec<u8>>;
    fn load(&mut self, state: &[u8]) -> Result<(), String>;
    /// What it draws in its window.
    fn face(&self) -> Result<Rc<dyn Face>, String>;
    /// Its window has to show these values, that came with the sound.
    fn show(&mut self, _values: &[(u32, f64)]) {}
}

/// What a plug-in does with the sound, on the thread of the sound.
pub trait Player: Send {
    /// The samples `at..at + n` of the block go through it, while these settings move.
    fn play(&mut self, block: &mut Block, changes: &[Change], at: usize, n: usize) -> Result<(), String>;
    /// No sound comes: it takes these values all the same, and says what was done in its window.
    fn idle(&mut self, changes: &[Change]) -> Result<(), String>;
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
    /// The project has something else for a voice. What is left to give to each of its players goes back.
    Settle(u32, Kept, Values, Sender<Vec<Values>>),
    /// The thread of a voice is over: its plug-ins may go.
    Ended(u32),
}

type Values = Vec<(u32, f64)>;

/// What the thread of a voice has to do.
enum Work {
    Block(Block),
    /// To pause its players, for them to be started again.
    Renew,
    Load(Kept, Values),
    /// Its window opens: from now on it says what happens there.
    Look,
}

/// A plug-in of a voice, or of a window.
struct Made {
    plugin: Box<dyn Plugin>,
    /// What it kept when it was made: for a project that goes back to nothing.
    first: Option<Chunk>,
}

impl Made {
    fn new(plugin: Box<dyn Plugin>) -> Made {
        Made { plugin, first: None }
    }

    fn remember(&mut self) {
        if self.first.is_none() && lock(&self.plugin.hands().keeps).is_none() {
            self.first = self.plugin.save().map(Chunk::new);
        }
    }

    /// Gives it what the project keeps, if it is something else, and says which of these values it does not
    /// have then. A value that it has is not given again: some change everything when they are told which of
    /// their presets they already have.
    fn settle(&mut self, state: &Kept, values: &[(u32, f64)]) -> Values {
        let hands = self.plugin.hands().clone();
        let wanted = match state {
            _ if !changes(&hands, state) => None,
            Kept::This(c) => Some((c.clone(), Some(c.clone()))),
            _ => self.first.clone().map(|c| (c, None)),
        };
        if let Some((chunk, has)) = wanted {
            self.remember();
            if let Err(why) = self.plugin.load(chunk.bytes()) {
                eprintln!("{why}");
            }
            *lock(&hands.keeps) = has;
            // What it says about it is nobody's doing.
            hands.said();
            hands.has(&self.plugin.values());
        }
        let now: HashMap<u32, f64> = self.plugin.values().into_iter().collect();
        values.iter().filter(|(s, v)| now.get(s).is_none_or(|n| !same(*n, *v))).copied().collect()
    }
}

/// Whether what the project keeps of a plug-in is not what it has.
fn changes(hands: &Hands, state: &Kept) -> bool {
    match (state, &*lock(&hands.keeps)) {
        (Kept::This(c), has) => has.as_ref() != Some(c),
        (Kept::Fresh, has) => has.is_some(),
        (Kept::Same, _) => false,
    }
}

/// A plug-in at work: as many as it takes for all the channels.
struct Voice {
    key: String,
    sound: Sound,
    made: Vec<Made>,
    /// `None`: it is ending.
    work: Option<Sender<Work>>,
    /// The window that shows the first of them.
    seat: Option<u32>,
}

/// An open window. Its plug-in is that of a voice, for what is heard to be what is seen; without a sound of
/// the editor, it has a voice of its own ([`OWN`]), that nobody hears.
struct Seat {
    voice: u32,
    frame: Frame,
    closing: bool,
    /// The settings that the editor knows.
    listed: HashSet<u32>,
    /// When something was last done, that has to be kept.
    stirred: Option<Instant>,
    /// Among what was done, something the settings do not tell; and something they do.
    dirty: bool,
    moved: bool,
    /// The last thing it gave to keep.
    saved: Option<Chunk>,
    too_much: bool,
    /// The voice that is to work with its plug-in, once the one before is over.
    next: Option<(u64, Box<Start>)>,
}

/// The voices of the windows themselves: the editor never counts that far.
const OWN: u32 = 1 << 31;
/// How long nothing is done before what was done is kept.
const SETTLED: Duration = Duration::from_millis(300);
/// A voice that was given no sound for that long is not playing.
const QUIET: Duration = Duration::from_millis(250);

/// The ways to the threads of the voices, for the one that reads the requests.
#[derive(Default)]
struct Works {
    voices: HashMap<u32, Sender<Work>>,
    seats: HashMap<u32, SeatWork>,
}

/// The way to the plug-in of a window.
enum SeatWork {
    To(Sender<Work>),
    /// From one voice to the next: what comes meanwhile waits.
    Kept(Vec<Work>),
}

thread_local! {
    static DESK: RefCell<Option<Desk>> = const { RefCell::new(None) };
}

/// Does what is asked of the first thread. `inside`: a plug-in is on the way back from there, in a menu for
/// instance; what would take something away from under its feet waits. Returns how long it may rest.
fn turn(inside: bool) -> Duration {
    let (rest, chores) = DESK.with(|d| match d.try_borrow_mut() {
        Ok(mut desk) => desk.as_mut().map_or((TICK, Vec::new()), |d| d.work(inside)),
        Err(_) => (TICK, Vec::new()),
    });
    for (eyes, chore) in chores {
        let _sight = eyes.map(Eyes::open);
        chore();
    }
    rest
}

type Chores = Vec<(Option<Eyes>, Box<dyn FnOnce()>)>;

fn serve(library: Box<dyn Library>, back: Arc<Back>) {
    window::prepare(|| {
        turn(true);
    });
    let pump = Pump::new();
    let (tasks, to_do) = channel();
    let works = Arc::<Mutex<Works>>::default();
    let (seen, wake, first) = (works.clone(), pump.waker(), tasks.clone());
    let reader = std::thread::Builder::new().name("requests".into()).spawn(move || {
        let (mut from, mut room) = (io::stdin().lock(), Vec::new());
        loop {
            match hear::<Ask>(&mut from, &mut room) {
                // In its place among the blocks.
                Ok(Message::Words(_, Ask::Load { whose, state, values })) => {
                    let (mut works, load) = (lock(&seen), Work::Load(state, values));
                    match whose {
                        Whose::Voice(v) => drop(works.voices.get(&v).map(|w| w.send(load))),
                        Whose::Seat(s) => match works.seats.get_mut(&s) {
                            Some(SeatWork::To(work)) => drop(work.send(load)),
                            Some(SeatWork::Kept(all)) => all.push(load),
                            None => {}
                        },
                    }
                }
                Ok(Message::Words(number, ask)) => {
                    let _ = first.send(Task::Ask(number, ask));
                    wake.wake();
                }
                Ok(Message::Block(block)) => {
                    if let Some(work) = lock(&seen).voices.get(&block.voice) {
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
    let desk = Desk { library, back, waker: pump.waker(), tasks, to_do, later: VecDeque::new(), works, voices: HashMap::new(), models: HashMap::new(), seats: BTreeMap::new() };
    DESK.set(Some(desk));
    loop {
        let rest = turn(false);
        pump.wait(rest);
    }
}

/// The first thread.
struct Desk {
    library: Box<dyn Library>,
    back: Arc<Back>,
    waker: Waker,
    tasks: Sender<Task>,
    to_do: Receiver<Task>,
    /// What waits for the plug-in to be back from where it is.
    later: VecDeque<Task>,
    works: Arc<Mutex<Works>>,
    voices: HashMap<u32, Voice>,
    /// Those that only say what they are and how their values are written.
    models: HashMap<String, Box<dyn Plugin>>,
    seats: BTreeMap<u32, Seat>,
}

impl Desk {
    fn work(&mut self, inside: bool) -> (Duration, Chores) {
        if !inside {
            while let Some(task) = self.later.pop_front() {
                self.do_it(task);
            }
        }
        while let Ok(task) = self.to_do.try_recv() {
            match task {
                Task::Ask(number, ask @ Ask::Close { .. }) if inside => {
                    // It will be: nobody has to wait for it.
                    self.back.say(number, &Answer::Closed);
                    self.later.push_back(Task::Ask(0, ask));
                }
                Task::Ended(_) | Task::Ask(_, Ask::Open(_)) if inside => self.later.push_back(task),
                task => self.do_it(task),
            }
        }
        let mut chores = Chores::new();
        for v in self.voices.values_mut() {
            let eyes = v.seat.and_then(|s| self.seats.get(&s)).map(|s| s.frame.eyes());
            chores.extend(v.made.iter().filter_map(|m| m.plugin.chores()).map(|c| (eyes, c)));
            // All of them: one that asks must not hide the others.
            let asks = v.made.iter_mut().fold(false, |asks, m| m.plugin.tend() | asks);
            if let Some(work) = v.work.as_ref().filter(|_| asks) {
                let _ = work.send(Work::Renew);
            }
        }
        for p in self.models.values_mut() {
            chores.extend(p.chores().map(|c| (None, c)));
            p.tend();
        }
        self.look(inside);
        let all = self.voices.values().flat_map(|v| &v.made).map(|m| m.plugin.rest()).chain(self.models.values().map(|m| m.rest()));
        (all.min().unwrap_or(Duration::from_secs(3600)).min(if self.seats.is_empty() { Duration::MAX } else { TICK }), chores)
    }

    fn do_it(&mut self, task: Task) {
        match task {
            Task::Ask(number, ask) => {
                let answer = self.answer(number, ask).unwrap_or_else(|why| Some(Answer::Failed(why)));
                if let Some(answer) = answer.filter(|_| number != 0) {
                    self.back.say(number, &answer);
                }
            }
            Task::Renew(voice, done) => {
                for m in self.voices.get_mut(&voice).into_iter().flat_map(|v| &mut v.made) {
                    if let Err(why) = m.plugin.renew() {
                        eprintln!("{why}");
                    }
                }
                let _ = done.send(());
            }
            Task::Settle(voice, state, values, done) => {
                let Some(v) = self.voices.get_mut(&voice) else { return };
                let seat = v.seat.and_then(|s| self.seats.get_mut(&s));
                let _sight = seat.as_ref().map(|s| s.frame.sight());
                let left = v.made.iter_mut().map(|m| m.settle(&state, &values)).collect();
                if let Some(seat) = seat.filter(|_| state != Kept::Same) {
                    // It is what the project has: not something to give back to it.
                    (seat.saved, seat.stirred, seat.dirty, seat.moved) = (v.made[0].plugin.save().map(Chunk::new), None, false, false);
                }
                let _ = done.send(left);
            }
            Task::Ended(voice) => self.ended(voice),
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

    /// `None`: later.
    fn answer(&mut self, number: u64, ask: Ask) -> Result<Option<Answer>, String> {
        Ok(Some(match ask {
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
            Ask::Start(s) => {
                let now = s.seat.and_then(|n| self.seats.get(&n)).filter(|seat| seat.next.is_none() && !seat.closing).map(|seat| seat.voice);
                let free = |v: &Voice, n: u32| v.key == s.key && (n & OWN != 0 || v.work.is_none());
                if let Some(voice) = now.filter(|n| self.voices.get(n).is_some_and(|v| free(v, *n))) {
                    // The plug-in of the window, once it is free.
                    if let Some(seat) = s.seat.and_then(|n| self.seats.get_mut(&n)) {
                        seat.next = Some((number, s));
                    }
                    self.end(voice);
                    return Ok(None);
                }
                let state = s.state.map_or(Kept::Fresh, Kept::This);
                Answer::Started(self.start(s.voice, &s.key, s.format, &state, &s.values, Vec::new())?)
            }
            Ask::End { voice } => {
                // One that was still waiting for the plug-in of a window no longer does.
                for seat in self.seats.values_mut() {
                    if let Some((asked, _)) = seat.next.take_if(|n| n.1.voice == voice) {
                        self.back.say(asked, &Answer::Failed(String::new()));
                    }
                }
                self.end(voice);
                Answer::Started(0)
            }
            Ask::Open(o) => self.open(*o)?,
            Ask::Close { seat } => {
                self.close(seat, None);
                Answer::Closed
            }
            // Its way is another one.
            Ask::Load { .. } => return Ok(None),
        }))
    }

    /// Nothing more to do, its thread ends and says so: it is not waited for here, the others would wait too.
    fn end(&mut self, voice: u32) {
        let mut works = lock(&self.works);
        works.voices.remove(&voice);
        if let Some(v) = self.voices.get_mut(&voice) {
            v.work = None;
            // As long as someone may give it work, a thread waits for some.
            if let Some(work) = v.seat.and_then(|s| works.seats.get_mut(&s)).filter(|w| matches!(w, SeatWork::To(_))) {
                *work = SeatWork::Kept(Vec::new());
            }
        }
    }

    /// `made`: the plug-ins of a voice that is over, that this one goes on with.
    fn start(&mut self, voice: u32, key: &str, sound: Sound, state: &Kept, values: &[(u32, f64)], mut made: Vec<Made>) -> Result<u32, String> {
        if made.is_empty() {
            made.push(Made::new(self.library.create(key)?));
        }
        let (inputs, outputs) = made[0].plugin.channels()?;
        let copies = crate::wiring::copies(inputs, outputs, sound.channels);
        made.truncate(copies);
        while made.len() < copies {
            let mut other = self.library.create(key)?;
            other.channels()?;
            made.push(Made::new(other));
        }
        let (mut players, mut hands) = (Vec::new(), Vec::new());
        for (k, m) in made.iter_mut().enumerate() {
            let mut values = m.settle(state, values);
            // Someone is moving this one.
            values.retain(|v| !m.plugin.hands().holds(v.0));
            players.push(m.plugin.start(sound, (copies > 1).then_some(k), &values)?);
            m.plugin.hands().has(&values);
            hands.push(m.plugin.hands().clone());
        }
        let late = players[0].late();
        let (work, to_do) = channel();
        let (back, tasks, wake) = (self.back.clone(), self.tasks.clone(), self.waker.clone());
        let thread = move || {
            let tell = |task| {
                let _ = tasks.send(task);
                wake.wake();
            };
            Band { players, hands, due: vec![Vec::new(); copies], last: None }.run(voice, &to_do, &back, &tell);
            tell(Task::Ended(voice));
        };
        std::thread::Builder::new().name("sound".into()).stack_size(8 << 20).spawn(thread).map_err(|e| e.to_string())?;
        lock(&self.works).voices.insert(voice, work.clone());
        self.voices.insert(voice, Voice { key: key.to_owned(), sound, made, work: Some(work), seat: None });
        Ok(late)
    }

    /// The thread of a voice is over. The plug-in that a window shows stays: with the next voice, or its own.
    fn ended(&mut self, voice: u32) {
        let Some(v) = self.voices.remove(&voice) else { return };
        let Some(number) = v.seat else { return };
        let Some(seat) = self.seats.get_mut(&number) else { return };
        let (asked, started) = match seat.next.take() {
            Some((asked, s)) => {
                let state = s.state.map_or(Kept::Fresh, Kept::This);
                (Some((asked, s.voice)), self.start(s.voice, &v.key, s.format, &state, &s.values, v.made))
            }
            None => (None, self.start(OWN | number, &v.key, v.sound, &Kept::Same, &[], v.made)),
        };
        let now = asked.map_or(OWN | number, |a| a.1);
        if let Some(asked) = asked {
            self.back.say(asked.0, &started.clone().map_or_else(Answer::Failed, Answer::Started));
        }
        match started {
            Ok(_) => self.sit(number, now),
            Err(why) => self.close(number, Some(why)),
        }
    }

    /// The window shows the first plug-in of this voice.
    fn sit(&mut self, number: u32, voice: u32) {
        let (Some(seat), Some(v)) = (self.seats.get_mut(&number), self.voices.get_mut(&voice)) else { return };
        (seat.voice, v.seat) = (voice, Some(number));
        if let Some(work) = &v.work {
            let _ = work.send(Work::Look);
            if let Some(SeatWork::Kept(all)) = lock(&self.works).seats.insert(number, SeatWork::To(work.clone())) {
                all.into_iter().for_each(|w| drop(work.send(w)));
            }
        }
    }

    // ---- The windows ----------------------------------------------------------------------------

    fn open(&mut self, o: Opening) -> Result<Answer, String> {
        if let Some(seat) = self.seats.get(&o.seat) {
            seat.frame.raise();
            return Ok(Answer::Opened { shared: seat.voice & OWN == 0 });
        }
        let state = o.state.map_or(Kept::Fresh, Kept::This);
        let shared = o.voice.filter(|n| self.voices.get(n).is_some_and(|v| v.key == o.key && v.work.is_some() && v.seat.is_none()));
        let voice = match shared {
            Some(voice) => voice,
            None => {
                let sound = Sound { rate: 48_000, channels: 2, live: true };
                self.start(OWN | o.seat, &o.key, sound, &state, &o.values, Vec::new())?;
                OWN | o.seat
            }
        };
        let Some(v) = self.voices.get_mut(&voice) else { return Err("it is over".into()) };
        let made = &mut v.made[0];
        let hands = made.plugin.hands().clone();
        made.remember();
        // What it was told while nobody was looking.
        made.plugin.show(&hands.known());
        let wanted = Wanted { title: &o.title, main: o.main as isize, at: o.at };
        let frame = match made.plugin.face().and_then(|face| Frame::open(face, &wanted)) {
            Ok(frame) => frame,
            Err(why) => {
                if shared.is_none() {
                    self.end(voice);
                }
                return Err(why);
            }
        };
        hands.watch(true);
        let values = made.plugin.values();
        hands.moved(&values);
        let seat = Seat {
            voice,
            frame,
            closing: false,
            listed: values.iter().map(|v| v.0).collect(),
            stirred: None,
            dirty: false,
            moved: false,
            saved: made.plugin.save().map(Chunk::new),
            too_much: false,
            next: None,
        };
        self.seats.insert(o.seat, seat);
        self.sit(o.seat, voice);
        if let Some(work) = self.voices.get(&voice).and_then(|v| v.work.as_ref()).filter(|_| shared.is_some()) {
            // The sound may have stopped a while ago, and the project may have changed since.
            let _ = work.send(Work::Load(state, o.values));
        }
        Ok(Answer::Opened { shared: shared.is_some() })
    }

    /// Follows what is done in the windows.
    fn look(&mut self, inside: bool) {
        let touched = window::touched();
        let mut over = Vec::new();
        for (number, seat) in &mut self.seats {
            let Some(v) = self.voices.get_mut(&seat.voice) else { continue };
            let work = v.work.as_ref();
            let (made, others) = v.made.split_first_mut().expect("a voice has a plug-in");
            let hands = made.plugin.hands().clone();
            let _sight = seat.frame.sight();
            made.plugin.show(&hands.shown());
            let tell = |deed| self.back.say(0, &Answer::News(*number, deed));
            let keys = seat.frame.keys();
            if touched {
                seat.stirred = Some(Instant::now());
            }
            for said in hands.said() {
                let (listed, deed) = match said {
                    Said::Begin(s) => (seat.listed.contains(&s), Some(Deed::Begin(s))),
                    Said::Value(s, v) => (seat.listed.contains(&s), Some(Deed::Value(s, v))),
                    Said::End { setting, took } => {
                        let listed = seat.listed.contains(&setting);
                        // The editor does not know this one: it is among what is kept.
                        seat.dirty |= took && !listed;
                        (listed, Some(Deed::End(setting)))
                    }
                    Said::Dirty => {
                        seat.dirty = true;
                        (true, None)
                    }
                };
                seat.moved |= listed && deed.is_some();
                seat.stirred = Some(Instant::now());
                if let Some(deed) = deed.filter(|_| listed) {
                    tell(deed);
                }
            }
            // Before the editor acts on a key (it may be to save), it has all that was done.
            if seat.stirred.is_some_and(|t| t.elapsed() > SETTLED || !keys.is_empty()) && !hands.busy() {
                let kept = seat.keep(made, &tell);
                // Those that work beside it are the same.
                if let (Some(state), Some(work)) = (kept.filter(|_| !others.is_empty()), work) {
                    let _ = work.send(Work::Load(Kept::This(state), Vec::new()));
                }
            }
            keys.into_iter().for_each(|k| tell(Deed::Key(k)));
            if seat.frame.is_closing() || seat.closing {
                seat.closing = true;
                over.push(*number);
            }
        }
        if !inside {
            over.into_iter().for_each(|n| self.close(n, None));
        }
    }

    fn close(&mut self, number: u32, why: Option<String>) {
        let Some(mut seat) = self.seats.remove(&number) else { return };
        lock(&self.works).seats.remove(&number);
        let tell = |deed| self.back.say(0, &Answer::News(number, deed));
        if let Some(v) = self.voices.get_mut(&seat.voice) {
            v.seat = None;
            let _sight = seat.frame.sight();
            if seat.stirred.is_some() || seat.dirty {
                seat.keep(&mut v.made[0], &tell);
            }
            v.made[0].plugin.hands().watch(false);
        }
        let at = seat.frame.at();
        // Before the plug-in it shows.
        drop(seat.frame);
        tell(Deed::Closed { at, why });
        if seat.voice & OWN != 0 {
            self.end(seat.voice);
        }
        if let Some((asked, start)) = seat.next {
            // Its plug-in goes: the voice that was waiting for it has one of its own.
            self.do_it(Task::Ask(asked, Ask::Start(start)));
        }
    }
}

impl Seat {
    /// Tells the editor what the plug-in keeps now, if it is something else.
    fn keep(&mut self, made: &mut Made, tell: &dyn Fn(Deed)) -> Option<Chunk> {
        let values: Values = made.plugin.hands().moved(&made.plugin.values()).into_iter().filter(|v| self.listed.contains(&v.0)).collect();
        let acted = !values.is_empty() || (self.dirty && !self.moved);
        (self.stirred, self.dirty, self.moved) = (None, false, false);
        let mut state = made.plugin.save().filter(|s| self.saved.as_ref().is_none_or(|b| b.bytes() != s)).map(Chunk::new);
        if state.as_ref().is_some_and(|s| s.bytes().len() > MOST_KEPT) {
            state = None;
            if !std::mem::replace(&mut self.too_much, true) {
                tell(Deed::TooMuch);
            }
        }
        if let Some(state) = &state {
            self.saved = Some(state.clone());
            *lock(&made.plugin.hands().keeps) = Some(state.clone());
        }
        if state.is_some() || !values.is_empty() {
            tell(Deed::Kept { state: state.clone(), values, acted });
        }
        state
    }
}

/// The thread of a voice.
struct Band {
    players: Vec<Box<dyn Player>>,
    hands: Vec<Arc<Hands>>,
    /// The values that each one has yet to take.
    due: Vec<Values>,
    /// Its last block.
    last: Option<Instant>,
}

impl Band {
    fn run(mut self, voice: u32, to_do: &Receiver<Work>, back: &Back, tell: &dyn Fn(Task)) {
        loop {
            let waits = self.hands[0].is_watched() || self.due.iter().any(|d| !d.is_empty());
            let work = if waits { to_do.recv_timeout(TICK) } else { to_do.recv().map_err(|_| RecvTimeoutError::Disconnected) };
            match work {
                Ok(Work::Block(block)) => back.play(&self.play(voice, block, tell)),
                Ok(Work::Renew) => self.renew(voice, tell),
                Ok(Work::Look) => {}
                Ok(Work::Load(state, values)) => {
                    // Nothing is given to it while it plays.
                    if self.hands.iter().any(|h| changes(h, &state)) {
                        self.players.iter_mut().for_each(|p| p.pause());
                    }
                    let (done, wait) = channel();
                    tell(Task::Settle(voice, state, values, done));
                    for (due, more) in self.due.iter_mut().zip(wait.recv().unwrap_or_default()) {
                        due.extend(more);
                    }
                    self.rest();
                }
                Err(RecvTimeoutError::Timeout) => self.rest(),
                Err(RecvTimeoutError::Disconnected) => break,
            }
        }
        self.players.iter_mut().for_each(|p| p.pause());
    }

    fn renew(&mut self, voice: u32, tell: &dyn Fn(Task)) {
        self.players.iter_mut().for_each(|p| p.pause());
        let (done, wait) = channel();
        tell(Task::Renew(voice, done));
        let _ = wait.recv();
    }

    /// What the player `k` is given, once its window had its say.
    fn changes(&mut self, k: usize, more: &[Change]) -> Vec<Change> {
        let due = std::mem::take(&mut self.due[k]);
        let all: Vec<Change> = due.into_iter().map(|(setting, value)| Change { at: 0, setting, value }).chain(more.iter().copied()).collect();
        let hands = &self.hands[k];
        let mine = hands.sift(&all);
        mine.iter().for_each(|c| hands.show(c.setting, c.value));
        mine
    }

    /// No sound comes. While it plays, the next block is not far: it takes the values along.
    fn rest(&mut self) {
        if self.last.is_some_and(|t| t.elapsed() < QUIET) {
            return;
        }
        for k in 0..self.players.len() {
            if self.hands[k].is_watched() || !self.due[k].is_empty() {
                let mine = self.changes(k, &[]);
                if let Err(why) = self.players[k].idle(&mine) {
                    eprintln!("{why}");
                }
            }
        }
    }

    fn play(&mut self, voice: u32, mut block: Block, tell: &dyn Fn(Task)) -> Block {
        if block.anew && !self.players.iter_mut().fold(true, |all, p| p.forget() & all) {
            self.renew(voice, tell);
        }
        let changes = std::mem::take(&mut block.changes);
        let mine: Vec<Vec<Change>> = (0..self.players.len()).map(|k| self.changes(k, &changes)).collect();
        for at in (0..block.sound.frames()).step_by(MOST) {
            let n = MOST.min(block.sound.frames() - at);
            for (p, changes) in self.players.iter_mut().zip(&mine) {
                if let Err(why) = p.play(&mut block, changes, at, n) {
                    if !block.failed {
                        eprintln!("{why}");
                    }
                    block.failed = true;
                }
            }
        }
        block.late = self.players[0].late();
        self.last = Some(Instant::now());
        block
    }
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
