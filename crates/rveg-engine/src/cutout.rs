//! Objects cut out of the pictures of a media: a person, a car, a weapon… shown by hand in one
//! picture, then followed from there.
//!
//! As a cross does ([`crate::cross`]), a cutout belongs to the **media**, and its outlines to the
//! pictures of the file, by their numbers: cutting a clip, changing its speed or copying it breaks
//! nothing, and several masks can be made of the same one. A window ([`rveg_core::window`]) says which
//! one it is the outline of; [`crate::attached::Scene`] puts it where the object is.
//!
//! Finding the object is the work of an AI model, in the editor. What it found is all in the project:
//! rendering needs nothing else.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex, PoisonError};

use rveg_core::outline::{Figure, Outline};
use rveg_core::window::{Object, Window};
use rveg_core::{Id, PluginRef};
use rveg_video::color::Grade;
use serde::{Deserialize, Serialize};

use crate::model::{Project, VideoEvent};

/// Outlines kept in a second, at most: between two of them, the object goes from one to the other.
pub const PACE: f64 = 30.0;

/// A place clicked on in a picture, in its heights from its center: of the object, or of what is not.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Click {
    pub at: [f32; 2],
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub out: bool,
}

/// Something added to an object in a picture, or taken from it: what is at a place clicked on, or in a
/// frame drawn from there to another corner.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Change {
    pub at: [f32; 2],
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub to: Option<[f32; 2]>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub out: bool,
    /// Which of the things that may be meant there.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub choice: usize,
}

/// What was shown of an object in a picture: clicks, or a frame drawn around it (two corners); then what
/// was changed of it there.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Shown {
    pub picture: i64,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub clicks: Vec<Click>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub frame: Option<[[f32; 2]; 2]>,
    /// Which of the things a single click may mean: the whole of something, a part of it, a detail.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub choice: usize,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub changes: Vec<Change>,
    /// The first and last pictures these changes were carried to, until they are everywhere (`None`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub carried: Option<[i64; 2]>,
}

fn is_zero(v: &usize) -> bool {
    *v == 0
}

fn one() -> i64 {
    1
}

fn is_one(v: &i64) -> bool {
    *v == 1
}

/// An object of a media, cut out.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Cutout {
    pub id: Id,
    /// Given by hand; empty: it goes by its number.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub name: String,
    /// The pictures where it was shown, the one changed last at the end.
    pub shown: Vec<Shown>,
    /// The picture of the media its first outline is that of.
    pub first: i64,
    /// Pictures from an outline to the next one.
    #[serde(default = "one", skip_serializing_if = "is_one")]
    pub step: i64,
    #[serde(with = "outlines_text")]
    pub outlines: Arc<Vec<Outline>>,
    /// Stopped by hand: it is followed no further until it is asked for.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub stopped: bool,
    /// It is what is seen of this surface, and no object by itself.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub surface: Option<Seen>,
}

/// The surface a cutout is what is seen of: the rest of it is behind someone, a hand, a post.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Seen {
    /// The cross in the middle of it.
    pub cross: Id,
    /// Where its corners were in the picture it was put on first: moved since, it is looked for again.
    pub on: crate::surface::Corners,
}

/// The same for what is seen of a surface: what passes in front of it goes fast.
pub const PACE_OF_SURFACES: f64 = 60.0;

/// Pictures from an outline to the next in a media of `fps` pictures per second.
pub fn step(fps: f64) -> i64 {
    (fps / PACE).round().max(1.0) as i64
}

/// The last figures drawn, for the clips, the layers and the threads that want the same one.
static DRAWN: Mutex<VecDeque<(Outline, u32, Arc<Figure>)>> = Mutex::new(VecDeque::new());
/// A quarter of a megabyte each.
const DRAWN_MOST: usize = 48;

fn figure(outline: &Outline, aspect: f32) -> Arc<Figure> {
    let key = aspect.to_bits();
    let known = |all: &VecDeque<(Outline, u32, Arc<Figure>)>| all.iter().find(|(o, a, _)| *a == key && o == outline).map(|k| k.2.clone());
    let lock = || DRAWN.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(f) = known(&lock()) {
        return f;
    }
    let f = Arc::new(Figure::of(outline, aspect));
    let mut all = lock();
    if known(&all).is_none() {
        all.push_front((outline.clone(), key, f.clone()));
        all.truncate(DRAWN_MOST);
    }
    f
}

impl Cutout {
    /// An object whose outline in a picture is `outline`.
    pub fn new(id: Id, shown: Shown, step: i64, outline: Outline) -> Cutout {
        Cutout { id, name: String::new(), first: shown.picture, shown: vec![shown], step: step.max(1), outlines: Arc::new(vec![outline]), stopped: false, surface: None }
    }

    /// The picture of the last outline.
    pub fn last(&self) -> i64 {
        self.first + self.step.max(1) * (self.outlines.len() as i64 - 1).max(0)
    }

    /// Whether the object is followed over these pictures.
    pub fn covers(&self, first: i64, last: i64) -> bool {
        // Up to the outline after the last one.
        self.first <= first && last < self.last() + self.step.max(1)
    }

    /// Adds what comes after the last outline (`ahead`), or before the first one, the nearest first.
    pub fn extend(&mut self, ahead: bool, more: impl IntoIterator<Item = Outline>) {
        let all = Arc::make_mut(&mut self.outlines);
        if ahead {
            all.extend(more);
        } else {
            let mut more: Vec<Outline> = more.into_iter().collect();
            more.reverse();
            self.first -= self.step.max(1) * more.len() as i64;
            all.splice(0..0, more);
        }
    }

    /// The picture that has an outline of its own the nearest to picture `i`.
    pub fn nearest(&self, i: i64) -> i64 {
        let step = self.step.max(1);
        let k = (i - self.first + step / 2).div_euclid(step);
        self.first + step * k.clamp(0, (self.outlines.len() as i64 - 1).max(0))
    }

    fn number(&self, picture: i64) -> Option<usize> {
        let (k, step) = (picture - self.first, self.step.max(1));
        if k % step == 0 { usize::try_from(k / step).ok().filter(|k| *k < self.outlines.len()) } else { None }
    }

    /// The outline found in picture `picture`.
    pub fn outline(&self, picture: i64) -> Option<&Outline> {
        self.outlines.get(self.number(picture)?)
    }

    /// The outline of picture `picture` is this one: in place of the one that is known, or next to them.
    pub fn put(&mut self, picture: i64, outline: Outline) {
        let step = self.step.max(1);
        if let Some(k) = self.number(picture) {
            Arc::make_mut(&mut self.outlines)[k] = outline;
        } else if picture == self.last() + step {
            self.extend(true, [outline]);
        } else if picture == self.first - step {
            self.extend(false, [outline]);
        }
    }

    /// The object was changed in picture `picture`, where it is `outline` now: that is to be carried to
    /// the others.
    pub fn change(&mut self, picture: i64, change: Change, outline: Outline) {
        self.put(picture, outline);
        let known = self.shown.iter().position(|s| s.picture == picture);
        let mut shown = known.map_or_else(|| Shown { picture, ..Shown::default() }, |k| self.shown.remove(k));
        shown.changes.push(change);
        shown.carried = Some([picture; 2]);
        self.shown.push(shown);
    }

    /// The last change that is not carried everywhere yet.
    pub fn pending(&self) -> Option<&Shown> {
        self.shown.iter().rev().find(|s| s.carried.is_some())
    }

    /// What was changed in picture `picture` is carried to those from `first` to `last`; all along
    /// (`None`), it is no longer pending.
    pub fn carry(&mut self, picture: i64, to: Option<[i64; 2]>) {
        if let Some(s) = self.shown.iter_mut().find(|s| s.picture == picture) {
            s.carried = to;
        }
    }

    /// The object at picture `pos` of its media (between two of them, on its way from one to the
    /// other), as wide as `aspect` for a height of 1. Beyond what was followed, as it was last.
    pub fn at(&self, pos: f64, aspect: f32) -> Option<Arc<Figure>> {
        let last = self.outlines.len().checked_sub(1)?;
        let k = ((pos - self.first as f64) / self.step.max(1) as f64).clamp(0.0, last as f64);
        let (whole, part) = (k.floor() as usize, k.fract() as f32);
        let one = figure(&self.outlines[whole], aspect);
        if part < 1e-3 || whole == last {
            return Some(one);
        }
        Some(Arc::new(Figure::between(&one, &figure(&self.outlines[whole + 1], aspect), part)))
    }

    /// Whether it is what was seen of the surface of `cross`, found without any click.
    pub fn was_seen_by_itself(&self, cross: Id) -> bool {
        self.surface.is_some_and(|s| s.cross == cross) && self.shown.iter().all(|s| s.changes.is_empty())
    }

    /// Whether the object is seen at picture `i`.
    pub fn is_seen(&self, i: i64) -> bool {
        let k = (i - self.first).div_euclid(self.step.max(1)).max(0) as usize;
        self.outlines.get(k).or(self.outlines.last()).is_some_and(|o| !o.is_nothing())
    }
}

/// What is seen of the surface of cross `cross`, in `cutouts`.
pub fn seen_of(cutouts: &[Cutout], cross: Id) -> Option<&Cutout> {
    cutouts.iter().find(|c| c.surface.is_some_and(|s| s.cross == cross))
}

/// What was seen of surfaces that are no more goes.
pub(crate) fn sweep(p: &mut Project) {
    for m in p.media.iter_mut().filter(|m| m.cutouts.iter().any(|c| c.surface.is_some())) {
        let crosses = &m.crosses;
        m.cutouts.retain(|c| c.surface.is_none_or(|s| crosses.iter().any(|x| x.id == s.cross && x.surface.is_some())));
    }
}

/// The windows of everything `p` shows: of its clips, its tracks, its output.
fn windows(p: &mut Project) -> impl Iterator<Item = &mut Vec<Window>> {
    fn of<'a>(fx: &'a mut [PluginRef], grade: &'a mut Option<Grade>) -> impl Iterator<Item = &'a mut Vec<Window>> {
        fx.iter_mut().map(|r| &mut r.mask).chain(grade.iter_mut().flat_map(|g| &mut g.layers).map(|l| &mut l.windows))
    }
    let tracks = p.video_tracks.iter_mut().flat_map(|t| of(&mut t.fx, &mut t.grade).chain(t.events.iter_mut().flat_map(|e| of(&mut e.fx, &mut e.grade))));
    tracks.chain(of(&mut p.video_output_fx, &mut p.video_output_grade))
}

/// Takes an object away, and the windows that are around it, on every timeline. While a cross goes with it, it
/// stays known.
pub fn remove(p: &mut Project, object: Object) {
    p.timelines_mut(|_| true, |p| windows(p).for_each(|all| all.retain(|w| w.object != Some(object))));
    if let Some(m) = p.media.iter_mut().find(|m| m.id == object.media) {
        let followed = m.crosses.iter().any(|c| c.cutout == Some(object.cutout));
        m.cutouts.retain(|c| followed || c.id != object.cutout);
    }
}

/// Takes an object away when nothing goes with it: neither a window, on any timeline, nor a cross.
pub(crate) fn tidy(p: &mut Project, object: Object) {
    let mut used = false;
    p.timelines_mut(|_| true, |p| used = used || windows(p).flatten().any(|w| w.object == Some(object)));
    if !used {
        remove(p, object);
    }
}

/// The windows of clip `e` that are around an object of `media` go: it does not show it any more.
pub(crate) fn let_go(e: &mut VideoEvent, media: Id) -> usize {
    let mut gone = 0;
    let masks = e.fx.iter_mut().map(|r| &mut r.mask).chain(e.grade.iter_mut().flat_map(|g| &mut g.layers).map(|l| &mut l.windows));
    for all in masks {
        let was = all.len();
        all.retain(|w| w.object.is_none_or(|o| o.media != media));
        gone += was - all.len();
    }
    gone
}

/// The outlines in a file: the length of each one, then it, in letters.
mod outlines_text {
    use super::*;
    use rveg_core::pictures::{from_base64, to_base64};
    use serde::{Deserializer, Serializer, de::Error};

    pub fn serialize<S: Serializer>(all: &Arc<Vec<Outline>>, s: S) -> Result<S::Ok, S::Error> {
        let mut out = Vec::with_capacity(all.iter().map(|o| o.bytes().len() + 2).sum());
        for o in all.iter() {
            let mut n = o.bytes().len();
            while n > 127 {
                out.push(n as u8 | 128);
                n >>= 7;
            }
            out.push(n as u8);
            out.extend(o.bytes());
        }
        s.serialize_str(&to_base64(&out))
    }

    pub fn deserialize<'d, D: Deserializer<'d>>(d: D) -> Result<Arc<Vec<Outline>>, D::Error> {
        let bytes = from_base64(&String::deserialize(d)?).ok_or_else(|| D::Error::custom("a damaged cut-out"))?;
        let (mut rest, mut all) = (&bytes[..], Vec::new());
        while !rest.is_empty() {
            let (mut n, mut shift) = (0usize, 0);
            while let Some((b, after)) = rest.split_first() {
                rest = after;
                n |= usize::from(b & 127) << shift;
                shift += 7;
                if b & 128 == 0 || shift > 28 {
                    break;
                }
            }
            // Cut short, what is left of it.
            let (one, after) = rest.split_at(n.min(rest.len()));
            all.push(Outline::from_bytes(one));
            rest = after;
        }
        Ok(Arc::new(all))
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use rveg_core::outline::SIDE;

    /// A disc in a picture `aspect` times wider than high, in its heights from its center.
    pub fn disc(at: [f32; 2], radius: f32, aspect: f32) -> Outline {
        let place = |k: usize| (k as f32 + 0.5) / SIDE as f32 - 0.5;
        Outline::of(&(0..SIDE * SIDE).map(|i| radius - (place(i % SIDE) * aspect - at[0]).hypot(place(i / SIDE) - at[1])).collect::<Vec<_>>())
    }

    /// Goes to the right from picture 100, its outline known every other picture; gone in the last one.
    fn moving() -> Cutout {
        let x = |k: i32| -0.3 + 0.04 * k as f32;
        let mut c = Cutout::new(Id(7), Shown { picture: 100, clicks: vec![Click { at: [x(2), 0.0], out: false }], ..Shown::default() }, step(60.0), disc([x(2), 0.0], 0.15, 1.5));
        c.extend(true, [disc([x(3), 0.0], 0.15, 1.5), Outline::nothing()]);
        c.extend(false, [disc([x(1), 0.0], 0.15, 1.5), disc([x(0), 0.0], 0.15, 1.5)]);
        c
    }

    #[test]
    fn an_object_is_known_from_picture_to_picture() {
        let c = moving();
        assert_eq!((c.first, c.last(), c.step, c.outlines.len()), (96, 104, 2, 5));
        assert!(c.covers(96, 105) && !c.covers(95, 100) && !c.covers(96, 106));
        assert_eq!([95, 96, 103, 104, 105, 200].map(|i| c.is_seen(i)), [true, true, true, false, false, false]);
        // The middle of the disc, by its two sides.
        let middle = |pos: f64| {
            let f = c.at(pos, 1.5).unwrap();
            let edge = |way: f32| (0..400).map(|k| way * k as f32 * 0.005).find(|u| f.distance(*u, 0.0) < 0.0).map(|_| ());
            assert!(edge(1.0).is_some() || edge(-1.0).is_some());
            let inside: Vec<f32> = (-750..750).map(|k| k as f32 * 0.001).filter(|u| f.distance(*u, 0.0) < 0.0).collect();
            (inside[0] + inside[inside.len() - 1]) * 0.5
        };
        for (pos, want) in [(96.0, -0.3), (90.0, -0.3), (97.0, -0.28), (98.5, -0.25), (100.0, -0.22)] {
            assert!((middle(pos) - want).abs() < 0.002, "{pos}: {}", middle(pos));
        }
        assert!(c.at(104.0, 1.5).unwrap().distance(0.0, 0.0) > 0.5, "gone");
        assert_eq!([24.0, 30.0, 59.94, 120.0, 240.0].map(step), [1, 1, 2, 4, 8]);
    }

    #[test]
    fn a_change_is_put_in_its_picture_and_waits_to_be_carried() {
        let mut c = moving();
        assert_eq!([90, 96, 97, 98, 99, 104, 300].map(|i| c.nearest(i)), [96, 96, 98, 98, 100, 104, 104]);
        assert!(c.outline(98).is_some() && c.outline(99).is_none() && c.outline(106).is_none() && c.outline(94).is_none());
        assert!(c.pending().is_none());
        let (one, other) = (disc([0.0, 0.0], 0.3, 1.5), disc([0.1, 0.0], 0.3, 1.5));
        let add = Change { at: [0.0, 0.1], to: None, out: false, choice: 0 };
        c.change(102, add, one.clone());
        c.change(100, Change { out: true, to: Some([0.2, 0.2]), ..add }, other.clone());
        assert_eq!((c.outline(102), c.outline(100), c.outlines.len()), (Some(&one), Some(&other), 5));
        // The picture where it was first shown keeps what was shown there; the last one changed goes first.
        assert_eq!(c.shown.iter().map(|s| (s.picture, s.clicks.len(), s.changes.len())).collect::<Vec<_>>(), [(102, 0, 1), (100, 1, 1)]);
        assert_eq!(c.pending().map(|s| (s.picture, s.carried)), Some((100, Some([100, 100]))));
        c.carry(100, Some([96, 104]));
        c.carry(100, None);
        assert_eq!(c.pending().map(|s| s.picture), Some(102));
        // Another one in the same picture: all of it is carried again.
        c.carry(102, Some([98, 104]));
        c.change(102, add, other.clone());
        assert_eq!(c.pending().map(|s| (s.changes.len(), s.carried)), Some((2, Some([102, 102]))));
        assert_eq!(serde_json::from_str::<Cutout>(&serde_json::to_string(&c).unwrap()).unwrap(), c);
        // Next to what is known, it grows; farther, there would be a hole.
        c.put(106, one.clone());
        c.put(94, one.clone());
        c.put(110, one.clone());
        c.put(97, one);
        assert_eq!((c.first, c.last(), c.outlines.len()), (94, 106, 7));
    }

    #[test]
    fn an_older_version_is_told_that_it_cannot_read_it() {
        let mut p = Project::default();
        let media = p.add_media("a.mp4", crate::model::MediaSource::File { path: "a.mp4".into() });
        let version = |p: &Project| serde_json::from_str::<serde_json::Value>(&crate::document::to_json(p)).unwrap()["version"].clone();
        assert_eq!(version(&p), 1);
        p.media.iter_mut().find(|m| m.id == media).unwrap().cutouts.push(moving());
        assert_eq!(version(&p), 4);
        assert_eq!(crate::document::from_json(&crate::document::to_json(&p)).unwrap().media, p.media);
    }

    #[test]
    fn it_is_written_short_and_read_back() {
        let c = moving();
        let text = serde_json::to_string(&c).unwrap();
        assert_eq!(serde_json::from_str::<Cutout>(&text).unwrap(), c);
        assert!(text.len() < 5 * 700, "{} letters", text.len());
        // Damaged, it is another shape, or nothing: never a crash.
        let v: serde_json::Value = serde_json::from_str(&text).unwrap();
        let letters = v["outlines"].as_str().unwrap().to_owned();
        for cut in [0, 1, 40, letters.len() / 2, letters.len() - 3] {
            let mut v = v.clone();
            v["outlines"] = letters[..cut].into();
            if let Ok(c) = serde_json::from_value::<Cutout>(v) {
                assert_eq!(c.at(100.0, 1.5).is_none(), c.outlines.is_empty());
                assert!(c.covers(0, 0) || !c.is_seen(-5) || !c.outlines.is_empty());
            }
        }
        assert!(serde_json::from_str::<Cutout>(&text.replace("\"outlines\":\"", "\"outlines\":\"?")).is_err());
    }
}
