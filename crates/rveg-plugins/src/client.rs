//! The editor's side: the programs of the libraries, started when they are needed, and what is asked of them.
//! One that falls is started again once; if it falls again soon after, it is left alone until someone asks.

use std::collections::{HashMap, VecDeque};
use std::ffi::OsString;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Stdio};
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};

use rveg_core::program::hidden;
use rveg_core::tr;

use crate::seats;
use crate::serve::{FLAG, VERSION, lock};
use crate::wire::{Answer, Ask, Block, Format, Message, hear, play, say};

/// How the editor starts itself for a plug-in.
#[derive(Clone, Debug)]
pub struct Place {
    pub program: PathBuf,
    pub vars: Vec<(OsString, OsString)>,
}

static PLACE: OnceLock<Place> = OnceLock::new();

/// Another program than this one, for the tests. Before anything else, once.
pub fn set_place(place: Place) {
    let _ = PLACE.set(place);
}

fn place() -> &'static Place {
    PLACE.get_or_init(|| Place { program: std::env::current_exe().unwrap_or_default(), vars: Vec::new() })
}

/// Why something could not be done.
#[derive(Clone, Debug, PartialEq)]
pub enum Trouble {
    /// The plug-in said no.
    Refused(String),
    /// Its program is over.
    Fallen(String),
}

impl std::fmt::Display for Trouble {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        let (Trouble::Refused(why) | Trouble::Fallen(why)) = self;
        f.write_str(why)
    }
}

/// Where the answers go.
#[derive(Default)]
struct Post {
    /// Who waits for which answer. `None`: the program is over, nobody waits any more.
    asked: Mutex<Option<HashMap<u64, Sender<Answer>>>>,
    voices: Mutex<HashMap<u32, Sender<Block>>>,
    /// The last lines it printed.
    said: Mutex<VecDeque<String>>,
}

/// The program of a library, running.
pub struct Program {
    pub format: Format,
    /// Another one has another.
    pub serial: u64,
    child: Mutex<Child>,
    to: Mutex<(Option<ChildStdin>, Vec<u8>)>,
    post: Arc<Post>,
    silent: Mutex<Receiver<()>>,
    count: AtomicU64,
    born: Instant,
    /// It opens windows, which may ask questions first: nothing else is answered meanwhile.
    busy: AtomicU32,
}

/// Why Windows does not load a library, in words that say what to do about it.
fn plainly(why: String) -> String {
    let is = |code: &str| why.contains(&format!("(os error {code})"));
    if is("193") {
        tr!("it is made for another kind of computer, or it is not a plug-in").into()
    } else if is("126") {
        tr!("a file that it needs is missing: install it again").into()
    } else {
        why
    }
}

impl Program {
    pub fn start(library: &Path, patience: Duration) -> Result<Arc<Program>, Trouble> {
        let fallen = |e: std::io::Error| Trouble::Fallen(e.to_string());
        let place = place();
        let mut c = hidden(&place.program, true);
        c.args([FLAG, VERSION]).arg(library).envs(place.vars.iter().map(|(n, v)| (n, v)));
        let mut child = c.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().map_err(fallen)?;
        let (to, mut answers, errors) = (child.stdin.take(), child.stdout.take(), child.stderr.take());
        let post = Arc::new(Post { asked: Mutex::new(Some(HashMap::new())), ..Post::default() });
        let (first, ready) = channel();
        lock(&post.asked).as_mut().map(|a| a.insert(0, first));
        let (over, silent) = channel();
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let serial = NEXT.fetch_add(1, Ordering::Relaxed);
        // Dropped from here on, it is ended.
        let mut program = Program { format: Format::Clap, serial, child: Mutex::new(child), to: Mutex::new((to, Vec::new())), post: post.clone(), silent: Mutex::new(silent), count: AtomicU64::new(0), born: Instant::now(), busy: AtomicU32::new(0) };
        let thread = |name: &str| std::thread::Builder::new().name(name.into());
        let kept = post.clone();
        thread("plug-in answers").spawn(move || {
            let mut room = Vec::new();
            while let Some(Ok(message)) = answers.as_mut().map(|a| hear::<Answer>(a, &mut room)) {
                match message {
                    Message::Words(0, Answer::News(seat, deed)) => seats::hear(seat, deed),
                    Message::Words(number, answer) => {
                        let waiting = lock(&kept.asked).as_mut().and_then(|a| a.remove(&number));
                        if let Some(w) = waiting {
                            let _ = w.send(answer);
                        }
                    }
                    Message::Block(b) => {
                        let voice = lock(&kept.voices).get(&b.voice).cloned();
                        if let Some(v) = voice {
                            let _ = v.send(b);
                        }
                    }
                }
            }
            // It is over: whoever waits learns it at once.
            *lock(&kept.asked) = None;
            lock(&kept.voices).clear();
            seats::over(serial);
        }).map_err(fallen)?;
        thread("plug-in errors").spawn(move || {
            for line in errors.into_iter().flat_map(|e| BufReader::new(e).split(b'\n').map_while(Result::ok)) {
                let line = String::from_utf8_lossy(&line).trim().chars().take(300).collect::<String>();
                let mut said = lock(&post.said);
                if !line.is_empty() {
                    said.push_back(line);
                }
                if said.len() > 20 {
                    said.pop_front();
                }
            }
            let _ = over.send(());
        }).map_err(fallen)?;
        match program.wait(&ready, patience)? {
            Answer::Ready(format) => program.format = format,
            Answer::Failed(why) => return Err(Trouble::Refused(plainly(why))),
            _ => return Err(Trouble::Fallen(tr!("an unexpected answer").into())),
        }
        Ok(Arc::new(program))
    }

    /// Sends a request; its answer comes by what is given back.
    pub fn send(&self, ask: &Ask) -> Result<Receiver<Answer>, Trouble> {
        self.try_send(ask).ok_or_else(|| self.fall())
    }

    /// The same. `None`: it is over; to know why takes a moment ([`Program::fall`]).
    pub fn try_send(&self, ask: &Ask) -> Option<Receiver<Answer>> {
        let number = self.count.fetch_add(1, Ordering::Relaxed) + 1;
        let (tx, rx) = channel();
        lock(&self.post.asked).as_mut()?.insert(number, tx);
        let (to, room) = &mut *lock(&self.to);
        to.as_mut().is_some_and(|to| say(to, room, number, ask).is_ok()).then_some(rx)
    }

    /// Says something that has no answer.
    pub fn tell(&self, ask: &Ask) {
        let (to, room) = &mut *lock(&self.to);
        // A program that is over is seen by those who wait for something.
        let _ = to.as_mut().map(|to| say(to, room, 0, ask));
    }

    /// While someone opens a window, the others wait longer.
    pub fn busy(&self, yes: bool) {
        if yes { self.busy.fetch_add(1, Ordering::AcqRel) } else { self.busy.fetch_sub(1, Ordering::AcqRel) };
    }

    pub fn is_busy(&self) -> bool {
        self.busy.load(Ordering::Acquire) > 0
    }

    pub fn process(&self) -> u32 {
        lock(&self.child).id()
    }

    /// Waits for an answer. When it takes too long, the program is ended.
    pub fn wait(&self, from: &Receiver<Answer>, patience: Duration) -> Result<Answer, Trouble> {
        match from.recv_timeout(patience) {
            Ok(answer) => Ok(answer),
            Err(RecvTimeoutError::Timeout) => {
                self.end();
                Err(Trouble::Fallen(tr!("it no longer answers").into()))
            }
            Err(RecvTimeoutError::Disconnected) => Err(self.fall()),
        }
    }

    pub fn ask(&self, ask: &Ask, patience: Duration) -> Result<Answer, Trouble> {
        match self.wait(&self.send(ask)?, patience)? {
            Answer::Failed(why) => Err(Trouble::Refused(why)),
            answer => Ok(answer),
        }
    }

    /// The blocks of a voice will come this way.
    pub fn listen(&self, voice: u32) -> Receiver<Block> {
        let (tx, rx) = channel();
        lock(&self.post.voices).insert(voice, tx);
        rx
    }

    pub fn forget(&self, voice: u32) {
        lock(&self.post.voices).remove(&voice);
        self.tell(&Ask::End { voice });
    }

    pub fn play(&self, block: &Block) -> bool {
        let (to, room) = &mut *lock(&self.to);
        to.as_mut().is_some_and(|to| play(to, room, block).is_ok())
    }

    /// Why it is no longer there, in the words it left.
    pub fn fall(&self) -> Trouble {
        // It closed its end of the pipe: it is over, or about to be.
        let until = Instant::now() + Duration::from_secs(2);
        let code = loop {
            let status = lock(&self.child).try_wait();
            match status {
                Ok(Some(status)) => break status.code(),
                Ok(None) if Instant::now() < until => std::thread::sleep(Duration::from_millis(5)),
                _ => break None,
            }
        };
        self.end();
        // Its last words may still be on their way.
        let _ = lock(&self.silent).recv_timeout(Duration::from_millis(500));
        let last = lock(&self.post.said).back().cloned();
        let fell = code.map_or_else(|| tr!("it crashed").to_owned(), |c| tr!("it crashed ({code})", code = format!("0x{:08X}", c as u32)));
        Trouble::Fallen(last.map_or(fell.clone(), |l| format!("{fell}: {l}")))
    }

    /// Ends it at once: it may be the plug-in that no longer listens.
    pub fn end(&self) {
        let mut child = lock(&self.child);
        let _ = child.kill();
        let _ = child.wait();
    }
}

impl Drop for Program {
    fn drop(&mut self) {
        self.end();
    }
}

// ---- The programs of the project ----------------------------------------------------------------

/// Falls closer than that are one too many.
const SOON: Duration = Duration::from_secs(60);
/// How long a program that nobody uses stays, ready for the next one.
const LINGER: Duration = Duration::from_secs(120);

/// The door of a library: its program, being started, there, or given up.
pub struct Door {
    library: PathBuf,
    inside: Mutex<Inside>,
    moved: Condvar,
    /// How many times it was given another chance.
    chances: AtomicU32,
}

#[derive(Default)]
struct Inside {
    now: Now,
    last_fall: Option<Instant>,
    used: Option<Instant>,
}

#[derive(Clone, Default)]
enum Now {
    #[default]
    Closed,
    Opening,
    Open(Arc<Program>),
    /// It fell too often, or never started.
    Condemned(String),
}

static DOORS: Mutex<Vec<Arc<Door>>> = Mutex::new(Vec::new());

/// That of a library, the same for all.
pub fn door(library: &Path) -> Arc<Door> {
    let mut doors = lock(&DOORS);
    let found = doors.iter().find(|d| d.library == library).cloned();
    found.unwrap_or_else(|| {
        let door = Arc::new(Door { library: library.to_owned(), inside: Mutex::default(), moved: Condvar::new(), chances: AtomicU32::new(0) });
        doors.push(door.clone());
        door
    })
}

/// Closes the programs that nobody has used for a while. To be called now and then.
pub fn tidy() {
    let doors = lock(&DOORS).clone();
    for d in doors {
        let mut inside = lock(&d.inside);
        let idle = matches!(&inside.now, Now::Open(p) if Arc::strong_count(p) == 1) && inside.used.is_none_or(|u| u.elapsed() > LINGER);
        let gone = idle.then(|| std::mem::take(&mut inside.now));
        drop(inside);
        drop(gone);
    }
}

impl Door {
    /// Starts its program if it is not there. Does not wait.
    pub fn open(self: &Arc<Door>) {
        let mut inside = lock(&self.inside);
        inside.used = Some(Instant::now());
        if !matches!(inside.now, Now::Closed) {
            return;
        }
        inside.now = Now::Opening;
        drop(inside);
        let door = self.clone();
        let open = move || {
            let now = match Program::start(&door.library, Duration::from_secs(60)) {
                Ok(p) => Now::Open(p),
                Err(why) => Now::Condemned(why.to_string()),
            };
            lock(&door.inside).now = now;
            door.moved.notify_all();
        };
        if let Err(e) = std::thread::Builder::new().name("plug-in start".into()).spawn(open) {
            lock(&self.inside).now = Now::Condemned(e.to_string());
        }
    }

    /// Its program, waited for that long at most. `None`: not yet.
    pub fn program(self: &Arc<Door>, wait: Duration) -> Option<Result<Arc<Program>, String>> {
        self.open();
        let until = Instant::now() + wait;
        let mut inside = lock(&self.inside);
        loop {
            match &inside.now {
                Now::Open(p) => return Some(Ok(p.clone())),
                Now::Condemned(why) => return Some(Err(why.clone())),
                Now::Closed | Now::Opening => {}
            }
            let left = until.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return None;
            }
            inside = self.moved.wait_timeout(inside, left).unwrap_or_else(|e| e.into_inner()).0;
        }
    }

    /// `program` fell: the next one who needs it starts another, unless it falls too often. All those who
    /// used it say so, and it counts once.
    pub fn fell(&self, program: &Arc<Program>, why: &str) {
        let mut inside = lock(&self.inside);
        if !matches!(&inside.now, Now::Open(p) if Arc::ptr_eq(p, program)) {
            return;
        }
        let again = inside.last_fall.is_some_and(|f| f.elapsed() < SOON + program.born.elapsed().min(SOON));
        inside.now = if again { Now::Condemned(why.to_owned()) } else { Now::Closed };
        inside.last_fall = Some(Instant::now());
    }

    /// Someone asks for another chance.
    pub fn forgive(&self) {
        let mut inside = lock(&self.inside);
        if matches!(inside.now, Now::Condemned(_)) {
            inside.now = Now::Closed;
        }
        inside.last_fall = None;
        self.chances.fetch_add(1, Ordering::Relaxed);
    }

    pub fn chances(&self) -> u32 {
        self.chances.load(Ordering::Relaxed)
    }
}
