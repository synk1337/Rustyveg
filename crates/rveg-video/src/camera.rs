//! Where the camera was in each picture of a film, which way it looked, and the lens it looked through, from the
//! details followed in it ([`crate::trails`]). Nothing else is known of the scene: where its details are in space
//! is worked out at the same time.
//!
//! - Two pictures are chosen where what is near has clearly gone faster than what is far. Lenses, and ways to go
//!   from one to the other, are tried; the one that explains a few pictures in between best is kept.
//! - The pictures before and after are added one after the other: where the camera was is told by the details
//!   already placed, and places new ones.
//! - Everything is put right together, again and again ([`adjust`]): cameras, details and lens, so that each detail
//!   is seen as near as can be to where it was. Those that go their own way (people, cars, the hands and the signs
//!   of a game) do not agree with the others, and do not count.
//! - A camera that only turns, on its tripod, says nothing of how far things are: they are then all as far.
//!
//! A detail is kept as a way from a place and how near it is (the inverse of its distance): the sky, at no
//! distance that can be told, is one like the others, and tells how the camera turns.

use rveg_core::space::{Eye, Lens, Turn, V3, add, beside, cross, dot, long, sub, times, unit};

use crate::trails::Trail;

/// What the details of a film say of the camera.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    /// It goes somewhere: how far things are is known.
    Moves,
    /// It only turns, or zooms in on nothing: it is known only which way things are.
    Turns,
    /// It does not move.
    Still,
}

/// A detail placed in space.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Spot {
    pub at: V3,
    /// The pictures it is seen in.
    pub first: usize,
    pub end: usize,
}

/// The camera of a film.
#[derive(Clone, Debug)]
pub struct Camera {
    pub kind: Kind,
    /// In each picture, where it is and its lens; `None` where that is not known.
    pub eyes: Vec<Option<(Eye, Lens)>>,
    /// Its lens changes its length on the way.
    pub zooms: bool,
    pub spots: Vec<Spot>,
    /// How far from where they were seen most details would be, in heights of the picture.
    pub off: f64,
}

/// How far off details usually are, in heights of the picture.
const NOISE: f64 = 0.0005;

// ---------------------------------------------------------------------------------------------
// Everything together

/// Where a detail was seen in picture `eye`.
#[derive(Clone, Copy, Debug)]
struct Sight {
    eye: usize,
    at: [f64; 2],
}

/// A camera at one of the keys: its eye, and the log of how much longer its lens is there than that of the film.
#[derive(Clone, Copy, Debug)]
struct Shot {
    eye: Eye,
    zoom: f64,
}

impl Shot {
    const HOME: Shot = Shot { eye: Eye::HOME, zoom: 0.0 };

    fn lens(&self, lens: &Lens) -> Lens {
        Lens { focal: lens.focal * self.zoom.exp(), ..*lens }
    }

    fn stepped(&self, d: &[f64], turns: bool, zooms: bool) -> Shot {
        let e = &self.eye;
        let eye = Eye { turn: e.turn.then(&Turn::around([d[0], d[1], d[2]])).even(), at: if turns { e.at } else { add(e.at, [d[3], d[4], d[5]]) } };
        Shot { eye, zoom: if zooms { (self.zoom + d[6].clamp(-0.3, 0.3)).clamp(-3.0, 3.0) } else { self.zoom } }
    }

    fn toward(&self, to: &Shot, part: f64) -> Shot {
        Shot { eye: self.eye.toward(&to.eye, part), zoom: self.zoom + part * (to.zoom - self.zoom) }
    }
}

/// A detail: from `from`, it is that `way`, and `near` is 1 over its distance.
#[derive(Clone, Debug)]
struct Point {
    from: V3,
    way: V3,
    near: f64,
    sights: Vec<Sight>,
    trail: usize,
}

impl Point {
    /// As seen from `eye`, its distance aside.
    fn seen_from(&self, eye: &Eye) -> V3 {
        eye.turn.of(add(self.way, times(sub(self.from, eye.at), self.near)))
    }

    fn place(&self) -> V3 {
        add(self.from, times(self.way, 1.0 / self.near.max(1e-9)))
    }
}

/// How `adjust` goes about it.
#[derive(Clone, Copy, Debug)]
struct Rules {
    focal: bool,
    bend: bool,
    /// The lens changes its length on the way.
    zooms: bool,
    /// The camera only turns.
    turns: bool,
    /// What is further off than this counts less and less (heights of the picture).
    off: f64,
    steps: usize,
    /// How far things are on the whole, for what nothing tells.
    far: f64,
}

/// How much a miss of `r2` (squared) costs, and how much it weighs, when `s2` is much (Geman and McClure).
fn worth(r2: f64, s2: f64) -> (f64, f64) {
    let k = s2 / (s2 + r2);
    (r2 * k, k * k)
}

/// What it costs for a lens to change its length from a key to the next: next to nothing when details tell so.
const ZOOMS: f64 = (NOISE / 0.1) * (NOISE / 0.1);

/// What a detail behind the camera costs.
const BEHIND: f64 = 1.0;

fn miss(p: &Point, s: &Sight, shot: &Shot, lens: &Lens) -> Option<[f64; 2]> {
    let q = shot.lens(lens).seen(p.seen_from(&shot.eye))?;
    Some([q[0] - s.at[0], q[1] - s.at[1]])
}

/// The times of the pictures, for a camera that goes smoothly.
struct Pace<'a> {
    times: &'a [f64],
}

impl Pace<'_> {
    /// How fast the camera may change its pace, in distances of what it films per second.
    const CHANGE: f64 = 1.0;

    /// The three parts of the change of pace around eye `k`, and what it weighs.
    fn at(&self, k: usize, far: f64) -> ([f64; 3], f64) {
        let (a, b) = ((self.times[k] - self.times[k - 1]).max(1e-3), (self.times[k + 1] - self.times[k]).max(1e-3));
        ([1.0 / a, -1.0 / a - 1.0 / b, 1.0 / b], (NOISE / (Pace::CHANGE * far)).powi(2))
    }
}

fn total(eyes: &[Shot], lens: &Lens, points: &[Point], pace: &Pace, r: &Rules) -> f64 {
    let s2 = r.off * r.off;
    let mut sum = 0.0;
    for p in points {
        for s in &p.sights {
            sum += miss(p, s, &eyes[s.eye], lens).map_or(BEHIND * s2, |m| worth(m[0] * m[0] + m[1] * m[1], s2).0);
        }
        if !r.turns {
            sum += (NOISE * (p.near * r.far - 1.0) / 3.0).powi(2);
        }
    }
    if !r.turns {
        for k in 1..eyes.len().saturating_sub(1) {
            let (c, w) = pace.at(k, r.far);
            let a = add(add(times(eyes[k - 1].eye.at, c[0]), times(eyes[k].eye.at, c[1])), times(eyes[k + 1].eye.at, c[2]));
            sum += w * dot(a, a);
        }
    }
    if r.zooms {
        sum += eyes.windows(2).map(|e| ZOOMS * (e[1].zoom - e[0].zoom).powi(2)).sum::<f64>() + ZOOMS * eyes.iter().map(|e| 1e-3 * e.zoom * e.zoom).sum::<f64>();
    }
    sum
}

/// A table of which only the lower half is kept, each row from the first number that is not 0.
struct Rows {
    from: Vec<usize>,
    rows: Vec<Vec<f64>>,
}

impl Rows {
    fn new(from: Vec<usize>) -> Rows {
        let rows = from.iter().enumerate().map(|(i, f)| vec![0.0; i + 1 - f]).collect();
        Rows { from, rows }
    }

    fn add(&mut self, i: usize, j: usize, v: f64) {
        let (i, j) = if i >= j { (i, j) } else { (j, i) };
        let from = self.from[i];
        self.rows[i][j - from] += v;
    }

    /// What it multiplies to give `b`.
    fn solve(mut self, mut b: Vec<f64>) -> Option<Vec<f64>> {
        let n = self.rows.len();
        for i in 0..n {
            let (done, rest) = self.rows.split_at_mut(i);
            let (row, fi) = (&mut rest[0], self.from[i]);
            for j in fi..=i {
                let fj = self.from[j];
                let k = fi.max(fj);
                let s = if j < i {
                    let other = &done[j];
                    row[k - fi..j - fi].iter().zip(&other[k - fj..j - fj]).map(|(a, b)| a * b).sum::<f64>()
                } else {
                    row[..i - fi].iter().map(|v| v * v).sum()
                };
                let v = row[j - fi] - s;
                row[j - fi] = if j == i {
                    if v.is_nan() || v <= 0.0 {
                        return None;
                    }
                    v.sqrt()
                } else {
                    v / done[j][j - fj]
                };
            }
            let s: f64 = row[..i - fi].iter().zip(&b[fi..i]).map(|(a, b)| a * b).sum();
            b[i] = (b[i] - s) / row[i - fi];
        }
        for i in (0..n).rev() {
            let (row, fi) = (&self.rows[i], self.from[i]);
            b[i] /= row[i - fi];
            let v = b[i];
            row[..i - fi].iter().zip(&mut b[fi..i]).for_each(|(a, b)| *b -= a * v);
        }
        b.iter().all(|v| v.is_finite()).then_some(b)
    }
}

/// Numbers a camera has.
const B: usize = 7;

type Table<const R: usize, const C: usize> = [[f64; C]; R];

/// What a point pulls: on itself, then with each camera that sees it, then with the lens; and the two ways beside it.
type Pulls = (Table<3, 3>, V3, Vec<Table<B, 3>>, Table<2, 3>, [V3; 2]);

fn invert(m: &Table<3, 3>) -> Option<Table<3, 3>> {
    let c = [cross(m[1], m[2]), cross(m[2], m[0]), cross(m[0], m[1])];
    let det = dot(m[0], c[0]);
    (det.abs() > 1e-300).then(|| [0, 1, 2].map(|i| [c[0][i] / det, c[1][i] / det, c[2][i] / det]))
}

/// What a sight changes by, for a step of the camera (how it turns, where it is, how long its lens is), of the detail (its way, twice, and how
/// near), and of the lens (its length, on a log scale, and its bend).
struct Slopes {
    eye: Table<2, 7>,
    point: Table<2, 3>,
    lens: Table<2, 2>,
}

impl Slopes {
    fn of(p: &Point, shot: &Shot, lens: &Lens, sides: &[V3; 2]) -> Option<([f64; 2], Slopes)> {
        let (eye, lens) = (&shot.eye, &shot.lens(lens));
        let c = p.seen_from(eye);
        if c[2] <= 1e-9 {
            return None;
        }
        let f = lens.focal / c[2];
        let u = [f * c[0], f * c[1]];
        let r2 = u[0] * u[0] + u[1] * u[1];
        let root = (1.0 - 4.0 * lens.bend * r2).max(1e-4).sqrt();
        let k = 2.0 / (1.0 + root);
        let d = 8.0 * lens.bend / (root * (1.0 + root).powi(2));
        let by = [[k + d * u[0] * u[0], d * u[0] * u[1]], [d * u[0] * u[1], k + d * u[1] * u[1]]];
        // From what the camera sees to the picture.
        let flat = [[f, 0.0, -u[0] / c[2]], [0.0, f, -u[1] / c[2]]];
        let j: Table<2, 3> = [0, 1].map(|i| [0, 1, 2].map(|m| by[i][0] * flat[0][m] + by[i][1] * flat[1][m]));
        let along = |v: V3| [dot(j[0], v), dot(j[1], v)];
        let m = &eye.turn.0;
        let mut out = Slopes { eye: [[0.0; 7]; 2], point: [[0.0; 3]; 2], lens: [[0.0; 2]; 2] };
        let mut put = |k: usize, v: [f64; 2]| (0..2).for_each(|i| out.eye[i][k] = v[i]);
        put(0, along([0.0, -c[2], c[1]]));
        put(1, along([c[2], 0.0, -c[0]]));
        put(2, along([-c[1], c[0], 0.0]));
        (0..3).for_each(|a| put(3 + a, along([-p.near * m[0][a], -p.near * m[1][a], -p.near * m[2][a]])));
        let mut put = |k: usize, v: [f64; 2]| (0..2).for_each(|i| out.point[i][k] = v[i]);
        put(0, along(eye.turn.of(sides[0])));
        put(1, along(eye.turn.of(sides[1])));
        put(2, along(eye.turn.of(sub(p.from, eye.at))));
        let bent = 4.0 * r2 / (root * (1.0 + root).powi(2));
        out.lens = [0, 1].map(|i| [by[i][0] * u[0] + by[i][1] * u[1], u[i] * bent]);
        (0..2).for_each(|i| out.eye[i][6] = out.lens[i][0]);
        Some(([k * u[0], k * u[1]], out))
    }
}

/// Puts the cameras that are `free`, the details and the lens right together (Levenberg and Marquardt). What it costs in
/// the end.
fn adjust(eyes: &mut [Shot], lens: &mut Lens, points: &mut [Point], free: &[bool], pace: &Pace, r: &Rules) -> f64 {
    let s2 = r.off * r.off;
    let mut place = vec![usize::MAX; eyes.len()];
    let mut n = 0;
    for (k, f) in free.iter().enumerate().filter(|f| *f.1) {
        debug_assert!(*f);
        place[k] = n;
        n += 1;
    }
    let size = B * n + 2;
    // What each camera shares details with.
    let mut from: Vec<usize> = (0..n).map(|k| k.saturating_sub(2)).collect();
    for p in points.iter() {
        let all = p.sights.iter().map(|s| place[s.eye]).filter(|k| *k != usize::MAX);
        let least = all.clone().min().unwrap_or(0);
        all.for_each(|k| from[k] = from[k].min(least));
    }
    let from: Vec<usize> = (0..size).map(|i| if i < B * n { B * from[i / B] } else { 0 }).collect();
    let mut cost = total(eyes, lens, points, pace, r);
    let mut damp = 1e-4;
    for _ in 0..r.steps {
        // What everything pulls towards, and how hard.
        let mut whole = Rows::new(from.clone());
        let mut pull = vec![0.0; size];
        let mut each: Vec<Pulls> = Vec::with_capacity(points.len());
        let mut own = vec![[[0.0f64; B]; B]; n];
        let mut mixed = vec![[[0.0f64; 2]; B]; n];
        let mut glass = [[0.0f64; 2]; 2];
        for p in points.iter() {
            let sides = beside(p.way);
            let (mut v, mut g, mut w, mut l) = ([[0.0; 3]; 3], [0.0; 3], vec![[[0.0; 3]; B]; p.sights.len()], [[0.0; 3]; 2]);
            for (i, s) in p.sights.iter().enumerate() {
                let Some((q, mut d)) = Slopes::of(p, &eyes[s.eye], lens, &sides) else { continue };
                let m = [q[0] - s.at[0], q[1] - s.at[1]];
                let weight = worth(m[0] * m[0] + m[1] * m[1], s2).1;
                if r.turns {
                    d.eye.iter_mut().for_each(|row| row[3..6].fill(0.0));
                    d.point.iter_mut().for_each(|row| row[2] = 0.0);
                }
                if !r.zooms { d.eye.iter_mut().for_each(|row| row[6] = 0.0) }
                if !r.focal { d.lens.iter_mut().for_each(|row| row[0] = 0.0) }
                if !r.bend { d.lens.iter_mut().for_each(|row| row[1] = 0.0) }
                let k = place[s.eye];
                for (a, m) in m.into_iter().enumerate() {
                    for x in 0..3 {
                        g[x] -= weight * d.point[a][x] * m;
                        (0..3).for_each(|y| v[x][y] += weight * d.point[a][x] * d.point[a][y]);
                        (0..2).for_each(|y| l[y][x] += weight * d.lens[a][y] * d.point[a][x]);
                    }
                    for x in 0..2 {
                        pull[B * n + x] -= weight * d.lens[a][x] * m;
                        (0..2).for_each(|y| glass[x][y] += weight * d.lens[a][x] * d.lens[a][y]);
                    }
                    if k != usize::MAX {
                        for x in 0..B {
                            let e = weight * d.eye[a][x];
                            pull[B * k + x] -= e * m;
                            (0..B).for_each(|y| own[k][x][y] += e * d.eye[a][y]);
                            (0..2).for_each(|y| mixed[k][x][y] += e * d.lens[a][y]);
                            (0..3).for_each(|y| w[i][x][y] += e * d.point[a][y]);
                        }
                    }
                }
            }
            if !r.turns {
                let k = (NOISE * r.far / 3.0).powi(2);
                v[2][2] += k;
                g[2] -= k * (p.near - 1.0 / r.far);
            }
            each.push((v, g, w, l, sides));
        }
        for k in 0..n {
            for x in 0..B {
                (0..=x).for_each(|y| whole.add(B * k + x, B * k + y, own[k][x][y]));
                (0..2).for_each(|y| whole.add(B * n + y, B * k + x, mixed[k][x][y]));
            }
        }
        (0..2).for_each(|x| (0..=x).for_each(|y| whole.add(B * n + x, B * n + y, glass[x][y])));
        if !r.turns {
            for k in 1..eyes.len().saturating_sub(1) {
                let (c, w) = pace.at(k, r.far);
                let a = add(add(times(eyes[k - 1].eye.at, c[0]), times(eyes[k].eye.at, c[1])), times(eyes[k + 1].eye.at, c[2]));
                for (i, ci) in c.iter().enumerate() {
                    let pi = place[k - 1 + i];
                    if pi == usize::MAX {
                        continue;
                    }
                    for x in 0..3 {
                        pull[B * pi + 3 + x] -= w * ci * a[x];
                        for (j, cj) in c.iter().enumerate().take(i + 1) {
                            let pj = place[k - 1 + j];
                            if pj != usize::MAX {
                                whole.add(B * pi + 3 + x, B * pj + 3 + x, w * ci * cj);
                            }
                        }
                    }
                }
            }
        }
        if r.zooms {
            for (k, e) in eyes.iter().enumerate().filter(|e| place[e.0] != usize::MAX) {
                let i = B * place[k] + 6;
                whole.add(i, i, 1e-3 * ZOOMS);
                pull[i] -= 1e-3 * ZOOMS * e.zoom;
                for near in [k.wrapping_sub(1), k + 1] {
                    let Some(o) = eyes.get(near) else { continue };
                    whole.add(i, i, ZOOMS);
                    pull[i] -= ZOOMS * (e.zoom - o.zoom);
                    if near > k && place[near] != usize::MAX {
                        whole.add(i, B * place[near] + 6, -ZOOMS);
                    }
                }
            }
        }
        let mut better = false;
        for _ in 0..8 {
            let mut now = Rows { from: whole.from.clone(), rows: whole.rows.clone() };
            let mut b = pull.clone();
            for i in 0..size {
                let d = now.rows[i].last().copied().unwrap_or(0.0);
                // What does not count does not move.
                now.add(i, i, damp * d + if d == 0.0 { 1.0 } else { 1e-14 });
            }
            let mut backs = Vec::with_capacity(points.len());
            for (p, (v, g, w, l, _)) in points.iter().zip(&each) {
                let mut v = *v;
                (0..3).for_each(|x| v[x][x] += damp * v[x][x] + if v[x][x] == 0.0 { 1.0 } else { 1e-16 });
                let Some(iv) = invert(&v) else { backs.push(None); continue };
                let ig = iv.map(|row| dot(row, *g));
                // Each camera, through this detail.
                let y: Vec<Table<B, 3>> = w.iter().map(|w| w.map(|row| [0, 1, 2].map(|c| row[0] * iv[0][c] + row[1] * iv[1][c] + row[2] * iv[2][c]))).collect();
                for (i, si) in p.sights.iter().enumerate() {
                    let ki = place[si.eye];
                    if ki == usize::MAX {
                        continue;
                    }
                    for x in 0..B {
                        b[B * ki + x] -= dot(w[i][x], ig);
                        (0..2).for_each(|z| now.add(B * n + z, B * ki + x, -dot(y[i][x], l[z])));
                    }
                    for (j, sj) in p.sights.iter().enumerate() {
                        let kj = place[sj.eye];
                        if kj > ki || kj == usize::MAX {
                            continue;
                        }
                        for (x, yx) in y[i].iter().enumerate() {
                            let row = B * ki + x;
                            let f = now.from[row];
                            let to = &mut now.rows[row][B * kj - f..];
                            let most = if ki == kj { x + 1 } else { B };
                            to.iter_mut().zip(&w[j]).take(most).for_each(|(t, w)| *t -= dot(*yx, *w));
                        }
                    }
                }
                let ly = l.map(|row| [0, 1, 2].map(|c| row[0] * iv[0][c] + row[1] * iv[1][c] + row[2] * iv[2][c]));
                for z in 0..2 {
                    b[B * n + z] -= dot(l[z], ig);
                    (0..=z).for_each(|t| now.add(B * n + z, B * n + t, -dot(ly[z], l[t])));
                }
                backs.push(Some(iv));
            }
            let Some(d) = now.solve(b) else { damp = (damp * 10.0).max(1e-8); continue };
            let eyes2: Vec<Shot> = eyes.iter().enumerate().map(|(k, e)| {
                if place[k] == usize::MAX {
                    return *e;
                }
                e.stepped(&d[B * place[k]..][..B], r.turns, r.zooms)
            }).collect();
            let dl = [d[B * n], d[B * n + 1]];
            let lens2 = Lens { focal: if r.focal { (lens.focal * dl[0].clamp(-0.3, 0.3).exp()).clamp(0.2, 20.0) } else { lens.focal }, bend: if r.bend { (lens.bend + dl[1].clamp(-0.2, 0.2)).clamp(-1.5, 0.35) } else { lens.bend } };
            let points2: Vec<Point> = points.iter().zip(each.iter().zip(&backs)).map(|(p, ((_, g, w, l, sides), iv))| {
                let Some(iv) = iv else { return p.clone() };
                let mut g = *g;
                for (s, w) in p.sights.iter().zip(w) {
                    let k = place[s.eye];
                    if k != usize::MAX {
                        (0..B).for_each(|x| (0..3).for_each(|y| g[y] -= w[x][y] * d[B * k + x]));
                    }
                }
                (0..2).for_each(|z| (0..3).for_each(|y| g[y] -= l[z][y] * dl[z]));
                let s = iv.map(|row| dot(row, g));
                let near = if r.turns { p.near } else { (p.near + s[2]).max(1e-6 / r.far) };
                Point { way: unit(add(p.way, add(times(sides[0], s[0].clamp(-0.5, 0.5)), times(sides[1], s[1].clamp(-0.5, 0.5))))), near, ..p.clone() }
            }).collect();
            let new = total(&eyes2, &lens2, &points2, pace, r);
            if new < cost {
                better = cost - new > 1e-6 * cost;
                cost = new;
                eyes.copy_from_slice(&eyes2);
                points.iter_mut().zip(points2).for_each(|(p, q)| *p = q);
                *lens = lens2;
                damp = (damp * 0.2).max(1e-9);
                break;
            }
            damp = (damp * 6.0).max(1e-8);
        }
        if !better {
            break;
        }
    }
    cost
}

// ---------------------------------------------------------------------------------------------
// One picture at a time

fn middle(mut v: Vec<f64>) -> f64 {
    if v.is_empty() {
        return 0.0;
    }
    let k = v.len() / 2;
    *v.select_nth_unstable_by(k, f64::total_cmp).1
}

/// Always the same draws: the same film gives the same camera.
struct Dice(u64);

impl Dice {
    fn below(&mut self, n: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 % n as u64) as usize
    }
}

/// A detail in two pictures.
type Pair = ([f64; 2], [f64; 2]);

/// How the camera turned between two pictures, as if that was all it did (`zooms`: or how much longer its lens became), and by
/// how much most details are off then.
fn turned(lens: &Lens, pairs: &[Pair], zooms: bool) -> Option<(Turn, f64, f64)> {
    if pairs.len() < 3 {
        return None;
    }
    let ways: Vec<(V3, V3)> = pairs.iter().map(|(a, b)| (lens.way(*a), lens.way(*b))).collect();
    let frame = |a: V3, b: V3| { let n = unit(cross(a, b)); Turn([a, cross(n, a), n]) };
    let mut dice = Dice(0x9E37_79B9_7F4A_7C15 ^ pairs.len() as u64);
    let most = 0.05 / lens.focal;
    let score = |t: &Turn| ways.iter().map(|(a, b)| { let d = sub(t.of(*a), *b); (1.0 - dot(d, d) / (most * most)).max(0.0) }).sum::<f64>();
    let mut best = (score(&Turn::NONE), Turn::NONE);
    for _ in 0..160 {
        let (i, j) = (dice.below(ways.len()), dice.below(ways.len()));
        if long(cross(ways[i].0, ways[j].0)) < 0.05 || long(cross(ways[i].1, ways[j].1)) < 0.05 {
            continue;
        }
        let t = frame(ways[i].0, ways[j].0).then(&frame(ways[i].1, ways[j].1).back());
        let s = score(&t);
        if s > best.0 {
            best = (s, t);
        }
    }
    let mut shot = Shot { eye: Eye { turn: best.1, at: [0.0; 3] }, zoom: 0.0 };
    let points: Vec<(Point, Sight)> = pairs.iter().zip(&ways).map(|((_, b), (w, _))| (Point { from: [0.0; 3], way: *w, near: 0.0, sights: Vec::new(), trail: 0 }, Sight { eye: 0, at: *b })).collect();
    let seen: Vec<(&Point, &Sight)> = points.iter().map(|(p, s)| (p, s)).collect();
    let mut off = 0.05f64;
    for _ in 0..3 {
        off = put(&mut shot, lens, &seen, (off * 2.0).clamp(0.002, 0.05), Manner { turns: true, zooms, held: None });
    }
    Some((shot.eye.turn, shot.zoom, off))
}

/// How one camera is put right.
#[derive(Clone, Copy, Debug)]
struct Manner {
    turns: bool,
    zooms: bool,
    /// Where it should be when the details hardly tell, and how far from it it may be; the same for its lens is a tenth.
    held: Option<(V3, f64)>,
}

/// Puts one camera right from details whose places are known. By how much most of them are off then.
fn put(shot: &mut Shot, lens: &Lens, seen: &[(&Point, &Sight)], off: f64, how: Manner) -> f64 {
    let s2 = off * off;
    let hold = how.held.map(|(at, far)| (at, (NOISE / far.max(1e-12)).powi(2)));
    let first = shot.zoom;
    let cost = |e: &Shot| {
        let held = hold.map_or(0.0, |(at, w)| { let d = sub(e.eye.at, at); w * dot(d, d) });
        seen.iter().map(|(p, s)| miss(p, s, e, lens).map_or(BEHIND * s2, |m| worth(m[0] * m[0] + m[1] * m[1], s2).0)).sum::<f64>() + held + ZOOMS * (e.zoom - first).powi(2)
    };
    let (mut now, mut damp) = (cost(shot), 1e-4);
    for _ in 0..25 {
        let (mut h, mut g) = ([[0.0f64; B]; B], [0.0f64; B]);
        for (p, s) in seen {
            let Some((q, mut d)) = Slopes::of(p, shot, lens, &[[0.0; 3]; 2]) else { continue };
            let m = [q[0] - s.at[0], q[1] - s.at[1]];
            let w = worth(m[0] * m[0] + m[1] * m[1], s2).1;
            if how.turns {
                d.eye.iter_mut().for_each(|row| row[3..6].fill(0.0));
            }
            if !how.zooms {
                d.eye.iter_mut().for_each(|row| row[6] = 0.0);
            }
            for (a, m) in m.into_iter().enumerate() {
                for x in 0..B {
                    g[x] -= w * d.eye[a][x] * m;
                    (0..B).for_each(|y| h[x][y] += w * d.eye[a][x] * d.eye[a][y]);
                }
            }
        }
        if let Some((at, w)) = hold {
            (0..3).for_each(|k| { h[3 + k][3 + k] += w; g[3 + k] -= w * (shot.eye.at[k] - at[k]) });
        }
        h[6][6] += ZOOMS;
        g[6] -= ZOOMS * (shot.zoom - first);
        let mut better = false;
        for _ in 0..8 {
            let mut rows = Rows::new(vec![0; B]);
            for (x, row) in h.iter().enumerate() {
                (0..=x).for_each(|y| rows.add(x, y, row[y] + if x == y { damp * row[y] + if row[y] == 0.0 { 1.0 } else { 1e-16 } } else { 0.0 }));
            }
            let Some(d) = rows.solve(g.to_vec()) else { damp *= 10.0; continue };
            let e = shot.stepped(&d, how.turns, how.zooms);
            let c = cost(&e);
            if c < now {
                better = now - c > 1e-7 * now;
                (now, *shot, damp) = (c, e, (damp * 0.2).max(1e-9));
                break;
            }
            damp = (damp * 6.0).max(1e-8);
        }
        if !better {
            break;
        }
    }
    offs(shot, lens, seen)
}

fn offs(shot: &Shot, lens: &Lens, seen: &[(&Point, &Sight)]) -> f64 {
    middle(seen.iter().map(|(p, s)| miss(p, s, shot, lens).map_or(1.0, |m| m[0].hypot(m[1]))).collect())
}

/// Where the camera may have gone between two pictures (1 away: how far cannot be told), the likeliest first, each with
/// what it costs.
fn gone(lens: &Lens, pairs: &[Pair], turn: &Turn) -> Vec<(Eye, f64)> {
    const TRIED: usize = 40;
    let ways: Vec<(V3, V3)> = pairs.iter().map(|(a, b)| (lens.way(*a), lens.way(*b))).collect();
    // How far each pair is from being the same place seen twice, as an angle.
    let off = |t: &Turn, d: V3, (a, b): &(V3, V3)| {
        let a = t.of(*a);
        dot(*b, cross(d, a)) / (dot(cross(d, a), cross(d, a)) + dot(cross(d, *b), cross(d, *b))).sqrt().max(1e-9)
    };
    let cost = |t: &Turn, d: V3, s: f64| ways.iter().map(|w| worth(off(t, d, w).powi(2), s * s).0).sum::<f64>() / (s * s);
    let refined = |mut t: Turn, mut d: V3| {
        for s in [0.012, 0.004, 0.0015].map(|s| s / lens.focal) {
            let (mut now, mut damp) = (cost(&t, d, s), 1e-3);
            for _ in 0..12 {
                let sides = beside(d);
                const STEP: f64 = 1e-6;
                let moved = |v: [f64; 5]| (t.then(&Turn::around([v[0], v[1], v[2]])), unit(add(d, add(times(sides[0], v[3]), times(sides[1], v[4])))));
                let steps = [0, 1, 2, 3, 4].map(|k| { let mut v = [0.0; 5]; v[k] = STEP; moved(v) });
                let (mut h, mut g) = ([[0.0f64; 5]; 5], [0.0f64; 5]);
                for w in &ways {
                    let e = off(&t, d, w);
                    let j = [0, 1, 2, 3, 4].map(|k| (off(&steps[k].0, steps[k].1, w) - e) / STEP);
                    let k = worth(e * e, s * s).1 / (s * s);
                    (0..5).for_each(|x| { g[x] -= k * j[x] * e; (0..5).for_each(|y| h[x][y] += k * j[x] * j[y]) });
                }
                let mut better = false;
                for _ in 0..6 {
                    let mut rows = Rows::new(vec![0; 5]);
                    for (x, row) in h.iter().enumerate() {
                        (0..=x).for_each(|y| rows.add(x, y, row[y] + if x == y { damp * row[y] + 1e-12 } else { 0.0 }));
                    }
                    let Some(v) = rows.solve(g.to_vec()) else { damp *= 10.0; continue };
                    let (t2, d2) = moved([v[0], v[1], v[2], v[3].clamp(-0.5, 0.5), v[4].clamp(-0.5, 0.5)]);
                    let c = cost(&t2, d2, s);
                    if c < now {
                        better = now - c > 1e-5 * now;
                        (now, t, d, damp) = (c, t2.even(), d2, damp * 0.2);
                        break;
                    }
                    damp *= 6.0;
                }
                if !better {
                    break;
                }
            }
        }
        (t, d, cost(&t, d, 0.0015 / lens.focal))
    };
    let mut found: Vec<(Turn, V3, f64)> = (0..TRIED).map(|k| {
        // Spread over half a ball.
        let z = (k as f64 + 0.5) / TRIED as f64;
        let (r, a) = ((1.0 - z * z).sqrt(), k as f64 * 2.399_963);
        refined(*turn, [r * a.cos(), r * a.sin(), z])
    }).collect();
    found.sort_by(|a, b| a.2.total_cmp(&b.2));
    let mut out: Vec<(Turn, V3, f64)> = Vec::new();
    for f in found {
        if out.len() < 4 && out.iter().all(|o| dot(o.1, f.1).abs() < 0.985 || o.0.far(&f.0) > 0.02) {
            out.push(f);
        }
    }
    out.into_iter().map(|(t, d, c)| {
        // Things are in front of it, not behind: that tells one way from the other.
        let front: f64 = ways.iter().map(|(a, b)| {
            let a = t.of(*a);
            // a·x + d = b·y
            let (ab, aa, bb) = (dot(a, *b), dot(a, a), dot(*b, *b));
            let det = aa * bb - ab * ab;
            let x = (dot(*b, d) * ab - dot(a, d) * bb) / det.max(1e-12);
            let y = (dot(*b, d) * aa - dot(a, d) * ab) / det.max(1e-12);
            if off(&t, d, &(t.back().of(a), *b)).abs() > 0.004 { 0.0 } else if x > 0.0 && y > 0.0 { 1.0 } else if x < 0.0 && y < 0.0 { -1.0 } else { 0.0 }
        }).sum();
        // What it sees is turned, then moved by d: it is at −turn⁻¹·d.
        let d = if front >= 0.0 { d } else { times(d, -1.0) };
        (Eye { turn: t, at: times(t.back().of(d), -1.0) }, c)
    }).collect()
}

/// Where a detail is, from the cameras that see it: how near is tried first, then put right.
fn placed(eyes: &[Shot], lens: &Lens, trail: usize, sights: Vec<Sight>, far: f64) -> Option<Point> {
    let first = sights.first()?;
    let shot = &eyes[first.eye];
    let (from, way) = (shot.eye.at, shot.eye.out(shot.lens(lens).way(first.at)));
    let mut p = Point { from, way, near: 0.0, sights, trail };
    let step = (p.sights.len() / 8).max(1);
    let cost = |p: &Point, s: f64| p.sights.iter().step_by(step).map(|x| miss(p, x, &eyes[x.eye], lens).map_or(BEHIND, |m| worth(m[0] * m[0] + m[1] * m[1], s * s).0 / (s * s))).sum::<f64>();
    let tried = (0..40).map(|k| if k == 0 { 0.02 / far } else { 0.05 / far * 1.22f64.powi(k) });
    let near = tried.map(|near| { let q = Point { near, sights: Vec::new(), ..p.clone() }; let q = Point { sights: p.sights.clone(), ..q }; (cost(&q, 0.006), near) }).min_by(|a, b| a.0.total_cmp(&b.0))?;
    p.near = near.1;
    settle(&mut p, eyes, lens, far, 0.004);
    settle(&mut p, eyes, lens, far, 0.0015);
    Some(p)
}

/// Puts a detail right, the cameras being where they are.
fn settle(p: &mut Point, eyes: &[Shot], lens: &Lens, far: f64, off: f64) {
    let s2 = off * off;
    let prior = (NOISE * far / 3.0).powi(2);
    let cost = |p: &Point| p.sights.iter().map(|s| miss(p, s, &eyes[s.eye], lens).map_or(BEHIND * s2, |m| worth(m[0] * m[0] + m[1] * m[1], s2).0)).sum::<f64>() + prior * (p.near - 1.0 / far).powi(2);
    let (mut now, mut damp) = (cost(p), 1e-4);
    for _ in 0..15 {
        let sides = beside(p.way);
        let (mut v, mut g) = ([[0.0; 3]; 3], [0.0; 3]);
        for s in &p.sights {
            let Some((q, d)) = Slopes::of(p, &eyes[s.eye], lens, &sides) else { continue };
            let m = [q[0] - s.at[0], q[1] - s.at[1]];
            let w = worth(m[0] * m[0] + m[1] * m[1], s2).1;
            for (a, m) in m.into_iter().enumerate() {
                for x in 0..3 {
                    g[x] -= w * d.point[a][x] * m;
                    (0..3).for_each(|y| v[x][y] += w * d.point[a][x] * d.point[a][y]);
                }
            }
        }
        v[2][2] += prior;
        g[2] -= prior * (p.near - 1.0 / far);
        let mut better = false;
        for _ in 0..6 {
            let mut t = v;
            (0..3).for_each(|x| t[x][x] += damp * t[x][x] + 1e-16);
            let Some(iv) = invert(&t) else { break };
            let s = iv.map(|row| dot(row, g));
            let q = Point { way: unit(add(p.way, add(times(sides[0], s[0].clamp(-0.3, 0.3)), times(sides[1], s[1].clamp(-0.3, 0.3))))), near: (p.near + s[2]).max(1e-6 / far), ..p.clone() };
            let c = cost(&q);
            if c < now {
                better = now - c > 1e-5 * now;
                (now, damp) = (c, damp * 0.2);
                *p = q;
                break;
            }
            damp *= 6.0;
        }
        if !better {
            break;
        }
    }
}

// ---------------------------------------------------------------------------------------------
// The whole film

/// A film being worked out.
struct Film<'a> {
    trails: &'a [Trail],
    /// The pictures that are worked out together; the others come from them.
    keys: Vec<usize>,
    /// Their times.
    times: Vec<f64>,
    /// The details seen in each of them.
    seen: Vec<Vec<usize>>,
}

/// What is known so far: a stretch of the film.
#[derive(Clone)]
struct Known {
    lens: Lens,
    /// Of each of the `keys`; only those from `from` to `to` are known.
    eyes: Vec<Shot>,
    from: usize,
    to: usize,
    points: Vec<Point>,
    far: f64,
    /// Its lens changes its length on the way.
    zooms: bool,
}

/// What the lens costs when it is not a usual one, in parts of what a detail off by its usual much does.
fn unusual(lens: &Lens) -> f64 {
    ((lens.focal / 1.2).ln() / 0.6).powi(2)
}

impl<'a> Film<'a> {
    /// Of the height of the picture, how far most details go from one key to the next.
    const STEP: f64 = 0.03;

    fn new(trails: &'a [Trail], pictures: usize, fps: f64) -> Film<'a> {
        let mut at: Vec<Vec<usize>> = vec![Vec::new(); pictures];
        for (i, t) in trails.iter().enumerate() {
            (t.first..t.end().min(pictures)).for_each(|n| at[n].push(i));
        }
        let (mut keys, most) = (vec![0], (0.7 * fps).round().max(2.0) as usize);
        for n in 1..pictures {
            let k = *keys.last().unwrap_or(&0);
            let went: Vec<f64> = at[n].iter().filter_map(|i| { let (a, b) = (trails[*i].at(k)?, trails[*i].at(n)?); Some(f64::from((a[0] - b[0]).hypot(a[1] - b[1]))) }).collect();
            let few = went.len() * 10 < at[k].len() * 7;
            if few || n - k >= most || middle(went) > Film::STEP {
                // The one before still had enough.
                let n = if few && n > k + 2 { n - 1 } else { n };
                keys.push(n);
            }
        }
        if keys.last() != Some(&(pictures - 1)) {
            keys.push(pictures - 1);
        }
        keys.dedup();
        let seen = keys.iter().map(|k| std::mem::take(&mut at[*k])).collect();
        Film { trails, times: keys.iter().map(|k| *k as f64 / fps).collect(), keys, seen }
    }

    fn at(&self, trail: usize, key: usize) -> Option<[f64; 2]> {
        self.trails[trail].at(self.keys[key]).map(|p| p.map(f64::from))
    }

    /// The details of two of the keys.
    fn pairs(&self, a: usize, b: usize) -> Vec<Pair> {
        self.seen[a].iter().filter_map(|i| Some((self.at(*i, a)?, self.at(*i, b)?))).collect()
    }

    /// The pairs of keys that tell the most of how the camera goes, the best first, and by how much what is near went faster
    /// there than what is far.
    fn starts(&self) -> Vec<(usize, usize, f64)> {
        const LENSES: [f64; 5] = [0.6, 0.9, 1.4, 2.2, 4.0];
        let n = self.keys.len();
        let mut tried = Vec::new();
        for a in 0..n {
            for d in [1, 2, 3, 5, 7, 10, 14, 20, 28] {
                let b = a + d;
                if b < n && (a % (d.div_ceil(3)).max(n / 60 + 1) == 0 || b == n - 1) {
                    tried.push((a, b));
                }
            }
        }
        let told = |(a, b): (usize, usize)| {
            let pairs = self.pairs(a, b);
            if pairs.len() < 40.min(self.seen[a].len() / 3).max(12) {
                return None;
            }
            let off = LENSES.iter().filter_map(|f| turned(&Lens { focal: *f, bend: 0.0 }, &pairs, true)).map(|t| t.2).fold(f64::MAX, f64::min);
            // More than this does not tell more. What is seen on the way tells of the lens.
            let score = off.min(0.04) * (pairs.len().min(200) as f64 / 200.0).sqrt() * ((b - a).min(8) as f64 / 8.0).sqrt();
            Some((a, b, off, score))
        };
        let mut all: Vec<_> = spread(&tried, |p| told(*p)).into_iter().flatten().collect();
        all.sort_by(|a, b| b.3.total_cmp(&a.3));
        let mut out: Vec<(usize, usize, f64)> = Vec::new();
        for (a, b, off, _) in all {
            // Elsewhere in the film.
            if out.len() < 4 && out.iter().all(|o| (b.min(o.1) as f64 - a.max(o.0) as f64) < 0.5 * (b - a).min(o.1 - o.0) as f64) {
                out.push((a, b, off));
            }
        }
        out
    }

    fn pace(&self, from: usize, to: usize) -> Pace<'_> {
        Pace { times: &self.times[from..=to] }
    }

    /// The camera between keys `a` and `b`, through a lens like this one: the best ways it may have gone, each with what
    /// it costs.
    fn opening(&self, a: usize, b: usize, focal: f64, zooms: bool) -> Vec<(Known, f64)> {
        let lens = Lens { focal, bend: 0.0 };
        let mut pairs = self.pairs(a, b);
        // So many are enough.
        let step = pairs.len().div_ceil(220);
        pairs = pairs.into_iter().step_by(step).collect();
        let Some((turn, zoom, _)) = turned(&lens, &pairs, zooms) else { return Vec::new() };
        let end = Shot { eye: Eye::HOME, zoom };
        // Both pictures as through the same lens.
        let (one, two) = (lens, end.lens(&lens));
        pairs.iter_mut().for_each(|p| { let w = two.way(p.1); p.1 = [one.focal * w[0] / w[2], one.focal * w[1] / w[2]] });
        gone(&lens, &pairs, &turn).into_iter().filter_map(|(eye, _)| {
            // Those in between are put on the way, then right.
            let (mut eyes, end) = (vec![Shot::HOME; self.keys.len()], Shot { eye, zoom });
            (a..=b).for_each(|k| eyes[k] = Shot::HOME.toward(&end, (self.times[k] - self.times[a]) / (self.times[b] - self.times[a])));
            let ends: Vec<Point> = self.seen[a].iter().step_by(step).filter_map(|i| {
                let sights = vec![Sight { eye: a, at: self.at(*i, a)? }, Sight { eye: b, at: self.at(*i, b)? }];
                placed(&eyes, &lens, *i, sights, 4.0)
            }).collect();
            let far = middle(ends.iter().map(|p| 1.0 / p.near).collect()).clamp(0.05, 1e4);
            for (k, shot) in eyes.iter_mut().enumerate().take(b).skip(a + 1) {
                let all: Vec<(&Point, Sight)> = ends.iter().filter_map(|p| Some((p, Sight { eye: k, at: self.at(p.trail, k)? }))).collect();
                let seen: Vec<(&Point, &Sight)> = all.iter().map(|(p, s)| (*p, s)).collect();
                let way = shot.eye.at;
                for off in [0.02, 0.006] {
                    put(shot, &lens, &seen, off, Manner { turns: false, zooms, held: Some((way, far)) });
                }
            }
            let mut known = Known { lens, eyes, from: a, to: b, points: Vec::new(), far, zooms };
            self.add(&mut known, step);
            let mut cost = 0.0;
            for off in [0.006, 0.002, 0.0012] {
                cost = self.right(&mut known, a..=b, Rules { focal: true, bend: false, zooms, turns: false, off, steps: 12, far }) / (off * off);
            }
            let sights: usize = known.points.iter().map(|p| p.sights.len()).sum();
            (sights > 30).then(|| { let worth = cost / sights as f64 + 0.01 * unusual(&known.lens); (known, worth) })
        }).collect()
    }

    /// Puts right the cameras of `free`, and the details they see, together.
    fn right(&self, k: &mut Known, free: std::ops::RangeInclusive<usize>, rules: Rules) -> f64 {
        // Those further away than the ones they share details with do not matter.
        let (from, to) = (k.from, k.to);
        let all = free.contains(&from) && free.contains(&to);
        let mut eyes = k.eyes[from..=to].to_vec();
        let held: Vec<bool> = (from..=to).map(|i| free.contains(&i) && !(all && i == from && !rules.turns)).collect();
        let (mut mine, mut rest) = (Vec::new(), Vec::new());
        for mut p in std::mem::take(&mut k.points) {
            if all || p.sights.iter().any(|s| free.contains(&s.eye)) {
                p.sights.iter_mut().for_each(|s| s.eye -= from);
                mine.push(p);
            } else {
                rest.push(p);
            }
        }
        let cost = adjust(&mut eyes, &mut k.lens, &mut mine, &held, &self.pace(from, to), &rules);
        mine.iter_mut().for_each(|p| p.sights.iter_mut().for_each(|s| s.eye += from));
        k.eyes[from..=to].copy_from_slice(&eyes);
        rest.append(&mut mine);
        k.points = rest;
        cost
    }

    /// Places the details that are seen in two of the known keys at least, and are not placed yet.
    fn add(&self, k: &mut Known, step: usize) {
        let mut has = vec![false; self.trails.len()];
        k.points.iter().for_each(|p| has[p.trail] = true);
        let mut new: Vec<usize> = (k.from..=k.to).flat_map(|i| self.seen[i].iter().copied()).filter(|i| !has[*i]).collect();
        new.sort_unstable();
        new.dedup();
        let (eyes, lens, far) = (&k.eyes, &k.lens, k.far);
        let all: Vec<usize> = new.into_iter().step_by(step).collect();
        let found = spread(&all, |i| {
            let sights: Vec<Sight> = (k.from..=k.to).filter_map(|e| Some(Sight { eye: e, at: self.at(*i, e)? })).collect();
            if sights.len() < 2 {
                return None;
            }
            let p = placed(eyes, lens, *i, sights, far)?;
            let off = middle(p.sights.iter().map(|s| miss(&p, s, &eyes[s.eye], lens).map_or(1.0, |m| m[0].hypot(m[1]))).collect());
            (off < 0.004).then_some(p)
        });
        k.points.extend(found.into_iter().flatten());
    }

    /// Takes away the details that go their own way.
    fn sort(&self, k: &mut Known, off: f64) {
        let (eyes, lens) = (&k.eyes, &k.lens);
        k.points.retain(|p| {
            let good = p.sights.iter().filter(|s| miss(p, s, &eyes[s.eye], lens).is_some_and(|m| m[0].hypot(m[1]) < off)).count();
            good * 10 >= p.sights.len() * 7 && good >= 2
        });
    }

    fn off(&self, k: &Known) -> f64 {
        middle(k.points.iter().flat_map(|p| p.sights.iter().map(|s| miss(p, s, &k.eyes[s.eye], &k.lens).map_or(1.0, |m| m[0].hypot(m[1])))).collect())
    }

    /// Goes on to key `to`, right before or right after what is known. Whether the camera is known there.
    fn grow(&self, k: &mut Known, to: usize) -> bool {
        let (near, further) = if to > k.to { (k.to, k.to.checked_sub(1).filter(|f| *f >= k.from)) } else { (k.from, Some(k.from + 1).filter(|f| *f <= k.to)) };
        let all: Vec<(&Point, Sight)> = k.points.iter().filter_map(|p| Some((p, Sight { eye: to, at: self.at(p.trail, to)? }))).collect();
        let seen: Vec<(&Point, &Sight)> = all.iter().map(|(p, s)| (*p, s)).collect();
        let Some((turn, zoom, _)) = turned(&k.eyes[near].lens(&k.lens), &self.pairs(near, to), k.zooms) else { return false };
        let (turn, zoom) = (k.eyes[near].eye.turn.then(&turn), k.eyes[near].zoom + zoom);
        // As it went, or from where it was.
        let part = further.map_or(0.0, |f| ((self.times[to] - self.times[near]) / (self.times[near] - self.times[f])).clamp(-3.0, 3.0));
        let on = further.map_or(k.eyes[near].eye.at, |f| add(k.eyes[near].eye.at, times(sub(k.eyes[near].eye.at, k.eyes[f].eye.at), part)));
        let secs = (self.times[to] - self.times[near]).abs();
        let mut best: Option<(f64, Shot)> = None;
        for at in [on, k.eyes[near].eye.at] {
            let mut eye = Shot { eye: Eye { turn, at }, zoom };
            for off in [0.05, 0.015, 0.005] {
                put(&mut eye, &k.lens, &seen, off, Manner { turns: false, zooms: k.zooms, held: Some((on, k.far * secs.max(0.05))) });
            }
            let good = seen.iter().filter(|(p, s)| miss(p, s, &eye, &k.lens).is_some_and(|m| m[0].hypot(m[1]) < 0.004)).count() as f64;
            if best.is_none_or(|b| good > b.0) {
                best = Some((good, eye));
            }
        }
        let Some((good, eye)) = best else { return false };
        let eye = if good < 10.0 || good < 0.3 * seen.len() as f64 {
            // Nothing that is placed is left, when it turned all at once: it is where it was, turned as all the rest says.
            let pairs = self.pairs(near, to);
            let (one, two) = (k.eyes[near].lens(&k.lens), Shot { eye: k.eyes[near].eye, zoom }.lens(&k.lens));
            let by = k.eyes[near].eye.turn.back().then(&turn);
            let agree = pairs.iter().filter(|(a, b)| two.seen(by.of(one.way(*a))).is_some_and(|q| (q[0] - b[0]).hypot(q[1] - b[1]) < 0.006)).count();
            if agree < 8 || agree * 2 < pairs.len() {
                return false;
            }
            Shot { eye: Eye { turn, at: on }, zoom }
        } else {
            eye
        };
        k.eyes[to] = eye;
        let places: Vec<(usize, [f64; 2])> = k.points.iter().enumerate().filter_map(|(i, p)| Some((i, self.at(p.trail, to)?))).collect();
        places.into_iter().for_each(|(i, at)| k.points[i].sights.push(Sight { eye: to, at }));
        (k.from, k.to) = (k.from.min(to), k.to.max(to));
        true
    }

    fn reach(&self, k: &Known) -> f64 {
        middle(k.points.iter().map(|p| 1.0 / p.near).collect()).clamp(1e-3, 1e6)
    }

    /// The camera over all the film, from what two keys of it say.
    fn moves(&self, (a, b): (usize, usize), zooms: bool, go_on: &dyn Fn(f64) -> bool) -> Option<Known> {
        const LENSES: [f64; 10] = [0.45, 0.6, 0.75, 0.95, 1.2, 1.5, 1.9, 2.5, 3.4, 5.0];
        let tried = spread(&LENSES, |f| self.opening(a, b, *f, zooms));
        let (mut k, _) = tried.into_iter().flatten().min_by(|a, b| a.1.total_cmp(&b.1))?;
        if !go_on(0.1) {
            return None;
        }
        let n = self.keys.len();
        let rules = |far: f64, off: f64, steps: usize| Rules { focal: true, bend: false, zooms, turns: false, off, steps, far };
        self.add(&mut k, 1);
        let first = rules(k.far, 0.0015, 8);
        self.right(&mut k, a..=b, first);
        // A lens that bends what is straight loses what is near the edges when that is not said.
        self.right(&mut k, a..=b, Rules { bend: true, ..first });
        self.add(&mut k, 1);
        let (mut open, mut whole) = ([k.from > 0, k.to + 1 < n], k.to + 1 - k.from);
        while open[0] || open[1] {
            // The shortest side first: both know as much.
            let ahead = open[1] && (!open[0] || k.to - b <= a - k.from);
            let to = if ahead { k.to + 1 } else { k.from - 1 };
            if !self.grow(&mut k, to) {
                open[usize::from(ahead)] = false;
                continue;
            }
            self.add(&mut k, 1);
            k.far = self.reach(&k);
            let few = if ahead { k.to.saturating_sub(5).max(k.from)..=k.to } else { k.from..=(k.from + 5).min(k.to) };
            let held = Rules { focal: false, ..rules(k.far, 0.002, 5) };
            self.right(&mut k, few, held);
            self.sort(&mut k, 0.004);
            if (k.to + 1 - k.from) * 3 >= whole * 4 {
                whole = k.to + 1 - k.from;
                let r = Rules { bend: true, ..rules(k.far, 0.002, 8) };
                self.right(&mut k, 0..=n - 1, r);
                if !go_on(0.1 + 0.6 * whole as f64 / n as f64) {
                    return None;
                }
            }
            open = [open[0] && k.from > 0, open[1] && k.to + 1 < n];
        }
        for off in [0.002, 0.0012] {
            let r = Rules { bend: true, ..rules(k.far, off, 15) };
            self.right(&mut k, 0..=n - 1, r);
            self.sort(&mut k, 2.0 * off);
            self.add(&mut k, 1);
            k.far = self.reach(&k);
        }
        // Does the lens bend what is straight? Only if it explains what is seen much better.
        let r = rules(k.far, 0.0012, 20);
        let mut bent = k.clone();
        k.lens.bend = 0.0;
        let straight = self.right(&mut k, 0..=n - 1, r);
        let cost = self.right(&mut bent, 0..=n - 1, Rules { bend: true, ..r });
        if cost < 0.97 * straight && bent.lens.bend.abs() > 0.003 {
            k = bent;
        }
        let off = (4.0 * self.off(&k)).clamp(0.0005, 0.0015);
        self.sort(&mut k, 2.5 * off);
        let r = Rules { bend: k.lens.bend != 0.0, ..rules(k.far, off, 20) };
        self.right(&mut k, 0..=n - 1, r);
        go_on(0.8).then_some(k)
    }

    /// How long a stretch of the film is known (seconds).
    fn span(&self, k: &Known) -> f64 {
        self.times[k.to] - self.times[k.from]
    }

    /// The part of the details seen for long enough that are where they should be.
    fn told(&self, k: &Known) -> f64 {
        let all = (0..self.trails.len()).filter(|i| (k.from..=k.to).filter(|e| self.at(*i, *e).is_some()).take(3).count() == 3).count();
        k.points.iter().filter(|p| p.sights.len() >= 3).count() as f64 / all.max(1) as f64
    }

    /// The same from each of these pairs, until all the film is explained.
    fn best(&self, starts: &[(usize, usize, f64)], zooms: bool, go_on: &dyn Fn(f64) -> bool) -> Option<Known> {
        /// Most details are usually nearer than that to where they should be.
        const FINE: f64 = 0.00035;
        let mut best: Option<Known> = None;
        for (a, b, _) in starts {
            let Some(k) = self.moves((*a, *b), zooms, go_on) else { continue };
            let whole = |k: &Known| k.to - k.from + 1 == self.keys.len();
            // Nearly all the details agree, or it is found twice from elsewhere.
            let twice = best.as_ref().is_some_and(|b| whole(b) && (self.told(b) - self.told(&k)).abs() < 0.04 && (b.lens.focal / k.lens.focal).ln().abs() < 0.02);
            let done = whole(&k) && (twice || self.off(&k) < FINE && self.told(&k) > 0.8);
            // As long, or nearly, the best is the one that explains it best.
            let worth = |k: &Known| self.span(k) * self.told(k) * (1.0 - (self.off(k) / (4.0 * FINE)).min(0.9));
            if best.as_ref().is_none_or(|b| worth(&k) > worth(b)) {
                best = Some(k);
            }
            if done {
                break;
            }
        }
        best
    }

    /// The same for a camera that only turns.
    fn turns(&self, zooms: bool, go_on: &dyn Fn(f64) -> bool) -> Option<Known> {
        const LENSES: [f64; 9] = [0.5, 0.65, 0.85, 1.1, 1.4, 1.8, 2.4, 3.3, 5.0];
        /// Details that are enough to choose between lenses.
        const FEW: usize = 350;
        let n = self.keys.len();
        let tried = spread(&LENSES, |f| {
            let lens = Lens { focal: *f, bend: 0.0 };
            let mut eyes = vec![Shot::HOME; n];
            for k in 1..n {
                let (turn, zoom, _) = turned(&eyes[k - 1].lens(&lens), &self.pairs(k - 1, k), zooms)?;
                eyes[k] = Shot { eye: Eye { turn: eyes[k - 1].eye.turn.then(&turn).even(), at: [0.0; 3] }, zoom: eyes[k - 1].zoom + zoom };
            }
            let mut k = Known { lens, eyes, from: 0, to: n - 1, points: Vec::new(), far: 1.0, zooms };
            self.cast(&mut k, FEW);
            let mut cost = 0.0;
            for off in [0.006, 0.002, 0.0012] {
                cost = self.right(&mut k, 0..=n - 1, Rules { focal: true, bend: false, zooms, turns: true, off, steps: 12, far: 1.0 }) / (off * off);
            }
            let sights: usize = k.points.iter().map(|p| p.sights.len()).sum();
            (sights > 10).then(|| { let worth = cost / sights as f64 + 1e-4 * unusual(&k.lens); (k, worth) })
        });
        let (mut k, _) = tried.into_iter().flatten().min_by(|a, b| a.1.total_cmp(&b.1))?;
        self.cast(&mut k, usize::MAX);
        self.right(&mut k, 0..=n - 1, Rules { focal: true, bend: false, zooms, turns: true, off: 0.0015, steps: 12, far: 1.0 });
        self.sort(&mut k, 0.003);
        let off = (4.0 * self.off(&k)).clamp(0.0005, 0.0015);
        self.right(&mut k, 0..=n - 1, Rules { focal: true, bend: false, zooms, turns: true, off, steps: 20, far: 1.0 });
        go_on(0.8).then_some(k)
    }

    /// The details as ways only, for a camera that does not go anywhere.
    fn cast(&self, k: &mut Known, most: usize) {
        k.points = (0..self.trails.len()).step_by(self.trails.len().div_ceil(most).max(1)).filter_map(|i| {
            let sights: Vec<Sight> = (k.from..=k.to).filter_map(|e| Some(Sight { eye: e, at: self.at(i, e)? })).collect();
            let first = sights.get(sights.len() / 2).filter(|_| sights.len() >= 2)?;
            Some(Point { from: [0.0; 3], way: k.eyes[first.eye].eye.out(k.eyes[first.eye].lens(&k.lens).way(first.at)), near: 0.0, sights, trail: i })
        }).collect();
    }

    /// Where the camera is in all the pictures, from where it is at the keys.
    fn between(&self, k: &Known, pictures: usize, turns: bool) -> Vec<Option<Shot>> {
        let mut seen: Vec<Vec<usize>> = vec![Vec::new(); pictures];
        for (i, p) in k.points.iter().enumerate() {
            let t = &self.trails[p.trail];
            (t.first..t.end().min(pictures)).for_each(|n| seen[n].push(i));
        }
        let off = (4.0 * self.off(k)).clamp(0.0005, 0.002);
        let all: Vec<usize> = (0..pictures).collect();
        spread(&all, |n| {
            let next = self.keys.partition_point(|x| x < n);
            if next > k.to || next < k.from || (next == k.from && self.keys[next] != *n) {
                return None;
            }
            if self.keys[next] == *n {
                return Some(k.eyes[next]);
            }
            let (a, b) = (self.keys[next - 1], self.keys[next]);
            let start = k.eyes[next - 1].toward(&k.eyes[next], (n - a) as f64 / (b - a) as f64);
            let all: Vec<(&Point, Sight)> = seen[*n].iter().filter_map(|i| Some((&k.points[*i], Sight { eye: 0, at: self.trails[k.points[*i].trail].at(*n)?.map(f64::from) }))).collect();
            let here: Vec<(&Point, &Sight)> = all.iter().map(|(p, s)| (*p, s)).collect();
            let mut eye = start;
            if here.len() >= 6 {
                let how = Manner { turns, zooms: k.zooms, held: Some((start.eye.at, k.far * 0.2)) };
                // A camera that jerks between two keys is not where it would be on the way.
                if offs(&eye, &k.lens, &here) > 0.01 {
                    for o in [0.06, 0.015] { put(&mut eye, &k.lens, &here, o, how); }
                }
                put(&mut eye, &k.lens, &here, 0.003, how);
                put(&mut eye, &k.lens, &here, off, how);
            }
            Some(eye)
        })
    }
}

/// The same work on each of `all`, several at a time.
fn spread<A: Sync, B: Send>(all: &[A], work: impl Fn(&A) -> B + Sync) -> Vec<B> {
    let threads = std::thread::available_parallelism().map_or(1, |n| n.get()).clamp(1, 12).min(all.len().max(1));
    let next = std::sync::atomic::AtomicUsize::new(0);
    let mut out: Vec<(usize, B)> = std::thread::scope(|s| {
        let jobs: Vec<_> = (0..threads).map(|_| s.spawn(|| {
            let mut mine = Vec::new();
            while let Some((i, a)) = Some(next.fetch_add(1, std::sync::atomic::Ordering::Relaxed)).and_then(|i| Some((i, all.get(i)?))) {
                mine.push((i, work(a)));
            }
            mine
        })).collect();
        jobs.into_iter().flat_map(|j| j.join().unwrap_or_default()).collect()
    });
    out.sort_by_key(|x| x.0);
    out.into_iter().map(|x| x.1).collect()
}

/// The details that stay in place on the glass while the rest of the picture goes: the signs of a game, a logo.
fn on_the_glass(trails: &[Trail], pictures: usize) -> Vec<bool> {
    // How far most of the picture goes from each one to the next.
    let mut steps: Vec<Vec<f64>> = vec![Vec::new(); pictures];
    for t in trails {
        for (i, w) in t.places.windows(2).enumerate() {
            if let Some(s) = steps.get_mut(t.first + i + 1) {
                s.push(f64::from((w[1][0] - w[0][0]).hypot(w[1][1] - w[0][1])));
            }
        }
    }
    let mut far = vec![0.0; pictures + 1];
    for (n, s) in steps.into_iter().enumerate() {
        // Those that go the fastest: most of the picture may be a cockpit, or a weapon.
        let mut s = s;
        let k = s.len() * 7 / 10;
        let went = if s.is_empty() { 0.0 } else { *s.select_nth_unstable_by(k, f64::total_cmp).1 };
        far[n + 1] = far[n] + went;
    }
    trails.iter().map(|t| {
        let went = far[t.end().min(pictures)] - far[(t.first + 1).min(pictures)];
        let n = t.places.len() as f32;
        let mean = [0, 1].map(|i| t.places.iter().map(|p| p[i]).sum::<f32>() / n);
        let most = t.places.iter().map(|p| (p[0] - mean[0]).hypot(p[1] - mean[1])).fold(0.0, f32::max);
        went > 0.03 && f64::from(most) < (0.02 * went).clamp(0.0012, 0.006)
    }).collect()
}

/// The camera of a film of `pictures` pictures, `fps` a second, from what was followed in it. `go_on` is told how much is
/// done, and says whether to go on. `None`: stopped, or nothing can be told.
pub fn solve(trails: &[Trail], pictures: usize, fps: f64, go_on: &dyn Fn(f64) -> bool) -> Option<Camera> {
    if pictures == 0 {
        return None;
    }
    let glass = on_the_glass(trails, pictures);
    let kept: Vec<Trail> = trails.iter().zip(glass).filter(|(t, g)| !g && t.places.len() >= 2).map(|(t, _)| t.clone()).collect();
    let film = Film::new(&kept, pictures, fps);
    let went = middle(kept.iter().map(|t| { let (a, b) = (t.places[0], t.places[t.places.len() - 1]); f64::from((a[0] - b[0]).hypot(a[1] - b[1])) }).collect());
    let still = || {
        let lens = Lens::default();
        let spots = kept.iter().map(|t| Spot { at: lens.way(t.places[t.places.len() / 2].map(f64::from)), first: t.first, end: t.end() }).collect();
        Camera { kind: Kind::Still, eyes: vec![Some((Eye::HOME, lens)); pictures], zooms: false, spots, off: 0.0 }
    };
    if pictures < 2 || went < 0.0015 && film.keys.windows(2).all(|k| k[1] - k[0] > 1) {
        return Some(still());
    }
    /// When what is near goes that much faster than what is far, the camera moves for sure; below the second one, it can
    /// only be said to turn.
    const MOVES: f64 = 0.012;
    const TURNS: f64 = 0.0009;
    let starts = film.starts();
    let went = starts.iter().map(|s| s.2).fold(0.0, f64::max);
    let whole = |k: &Known| film.span(k);
    // From the simplest to the one that can explain nearly anything: each must do much better than those before it.
    let mut best: Option<(Kind, Known)> = None;
    let take = |best: &mut Option<(Kind, Known)>, kind: Kind, next: Option<Known>| {
        if let Some(k) = next
            && best.as_ref().is_none_or(|(_, b)| whole(&k) > 1.3 * whole(b) || whole(&k) > 0.9 * whole(b) && film.off(&k) < 0.8 * film.off(b) - 0.00002)
        {
            *best = Some((kind, k));
        }
    };
    let fine = |best: &Option<(Kind, Known)>| best.as_ref().is_some_and(|(_, k)| film.off(k) < 0.0003 && film.told(k) > 0.85);
    if went < MOVES {
        take(&mut best, Kind::Turns, film.turns(false, go_on));
        if !fine(&best) {
            take(&mut best, Kind::Turns, film.turns(true, go_on));
        }
    }
    if went > TURNS {
        take(&mut best, Kind::Moves, film.best(&starts, false, go_on));
        // One that gets longer looks much like one that goes forward: it is always tried, more than once if nothing did well.
        let poor = best.as_ref().is_none_or(|(_, k)| film.off(k) > 0.00045 || k.to - k.from + 1 < film.keys.len() || film.told(k) < 0.55);
        if best.as_ref().is_none_or(|b| b.0 == Kind::Moves) {
            take(&mut best, Kind::Moves, film.best(if poor { &starts } else { &starts[..1] }, true, go_on));
        }
    }
    let (kind, k) = best.filter(|_| go_on(0.8))?;
    let eyes = film.between(&k, pictures, kind == Kind::Turns);
    let spots = k.points.iter().map(|p| {
        let t = &kept[p.trail];
        Spot { at: if kind == Kind::Turns { p.way } else { p.place() }, first: t.first, end: t.end() }
    }).collect();
    let eyes = eyes.into_iter().map(|e| e.map(|e| (e.eye, e.lens(&k.lens)))).collect();
    Some(Camera { kind, eyes, zooms: k.zooms, spots, off: film.off(&k) })
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// Always the same numbers, as if drawn: from 0 to 1.
    fn drawn(i: usize, k: usize) -> f64 {
        let mut x = (i as u64 + 1).wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ (k as u64 + 7).wrapping_mul(0xD1B5_4A32_D192_ED03);
        x ^= x >> 31;
        x = x.wrapping_mul(0xBF58_476D_1CE4_E5B9);
        x ^= x >> 29;
        (x % 1_000_003) as f64 / 1_000_003.0
    }

    /// A street: its ground, two walls and, further, the sky.
    fn street(i: usize) -> V3 {
        let (a, b) = (drawn(i, 0), drawn(i, 1));
        match i % 10 {
            0..=3 => [-4.0 + 8.0 * a, 0.0, 1.0 + 30.0 * b],
            4 | 5 => [-4.0, -6.0 * a, 1.0 + 30.0 * b],
            6 | 7 => [4.0, -6.0 * a, 1.0 + 30.0 * b],
            8 => [-2.5 + a, -1.2 * b, 9.0],
            _ => [3000.0 * (a - 0.5), -1500.0 * b - 100.0, 3000.0],
        }
    }

    /// What is followed of it in `n` pictures, each detail for a while only; of ten, `strays` go their own way.
    pub fn filmed(n: usize, way: impl Fn(f64) -> (Eye, Lens), strays: usize) -> Vec<Trail> {
        let mut out = Vec::new();
        for i in 0..2400 {
            let (p, from) = (street(i), (drawn(i, 2) * (n as f64 + 40.0)) as usize);
            let goes = i % 10 < strays;
            let mut trail = Trail { first: 0, places: Vec::new() };
            for t in from.saturating_sub(40)..(from + 30).min(n) {
                let (eye, lens) = way(t as f64);
                let p = if goes { add(p, [0.05 * t as f64, -0.02 * t as f64 * drawn(i, 3), 0.0]) } else { p };
                let seen = lens.seen(eye.from_here(p)).filter(|q| q[0].abs() < 0.88 && q[1].abs() < 0.5);
                let Some(q) = seen else { if trail.places.is_empty() { continue } else { break } };
                if trail.places.is_empty() {
                    trail.first = t;
                }
                let noise = |k: usize| 0.0004 * (drawn(i * 1000 + t, k) + drawn(i * 1000 + t, k + 9) - 1.0);
                trail.places.push([(q[0] + noise(4)) as f32, (q[1] + noise(5)) as f32]);
            }
            if trail.places.len() > 3 {
                out.push(trail);
            }
        }
        out
    }

    pub fn looking(yaw: f64, pitch: f64, at: V3) -> Eye {
        Eye { turn: Turn::around([0.0, yaw.to_radians(), 0.0]).then(&Turn::around([pitch.to_radians(), 0.0, 0.0])), at }
    }

    pub fn walk(t: f64) -> (Eye, Lens) {
        (looking(6.0 * (0.05 * t).sin(), 4.0 + (0.3 * t).sin(), [0.02 * t - 0.5, -1.6 + 0.03 * (0.4 * t).sin(), 0.05 * t]), Lens { focal: 1.1, bend: 0.0 })
    }

    /// Something put in the world that was found, where it is seen in picture `a`: by how much it is off in picture `b`,
    /// at most, when it is really at `p` (heights of the picture).
    fn slip(c: &Camera, truth: impl Fn(f64) -> (Eye, Lens), pictures: &[usize]) -> f64 {
        let seen = |i: usize, p: V3| { let (e, l) = truth(i as f64); l.seen(e.from_here(p)) };
        let mut worst = Vec::new();
        for i in (0..2400).step_by(7).filter(|i| i % 10 < 9) {
            let p = street(i);
            // Where the first two that see it say it is.
            let there: Vec<(usize, [f64; 2])> = pictures.iter().filter_map(|n| Some((*n, seen(*n, p).filter(|q| q[0].abs() < 0.88 && q[1].abs() < 0.5)?))).collect();
            let [a, .., b] = there[..] else { continue };
            let way = |(n, q): (usize, [f64; 2])| { let (e, l) = c.eyes[n].unwrap(); (e.at, e.out(l.way(q))) };
            let ((o1, d1), (o2, d2)) = (way(a), way(b));
            let (w, k) = (sub(o1, o2), dot(d1, d2));
            if 1.0 - k * k < 1e-3 {
                continue;
            }
            let t = (k * dot(d2, w) - dot(d1, w)) / (1.0 - k * k);
            let found = add(o1, times(d1, t));
            for (n, q) in &there {
                let (e, l) = c.eyes[*n].unwrap();
                let s = l.seen(e.from_here(found)).unwrap();
                worst.push((s[0] - q[0]).hypot(s[1] - q[1]));
            }
        }
        worst.sort_by(f64::total_cmp);
        assert!(worst.len() > 100, "{}", worst.len());
        worst[worst.len() * 9 / 10]
    }

    #[test]
    fn a_camera_that_walks_is_found_with_its_lens_even_among_what_goes_its_own_way() {
        for strays in [0, 2] {
            let c = solve(&filmed(90, walk, strays), 90, 30.0, &|_| true).unwrap();
            assert_eq!((c.kind, c.zooms), (Kind::Moves, false), "{strays}");
            assert!(c.eyes.iter().all(Option::is_some));
            let lens = c.eyes[0].unwrap().1;
            assert!((lens.focal / 1.1 - 1.0).abs() < 0.01 && lens.bend == 0.0, "{strays}: {lens:?}");
            let off = slip(&c, walk, &[0, 20, 40, 60, 89]);
            assert!(off < 0.0008, "{strays}: {off}");
        }
    }

    #[test]
    fn a_wide_lens_that_bends_and_one_that_zooms_are_told() {
        let wide = |t: f64| (walk(t).0, Lens { focal: 0.62, bend: -0.4 });
        let c = solve(&filmed(90, wide, 0), 90, 30.0, &|_| true).unwrap();
        let lens = c.eyes[0].unwrap().1;
        assert!((lens.focal / 0.62 - 1.0).abs() < 0.015 && (lens.bend + 0.4).abs() < 0.03, "{lens:?}");
        assert!(slip(&c, wide, &[0, 20, 40, 60, 89]) < 0.0008);
        let zoom = |t: f64| (walk(t).0, Lens { focal: 1.0 + 0.012 * t, bend: 0.0 });
        let c = solve(&filmed(90, zoom, 0), 90, 30.0, &|_| true).unwrap();
        assert!(c.zooms && c.kind == Kind::Moves);
        let by = c.eyes[89].unwrap().1.focal / c.eyes[0].unwrap().1.focal;
        assert!((by / (1.0 + 0.012 * 89.0) - 1.0).abs() < 0.02, "{by}");
        // The same on a tripod, as it turns.
        let zoom = |t: f64| (looking(0.2 * t, 2.0, [0.0, -1.6, 0.0]), Lens { focal: 1.0 + 0.012 * t, bend: 0.0 });
        let c = solve(&filmed(90, zoom, 0), 90, 30.0, &|_| true).unwrap();
        assert!(c.zooms && c.kind == Kind::Turns, "{:?} {}", c.kind, c.zooms);
        let by = c.eyes[89].unwrap().1.focal / c.eyes[0].unwrap().1.focal;
        assert!((by / (1.0 + 0.012 * 89.0) - 1.0).abs() < 0.02, "{by}");
    }

    #[test]
    fn a_camera_on_its_tripod_turns_and_one_that_is_put_down_is_still() {
        let pan = |t: f64| (looking(-20.0 + 0.5 * t, 3.0, [0.0, -1.6, 0.0]), Lens { focal: 1.3, bend: 0.0 });
        let c = solve(&filmed(90, pan, 0), 90, 30.0, &|_| true).unwrap();
        assert_eq!(c.kind, Kind::Turns);
        assert!((c.eyes[0].unwrap().1.focal / 1.3 - 1.0).abs() < 0.02, "{:?}", c.eyes[0]);
        let turned = c.eyes[0].unwrap().0.turn.far(&c.eyes[89].unwrap().0.turn).to_degrees();
        assert!((turned - 44.5).abs() < 0.6, "{turned}");
        let c = solve(&filmed(30, |_| pan(0.0), 0), 30, 30.0, &|_| true).unwrap();
        assert_eq!(c.kind, Kind::Still);
        // Stopped, nothing is said.
        assert!(solve(&filmed(90, walk, 0), 90, 30.0, &|_| false).is_none());
        assert!(solve(&[], 0, 30.0, &|_| true).is_none());
        assert_eq!(solve(&[], 5, 30.0, &|_| true).unwrap().kind, Kind::Still);
    }
}
