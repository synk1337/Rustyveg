//! The part of the cut-outs that the AI engine does ([`rveg_ai::cutout`]), away from the interface: what is
//! under the mouse in a picture ([`Looker`]), and an object followed over the pictures of its media
//! ([`follow`]), or followed anew from a picture where it was changed.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender, SyncSender, channel, sync_channel};

use eframe::egui;
use rveg_ai::cutout::{Eye, MODELS, Memory, PICTURE_SIDE, Seen, Told};
use rveg_ai::{Engine, Trouble};
use rveg_core::outline::Outline;
use rveg_engine::Id;
use rveg_engine::cutout::{Change, Click, Cutout, Shown};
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

/// The place of a change, or its frame, as the models are told.
fn told_of(c: &Change, aspect: f32) -> Told {
    let at = part(c.at, aspect);
    match c.to {
        Some(to) => Told { frame: Some([at, part(to, aspect)]), ..Told::default() },
        None => Told { clicks: vec![(at, true)], frame: None },
    }
}

/// A picture of a media.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Place {
    pub media: Id,
    pub picture: i64,
}

/// What is asked about a picture.
#[derive(Clone, Debug, PartialEq)]
pub enum Question {
    /// To look at it: it is asked about soon.
    Look,
    /// Which object is shown there.
    Object(Shown),
    /// What is added to an object with this outline, or taken from it (`out`: said, or to be guessed).
    Change { known: Outline, change: Change, out: Option<bool> },
}

/// One of the things that may be meant in a picture, the likeliest first.
pub struct Guess {
    /// Above 0 where the object is ([`rveg_ai::cutout::MASK_SIDE`]); once changed, for a change.
    pub mask: Vec<f32>,
    /// Which one it is ([`Shown::choice`], [`Change::choice`]).
    pub choice: usize,
    /// Something is taken away from the object.
    pub out: bool,
}

#[derive(Clone)]
struct Order {
    place: Place,
    source: Source,
    question: Question,
}

pub enum Heard {
    /// The models are read, the picture is looked at.
    Ready,
    Guessed(Place, Question, Vec<Guess>),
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
                    let aspect = aspect(order.source.as_ref());
                    let guesses: Vec<Guess> = match &order.question {
                        Question::Look => Vec::new(),
                        Question::Object(shown) => {
                            let all = eye.guess(&picture, &told(shown, aspect))?;
                            all.into_iter().enumerate().map(|(choice, f)| Guess { mask: f.mask, choice, out: false }).collect()
                        }
                        Question::Change { known, change, out } => {
                            let all = eye.change(&picture, &known.values(), &told_of(change, aspect), *out)?;
                            all.into_iter().map(|p| Guess { mask: p.mask, choice: p.choice, out: p.out }).collect()
                        }
                    };
                    say(if order.question == Question::Look { Heard::Ready } else { Heard::Guessed(place, order.question, guesses) });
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

    pub fn ask(&self, place: Place, source: Source, question: Question) {
        if let Some(orders) = &self.orders {
            let _ = orders.send(Order { place, source, question });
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

/// An object to follow.
pub struct Task {
    pub source: Source,
    /// The object as it is known. What was changed in a picture and is not everywhere yet goes first.
    pub known: Cutout,
    /// The first and last pictures where it is wanted, which have an outline of their own ([`reach`]).
    pub wanted: Option<[i64; 2]>,
}

pub enum News {
    /// Where it got to: the outline there, when it is not the one that is known. `of`: the picture whose
    /// changes are carried; without one, the object is followed further than it was.
    Reached { of: Option<i64>, picture: i64, outline: Option<Outline> },
    /// What was changed in this picture is everywhere.
    Carried(i64),
    Over(Result<(), Trouble>),
}

impl News {
    /// Into what is known of the object.
    pub fn enter(&self, c: &mut Cutout) {
        match self {
            News::Reached { of, picture, outline } => {
                if let Some(outline) = outline {
                    c.put(*picture, outline.clone());
                }
                let so_far = of.and_then(|of| c.shown.iter().find(|s| s.picture == of)).and_then(|s| s.carried);
                if let (Some(of), Some([a, b])) = (*of, so_far) {
                    c.carry(of, Some([a.min(*picture), b.max(*picture)]));
                }
            }
            News::Carried(of) => c.carry(*of, None),
            News::Over(_) => {}
        }
    }
}

/// The pictures that have an outline of their own around those from `from` to `to`, within a file whose
/// last one is `end`; at least those where the object is known.
pub fn reach(c: &Cutout, (from, to): (i64, i64), end: i64) -> [i64; 2] {
    let step = c.step.max(1);
    let up = |n: i64| if n > 0 { (n + step - 1) / step } else { 0 };
    let way = |wanted: i64, most: i64| wanted.min(most / step).max(0) * step;
    [c.first - way(up(c.first - from), c.first), c.last() + way(up(to - c.last()), end - c.last())]
}

/// A way to go over the pictures: from one where the object is known (not included) to another.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Leg {
    /// The picture whose changes are carried.
    of: Option<i64>,
    from: i64,
    to: i64,
}

/// All there is to go over: what was changed last goes first, then it is followed further.
fn legs(c: &Cutout, wanted: Option<[i64; 2]>) -> Vec<Leg> {
    let changed = c.shown.iter().rev().filter_map(|s| Some((Some(s.picture), s.carried?, [c.first, c.last()])));
    let further = wanted.map(|w| (None, [c.first, c.last()], w));
    let ways = |(of, [a, b], [first, last]): (Option<i64>, [i64; 2], [i64; 2])| [(b < last).then_some(Leg { of, from: b, to: last }), (a > first).then_some(Leg { of, from: a, to: first })];
    changed.chain(further).flat_map(ways).flatten().collect()
}

/// How many outlines there are to go over.
pub fn left(c: &Cutout, wanted: Option<[i64; 2]>) -> usize {
    legs(c, wanted).iter().map(|l| ((l.to - l.from).abs() / c.step.max(1)) as usize).sum()
}

/// How many of the last pictures are looked at again to know the object anew, before it goes further.
const AGAIN: i64 = 3;
/// Of the pictures where it was shown, how many say what it is.
const TOLD: usize = 3;
/// Pictures read ahead of the engine.
const AHEAD: usize = 6;
/// Going back, pictures are read from the first to the last by this many: a video is only read that way.
const BATCH: usize = 32;
/// Where a change makes no difference any more, outlines are skipped: how many it goes forward by, and
/// after how many that are alike it goes faster.
const STRIDES: [(i64, usize); 3] = [(1, 8), (4, 4), (15, usize::MAX)];

/// Follows an object on threads of its own; what it finds goes to `tx`.
pub fn follow(engine: Arc<Engine>, task: Task, stop: Arc<AtomicBool>, tx: Sender<News>, ctx: egui::Context) {
    std::thread::spawn(move || {
        // It goes on from there if the engine falls.
        let mut known = task.known;
        let done = engine.work(&stop, |job| {
            let eye = Eye::open(job, &engine.file(MODELS))?;
            let mut walker = Walker { eye, source: &task.source, stop: &stop, known: &mut known, tell: &mut |news| {
                let _ = tx.send(news);
                ctx.request_repaint();
            } };
            walker.go(task.wanted)
        });
        let _ = tx.send(News::Over(done));
        ctx.request_repaint();
    });
}

struct Walker<'w, 'a, 'b> {
    eye: Eye<'a, 'b>,
    source: &'w Source,
    stop: &'w Arc<AtomicBool>,
    known: &'w mut Cutout,
    tell: &'w mut dyn FnMut(News),
}

impl Walker<'_, '_, '_> {
    fn go(&mut self, wanted: Option<[i64; 2]>) -> Result<(), Trouble> {
        loop {
            let next = legs(self.known, wanted).first().copied();
            match self.known.pending().map(|s| s.picture).filter(|p| next.is_none_or(|l| l.of != Some(*p))) {
                Some(picture) => self.say(News::Carried(picture)),
                None => match next {
                    Some(leg) => self.walk(leg)?,
                    None => return Ok(()),
                },
            }
        }
    }

    fn say(&mut self, news: News) {
        news.enter(self.known);
        (self.tell)(news);
    }

    fn look(&mut self, picture: i64) -> Result<Seen, Trouble> {
        self.eye.look(&read(self.source.as_ref(), picture))
    }

    /// The pictures where it was shown that say what it is on this leg: they all agree by now.
    fn told(&self, leg: Leg) -> Vec<i64> {
        let between = |p: i64| leg.of.is_none_or(|of| p != of && (of.min(leg.from)..=of.max(leg.from)).contains(&p));
        let mut all: Vec<i64> = self.known.shown.iter().map(|s| s.picture).filter(|p| between(*p)).collect();
        all.sort_by_key(|p| (p - leg.from).abs());
        all.truncate(TOLD - usize::from(leg.of.is_some()));
        all.extend(leg.of);
        all.retain(|p| self.known.outline(*p).is_some_and(|o| !o.is_nothing()));
        all
    }

    /// Knows the object anew at picture `at`, from its last outlines there.
    fn recollect(&mut self, memory: &mut Memory, leg: Leg, at: i64) -> Result<(), Trouble> {
        memory.restart();
        let step = self.known.step.max(1) * (leg.to - leg.from).signum();
        for ago in (0..AGAIN).rev() {
            let picture = at - ago * step;
            // The one where it was changed is known already, and before it is another way.
            if leg.of.is_some_and(|of| (picture - of) * step <= 0) {
                continue;
            }
            match self.known.outline(picture).filter(|o| !o.is_nothing()).map(Outline::values) {
                Some(mask) => {
                    let seen = self.look(picture)?;
                    self.eye.recollect(memory, &seen, &mask)?;
                }
                None => memory.lose(),
            }
        }
        Ok(())
    }

    fn walk(&mut self, leg: Leg) -> Result<(), Trouble> {
        let step = self.known.step.max(1);
        let way = (leg.to - leg.from).signum();
        let mut memory = Memory::default();
        for picture in self.told(leg) {
            let mask = self.known.outline(picture).map(Outline::values).unwrap_or_default();
            let seen = self.look(picture)?;
            self.eye.know(&mut memory, picture.div_euclid(step), &seen, &mask)?;
        }
        if memory.is_empty() {
            return Err(Trouble::Refused("no picture shows the object".into()));
        }
        self.recollect(&mut memory, leg, leg.from)?;
        let (mut at, mut pace, mut alike) = (leg.from, 0, 0);
        // What was outlined in the last picture was something else than the object.
        let mut wrong = false;
        'pace: while at != leg.to {
            let (tx, rx) = sync_channel(AHEAD);
            let (source, stop, pictures) = (self.source.clone(), self.stop.clone(), steps(at, leg.to, STRIDES[pace].0 * step));
            let batch = if way < 0 { (BATCH / STRIDES[pace].0 as usize).max(1) } else { 1 };
            std::thread::spawn(move || read_on(&pictures, batch, |n| read(source.as_ref(), n), &stop, &tx));
            for (picture, rgb) in rx {
                let seen = self.eye.look(&rgb)?;
                let found = self.eye.follow(&mut memory, picture.div_euclid(step), way, &seen)?;
                let mut mask = if found.there > 0.0 { Some(found.mask) } else { None };
                let before = self.known.outline(picture).cloned().filter(|_| leg.of.is_some());
                if let Some(shown) = self.known.shown.iter().find(|s| s.picture == picture).cloned()
                    && let Some(before) = &before
                {
                    // What was shown there holds: the way ends when it is something else that got there.
                    let Some(object) = mask.take().filter(|m| meet(m, &before.values())) else {
                        self.say(News::Reached { of: leg.of, picture: leg.to, outline: None });
                        return Ok(());
                    };
                    let object = self.changed(&seen, object, &shown.changes)?;
                    self.eye.know(&mut memory, picture.div_euclid(step), &seen, &object)?;
                    mask = Some(object);
                }
                let same = match (&before, &mask) {
                    (None, _) => false,
                    // Out of sight for who only knows the picture where it was changed: what was found from
                    // the others holds, after a cut for instance.
                    (Some(before), None) => before.is_nothing() || !wrong,
                    (Some(before), Some(mask)) => {
                        wrong = !before.is_nothing() && !meet(mask, &before.values());
                        !wrong && before.is_like(&Outline::of(mask))
                    }
                };
                let outline = mask.map_or_else(Outline::nothing, |m| Outline::of(&m));
                if !same && pace > 0 {
                    // Something changes since the last one: from there, one by one again.
                    (pace, alike) = (0, 0);
                    self.recollect(&mut memory, leg, at)?;
                    continue 'pace;
                }
                self.say(News::Reached { of: leg.of, picture, outline: (!same).then_some(outline) });
                (at, alike) = (picture, if same { alike + 1 } else { 0 });
                if alike >= STRIDES[pace].1 {
                    (pace, alike) = (pace + 1, 0);
                    continue 'pace;
                }
            }
            if at != leg.to {
                return Err(Trouble::Stopped);
            }
        }
        Ok(())
    }

    /// The object as it is found in a picture, with what was changed of it there.
    fn changed(&mut self, seen: &Seen, mut object: Vec<f32>, changes: &[Change]) -> Result<Vec<f32>, Trouble> {
        let aspect = aspect(self.source.as_ref());
        for c in changes {
            if let Some(now) = self.eye.redo(seen, &object, &told_of(c, aspect), c.out, c.choice)?.filter(|m| m.iter().any(|v| *v > 0.0)) {
                object = now;
            }
        }
        Ok(object)
    }
}

/// Whether two outlines (above 0 inside) are of the same object, whole or in part.
fn meet(a: &[f32], b: &[f32]) -> bool {
    let of = |f: &dyn Fn(&(&f32, &f32)) -> bool| a.iter().zip(b).filter(f).count();
    let (a, b, both) = (of(&|(a, _)| **a > 0.0), of(&|(_, b)| **b > 0.0), of(&|(a, b)| **a > 0.0 && **b > 0.0));
    a > 0 && 2 * both >= a.min(b)
}

/// From `from` (not included) to `to` by steps of `step`, whichever way; the last one is `to`.
fn steps(from: i64, to: i64, step: i64) -> Vec<i64> {
    let (way, far) = ((to - from).signum(), (to - from).abs());
    (1..=(far + step - 1) / step).map(|k| from + way * (k * step).min(far)).collect()
}

/// Reads pictures for the engine, by batches when they go back in the file.
fn read_on<T>(pictures: &[i64], batch: usize, read: impl Fn(i64) -> T, stop: &AtomicBool, tx: &SyncSender<(i64, T)>) {
    for some in pictures.chunks(batch.max(1)) {
        let mut all = Vec::with_capacity(some.len());
        for n in some.iter().rev() {
            if stop.load(Ordering::Relaxed) {
                return;
            }
            all.push((*n, read(*n)));
        }
        while let Some(one) = all.pop() {
            if tx.send(one).is_err() {
                return;
            }
        }
    }
}

/// A place clicked on, or a frame drawn, in a picture.
pub fn shown_at(picture: i64, at: [f32; 2]) -> Shown {
    Shown { picture, clicks: vec![Click { at, out: false }], ..Shown::default() }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rveg_ai::cutout::MASK_SIDE;
    use std::sync::Mutex;

    #[test]
    fn pictures_are_read_the_way_of_the_file_and_given_the_way_of_the_object() {
        for (from, to, batch) in [(0, 5, 1), (70, 2, 32), (1, 0, 32), (900, 300, 8), (3, 3, 1)] {
            let read = Mutex::new(Vec::new());
            let (tx, rx) = sync_channel(1000);
            let pictures = steps(from, to, 1);
            read_on(&pictures, batch, |n| read.lock().unwrap().push(n), &AtomicBool::new(false), &tx);
            drop(tx);
            assert_eq!(rx.iter().map(|(n, ())| n).collect::<Vec<_>>(), pictures);
            // Going back, the furthest one is the first in the file.
            let read = read.into_inner().unwrap();
            assert!(read.chunks(batch).all(|c| c.is_sorted()), "{read:?}");
        }
        let (tx, rx) = sync_channel(1000);
        read_on(&steps(50, 0, 1), 32, |n| n, &AtomicBool::new(true), &tx);
        drop(tx);
        assert_eq!(rx.iter().count(), 0);
        assert_eq!((steps(10, 45, 10), steps(10, -1, 5), steps(4, 4, 3)), (vec![20, 30, 40, 45], vec![5, 0, -1], vec![]));
    }

    /// Known in picture 101, then over these numbers of outlines after and before it.
    fn object(ahead: usize, back: usize) -> Cutout {
        let outline = Outline::of(&[1.0; MASK_SIDE * MASK_SIDE]);
        let mut c = Cutout::new(rveg_core::Id(1), shown_at(101, [0.0, 0.0]), 2, outline.clone());
        c.extend(true, vec![outline.clone(); ahead]);
        c.extend(false, vec![outline; back]);
        c
    }

    #[test]
    fn an_object_is_wanted_where_its_clips_show_it() {
        let c = object(0, 0);
        assert_eq!(reach(&c, (1, 201), 1000), [1, 201]);
        // Up to the outline after the last picture; never beyond the file.
        assert_eq!(reach(&c, (90, 202), 1000), [89, 203]);
        assert_eq!(reach(&c, (-5, 202), 201), [1, 201]);
        // Elsewhere than where it was shown.
        assert_eq!(reach(&c, (151, 201), 1000), [101, 201]);
        // Known already.
        let c = object(20, 10);
        assert_eq!((c.first, c.last(), reach(&c, (95, 121), 1000), reach(&c, (71, 161), 1000)), (81, 141, [81, 141], [71, 161]));
        assert_eq!((left(&c, Some([71, 161])), left(&c, Some([81, 141])), left(&c, None)), (15, 0, 0));
    }

    #[test]
    fn what_was_changed_last_is_carried_first() {
        let mut c = object(20, 10);
        let (add, outline) = (Change { at: [0.0; 2], to: None, out: false, choice: 0 }, Outline::nothing());
        c.change(121, add, outline.clone());
        c.change(91, add, outline.clone());
        let leg = |of: i64, from: i64, to: i64| Leg { of: Some(of), from, to };
        let further = Leg { of: None, from: 141, to: 161 };
        assert_eq!(legs(&c, Some([81, 161])), [leg(91, 91, 141), leg(91, 91, 81), leg(121, 121, 141), leg(121, 121, 81), further]);
        assert_eq!(left(&c, Some([81, 161])), 25 + 5 + 10 + 20 + 10);
        // As it goes on, from both ends of what was done; an outline that is alike stays.
        let before = c.outline(93).cloned();
        News::Reached { of: Some(91), picture: 93, outline: None }.enter(&mut c);
        News::Reached { of: Some(91), picture: 141, outline: Some(outline.clone()) }.enter(&mut c);
        News::Reached { of: Some(91), picture: 89, outline: Some(outline.clone()) }.enter(&mut c);
        assert_eq!(legs(&c, None)[0], leg(91, 89, 81));
        assert_eq!((c.outline(93).cloned(), c.outline(89), c.outline(141)), (before, Some(&outline), Some(&outline)));
        News::Carried(91).enter(&mut c);
        assert_eq!((legs(&c, None)[0], c.pending().map(|s| s.picture)), (leg(121, 121, 141), Some(121)));
        News::Carried(121).enter(&mut c);
        assert_eq!(legs(&c, Some([81, 161])), [further]);
        News::Reached { of: None, picture: 143, outline: Some(outline) }.enter(&mut c);
        assert_eq!((c.last(), legs(&c, Some([81, 161]))), (143, vec![Leg { from: 143, ..further }]));
    }

    #[test]
    fn something_else_is_told_from_the_same_object_changed() {
        let square = |x0: usize, x1: usize| (0..100).map(|i| if (x0..x1).contains(&(i % 10)) { 1.0 } else { -1.0 }).collect::<Vec<f32>>();
        let (whole, part, away) = (square(0, 8), square(0, 2), square(7, 10));
        assert!(meet(&whole, &part) && meet(&part, &whole) && meet(&whole, &whole));
        assert!(!meet(&whole, &away) && !meet(&square(0, 0), &whole));
        // Shown where nothing was found so far.
        assert!(meet(&whole, &square(0, 0)));
    }

    #[test]
    fn what_is_shown_is_told_in_parts_of_the_picture() {
        let shown = Shown { clicks: vec![Click { at: [0.0, 0.0], out: false }, Click { at: [-1.0, 0.5], out: true }], frame: Some([[1.0, -0.5], [0.0, 0.25]]), ..Shown::default() };
        let told = told(&shown, 2.0);
        assert_eq!(told.clicks, [([0.5, 0.5], true), ([0.0, 1.0], false)]);
        assert_eq!(told.frame, Some([[1.0, 0.0], [0.5, 0.75]]));
        assert_eq!(shown_at(4, [0.1, 0.2]).clicks, [Click { at: [0.1, 0.2], out: false }]);
        let change = Change { at: [0.0, 0.0], to: None, out: true, choice: 2 };
        assert_eq!(told_of(&change, 2.0).clicks, [([0.5, 0.5], true)]);
        assert_eq!(told_of(&Change { to: Some([1.0, 0.5]), ..change }, 2.0).frame, Some([[0.5, 0.5], [1.0, 1.0]]));
    }
}
