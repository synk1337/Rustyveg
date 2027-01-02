//! What is seen of a flat surface while it is being followed, and not what passes in front of it: the AI engine tells
//! the tracking, picture after picture ([`rveg_engine::surface::Sight`]), and learns from it where the surface was.
//! [`crate::cutout_work`] draws it well afterwards, once the surface is known everywhere.

use std::collections::VecDeque;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::time::Duration;

use rveg_ai::bare::{Corners, Look};
use rveg_ai::cutout::{Eye, MODELS, Memory, PICTURE_SIDE, Seen};
use rveg_ai::{Engine, Trouble};
use rveg_engine::surface::Sight;
use rveg_video::Picture;

use crate::cutout_work::part;

/// What the tracking of a surface says, for one of its two ways.
enum Said {
    /// A picture was read: the next one.
    Picture(Vec<u8>),
    /// Where the surface was in the picture before; for the first one, where it is there.
    Was(Option<Corners>),
}

/// Watches a surface in pictures `aspect` times wider than high: for who follows it forwards, and backwards. While
/// `elsewhere`, the engine is left to others, and both wait.
pub fn watch(engine: Arc<Engine>, aspect: f32, stop: Arc<AtomicBool>, elsewhere: Arc<AtomicBool>) -> [Sight<'static>; 2] {
    let (tx, rx) = channel::<(usize, Said)>();
    let ([to, back], [seen, before]) = { let (a, b) = (channel(), channel()); ([a.0, b.0], [a.1, b.1]) };
    std::thread::spawn(move || {
        let mut ways = [Way::new(1, to), Way::new(-1, back)];
        // Once the engine is gone for good, nobody waits for it: they go on without.
        while let Ok(false) = engine.work(&stop, |job| {
            let mut eye = Eye::open(job, &engine.file(MODELS))?;
            ways.iter_mut().try_for_each(|w| w.recollect(&mut eye))?;
            while !elsewhere.load(Ordering::Relaxed) {
                match rx.recv_timeout(Duration::from_millis(100)) {
                    Ok((k, said)) => {
                        ways[k].hear(said);
                        rx.try_iter().for_each(|(k, said)| ways[k].hear(said));
                    }
                    Err(RecvTimeoutError::Timeout) => {}
                    Err(RecvTimeoutError::Disconnected) => return Ok(true),
                }
                ways.iter_mut().try_for_each(|w| w.go(&mut eye))?;
            }
            Ok(false)
        }) {
            while elsewhere.load(Ordering::Relaxed) && !stop.load(Ordering::Relaxed) {
                std::thread::sleep(Duration::from_millis(20));
            }
        }
    });
    [sight(0, aspect, tx.clone(), seen), sight(1, aspect, tx, before)]
}

fn sight(k: usize, aspect: f32, tx: Sender<(usize, Said)>, seen: Receiver<Option<Vec<f32>>>) -> Sight<'static> {
    let was = tx.clone();
    Sight {
        read: Box::new(move |picture| {
            let _ = tx.send((k, Said::Picture(Picture::Rgb(picture).squashed(PICTURE_SIDE, PICTURE_SIDE))));
        }),
        seen: Box::new(move |corners| {
            was.send((k, Said::Was(corners.map(|q| q.map(|p| part(p, aspect)))))).ok()?;
            seen.recv().ok().flatten()
        }),
    }
}

/// A picture, and what is seen of the surface there.
struct Known {
    number: i64,
    rgb: Rc<Vec<u8>>,
    mask: Option<Vec<f32>>,
}

/// One way to follow the surface from the first picture.
struct Way {
    /// 1, or -1: back in the file.
    way: i64,
    masks: Sender<Option<Vec<f32>>>,
    /// Those that were read and not looked at yet, and where the surface was in the one before them, once it is said.
    pictures: VecDeque<Rc<Vec<u8>>>,
    was: Option<Option<Corners>>,
    /// The next one.
    number: i64,
    memory: Memory,
    look: Look,
    /// Where it was found first, and the last picture.
    first: Option<Known>,
    last: Option<Known>,
    /// What the engine keeps of the last one, and of the next one when there was time for it.
    seen: Option<Seen>,
    ahead: Option<Seen>,
}

impl Way {
    fn new(way: i64, masks: Sender<Option<Vec<f32>>>) -> Way {
        Way { way, masks, pictures: VecDeque::new(), was: None, number: 0, memory: Memory::default(), look: Look::default(), first: None, last: None, seen: None, ahead: None }
    }

    fn hear(&mut self, said: Said) {
        match said {
            Said::Picture(rgb) => self.pictures.push_back(Rc::new(rgb)),
            Said::Was(corners) => self.was = Some(corners),
        }
    }

    /// The engine was let go since, with all it kept.
    fn recollect(&mut self, eye: &mut Eye) -> Result<(), Trouble> {
        (self.memory, self.seen, self.ahead) = (Memory::default(), None, None);
        if let Some(Known { number, rgb, mask: Some(mask) }) = &self.first {
            let seen = eye.look(rgb)?;
            eye.know(&mut self.memory, *number, &seen, mask)?;
        }
        if let Some(last) = &self.last {
            let seen = eye.look(&last.rgb)?;
            match &last.mask {
                Some(mask) => eye.recollect(&mut self.memory, &seen, mask)?,
                None => self.memory.lose(),
            }
            self.seen = Some(seen);
        }
        Ok(())
    }

    /// Looks at the next picture, once it is there and the one before is over. Nothing is taken in before the engine
    /// did its part: it may have to do it again.
    fn go(&mut self, eye: &mut Eye) -> Result<(), Trouble> {
        let (Some(rgb), Some(was)) = (self.pictures.front().cloned(), self.was) else { return Ok(()) };
        if self.number == 0 {
            self.seen = Some(eye.look(&rgb)?);
            self.last = Some(Known { number: 0, rgb: rgb.clone(), mask: None });
        }
        if let Some(corners) = was {
            self.put_right(eye, &corners)?;
        }
        if self.number > 0 && self.first.is_some() {
            let seen = match self.ahead.take() {
                Some(seen) => seen,
                None => eye.look(&rgb)?,
            };
            let number = self.way * self.number;
            let (found, ahead) = eye.follow(&mut self.memory, number, self.way, &seen, self.pictures.get(1).map(|next| &next[..]))?;
            (self.seen, self.ahead) = (Some(seen), ahead);
            self.last = Some(Known { number, rgb, mask: (found.there > 0.0).then_some(found.mask) });
        } else if self.number > 0 {
            // Nothing to go by yet.
            self.seen = Some(eye.look(&rgb)?);
            self.last = Some(Known { number: self.way * self.number, rgb, mask: None });
        }
        self.pictures.pop_front();
        (self.was, self.number) = (None, self.number + 1);
        let _ = self.masks.send(self.last.as_ref().and_then(|l| l.mask.clone()));
        Ok(())
    }

    /// Where the surface is in the last picture is known now: so is what is seen of it there, better than it was.
    fn put_right(&mut self, eye: &mut Eye, corners: &Corners) -> Result<(), Trouble> {
        let (Some(last), Some(seen)) = (&mut self.last, &self.seen) else { return Ok(()) };
        let (now, changed) = eye.bared(seen, &last.rgb, corners, last.mask.clone(), &mut self.look)?;
        if !now.iter().any(|v| *v > 0.0) {
            return Ok(());
        }
        if self.first.is_none() {
            eye.know(&mut self.memory, last.number, seen, &now)?;
            self.first = Some(Known { number: last.number, rgb: last.rgb.clone(), mask: Some(now.clone()) });
        } else if changed && last.mask.is_some() {
            eye.amend(&mut self.memory, seen, &now)?;
        } else if changed {
            eye.recollect(&mut self.memory, seen, &now)?;
        }
        last.mask = Some(now);
        Ok(())
    }
}
