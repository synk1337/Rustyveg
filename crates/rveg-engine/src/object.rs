//! Whole objects followed: a cross ([`crate::cross`]) whose path comes from an object cut out of the
//! pictures ([`crate::cutout`]) rather than from a detail.
//!
//! Its outlines say where it is, even after something hid it or after it left the picture, and the details
//! inside them how it moves between two of them ([`rveg_video::objects`]). Details are measured once
//! ([`Measured`]): when the object is followed further, or changed somewhere, only what is new is looked at.

use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};

use rveg_core::outline::{Figure, Outline};
use rveg_video::VideoSource;
use rveg_video::objects::{Sight, Way, shift, way};
use rveg_video::tracking::{Motion, Pyramid, Shift};

use crate::cross::{Cross, gray};
use crate::cutout::Cutout;

/// Threads that measure details: each reads its own part of the media.
const MEASURERS: usize = 4;
/// Pictures that are worth a thread of their own.
const WORTH: usize = 20;
/// How far from the middle of its object a cross can be, and how large the object can be (heights of the picture).
pub(crate) const FARTHEST: f32 = 4.0;
/// Less of it than this is seen where it goes behind something, or comes back: it is out of sight.
const GLIMPSE: f32 = 0.12;

/// What was measured of an object: what each outline says of it, and how it moves from one to the next,
/// by the details of the pictures that were looked at.
#[derive(Clone, Default)]
pub struct Measured {
    shifts: HashMap<i64, (Outline, Outline, Option<Shift>)>,
    sights: HashMap<i64, (Outline, Option<Sight>)>,
}

fn sight(outline: &Outline, aspect: f32) -> Option<Sight> {
    if outline.is_nothing() { None } else { Sight::of(&Figure::of(outline, aspect)) }
}

/// Does something for each part of `all`, each on a thread of its own: all that was made, in order.
fn shared<T: Sync, R: Send>(all: &[T], make: impl Fn(&[T]) -> Vec<R> + Sync) -> Vec<R> {
    if all.is_empty() {
        return Vec::new();
    }
    let part = all.len().div_ceil((all.len() / WORTH).clamp(1, MEASURERS));
    std::thread::scope(|s| {
        let parts: Vec<_> = all.chunks(part).map(|some| s.spawn(|| make(some))).collect();
        parts.into_iter().flat_map(|p| p.join().unwrap_or_default()).collect()
    })
}

impl Measured {
    fn knows(&self, c: &Cutout, i: i64) -> bool {
        self.shifts.get(&i).is_some_and(|(a, b, _)| Some(a) == c.outline(i) && Some(b) == c.outline(i + c.step.max(1)))
    }

    /// The pictures from which it is not known how `c` goes to the next outline.
    fn missing(&self, c: &Cutout) -> Vec<i64> {
        let step = c.step.max(1);
        let seen = |i: i64| c.outline(i).is_some_and(|o| !o.is_nothing());
        (0..c.outlines.len() as i64 - 1).map(|k| c.first + k * step).filter(|i| seen(*i) && seen(*i + step) && !self.knows(c, *i)).collect()
    }

    /// How many pictures there are to look at.
    pub fn left(&self, c: &Cutout) -> usize {
        self.missing(c).len()
    }

    /// Looks at what is missing in the pictures of `src`, and forgets what is of no use any more. `tell`: how
    /// many were looked at; it stops when that says no.
    pub fn complete(&mut self, src: &dyn VideoSource, c: &Cutout, tell: &(dyn Fn(usize) -> bool + Sync)) {
        let (missing, step, (w, h)) = (self.missing(c), c.step.max(1), src.size());
        self.shifts.retain(|i, known| c.outline(*i) == Some(&known.0) && c.outline(*i + step) == Some(&known.1));
        self.sights.retain(|i, known| c.outline(*i) == Some(&known.0));
        let new: Vec<(i64, &Outline)> = c.outlines.iter().enumerate().map(|(k, o)| (c.first + k as i64 * step, o)).filter(|(i, _)| !self.sights.contains_key(i)).collect();
        let aspect = w.max(1) as f32 / h.max(1) as f32;
        self.sights.extend(shared(&new, |some| some.iter().map(|(i, o)| (*i, ((*o).clone(), sight(o, aspect)))).collect()));
        let done = AtomicUsize::new(0);
        let found = shared(&missing, |some| measure(src, c, some, &|| tell(done.fetch_add(1, Ordering::Relaxed) + 1)));
        self.shifts.extend(found.into_iter().filter_map(|(i, shift)| Some((i, (c.outline(i)?.clone(), c.outline(i + step)?.clone(), shift)))));
    }
}

/// How the object moves from each of these pictures to the one of the next outline.
fn measure(src: &dyn VideoSource, c: &Cutout, pictures: &[i64], go_on: &dyn Fn() -> bool) -> Vec<(i64, Option<Shift>)> {
    let (w, h) = src.size();
    let aspect = w.max(1) as f32 / h.max(1) as f32;
    let look = |i: i64| {
        let figure = Figure::of(c.outline(i)?, aspect);
        let sight = Sight::of(&figure)?;
        Some((Pyramid::new(gray(src, i)), figure, sight))
    };
    let mut out: Vec<(i64, Option<Shift>)> = Vec::with_capacity(pictures.len());
    let mut last = None;
    for &i in pictures {
        let next = i + c.step.max(1);
        let here = match last.take() {
            Some((at, seen)) if at == i => seen,
            _ => look(i),
        };
        let there = look(next);
        // As it went just before, if that is known.
        let was = out.last().filter(|(j, _)| *j + c.step.max(1) == i).and_then(|(_, s)| s.as_ref()).map(|s| s.motion);
        let found = here.as_ref().zip(there.as_ref()).and_then(|((pa, fa, sa), (pb, fb, sb))| shift((pa, fa, sa), (pb, fb, sb), was));
        out.push((i, found));
        last = Some((next, there));
        if !go_on() {
            break;
        }
    }
    out
}

/// The way of a whole object, by the numbers of the pictures of its media.
#[derive(Clone, Debug, PartialEq)]
pub struct Path {
    first: i64,
    /// Its middle, its size (the side of a square as large) and how far it is turned.
    places: Vec<Motion>,
    hidden: Vec<(i64, i64)>,
}

/// The way of object `c`, in pictures `aspect` times wider than high, `fps` per second.
pub fn path(c: &Cutout, measured: &Measured, aspect: f32, fps: f64) -> Path {
    let step = c.step.max(1);
    let known = |(k, o): (usize, &Outline)| measured.sights.get(&(c.first + k as i64 * step)).filter(|s| s.0 == *o).map_or_else(|| sight(o, aspect), |s| s.1);
    let sights: Vec<Option<Sight>> = c.outlines.iter().enumerate().map(known).collect();
    let shifts: Vec<Option<Shift>> = (0..sights.len().saturating_sub(1) as i64).map(|k| c.first + k * step).map(|i| measured.shifts.get(&i).filter(|_| measured.knows(c, i)).and_then(|m| m.2)).collect();
    let shown = c.shown.first().map_or(0, |s| (c.nearest(s.picture) - c.first) / step) as usize;
    let Way { path, seen } = way(&sights, &shifts, shown, fps / step as f64);
    // Out of sight, and a little sooner and later: where hardly anything of it is left.
    let mut gone: Vec<bool> = sights.iter().map(Option::is_none).collect();
    for k in (1..gone.len()).chain((0..gone.len().saturating_sub(1)).rev()) {
        let beside = [k.checked_sub(1), Some(k + 1)].into_iter().flatten().any(|j| gone.get(j) == Some(&true));
        gone[k] |= beside && seen[k] < GLIMPSE;
    }
    let mut hidden: Vec<(i64, i64)> = Vec::new();
    for k in (0..gone.len()).filter(|k| gone[*k]) {
        let (a, b) = (c.first + k as i64 * step, c.first + k as i64 * step + step - 1);
        match hidden.last_mut() {
            Some(last) if last.1 + 1 == a => last.1 = b,
            _ => hidden.push((a, b)),
        }
    }
    if let Some(last) = hidden.last_mut() {
        last.1 = last.1.min(c.last());
    }
    Path { first: c.first, places: between(&path, step as usize), hidden }
}

/// `places`, one every `step` pictures, in all of them: a smooth curve through them.
fn between(places: &[Motion], step: usize) -> Vec<Motion> {
    if step <= 1 || places.is_empty() {
        return places.to_vec();
    }
    let at = |k: usize| -> [f32; 4] { places[k.min(places.len() - 1)].into() };
    (0..=(places.len() - 1) * step).map(|i| {
        let (k, t) = (i / step, (i % step) as f32 / step as f32);
        let [a, b, c, d] = [at(k.saturating_sub(1)), at(k), at(k + 1), at(k + 2)];
        Motion::from(std::array::from_fn(|j| b[j] + 0.5 * t * (c[j] - a[j] + t * (2.0 * a[j] - 5.0 * b[j] + 4.0 * c[j] - d[j] + t * (3.0 * (b[j] - c[j]) + d[j] - a[j])))))
    }).collect()
}

impl Cross {
    /// A cross in the middle of object `c`, to be given its way ([`goes_along`](Cross::goes_along)).
    pub fn on_object(id: rveg_core::Id, c: &Cutout, aspect: f32) -> Cross {
        let shown = c.shown.first().map_or(c.first, |s| c.nearest(s.picture));
        let sight = c.outline(shown).and_then(|o| Sight::of(&Figure::of(o, aspect)));
        let mut cross = Cross::new(id, sight.map_or([0.0; 2], |s| s.middle), shown);
        cross.cutout = Some(c.id);
        cross.goes_along(&path(c, &Measured::default(), aspect, 30.0));
        cross
    }

    /// Goes along with its object, where it was put on it ([`Look::about`](crate::cross::Look::about)).
    pub fn goes_along(&mut self, path: &Path) {
        // As large and as straight as where it was put.
        let put = self.fixes.first().map_or(0, |f| (f - path.first).clamp(0, path.places.len() as i64 - 1)) as usize;
        let Some(own) = path.places.get(put).copied() else { return };
        // As much as it takes: a disc as large.
        self.look.radius = (own.scale / std::f32::consts::PI.sqrt()).clamp(crate::cross::MIN_RADIUS, FARTHEST);
        let about = self.look.about;
        let places = path.places.iter().map(|m| {
            let m = Motion { scale: m.scale / own.scale.max(1e-6), angle: m.angle - own.angle, ..*m };
            let [x, y] = Motion { x: 0.0, y: 0.0, ..m }.apply(about);
            Motion { x: m.x - x, y: m.y - y, ..m }
        });
        self.follows(path.first, places, path.hidden.clone());
    }

    /// Put elsewhere on its object: at `to` in picture `i`, and as much in the others.
    pub fn put_on(&mut self, i: i64, to: [f32; 2]) {
        let at = self.at(i as f64);
        // Turned back, and at its first size.
        let (s, c) = at.angle.to_radians().sin_cos();
        let [dx, dy] = [(to[0] - at.x) / at.scale, (to[1] - at.y) / at.scale];
        let by = [c * dx + s * dy, c * dy - s * dx];
        self.look.about = [0, 1].map(|k| (self.look.about[k] - by[k]).clamp(-FARTHEST, FARTHEST));
        let places: Vec<Motion> = self.path.iter().map(|m| { let [x, y] = m.apply(by); Motion { x, y, ..*m } }).collect();
        self.follows(self.first, places, self.hidden.clone());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::attached::tests::{Ball, Case, TIMES, cut};
    use crate::attaching::{self, Thing};
    use crate::cutout::tests::disc;
    use crate::cutout::{self, Shown};
    use rveg_core::outline::Outline;
    use rveg_core::{Id, Time};

    /// How far the path is from the ball, at worst (pixels), in these pictures.
    fn worst(p: &Path, pictures: impl Iterator<Item = i64>) -> f32 {
        let off = |i: i64| { let (a, b) = (p.places[(i - p.first) as usize], Ball::motion(i as f64)); 270.0 * (a.x - b.x).hypot(a.y - b.y) };
        pictures.map(off).fold(0.0, f32::max)
    }

    #[test]
    fn a_ball_is_followed_from_its_outlines_to_the_render() {
        let mut c = Case::new();
        let src = c.rt.video(c.media);
        for step in [1, 3] {
            let object = cut(&mut c, step);
            let cutout = c.p.media[0].cutouts.iter().find(|c| c.id == object.cutout).unwrap().clone();
            let mut known = Measured::default();
            let n = known.left(&cutout);
            assert_eq!(n as i64, 100 / step);
            // Outlines alone say where it is to a pixel or so; with the details, to less than half of one.
            let plain = path(&cutout, &known, 480.0 / 270.0, 25.0);
            assert_eq!((plain.first, plain.hidden.len()), (0, 0));
            assert!(worst(&plain, 0..100) < 2.0, "{} px by its outlines", worst(&plain, 0..100));
            known.complete(src.as_ref(), &cutout, &|_| true);
            // A detail of it is somewhere in every picture, but for the last one, which is after the end.
            let found = known.shifts.values().filter(|k| k.2.is_some()).count();
            assert!(known.left(&cutout) == 0 && found + 3 > n, "{found} of {n}");
            let p = path(&cutout, &known, 480.0 / 270.0, 25.0);
            // Between two outlines, it goes by a curve: at 25 pictures per second, three are far apart.
            let (own, between) = (worst(&p, (0..99).step_by(step as usize)), worst(&p, 0..99));
            assert!(own < 0.5 && between < 0.6 * step as f32, "{own} and {between} px every {step} pictures");
            let steady = p.places.iter().map(|m| (m.scale / p.places[0].scale - 1.0).abs().max(m.angle.abs() / 50.0)).fold(0.0, f32::max);
            assert!(steady < 0.03, "{steady}");
            // What is known is not looked at again; only what changed is.
            let mut changed = cutout.clone();
            changed.put(3, disc([0.1, 0.1], 0.2, 1.5));
            changed.extend(true, [Outline::nothing()]);
            assert_eq!((known.left(&cutout), known.left(&changed)), (0, 2));
        }
        // What goes with it in the picture stays on it.
        let object = c.p.media[0].cutouts[0].clone();
        let mut known = Measured::default();
        known.complete(src.as_ref(), &object, &|_| true);
        let mut cross = Cross::on_object(c.cross, &object, 480.0 / 270.0);
        cross.goes_along(&path(&object, &known, 480.0 / 270.0, 25.0));
        c.p.media[0].crosses[0] = cross;
        c.follows(&TIMES, 0.6, "a whole object");
    }

    #[test]
    fn it_is_known_where_it_is_while_it_is_hidden() {
        // To the right, behind something from picture 40 to 54: it goes in and comes out little by little.
        let aspect = 1.5;
        let at = |i: i64| [-0.5 + 0.01 * i as f32, 0.05];
        let outline = |i: i64| {
            let d = disc(at(i), 0.1, aspect).values();
            let n = rveg_core::outline::SIDE;
            let x = |k: usize| ((k % n) as f32 + 0.5) / n as f32 * aspect - 0.5 * aspect;
            let seen: Vec<f32> = d.iter().enumerate().map(|(k, v)| v.min(if (-0.2..0.15).contains(&x(k)) { -1.0 } else { 1.0 })).collect();
            Outline::of(&seen)
        };
        let mut c = Cutout::new(Id(5), Shown { picture: 0, ..Shown::default() }, 1, outline(0));
        c.extend(true, (1..90).map(outline));
        let p = path(&c, &Measured::default(), aspect, 30.0);
        let [(a, b)] = p.hidden[..] else { panic!("{:?}", p.hidden) };
        assert!((36..=41).contains(&a) && (53..=59).contains(&b), "{a} to {b}");
        for i in 0..90 {
            let m = p.places[i as usize];
            let off = (m.x - at(i)[0]).hypot(m.y - at(i)[1]);
            assert!(off < 0.012 && (m.scale / p.places[0].scale - 1.0).abs() < 0.05, "{i}: {off} {m:?}");
        }
    }

    #[test]
    fn a_cross_is_put_elsewhere_on_its_object() {
        // It grows and turns: a rectangle, twice as long as wide.
        let pose = |i: i64| Motion { x: 0.002 * i as f32, y: -0.1, scale: 1.0 + 0.01 * i as f32, angle: 1.5 * i as f32 };
        let outline = |i: i64| {
            let (m, n) = (pose(i), rveg_core::outline::SIDE);
            let (s, c) = m.angle.to_radians().sin_cos();
            let inside = |k: usize| {
                let [x, y] = [((k % n) as f32 + 0.5) / n as f32 - 0.5 - m.x, ((k / n) as f32 + 0.5) / n as f32 - 0.5 - m.y];
                (0.2 * m.scale - (c * x + s * y).abs()).min(0.1 * m.scale - (c * y - s * x).abs())
            };
            Outline::of(&(0..n * n).map(inside).collect::<Vec<_>>())
        };
        let mut c = Cutout::new(Id(5), Shown { picture: 10, ..Shown::default() }, 1, outline(10));
        c.extend(false, (0..10).rev().map(outline));
        c.extend(true, (11..40).map(outline));
        let way = path(&c, &Measured::default(), 1.0, 30.0);
        let mut cross = Cross::on_object(Id(6), &c, 1.0);
        cross.goes_along(&way);
        assert_eq!((cross.cutout, cross.first, cross.last(), &cross.fixes[..]), (Some(Id(5)), 0, 39, &[10][..]));
        let first = pose(10);
        // Where a place of the object is in each picture, from where it is in picture 10.
        let goes = |cross: &Cross, from: [f32; 2], what: &str| {
            for i in 0..40 {
                let (now, m) = (pose(i), cross.at(i as f64));
                let m10 = Motion { x: 0.0, y: 0.0, scale: now.scale / first.scale, angle: now.angle - first.angle }.apply([from[0] - first.x, from[1] - first.y]);
                let off = (m.x - now.x - m10[0]).hypot(m.y - now.y - m10[1]);
                assert!(off < 0.01 && (m.scale - now.scale / first.scale).abs() < 0.03 && (m.angle - now.angle + first.angle).abs() < 2.0, "{what}, {i}: {off} {m:?}");
            }
        };
        goes(&cross, [first.x, first.y], "in its middle");
        // Dragged to a corner, in another picture.
        let corner = { let (now, [x, y]) = (pose(30), Motion { x: 0.0, y: 0.0, ..pose(30) }.apply([0.15, 0.08])); [now.x + x, now.y + y] };
        cross.put_on(30, corner);
        let m = cross.at(30.0);
        assert!((m.x - corner[0]).hypot(m.y - corner[1]) < 1e-4);
        let from = { let [x, y] = Motion { x: 0.0, y: 0.0, ..first }.apply([0.15, 0.08]); [first.x + x, first.y + y] };
        goes(&cross, from, "on a corner");
        // Its way found again: it stays where it was put.
        let was = cross.clone();
        cross.goes_along(&way);
        assert!((0..40).all(|i| { let (a, b) = (was.at(i as f64), cross.at(i as f64)); (a.x - b.x).hypot(a.y - b.y) < 1e-3 }));
        assert_eq!(serde_json::from_str::<Cross>(&serde_json::to_string(&cross).unwrap()).unwrap(), cross);
    }

    #[test]
    fn its_object_goes_with_it_when_nothing_shows_it() {
        let mut c = Case::new();
        let object = cut(&mut c, 1);
        let (media, other) = (c.media, c.p.new_id());
        let on_it = |id: Id, p: &rveg_core::Id, c: &Case| Cross { cutout: Some(*p), ..Cross::on_object(id, &c.p.media[0].cutouts[0], 1.5) };
        let (one, two) = (on_it(c.cross, &object.cutout, &c), on_it(other, &object.cutout, &c));
        c.p.media[0].crosses = vec![one, two];
        assert_eq!(serde_json::from_str::<serde_json::Value>(&crate::document::to_json(&c.p)).unwrap()["version"], 14);
        assert_eq!(crate::document::from_json(&crate::document::to_json(&c.p)).unwrap().media, c.p.media);
        let before = c.p.clone();
        attaching::remove(&mut c.p, &c.rt, media, c.cross, Time::ZERO);
        assert_eq!((c.p.media[0].crosses.len(), c.p.media[0].cutouts.len()), (1, 1), "another cross goes with it");
        attaching::remove(&mut c.p, &c.rt, media, other, Time::ZERO);
        assert_eq!((c.p.media[0].crosses.len(), c.p.media[0].cutouts.len()), (0, 0));
        // A window around it: it stays.
        c.p = before.clone();
        let ball = c.ball;
        c.event(ball).fx.push(rveg_core::PluginRef { mask: vec![rveg_core::window::Window::around(object)], ..rveg_core::PluginRef::new("rveg.mask", Default::default()) });
        [c.cross, other].into_iter().for_each(|x| attaching::remove(&mut c.p, &c.rt, media, x, Time::ZERO));
        assert_eq!((c.p.media[0].crosses.len(), c.p.media[0].cutouts.len()), (0, 1));
        // No longer cut out of any picture, it is still followed.
        c.p = before;
        c.event(ball).fx.push(rveg_core::PluginRef { mask: vec![rveg_core::window::Window::around(object)], ..rveg_core::PluginRef::new("rveg.mask", Default::default()) });
        cutout::remove(&mut c.p, object);
        assert!(c.event(ball).fx[0].mask.is_empty() && Thing::Clip(c.square).attach(&c.p).is_some());
        assert_eq!((c.p.media[0].cutouts.len(), c.p.repair()), (1, 0));
    }
}
