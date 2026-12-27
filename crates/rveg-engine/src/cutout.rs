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

/// What was shown of an object in a picture: clicks, or a frame drawn around it (two corners).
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
}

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
        Cutout { id, name: String::new(), first: shown.picture, shown: vec![shown], step: step.max(1), outlines: Arc::new(vec![outline]), stopped: false }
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

    /// Whether the object is seen at picture `i`.
    pub fn is_seen(&self, i: i64) -> bool {
        let k = (i - self.first).div_euclid(self.step.max(1)).max(0) as usize;
        self.outlines.get(k).or(self.outlines.last()).is_some_and(|o| !o.is_nothing())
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

/// Takes an object away, and the windows that are around it, on every timeline.
pub fn remove(p: &mut Project, object: Object) {
    p.timelines_mut(|_| true, |p| windows(p).for_each(|all| all.retain(|w| w.object != Some(object))));
    if let Some(m) = p.media.iter_mut().find(|m| m.id == object.media) {
        m.cutouts.retain(|c| c.id != object.cutout);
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
