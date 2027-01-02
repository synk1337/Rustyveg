//! An object cut out of a picture from a click on it, then followed from picture to picture.
//!
//! The model ([`crate::sam`]) looks at a picture on its own; what makes it follow an object is what it is
//! reminded of: the pictures where the object was clicked on, the last few where it was found, and what
//! it looked like in a few more. That memory is here ([`Memory`]). It stays on the graphics card.

use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::rc::Rc;

use crate::client::{Asked, Feed, Got, Job, Kept, Model, Trouble, Want};
use crate::sam::{DEEP, FINES, MASK, PICTURE, PIECES, PLACES, REMEMBERED, SMALL_PLACES, SMALLS, Tables, WIDE, names};
use crate::tensor::{Kind, Tensor};

/// The file of its models, beside the libraries of the engine ([`crate::Engine::file`]).
pub const MODELS: &str = "cutout.models";

/// Side of the pictures it is given, whatever their shape, and of the masks it gives back.
pub const PICTURE_SIDE: usize = PICTURE;
pub const MASK_SIDE: usize = MASK;

/// The last pictures that it remembers, with those clicked on. It learned to remember more: it follows as
/// well with these, in much less time.
const RECENT: usize = 1 + SMALLS;
/// Which age, in the table of the model, is that of a picture clicked on.
const CLICKED: usize = 6;
/// Of those it remembers this many, the nearest ones.
pub const CLICKED_MOST: usize = 2;
/// Its models, as they are named in their file, in the order they are needed.
const ALL: [&str; 4] = ["look", "find", "keep", "follow"];
/// Of how many it remembers what the object looked like.
const LOOKS: usize = 15;

/// Which of the things the model finds is what it is told precisely: the last one, after the whole of
/// something, a part of it and a detail.
const PRECISE: usize = 3;

/// How sure the model is at least that the object is there, when what it found looks like it.
const LEAST: f32 = 0.3;
/// How alike two looks of the same object are, at least (0: nothing in common; 1: the same). Of other
/// things, they have next to nothing in common.
const ALIKE: f32 = 0.5;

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
    /// How well a frame drawn around it fits it, from 0 to 1: a frame goes around what is meant, no more.
    fn fits(&self, [a, b]: [[f32; 2]; 2]) -> f32 {
        let (mut from, mut to) = ([1.0f32; 2], [0.0f32; 2]);
        for i in (0..MASK * MASK).filter(|i| self.mask[*i] > 0.0) {
            let at = [(i % MASK) as f32, (i / MASK) as f32];
            for k in 0..2 {
                from[k] = from[k].min(at[k] / MASK as f32);
                to[k] = to[k].max((at[k] + 1.0) / MASK as f32);
            }
        }
        let area = |from: [f32; 2], to: [f32; 2]| (to[0] - from[0]).max(0.0) * (to[1] - from[1]).max(0.0);
        let (least, most) = ([a[0].min(b[0]), a[1].min(b[1])], [a[0].max(b[0]), a[1].max(b[1])]);
        let both = area([from[0].max(least[0]), from[1].max(least[1])], [to[0].min(most[0]), to[1].min(most[1])]);
        both / (area(from, to) + area(least, most) - both).max(1e-6)
    }

    /// Without the specks and pinholes there may be around and inside the object.
    #[must_use]
    pub fn tidied(mut self) -> Found {
        tidy(&mut self.mask);
        self
    }
}

/// Takes away the specks and pinholes of a mask: patches of very few places, turned into what surrounds
/// them.
pub(crate) fn tidy(mask: &mut [f32]) {
    let inside = mask.iter().filter(|v| **v > 0.0).count();
    let few = (inside / 100).clamp(3, 24);
    let mut seen = vec![false; mask.len()];
    let (mut patch, mut small) = (Vec::<usize>::new(), Vec::<usize>::new());
    for start in 0..seen.len() {
        if std::mem::replace(&mut seen[start], true) {
            continue;
        }
        let side = mask[start] > 0.0;
        patch.clear();
        patch.push(start);
        let mut next = 0;
        while let Some(&at) = patch.get(next) {
            next += 1;
            for to in beside(at) {
                if (mask[to] > 0.0) == side && !std::mem::replace(&mut seen[to], true) {
                    patch.push(to);
                }
            }
        }
        if patch.len() <= few {
            small.extend(&patch);
        }
    }
    // Not when nothing else would be left of it.
    if small.iter().filter(|at| mask[**at] > 0.0).count() < inside {
        for at in small {
            mask[at] = -mask[at];
        }
    }
}

/// An object once something is added to it, or taken from it.
#[derive(Clone, Debug)]
pub struct Part {
    /// Which of the things a click may mean: the whole of something, a part of it, a detail, or what is
    /// right there.
    pub choice: usize,
    pub out: bool,
    /// Above 0 where the object is then.
    pub mask: Vec<f32>,
}

/// A picture it has looked at.
pub struct Seen {
    fine: [Kept; 2],
    whole: Kept,
    /// The same, for when nothing is remembered.
    alone: Kept,
}

/// A picture as it is remembered with an object in it: with all its places, and in small.
struct Print {
    fine: Kept,
    small: Kept,
}

/// What is remembered of an object.
#[derive(Default)]
pub struct Memory {
    /// The pictures where it was clicked on, by their numbers.
    clicked: Vec<(i64, Print, Vec<f32>)>,
    /// The last pictures where it was seen, the last one first.
    recent: VecDeque<Print>,
    /// What it looked like in the last ones, the last one first.
    looks: VecDeque<Vec<f32>>,
    /// It was not in the last picture.
    lost: bool,
}

impl Memory {
    /// To follow it another way from a picture clicked on: what came after is forgotten.
    pub fn restart(&mut self) {
        self.recent.clear();
        self.looks.clear();
        self.lost = false;
    }

    /// It was not in the picture before the one it is about to be looked for in.
    pub fn lose(&mut self) {
        self.lost = true;
    }

    /// Whether what was found is the object. Something else may be found once it is gone, after a cut for
    /// instance: it takes more to believe that it is back than that it is still there. Unless it looks like
    /// the object when it was last seen: of something drawn, or half hidden, the model is never that sure.
    /// What it looked like where it was clicked on says less: someone else may look as much like it.
    fn believes(&self, found: &Found) -> bool {
        let alike = |known: &Vec<f32>| alike(known, &found.look) >= ALIKE;
        let sure = if self.lost { found.there >= 3.0 && found.score >= 0.8 } else { found.there >= 1.0 };
        sure || (found.there >= LEAST && found.score >= 0.7 && self.looks.iter().take(3).any(alike))
    }
}

/// The models, read for one piece of work, each when it is needed.
pub struct Eye<'a, 'b> {
    job: &'a mut Job<'b>,
    file: PathBuf,
    models: HashMap<&'static str, Rc<Model>>,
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
        let mut eye = Eye { job, file: file.to_owned(), models: HashMap::new(), tables: Tables::read() };
        eye.model("look")?;
        Ok(eye)
    }

    /// Whether all its models are at hand.
    pub fn is_ready(&self) -> bool {
        self.models.len() == ALL.len()
    }

    /// Reads those that are not, for what comes next.
    pub fn get_ready(&mut self) -> Result<(), Trouble> {
        ALL.iter().try_for_each(|name| self.model(name).map(drop))
    }

    fn model(&mut self, name: &'static str) -> Result<Rc<Model>, Trouble> {
        if let Some(model) = self.models.get(name) {
            return Ok(model.clone());
        }
        let model = Rc::new(self.job.load_part(&self.file, name)?);
        self.models.insert(name, model.clone());
        Ok(model)
    }

    /// Looks at a picture: `rgb`, its `PICTURE_SIDE` rows of as many pixels, three bytes each.
    pub fn look(&mut self, rgb: &[u8]) -> Result<Seen, Trouble> {
        let asked = self.ask_to_look(rgb)?;
        self.seen(asked)
    }

    fn ask_to_look(&mut self, rgb: &[u8]) -> Result<Asked, Trouble> {
        let mut picture = Tensor::zeros(Kind::U8, &[1, PICTURE, PICTURE, 3]);
        if rgb.len() != picture.bytes().len() {
            return Err(Trouble::Refused(format!("a picture of {} bytes", rgb.len())));
        }
        picture.bytes_mut().copy_from_slice(rgb);
        let model = self.model("look")?;
        self.job.ask(&model, &[("picture", Feed::Data(&picture))], &["feats0", "feats1", "feats2", "start"].map(|n| (n, Want::Stay)))
    }

    fn seen(&mut self, asked: Asked) -> Result<Seen, Trouble> {
        let mut got = self.job.answer(asked)?.into_iter().map(kept);
        let mut next = || got.next().unwrap_or_else(|| Err(Trouble::Refused("nothing came back".into())));
        Ok(Seen { fine: [next()?, next()?], whole: next()?, alone: next()? })
    }

    /// Everything it may be, in the order of the model: the first one is for what is told precisely.
    fn find(&mut self, seen: &Seen, whole: &Kept, (places, kinds): (Tensor, Tensor)) -> Result<Vec<Found>, Trouble> {
        let inputs = [("feats0", Feed::Kept(&seen.fine[0])), ("feats1", Feed::Kept(&seen.fine[1])), ("feats2", Feed::Kept(whole)), ("input_points", Feed::Data(&places)), ("input_labels", Feed::Data(&kinds))];
        let model = self.model("find")?;
        let got = self.job.run(&model, &inputs, &["masks", "scores", "looks", "there"].map(|n| (n, Want::Back)))?;
        let [masks, scores, looks, there] = <[Got; 4]>::try_from(got).map_err(|_| Trouble::Refused("not all came back".into()))?.map(floats);
        let there = there.first().copied().unwrap_or(-1.0);
        if masks.len() != scores.len() * MASK * MASK || looks.len() != scores.len() * WIDE {
            return Err(Trouble::Refused("not the masks expected".into()));
        }
        let all = masks.chunks(MASK * MASK).zip(looks.chunks(WIDE)).zip(scores);
        Ok(all.map(|((mask, look), score)| Found { mask: mask.to_vec(), score, there, look: look.to_vec() }).collect())
    }

    /// What may be meant by what is told in a picture, the likeliest first. A single click means the whole
    /// of something first, however sure the model is of it, then a part, then a detail: a person, their
    /// coat, a pocket.
    pub fn guess(&mut self, seen: &Seen, told: &Told) -> Result<Vec<Found>, Trouble> {
        let mut all = self.meant(seen, told)?;
        if told.is_vague() {
            all.truncate(PRECISE);
        }
        Ok(all.into_iter().map(|(_, f)| f).collect())
    }

    /// The same with what each one is: the whole of something, a part of it, a detail, or what is told
    /// precisely (`PRECISE`).
    fn meant(&mut self, seen: &Seen, told: &Told) -> Result<Vec<(usize, Found)>, Trouble> {
        let mut all: Vec<Found> = self.find(seen, &seen.alone, told.given())?.into_iter().map(Found::tidied).collect();
        // For the model: what is told precisely, the whole, the detail, the part.
        if all.len() == PRECISE + 1 {
            all.swap(2, 3);
            all.rotate_left(1);
        }
        let mut all: Vec<(usize, Found)> = all.into_iter().enumerate().collect();
        match told.frame {
            Some(frame) if all.len() > 1 => {
                // Of the first two, the one the frame was drawn around.
                let worth = |f: &Found| f.score.max(0.0).powi(2) * f.fits(frame);
                if worth(&all[1].1) > worth(&all[0].1) {
                    all.swap(0, 1);
                }
                // What is told precisely is a sliver of it at times. When it is the same thing, its edge is
                // the best one.
                if all.last().is_some_and(|last| share(&last.1.mask, &all[0].1.mask) > 0.85) {
                    all.rotate_right(1);
                }
            }
            None if !told.is_vague() => all.rotate_right(1),
            _ => {}
        }
        Ok(all)
    }

    /// What a click, or a frame, may change of an object whose outline is `known` in the picture: what is
    /// there is added to it, or taken from it (`out`; when it is not said, taken when all of it is of the
    /// object already). The likeliest first; nothing when nothing would change.
    pub fn change(&mut self, seen: &Seen, known: &[f32], told: &Told, out: Option<bool>) -> Result<Vec<Part>, Trouble> {
        /// More of the object than this is the object itself, not a part to take away.
        const MOST: f32 = 0.6;
        /// Less than this of what is there missing from the object: nothing to add.
        const ALL: f32 = 0.85;
        let mut all = self.meant(seen, told)?;
        let within = |f: &Found| known.iter().zip(&f.mask).filter(|(k, v)| **k > 0.0 && **v > 0.0).count() as f32;
        let size = |m: &[f32]| m.iter().filter(|v| **v > 0.0).count() as f32;
        let out = out.unwrap_or_else(|| all.first().is_some_and(|(_, f)| within(f) > ALL * size(&f.mask)));
        let at = told.clicks.first().filter(|_| told.is_vague()).map(|c| c.0);
        if out && at.is_some() {
            // One of its parts, the one that stands out the most; the whole of something only when it is
            // something else than the object. What is nearly all of it comes last.
            let is_most = |f: &Found| within(f) > MOST * size(known);
            let whole = all.remove(0);
            all.sort_by(|a, b| is_most(&a.1).cmp(&is_most(&b.1)).then(b.1.score.total_cmp(&a.1.score)));
            if !is_most(&whole.1) {
                all.insert(0, whole);
            }
        }
        let mut parts: Vec<Part> = Vec::new();
        for (choice, f) in all {
            let Some(mask) = combined(known, &f.mask, at, out) else { continue };
            let differ = |a: &[f32], b: &[f32]| a.iter().zip(b).filter(|(a, b)| (**a > 0.0) != (**b > 0.0)).count();
            // Not twice nearly the same.
            if parts.iter().all(|p| differ(&p.mask, &mask) * 20 > differ(&mask, known)) {
                parts.push(Part { choice, out, mask });
            }
        }
        Ok(parts)
    }

    /// The same change of an object found anew: what `change` gave under `choice`. `None` when there is
    /// nothing left to change.
    pub fn redo(&mut self, seen: &Seen, known: &[f32], told: &Told, out: bool, choice: usize) -> Result<Option<Vec<f32>>, Trouble> {
        let at = told.clicks.first().filter(|_| told.is_vague()).map(|c| c.0);
        let part = self.meant(seen, told)?.into_iter().find(|(k, _)| *k == choice);
        Ok(part.and_then(|(_, f)| combined(known, &f.mask, at, out)))
    }

    /// Remembers an object whose outline is known in a picture (above 0 inside), as if it had been clicked
    /// on there. When more than `CLICKED_MOST` are, the farthest one is forgotten.
    pub fn know(&mut self, memory: &mut Memory, picture: i64, seen: &Seen, mask: &[f32]) -> Result<(), Trouble> {
        let (print, look) = self.known(seen, mask, true)?;
        memory.clicked.retain(|c| c.0 != picture);
        memory.clicked.push((picture, print, look));
        if memory.clicked.len() > CLICKED_MOST
            && let Some(k) = (0..memory.clicked.len()).max_by_key(|k| (memory.clicked[*k].0 - picture).abs())
        {
            memory.clicked.remove(k);
        }
        Ok(())
    }

    /// Remembers an object whose outline is known in the picture before the one it is about to be followed
    /// in, as if it had just been followed there.
    pub fn recollect(&mut self, memory: &mut Memory, seen: &Seen, mask: &[f32]) -> Result<(), Trouble> {
        memory.lost = false;
        let (print, look) = self.known(seen, mask, false)?;
        just_seen(memory, print, look);
        Ok(())
    }

    /// Remembers another outline than the one that was just found in a picture.
    pub fn amend(&mut self, memory: &mut Memory, seen: &Seen, mask: &[f32]) -> Result<(), Trouble> {
        memory.recent.pop_front();
        memory.looks.pop_front();
        self.recollect(memory, seen, mask)
    }

    fn known(&mut self, seen: &Seen, mask: &[f32], clicked: bool) -> Result<(Print, Vec<f32>), Trouble> {
        let found = Found { mask: mask.to_vec(), score: 1.0, there: 10.0, look: Vec::new() };
        // What it looks like: found again in the same picture.
        let own = Memory { clicked: vec![(0, self.keep(seen, &found, true)?, Vec::new())], ..Memory::default() };
        let asked = self.ask_again(&own, 0, 1, seen)?;
        let look = self.found_again(asked)?.0.look;
        let print = if clicked { own.clicked.into_iter().next().map(|c| c.1) } else { None };
        Ok((print.map_or_else(|| self.keep(seen, &found, false), Ok)?, look))
    }

    fn keep(&mut self, seen: &Seen, found: &Found, clicked: bool) -> Result<Print, Trouble> {
        let (mask, there, clicked) = (Tensor::f32(&[1, 1, MASK, MASK], &found.mask), Tensor::f32(&[1, 1], &[found.there]), Tensor::bool(&[1], &[clicked]));
        let inputs = [("vision_features", Feed::Kept(&seen.whole)), ("mask", Feed::Data(&mask)), ("object_score_logits", Feed::Data(&there)), ("is_mask_from_pts", Feed::Data(&clicked))];
        let model = self.model("keep")?;
        let mut got = self.job.run(&model, &inputs, &[("kept", Want::Stay), ("small", Want::Stay)])?;
        let small = got.pop().map_or_else(|| Err(Trouble::Refused("nothing came back".into())), kept)?;
        Ok(Print { fine: kept(one(got)?)?, small })
    }

    /// Finds the object of `memory` in picture number `picture`, the next one `way` (1 or −1) after the
    /// last, and remembers it. The picture after that one, if it is known already (`next`), is looked at
    /// meanwhile, so that the graphics card never waits.
    pub fn follow(&mut self, memory: &mut Memory, picture: i64, way: i64, seen: &Seen, next: Option<&[u8]>) -> Result<(Found, Option<Seen>), Trouble> {
        let asked = self.ask_again(memory, picture, way, seen)?;
        let next = next.map(|rgb| self.ask_to_look(rgb)).transpose()?;
        let (found, print) = self.found_again(asked)?;
        let next = next.map(|asked| self.seen(asked)).transpose()?;
        let mut found = found.tidied();
        memory.lost = !memory.believes(&found);
        if memory.lost {
            // Hidden, or out of the picture. What it was like before is worth more than such a picture
            // to find it again: this one is not remembered.
            found.mask.fill(AWAY);
            found.there = found.there.min(0.0);
            found.look.clone_from(&self.tables.nothing);
            return Ok((found, next));
        }
        just_seen(memory, print, found.look.clone());
        Ok((found, next))
    }

    /// Where is the object of `memory` in a picture? [`found_again`](Self::found_again) tells.
    fn ask_again(&mut self, memory: &Memory, picture: i64, way: i64, seen: &Seen) -> Result<Asked, Trouble> {
        /// What is not there: it is not looked at.
        const ABSENT: f32 = -4_000.0;
        // Two of them have all their places. The nearest one where it was clicked on: without, one of two
        // people shown together is soon lost. And the last one: without, the outline gets rough once the
        // other is far.
        let mut clicked: Vec<_> = memory.clicked.iter().map(|c| ((c.0 - picture).abs(), &c.1)).collect();
        clicked.sort_by_key(|c| c.0);
        let mut clicked = clicked.into_iter().map(|c| (c.1, CLICKED));
        let Some(first) = clicked.next() else { return Err(Trouble::Refused("nothing to follow".into())) };
        let mut recent = memory.recent.iter().zip(0..);
        let (fines, smalls) = ([Some(first), recent.next()], clicked.chain(recent).map(Some).chain(std::iter::repeat(None)).take(SMALLS));
        let (mut ages, mut weights, mut held) = (Vec::new(), Vec::new(), Vec::new());
        // Each place of a small one is worth four.
        for (print, places, worth) in fines.into_iter().map(|p| (p, PLACES, 0.0)).chain(smalls.map(|p| (p, SMALL_PLACES, 4f32.ln()))) {
            let (print, age) = print.map_or((first.0, None), |(print, age)| (print, Some(age)));
            ages.extend(age.map_or([0.0; DEEP], |age| self.tables.ages[age]));
            weights.resize(weights.len() + places, if age.is_some() { worth } else { ABSENT });
            held.push(Feed::Kept(if places == PLACES { &print.fine } else { &print.small }));
        }
        let since = memory.clicked.iter().map(|c| ((picture - c.0) * way, &c.2)).filter(|c| c.0 >= 0 && !c.1.is_empty());
        let looks: Vec<(i64, &Vec<f32>)> = since.chain(memory.looks.iter().enumerate().map(|(k, l)| (k as i64 + 1, l))).take(PIECES * DEEP / WIDE).collect();
        // Four pieces for each look.
        let mut when: Vec<f32> = looks.iter().flat_map(|(ago, _)| std::iter::repeat_n(self.tables.when(*ago as f32), WIDE / DEEP).flatten()).collect();
        let mut pieces: Vec<f32> = looks.iter().flat_map(|l| l.1.iter().copied()).collect();
        weights.resize(weights.len() + pieces.len() / DEEP, 0.0);
        weights.resize(REMEMBERED, ABSENT);
        when.resize(PIECES * DEEP, 0.0);
        pieces.resize(PIECES * DEEP, 0.0);
        let (ages, looks, when, weights) = (Tensor::f32(&[FINES + SMALLS, 1, DEEP], &ages), Tensor::f32(&[PIECES, 1, DEEP], &pieces), Tensor::f32(&[PIECES, 1, DEEP], &when), Tensor::f32(&[1, REMEMBERED, 1], &weights));
        let names: Vec<String> = names("fine", FINES).into_iter().chain(names("small", SMALLS)).collect();
        let mut inputs = vec![
            ("feats0", Feed::Kept(&seen.fine[0])), ("feats1", Feed::Kept(&seen.fine[1])), ("whole", Feed::Kept(&seen.whole)),
            ("ages", Feed::Data(&ages)), ("looks", Feed::Data(&looks)), ("when", Feed::Data(&when)), ("weights", Feed::Data(&weights)),
        ];
        inputs.extend(names.iter().map(String::as_str).zip(held));
        let model = self.model("follow")?;
        self.job.ask(&model, &inputs, &[("mask", Want::Back), ("score", Want::Back), ("look", Want::Back), ("there", Want::Back), ("kept", Want::Stay), ("small", Want::Stay)])
    }

    /// The best mask of it, and what to remember of it.
    fn found_again(&mut self, asked: Asked) -> Result<(Found, Print), Trouble> {
        let got = self.job.answer(asked)?;
        let [mask, score, look, there, fine, small] = <[Got; 6]>::try_from(got).map_err(|_| Trouble::Refused("not all came back".into()))?;
        let [mask, score, look, there] = [mask, score, look, there].map(floats);
        if mask.len() != MASK * MASK || look.len() != WIDE {
            return Err(Trouble::Refused("not the mask expected".into()));
        }
        let first = |v: &[f32]| v.first().copied().unwrap_or(-1.0);
        Ok((Found { mask, score: first(&score), there: first(&there), look }, Print { fine: kept(fine)?, small: kept(small)? }))
    }
}

/// The last picture where it was seen, for the next ones.
fn just_seen(memory: &mut Memory, print: Print, look: Vec<f32>) {
    memory.recent.push_front(print);
    memory.recent.truncate(RECENT);
    memory.looks.push_front(look);
    memory.looks.truncate(LOOKS);
}

/// How much two looks have in common: 1 for the same.
fn alike(a: &[f32], b: &[f32]) -> f32 {
    let with = |a: &[f32], b: &[f32]| a.iter().zip(b).map(|(a, b)| a * b).sum::<f32>();
    with(a, b) / (with(a, a) * with(b, b)).sqrt().max(1e-6)
}

/// How much two masks have in common, from 0 to 1.
pub(crate) fn share(a: &[f32], b: &[f32]) -> f32 {
    let count = |f: &dyn Fn(bool, bool) -> bool| a.iter().zip(b).filter(|(a, b)| f(**a > 0.0, **b > 0.0)).count();
    count(&|a, b| a && b) as f32 / count(&|a, b| a || b).max(1) as f32
}

/// `known` with `part` added to it, or taken from it (`out`); at a click, only what is of one piece with
/// that place. `None` when nothing changes.
fn combined(known: &[f32], part: &[f32], at: Option<[f32; 2]>, out: bool) -> Option<Vec<f32>> {
    /// How far from the click the piece may start, in cells.
    const NEAR: usize = 4;
    let mut changes: Vec<bool> = known.iter().zip(part).map(|(k, p)| *p > 0.0 && (*k > 0.0) == out).collect();
    if let Some(at) = at {
        let [cx, cy] = at.map(|v| ((v.max(0.0) * MASK as f32) as usize).min(MASK - 1));
        let away = |i: usize| (i % MASK).abs_diff(cx).max((i / MASK).abs_diff(cy));
        let start = (0..MASK * MASK).filter(|i| changes[*i] && away(*i) <= NEAR).min_by_key(|i| away(*i))?;
        let mut piece = vec![false; changes.len()];
        piece[start] = true;
        let mut to_do = vec![start];
        while let Some(i) = to_do.pop() {
            for n in beside(i) {
                if changes[n] && !std::mem::replace(&mut piece[n], true) {
                    to_do.push(n);
                }
            }
        }
        changes = piece;
    }
    if !changes.contains(&true) {
        return None;
    }
    // One cell around too, where the outline goes between what changes and what does not.
    let both = |k: f32, p: f32| if out { k.min(-p) } else { k.max(p) };
    let mut all: Vec<f32> = known.iter().zip(part).enumerate().map(|(i, (k, p))| if around(i, 1).any(|n| changes[n]) { both(*k, *p) } else { *k }).collect();
    // The two outlines are not quite the same where they meet: the slit left between two parts, or the rim
    // of what was taken away, is no more than two cells wide. What is wider is there for something.
    let side: Vec<bool> = all.iter().map(|v| (*v > 0.0) == out).collect();
    let wide: Vec<bool> = (0..side.len()).map(|i| around(i, 1).all(|n| side[n])).collect();
    for i in 0..all.len() {
        if side[i] && around(i, 2).any(|n| changes[n]) && !around(i, 1).any(|n| wide[n]) {
            all[i] = if out { -1.0 } else { 1.0 };
        }
    }
    tidy(&mut all);
    Some(all)
}

/// The cells no more than `far` rows and columns away from cell `i`, itself included.
fn around(i: usize, far: usize) -> impl Iterator<Item = usize> {
    let (x, y) = (i % MASK, i / MASK);
    let columns = x.saturating_sub(far)..(x + far + 1).min(MASK);
    (y.saturating_sub(far)..(y + far + 1).min(MASK)).flat_map(move |v| columns.clone().map(move |u| v * MASK + u))
}

/// The cells that touch cell `i` by a side.
fn beside(i: usize) -> impl Iterator<Item = usize> {
    let (x, y) = (i % MASK, i / MASK);
    let around = [(x > 0, i.wrapping_sub(1)), (x + 1 < MASK, i + 1), (y > 0, i.wrapping_sub(MASK)), (y + 1 < MASK, i + MASK)];
    around.into_iter().filter(|a| a.0).map(|a| a.1)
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

    #[test]
    fn the_object_is_believed_to_be_back_when_it_looks_like_it() {
        let seen = |there: f32, score: f32, look: [f32; 3]| Found { mask: Vec::new(), score, there, look: look.to_vec() };
        let (own, other) = ([1.0, 0.2, 0.0], [0.1, -0.3, 1.0]);
        let mut memory = Memory { looks: [own.to_vec()].into(), ..Memory::default() };
        // Still there, somewhat; then hardly, and another.
        assert!(memory.believes(&seen(1.2, 0.3, other)) && memory.believes(&seen(0.5, 0.8, [0.9, 0.4, 0.3])));
        assert!(!memory.believes(&seen(0.5, 0.8, other)) && !memory.believes(&seen(0.1, 0.9, own)) && !memory.believes(&seen(0.5, 0.5, own)));
        // Gone: another that is somewhat there is not it.
        memory.lose();
        assert!(!memory.believes(&seen(2.0, 0.9, other)) && memory.believes(&seen(3.5, 0.9, other)) && memory.believes(&seen(0.5, 0.8, own)));
    }

    /// Which places are inside.
    fn places(m: &[f32]) -> Vec<bool> {
        m.iter().map(|v| *v > 0.0).collect()
    }

    #[test]
    fn a_part_is_added_or_taken_away_where_it_was_clicked() {
        let square = |x0: usize, y0: usize, x1: usize, y1: usize| move |x: usize, y: usize| (x0..x1).contains(&x) && (y0..y1).contains(&y);
        let of = |f: &dyn Fn(usize, usize) -> bool| found(f).mask;
        let (body, head, hand) = (square(100, 100, 140, 180), square(110, 80, 130, 98), square(60, 140, 80, 150));
        let known = of(&body);
        // The whole of someone: the head, which a slit keeps from the body, and a hand further away.
        let whole = of(&|x, y| body(x, y) || head(x, y) || hand(x, y));
        let with_head = combined(&known, &whole, Some([120.0 / 256.0, 90.0 / 256.0]), false).unwrap();
        assert_eq!(places(&with_head), places(&of(&|x, y| body(x, y) || square(110, 80, 130, 100)(x, y))), "one piece, no slit");
        // Without a click, all that is missing.
        let all = combined(&known, &whole, None, false).unwrap();
        assert!(all[145 * MASK + 70] > 0.0 && all[90 * MASK + 120] > 0.0);
        // Taken away, a rim of one cell goes with it; the rest stays as it was.
        let without = combined(&with_head, &of(&square(111, 81, 129, 100)), Some([0.47, 0.35]), true).unwrap();
        assert_eq!(places(&without), places(&known));
        // Nothing there, or too far from the click: nothing changes.
        assert!(combined(&known, &whole, Some([0.9, 0.9]), false).is_none());
        assert!(combined(&known, &of(&head), Some([120.0 / 256.0, 90.0 / 256.0]), true).is_none());
        assert!(combined(&known, &known, None, false).is_none());
        // Clicked out of the picture, by a hair.
        assert!(combined(&known, &whole, Some([-0.001, 1.001]), false).is_none());
    }

    #[test]
    fn a_frame_fits_what_it_was_drawn_around() {
        let f = found(|x, y| (64..128).contains(&x) && (128..192).contains(&y));
        assert!((f.fits([[0.25, 0.5], [0.5, 0.75]]) - 1.0).abs() < 1e-3);
        // Drawn from another corner, twice as wide, elsewhere.
        assert!((f.fits([[0.5, 0.75], [0.25, 0.5]]) - 1.0).abs() < 1e-3);
        assert!((f.fits([[0.25, 0.5], [0.75, 0.75]]) - 0.5).abs() < 1e-2);
        let half = found(|x, y| (64..96).contains(&x) && (128..192).contains(&y));
        assert_eq!((share(&f.mask, &half.mask), share(&f.mask, &f.mask), share(&found(|_, _| false).mask, &half.mask)), (0.5, 1.0, 0.0));
        assert_eq!((f.fits([[0.6, 0.0], [0.9, 0.3]]), found(|_, _| false).fits([[0.0, 0.0], [1.0, 1.0]])), (0.0, 0.0));
    }
}
