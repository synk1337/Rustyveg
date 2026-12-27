//! The engine's side: a program that reads requests, runs models and answers, until the editor closes
//! its end of the pipe or has nothing for it.

use std::io::{self, Write};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::channel;
use std::time::Duration;

use crate::ort::{Failure, Runtime};
use crate::system;
use crate::tensor::Memory;
use crate::wire::{About, Answer, Ask, Letter, receive, send};

/// How the editor starts itself as an engine: this, its version, `card` or `processor`, and the folder of
/// the libraries.
pub(crate) const FLAG: &str = "--ai-engine";
pub(crate) const VERSION: &str = env!("CARGO_PKG_VERSION");
/// Set by the tests, for an engine that needs no library ([`toy`]).
pub(crate) const TOY: &str = "RUSTYVEG_AI_TOY";
/// Without work for that long, the engine ends: it holds memory of the graphics card.
const REST: Duration = Duration::from_secs(60);

/// To be called before anything else in `main`: when the program was started as an AI engine, it is
/// one until its end.
pub fn serve_if_asked() {
    let mut args = std::env::args_os().skip(1);
    if args.next().is_none_or(|a| a != FLAG) {
        return;
    }
    let same = args.next().is_some_and(|a| a == VERSION);
    let card = args.next().is_some_and(|a| a == "card");
    let folder = args.next().map(PathBuf::from).unwrap_or_default();
    system::settle();
    system::give_way(false);
    if let Ok(mut back) = system::way_back() {
        if !same {
            // Its file was replaced while the editor was open.
            let _ = send(&mut back, &Answer::Failed { why: format!("the editor on the disk is version {VERSION}"), lost: true }, &[]);
        } else if std::env::var_os(TOY).is_some() {
            serve(toy::Toy, &mut back);
        } else {
            match Runtime::open(&folder, card) {
                Ok(r) => serve(r, &mut back),
                Err(why) => drop(send(&mut back, &Answer::Failed { why, lost: true }, &[])),
            }
        }
    }
    system::leave(0)
}

/// What runs the models.
pub(crate) trait Models {
    fn about(&self) -> About;
    /// What stops the model being run, from another thread.
    fn stopper(&self) -> impl Fn() + Send + 'static;
    /// Before each request: what stopped the last one does not stop the next.
    fn get_ready(&mut self);
    /// Answers a request.
    fn answer(&mut self, ask: Ask, sent: Vec<Memory>, back: &mut dyn FnMut(&Answer, &[&[u8]])) -> Result<(), Failure>;
}

impl Models for Runtime {
    fn about(&self) -> About {
        Runtime::about(self)
    }

    fn stopper(&self) -> impl Fn() + Send + 'static {
        Runtime::stopper(self)
    }

    fn get_ready(&mut self) {
        Runtime::get_ready(self);
    }

    fn answer(&mut self, ask: Ask, mut sent: Vec<Memory>, back: &mut dyn FnMut(&Answer, &[&[u8]])) -> Result<(), Failure> {
        match ask {
            Ask::Open => back(&Answer::Done, &[]),
            // The models stay, for the next work; what they gave goes.
            Ask::Close => {
                self.forget(None);
                back(&Answer::Done, &[]);
            }
            Ask::Load { path, part } => back(&self.load(&path, part)?, &[]),
            Ask::Run { model, inputs, outputs, forget } => {
                self.forget(Some(&forget));
                self.run(model, &inputs, &mut sent, &outputs, back)?;
            }
        }
        Ok(())
    }
}

/// The request being answered and the last one no longer wanted, by their numbers.
#[derive(Default)]
struct Wanted {
    now: AtomicU64,
    stopped: AtomicU64,
}

fn serve(mut models: impl Models, back: &mut impl Write) {
    if send(back, &Answer::Ready(models.about()), &[]).is_err() {
        return;
    }
    let (tx, rx) = channel();
    let wanted = Arc::new(Wanted::default());
    let (stop, seen) = (models.stopper(), wanted.clone());
    let reader = std::thread::Builder::new().name("requests".into()).spawn(move || {
        let mut from = io::stdin().lock();
        loop {
            match receive::<Letter>(&mut from) {
                Ok((Letter::Ask(id, ask), sent)) => drop(tx.send((id, ask, sent))),
                Ok((Letter::Stop(id), _)) => {
                    // Whichever thread is first, one of the two sees what the other wrote.
                    seen.stopped.fetch_max(id, Ordering::SeqCst);
                    if seen.now.load(Ordering::SeqCst) <= id {
                        stop();
                    }
                }
                Ok((Letter::GiveWay(yes), _)) => system::give_way(yes),
                // The editor closed, or was closed: nobody waits for an answer any more.
                Err(_) => system::leave(0),
            }
        }
    });
    if reader.is_err() {
        return;
    }
    let mut open = false;
    loop {
        let next = if open { rx.recv().ok() } else { rx.recv_timeout(REST).ok() };
        let Some((id, ask, sent)) = next else { return };
        match ask {
            Ask::Open => open = true,
            Ask::Close => open = false,
            _ => {}
        }
        wanted.now.store(id, Ordering::SeqCst);
        models.get_ready();
        let unwanted = || wanted.stopped.load(Ordering::SeqCst) >= id;
        let mut told = Ok(());
        let done = if unwanted() { Err(String::new().into()) } else { models.answer(ask, sent, &mut |a, parts| told = send(back, a, parts)) };
        let lost = done.as_ref().is_err_and(|f| f.lost);
        if let Err(Failure { why, .. }) = done {
            let answer = if unwanted() && !lost { Answer::Stopped } else { Answer::Failed { why, lost } };
            told = send(back, &answer, &[]);
        }
        if told.is_err() || lost {
            return;
        }
    }
}

/// An engine without any library, for the tests: its models are named after what they do, the wrong
/// things included.
mod toy {
    use std::sync::atomic::AtomicBool;

    use super::*;
    use crate::tensor::Kind;
    use crate::wire::{Gave, Given};

    pub struct Toy;

    static STOP: AtomicBool = AtomicBool::new(false);
    static NAMES: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());

    fn pause(ms: u64) {
        std::thread::sleep(Duration::from_millis(ms));
    }

    impl Models for Toy {
        fn about(&self) -> About {
            let card = std::env::args().nth(3).is_some_and(|a| a == "card");
            About { card: card.then(|| "Toy".into()), memory: 0, version: std::process::id().to_string() }
        }

        fn stopper(&self) -> impl Fn() + Send + 'static {
            || STOP.store(true, Ordering::SeqCst)
        }

        fn get_ready(&mut self) {
            STOP.store(false, Ordering::SeqCst);
        }

        fn answer(&mut self, ask: Ask, sent: Vec<Memory>, back: &mut dyn FnMut(&Answer, &[&[u8]])) -> Result<(), Failure> {
            let mut names = NAMES.lock().unwrap_or_else(|e| e.into_inner());
            let card = self.about().card.is_some();
            let (model, inputs) = match ask {
                Ask::Open | Ask::Close => {
                    back(&Answer::Done, &[]);
                    return Ok(());
                }
                Ask::Load { path, .. } => {
                    names.push(path.to_string_lossy().into_owned());
                    back(&Answer::Loaded { model: names.len() - 1, inputs: Vec::new(), outputs: Vec::new() }, &[]);
                    return Ok(());
                }
                Ask::Run { model, inputs, .. } => (model, inputs),
            };
            match names.get(model).map(String::as_str) {
                // Gives back what it is given.
                Some("echo") => {}
                // Prints as drivers do, in the middle of the work.
                Some("chatty") => {
                    println!("Info: a line that is not a message");
                    eprintln!("a warning");
                }
                Some("abort") => {
                    eprintln!("the driver of the graphics card failed");
                    std::process::abort();
                }
                Some("abort on card") if card => std::process::abort(),
                Some("refuse on card") if card => return Err("out of memory".to_owned().into()),
                Some("lost on card") if card => return Err("887A0005: the card is gone".to_owned().into()),
                Some("refuse") => return Err("an input is missing".to_owned().into()),
                Some("slow") => (0..1000).take_while(|_| !STOP.load(Ordering::SeqCst)).for_each(|_| pause(10)),
                Some("deaf") => pause(60_000),
                _ => {}
            }
            if STOP.load(Ordering::SeqCst) {
                return Err("told to stop".to_owned().into());
            }
            let shapes = inputs.into_iter().filter_map(|(_, g)| match g {
                Given::Sent(kind, shape) => Some(Gave::Sent(kind, shape)),
                Given::Kept(_) => None,
            });
            let parts: Vec<&[u8]> = sent.iter().map(Memory::bytes).collect();
            let gave: Vec<Gave> = shapes.collect();
            debug_assert!(gave.iter().all(|g| matches!(g, Gave::Sent(Kind::F32, _))));
            back(&Answer::Ran(gave), &parts);
            Ok(())
        }
    }
}
