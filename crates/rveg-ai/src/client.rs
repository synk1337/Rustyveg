//! The editor's side: an engine started when there is work, watched, and started again when it falls.

use std::collections::VecDeque;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, channel};
use std::sync::{Arc, Mutex, MutexGuard, TryLockError};
use std::time::{Duration, Instant};

use rveg_core::tr;

use crate::serve::{FLAG, VERSION};
use crate::tensor::{Kind, Memory, Tensor};
use crate::wire::{About, Answer, Ask, Gave, Given, Letter, Port, receive, send};

/// Where the models are run.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Device {
    /// The graphics card; the processor if it cannot.
    #[default]
    Automatic,
    Processor,
}

/// Why there is no result.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Trouble {
    /// Whoever asked for it no longer wants it.
    Stopped,
    /// The engine fell, or no longer answers.
    Fallen(String),
    /// It answered that it cannot.
    Refused(String),
}

impl std::fmt::Display for Trouble {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Trouble::Stopped => f.write_str(tr!("stopped")),
            Trouble::Fallen(why) => f.write_str(&tr!("the AI engine stopped ({reason})", reason = why)),
            Trouble::Refused(why) => f.write_str(why),
        }
    }
}

impl std::error::Error for Trouble {}

/// What a model is given.
pub enum Feed<'a> {
    Data(&'a Tensor),
    /// What another one gave, still in the engine.
    Kept(&'a Kept),
}

/// What becomes of an output.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Want {
    Back,
    /// It stays in the engine, on the graphics card, for another model.
    Stay,
}

/// What a model gave.
pub enum Got {
    Data(Tensor),
    Kept(Kept),
}

impl Got {
    pub fn data(self) -> Option<Tensor> {
        match self {
            Got::Data(t) => Some(t),
            Got::Kept(_) => None,
        }
    }

    pub fn kept(self) -> Option<Kept> {
        match self {
            Got::Kept(k) => Some(k),
            Got::Data(_) => None,
        }
    }
}

/// Numbers that stayed in the engine; it lets go of them once this is dropped.
pub struct Kept {
    id: u64,
    shape: Vec<usize>,
    unused: Arc<Mutex<Vec<u64>>>,
}

impl Kept {
    pub fn shape(&self) -> &[usize] {
        &self.shape
    }
}

impl Drop for Kept {
    fn drop(&mut self) {
        lock(&self.unused).push(self.id);
    }
}

/// A model asked to run ([`Job::ask`]), whose results are to be waited for ([`Job::answer`]).
#[must_use]
pub struct Asked {
    id: u64,
    wanted: usize,
}

/// A model read by the engine, for one piece of work.
#[derive(Clone, Debug)]
pub struct Model {
    index: usize,
    pub inputs: Vec<Port>,
    pub outputs: Vec<Port>,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// The engine: one for the whole editor, which its users take in turn.
pub struct Engine {
    program: PathBuf,
    folder: PathBuf,
    /// For the tests: variables of the engine's environment.
    vars: Vec<(String, String)>,
    /// How long a request may take before the engine is held to be stuck.
    patience: Duration,
    device: AtomicU8,
    /// Until when the graphics card is needed elsewhere.
    give_way: Arc<Mutex<Instant>>,
    /// The graphics card failed since the editor was started: it is not tried again.
    unlucky: AtomicBool,
    process: Mutex<Option<Process>>,
    about: Mutex<Option<About>>,
}

impl Engine {
    /// The engine of the editor: `program`, with its libraries beside it.
    pub fn beside(program: PathBuf) -> Engine {
        let folder = program.with_file_name("ai-engine");
        Engine::new(program, folder)
    }

    /// Whether its libraries are there. An editor built from the sources may do without.
    pub fn ready(&self) -> bool {
        ["onnxruntime.dll", "DirectML.dll"].iter().all(|f| self.folder.join(f).is_file())
    }

    /// A file that came with it.
    pub fn file(&self, name: &str) -> PathBuf {
        self.folder.join(name)
    }

    /// The engine whose libraries are in `folder`, run by `program`.
    pub fn new(program: PathBuf, folder: PathBuf) -> Engine {
        Engine { program, folder, vars: Vec::new(), patience: Duration::from_secs(180), device: AtomicU8::new(0), give_way: Arc::new(Mutex::new(Instant::now())), unlucky: AtomicBool::new(false), process: Mutex::new(None), about: Mutex::new(None) }
    }

    #[doc(hidden)]
    pub fn for_a_test(mut self, vars: &[(&str, &str)], patience: Duration) -> Engine {
        self.vars = vars.iter().map(|(n, v)| (n.to_string(), v.to_string())).collect();
        self.patience = patience;
        self
    }

    pub fn device(&self) -> Device {
        if self.device.load(Ordering::Relaxed) == 0 { Device::Automatic } else { Device::Processor }
    }

    /// From the next work on. Asking for the graphics card again gives it another chance.
    pub fn set_device(&self, device: Device) {
        self.device.store(u8::from(device == Device::Processor), Ordering::Relaxed);
        self.unlucky.store(false, Ordering::Relaxed);
    }

    /// The graphics card is needed elsewhere for so long: the video plays, someone edits. The engine only
    /// has what is left of it; it is told at once, in the middle of its work.
    pub fn give_way(&self, time: Duration) {
        *lock(&self.give_way) = Instant::now() + time;
    }

    /// What it was last running on; `None` before its first work.
    pub fn about(&self) -> Option<About> {
        lock(&self.about).clone()
    }

    /// Ends the program, once the work in progress is over.
    pub fn rest(&self) {
        *lock(&self.process) = None;
    }

    /// Does `work` with the engine, once it is free. When the engine falls, or cannot do it on the
    /// graphics card, the work is asked for again: it goes on from what it has already kept, or from
    /// the start. What it kept in the engine, and its models, are gone.
    pub fn work<T>(&self, stop: &AtomicBool, mut work: impl FnMut(&mut Job) -> Result<T, Trouble>) -> Result<T, Trouble> {
        let mut turn = self.turn(stop)?;
        let mut falls = 0;
        loop {
            let card = self.device() == Device::Automatic && !self.unlucky.load(Ordering::Relaxed);
            let result = self.once(&mut turn, card, stop, &mut work);
            match &result {
                Ok(_) | Err(Trouble::Stopped) => return result,
                Err(Trouble::Fallen(_)) => {
                    *turn = None;
                    falls += 1;
                    // Once can be bad luck: a driver updated meanwhile, a program that took all the memory.
                    if card && falls > 1 {
                        self.unlucky.store(true, Ordering::Relaxed);
                    } else if !card || falls > 2 {
                        return result;
                    }
                }
                Err(Trouble::Refused(_)) if card => {
                    *turn = None;
                    self.unlucky.store(true, Ordering::Relaxed);
                    // A request that is wrong is wrong on the processor too: the card did nothing.
                    let again = self.once(&mut turn, false, stop, &mut work);
                    if matches!(again, Err(Trouble::Refused(_))) {
                        self.unlucky.store(false, Ordering::Relaxed);
                        return result;
                    }
                    return again;
                }
                Err(Trouble::Refused(_)) => return result,
            }
        }
    }

    fn turn(&self, stop: &AtomicBool) -> Result<MutexGuard<'_, Option<Process>>, Trouble> {
        loop {
            match self.process.try_lock() {
                Ok(p) => return Ok(p),
                Err(TryLockError::Poisoned(e)) => return Ok(e.into_inner()),
                Err(TryLockError::WouldBlock) if stop.load(Ordering::Relaxed) => return Err(Trouble::Stopped),
                Err(TryLockError::WouldBlock) => std::thread::sleep(Duration::from_millis(10)),
            }
        }
    }

    fn once<T>(&self, turn: &mut Option<Process>, card: bool, stop: &AtomicBool, work: &mut impl FnMut(&mut Job) -> Result<T, Trouble>) -> Result<T, Trouble> {
        if stop.load(Ordering::Relaxed) {
            return Err(Trouble::Stopped);
        }
        // The one that is there may be resting, or on its way out: only its answer tells.
        let ready = match turn {
            Some(p) if p.card == card => p.ask(Ask::Open, &[], stop, self.patience).is_ok(),
            _ => false,
        };
        if !ready {
            *turn = None;
            let mut p = Process::start(self, card, stop)?;
            *lock(&self.about) = Some(p.about.clone());
            p.ask(Ask::Open, &[], stop, self.patience)?;
            *turn = Some(p);
        }
        let Some(process) = turn.as_mut() else { return Err(Trouble::Stopped) };
        let mut job = Job { process, stop, patience: self.patience, unused: Arc::default() };
        let result = work(&mut job);
        // Stopped, or in the middle of something: the next one finds it as new.
        let closed = process.ask(Ask::Close, &[], &AtomicBool::new(false), Duration::from_secs(5));
        if closed.is_err() {
            *turn = None;
        }
        result
    }
}

/// The program, running.
struct Process {
    child: Child,
    to: Option<ChildStdin>,
    from: Receiver<(Answer, Vec<Memory>)>,
    /// The last lines it printed, and word that there will be no more.
    said: Arc<Mutex<VecDeque<String>>>,
    silent: Receiver<()>,
    card: bool,
    about: About,
    /// How many requests it was sent, and how many answers it gave: one for each, in their order.
    count: u64,
    answered: u64,
    /// What it should do, and what it was told.
    give_way: Arc<Mutex<Instant>>,
    gives_way: bool,
}

impl Process {
    fn start(engine: &Engine, card: bool, stop: &AtomicBool) -> Result<Process, Trouble> {
        let fallen = |e: std::io::Error| Trouble::Fallen(e.to_string());
        let mut c = hidden(&engine.program);
        c.args([FLAG, VERSION]).arg(if card { "card" } else { "processor" }).arg(&engine.folder);
        c.envs(engine.vars.iter().map(|(n, v)| (n, v)));
        let mut child = c.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().map_err(fallen)?;
        let (to, mut answers, errors) = (child.stdin.take(), child.stdout.take(), child.stderr.take());
        let (tx, from) = channel();
        let said = Arc::new(Mutex::new(VecDeque::new()));
        let kept = said.clone();
        let (over, silent) = channel();
        let mut process = Process { child, to, from, said, silent, card, about: About::default(), count: 0, answered: 0, give_way: engine.give_way.clone(), gives_way: false };
        let thread = |name: &str| std::thread::Builder::new().name(name.into());
        thread("AI answers").spawn(move || {
            while let Some(message) = answers.as_mut().and_then(|a| receive(a).ok()) {
                if tx.send(message).is_err() {
                    break;
                }
            }
        }).map_err(fallen)?;
        thread("AI errors").spawn(move || {
            for line in errors.into_iter().flat_map(|e| BufReader::new(e).split(b'\n').map_while(Result::ok)) {
                let line = String::from_utf8_lossy(&line).trim().chars().take(300).collect::<String>();
                let mut kept = lock(&kept);
                if !line.is_empty() {
                    kept.push_back(line);
                }
                if kept.len() > 20 {
                    kept.pop_front();
                }
            }
            let _ = over.send(());
        }).map_err(fallen)?;
        // Its first word answers nothing.
        process.count = 1;
        match process.wait(1, stop, engine.patience)? {
            (Answer::Ready(about), _) => process.about = about,
            (Answer::Failed { why, .. }, _) => return Err(Trouble::Refused(why)),
            _ => return Err(Trouble::Fallen(tr!("an unexpected answer").into())),
        }
        Ok(process)
    }

    /// The answer to request `id`; those before that nobody waited for are let go. A stop asked for
    /// meanwhile is passed on; not obeyed soon, the program is ended.
    fn wait(&mut self, id: u64, stop: &AtomicBool, patience: Duration) -> Result<(Answer, Vec<Memory>), Trouble> {
        const TO_STOP: Duration = Duration::from_secs(2);
        if self.answered >= id {
            return Err(Trouble::Refused("an answer that was passed over".into()));
        }
        let mut until = Instant::now() + patience;
        let mut stopping = false;
        loop {
            let give_way = Instant::now() < *lock(&self.give_way);
            if give_way != self.gives_way {
                self.gives_way = give_way;
                self.to.as_mut().and_then(|to| send(to, &Letter::GiveWay(give_way), &[]).ok());
            }
            let answer = self.from.recv_timeout(Duration::from_millis(if stopping { 5 } else { 20 }));
            self.answered += u64::from(answer.is_ok());
            match answer {
                Ok(_) if self.answered < id => {}
                Ok((Answer::Stopped, _)) => return Err(Trouble::Stopped),
                Ok(_) if stopping => return Err(Trouble::Stopped),
                Ok(answer) => return Ok(answer),
                Err(RecvTimeoutError::Disconnected) => return Err(if stopping { Trouble::Stopped } else { self.fall() }),
                Err(RecvTimeoutError::Timeout) => {}
            }
            if !stopping && stop.load(Ordering::Relaxed) {
                stopping = true;
                until = Instant::now() + TO_STOP;
                let last = self.count;
                self.to.as_mut().and_then(|to| send(to, &Letter::Stop(last), &[]).ok());
            }
            if Instant::now() > until {
                self.end();
                return Err(if stopping { Trouble::Stopped } else { Trouble::Fallen(tr!("it no longer answers").into()) });
            }
        }
    }

    fn ask(&mut self, ask: Ask, parts: &[&[u8]], stop: &AtomicBool, patience: Duration) -> Result<(Answer, Vec<Memory>), Trouble> {
        let id = self.send(ask, parts)?;
        self.answer(id, stop, patience)
    }

    fn send(&mut self, ask: Ask, parts: &[&[u8]]) -> Result<u64, Trouble> {
        self.count += 1;
        let letter = Letter::Ask(self.count, ask);
        let sent = self.to.as_mut().is_some_and(|to| send(to, &letter, parts).is_ok());
        if sent { Ok(self.count) } else { Err(self.fall()) }
    }

    fn answer(&mut self, id: u64, stop: &AtomicBool, patience: Duration) -> Result<(Answer, Vec<Memory>), Trouble> {
        match self.wait(id, stop, patience)? {
            (Answer::Failed { why, lost: true }, _) => Err(Trouble::Fallen(why)),
            (Answer::Failed { why, .. }, _) => Err(Trouble::Refused(why)),
            answer => Ok(answer),
        }
    }

    /// Why it is no longer there, in the words it left.
    fn fall(&mut self) -> Trouble {
        // It closed its end of the pipe: it is over, or about to be.
        let until = Instant::now() + Duration::from_secs(2);
        let code = loop {
            match self.child.try_wait() {
                Ok(Some(status)) => break status.code(),
                Ok(None) if Instant::now() < until => std::thread::sleep(Duration::from_millis(5)),
                _ => break None,
            }
        };
        self.end();
        let code = code.map_or(String::new(), |c| format!("0x{:08X}", c as u32));
        // Its last words may still be on their way.
        let _ = self.silent.recv_timeout(Duration::from_secs(1));
        let last = lock(&self.said).back().cloned();
        Trouble::Fallen(last.map_or(code.clone(), |l| if code.is_empty() { l } else { format!("{code}, {l}") }))
    }

    fn end(&mut self) {
        self.to = None;
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Drop for Process {
    fn drop(&mut self) {
        self.end();
    }
}

/// A program without a window, which goes after the editor.
pub(crate) fn hidden(program: &Path) -> Command {
    let mut c = Command::new(program);
    c.stdin(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        const BELOW_NORMAL_PRIORITY_CLASS: u32 = 0x4000;
        c.creation_flags(CREATE_NO_WINDOW | BELOW_NORMAL_PRIORITY_CLASS);
    }
    c
}

/// The engine at work for someone, who has it to themselves.
pub struct Job<'a> {
    process: &'a mut Process,
    stop: &'a AtomicBool,
    patience: Duration,
    unused: Arc<Mutex<Vec<u64>>>,
}

impl Job<'_> {
    /// Where the work is done this time.
    pub fn about(&self) -> &About {
        &self.process.about
    }

    /// Reads a model; at once if the engine still has it.
    pub fn load(&mut self, path: &Path) -> Result<Model, Trouble> {
        self.read(path, None)
    }

    /// Reads one of the models of a file that has several ([`crate::pack_sam`]).
    pub fn load_part(&mut self, path: &Path, name: &str) -> Result<Model, Trouble> {
        self.read(path, Some(name.to_owned()))
    }

    fn read(&mut self, path: &Path, part: Option<String>) -> Result<Model, Trouble> {
        match self.process.ask(Ask::Load { path: path.to_owned(), part }, &[], self.stop, self.patience)? {
            (Answer::Loaded { model, inputs, outputs }, _) => Ok(Model { index: model, inputs, outputs }),
            _ => Err(Trouble::Fallen(tr!("an unexpected answer").into())),
        }
    }

    /// Runs a model: what it is given and what is wanted of it, by the names of its inputs and outputs.
    /// Numbers in 32 bits are given in halves to a model that takes them so. The results are in the
    /// order of `outputs`.
    pub fn run(&mut self, model: &Model, inputs: &[(&str, Feed)], outputs: &[(&str, Want)]) -> Result<Vec<Got>, Trouble> {
        let asked = self.ask(model, inputs, outputs)?;
        self.answer(asked)
    }

    /// The same without waiting for it: something else can be asked for meanwhile, and the engine goes from
    /// one to the other without a pause.
    pub fn ask(&mut self, model: &Model, inputs: &[(&str, Feed)], outputs: &[(&str, Want)]) -> Result<Asked, Trouble> {
        // Kept by an engine that fell, or during an earlier work: these numbers are gone.
        if let Some((name, _)) = inputs.iter().find(|(_, f)| matches!(f, Feed::Kept(k) if !Arc::ptr_eq(&k.unused, &self.unused))) {
            return Err(Trouble::Refused(format!("{name}: from an earlier work")));
        }
        let in_halves = |name: &str| model.inputs.iter().any(|p| p.name == name && p.kind == Some(Kind::F16));
        let halves: Vec<Option<Tensor>> = inputs.iter().map(|(name, f)| match f {
            Feed::Data(t) if t.kind() == Kind::F32 && in_halves(name) => Some(crate::packed::halved(t)),
            _ => None,
        }).collect();
        let mut parts = Vec::new();
        let given = inputs.iter().zip(&halves).map(|((name, feed), halves)| {
            let given = match feed {
                Feed::Data(t) => {
                    let t = halves.as_ref().unwrap_or(t);
                    parts.push(t.bytes());
                    Given::Sent(t.kind(), t.shape().to_vec())
                }
                Feed::Kept(k) => Given::Kept(k.id),
            };
            (name.to_string(), given)
        }).collect();
        let ask = Ask::Run {
            model: model.index,
            inputs: given,
            outputs: outputs.iter().map(|(name, want)| (name.to_string(), *want == Want::Stay)).collect(),
            forget: std::mem::take(&mut *lock(&self.unused)),
        };
        Ok(Asked { id: self.process.send(ask, &parts)?, wanted: outputs.len() })
    }

    /// What was asked for, in the order it was: an answer that is passed over is lost.
    pub fn answer(&mut self, asked: Asked) -> Result<Vec<Got>, Trouble> {
        let unexpected = || Trouble::Fallen(tr!("an unexpected answer").into());
        let (Answer::Ran(gave), sent) = self.process.answer(asked.id, self.stop, self.patience)? else { return Err(unexpected()) };
        let mut sent = sent.into_iter();
        let got: Option<Vec<Got>> = gave.into_iter().map(|g| match g {
            Gave::Sent(kind, shape) => Tensor::new(kind, shape, sent.next()?).map(Got::Data),
            Gave::Kept(id, _, shape) => Some(Got::Kept(Kept { id, shape, unused: self.unused.clone() })),
        }).collect();
        got.filter(|g| g.len() == asked.wanted).ok_or_else(unexpected)
    }
}
