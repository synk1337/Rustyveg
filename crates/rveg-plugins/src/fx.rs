//! A plug-in as an effect of the editor: its settings are declared like those of the others, and its
//! processor ([`Voice`]) sends the sound to its program and takes it back.
//!
//! While someone listens, a plug-in that is not ready yet, or late, lets the sound through unchanged; an
//! export waits for it, and gives one that falls what it had heard again. One that is given up lets it through as well, and it is written down
//! ([`troubles_since`]).

use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, TryRecvError};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use rveg_audio::fx::{given_up, listened_to};
use rveg_audio::{AudioBuffer, AudioContext, AudioFx, AudioProcessor};
use rveg_core::{Chunk, ParamKind, ParamSpec, ParamValue, Params, PluginInfo, Time, tr};

use crate::client::{Door, Program, Trouble, door};
use crate::seats::{self, Attached, Shown, Spot};
use crate::serve::lock;
use crate::wire::{Answer, Ask, Block, Card, Change, Format, Kept, Setting, Sound, Start, Whose};

/// What a setting of the project becomes when it is moved in the window of its plug-in.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Moved {
    Number(f32),
    Choice(u32),
    On(bool),
}

/// A plug-in of the computer.
#[derive(Debug)]
pub struct Found {
    pub info: PluginInfo,
    pub format: Format,
    pub library: PathBuf,
    pub card: Card,
    /// The place of each setting, by its identifier in the project.
    places: HashMap<&'static str, usize>,
}

fn leak(text: String) -> &'static str {
    Box::leak(text.into_boxed_str())
}

impl Found {
    /// It stays until the editor closes, as those of the editor itself do.
    pub fn new(format: Format, library: PathBuf, card: Card) -> &'static Found {
        let mut names: HashMap<&str, u32> = HashMap::new();
        card.settings.iter().for_each(|s| *names.entry(&s.name).or_default() += 1);
        let mut params = Vec::new();
        for s in card.settings.iter().filter(|s| s.max > s.min && (s.max - s.min).is_finite()) {
            // Two of the same name are told apart by the part they belong to.
            let twice = names.get(s.name.as_str()).is_some_and(|n| *n > 1) && !s.group.is_empty();
            let label = leak(if twice { format!("{} · {}", s.group.replace('/', " · "), s.name) } else { s.name.clone() });
            let place = |v: f64| ((v - s.min) / (s.max - s.min) * f64::from(s.steps)).round().clamp(0.0, f64::from(s.steps)) as u32;
            let on = |t: &String| ["on", "yes", "true", "enabled", "active"].iter().any(|w| t.eq_ignore_ascii_case(w));
            let kind = match &s.choices[..] {
                [_, second] if on(second) => ParamKind::Toggle { default: place(s.default) > 0 },
                [] => {
                    let step = if s.steps > 0 { ((s.max - s.min) / f64::from(s.steps)) as f32 } else { 0.0 };
                    ParamKind::Float { min: s.min as f32, max: s.max as f32, default: s.default.clamp(s.min, s.max) as f32, step }
                }
                names => ParamKind::Choice { options: Box::leak(names.iter().map(|n| leak(n.clone())).collect()), default: place(s.default) },
            };
            params.push(ParamSpec { id: leak(s.id.to_string()), label, unit: "", kind });
        }
        let vendor = if card.vendor.is_empty() { library.file_stem().unwrap_or_default().to_string_lossy().into_owned() } else { card.vendor.clone() };
        let info = PluginInfo { id: leak(format!("{}{}", format.prefix(), card.key)), name: leak(card.name.clone()), category: leak(vendor), params: Box::leak(params.into()) };
        let at = |id: &str| card.settings.iter().position(|s| s.id.to_string() == id);
        let places = info.params.iter().filter_map(|p| Some((p.id, at(p.id)?))).collect();
        Box::leak(Box::new(Found { info, format, library, card, places }))
    }

    fn setting(&self, id: &str) -> Option<&Setting> {
        self.places.get(id).map(|i| &self.card.settings[*i])
    }

    /// The name in the project of the setting that the plug-in calls by this number.
    pub(crate) fn id_of(&self, setting: u32) -> Option<&'static str> {
        self.places.iter().find(|(_, i)| self.card.settings[**i].id == setting).map(|(id, _)| *id)
    }

    /// What a value of the plug-in is in the project.
    pub(crate) fn moved(&self, setting: u32, value: f64) -> Option<(&'static str, Moved)> {
        let id = self.id_of(setting)?;
        let (s, spec) = (self.setting(id)?, self.info.params.iter().find(|p| p.id == id)?);
        let value = value.clamp(s.min, s.max);
        Some((id, match spec.kind {
            ParamKind::Toggle { .. } => Moved::On(value > (s.min + s.max) / 2.0),
            ParamKind::Choice { .. } => Moved::Choice(((value - s.min) / (s.max - s.min) * f64::from(s.steps)).round() as u32),
            _ => Moved::Number(value as f32),
        }))
    }

    /// The numbers that the plug-in is given for its settings of the project, at an instant.
    pub(crate) fn values(&self, p: &Params, t: Time) -> Vec<(u32, f64)> {
        p.values().iter().filter_map(|(id, v)| self.setting(id).and_then(|s| Some((s.id, number(s, v, t)?)))).collect()
    }

    /// The same, for a plug-in that is given what it keeps: that says other things of the settings that the
    /// project leaves as they are at first.
    pub(crate) fn all_values(&self, values: &[(u32, f64)]) -> Vec<(u32, f64)> {
        let said: std::collections::HashSet<u32> = values.iter().map(|v| v.0).collect();
        let others = self.card.settings.iter().filter(|s| !said.contains(&s.id)).map(|s| (s.id, s.default));
        others.chain(values.iter().copied()).collect()
    }

    /// The part of the plug-in that a setting belongs to ("Filter/Low"), or nothing.
    pub fn part(&self, setting: &str) -> &str {
        self.setting(setting).map_or("", |s| &s.group)
    }

    pub fn door(&self) -> Arc<Door> {
        door(&self.library)
    }
}

/// The effect of the registry.
#[derive(Debug)]
pub struct Fx(pub &'static Found);

impl AudioFx for Fx {
    fn info(&self) -> &'static PluginInfo {
        &self.0.info
    }

    fn instantiate(&self, sample_rate: u32, channels: usize) -> Box<dyn AudioProcessor> {
        rveg_audio::around::by_sides(channels, |n| Box::new(Voice::new(self.0, sample_rate, n)))
    }
}

/// The number that the plug-in is given for a value of the project.
fn number(s: &Setting, v: &ParamValue, t: Time) -> Option<f64> {
    let place = |k: f64| s.min + (s.max - s.min) * k / f64::from(s.steps.max(1));
    let v = match v {
        // One of its choices, that is animated: held from one keyframe to the next.
        ParamValue::Float(env) if !s.choices.is_empty() => place(env.held_at(t).round().into()),
        ParamValue::Float(env) => env.value_at(t).into(),
        ParamValue::Placed(v) => (*v).into(),
        ParamValue::Toggle(on) => if *on { s.max } else { s.min },
        ParamValue::Choice(k) => place((*k).into()),
        _ => return None,
    };
    v.is_finite().then(|| v.clamp(s.min, s.max))
}

// ---- What went wrong ----------------------------------------------------------------------------

/// Something that happened to a plug-in.
#[derive(Clone, Debug)]
pub struct Event {
    pub when: Instant,
    pub id: &'static str,
    pub name: &'static str,
    pub why: String,
    /// Nobody was listening: an export, a measure.
    pub exact: bool,
    /// It was given up: the sound goes through unchanged.
    pub out: bool,
}

static EVENTS: Mutex<Vec<Event>> = Mutex::new(Vec::new());

fn write_down(found: &'static Found, why: &str, exact: bool, out: bool) {
    let mut all = lock(&EVENTS);
    // The voices of one plug-in all say the same.
    if !all.iter().any(|e| e.id == found.info.id && e.why == why && e.exact == exact && e.out == out && e.when.elapsed() < Duration::from_secs(1)) {
        all.push(Event { when: Instant::now(), id: found.info.id, name: found.info.name, why: why.to_owned(), exact, out });
    }
    let much = all.len().saturating_sub(200);
    all.drain(..much);
    drop(all);
    crate::wake();
}

/// What happened since `when` to the plug-ins that were not listened to: an export has to say it.
pub fn troubles_since(when: Instant) -> Vec<Event> {
    lock(&EVENTS).iter().filter(|e| e.exact && e.when >= when).cloned().collect()
}

/// Those that were given up since `when` while someone was listening.
pub fn given_up_since(when: Instant) -> Vec<Event> {
    lock(&EVENTS).iter().filter(|e| !e.exact && e.out && e.when >= when).cloned().collect()
}

/// Why the plug-in `id` is given up, if it is.
pub fn trouble(id: &str) -> Option<String> {
    let all = lock(&EVENTS);
    all.iter().rev().find(|e| e.id == id && e.out).map(|e| e.why.clone())
}

/// It is given another chance.
pub fn forgive(id: &str) {
    lock(&EVENTS).retain(|e| e.id != id);
    if let Some(f) = crate::found(id) {
        f.door().forgive();
    }
}

// ---- The processor ------------------------------------------------------------------------------

/// How long the sound that someone listens to waits for a plug-in, and how long until it is ended.
const LIVE: Duration = Duration::from_millis(300);
const LOST: Duration = Duration::from_secs(5);
/// The same when nobody listens.
const EXACT: Duration = Duration::from_secs(60);
const START: Duration = Duration::from_secs(90);
/// A setting that moves takes a value every so many samples.
pub(crate) const STEP: usize = 64;
/// When nobody listens, the last seconds that a plug-in heard are kept: started again, it hears them again, and
/// what lasts in it (an echo, a reverb, how loud it was) goes on.
const PAST: usize = 8;
/// How often one that keeps us waiting is asked whether anybody still wants it.
const SLICE: Duration = Duration::from_millis(50);

/// What `wait` gives, for that long at most, unless nobody wants it any more.
fn patiently<T>(most: Duration, mut wait: impl FnMut(Duration) -> Option<T>) -> Option<T> {
    let end = Instant::now() + most;
    loop {
        let left = end.saturating_duration_since(Instant::now());
        let got = wait(left.min(SLICE));
        if got.is_some() || left.is_zero() || given_up() {
            return got;
        }
    }
}

/// The next one of `from`, or that there will be none.
fn next<T>(from: &Receiver<T>, most: Duration) -> Result<T, RecvTimeoutError> {
    let one = |wait| match from.recv_timeout(wait) {
        Err(RecvTimeoutError::Timeout) => None,
        other => Some(other),
    };
    patiently(most, one).unwrap_or(Err(RecvTimeoutError::Timeout))
}

/// A plug-in at work in a chain.
pub struct Voice {
    found: &'static Found,
    door: Arc<Door>,
    sound: Sound,
    at: At,
    /// What the plug-in was told of each setting.
    told: HashMap<u32, f64>,
    late: usize,
    /// It must forget what it heard.
    anew: bool,
    number: u32,
    /// The answers it still owes, and since when.
    owed: Option<(u32, Instant)>,
    /// What the project has it keep, the last time it was looked at.
    state: Option<Chunk>,
    /// Its place in the timeline that is open.
    place: Option<(u64, usize)>,
    /// The window that shows its plug-in, and when it was looked for.
    window: Option<Attached>,
    looked: Option<u32>,
    /// What it heard last, when nobody listens.
    past: VecDeque<(AudioContext, AudioBuffer)>,
    /// It was just started: it has not heard it.
    fresh: bool,
}

/// Where it is.
enum At {
    Closed,
    Starting(Line, Receiver<Answer>),
    Playing(Line),
    /// Given up, until it is given another chance.
    Out(u32),
}

/// A number in a program, and where its blocks come back.
struct Line {
    program: Arc<Program>,
    voice: u32,
    from: Receiver<Block>,
    /// The windows know it.
    known: bool,
}

impl Drop for Line {
    fn drop(&mut self) {
        if self.known {
            seats::left(self.voice);
        }
        self.program.forget(self.voice);
    }
}

/// How a block went.
enum Went {
    Through,
    /// Not in time: it goes through unchanged.
    Late,
    /// The program is over.
    Fell(String),
}

impl Voice {
    fn new(found: &'static Found, rate: u32, channels: usize) -> Voice {
        let door = found.door();
        // It starts while the rest gets ready.
        door.open();
        Voice { found, door, sound: Sound { rate, channels, live: false }, at: At::Closed, told: HashMap::new(), late: 0, anew: false, number: 0, owed: None, state: None, place: None, window: None, looked: None, past: VecDeque::new(), fresh: false }
    }

    fn out(&mut self, why: &str) {
        write_down(self.found, why, !self.sound.live, true);
        self.at = At::Out(self.door.chances());
        (self.late, self.owed) = (0, None);
    }

    /// Its program is over: the next one starts from nothing.
    fn fell(&mut self, why: &str) {
        let (At::Starting(line, _) | At::Playing(line)) = &self.at else { return };
        self.door.fell(&line.program, why);
        write_down(self.found, why, !self.sound.live, false);
        self.at = At::Closed;
        (self.late, self.owed) = (0, None);
    }

    /// Where it is, for the windows. Only the sound that someone listens to is shown.
    fn spot(&self) -> Option<Spot> {
        self.place.filter(|_| self.sound.live).map(|(owner, index)| Spot { owner, index, plugin: self.found.info.id })
    }

    /// Finds the window of its place again when one opened, closed or moved.
    fn look(&mut self) {
        let edition = seats::edition();
        if self.looked == Some(edition) {
            return;
        }
        let (Some(spot), At::Playing(line)) = (self.spot(), &mut self.at) else { return };
        self.looked = Some(edition);
        line.known = true;
        match seats::check(spot, &line.program, line.voice) {
            Shown::By(window) => self.window = window,
            Shown::Soon(window) => (self.window, self.looked) = (Some(window), None),
            // The plug-in of the window is another one: it goes on with that one.
            Shown::Wrong => (self.at, self.window) = (At::Closed, None),
        }
    }

    /// Brings it as far as it can go: at work, or given up. While someone listens, it does not wait.
    fn get_ready(&mut self, p: &Params, t: Time) {
        let live = self.sound.live;
        // It starts again once at most in here: a door that fell twice is condemned.
        for _ in 0..8 {
            match &self.at {
                At::Playing(_) => return,
                At::Out(chances) if *chances == self.door.chances() => return,
                At::Out(_) => self.at = At::Closed,
                At::Closed => match if live { self.door.program(Duration::ZERO) } else { patiently(START, |wait| self.door.program(wait)) } {
                    None if live || given_up() => return,
                    None => self.out(tr!("it no longer answers")),
                    Some(Err(why)) => self.out(&why),
                    Some(Ok(program)) => {
                        static NEXT: AtomicU32 = AtomicU32::new(1);
                        let voice = NEXT.fetch_add(1, Ordering::Relaxed);
                        let mut values = self.found.values(p, t);
                        self.told = values.iter().copied().collect();
                        self.state = p.state().cloned();
                        if self.state.is_some() {
                            values = self.found.all_values(&values);
                        }
                        let from = program.listen(voice);
                        let spot = self.spot();
                        let line = Line { program, voice, from, known: spot.is_some() };
                        let start = Start { voice, key: self.found.card.key.clone(), format: self.sound, state: self.state.clone(), values, seat: None };
                        self.looked = None;
                        let (sent, window) = match spot {
                            Some(spot) => seats::start(spot, &line.program, start),
                            None => (line.program.send(&Ask::Start(Box::new(start))), None),
                        };
                        self.window = window;
                        match sent {
                            Ok(answer) => self.at = At::Starting(line, answer),
                            Err(why) => {
                                self.door.fell(&line.program, &why.to_string());
                                write_down(self.found, &why.to_string(), !live, false);
                            }
                        }
                    }
                },
                At::Starting(line, answer) => {
                    let got = if live { answer.try_recv() } else { next(answer, START).map_err(|e| if e == RecvTimeoutError::Timeout { TryRecvError::Empty } else { TryRecvError::Disconnected }) };
                    match got {
                        Ok(Answer::Started(late)) => {
                            let At::Starting(line, _) = std::mem::replace(&mut self.at, At::Closed) else { return };
                            self.at = At::Playing(line);
                            (self.late, self.anew, self.owed, self.fresh) = (late as usize, false, None, true);
                        }
                        Ok(Answer::Failed(why)) => self.out(&why),
                        Ok(_) => self.out(tr!("an unexpected answer")),
                        Err(TryRecvError::Empty) if live || given_up() || line.program.is_busy() => return,
                        Err(TryRecvError::Empty) => {
                            line.program.end();
                            self.fell(tr!("it no longer answers"));
                        }
                        Err(TryRecvError::Disconnected) => {
                            let why = line.program.fall().to_string();
                            self.fell(&why);
                        }
                    }
                }
            }
        }
    }

    /// The settings that take another value during a block.
    fn changes(&mut self, p: &Params, ctx: &AudioContext, frames: usize) -> Vec<Change> {
        let mut changes = Vec::new();
        for (id, v) in p.values() {
            let Some(s) = self.found.setting(id) else { continue };
            let every = |step: usize| (0..frames).step_by(step).collect::<Vec<usize>>();
            let instants = match v {
                // Nothing between two of its choices: at the very sample of each keyframe.
                ParamValue::Float(env) if env.is_animated() && !s.choices.is_empty() => {
                    let start = ctx.time.to_samples(ctx.sample_rate);
                    let of = |t: Time| {
                        let n = t.to_samples(ctx.sample_rate);
                        n + i64::from(Time::from_samples(n, ctx.sample_rate) < t) - start
                    };
                    [0].into_iter().chain(env.keys().iter().filter_map(|k| usize::try_from(of(k.time)).ok()).filter(|n| (1..frames).contains(n))).collect()
                }
                // Up to the last sample: it does not wait for the next block to go on.
                ParamValue::Float(env) if env.is_animated() => {
                    let mut all = every(STEP);
                    all.extend(frames.checked_sub(1).filter(|n| n % STEP != 0));
                    all
                }
                _ => every(frames.max(1)),
            };
            for at in instants {
                let Some(value) = number(s, v, ctx.time + Time::from_samples(at as i64, ctx.sample_rate)) else { continue };
                if self.told.insert(s.id, value) != Some(value) {
                    changes.push(Change { at: at as u32, setting: s.id, value });
                }
            }
        }
        // Back to what it is when nothing is said.
        if self.told.len() > p.values().len() {
            for s in &self.found.card.settings {
                if self.told.contains_key(&s.id) && !p.values().contains_key(&s.id.to_string()) {
                    self.told.remove(&s.id);
                    changes.push(Change { at: 0, setting: s.id, value: s.default });
                }
            }
        }
        changes.sort_by_key(|c| c.at);
        changes
    }

    fn play(&mut self, buf: &mut AudioBuffer, p: &Params, ctx: &AudioContext) -> Went {
        // What it owes first: it is about a sound that has gone by.
        if let Some((count, since)) = self.owed {
            let At::Playing(line) = &self.at else { return Went::Late };
            let came = line.from.try_iter().take(count as usize).count() as u32;
            if came < count {
                if since.elapsed() < LOST {
                    self.owed = Some((count - came, since));
                    return Went::Late;
                }
                line.program.end();
                return Went::Fell(tr!("it no longer answers").into());
            }
            (self.owed, self.anew) = (None, true);
        }
        let mut changes = self.changes(p, ctx, buf.frames());
        let At::Playing(line) = &self.at else { return Went::Late };
        if self.state.as_ref() != p.state() {
            self.state = p.state().cloned();
            // Its window has it already, or is given it by the editor.
            if self.window.is_none() {
                let state = self.state.clone().map_or(Kept::Fresh, Kept::This);
                let values = self.found.all_values(&self.told.iter().map(|(s, v)| (*s, *v)).collect::<Vec<_>>());
                line.program.tell(&Ask::Load { whose: Whose::Voice(line.voice), state, values });
                changes.retain(|c| c.at > 0);
            }
        }
        if let Some(w) = &self.window {
            w.pulse.beat();
        }
        self.number = self.number.wrapping_add(1);
        let start = ctx.time.to_samples(ctx.sample_rate);
        // The sound itself goes, and comes back: on the way it is nowhere else.
        let block = Block { voice: line.voice, number: self.number, anew: std::mem::take(&mut self.anew), start, pulse: ctx.pulse, changes, sound: std::mem::take(buf), ..Block::default() };
        let sent = line.program.play(&block);
        *buf = block.sound;
        if !sent {
            return Went::Fell(line.program.fall().to_string());
        }
        match if self.sound.live { line.from.recv_timeout(LIVE) } else { next(&line.from, EXACT) } {
            Ok(b) if b.failed || b.number != self.number || b.sound.frames() != buf.frames() || b.sound.channels() != buf.channels() => {
                self.out(tr!("it could not work on this sound"));
                Went::Through
            }
            Ok(b) => {
                (*buf, self.late) = (b.sound, b.late as usize);
                Went::Through
            }
            Err(RecvTimeoutError::Timeout) if self.sound.live || given_up() => {
                self.owed = Some((1, Instant::now()));
                Went::Late
            }
            Err(RecvTimeoutError::Timeout) => {
                line.program.end();
                Went::Fell(tr!("it no longer answers").into())
            }
            Err(RecvTimeoutError::Disconnected) => Went::Fell(line.program.fall().to_string()),
        }
    }

    /// Started again on the way, it hears again what it had heard, that nobody else does: what comes next is as if
    /// it had never fallen. `false`: it fell again.
    fn hear_again(&mut self, p: &Params) -> bool {
        if !std::mem::take(&mut self.fresh) {
            return true;
        }
        let past = std::mem::take(&mut self.past);
        let mut fell = None;
        for (ctx, sound) in &past {
            if !matches!(self.at, At::Playing(_)) || given_up() {
                break;
            }
            if let Went::Fell(why) = self.play(&mut sound.clone(), p, ctx) {
                fell = Some(why);
                break;
            }
        }
        self.past = past;
        fell.map(|why| self.fell(&why)).is_none()
    }

    /// What it has just heard, for [`Voice::hear_again`].
    fn remember(&mut self, ctx: &AudioContext, sound: AudioBuffer) {
        self.past.push_back((*ctx, sound));
        let mut much: usize = self.past.iter().map(|(_, b)| b.frames()).sum();
        while much > PAST * self.sound.rate as usize {
            much -= self.past.pop_front().map_or(much, |(_, b)| b.frames());
        }
    }
}

impl AudioProcessor for Voice {
    fn prepare(&mut self, p: &Params, ctx: &AudioContext) {
        self.sound.live = listened_to();
        self.look();
        self.get_ready(p, self.past.front().map_or(ctx.time, |(first, _)| first.time));
    }

    fn placed(&mut self, owner: u64, index: usize) {
        if self.place != Some((owner, index)) {
            (self.place, self.looked) = (Some((owner, index)), None);
        }
    }

    fn process(&mut self, buf: &mut AudioBuffer, p: &Params, ctx: &AudioContext) {
        self.look();
        let goes_on = |(before, b): &(AudioContext, AudioBuffer)| before.time.to_samples(ctx.sample_rate) + b.frames() as i64 == ctx.time.to_samples(ctx.sample_rate);
        if self.sound.live || !self.past.back().is_some_and(goes_on) {
            self.past.clear();
        }
        let sound = (!self.sound.live).then(|| buf.clone());
        for _ in 0..3 {
            self.get_ready(p, self.past.front().map_or(ctx.time, |(first, _)| first.time));
            if !matches!(self.at, At::Playing(_)) {
                return;
            }
            if !self.hear_again(p) || !matches!(self.at, At::Playing(_)) {
                continue;
            }
            match self.play(buf, p, ctx) {
                Went::Through => {
                    if let Some(sound) = sound {
                        self.remember(ctx, sound);
                    }
                    return;
                }
                Went::Late => return,
                Went::Fell(why) => self.fell(&why),
            }
        }
    }

    fn reset(&mut self) {
        self.anew = true;
        self.past.clear();
    }

    fn latency(&self) -> usize {
        self.late
    }
}

// ---- Values as they are written -----------------------------------------------------------------

/// What is asked about values, and what was answered.
#[derive(Default)]
struct Texts {
    known: HashMap<(&'static str, u32, u64), String>,
    /// The last one of each setting, shown until the next one comes.
    last: HashMap<(&'static str, u32), String>,
    /// What is wanted, the last one of each setting.
    wanted: HashMap<(&'static str, u32), f64>,
    busy: bool,
}

static TEXTS: Mutex<Option<Texts>> = Mutex::new(None);

/// How the plug-in `id` writes a value of one of its settings. It is asked in the background: until it
/// answers, the last known text of that setting, or none.
pub fn text(id: &str, setting: &str, value: f32) -> Option<String> {
    let found = crate::found(id)?;
    let s = found.setting(setting)?;
    let key = (found.info.id, s.id);
    let value = f64::from(value).clamp(s.min, s.max);
    let mut texts = lock(&TEXTS);
    let texts = texts.get_or_insert_default();
    if let Some(text) = texts.known.get(&(key.0, key.1, value.to_bits())) {
        return Some(text.clone()).filter(|t| !t.is_empty());
    }
    texts.wanted.insert(key, value);
    if !std::mem::replace(&mut texts.busy, true) && std::thread::Builder::new().name("plug-in texts".into()).spawn(write_texts).is_err() {
        texts.busy = false;
    }
    texts.last.get(&key).cloned()
}

/// Asks for all that is wanted, until nothing is.
fn write_texts() {
    loop {
        let wanted: Vec<_> = {
            let mut texts = lock(&TEXTS);
            let texts = texts.get_or_insert_default();
            if texts.wanted.is_empty() {
                texts.busy = false;
                return;
            }
            texts.wanted.drain().collect()
        };
        for ((id, setting), value) in wanted {
            let ask = |f: &'static Found| {
                let program = f.door().program(START)?.ok()?;
                while program.is_busy() {
                    std::thread::sleep(Duration::from_millis(100));
                }
                match program.ask(&Ask::Texts { key: f.card.key.clone(), setting, values: vec![value] }, Duration::from_secs(10)) {
                    Ok(Answer::Texts(mut t)) => t.pop(),
                    Err(Trouble::Fallen(why)) => {
                        f.door().fell(&program, &why);
                        None
                    }
                    _ => None,
                }
            };
            let text = crate::found(id).and_then(ask).unwrap_or_default();
            let mut texts = lock(&TEXTS);
            let texts = texts.get_or_insert_default();
            if texts.known.len() > 20_000 {
                texts.known.clear();
            }
            if !text.is_empty() {
                texts.last.insert((id, setting), text.clone());
            }
            texts.known.insert((id, setting, value.to_bits()), text);
        }
        crate::wake();
    }
}

/// The value that someone wrote, as the plug-in understands it.
pub fn value(id: &str, setting: &str, text: &str) -> Option<f32> {
    let found = crate::found(id)?;
    let s = found.setting(setting)?;
    let program = found.door().program(Duration::from_secs(1))?.ok()?;
    // It would not answer now, and must not be ended for it.
    if program.is_busy() {
        return None;
    }
    match program.ask(&Ask::Value { key: found.card.key.clone(), setting: s.id, text: text.to_owned() }, Duration::from_secs(2)) {
        Ok(Answer::Value(v)) => v.map(|v| v.clamp(s.min, s.max) as f32),
        _ => None,
    }
}
