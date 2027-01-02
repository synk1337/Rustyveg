//! The place a camera filmed, once it is known where the camera was ([`crate::camera`]): which way is down, where the
//! ground is, how large everything is ([`set_upright`]), and what is at a place of the picture ([`under`]).
//!
//! A film does not say how large things are, nor which way is down. Both are told by what places have in common: the
//! ground is flat and under the camera, walls stand on it, and a camera is seldom held askew. The camera is then taken
//! to be as high above the ground as someone's eyes.

use rveg_core::space::{Eye, Lens, Turn, V3, add, beside, cross, dot, long, sub, times, unit};

use crate::camera::{Camera, Kind, Spot};

/// How high above the ground a camera is taken to be: about as high as the eyes of someone, in meters.
pub const HIGH: f64 = 1.6;
/// How far what is seen is taken to be when nothing tells.
pub const FAR: f64 = 5.0;
/// Which way is down, once the place is upright: y goes down.
pub const DOWN: V3 = [0.0, 1.0, 0.0];

/// A flat part of the place: what is on it is `off` along `out`.
#[derive(Clone, Copy, Debug)]
struct Plane {
    out: V3,
    off: f64,
    /// How many details are on it, more or less.
    count: f64,
}

impl Plane {
    fn through(a: V3, b: V3, c: V3) -> Option<Plane> {
        let (u, v) = (sub(b, a), sub(c, a));
        let n = cross(u, v);
        // Nearly in line, they tell of no surface.
        (long(n) > 0.2 * long(u) * long(v)).then(|| { let out = unit(n); Plane { out, off: dot(out, a), count: 0.0 } })
    }

    fn far(&self, p: V3) -> f64 {
        dot(self.out, p) - self.off
    }

    /// The one that does best for these places, each with its weight.
    fn of(all: &[(V3, f64)]) -> Option<Plane> {
        let total: f64 = all.iter().map(|a| a.1).sum();
        if all.len() < 3 || total <= 0.0 {
            return None;
        }
        let middle = all.iter().fold([0.0; 3], |s, (p, w)| add(s, times(*p, w / total)));
        let mut m = [[0.0; 3]; 3];
        for (p, w) in all {
            let d = sub(*p, middle);
            (0..3).for_each(|i| (0..3).for_each(|j| m[i][j] += w * d[i] * d[j]));
        }
        // The way they are the least spread: what the inverse makes the longest.
        let trace = m[0][0] + m[1][1] + m[2][2];
        (0..3).for_each(|i| m[i][i] += 1e-9 * trace + 1e-300);
        let c = [cross(m[1], m[2]), cross(m[2], m[0]), cross(m[0], m[1])];
        let mut out = *c.iter().max_by(|a, b| long(**a).total_cmp(&long(**b)))?;
        for _ in 0..30 {
            out = unit([dot([c[0][0], c[1][0], c[2][0]], out), dot([c[0][1], c[1][1], c[2][1]], out), dot([c[0][2], c[1][2], c[2][2]], out)]);
        }
        out.iter().all(|v| v.is_finite()).then(|| Plane { out, off: dot(out, middle), count: total })
    }

    /// Where the way `v` from `from` meets it.
    fn met(&self, from: V3, v: V3) -> Option<V3> {
        let (d, n) = (-self.far(from), dot(self.out, v));
        let t = d / n;
        (n.abs() > 1e-4 && t.is_finite() && t > 0.0).then(|| add(from, times(v, t)))
    }
}

struct Dice(u64);

impl Dice {
    fn below(&mut self, n: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 % n.max(1) as u64) as usize
    }
}

/// The large flat parts of a place, the ones with the most details first. `all`: where each detail is, and how far from
/// a surface it may be and still be on it.
fn planes(all: &[(V3, f64)]) -> Vec<Plane> {
    const TRIED: usize = 700;
    const MOST: usize = 10;
    if all.len() < 12 {
        return Vec::new();
    }
    let mut dice = Dice(0x9E37_79B9_7F4A_7C15 ^ all.len() as u64);
    // Of three details near one another: those of the same wall.
    let mut tried: Vec<Plane> = (0..TRIED).filter_map(|_| {
        let a = all[dice.below(all.len())].0;
        let mut near: Vec<(f64, usize)> = (0..40).map(|_| dice.below(all.len())).map(|i| (long(sub(all[i].0, a)), i)).filter(|n| n.0 > 0.0).collect();
        near.sort_by(|a, b| a.0.total_cmp(&b.0));
        near.truncate(6);
        let (b, c) = (near.get(dice.below(near.len()))?.1, near.get(dice.below(near.len()))?.1);
        Plane::through(a, all[b].0, all[c].0)
    }).collect();
    let mut left = all.to_vec();
    let mut out: Vec<Plane> = Vec::new();
    while out.len() < MOST && left.len() >= 12 {
        let count = |p: &Plane| left.iter().map(|(at, most)| (1.0 - (p.far(*at) / most).powi(2)).max(0.0)).sum::<f64>();
        tried.iter_mut().for_each(|p| p.count = count(p));
        let Some(mut best) = tried.iter().copied().max_by(|a, b| a.count.total_cmp(&b.count)) else { break };
        for _ in 0..4 {
            let on: Vec<(V3, f64)> = left.iter().map(|(at, most)| (*at, (1.0 - (best.far(*at) / most).powi(2)).max(0.0) / (most * most))).filter(|x| x.1 > 0.0).collect();
            let Some(next) = Plane::of(&on) else { break };
            let next = Plane { count: count(&next), ..next };
            if next.count <= best.count { break }
            best = next;
        }
        if best.count < (0.02 * all.len() as f64).max(8.0) {
            break;
        }
        left.retain(|(at, most)| best.far(*at).abs() > *most);
        out.push(best);
    }
    out
}

/// Which way is down, from how the camera was held and from what is flat around it.
fn down(eyes: &[Eye], planes: &[Plane]) -> V3 {
    let sum = |row: usize| unit(eyes.iter().fold([0.0; 3], |s, e| add(s, e.turn.0[row])));
    let held = sum(1);
    let side = unit({ let s = sum(0); sub(s, times(held, dot(s, held))) });
    let ahead = cross(side, held);
    let total: f64 = planes.iter().map(|p| p.count).sum::<f64>().max(1.0);
    let way = |a: f64, b: f64| Turn::around(add(times(side, a), times(ahead, b))).of(held);
    let worth = |d: V3, wide: f64| {
        let like = |sin: f64| (-(sin.clamp(-1.0, 1.0).asin() / wide).powi(2)).exp();
        let flat = planes.iter().map(|p| { let c = dot(p.out, d); p.count * (like(long(cross(p.out, d))) + 0.6 * like(c)) }).sum::<f64>() / total;
        let askew = eyes.iter().map(|e| (dot(e.turn.0[0], d) / 3f64.to_radians()).powi(2).min(6.0)).sum::<f64>() / eyes.len().max(1) as f64;
        flat - 0.12 * askew - 0.1 * (dot(held, d).clamp(-1.0, 1.0).acos() / 30f64.to_radians()).powi(2)
    };
    let (mut at, mut step) = ((0.0f64, 0.0f64), 2f64.to_radians());
    let score = |at: (f64, f64), wide: f64| worth(way(at.0, at.1), wide);
    let wide = 4f64.to_radians();
    let all = (-35..=35).flat_map(|a| (-8..=8).map(move |b| (f64::from(a) * step, f64::from(b) * step)));
    at = all.max_by(|a, b| score(*a, wide).total_cmp(&score(*b, wide))).unwrap_or(at);
    while step > 0.01f64.to_radians() {
        step *= 0.5;
        let wide = (3.0 * step).clamp(1.2f64.to_radians(), wide);
        let here = at;
        at = (0..25).map(|k| (here.0 + f64::from(k % 5 - 2) * step, here.1 + f64::from(k / 5 - 2) * step)).max_by(|a, b| score(*a, wide).total_cmp(&score(*b, wide))).unwrap_or(at);
    }
    way(at.0, at.1)
}

/// How far from a surface a detail `far` away may be and still be on it.
const LOOSE: f64 = 0.008;

/// Puts the place upright: y goes down, the ground is at 0 under the camera, which is as high as someone's eyes and first
/// looks along z. Whether the ground is known, rather than thought to be there.
pub fn set_upright(camera: &mut Camera) -> bool {
    let eyes: Vec<Eye> = camera.eyes.iter().flatten().map(|e| e.0).collect();
    let Some(first) = eyes.first().copied() else { return false };
    let some: Vec<Eye> = eyes.iter().step_by(eyes.len().div_ceil(200)).copied().collect();
    let from = |s: &Spot| camera.eyes.get(s.first + (s.end - s.first) / 2).copied().flatten().map_or(first.at, |e| e.0.at);
    let moves = camera.kind == Kind::Moves;
    let far: Vec<f64> = camera.spots.iter().map(|s| long(sub(s.at, from(s)))).collect();
    let usual = { let mut f = far.clone(); f.sort_by(f64::total_cmp); f.get(f.len() / 2).copied().unwrap_or(1.0) };
    // The sky, and what is as far, is on no wall.
    let placed: Vec<(V3, f64)> = if moves { camera.spots.iter().zip(&far).filter(|(_, f)| **f < 30.0 * usual).map(|(s, f)| (s.at, LOOSE * f)).collect() } else { Vec::new() };
    let planes = planes(&placed);
    let mut way = down(&some, &planes);
    // The lowest of the large level ones, under the camera.
    let under = |p: &Plane| { let s = dot(p.out, way).signum(); some.iter().map(|e| -s * p.far(e.at)).fold(f64::MAX, f64::min) };
    let level: Vec<&Plane> = planes.iter().filter(|p| long(cross(p.out, way)) < 6f64.to_radians().sin() && under(p) > 0.0).collect();
    let most = level.iter().map(|p| p.count).fold(0.0, f64::max);
    let ground = level.into_iter().filter(|p| p.count > 0.35 * most).max_by(|a, b| under(a).total_cmp(&under(b))).copied();
    if let Some(g) = &ground {
        // What is put on it lies flat on it.
        way = times(g.out, dot(g.out, way).signum());
    }
    let mut ahead = sub(first.turn.0[2], times(way, dot(first.turn.0[2], way)));
    if long(ahead) < 0.1 {
        ahead = sub(times(first.turn.0[1], -1.0), times(way, -dot(first.turn.0[1], way)));
    }
    let ahead = unit(ahead);
    let turn = Turn([cross(way, ahead), way, ahead]);
    let (size, low) = match &ground {
        Some(g) => {
            let mut high: Vec<f64> = some.iter().map(|e| g.far(e.at).abs()).collect();
            high.sort_by(f64::total_cmp);
            let k = HIGH / high[high.len() / 2].max(1e-12);
            (k, k * g.far(first.at).abs())
        }
        None if moves => (FAR / usual.max(1e-12), HIGH),
        None => (1.0, HIGH),
    };
    let put = |p: V3| add(times(turn.of(sub(p, first.at)), size), [0.0, -low, 0.0]);
    let back = turn.back();
    for e in camera.eyes.iter_mut().flatten() {
        e.0 = Eye { turn: back.then(&e.0.turn).even(), at: put(e.0.at) };
    }
    for s in &mut camera.spots {
        s.at = if moves { put(s.at) } else { add(put(first.at), times(turn.of(unit(s.at)), FAR)) };
    }
    ground.is_some()
}

/// What a place of the picture is on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum On {
    /// The ground, or what is level: a table, a step.
    Level,
    /// A wall, or what stands upright.
    Wall,
    /// What is at a slant.
    Slope,
    /// Nothing flat is known there.
    Air,
}

/// What is at a place of the picture.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Under {
    pub at: V3,
    /// Which way its surface looks, toward the camera: 1 long.
    pub out: V3,
    pub on: On,
}

impl Under {
    /// How something lies flat there, by rows: across, down, and into the surface. On what is level, its bottom is
    /// toward the camera; on a wall, toward the ground.
    pub fn flat(&self, eye: &Eye) -> Turn {
        let into = times(self.out, -1.0);
        let along = |v: V3| sub(v, times(into, dot(v, into)));
        let mut low = along(if self.on == On::Level { times([eye.turn.0[2][0], 0.0, eye.turn.0[2][2]], -1.0) } else { DOWN });
        if long(low) < 0.05 {
            low = along(eye.turn.0[1]);
        }
        if long(low) < 0.05 {
            low = beside(into)[0];
        }
        let low = unit(low);
        Turn([cross(low, into), low, into])
    }
}

/// The ground, and whether it was seen: see [`under`].
#[derive(Clone, Copy, Debug)]
pub struct Place<'a> {
    pub kind: Kind,
    /// The camera in each picture.
    pub eyes: &'a [Option<(Eye, Lens)>],
    pub spots: &'a [Spot],
    /// Whether the ground is known to be at 0.
    pub ground: bool,
    /// Pictures before and after during which what is seen is looked at.
    pub around: usize,
}

impl Place<'_> {
    /// Whether it is known how far `s` is: the camera saw it from places far enough from each other. The sky, and what
    /// is far away, goes with the camera.
    fn told(&self, s: &Spot) -> bool {
        /// How much the way to it changes (radians): what stands in a street changes by 0.02 and more, clouds by 0.001.
        const LEAST: f64 = 0.005;
        let way = |i: usize| self.eyes.get(i).copied().flatten().map(|(e, _)| unit(sub(s.at, e.at)));
        let last = s.end.saturating_sub(1).max(s.first);
        let [a, b, c] = [s.first, s.first.midpoint(last), last].map(way);
        [(a, b), (a, c), (b, c)].into_iter().any(|(a, b)| a.zip(b).is_some_and(|(a, b)| long(cross(a, b)) > LEAST))
    }
}

/// What is at the place `q` of picture `picture`, seen by `eye` through `lens`.
pub fn under(place: &Place, (eye, lens): &(Eye, Lens), picture: usize, q: [f64; 2]) -> Under {
    /// Near enough in the picture to be on the same surface (heights of it), and as many as are looked at.
    const NEAR: f64 = 0.3;
    const MOST: usize = 36;
    let way = eye.out(lens.way(q));
    let facing = |p: V3| {
        // Upright, toward the camera; looked at from straight above, as the camera sees it.
        let back = [-way[0], 0.0, -way[2]];
        Under { at: p, out: if long(back) > 0.25 { unit(back) } else { times(way, -1.0) }, on: On::Air }
    };
    let floor = Plane { out: times(DOWN, -1.0), off: 0.0, count: 0.0 };
    let on_floor = floor.met(eye.at, way).filter(|_| eye.at[1] < 0.0);
    let level = |p: V3| Under { at: p, out: times(DOWN, -1.0), on: On::Level };
    if place.kind != Kind::Moves {
        // How far things are is not known: the ground is where it must be, and the rest stands beyond.
        return on_floor.filter(|p| long(sub(*p, eye.at)) < 4.0 * FAR).map_or_else(|| facing(add(eye.at, times(way, FAR))), level);
    }
    // How far each detail around is in the picture, and from the camera, then whether that is known.
    let here = |wide: usize| -> Vec<(f64, f64, V3, bool)> {
        let mut all: Vec<(f64, f64, V3, bool)> = place.spots.iter().filter(|s| s.first <= picture + wide && picture < s.end + wide).filter_map(|s| {
            let p = eye.from_here(s.at);
            let at = lens.seen(p)?;
            let d = (at[0] - q[0]).hypot(at[1] - q[1]);
            (d < NEAR).then(|| (d, long(p), s.at, place.told(s)))
        }).collect();
        all.sort_by(|a, b| a.0.total_cmp(&b.0));
        all.truncate(MOST);
        all
    };
    let mut near = here(0);
    for wide in [place.around, 6 * place.around] {
        if near.len() < 14 { near = here(wide) }
    }
    let sky = { let first = &near[..near.len().min(7)]; 2 * first.iter().filter(|n| !n.3).count() > first.len() };
    near.retain(|n| n.3);
    if sky {
        // Before the sky, as far as what is seen beside it: it moves with it.
        let beside = || {
            let all = place.spots.iter().filter(|s| s.first <= picture && picture < s.end && place.told(s));
            let all = all.filter_map(|s| { let p = eye.from_here(s.at); let at = lens.seen(p)?; Some(((at[0] - q[0]).hypot(at[1] - q[1]), long(p))) });
            all.min_by(|a, b| a.0.total_cmp(&b.0)).map(|n| n.1)
        };
        return facing(add(eye.at, times(way, near.first().map(|n| n.1).or_else(beside).unwrap_or(FAR))));
    }
    let nearest = { let mut f: Vec<f64> = near.iter().take(7).map(|n| n.1).collect(); f.sort_by(f64::total_cmp); f.get(f.len() / 2).copied() };
    let weigh = |n: &(f64, f64, V3, bool), p: &Plane| (1.0 - (p.far(n.2) / (1.5 * LOOSE * n.1)).powi(2)).max(0.0) * (1.0 - 0.8 * n.0 / NEAR);
    let worth = |p: &Plane| near.iter().map(|n| weigh(n, p)).sum::<f64>();
    let all: f64 = near.iter().map(|n| 1.0 - 0.8 * n.0 / NEAR).sum();
    // Where it meets the way looked at, it must be about as far as what is around.
    let fits = |p: &Plane| p.met(eye.at, way).filter(|m| {
        let f = long(sub(*m, eye.at));
        near.iter().any(|n| f < 1.35 * n.1) && near.iter().any(|n| f > 0.7 * n.1)
    });
    let mut dice = Dice(0x2545_F491_4F6C_DD1D ^ near.len() as u64);
    let mut best: Option<(f64, Plane)> = None;
    let mut take = |p: Plane, more: f64| {
        let w = worth(&p) * more;
        if w > best.as_ref().map_or(0.0, |b| b.0) && fits(&p).is_some() { best = Some((w, p)) }
    };
    if near.len() >= 4 {
        // Level and upright ones are the likeliest.
        (0..120).for_each(|_| {
            let [a, b, c] = [0, 1, 2].map(|_| near[dice.below(near.len())].2);
            if let Some(p) = Plane::through(a, b, c) { take(p, 1.0) }
            take(Plane { out: DOWN, off: a[1], count: 0.0 }, 1.12);
            let along = [b[0] - a[0], 0.0, b[2] - a[2]];
            if long(along) > 1e-6 { let out = unit(cross(along, DOWN)); take(Plane { out, off: dot(out, a), count: 0.0 }, 1.12) }
        });
        if place.ground { take(floor, 1.3) }
    }
    let found = best.filter(|(w, p)| *w > 0.35 * all && near.iter().filter(|n| weigh(n, p) > 0.0).count() >= 4);
    let Some((_, mut plane)) = found else {
        // Beneath what is seen there is the ground, if nothing nearer hides it.
        let far = nearest.unwrap_or(FAR);
        if let Some(p) = on_floor.filter(|p| { let f = long(sub(*p, eye.at)); place.ground && (near.is_empty() && f < 40.0 * HIGH || (0.8 * far..1.25 * far).contains(&f)) }) {
            return level(p);
        }
        return facing(add(eye.at, times(way, far)));
    };
    for _ in 0..3 {
        let on: Vec<(V3, f64)> = near.iter().map(|n| (n.2, weigh(n, &plane) / (n.1 * n.1))).filter(|x| x.1 > 0.0).collect();
        let Some(next) = Plane::of(&on).filter(|p| fits(p).is_some() && worth(p) > 0.9 * worth(&plane)) else { break };
        plane = next;
    }
    // Nearly level, or nearly upright, it is: with few details, a slant is more often a mistake than true.
    let through = |out: V3| {
        let on: Vec<(f64, f64)> = near.iter().map(|n| (dot(out, n.2), weigh(n, &plane))).collect();
        let total: f64 = on.iter().map(|o| o.1).sum();
        Plane { out, off: on.iter().map(|o| o.0 * o.1).sum::<f64>() / total.max(1e-12), count: 0.0 }
    };
    let (rise, near_enough) = (dot(plane.out, DOWN), 12f64.to_radians());
    let straight = if rise.abs() > near_enough.cos() {
        Some((through(DOWN), On::Level))
    } else if rise.abs() < near_enough.sin() {
        Some((through(unit([plane.out[0], 0.0, plane.out[2]])), On::Wall))
    } else {
        None
    };
    let (plane, on) = straight.filter(|(p, _)| worth(p) > 0.75 * worth(&plane) && fits(p).is_some()).unwrap_or((plane, On::Slope));
    let Some(at) = plane.met(eye.at, way) else { return facing(add(eye.at, times(way, nearest.unwrap_or(FAR)))) };
    if let Some(p) = on_floor.filter(|p| place.ground && on == On::Level && long(sub(*p, at)) < 0.06 * long(sub(at, eye.at))) {
        return level(p);
    }
    Under { at, out: times(plane.out, -dot(plane.out, way).signum()), on }
}

#[cfg(test)]
mod tests {
    use crate::camera::{self, tests::{filmed, walk}};

    use super::*;

    fn at(c: &Camera, ground: bool, picture: usize, q: [f64; 2]) -> Under {
        under(&Place { kind: c.kind, eyes: &c.eyes, spots: &c.spots, ground, around: 15 }, &c.eyes[picture].unwrap(), picture, q)
    }

    #[test]
    fn the_street_is_put_upright_and_its_ground_and_walls_are_found_under_the_mouse() {
        let mut c = camera::solve(&filmed(90, walk, 0), 90, 30.0, &|_| true).unwrap();
        assert!(set_upright(&mut c));
        // As the camera was held, and as high as it was.
        for i in [0, 45, 89] {
            let (found, truth) = (c.eyes[i].unwrap().0, walk(i as f64).0);
            let (a, b) = (found.turn.of(DOWN), truth.turn.of(DOWN));
            assert!(dot(a, b).clamp(-1.0, 1.0).acos().to_degrees() < 0.3, "{i}: {a:?} {b:?}");
            assert!((found.at[1] - truth.at[1]).abs() < 0.03, "{i}: {} {}", found.at[1], truth.at[1]);
        }
        // Where the street really is, seen from the same place.
        for (q, on) in [([0.0, 0.3], On::Level), ([-0.3, 0.35], On::Level), ([-0.75, -0.1], On::Wall), ([0.75, -0.15], On::Wall)] {
            let (found, (eye, lens)) = (at(&c, true, 45, q), walk(45.0));
            assert_eq!(found.on, on, "{q:?}");
            let way = eye.out(lens.way(q));
            let t = match on { On::Level => -eye.at[1] / way[1], _ => (4.0 * q[0].signum() - eye.at[0]) / way[0] };
            let far = long(sub(found.at, c.eyes[45].unwrap().0.at));
            assert!((far / t - 1.0).abs() < 0.03, "{q:?}: {far} {t}");
            assert!(dot(found.out, sub(c.eyes[45].unwrap().0.at, found.at)) > 0.0);
            // What lies on the ground is read from the camera; what is on a wall is upright.
            let flat = found.flat(&c.eyes[45].unwrap().0);
            assert!(if on == On::Level { flat.0[1][2] < -0.9 } else { flat.0[1][1] > 0.99 }, "{flat:?}");
            assert!((dot(cross(flat.0[0], flat.0[1]), flat.0[2]) - 1.0).abs() < 1e-9);
        }
    }

    #[test]
    fn what_is_put_before_the_sky_is_as_far_as_what_is_beside_it() {
        let mut c = camera::solve(&filmed(90, walk, 0), 90, 30.0, &|_| true).unwrap();
        assert!(set_upright(&mut c));
        let (eye, lens) = c.eyes[45].unwrap();
        // Clouds all over the top of the picture, some of them at wrong places, which go with the camera.
        let clouds = (0..60).map(|k| {
            let q = [f64::from(k % 12) * 0.05 - 0.3, -0.48 + f64::from(k / 12) * 0.05];
            Spot { at: add(eye.at, times(eye.out(lens.way(q)), 900.0 * 1.3f64.powi(k % 7))), first: 20, end: 80 }
        });
        c.spots.retain(|s| lens.seen(eye.from_here(s.at)).is_none_or(|q| q[0].abs() > 0.4 || q[1] > -0.1));
        let beside = at(&c, true, 45, [0.75, -0.35]);
        c.spots.extend(clouds);
        let found = at(&c, true, 45, [0.0, -0.4]);
        let far = |u: &Under| long(sub(u.at, eye.at));
        assert!(found.on == On::Air && found.out[1] == 0.0, "{found:?}");
        assert!(far(&found) < 6.0 * far(&beside) && far(&found) > 2.0, "{} {}", far(&found), far(&beside));
        // What is beside is where it was.
        assert_eq!(at(&c, true, 45, [0.75, -0.35]).on, On::Wall);
    }

    #[test]
    fn without_any_movement_the_ground_is_thought_to_be_under_the_camera() {
        let mut c = camera::solve(&[], 10, 30.0, &|_| true).unwrap();
        assert!(!set_upright(&mut c));
        assert_eq!(c.eyes[3].unwrap().0.at, [0.0, -HIGH, 0.0]);
        let below = at(&c, false, 3, [0.1, 0.3]);
        assert!(below.on == On::Level && below.at[1].abs() < 1e-9 && below.at[2] > 1.0, "{below:?}");
        let above = at(&c, false, 3, [0.1, -0.2]);
        assert!(above.on == On::Air && above.out[2] < -0.9 && above.out[1] == 0.0, "{above:?}");
    }
}
