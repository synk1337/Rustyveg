//! An object cut out of a picture from a click on it, then followed from picture to picture.
//!
//! The model ([`crate::sam`]) looks at a picture on its own; what makes it follow an object is what it is
//! reminded of: the pictures where the object was clicked on, the last few where it was found, and what
//! it looked like in a few more. That memory is here ([`Memory`]). It stays on the graphics card.

use std::collections::VecDeque;
use std::path::Path;

use crate::client::{Feed, Got, Job, Kept, Model, Trouble, Want};
use crate::sam::{DEEP, MASK, PICTURE, Tables, WIDE};
use crate::tensor::{Kind, Tensor};

/// The file of its models, beside the libraries of the engine ([`crate::Engine::file`]).
pub const MODELS: &str = "cutout.models";

/// Side of the pictures it is given, whatever their shape, and of the masks it gives back.
pub const PICTURE_SIDE: usize = PICTURE;
pub const MASK_SIDE: usize = MASK;

/// Pictures before that it remembers, besides those clicked on. It learned to remember up to six:
/// three follow as well (masks alike at 99.8 %), in three quarters of the time.
const RECENT: usize = 3;
/// Which age, in the table of the model, is that of a picture clicked on.
const CLICKED: usize = 6;
/// Of how many it remembers what the object looked like.
const LOOKS: usize = 15;

/// What everything is given in a mask where the object is not: well outside.
const AWAY: f32 = -1024.0;

/// Where an object is told to be in a picture, from 0 to 1 from its left to its right and from its top
/// to its bottom.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Told {
    /// Places clicked on: of the object, or of what is not.
    pub clicks: Vec<([f32; 2], bool)>,
    /// A frame drawn around it: two of its corners.
    pub frame: Option<[[f32; 2]; 2]>,
}

impl Told {
    /// As the model takes them: places in its picture, and what each one is.
    fn given(&self) -> (Tensor, Tensor) {
        let corners = self.frame.map(|[a, b]| [([a[0].min(b[0]), a[1].min(b[1])], 2), ([a[0].max(b[0]), a[1].max(b[1])], 3)]);
        let all: Vec<([f32; 2], i32)> = corners.into_iter().flatten().chain(self.clicks.iter().map(|(at, keep)| (*at, i32::from(*keep)))).collect();
        let places: Vec<f32> = all.iter().flat_map(|(at, _)| at.map(|v| v * PICTURE as f32)).collect();
        (Tensor::f32(&[1, 1, all.len(), 2], &places), Tensor::i32(&[1, 1, all.len()], &all.iter().map(|a| a.1).collect::<Vec<_>>()))
    }

    /// A single click may mean a part of something, or the whole of it.
    fn is_vague(&self) -> bool {
        self.frame.is_none() && self.clicks.len() < 2
    }
}

/// An object found in a picture.
#[derive(Clone, Debug)]
pub struct Found {
    /// Above 0 where it is: `MASK_SIDE` rows of as many values, over the whole picture.
    pub mask: Vec<f32>,
    /// How good the mask is held to be, from 0 to 1.
    pub score: f32,
    /// How sure it is that the object is there: above 0, it is.
    pub there: f32,
    /// What it looks like.
    look: Vec<f32>,
}

impl Found {
    /// The mask without the specks and pinholes there may be around and inside the object: patches of
    /// very few places next to it, turned into what surrounds them.
    #[must_use]
    pub fn tidied(mut self) -> Found {
        let inside = self.mask.iter().filter(|v| **v > 0.0).count();
        let few = (inside / 100).clamp(3, 24);
        let mut seen = vec![false; self.mask.len()];
        let (mut patch, mut small) = (Vec::<usize>::new(), Vec::<usize>::new());
        for start in 0..seen.len() {
            if std::mem::replace(&mut seen[start], true) {
                continue;
            }
            let side = self.mask[start] > 0.0;
            patch.clear();
            patch.push(start);
            let mut next = 0;
            while let Some(&at) = patch.get(next) {
                next += 1;
                let (x, y) = (at % MASK, at / MASK);
                let around = [(x > 0, at.wrapping_sub(1)), (x + 1 < MASK, at + 1), (y > 0, at.wrapping_sub(MASK)), (y + 1 < MASK, at + MASK)];
                for to in around.iter().filter(|a| a.0).map(|a| a.1) {
                    if (self.mask[to] > 0.0) == side && !std::mem::replace(&mut seen[to], true) {
                        patch.push(to);
                    }
                }
            }
            if patch.len() <= few {
                small.extend(&patch);
            }
        }
        // Not when nothing else would be left of it.
        if small.iter().filter(|at| self.mask[**at] > 0.0).count() < inside {
            for at in small {
                self.mask[at] = -self.mask[at];
            }
        }
        self
    }
}

/// A picture it has looked at.
pub struct Seen {
    fine: [Kept; 2],
    whole: Kept,
    /// The same, for when nothing is remembered.
    alone: Kept,
}

/// What is remembered of an object.
#[derive(Default)]
pub struct Memory {
    /// The pictures where it was clicked on, by their numbers.
    clicked: Vec<(i64, Kept, Vec<f32>)>,
    /// The last pictures where it was looked for, the oldest first, in one piece, and how many.
    recent: Option<(Kept, usize)>,
    /// What it looked like in the last ones, the last one first.
    looks: VecDeque<Vec<f32>>,
    /// It was not in the last picture.
    lost: bool,
}

impl Memory {
    /// To follow it another way from a picture clicked on: what came after is forgotten.
    pub fn restart(&mut self) {
        self.recent = None;
        self.looks.clear();
        self.lost = false;
    }
}

/// The models, read for one piece of work.
pub struct Eye<'a, 'b> {
    job: &'a mut Job<'b>,
    look: Model,
    find: Model,
    keep: Model,
    both: Model,
    next: Model,
    recall: Model,
    tables: Tables,
}

fn one(got: Vec<Got>) -> Result<Got, Trouble> {
    got.into_iter().next().ok_or_else(|| Trouble::Refused("nothing came back".into()))
}

fn kept(got: Got) -> Result<Kept, Trouble> {
    got.kept().ok_or_else(|| Trouble::Refused("nothing was kept".into()))
}

fn floats(got: Got) -> Vec<f32> {
    got.data().map(|t| t.floats()).unwrap_or_default()
}

impl<'a, 'b> Eye<'a, 'b> {
    /// `file`: that of the models ([`crate::pack_sam`]).
    pub fn open(job: &'a mut Job<'b>, file: &Path) -> Result<Eye<'a, 'b>, Trouble> {
        let mut read = |name: &str| job.load_part(file, name);
        let (look, find, recall, keep, both, next) = (read("look")?, read("find")?, read("recall")?, read("keep")?, read("both")?, read("next")?);
        Ok(Eye { job, look, find, recall, keep, both, next, tables: Tables::read() })
    }

    /// Looks at a picture: `rgb`, its `PICTURE_SIDE` rows of as many pixels, three bytes each.
    pub fn look(&mut self, rgb: &[u8]) -> Result<Seen, Trouble> {
        let mut picture = Tensor::zeros(Kind::U8, &[1, PICTURE, PICTURE, 3]);
        if rgb.len() != picture.bytes().len() {
            return Err(Trouble::Refused(format!("a picture of {} bytes", rgb.len())));
        }
        picture.bytes_mut().copy_from_slice(rgb);
        let got = self.job.run(&self.look, &[("picture", Feed::Data(&picture))], &["feats0", "feats1", "feats2", "start"].map(|n| (n, Want::Stay)))?;
        let mut got = got.into_iter().map(kept);
        let mut next = || got.next().unwrap_or_else(|| Err(Trouble::Refused("nothing came back".into())));
        Ok(Seen { fine: [next()?, next()?], whole: next()?, alone: next()? })
    }

    /// Everything it may be, in the order of the model: the first one is for what is told precisely.
    fn find(&mut self, seen: &Seen, whole: &Kept, (places, kinds): (Tensor, Tensor)) -> Result<Vec<Found>, Trouble> {
        let inputs = [("feats0", Feed::Kept(&seen.fine[0])), ("feats1", Feed::Kept(&seen.fine[1])), ("feats2", Feed::Kept(whole)), ("input_points", Feed::Data(&places)), ("input_labels", Feed::Data(&kinds))];
        let got = self.job.run(&self.find, &inputs, &["masks", "scores", "looks", "there"].map(|n| (n, Want::Back)))?;
        let [masks, scores, looks, there] = <[Got; 4]>::try_from(got).map_err(|_| Trouble::Refused("not all came back".into()))?.map(floats);
        let there = there.first().copied().unwrap_or(-1.0);
        if masks.len() != scores.len() * MASK * MASK || looks.len() != scores.len() * WIDE {
            return Err(Trouble::Refused("not the masks expected".into()));
        }
        let all = masks.chunks(MASK * MASK).zip(looks.chunks(WIDE)).zip(scores);
        Ok(all.map(|((mask, look), score)| Found { mask: mask.to_vec(), score, there, look: look.to_vec() }).collect())
    }

    /// What may be meant by what is told in a picture. A single click means the whole of something first,
    /// however sure the model is of it, then a part, then a detail: a person, their coat, a pocket.
    pub fn guess(&mut self, seen: &Seen, told: &Told) -> Result<Vec<Found>, Trouble> {
        let mut all = self.find(seen, &seen.alone, told.given())?;
        // For the model: what is told precisely, the whole, the detail, the part.
        if all.len() == 4 {
            all.swap(2, 3);
        }
        if told.is_vague() {
            all.remove(0);
        }
        Ok(all.into_iter().map(Found::tidied).collect())
    }

    /// Remembers an object where it was clicked on.
    pub fn remember(&mut self, memory: &mut Memory, picture: i64, seen: &Seen, found: &Found) -> Result<(), Trouble> {
        let tokens = self.keep(seen, found, true)?;
        memory.clicked.retain(|c| c.0 != picture);
        memory.clicked.push((picture, tokens, found.look.clone()));
        Ok(())
    }

    fn keep(&mut self, seen: &Seen, found: &Found, clicked: bool) -> Result<Kept, Trouble> {
        let (mask, there, clicked) = (Tensor::f32(&[1, 1, MASK, MASK], &found.mask), Tensor::f32(&[1, 1], &[found.there]), Tensor::bool(&[1], &[clicked]));
        let inputs = [("vision_features", Feed::Kept(&seen.whole)), ("mask", Feed::Data(&mask)), ("object_score_logits", Feed::Data(&there)), ("is_mask_from_pts", Feed::Data(&clicked))];
        kept(one(self.job.run(&self.keep, &inputs, &[("kept", Want::Stay)])?)?)
    }

    /// Finds the object of `memory` in picture number `picture`, the next one `way` (1 or −1) after the
    /// last, and remembers it.
    pub fn follow(&mut self, memory: &mut Memory, picture: i64, way: i64, seen: &Seen) -> Result<Found, Trouble> {
        let recalled = self.recall(memory, picture, way, seen)?;
        // Nothing is told: a place that is none.
        let nowhere = (Tensor::zeros(Kind::F32, &[1, 1, 1, 2]), Tensor::i32(&[1, 1, 1], &[-1]));
        let mut all = self.find(seen, &recalled, nowhere)?;
        drop(recalled);
        all.remove(0);
        let mut found = all.into_iter().max_by(|a, b| a.score.total_cmp(&b.score)).ok_or_else(|| Trouble::Refused("no mask".into()))?.tidied();
        // Something else may look a bit like it once it is gone, after a cut for instance: it takes more
        // to believe it is back than to believe it is still there.
        memory.lost = if memory.lost { found.there < 3.0 || found.score < 0.8 } else { found.there < 1.0 };
        if memory.lost {
            // Hidden, or out of the picture. What it was like before is worth more than such a picture
            // to find it again: this one is not remembered.
            found.mask.fill(AWAY);
            found.there = found.there.min(0.0);
            found.look.clone_from(&self.tables.nothing);
            return Ok(found);
        }
        let tokens = self.keep(seen, &found, false)?;
        memory.recent = Some(match memory.recent.take() {
            None => (tokens, 1),
            Some((all, n)) => {
                let (model, n) = if n < RECENT { (&self.both, n + 1) } else { (&self.next, n) };
                (kept(one(self.job.run(model, &[("a", Feed::Kept(&all)), ("b", Feed::Kept(&tokens))], &[("ab", Want::Stay)])?)?)?, n)
            }
        });
        memory.looks.push_front(found.look.clone());
        memory.looks.truncate(LOOKS);
        Ok(found)
    }

    fn recall(&mut self, memory: &Memory, picture: i64, way: i64, seen: &Seen) -> Result<Kept, Trouble> {
        let ages = &self.tables.ages;
        let (mut all, mut old): (Option<Kept>, Vec<f32>) = (None, Vec::new());
        let mut held = Vec::new();
        for (_, tokens, _) in &memory.clicked {
            old.extend(ages[CLICKED]);
            held.push(tokens);
        }
        if let Some((tokens, n)) = &memory.recent {
            (0..*n).rev().for_each(|ago| old.extend(ages[ago]));
            held.push(tokens);
        }
        let mut held = held.into_iter();
        let Some(first) = held.next() else { return Err(Trouble::Refused("nothing to follow".into())) };
        for tokens in held {
            all = Some(kept(one(self.job.run(&self.both, &[("a", Feed::Kept(all.as_ref().unwrap_or(first))), ("b", Feed::Kept(tokens))], &[("ab", Want::Stay)])?)?)?);
        }
        let since = memory.clicked.iter().map(|c| ((picture - c.0) * way, &c.2)).filter(|c| c.0 >= 0);
        let looks: Vec<(i64, &Vec<f32>)> = since.chain(memory.looks.iter().enumerate().map(|(k, l)| (k as i64 + 1, l))).collect();
        // Four pieces for each look.
        let when: Vec<f32> = looks.iter().flat_map(|(ago, _)| std::iter::repeat_n(self.tables.when(*ago as f32), WIDE / DEEP).flatten()).collect();
        let pieces: Vec<f32> = looks.iter().flat_map(|l| l.1.iter().copied()).collect();
        let (blocks, n) = (old.len() / DEEP, pieces.len() / DEEP);
        let (ages, looks, when) = (Tensor::f32(&[blocks, 1, DEEP], &old), Tensor::f32(&[n, 1, DEEP], &pieces), Tensor::f32(&[n, 1, DEEP], &when));
        let inputs = [("feats2", Feed::Kept(&seen.whole)), ("memory", Feed::Kept(all.as_ref().unwrap_or(first))), ("ages", Feed::Data(&ages)), ("looks", Feed::Data(&looks)), ("when", Feed::Data(&when))];
        kept(one(self.job.run(&self.recall, &inputs, &[("recalled", Want::Stay)])?)?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn found(inside: impl Fn(usize, usize) -> bool) -> Found {
        let mask = (0..MASK * MASK).map(|i| if inside(i % MASK, i / MASK) { 3.0 } else { -5.0 }).collect();
        Found { mask, score: 1.0, there: 1.0, look: Vec::new() }
    }

    #[test]
    fn specks_and_pinholes_go_away() {
        let disc = |x: usize, y: usize| x.abs_diff(100).pow(2) + y.abs_diff(90).pow(2) < 900;
        let speck = |x: usize, y: usize| (200..203).contains(&x) && (10..14).contains(&y);
        let hole = |x: usize, y: usize| (95..98).contains(&x) && y == 90;
        // Large enough to be meant: a hand away from the body, a gap under an arm.
        let part = |x: usize, y: usize| (0..8).contains(&x) && (248..256).contains(&y);
        let gap = |x: usize, y: usize| (104..110).contains(&x) && (84..92).contains(&y);
        let got = found(|x, y| (disc(x, y) && !hole(x, y) && !gap(x, y)) || speck(x, y) || part(x, y)).tidied();
        let want = found(|x, y| (disc(x, y) && !gap(x, y)) || part(x, y));
        assert!(got.mask.iter().zip(&want.mask).all(|(a, b)| (*a > 0.0) == (*b > 0.0)));
        // A tiny object is still one.
        assert_eq!(found(|x, y| x == 9 && y == 9).tidied().mask, found(|x, y| x == 9 && y == 9).mask);
        assert_eq!(found(|_, _| false).tidied().mask, vec![-5.0; MASK * MASK]);
    }
}
