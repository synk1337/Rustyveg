//! The part of the cut-outs that the AI engine does ([`rveg_ai::cutout`]), away from the interface: what is
//! under the mouse in a picture ([`Looker`]), and an object followed over the pictures of its media
//! ([`follow`]).

use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender, SyncSender, channel, sync_channel};

use eframe::egui;
use rveg_ai::cutout::{Eye, MODELS, Memory, PICTURE_SIDE, Told};
use rveg_ai::{Engine, Trouble};
use rveg_core::outline::Outline;
use rveg_engine::Id;
use rveg_engine::cutout::{Click, Shown};
use rveg_video::VideoSource;

pub type Source = Arc<dyn VideoSource>;

/// Whether the engine and its models are on this computer.
pub fn is_ready(engine: &Engine) -> bool {
    engine.ready() && engine.file(MODELS).is_file()
}

/// How many times wider than high the pictures of `source` are.
pub fn aspect(source: &dyn VideoSource) -> f32 {
    let (w, h) = source.size();
    w.max(1) as f32 / h.max(1) as f32
}

/// A picture as the models look at it.
fn read(source: &dyn VideoSource, i: i64) -> Vec<u8> {
    let side = PICTURE_SIDE as u32;
    source.picture_for(i, (side, side), false).squashed(PICTURE_SIDE, PICTURE_SIDE)
}

/// From heights of a picture, from its center, to parts of it from its corner.
fn part(at: [f32; 2], aspect: f32) -> [f32; 2] {
    [at[0] / aspect + 0.5, at[1] + 0.5]
}

/// What was shown of an object, as the models are told.
pub fn told(shown: &Shown, aspect: f32) -> Told {
    Told { clicks: shown.clicks.iter().map(|c| (part(c.at, aspect), !c.out)).collect(), frame: shown.frame.map(|f| f.map(|at| part(at, aspect))) }
}

/// A picture of a media.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Place {
    pub media: Id,
    pub picture: i64,
}

/// One of the things that may be meant in a picture ([`Shown::choice`]).
pub struct Guess {
    /// Above 0 where it is ([`rveg_ai::cutout::MASK_SIDE`]).
    pub mask: Vec<f32>,
}

#[derive(Clone)]
struct Order {
    place: Place,
    source: Source,
    shown: Option<Shown>,
}

pub enum Heard {
    /// The models are read, the picture is looked at.
    Ready,
    /// The whole of something first, then its parts.
    Guessed(Place, Shown, Vec<Guess>),
    Failed(Trouble),
}

/// Looks at the picture under the mouse, and says what is there. It has the engine to itself.
pub struct Looker {
    orders: Option<Sender<Order>>,
    heard: Receiver<Heard>,
    stop: Arc<AtomicBool>,
}

impl Looker {
    pub fn new(engine: Arc<Engine>, ctx: egui::Context) -> Looker {
        let (orders, rx) = channel::<Order>();
        let (tx, heard) = channel();
        let stop = Arc::new(AtomicBool::new(false));
        let stopped = stop.clone();
        std::thread::spawn(move || {
            let say = |h: Heard| {
                let _ = tx.send(h);
                ctx.request_repaint();
            };
            // The one in hand, asked again if the engine falls.
            let mut current: Option<Order> = None;
            let done = engine.work(&stopped, |job| {
                let mut eye = Eye::open(job, &engine.file(MODELS))?;
                let mut seen = None;
                loop {
                    let Some(order) = current.take().or_else(|| rx.recv().ok()) else { return Ok(()) };
                    // Only the last one matters: the mouse went on.
                    let order = rx.try_iter().last().unwrap_or(order);
                    current = Some(order.clone());
                    let (place, picture) = match seen.take().filter(|(p, _)| *p == order.place) {
                        Some(s) => s,
                        None => (order.place, eye.look(&read(order.source.as_ref(), order.place.picture))?),
                    };
                    match &order.shown {
                        None => say(Heard::Ready),
                        Some(shown) => {
                            let all = eye.guess(&picture, &told(shown, aspect(order.source.as_ref())))?;
                            say(Heard::Guessed(place, shown.clone(), all.into_iter().map(|f| Guess { mask: f.mask }).collect()));
                        }
                    }
                    seen = Some((place, picture));
                    current = None;
                }
            });
            if let Err(e) = done
                && e != Trouble::Stopped
            {
                say(Heard::Failed(e));
            }
        });
        Looker { orders: Some(orders), heard, stop }
    }

    /// Looks at a picture, and says what is `shown` there.
    pub fn ask(&self, place: Place, source: Source, shown: Option<Shown>) {
        if let Some(orders) = &self.orders {
            let _ = orders.send(Order { place, source, shown });
        }
    }

    pub fn heard(&self) -> impl Iterator<Item = Heard> + '_ {
        self.heard.try_iter()
    }

    /// Lets the engine go, with its models at hand for what comes next.
    pub fn leave(mut self) {
        self.orders = None;
    }
}

impl Drop for Looker {
    fn drop(&mut self) {
        if self.orders.is_some() {
            self.stop.store(true, Ordering::Relaxed);
        }
    }
}

/// How far an object is known one way from the picture where it was shown, and how far it is wanted: in
/// outlines.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Way {
    pub known: usize,
    pub wanted: usize,
}

/// An object to follow.
pub struct Task {
    pub source: Source,
    pub shown: Shown,
    /// Pictures from an outline to the next.
    pub step: i64,
    /// After the picture where it was shown, and before it.
    pub ways: [Way; 2],
}

pub enum News {
    /// The next outline, after (or before) those that are known.
    Found { ahead: bool, outline: Outline },
    Over(Result<(), Trouble>),
}

/// How many pictures it goes over again to know the object anew, before it goes further.
const AGAIN: usize = 3;
/// Pictures read ahead of the engine.
const AHEAD: usize = 6;
/// Going back, pictures are read from the first to the last by this many: a video is only read that way.
const BATCH: usize = 32;

/// Follows an object on threads of its own; what it finds goes to `tx`.
pub fn follow(engine: Arc<Engine>, task: Task, stop: Arc<AtomicBool>, tx: Sender<News>, ctx: egui::Context) {
    std::thread::spawn(move || {
        let mut known = task.ways.map(|w| w.known);
        let done = engine.work(&stop, |job| follow_with(job, &engine.file(MODELS), &task, &mut known, &stop, &mut |ahead, outline| {
            let _ = tx.send(News::Found { ahead, outline });
            ctx.request_repaint();
        }));
        let _ = tx.send(News::Over(done));
        ctx.request_repaint();
    });
}

/// `known`: what is found already, brought up to date: it goes on from there if the engine falls.
fn follow_with(job: &mut rveg_ai::Job, file: &Path, task: &Task, known: &mut [usize; 2], stop: &Arc<AtomicBool>, found: &mut dyn FnMut(bool, Outline)) -> Result<(), Trouble> {
    let mut eye = Eye::open(job, file)?;
    let first = eye.look(&read(task.source.as_ref(), task.shown.picture))?;
    let mut all = eye.guess(&first, &told(&task.shown, aspect(task.source.as_ref())))?;
    let object = all.swap_remove(task.shown.choice.min(all.len() - 1));
    let mut memory = Memory::default();
    eye.remember(&mut memory, 0, &first, &object)?;
    drop(first);
    for (k, way) in task.ways.iter().enumerate() {
        if way.wanted <= known[k] {
            continue;
        }
        memory.restart();
        let (tx, rx) = sync_channel(AHEAD);
        let (source, stopped) = (task.source.clone(), stop.clone());
        let (from, sign) = (known[k].saturating_sub(AGAIN) + 1, if k == 0 { 1 } else { -1 });
        let (start, step, wanted) = (task.shown.picture, sign * task.step.max(1), way.wanted);
        std::thread::spawn(move || read_on(from, wanted, step < 0, |n| read(source.as_ref(), start + step * n as i64), &stopped, &tx));
        for (n, rgb) in rx {
            let seen = eye.look(&rgb)?;
            let now = eye.follow(&mut memory, sign * n as i64, sign, &seen)?;
            if n > known[k] {
                found(k == 0, if now.there > 0.0 { Outline::of(&now.mask) } else { Outline::nothing() });
                known[k] = n;
            }
        }
        if known[k] < wanted {
            return Err(Trouble::Stopped);
        }
    }
    Ok(())
}

/// Reads pictures `from` to `to` for the engine, by batches when they go back in the file.
fn read_on<T>(from: usize, to: usize, back: bool, read: impl Fn(usize) -> T, stop: &AtomicBool, tx: &SyncSender<(usize, T)>) {
    let mut n = from;
    while n <= to {
        let end = if back { (n + BATCH - 1).min(to) } else { n };
        let mut batch = Vec::with_capacity(end - n + 1);
        for k in (n..=end).rev() {
            if stop.load(Ordering::Relaxed) {
                return;
            }
            batch.push((k, read(k)));
        }
        while let Some(one) = batch.pop() {
            if tx.send(one).is_err() {
                return;
            }
        }
        n = end + 1;
    }
}

/// A place clicked on, or a frame drawn, in a picture.
pub fn shown_at(picture: i64, at: [f32; 2]) -> Shown {
    Shown { picture, clicks: vec![Click { at, out: false }], ..Shown::default() }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    #[test]
    fn pictures_are_read_the_way_of_the_file_and_given_the_way_of_the_object() {
        for (from, to, back) in [(1, 5, false), (3, 70, true), (1, 1, true), (4, 3, true)] {
            let read = Mutex::new(Vec::new());
            let (tx, rx) = sync_channel(1000);
            read_on(from, to, back, |n| read.lock().unwrap().push(n), &AtomicBool::new(false), &tx);
            drop(tx);
            assert_eq!(rx.iter().map(|(n, ())| n).collect::<Vec<_>>(), (from..=to).collect::<Vec<_>>());
            // Going back, the furthest one is the first in the file.
            let read = read.into_inner().unwrap();
            let turns = read.windows(2).filter(|w| (w[1] < w[0]) != back).count();
            assert_eq!(turns, if back { (to + 1).saturating_sub(from).div_ceil(BATCH).saturating_sub(1) } else { 0 }, "{read:?}");
        }
        let (tx, rx) = sync_channel(1000);
        read_on(1, 50, true, |n| n, &AtomicBool::new(true), &tx);
        drop(tx);
        assert_eq!(rx.iter().count(), 0);
    }

    #[test]
    fn what_is_shown_is_told_in_parts_of_the_picture() {
        let shown = Shown { clicks: vec![Click { at: [0.0, 0.0], out: false }, Click { at: [-1.0, 0.5], out: true }], frame: Some([[1.0, -0.5], [0.0, 0.25]]), ..Shown::default() };
        let told = told(&shown, 2.0);
        assert_eq!(told.clicks, [([0.5, 0.5], true), ([0.0, 1.0], false)]);
        assert_eq!(told.frame, Some([[1.0, 0.0], [0.5, 0.75]]));
        assert_eq!(shown_at(4, [0.1, 0.2]).clicks, [Click { at: [0.1, 0.2], out: false }]);
    }
}
