//! The editor's side of the windows of the plug-ins: which one is open, for which effect of the project, what
//! happens there, and which voice plays with the plug-in that it shows.
//!
//! The editor follows its effects ([`moved`], [`follow`]) and takes the news ([`news`]); the voices find the
//! window of their place by themselves ([`start`], [`check`]).

use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::mpsc::Receiver;
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant};

use rveg_core::{Chunk, Params, Time, tr};

use crate::client::{Program, Trouble};
use crate::fx::{Found, Moved};
use crate::serve::lock;
use crate::window::NO_WINDOW;
use crate::wire::{Answer, Ask, Deed, Kept, Key, Opening, Start, Whose};

/// An effect of the timeline that is open.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Spot {
    /// The track, the clip, the bus it is on.
    pub owner: u64,
    /// Its place in the chain.
    pub index: usize,
    pub plugin: &'static str,
}

/// What happened in a window.
#[derive(Clone, Debug, PartialEq)]
pub enum News {
    /// Someone takes a setting, moves it, lets go of it.
    Begin(&'static str),
    Value(&'static str, Moved),
    End(&'static str),
    /// What the plug-in keeps is this now, or these settings are others. `acted`: someone did something that
    /// was not told otherwise.
    Kept { state: Option<Chunk>, values: Vec<(&'static str, Moved)>, acted: bool },
    /// It keeps more than a project can hold.
    TooMuch,
    Key(Key),
    /// `why`: not because someone closed it.
    Closed(Option<String>),
}

struct Seat {
    spot: Spot,
    found: &'static Found,
    program: Option<Arc<Program>>,
    /// The voice that plays with its plug-in.
    voice: Option<u32>,
    /// When that voice last had a block.
    pulse: Pulse,
    /// What the plug-in was told of each setting, or told itself.
    told: HashMap<u32, f64>,
    has: Option<Chunk>,
    /// Since when its voice is at another place than it.
    apart: Option<Instant>,
    ready: bool,
    closing: bool,
}

impl Seat {
    fn is_at(&self, spot: Spot, program: &Program) -> bool {
        self.spot == spot && !self.closing && self.program.as_ref().is_some_and(|p| p.serial == program.serial)
    }
}

#[derive(Default)]
struct Room {
    seats: BTreeMap<u32, Seat>,
    /// The voices that someone listens to, by their place.
    voices: HashMap<Spot, (u32, u64)>,
    news: Vec<(u32, Deed)>,
    /// Where the window of each plug-in was.
    places: HashMap<&'static str, [i32; 2]>,
    /// Those that turned out to have none.
    none: Vec<&'static str>,
}

static ROOM: LazyLock<Mutex<Room>> = LazyLock::new(Mutex::default);
/// Moves when a voice may have to change its plug-in.
static EDITION: AtomicU32 = AtomicU32::new(0);

fn stir() {
    EDITION.fetch_add(1, Ordering::Release);
}

/// A voice is playing: it gives the values itself.
#[derive(Clone, Default, Debug)]
pub struct Pulse(Arc<AtomicU64>);

/// Without a block for that long, it is not.
const STILL: Duration = Duration::from_millis(150);

fn now() -> u64 {
    static START: LazyLock<Instant> = LazyLock::new(Instant::now);
    START.elapsed().as_millis() as u64 + 1
}

impl Pulse {
    pub fn beat(&self) {
        self.0.store(now(), Ordering::Release);
    }

    fn beats(&self) -> bool {
        let last = self.0.load(Ordering::Acquire);
        last > 0 && now().saturating_sub(last) < STILL.as_millis() as u64
    }
}

// ---- By the editor ------------------------------------------------------------------------------

/// Whether a plug-in has a window, as far as is known.
pub fn has_window(plugin: &str) -> bool {
    crate::found(plugin).is_some_and(|f| f.card.window) && !lock(&ROOM).none.contains(&plugin)
}

/// Opens the window of an effect, whose settings are these at the instant `t`. It takes the time that it
/// takes; `main` is the window of the editor. Returns its number for [`news`]. `None`: it is not there.
pub fn open(owner: u64, index: usize, plugin: &str, p: &Params, t: Time, title: &str, main: isize) -> Option<u32> {
    static NEXT: AtomicU32 = AtomicU32::new(1);
    let found = crate::found(plugin)?;
    let number = NEXT.fetch_add(1, Ordering::Relaxed);
    let (mut values, state) = (found.values(p, t), p.state().cloned());
    let spot = Spot { owner, index, plugin: found.info.id };
    let mut room = lock(&ROOM);
    let at = room.places.get(found.info.id).copied();
    room.seats.insert(number, Seat { spot, found, program: None, voice: None, pulse: Pulse::default(), told: values.iter().copied().collect(), has: state.clone(), apart: None, ready: false, closing: false });
    drop(room);
    if state.is_some() {
        values = found.all_values(&values);
    }
    let opening = Opening { seat: number, key: found.card.key.clone(), voice: None, state, values, title: title.to_owned(), main: main as i64, at };
    let thread = std::thread::Builder::new().name("plug-in window".into());
    if thread.spawn(move || seat(number, found, opening)).is_err() {
        closed(number, Some(String::new()));
    }
    Some(number)
}

/// Opens a window, and says how it went.
fn seat(number: u32, found: &'static Found, mut opening: Opening) {
    /// Some ask for a key, or for an account, before they show anything.
    const PATIENCE: Duration = Duration::from_secs(600);
    let program = match found.door().program(Duration::from_secs(90)) {
        Some(Ok(program)) => program,
        Some(Err(why)) => return closed(number, Some(why)),
        None => return closed(number, Some(tr!("it no longer answers").into())),
    };
    let (voice, answer) = {
        let mut room = lock(&ROOM);
        let room = &mut *room;
        let Some(seat) = room.seats.get_mut(&number).filter(|s| !s.closing) else {
            room.news.push((number, Deed::Closed { at: None, why: None }));
            return crate::wake();
        };
        // What it plays with now, if someone listens.
        opening.voice = room.voices.get(&seat.spot).filter(|v| v.1 == program.serial).map(|v| v.0);
        (seat.voice, seat.program) = (opening.voice, Some(program.clone()));
        allow_to_the_front(&program);
        (opening.voice, program.try_send(&Ask::Open(Box::new(opening))))
    };
    stir();
    program.busy(true);
    let done = answer.ok_or_else(|| program.fall()).and_then(|a| program.wait(&a, PATIENCE));
    program.busy(false);
    match done {
        Ok(Answer::Opened { shared }) => {
            if let Some(s) = lock(&ROOM).seats.get_mut(&number) {
                s.ready = true;
                // Another one may have come meanwhile.
                if !shared && s.voice == voice {
                    s.voice = None;
                }
            }
            crate::wake();
            stir();
        }
        Ok(Answer::Failed(why)) if why == NO_WINDOW => {
            lock(&ROOM).none.push(found.info.id);
            closed(number, Some(tr!("it has no window of its own").into()));
        }
        Ok(Answer::Failed(why)) => closed(number, Some(why)),
        Ok(_) => closed(number, Some(tr!("an unexpected answer").into())),
        // The one who saw the program end says it too, unless it was over before the window was there.
        Err(Trouble::Fallen(why)) => {
            found.door().fell(&program, &why);
            closed(number, Some(why));
        }
        Err(Trouble::Refused(why)) => closed(number, Some(why)),
    }
}

fn closed(number: u32, why: Option<String>) {
    lock(&ROOM).news.push((number, Deed::Closed { at: None, why }));
    stir();
    crate::wake();
}

/// Closes a window. It says it when it is done ([`News::Closed`]).
pub fn close(number: u32) {
    let mut room = lock(&ROOM);
    let Some(seat) = room.seats.get_mut(&number).filter(|s| !s.closing) else { return };
    seat.closing = true;
    let Some(program) = seat.program.clone() else { return };
    drop(room);
    stir();
    // If it is over, the one who saw it end says so.
    if let Some(answer) = program.try_send(&Ask::Close { seat: number }) {
        // One that no longer answers would stay on the screen for ever.
        let _ = std::thread::Builder::new().name("plug-in window".into()).spawn(move || program.wait(&answer, Duration::from_secs(5)));
    }
}

/// The effect of a window has another place.
pub fn moved(number: u32, owner: u64, index: usize) {
    let mut room = lock(&ROOM);
    if let Some(seat) = room.seats.get_mut(&number).filter(|s| (s.spot.owner, s.spot.index) != (owner, index)) {
        (seat.spot.owner, seat.spot.index) = (owner, index);
        drop(room);
        stir();
    }
}

/// The window shows what the project has at the instant `t`. While its voice plays, that one gives the
/// values, with the sound.
pub fn follow(number: u32, p: &Params, t: Time) {
    let mut room = lock(&ROOM);
    let Some(seat) = room.seats.get_mut(&number).filter(|s| !s.closing) else { return };
    let Some(program) = seat.program.clone() else { return };
    let mut values = Vec::new();
    let another = seat.has.as_ref() != p.state();
    if another || !(seat.voice.is_some() && seat.pulse.beats()) {
        let mut wanted = seat.found.values(p, t);
        // Some may go back to what they are when nothing is said.
        if another || seat.told.len() > wanted.len() {
            wanted = seat.found.all_values(&wanted);
        }
        values.extend(wanted.into_iter().filter(|(setting, value)| seat.told.insert(*setting, *value) != Some(*value) || another));
    }
    let state = if another { p.state().cloned().map_or(Kept::Fresh, Kept::This) } else { Kept::Same };
    seat.has = p.state().cloned();
    drop(room);
    if another || !values.is_empty() {
        program.tell(&Ask::Load { whose: Whose::Seat(number), state, values });
    }
}

/// What happened since the last time, in the order it did. It is taken as done in the project: to be put
/// there before the next [`follow`].
pub fn news() -> Vec<(u32, News)> {
    let mut room = lock(&ROOM);
    let mut gone = Vec::new();
    let mut all = Vec::new();
    for (number, deed) in std::mem::take(&mut room.news) {
        let Some(seat) = room.seats.get_mut(&number) else { continue };
        let found = seat.found;
        let mut told = |values: &[(u32, f64)]| -> Vec<(&'static str, Moved)> {
            seat.told.extend(values.iter().copied());
            values.iter().filter_map(|(s, v)| found.moved(*s, *v)).collect()
        };
        let one = match deed {
            Deed::Begin(s) => found.id_of(s).map(News::Begin),
            Deed::End(s) => found.id_of(s).map(News::End),
            Deed::Value(s, v) => told(&[(s, v)]).pop().map(|(id, v)| News::Value(id, v)),
            Deed::Kept { state, values, acted } => {
                let values = told(&values);
                if state.is_some() {
                    seat.has.clone_from(&state);
                }
                Some(News::Kept { state, values, acted })
            }
            Deed::TooMuch => Some(News::TooMuch),
            Deed::Key(key) => Some(News::Key(key)),
            Deed::Closed { at, why } => {
                let id = seat.spot.plugin;
                gone.extend(room.seats.remove(&number));
                if let Some(at) = at {
                    room.places.insert(id, at);
                }
                Some(News::Closed(why))
            }
        };
        all.extend(one.map(|n| (number, n)));
    }
    drop(room);
    if !gone.is_empty() {
        stir();
    }
    all
}

/// Whether a window is there, and not only asked for.
pub fn is_ready(number: u32) -> bool {
    lock(&ROOM).seats.get(&number).is_some_and(|s| s.ready)
}

// ---- By the programs ----------------------------------------------------------------------------

/// Something was told without being asked.
pub fn hear(number: u32, deed: Deed) {
    let mut room = lock(&ROOM);
    // The last value of a setting is the one that counts.
    if let (Deed::Value(s, v), Some((n, Deed::Value(last, value)))) = (&deed, room.news.last_mut())
        && (*n, *last) == (number, *s)
    {
        *value = *v;
    } else {
        room.news.push((number, deed));
    }
    drop(room);
    crate::wake();
}

/// A program is over: its windows are too.
pub fn over(serial: u64) {
    let all: Vec<_> = lock(&ROOM).seats.iter().filter_map(|(n, s)| s.program.clone().filter(|p| p.serial == serial).map(|p| (*n, s.found, p))).collect();
    for (number, found, program) in all {
        let why = program.fall().to_string();
        found.door().fell(&program, &why);
        closed(number, Some(why));
    }
}

// ---- By the voices ------------------------------------------------------------------------------

/// A window whose plug-in a voice plays with.
#[derive(Clone, Debug)]
pub struct Attached {
    pub seat: u32,
    pub pulse: Pulse,
}

/// Starts a voice that someone listens to: with the plug-in of the window of its place, if there is one.
pub fn start(spot: Spot, program: &Arc<Program>, mut start: Start) -> (Result<Receiver<Answer>, Trouble>, Option<Attached>) {
    let mut room = lock(&ROOM);
    let voice = start.voice;
    // That of another voice, which is ending: this one will have it afterwards.
    let open = |s: &Seat| s.voice.is_none() && s.is_at(spot, program);
    let (number, seat) = room.seats.iter_mut().map(|(n, s)| (*n, s)).find(|(_, s)| open(s)).unzip();
    start.seat = number;
    // The two at once: a window that opens meanwhile must know which voice is there.
    let sent = program.try_send(&Ask::Start(Box::new(start)));
    let mut attached = None;
    if sent.is_some() {
        if let (Some(number), Some(seat)) = (number, seat) {
            seat.voice = Some(voice);
            attached = Some(Attached { seat: number, pulse: seat.pulse.clone() });
        }
        room.voices.insert(spot, (voice, program.serial));
    }
    drop(room);
    (sent.ok_or_else(|| program.fall()), attached)
}

/// How it is between a voice and the windows.
pub enum Shown {
    /// As it should be.
    By(Option<Attached>),
    /// An effect that is moved in its chain: the window knows it before the sound does, or the other way
    /// round. To be looked at again.
    Soon(Attached),
    /// It plays with the window of another, or without the one it should have: it has to start again.
    Wrong,
}

/// Which window a voice at this place plays with.
pub fn check(spot: Spot, program: &Program, voice: u32) -> Shown {
    const SOON: Duration = Duration::from_millis(400);
    let mut room = lock(&ROOM);
    room.voices.retain(|s, v| v.0 != voice || *s == spot);
    room.voices.insert(spot, (voice, program.serial));
    let wanted = room.seats.iter().find(|(_, s)| s.is_at(spot, program)).map(|(n, s)| (*n, s.voice.is_none()));
    let Some((mine, seat)) = room.seats.iter_mut().find(|(_, s)| s.voice == Some(voice)) else {
        return if wanted.is_some_and(|w| w.1) { Shown::Wrong } else { Shown::By(None) };
    };
    let wanted = wanted.map(|w| w.0);
    let attached = Attached { seat: *mine, pulse: seat.pulse.clone() };
    if wanted == Some(*mine) {
        seat.apart = None;
        Shown::By(Some(attached))
    } else if seat.closing {
        // The plug-in stays with the voice.
        if wanted.is_some() { Shown::Wrong } else { Shown::By(None) }
    } else if seat.apart.get_or_insert_with(Instant::now).elapsed() < SOON {
        Shown::Soon(attached)
    } else {
        Shown::Wrong
    }
}

/// A voice is over.
pub fn left(voice: u32) {
    let mut room = lock(&ROOM);
    room.voices.retain(|_, v| v.0 != voice);
    let freed = room.seats.values_mut().filter(|s| s.voice == Some(voice)).map(|s| s.voice = None).count();
    drop(room);
    if freed > 0 {
        stir();
    }
}

/// Moves when a voice has to [`check`].
pub fn edition() -> u32 {
    EDITION.load(Ordering::Acquire)
}

#[cfg(windows)]
fn allow_to_the_front(program: &Program) {
    #[link(name = "user32")]
    unsafe extern "system" {
        safe fn AllowSetForegroundWindow(process: u32) -> i32;
    }
    AllowSetForegroundWindow(program.process());
}

#[cfg(not(windows))]
fn allow_to_the_front(_: &Program) {}
