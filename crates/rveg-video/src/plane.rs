//! A flat surface followed in the picture, in perspective: a screen, a sign, a door, a wall.
//!
//! Where a cross follows one detail ([`crate::pinpoint`]), everything that is on the surface is looked at
//! together here, and says how the whole of it is turned:
//! - it is set, to a fraction of a pixel, on what it was **in the picture where its corners were put**: errors
//!   do not add up from a picture to the next. That reference gets company only when the surface has changed
//!   too much to be compared with it, and is gone back to as soon as it can be;
//! - it is compared by small squares, each with a light of its own: a shadow or a reflection that goes over
//!   it changes nothing, and the squares that something hides are left out;
//! - what the surface does not tell (a plain one, half out of the picture) is what it has to be: it is a
//!   rectangle, whose proportions and whose lens were learned while all of it was seen ([`Solid`]);
//! - what is around it, which most often goes with it, is followed too ([`Company`]): it says where the surface is
//!   while someone passes in front of it;
//! - when it is no longer there, nothing is made up: it is looked for wider and wider, with its references.

use rveg_core::plane::{Quad, SQUARE, Solid, Warp, is_flat};

use crate::pinpoint::{Halvings, solved};
use crate::tracking::{Gray, Motion, Pyramid, between};

/// Samples over a surface, at most, where it is looked at the closest.
const SAMPLES: f64 = 12_000.0;
/// Fewest, where it is looked at from the farthest.
const FEWEST: usize = 120;
/// Samples across a square, about.
const ACROSS: f64 = 9.0;
/// Likeness of a square from which it shows the surface.
const SAME: f32 = 0.7;
/// The part of the surface in the picture that is enough to tell where it is.
const ENOUGH: f32 = 0.22;
/// The same to find it again once it was lost.
const AGAIN: f32 = 0.4;
/// Below this likeness with its reference, a surface that is still well followed gets a new one.
const AGED: f32 = 0.86;
/// References kept: the first one, and the latest.
const REFERENCES: usize = 10;
/// How far off what was expected a corner is, usually (pixels), before and after the surface was set as a
/// whole: only counts where it tells nothing.
const LIKELY: [f64; 2] = [8.0, 1.5];
/// The same for a corner that is out of the picture, when what the surface is in reality says where it is.
const LIKELY_OUT: f64 = 5.0;
/// How far from what was expected it is turned in the next picture, usually (radians).
const TURNS: f64 = 0.003;
/// The samples of a surface say less than if each was alone: those beside each other say about the same.
const ALIKE: f64 = 4.0;

/// What a surface may do when it is set somewhere: move, grow and turn as it is; lean, too; or go into
/// perspective.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Free {
    Whole,
    Leaning,
    All,
}

impl Free {
    /// The small warps it allows: which of the eight numbers each of them changes.
    fn ways(self) -> &'static [&'static [(usize, f64)]] {
        match self {
            Free::Whole => &[&[(0, 1.0), (4, 1.0)], &[(1, -1.0), (3, 1.0)], &[(2, 1.0)], &[(5, 1.0)]],
            Free::Leaning => &[&[(0, 1.0)], &[(1, 1.0)], &[(2, 1.0)], &[(3, 1.0)], &[(4, 1.0)], &[(5, 1.0)]],
            Free::All => &[&[(0, 1.0)], &[(1, 1.0)], &[(2, 1.0)], &[(3, 1.0)], &[(4, 1.0)], &[(5, 1.0)], &[(6, 1.0)], &[(7, 1.0)]],
        }
    }
}

/// How well a surface was found.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Held {
    /// The part of it that is in the picture, and the part of that which looks like it.
    there: f32,
    same: f32,
    /// The same for its edges alone, and for what is across them.
    edges: f32,
    outer: f32,
    /// The same for what is on it.
    on: f32,
    /// How much these look like it, all together.
    edge: f32,
    /// How much those squares look like it (0..1).
    like: f32,
    /// How many of them.
    squares: usize,
}

impl Held {
    fn is_it(&self, enough: f32) -> bool {
        self.squares >= 3 && self.there > 0.04 && (self.same >= enough || (self.squares >= 8 && self.edges >= 0.6))
    }

    fn worth(&self) -> f32 {
        self.same * self.like * self.there.sqrt()
    }

    /// Most of it is seen: where it was found is where it is.
    fn is_sure(&self) -> bool {
        self.there > 0.5 && self.same > 0.75 && self.edges > 0.8
    }
}

/// How much what is on each part of the surface goes with it: a film on a screen does not, nor does a reflection.
struct Trust {
    parts: Vec<f32>,
    /// What is right inside of its edges: a film is seen there too.
    frame: f32,
    /// What is right beside it, when it has little to show by itself: the frame of a screen.
    beside: f32,
}

impl Trust {
    const SIDE: usize = 16;
    /// How fast a part is believed, or no more.
    const PACE: f32 = 0.14;
    /// How much what is beside it counts: less than itself.
    const BESIDE: f32 = 0.3;

    fn place([u, v]: [f64; 2]) -> usize {
        let at = |v: f64| ((v * Trust::SIDE as f64).max(0.0) as usize).min(Trust::SIDE - 1);
        at(v) * Trust::SIDE + at(u)
    }

    /// Its edges alone: what is out of them too, unless what is behind the surface goes its own way.
    fn edges(&self, held: &Held) -> Trust {
        let parts = self.parts.iter().enumerate().map(|(k, t)| if k < Trust::SIDE * Trust::SIDE { 0.0 } else { *t }).collect();
        Trust { parts, frame: if held.outer > 0.5 { 0.0 } else { 1.0 }, beside: Trust::BESIDE }
    }

    /// Its edges always do.
    fn of(&self, s: &Square) -> f32 {
        if s.edge.is_some() {
            return if s.inner { self.frame } else { 1.0 };
        }
        ((self.parts[s.place] - 0.25) / 0.35).clamp(0.0, 1.0) * if s.is_beside() { self.beside } else { 1.0 }
    }
}

/// A picture to look for the surface in, and how much its parts are believed.
struct Eye<'a> {
    picture: &'a Halvings,
    trust: &'a Trust,
    /// What the surface is in reality, and which way it should look.
    solid: Option<(&'a Solid, [f64; 3])>,
    /// Whether a place of this picture shows the surface, when that is known.
    seen: Option<Seen<'a>>,
}

/// Tells whether the surface is seen at a place of a picture (pixels): what passes in front of it hides it.
pub type Seen<'a> = &'a dyn Fn([f64; 2]) -> bool;

impl Eye<'_> {
    /// Whether something else is in front of a square of the surface, which is at `to`.
    fn is_hidden(&self, s: &Square, to: &Warp) -> bool {
        self.seen.is_some_and(|seen| s.inside.iter().filter(|p| to.apply(**p).is_some_and(|p| self.is_out(p) || seen(p))).count() + 1 < s.inside.len())
    }

    fn is_out(&self, [x, y]: [f64; 2]) -> bool {
        let (w, h) = self.picture.size();
        x < 0.0 || y < 0.0 || x > w as f64 - 1.0 || y > h as f64 - 1.0
    }
}

fn in_heights([x, y]: [f64; 2], (w, h): (usize, usize)) -> [f64; 2] {
    [(x + 0.5 - 0.5 * w as f64) / h as f64, (y + 0.5 - 0.5 * h as f64) / h as f64]
}

/// A number for each pair of the eight numbers of four corners.
type Table = [[f64; 8]; 8];

/// `a` times `b`.
fn times(a: &Table, b: &Table) -> Table {
    std::array::from_fn(|i| std::array::from_fn(|j| (0..8).map(|k| a[i][k] * b[k][j]).sum()))
}

/// What undoes `a`. `None`: nothing does.
fn undone(mut a: Table) -> Option<Table> {
    let mut out: Table = std::array::from_fn(|i| std::array::from_fn(|j| if i == j { 1.0 } else { 0.0 }));
    for i in 0..8 {
        let best = (i..8).max_by(|x, y| a[*x][i].abs().total_cmp(&a[*y][i].abs()))?;
        a.swap(i, best);
        out.swap(i, best);
        let p = a[i][i];
        if p.abs() < 1e-14 || !p.is_finite() {
            return None;
        }
        for k in 0..8 {
            a[i][k] /= p;
            out[i][k] /= p;
        }
        for j in (0..8).filter(|j| *j != i) {
            let f = a[j][i];
            for k in 0..8 {
                a[j][k] -= f * a[i][k];
                out[j][k] -= f * out[i][k];
            }
        }
    }
    Some(out)
}

/// Where the corners of a surface are in a picture (pixels), and how well that is known: the inverse of how far off they
/// are together, squared. What is seen of it may say much of a side and nothing of the other.
#[derive(Clone, Copy, Debug)]
struct Told {
    corners: Quad,
    sure: Table,
}

impl Told {
    /// As well known as that, and that much less (pixels, squared).
    fn loosened(&self, more: &[f64; 8]) -> Option<Told> {
        let less: Table = std::array::from_fn(|i| std::array::from_fn(|j| self.sure[i][j] * more[j] + if i == j { 1.0 } else { 0.0 }));
        Some(Told { sure: times(&undone(less)?, &self.sure), ..*self })
    }

    /// The same, no corner of it better known than to `least` pixels, and the others in proportion.
    fn at_best(self, least: f64) -> Told {
        let Some(all) = self.variances() else { return self };
        let best = (0..8).map(|k| all[k]).fold(f64::MAX, f64::min);
        let k = (best / (least * least)).min(1.0);
        Told { sure: self.sure.map(|r| r.map(|v| v * k)), ..self }
    }

    /// How far from that `corners` are (1: as far as it may be, usually).
    fn apart(&self, corners: &Quad) -> f64 {
        let d: [f64; 8] = std::array::from_fn(|n| corners[n / 2][n % 2] - self.corners[n / 2][n % 2]);
        let all: f64 = (0..8).map(|i| (0..8).map(|j| d[i] * self.sure[i][j] * d[j]).sum::<f64>()).sum();
        (all / 8.0).max(0.0).sqrt()
    }

    /// How far off each of its numbers may be (pixels, squared).
    fn variances(&self) -> Option<[f64; 8]> {
        let mut all = self.sure;
        // Nothing is known to be farther than that.
        (0..8).for_each(|k| all[k][k] += 1e-6);
        let all = undone(all)?;
        Some(std::array::from_fn(|k| all[k][k].max(0.0)))
    }

    /// How far off it is on the whole, in the picture (pixels).
    fn off(&self, (w, h): (usize, usize)) -> f64 {
        let Some(all) = self.variances() else { return f64::MAX };
        let inside = |k: usize| self.corners[k][0] > 0.0 && self.corners[k][1] > 0.0 && self.corners[k][0] < w as f64 && self.corners[k][1] < h as f64;
        let of = |k: usize| all[2 * k] + all[2 * k + 1];
        let seen = (0..4).filter(|k| inside(*k)).map(of).fold(0.0, f64::max);
        if seen > 0.0 { seen.sqrt() } else { (0..4).map(of).fold(f64::MAX, f64::min).sqrt() }
    }
}

/// A surface set somewhere, and what says so: how fast its likeness is lost for each of the small warps.
#[derive(Clone, Copy)]
struct Set {
    at: Warp,
    held: Held,
    data: Table,
    usual: f64,
}

/// Where a surface was found, from the first picture.
struct Found {
    pose: Warp,
    held: Held,
    told: Told,
}

/// A square of the surface: its samples, and how much its light changes.
struct Square {
    from: usize,
    to: usize,
    contrast: f32,
    /// It is across an edge of the surface: which one (from its first corner to the second…).
    edge: Option<usize>,
    /// Right inside of it: its frame, which goes with it whatever is behind.
    inner: bool,
    /// How much it counts ([`Look::counts`]).
    counts: f32,
    middle: [f64; 2],
    /// Where it is on the surface ([`Trust::place`]).
    place: usize,
    /// Some places of it which are on the surface.
    inside: Vec<[f64; 2]>,
}

impl Square {
    /// It is not on the surface but right beside it.
    fn is_beside(&self) -> bool {
        self.place >= Trust::SIDE * Trust::SIDE
    }
}

/// The surface as it was in a picture, looked at every `step` pixels.
struct Look {
    step: f64,
    squares: Vec<Square>,
    /// Where each sample is in that picture, its light without the average of its square, and how that
    /// changes when the surface moves (the eight numbers of a small warp).
    at: Vec<[f32; 2]>,
    light: Vec<f32>,
    slopes: Vec<[f32; 8]>,
    /// How many times more its edges count.
    edges: f32,
}

/// The surface in a picture where it is known.
struct Reference {
    /// From the first picture to this one.
    from_first: Warp,
    corners: Quad,
    /// Its middle and how far its corners are from it: the small warps are counted in those.
    middle: [f64; 2],
    size: f64,
    /// From the closest to the farthest.
    looks: Vec<Look>,
    /// The part of the surface that is seen in it ([`shared`]).
    share: f64,
}

impl Look {
    /// Without `edges`, only what is on it is looked at.
    fn new(picture: &Halvings, corners: &Quad, (middle, size): ([f64; 2], f64), (step, edges): (f64, bool), trusted: &dyn Fn([f64; 2]) -> bool) -> Option<Look> {
        /// How far beside it is looked at, in what is looked at across its edges.
        const BESIDE: f64 = 3.5;
        let back = Warp::onto(corners)?.inverse()?;
        let (w, h) = picture.size();
        // A little around it: its edges are the best it has, when it is plain.
        let side = |a: usize, b: usize, c: usize, d: usize| 0.5 * (far(corners[a], corners[b]) + far(corners[c], corners[d]));
        let (wide, high) = (side(0, 1, 3, 2).max(1.0), side(0, 3, 1, 2).max(1.0));
        let around = (0.02 * size).max(1.5 * step + 1.0).min(0.25 * wide.min(high));
        let (mu, mv) = (around / wide, around / high);
        let within = |p: [f64; 2]| back.apply(p).is_some_and(|[u, v]| u > mu && u < 1.0 - mu && v > mv && v < 1.0 - mv);
        let box_of = |k: usize, most: f64| {
            let (lo, hi) = corners.iter().fold((f64::MAX, f64::MIN), |(lo, hi), c| (lo.min(c[k]), hi.max(c[k])));
            ((lo - around).max(1.0), (hi + around).min(most - 2.0))
        };
        let ((x0, x1), (y0, y1)) = (box_of(0, w as f64), box_of(1, h as f64));
        if x1 - x0 < 4.0 || y1 - y0 < 4.0 {
            return None;
        }
        let pieces = |long: f64| ((long / step / ACROSS).round() as usize).clamp(1, 64);
        let (nx, ny) = (pieces(x1 - x0), pieces(y1 - y0));
        let depth = picture.depth(step as f32);
        let reach = 0.5 * f64::from(depth.exp2());
        let read = |x: f64, y: f64| picture.read_between(depth, x as f32, y as f32);
        let mut look = Look { step, squares: Vec::new(), at: Vec::new(), light: Vec::new(), slopes: Vec::new(), edges: 1.0 };
        let onto = Warp::onto(corners)?;
        // Across its edges, by pieces: these are told apart from what is on it, which may move by itself.
        struct Places {
            edge: Option<usize>,
            inner: bool,
            /// What is right beside that edge, out of the surface: where it is kept.
            beside: Option<usize>,
            all: Vec<[f64; 2]>,
        }
        let mut places: Vec<Places> = Vec::new();
        for (edge, far_side) in [false, true, true, false].into_iter().enumerate().filter(|_| edges) {
            let down = edge % 2 == 1;
            let (along, across) = if down { (high, mu) } else { (wide, mv) };
            let n = pieces(along);
            let (kx, ky) = ((along / n as f64 / step).round().max(1.0) as usize, (2.0 * around / step).round().max(3.0) as usize);
            for (i, from, to) in (0..n).flat_map(|i| [(i, -1.0, 1.0), (i, 0.2, 2.2), (i, -BESIDE, -0.8)]) {
                let ky = if from < -1.0 { (ky as f64 * 0.5 * (to - from)).round() as usize } else { ky };
                let all = (0..kx * ky).filter_map(|k| {
                    let t = (i as f64 + ((k % kx) as f64 + 0.5) / kx as f64) / n as f64;
                    // Inwards from the edge.
                    let s = across * (from + (to - from) * ((k / kx) as f64 + 0.5) / ky as f64);
                    let s = if far_side { 1.0 - s } else { s };
                    let p = onto.apply(if down { [s, t] } else { [t, s] })?;
                    (p[0] >= 1.0 && p[1] >= 1.0 && p[0] <= w as f64 - 2.0 && p[1] <= h as f64 - 2.0).then_some(p)
                });
                let beside = (from < -1.0).then(|| Trust::SIDE * (Trust::SIDE + edge) + (i * 2 + 1) * Trust::SIDE / (2 * n));
                places.push(Places { edge: beside.is_none().then_some(edge), inner: from > 0.0, beside, all: all.collect() });
            }
        }
        for cell in 0..nx * ny {
            let (i, j) = ((cell % nx) as f64, (cell / nx) as f64);
            let (ax, bx) = (x0 + (x1 - x0) * i / nx as f64, x0 + (x1 - x0) * (i + 1.0) / nx as f64);
            let (ay, by) = (y0 + (y1 - y0) * j / ny as f64, y0 + (y1 - y0) * (j + 1.0) / ny as f64);
            let (kx, ky) = (((bx - ax) / step).round().max(1.0) as usize, ((by - ay) / step).round().max(1.0) as usize);
            let all = (0..kx * ky).map(|k| [ax + (bx - ax) * ((k % kx) as f64 + 0.5) / kx as f64, ay + (by - ay) * ((k / kx) as f64 + 0.5) / ky as f64]);
            places.push(Places { edge: None, inner: false, beside: None, all: all.filter(|p| within(*p)).collect() });
        }
        for Places { edge, inner, beside, all } in places {
            let from = look.at.len();
            // An edge says how far it is, not what goes along it: what is behind is seen there too, and goes its own way.
            let out = edge.filter(|_| !inner).map(|k| { let (a, b) = (corners[k], corners[(k + 1) % 4]); let long = far(a, b).max(1e-9); [(b[1] - a[1]) / long, (a[0] - b[0]) / long] });
            for [x, y] in all {
                let mut gx = f64::from(read(x + reach, y) - read(x - reach, y)) / (2.0 * reach) * size;
                let mut gy = f64::from(read(x, y + reach) - read(x, y - reach)) / (2.0 * reach) * size;
                if let Some([nx, ny]) = out {
                    let across = gx * nx + gy * ny;
                    (gx, gy) = (across * nx, across * ny);
                }
                let (u, v) = ((x - middle[0]) / size, (y - middle[1]) / size);
                let along = gx * u + gy * v;
                look.at.push([x as f32, y as f32]);
                look.light.push(read(x, y));
                look.slopes.push([gx * u, gx * v, gx, gy * u, gy * v, gy, -u * along, -v * along].map(|v| v as f32));
            }
            let (to, n) = (look.at.len(), look.at.len() - from);
            if n < 12 {
                look.at.truncate(from);
                look.light.truncate(from);
                look.slopes.truncate(from);
                continue;
            }
            let mean = look.light[from..].iter().sum::<f32>() / n as f32;
            look.light[from..].iter_mut().for_each(|v| *v -= mean);
            let power = look.light[from..].iter().map(|v| v * v).sum::<f32>();
            // The light of the square is its own, its contrast too: what only changes them tells nothing.
            for m in 0..8 {
                let mean = look.slopes[from..].iter().map(|s| s[m]).sum::<f32>() / n as f32;
                let with = look.slopes[from..].iter().zip(&look.light[from..]).map(|(s, v)| s[m] * v).sum::<f32>() / power.max(1e-9);
                look.slopes[from..].iter_mut().zip(&look.light[from..]).for_each(|(s, v)| s[m] -= mean + with * v);
            }
            let middle = [0, 1].map(|k| look.at[from..].iter().map(|p| f64::from(p[k])).sum::<f64>() / n as f64);
            // Something else over a part of it: it goes its own way.
            let trusted = look.at[from..].iter().filter(|p| trusted(p.map(f64::from))).count() * 20 >= n * 17;
            // Beside the surface, only what goes along its edge is its frame: a hand is not, nor what is far behind.
            let trusted = trusted && beside.is_none_or(|b| {
                let side = b / Trust::SIDE - Trust::SIDE;
                let mut lines: Vec<(i64, f32)> = look.at[from..].iter().zip(&look.light[from..]).filter_map(|(p, v)| Some(((back.apply(p.map(f64::from))?[1 - side % 2] * 1e5).round() as i64, *v))).collect();
                lines.sort_by_key(|l| l.0);
                let along: f32 = lines.chunk_by(|a, b| a.0 == b.0).map(|l| l.iter().map(|v| v.1).sum::<f32>().powi(2) / l.len() as f32).sum();
                along > 0.8 * power
            });
            let contrast = (power / n as f32).sqrt();
            // A plain one hardly counts to tell whether it is the surface.
            let counts = if trusted { (contrast - 0.004).clamp(0.0, 0.1) * n as f32 } else { 0.0 };
            // Some of its places that are on the surface, not right at its edge.
            let on = |p: &[f64; 2]| back.apply(*p).is_some_and(|[u, v]| (u.min(1.0 - u) * wide).min(v.min(1.0 - v) * high) > 0.5 * around);
            let mut inside: Vec<[f64; 2]> = if beside.is_none() { look.at[from..].iter().map(|p| p.map(f64::from)).filter(on).collect() } else {
                // What hides the surface there hides what is beside it.
                let near = |p: &[f32; 2]| { let [u, v] = back.apply(p.map(f64::from))?; onto.apply([u.clamp(mu, 1.0 - mu), v.clamp(mv, 1.0 - mv)]) };
                look.at[from..].iter().filter_map(near).collect()
            };
            if inside.len() > 5 {
                inside = (0..5).map(|k| inside[k * (inside.len() - 1) / 4]).collect();
            }
            look.squares.push(Square { from, to, contrast: if trusted { contrast } else { 0.0 }, edge, inner, counts, middle, place: beside.unwrap_or_else(|| Trust::place(back.apply(middle).unwrap_or([0.5; 2]))), inside });
        }
        // Its edges count more, all together, than what is on it: when they do not go together, it is a film on a
        // screen, or a reflection.
        let sum = |edge: bool| look.squares.iter().filter(|s| s.edge.is_some() == edge && !s.is_beside()).map(|s| s.counts).sum::<f32>();
        let k = (1.5 * sum(false) / sum(true).max(1e-6)).clamp(1.0, 12.0);
        look.squares.iter_mut().filter(|s| s.edge.is_some()).for_each(|s| s.counts *= k);
        look.edges = k;
        (look.at.len() >= 48).then_some(look)
    }

    /// The light of the samples once the surface is at `to` in `picture`: NaN out of it.
    fn read(&self, picture: &Halvings, to: &Warp, out: &mut Vec<f32>) {
        out.clear();
        self.squares.iter().for_each(|s| self.read_square(s, picture, to, out));
    }

    /// The same for a square alone, added to `out`.
    fn read_square(&self, s: &Square, picture: &Halvings, to: &Warp, out: &mut Vec<f32>) {
        let (w, h) = picture.size();
        let m = to.0.map(|v| v as f32);
        let (right, low) = (w as f32 - 1.5, h as f32 - 1.5);
        // As fine there as it was in its own picture: an edge that gets sharper would seem to move.
        let depth = picture.depth((self.step * to.growth(s.middle).unwrap_or(1.0)) as f32);
        out.extend(self.at[s.from..s.to].iter().map(|[x, y]| {
            let d = m[6] * x + m[7] * y + m[8];
            let (u, v) = ((m[0] * x + m[1] * y + m[2]) / d, (m[3] * x + m[4] * y + m[5]) / d);
            if d > 1e-6 && u > 0.5 && v > 0.5 && u < right && v < low { picture.read_between(depth, u, v) } else { f32::NAN }
        }));
    }

    /// What is seen at `to`, compared with the surface: for each square, its light, its contrast compared
    /// with what it was, and its likeness. `None`: out of the picture.
    fn compared(&self, s: &Square, seen: &[f32]) -> Option<(f32, f32, f32, f32)> {
        self.compared_with(s, &seen[s.from..s.to])
    }

    fn compared_with(&self, s: &Square, seen: &[f32]) -> Option<(f32, f32, f32, f32)> {
        let (mut n, mut a, mut b, mut aa, mut bb, mut ab) = (0.0f32, 0.0f32, 0.0f32, 0.0f32, 0.0f32, 0.0f32);
        for (v, r) in seen.iter().zip(&self.light[s.from..s.to]) {
            if v.is_nan() {
                continue;
            }
            (n, a, b, aa, bb, ab) = (n + 1.0, a + v, b + r, aa + v * v, bb + r * r, ab + v * r);
        }
        if n < 12.0 || n < 0.4 * (s.to - s.from) as f32 {
            return None;
        }
        let (ma, mb) = (a / n, b / n);
        let (va, vb, c) = ((aa / n - ma * ma).max(0.0), (bb / n - mb * mb).max(0.0), ab / n - ma * mb);
        let like = c / (va * vb).sqrt().max(1e-7);
        Some((ma, mb, (c / vb.max(1e-9)).clamp(0.2, 5.0), like.clamp(-1.0, 1.0)))
    }

    fn held(&self, eye: &Eye, to: &Warp, seen: &[f32]) -> Held {
        let (mut all, mut there, mut same, mut like, mut squares, mut edges, mut edge, mut on) = (1e-9, 0.0, 0.0, 0.0, 0, [[1e-9, 0.0]; 2], [1e-9, 0.0], [1e-9, 0.0]);
        for (s, counts) in self.squares.iter().filter(|s| !s.is_beside()).map(|s| (s, s.counts * eye.trust.of(s))).filter(|s| s.1 > 0.0) {
            all += counts;
            if !eye.is_hidden(s, to) && let Some((.., likeness)) = self.compared(s, seen) {
                let same_here = if likeness >= SAME { counts } else { 0.0 };
                there += counts;
                same += same_here;
                like += same_here * likeness;
                squares += usize::from(same_here > 0.0);
                if s.edge.is_some() {
                    let e = &mut edges[usize::from(s.inner)];
                    *e = [e[0] + counts, e[1] + same_here];
                    if !s.inner {
                        edge = [edge[0] + counts, edge[1] + counts * likeness.max(0.0)];
                    }
                } else {
                    on = [on[0] + counts, on[1] + same_here];
                }
            }
        }
        Held { there: there / all, same: same / f32::max(there, 1e-9), edges: edges.iter().map(|e| e[1] / e[0]).fold(0.0, f32::max), outer: edges[0][1] / edges[0][0], on: on[1] / on[0], edge: edge[1] / edge[0], like: like / f32::max(same, 1e-9), squares }
    }
}

fn far(a: [f64; 2], b: [f64; 2]) -> f64 {
    (a[0] - b[0]).hypot(a[1] - b[1])
}

impl Reference {
    fn new(picture: &Halvings, (corners, edges): (Quad, bool), from_first: Warp, trusted: &dyn Fn([f64; 2]) -> bool) -> Option<Reference> {
        // What of it is in the picture.
        let middle = [0, 1].map(|k| corners.iter().map(|c| c[k]).sum::<f64>() / 4.0);
        let size = corners.iter().map(|c| far(*c, middle)).fold(1.0, f64::max);
        let closest = (rveg_core::plane::area(&corners).abs() * 0.5 / SAMPLES).sqrt().max(1.0);
        let mut looks: Vec<Look> = Vec::new();
        for k in 0..6 {
            let Some(look) = Look::new(picture, &corners, (middle, size), (closest * f64::from(1 << k), edges), trusted) else { break };
            if k > 0 && (look.at.len() < FEWEST || look.step > 24.0) {
                break;
            }
            looks.push(look);
        }
        (!looks.is_empty()).then_some(Reference { from_first, corners, middle, size, looks, share: 1.0 })
    }

    /// The looks worth taking when the surface is `grown` times larger, the farthest first.
    fn worth(&self, grown: f64) -> impl Iterator<Item = &Look> {
        let first = self.looks.iter().position(|l| l.step * grown > 0.7).unwrap_or(self.looks.len() - 1);
        self.looks[first..].iter().rev()
    }

    /// Sets the surface near `from` (from this reference's picture to the one looked at); `expected`: where
    /// it should be, for what it does not tell.
    /// `told`: where its corners are, as something else says.
    fn settle(&self, eye: &Eye, look: &Look, from: Warp, (free, expected, told): (Free, &Warp, Option<&Told>), seen: &mut Vec<f32>) -> Option<Set> {
        // From far, its edges say which way to go; from close, everything that goes along counts the same.
        let edges = if std::ptr::eq(look, &self.looks[0]) { 1.0 } else { look.edges };
        let mut at = from;
        let should = self.corners.map(|c| expected.apply(c));
        let (mut data, mut noise) = ([[0.0; 8]; 8], 1.0);
        for _ in 0..12 {
            look.read(eye.picture, &at, seen);
            let compared: Vec<_> = look.squares.iter().map(|s| if eye.is_hidden(s, &at) { None } else { look.compared(s, seen) }).collect();
            // By how much they differ, usually, where it is the surface.
            let mut off: Vec<f32> = Vec::with_capacity(look.at.len() / 2);
            let apart = |k: usize, (ma, mb, gain, _): (f32, f32, f32, f32)| (seen[k] - ma) / gain - (look.light[k] - mb);
            for (s, c) in look.squares.iter().zip(&compared) {
                if let Some(c) = c.filter(|c| c.3 > 0.5) {
                    off.extend((s.from..s.to).step_by(2).map(|k| apart(k, c).abs()).filter(|v| !v.is_nan()));
                }
            }
            if off.len() < 16 {
                return None;
            }
            let half = off.len() / 2;
            let usual = (1.48 * *off.select_nth_unstable_by(half, f32::total_cmp).1).max(0.003);
            let mut h = [[0.0f64; 8]; 8];
            let mut pull = [0.0f64; 8];
            for (s, c) in look.squares.iter().zip(&compared) {
                let Some(c) = *c else { continue };
                let sure = ((c.3 - 0.5) / 0.35).clamp(0.0, 1.0) * eye.trust.of(s) * if s.edge.is_some() { edges } else { 1.0 };
                if sure == 0.0 || s.counts == 0.0 {
                    continue;
                }
                // By square, in the precision that goes fast.
                let (mut hs, mut ps) = ([[0.0f32; 8]; 8], [0.0f32; 8]);
                for k in s.from..s.to {
                    let e = apart(k, c);
                    if e.is_nan() {
                        continue;
                    }
                    let r = e / (3.0 * usual);
                    let w = sure / ((1.0 + r * r) * (1.0 + r * r));
                    let slope = &look.slopes[k];
                    for a in 0..8 {
                        let wa = w * slope[a];
                        ps[a] += wa * e;
                        for b in 0..8 {
                            hs[a][b] += wa * slope[b];
                        }
                    }
                }
                for a in 0..8 {
                    pull[a] += f64::from(ps[a]);
                    (0..8).for_each(|b| h[a][b] += f64::from(hs[a][b]));
                }
            }
            (data, noise) = (h, f64::from(usual));
            // Where it should be.
            let solid = eye.solid.filter(|_| free != Free::Whole);
            if let Some((told, rows)) = told.and_then(|t| Some((t, self.corner_rows(&at, &self.corners)?))) {
                let now = at.quad(&self.corners)?;
                let d: [f64; 8] = std::array::from_fn(|n| now[n / 2][n % 2] - told.corners[n / 2][n % 2]);
                let costs = times(&told.sure, &rows);
                let weight = (ALIKE * noise).powi(2);
                for a in 0..8 {
                    for n in 0..8 {
                        pull[a] += weight * costs[n][a] * d[n];
                        (0..8).for_each(|b| h[a][b] += weight * rows[n][a] * costs[n][b]);
                    }
                }
            }
            for (c, should) in self.corners.iter().zip(&should).filter(|_| told.is_none()) {
                let (Some(now), Some(should), Some(slopes)) = (at.apply(*c), should, at.slopes(*c)) else { continue };
                let likely = if free == Free::Whole { LIKELY[0] } else if solid.is_some() && eye.is_out(now) { LIKELY_OUT } else { LIKELY[1] };
                let weight = f64::from(usual * usual) / (likely * likely);
                for (k, row) in self.rows(slopes, *c).into_iter().enumerate() {
                    let d = now[k] - should[k];
                    for a in 0..8 {
                        pull[a] += weight * row[a] * d;
                        (0..8).for_each(|b| h[a][b] += weight * row[a] * row[b]);
                    }
                }
            }
            // What it is in reality.
            if let Some((off, rows)) = solid.and_then(|s| self.amiss(eye, s, &at)) {
                for k in 0..4 {
                    for a in 0..8 {
                        pull[a] += f64::from(usual * usual) * rows[k][a] * off[k];
                        (0..8).for_each(|b| h[a][b] += f64::from(usual * usual) * rows[k][a] * rows[k][b]);
                    }
                }
            }
            // Those of its moves that are allowed.
            let ways = free.ways();
            let (mut few, mut toward) = ([[0.0f64; 8]; 8], [0.0f64; 8]);
            for (a, one) in ways.iter().enumerate() {
                toward[a] = one.iter().map(|(k, v)| v * pull[*k]).sum();
                for (b, other) in ways.iter().enumerate() {
                    few[a][b] = one.iter().map(|(k, v)| other.iter().map(|(l, w)| v * w * h[*k][*l]).sum::<f64>()).sum();
                }
                few[a][a] *= 1.0 + 1e-6;
            }
            (ways.len()..8).for_each(|k| few[k][k] = 1.0);
            let much = solved(few, toward).map(f64::from);
            let mut p = [0.0f64; 8];
            ways.iter().zip(much).for_each(|(one, m)| one.iter().for_each(|(k, v)| p[*k] += v * m));
            let next = self.moved(&at, p)?;
            let (a, b) = (at.quad(&self.corners), next.quad(&self.corners));
            at = next;
            let (Some(a), Some(b)) = (a, b) else { return None };
            if !is_flat(&b) || b.iter().flatten().any(|v| v.abs() > 1e5) {
                return None;
            }
            let moved = (0..4).map(|k| far(a[k], b[k])).fold(0.0, f64::max);
            if moved < 0.004 * look.step.max(1.0) * at.growth(self.middle)?.max(0.3) {
                break;
            }
        }
        look.read(eye.picture, &at, seen);
        Some(Set { at, held: look.held(eye, &at, seen), data, usual: noise })
    }

    /// How the place of `c`, where it is brought with these `slopes`, changes with each of the small warps.
    fn rows(&self, slopes: [[f64; 2]; 2], c: [f64; 2]) -> [[f64; 8]; 2] {
        let (u, v) = ((c[0] - self.middle[0]) / self.size, (c[1] - self.middle[1]) / self.size);
        let moves = [[u, v, 1.0, 0.0, 0.0, 0.0, -u * u, -u * v], [0.0, 0.0, 0.0, u, v, 1.0, -u * v, -v * v]];
        slopes.map(|s| std::array::from_fn(|m| self.size * (s[0] * moves[0][m] + s[1] * moves[1][m])))
    }

    /// The same for four corners brought by `at`.
    fn corner_rows(&self, at: &Warp, corners: &Quad) -> Option<Table> {
        let mut out = [[0.0; 8]; 8];
        for (k, c) in corners.iter().enumerate() {
            [out[2 * k], out[2 * k + 1]] = self.rows(at.slopes(*c)?, *c);
        }
        Some(out)
    }

    /// What `set` says of these corners, which are in the first picture.
    fn told(&self, set: &Set, corners: &Quad) -> Option<Told> {
        let own = self.from_first.quad(corners)?;
        let back = undone(self.corner_rows(&set.at, &own)?)?;
        let across: Table = std::array::from_fn(|i| std::array::from_fn(|j| back[j][i]));
        let noise = (ALIKE * set.usual).powi(2);
        let sure = times(&times(&across, &set.data), &back).map(|r| r.map(|v| v / noise));
        Some(Told { corners: set.at.quad(&own)?, sure })
    }

    /// By how much the surface at `at` is not what it is in reality, nor looks the way it should (1: what is usual), and
    /// how the small warps change that.
    fn amiss(&self, eye: &Eye, (solid, toward): (&Solid, [f64; 3]), at: &Warp) -> Option<([f64; 4], [[f64; 8]; 4])> {
        let on = Warp::onto(&self.corners)?.0;
        let (w, h) = eye.picture.size();
        let seen = at.then(&Warp::placed([1.0 / h as f64; 2], in_heights([0.0; 2], (w, h))));
        // The same from the surface's own places, where the small warps are counted.
        let own = [0, 1].map(|k| { let c: [f64; 3] = std::array::from_fn(|i| on[3 * i + k]); [(c[0] - self.middle[0] * c[2]) / self.size, (c[1] - self.middle[1] * c[2]) / self.size, c[2]] });
        let to = Warp::placed([self.size; 2], self.middle).then(&seen).0;
        let sides = own.map(|c| [0, 1, 2].map(|i| (0..3).map(|k| to[3 * i + k] * c[k]).sum::<f64>()));
        let [now, unsure] = solid.amiss(sides);
        let dot = |a: [f64; 3], b: [f64; 3]| Solid::dot(solid.lens, a, b);
        let [across, down] = sides;
        let (aa, dd) = (dot(across, across), dot(down, down));
        let both = (aa * dd).sqrt();
        // Which way it looks, from two sides of where it should.
        let n = solid.normal(sides)?;
        let product = |a: [f64; 3], b: [f64; 3]| [a[1] * b[2] - a[2] * b[1], a[2] * b[0] - a[0] * b[2], a[0] * b[1] - a[1] * b[0]];
        let along = |a: [f64; 3], b: [f64; 3]| a[0] * b[0] + a[1] * b[1] + a[2] * b[2];
        let beside = product(toward, if toward[0].abs() < 0.7 { [1.0, 0.0, 0.0] } else { [0.0, 1.0, 0.0] });
        let beside = beside.map(|v| v / along(beside, beside).sqrt());
        let beside = [beside, product(toward, beside)];
        let metric = |v: [f64; 3]| [v[0] / solid.lens, v[1] / solid.lens, v[2]];
        let normal = product(metric(across), metric(down));
        let long = along(normal, normal).sqrt();
        let mut rows = [[0.0; 8]; 4];
        for m in 0..8 {
            let moved = own.map(|c| [0, 1, 2].map(|i| to[3 * i + m / 3] * c[m % 3]));
            let [a, d] = [dot(across, moved[0]) / aa, dot(down, moved[1]) / dd];
            rows[0][m] = ((dot(moved[0], down) + dot(across, moved[1])) / both - now[0] * (a + d)) / unsure[0];
            rows[1][m] = (a - d) / unsure[1];
            let (p, q) = (product(metric(moved[0]), metric(down)), product(metric(across), metric(moved[1])));
            let turned: [f64; 3] = std::array::from_fn(|i| (p[i] + q[i]) / long);
            for (k, e) in beside.iter().enumerate() {
                rows[2 + k][m] = (along(turned, *e) - along(n, *e) * along(n, turned)) / TURNS;
            }
        }
        let off = [now[0] / unsure[0], now[1] / unsure[1], along(n, beside[0]) / TURNS, along(n, beside[1]) / TURNS];
        off.iter().chain(rows.iter().flatten()).all(|v| v.is_finite()).then_some((off, rows))
    }

    /// The places around `near` where the surface seems to be, the best first: looked at from far, moved by
    /// up to `reach` pixels.
    fn search(&self, eye: &Eye, near: &Warp, reach: f64, seen: &mut Vec<f32>) -> Vec<(Warp, f32)> {
        let Some(grown) = near.growth(self.middle) else { return Vec::new() };
        let Some(look) = self.worth(grown).next() else { return Vec::new() };
        let step = (look.step * grown).max(1.0).min(f64::from(1u32 << eye.picture.level((look.step * grown) as f32)));
        let n = (reach / step).ceil() as i32;
        let side = (2 * n + 1) as usize;
        let score: Vec<f32> = (0..side * side)
            .map(|k| {
                let (i, j) = ((k % side) as i32 - n, (k / side) as i32 - n);
                let to = near.then(&Warp::placed([1.0; 2], [f64::from(i) * step, f64::from(j) * step]));
                look.read(eye.picture, &to, seen);
                let held = look.held(eye, &to, seen);
                // Not far for nothing.
                held.same * held.like * held.there.min(0.5) - 0.02 * f64::from(i).hypot(f64::from(j)) as f32 / n.max(1) as f32
            })
            .collect();
        let at = |i: i32, j: i32| if i < 0 || j < 0 || i >= side as i32 || j >= side as i32 { f32::MIN } else { score[j as usize * side + i as usize] };
        let peak = |k: usize| {
            let (i, j) = ((k % side) as i32, (k / side) as i32);
            (-1..=1).all(|b| (-1..=1).all(|a| at(i + a, j + b) <= score[k]))
        };
        let mut best: Vec<usize> = (0..side * side).filter(|k| score[*k] > 0.0 && peak(*k)).collect();
        best.sort_by(|a, b| score[*b].total_cmp(&score[*a]));
        best.truncate(3);
        best.into_iter().map(|k| {
            let (i, j) = ((k % side) as i32 - n, (k / side) as i32 - n);
            (near.then(&Warp::placed([1.0; 2], [f64::from(i) * step, f64::from(j) * step])), score[k])
        }).collect()
    }

    /// The surface found at `at`, one of its edges not where it should be: the same, each edge brought on the line
    /// that looks like it, when there is one near.
    fn edged(&self, eye: &Eye, look: &Look, at: &Warp, seen: &mut Vec<f32>) -> Option<Warp> {
        /// How far to look, of its size.
        const REACH: f64 = 0.16;
        let (grown, now) = (at.growth(self.middle)?, at.quad(&self.corners)?);
        let step = (1.5 * look.step * grown).max(1.5);
        let n = (REACH * self.size * grown / step).ceil() as i32;
        let like = |edge: usize, by: [f64; 2], seen: &mut Vec<f32>| {
            look.read(eye.picture, &at.then(&Warp::placed([1.0; 2], by)), seen);
            let (sum, all) = look.squares.iter().filter(|s| s.edge == Some(edge) && s.counts > 0.0).filter_map(|s| Some((s.counts, look.compared(s, seen)?.3))).fold((0.0, 1e-9), |(a, b), (c, v)| (a + c * if v > 0.5 { v } else { 0.0 }, b + c));
            sum / all
        };
        let mut moved = [[0.0f64; 2]; 4];
        let mut any = false;
        for edge in 0..4 {
            let (a, b) = (now[edge], now[(edge + 1) % 4]);
            let long = far(a, b).max(1e-6);
            let out = [(b[1] - a[1]) / long, (a[0] - b[0]) / long];
            let here = like(edge, [0.0; 2], seen);
            if here > 0.8 {
                continue;
            }
            let best = (-n..=n).filter(|k| *k != 0).map(|k| { let by = out.map(|v| v * f64::from(k) * step); (like(edge, by, seen), by) }).max_by(|a, b| a.0.total_cmp(&b.0));
            if let Some((_, by)) = best.filter(|b| b.0 > 0.8 && b.0 > here + 0.35) {
                moved[edge] = by;
                any = true;
            }
        }
        // Each corner is where its two edges meet.
        let line = |edge: usize| [now[edge], now[(edge + 1) % 4]].map(|p| [p[0] + moved[edge][0], p[1] + moved[edge][1]]);
        let corner = |k: usize| meet(line((k + 3) % 4), line(k));
        if !any {
            return None;
        }
        let to: Quad = [corner(0)?, corner(1)?, corner(2)?, corner(3)?];
        if is_flat(&to) { Warp::between(&self.corners, &to) } else { None }
    }

    /// The surface found at `at`, some pieces of its edges not where they should be: each piece is looked for across
    /// its edge, and the surface is brought where most of them say. A film on it, or someone in front, pulls less than that.
    fn lined(&self, eye: &Eye, look: &Look, at: &Warp, told: Option<&Told>, seen: &mut Vec<f32>) -> Option<Warp> {
        /// How far to look, of its size, and how well a piece is found (pixels).
        const REACH: f64 = 0.06;
        const FOUND: f64 = 0.7;
        let (grown, now) = (at.growth(self.middle)?, at.quad(&self.corners)?);
        let step = (0.7 * look.step * grown).max(1.0);
        let n = (REACH * self.size * grown / step).ceil().min(24.0) as i32;
        // What each piece says: how the small warps move it across its edge, and by how much it should (pixels).
        let mut all: Vec<([f64; 8], f64, f64)> = Vec::new();
        for s in look.squares.iter().filter(|s| !s.inner && s.counts > 0.0 && !eye.is_hidden(s, at)) {
            let Some(edge) = s.edge else { continue };
            let (a, b) = (now[edge], now[(edge + 1) % 4]);
            let long = far(a, b).max(1e-6);
            let out = [(b[1] - a[1]) / long, (a[0] - b[0]) / long];
            let like: Vec<f32> = (-n..=n).map(|k| {
                seen.clear();
                look.read_square(s, eye.picture, &at.then(&Warp::placed([1.0; 2], out.map(|v| v * f64::from(k) * step))), seen);
                look.compared_with(s, seen).map_or(-1.0, |c| c.3) - 0.1 * k.abs() as f32 / n as f32
            }).collect();
            let Some(best) = (0..like.len()).max_by(|a, b| like[*a].total_cmp(&like[*b])).filter(|k| like[*k] > SAME) else { continue };
            let (before, after) = (like[best.max(1) - 1], like[(best + 1).min(like.len() - 1)]);
            let between = f64::from(0.5 * (before - after) / (before + after - 2.0 * like[best]).min(-1e-6)).clamp(-0.5, 0.5);
            let Some(slopes) = at.slopes(s.middle) else { continue };
            let [x, y] = self.rows(slopes, s.middle);
            all.push((std::array::from_fn(|m| out[0] * x[m] + out[1] * y[m]), (best as f64 - f64::from(n) + between) * step, f64::from(s.counts)));
        }
        if all.len() < 6 {
            return None;
        }
        let usual = all.iter().map(|a| a.2).sum::<f64>() / all.len() as f64;
        let rows = self.corner_rows(at, &self.corners)?;
        let should = told.map(|t| t.corners).unwrap_or(now);
        let mut p = [0.0f64; 8];
        for pass in 0..12 {
            // Those that say something else count less and less.
            let wide = (0.25 * REACH * self.size * grown * 0.7f64.powi(pass)).max(2.0 * FOUND);
            let (mut h, mut y) = ([[0.0f64; 8]; 8], [0.0f64; 8]);
            for (row, by, counts) in &all {
                // The small warps are counted the other way round ([`settle`](Self::settle)).
                let off = -by - (0..8).map(|m| row[m] * p[m]).sum::<f64>();
                let w = (counts / usual).min(2.0) / (FOUND * FOUND) / (1.0 + (off / wide).powi(2)).powi(2);
                for a in 0..8 {
                    y[a] += w * row[a] * -by;
                    (0..8).for_each(|b| h[a][b] += w * row[a] * row[b]);
                }
            }
            for i in 0..8 {
                for j in 0..8 {
                    let sure = told.map_or(if i == j { 0.04 } else { 0.0 }, |t| t.sure[i][j]);
                    let d = now[j / 2][j % 2] - should[j / 2][j % 2];
                    for a in 0..8 {
                        y[a] += rows[i][a] * sure * d;
                        (0..8).for_each(|b| h[a][b] += rows[i][a] * sure * rows[j][b]);
                    }
                }
            }
            (0..8).for_each(|a| h[a][a] *= 1.0 + 1e-9);
            p = solved(h, y).map(f64::from);
        }
        self.moved(at, p)
    }

    /// `at` once the surface is moved by the small warp `p`.
    fn moved(&self, at: &Warp, p: [f64; 8]) -> Option<Warp> {
        let small = Warp([1.0 + p[0], p[1], p[2], p[3], 1.0 + p[4], p[5], p[6], p[7], 1.0]);
        let (to_own, from_own) = (Warp::placed([1.0 / self.size; 2], self.middle.map(|m| -m / self.size)), Warp::placed([self.size; 2], self.middle));
        Some(to_own.then(&small.inverse()?).then(&from_own).then(at))
    }

    /// From the farthest look to the closest: as a whole first, so that what is sure brings the rest along.
    fn find(&self, eye: &Eye, near: Warp, told: Option<&Told>, seen: &mut Vec<f32>) -> Option<Set> {
        let looks: Vec<&Look> = self.worth(near.growth(self.middle)?).collect();
        let last = looks.len() - 1;
        let steps = looks.iter().enumerate().flat_map(|(k, look)| {
            let frees: &[Free] = if k == last && k == 0 { &[Free::Whole, Free::Leaning, Free::All] } else if k == 0 { &[Free::Whole] } else if k == last { &[Free::All] } else if k == 1 { &[Free::Whole, Free::Leaning] } else { &[Free::All] };
            frees.iter().map(move |f| (*look, *f))
        });
        let (mut at, mut expected, mut found) = (near, near, None);
        for (look, free) in steps {
            match self.settle(eye, look, at, (free, &expected, told), seen) {
                Some(set) => {
                    at = set.at;
                    found = Some(set);
                    if free == Free::Whole {
                        expected = at;
                    }
                }
                // Too little to see from there: closer.
                None if found.is_none() => {}
                None => return None,
            }
        }
        found
    }
}

/// What is around a surface, followed as a surface is: a television goes with its wall, a sign with its house. A phone in
/// a hand does not go with the table: that is soon told, and little is then expected of it.
struct Company {
    around: PlaneTracker,
    /// Where the corners of the surface are on it, in the first picture: as they were found, little by little. One that
    /// is nearer than what is around it slides on it as the camera moves.
    on: Quad,
    slides: Quad,
    /// How far from there they may be (pixels, squared), and how much more from a picture to the next.
    off: [f64; 8],
    jumps: f64,
    /// Where that puts them in the last picture, what is around it alone, and pictures since the surface was seen.
    last: Option<Told>,
    since: i32,
}

impl Company {
    /// How far around the surface is looked at, in parts of its size.
    const FAR: f64 = 0.8;
    /// It is not as flat as a wall: how far off it is where it is the best known, in heights of the picture.
    const FLAT: f64 = 0.001;

    fn new(picture: &Halvings, corners: &Quad) -> Option<Company> {
        let size = (0.5 * rveg_core::plane::area(corners).abs()).sqrt();
        let side = |k: usize, most: bool| corners.iter().map(|c| c[k]).fold(if most { f64::MIN } else { f64::MAX }, if most { f64::max } else { f64::min }) + if most { 1.0 } else { -1.0 } * Company::FAR * size;
        let (x0, x1, y0, y1) = (side(0, false), side(0, true), side(1, false), side(1, true));
        let around = PlaneTracker::around(picture, [[x0, y0], [x1, y0], [x1, y1], [x0, y1]], *corners)?;
        Some(Company { around, on: *corners, slides: [[0.0; 2]; 4], off: [0.0; 8], jumps: 9.0, last: None, since: 0 })
    }

    fn grown(&self) -> f64 {
        self.around.pose.growth(self.on[0]).unwrap_or(1.0)
    }

    /// Where the surface should be in the next picture.
    fn expected(&mut self, picture: &Halvings) -> Option<Told> {
        // Not seen for long, it slides less and less.
        let keep = 0.97f64.powi(self.since);
        self.since += 1;
        self.on = std::array::from_fn(|k| [0, 1].map(|i| self.on[k][i] + keep * self.slides[k][i]));
        // What goes by itself may turn at any time: what hangs on the wall does not.
        (0..8).for_each(|n| self.off[n] += self.jumps + self.slides[n / 2].iter().map(|v| v * v).sum::<f64>());
        self.around.hole = Some(self.on);
        let found = self.around.look(picture, None, None);
        self.around.take(picture, found.as_ref(), None);
        self.last = found.map(|f| f.told.at_best(Company::FLAT * picture.size().1 as f64));
        let more = self.off.map(|v| v * self.grown().powi(2));
        self.last.and_then(|t| t.loosened(&more))
    }

    /// The surface was seen there, `sure` or not.
    fn check(&mut self, seen: &Told, sure: bool) {
        let Some(back) = self.around.pose.inverse() else { return };
        let (Some(around), Some(on)) = (self.last.and_then(|t| t.variances()), back.quad(&seen.corners)) else { return };
        let Some(own) = seen.variances() else { return };
        let grown = self.grown().powi(2).max(1e-6);
        let apart: [f64; 8] = std::array::from_fn(|n| on[n / 2][n % 2] - self.on[n / 2][n % 2]);
        let unsure: [f64; 8] = std::array::from_fn(|n| (own[n] + around[n]) / grown);
        // Half hidden, it only tells when it is where it should be.
        if !sure && (0..8).any(|n| apart[n].abs() > 3.0 * (self.off[n] + unsure[n]).sqrt() + 0.5) {
            return;
        }
        let (sum, all) = (0..8).map(|n| { let w = 1.0 / (1.0 + unsure[n]); (w * (apart[n] * apart[n] - unsure[n]).clamp(0.0, 400.0), w) }).fold((0.0, 1e-9), |(a, b), (c, d)| (a + c, b + d));
        // Soon worse, slowly better.
        let jumped = sum / all;
        self.jumps += (jumped - self.jumps) * if jumped > self.jumps { 0.4 } else { 0.2 };
        for n in 0..8 {
            let gain = self.off[n] / (self.off[n] + unsure[n] + 1e-9);
            self.on[n / 2][n % 2] += gain * apart[n];
            self.slides[n / 2][n % 2] += 0.5 * gain * gain / (2.0 - gain) * apart[n];
            self.off[n] = (1.0 - gain) * self.off[n] + 0.02;
        }
        self.since = 0;
    }
}

/// Follows a flat surface, one picture after the other (forwards or backwards in time).
pub struct PlaneTracker {
    corners: Quad,
    references: Vec<Reference>,
    /// The one it is compared with.
    with: usize,
    /// From the first picture to the last one, and how it went from the one before.
    pose: Warp,
    going: Warp,
    /// Pictures since it was last seen.
    lost: u32,
    last: Option<Gray>,
    held: Held,
    trust: Trust,
    /// Where its corners were in the pictures where all of it is seen (heights of the picture), one in so many, and
    /// what that says it is.
    whole: Vec<Quad>,
    every: u32,
    since: u32,
    solid: Option<Solid>,
    /// Which way it looks, and how that changes from a picture to the next.
    looks: Option<[f64; 3]>,
    turning: [f64; 3],
    /// Where its edges alone say it is, followed by themselves: in the last pictures.
    edges: Vec<Warp>,
    /// What is on it goes its own way: a film. Only its edges tell where it is.
    plays: bool,
    /// What is around it.
    company: Option<Box<Company>>,
    /// It is what is around that surface: where that one was in the first picture.
    hole: Option<Quad>,
}

/// The part of the surface at `corners` that is in a picture, and that nothing hides there.
fn shared(corners: &Quad, seen: Option<Seen>, (w, h): (usize, usize)) -> f64 {
    const SIDE: usize = 16;
    let Some(on) = Warp::onto(corners) else { return 0.0 };
    let place = |k: usize| on.apply([k % SIDE, k / SIDE].map(|v| (v as f64 + 0.5) / SIDE as f64));
    let shows = |p: [f64; 2]| p[0] > 0.0 && p[1] > 0.0 && p[0] < w as f64 && p[1] < h as f64 && seen.is_none_or(|seen| seen(p));
    (0..SIDE * SIDE).filter_map(place).filter(|p| shows(*p)).count() as f64 / (SIDE * SIDE) as f64
}

/// What `seen` says of the surface at `corners`: on its edges, what is right inside of them tells.
fn inside_of<'a>(corners: &Quad, seen: Seen<'a>) -> Option<impl Fn([f64; 2]) -> bool + use<'a>> {
    let on = Warp::onto(corners)?;
    let back = on.inverse()?;
    Some(move |p: [f64; 2]| back.apply(p).and_then(|q| on.apply(q.map(|v| v.clamp(0.02, 0.98)))).is_some_and(seen))
}

/// Tells what is out of `q`, and not right beside it.
fn out_of(q: &Quad) -> impl Fn([f64; 2]) -> bool + use<> {
    const BESIDE: f64 = 0.04;
    let back = Warp::onto(q).and_then(|on| on.inverse());
    move |p| !back.and_then(|b| b.apply(p)).is_some_and(|p| p.iter().all(|v| (-BESIDE..=1.0 + BESIDE).contains(v)))
}

impl PlaneTracker {
    /// The surface whose corners are at `corners` in `picture` (pixels, the middle of the first one at 0).
    /// `None`: there is nothing to follow there. `seen`: whether the surface is seen at a place inside of it, and not
    /// something in front.
    pub fn new(picture: Gray, corners: Quad, seen: Option<Seen>) -> Option<PlaneTracker> {
        if !is_flat(&corners) {
            return None;
        }
        let halvings = Halvings::smooth(picture);
        let halvings_size = halvings.size();
        let whole = vec![corners.map(|c| in_heights(c, halvings_size))];
        let shown = seen.and_then(|seen| inside_of(&corners, seen));
        let first = Reference::new(&halvings, (corners, true), Warp::IDENTITY, &|p| shown.as_ref().is_none_or(|shown| shown(p)))?;
        let first = Reference { share: shared(&corners, seen, halvings_size), ..first };
        let company = Company::new(&halvings, &corners).map(Box::new);
        let mut t = PlaneTracker::on(first)?;
        (t.company, t.solid, t.whole, t.last) = (company, Solid::of(whole.iter().copied()), whole, Some(halvings.into_base()));
        t.looks = t.facing(halvings_size);
        Some(t)
    }

    fn on(first: Reference) -> Option<PlaneTracker> {
        let counts: f32 = first.looks[0].squares.iter().map(|s| s.counts).sum();
        (counts > 0.0).then(|| PlaneTracker { corners: first.corners, with: 0, pose: Warp::IDENTITY, going: Warp::IDENTITY, lost: 0, last: None, held: Held::default(), trust: Trust { parts: vec![1.0; Trust::SIDE * (Trust::SIDE + 4)], frame: 1.0, beside: if first.looks[0].edges > 1.0 { 0.0 } else { Trust::BESIDE } }, solid: None, whole: Vec::new(), every: 1, since: 0, looks: None, turning: [0.0; 3], edges: Vec::new(), plays: false, company: None, hole: None, references: vec![first] })
    }

    /// What is around the surface at `hole`, as far as `corners`.
    fn around(picture: &Halvings, corners: Quad, hole: Quad) -> Option<PlaneTracker> {
        let first = Reference::new(picture, (corners, false), Warp::IDENTITY, &out_of(&hole))?;
        PlaneTracker::on(first).map(|t| PlaneTracker { hole: Some(hole), ..t })
    }

    /// The surface in the next picture: how it was brought there from the first one (pixels). `None`: it is
    /// not seen. `seen`: where something in front does not hide it, when that is known.
    pub fn push(&mut self, picture: Gray, seen: Option<Seen>) -> Option<Warp> {
        /// How well what is around it has to tell its place, in heights of the picture.
        const KNOWN: f64 = 0.02;
        /// How far from what it says ([`Told::apart`]) the surface may be found, half hidden.
        const FAR: f64 = 3.0;
        if self.plays {
            self.edges.clear();
        }
        let halvings = Halvings::smooth(picture);
        let (w, h) = halvings.size();
        let about = self.company.as_mut().and_then(|c| c.expected(&halvings));
        let expected = about.filter(|t| t.off((w, h)) < KNOWN * h as f64);
        // Far from there, what little of it is seen may be anything that looks like it.
        let corners = self.corners;
        let far = |f: &Found| about.zip(f.pose.quad(&corners)).is_some_and(|(t, q)| t.apart(&q) > FAR);
        let found = self.look(&halvings, expected.as_ref(), seen);
        let found = found.filter(|f| f.held.is_sure() || !far(f));
        if let (Some(company), Some(found)) = (self.company.as_mut(), found.as_ref().filter(|f| f.held.squares > 0)) {
            company.check(&found.told, found.held.is_sure());
        }
        self.take(&halvings, found.as_ref(), seen);
        if found.is_none() {
            // It goes with what the camera does.
            let was = self.last.take().map(Pyramid::new);
            let moved = was.and_then(|was| between(&was, &Pyramid::new(halvings.base().clone()), Motion::IDENTITY));
            if let Some(m) = moved {
                let (sin, cos) = f64::from(m.angle).to_radians().sin_cos();
                let k = f64::from(m.scale);
                let carried = self.pose.then(&Warp([k * cos, -k * sin, f64::from(m.x), k * sin, k * cos, f64::from(m.y), 0.0, 0.0, 1.0]));
                if carried.quad(&self.corners).is_some_and(|q| q.iter().all(|c| c[0].abs() < 8.0 * w as f64 && c[1].abs() < 8.0 * h as f64)) {
                    self.pose = carried;
                }
            }
        }
        self.last = Some(halvings.into_base());
        found.map(|_| self.pose)
    }

    /// Takes in where it was `found` in `picture`.
    fn take(&mut self, picture: &Halvings, found: Option<&Found>, seen: Option<Seen>) {
        self.held = found.map(|f| f.held).unwrap_or_default();
        let Some(&Found { pose, held, .. }) = found else {
            self.going = Warp::IDENTITY;
            (self.looks, self.turning) = (None, [0.0; 3]);
            self.lost += 1;
            return;
        };
        self.going = if self.lost == 0 { self.went(&pose, picture.size()) } else { Warp::IDENTITY };
        (self.pose, self.lost) = (pose, 0);
        // Only what is around it says where it is: there is nothing to learn from it.
        if held.squares > 0 {
            self.age(picture, (held, found.map_or(f64::MAX, |f| f.told.off(picture.size()))), seen);
            self.learn(held, picture.size());
        }
        self.turn(picture.size());
    }

    /// What it is in reality, once more of it was seen.
    fn learn(&mut self, held: Held, (w, h): (usize, usize)) {
        /// Pictures it is learned from, at most.
        const MOST: usize = 80;
        self.since += 1;
        let Some(q) = self.pose.quad(&self.corners).filter(|_| self.since >= self.every && held.edges > 0.85) else { return };
        if q.iter().any(|c| c[0] < 2.0 || c[1] < 2.0 || c[0] > w as f64 - 3.0 || c[1] > h as f64 - 3.0) {
            return;
        }
        self.since = 0;
        self.whole.push(q.map(|c| in_heights(c, (w, h))));
        if self.whole.len() > MOST {
            let mut k = 0;
            self.whole.retain(|_| { k += 1; k % 2 == 1 });
            self.every *= 2;
        }
        self.solid = Solid::of(self.whole.iter().copied());
    }

    /// Which way it looks where it was just found.
    fn facing(&self, size: (usize, usize)) -> Option<[f64; 3]> {
        let q = self.pose.quad(&self.corners)?.map(|c| in_heights(c, size));
        self.solid?.normal(Solid::sides(&q)?)
    }

    /// Takes in how it turned since the picture before.
    fn turn(&mut self, size: (usize, usize)) {
        let now = self.facing(size);
        if let (Some(was), Some(now)) = (self.looks, now) {
            let out = self.pose.quad(&self.corners).is_none_or(|q| q.iter().any(|c| c[0] < 0.0 || c[1] < 0.0 || c[0] > size.0 as f64 - 1.0 || c[1] > size.1 as f64 - 1.0));
            // What is not seen of it stops little by little.
            let keep = if out { 0.95 } else { 1.0 };
            self.turning = std::array::from_fn(|i| keep * (self.turning[i] + 0.35 * (now[i] - was[i] - self.turning[i])));
        }
        self.looks = now;
    }

    /// Which way it should look in the next picture.
    fn toward(&self) -> Option<[f64; 3]> {
        let n: [f64; 3] = { let was = self.looks?; std::array::from_fn(|i| was[i] + self.turning[i]) };
        let long = n.iter().map(|v| v * v).sum::<f64>().sqrt();
        Some(n.map(|v| v / long.max(1e-9)))
    }

    /// How it went to `pose`, as a whole: in perspective, what is out of the picture would go farther and
    /// farther off.
    fn went(&self, pose: &Warp, (w, h): (usize, usize)) -> Warp {
        let of = || {
            let was = self.pose.quad(&self.corners)?;
            // Around what of it is in the picture.
            let middle = [(0, w), (1, h)].map(|(k, most)| was.iter().map(|c| c[k].clamp(0.0, most as f64)).sum::<f64>() / 4.0);
            let step = self.pose.inverse()?.then(pose);
            let (to, [[a, b], [c, d]]) = (step.apply(middle)?, step.slopes(middle)?);
            let (c, s) = (0.5 * (a + d), 0.5 * (c - b));
            Some(Warp([c, -s, to[0] - c * middle[0] + s * middle[1], s, c, to[1] - s * middle[0] - c * middle[1], 0.0, 0.0, 1.0]))
        };
        of().unwrap_or(Warp::IDENTITY)
    }

    /// Where it is in `picture`; `around`: where what is around it says it is.
    fn look(&mut self, picture: &Halvings, around: Option<&Told>, shown: Option<Seen>) -> Option<Found> {
        /// How far it may go from a picture to the next, in heights of the picture, and when it is lost.
        const NEAR: f64 = 0.07;
        const WIDE: f64 = 0.25;
        /// How far from what is around it says ([`Told::apart`]) it may be found, half hidden.
        const FAR: f64 = 3.0;
        let mut seen = Vec::new();
        let eye = Eye { picture, trust: &self.trust, solid: self.solid.as_ref().zip(self.toward()), seen: shown };
        let h = picture.size().1 as f64;
        let expected = self.pose.then(&self.going);
        let enough = if self.lost == 0 { ENOUGH } else { AGAIN };
        let order = std::iter::once(self.with).chain((0..self.references.len()).rev().filter(|k| *k != self.with));
        let pose_of = |k: usize, set: &Set| self.references[k].from_first.then(&set.at);
        let mut best: Option<(Set, usize)> = None;
        // Where it should be first; elsewhere only when it looks clearly more like it there.
        let around = around.and_then(|told| Some((told, Warp::between(&self.corners, &told.corners)?)));
        let mut there: Option<(Set, usize)> = None;
        if let Some((told, to)) = &around {
            for k in order.clone().take(2) {
                let r = &self.references[k];
                let Some(set) = r.from_first.inverse().and_then(|back| r.find(&eye, back.then(to), Some(told), &mut seen)) else { continue };
                if there.as_ref().is_none_or(|b| set.held.worth() > 1.05 * b.0.held.worth()) {
                    there = Some((set, k));
                }
            }
            there = there.filter(|(set, k)| set.held.is_it(ENOUGH) && self.goes(&pose_of(*k, set)));
        }
        let sure = there.as_ref().is_some_and(|t| t.0.held.is_sure());
        for k in order.take(if sure { 0 } else if self.lost == 0 { 2 } else { 3 }) {
            let r = &self.references[k];
            let Some(back) = r.from_first.inverse() else { continue };
            let should = back.then(&expected);
            let reach = if self.lost == 0 { NEAR } else { (NEAR * f64::from(self.lost + 1)).min(WIDE) };
            for (near, _) in r.search(&eye, &should, reach * h, &mut seen) {
                let Some(set) = r.find(&eye, near, None, &mut seen) else { continue };
                if set.held.is_it(enough) && self.goes(&pose_of(k, &set)) && best.as_ref().is_none_or(|b| set.held.worth() > b.0.held.worth()) {
                    best = Some((set, k));
                }
                if set.held.is_it(0.8) {
                    break;
                }
            }
            if best.is_some() {
                break;
            }
        }
        if let Some((told, to)) = around {
            let least = there.as_ref().map_or(0.0, |t| t.0.held.worth());
            // Far from there, what little of it is seen may be anything that looks like it.
            let far = |set: &Set, k: usize| pose_of(k, set).quad(&self.corners).is_none_or(|q| told.apart(&q) > FAR);
            best = best.filter(|(set, k)| set.held.worth() > 1.25 * least + 0.1 && (set.held.is_sure() || !far(set, *k))).or(there);
            if best.is_none() {
                // Nothing of it is seen: where it has to be.
                return Some(Found { pose: to, held: Held::default(), told: *told });
            }
        }
        let (mut set, k) = best?;
        let r = &self.references[k];
        if let Some(hole) = &self.hole {
            self.with = k;
            return Some(Found { pose: r.from_first.then(&set.at), held: set.held, told: r.told(&set, hole)? });
        }
        let back = r.from_first.inverse()?;
        let alone = Trust { beside: self.trust.beside, ..self.trust.edges(&set.held) };
        let edges_only = Eye { trust: &alone, ..eye };
        // Where its edges are not: what is on it went its own way, a film on a screen. Its edges alone, then.
        if self.lost == 0 && set.held.edges < 0.85 && around.is_none() {
            for (near, _) in r.search(&edges_only, &back.then(&expected), NEAR * h, &mut seen) {
                if let Some(again) = r.find(&edges_only, near, None, &mut seen)
                    && again.held.edges > (set.held.edges + 0.2).max(0.8) && self.goes(&r.from_first.then(&again.at))
                {
                    set = again;
                }
            }
        }
        if set.held.edges < 0.95 && around.is_none()
            && let Some(look) = r.worth(1.0).last()
            && let Some(near) = r.edged(&eye, look, &set.at, &mut seen)
            && let Some(again) = r.settle(&eye, look, near, (Free::All, &near, None), &mut seen)
            && again.held.same > set.held.same + 0.03 && again.held.edges > set.held.edges + 0.08 && self.goes(&r.from_first.then(&again.at))
        {
            set = again;
        }
        if set.held.outer < 0.95
            && let Some(look) = set.at.growth(r.middle).and_then(|g| r.worth(g).last())
            && let Some(near) = r.lined(&eye, look, &set.at, around.map(|a| a.0), &mut seen)
            && let Some(again) = r.settle(&eye, look, near, (Free::All, &near, around.map(|a| a.0)), &mut seen)
            && again.held.outer > set.held.outer + 0.03 && again.held.same > set.held.same - 0.05 && self.goes(&r.from_first.then(&again.at))
        {
            set = again;
        }
        let told = r.told(&set, &self.corners)?;
        let pose = r.from_first.then(&set.at);
        self.with = k;
        let alone = self.alone(picture, shown, &set, around.map(|a| a.0));
        if let Some((pose, held, told)) = alone {
            self.plays = true;
            return Some(Found { pose, held: Held { there: set.held.there, ..held }, told });
        }
        Some(Found { pose, held: set.held, told })
    }

    /// What is on it may slide little by little: a film that pans. Its edges, followed by themselves, then go away from
    /// what is found with all of it (`set`), and what is on it is no longer there. Where they are, once that is sure.
    fn alone(&mut self, picture: &Halvings, shown: Option<Seen>, set: &Set, around: Option<&Told>) -> Option<(Warp, Held, Told)> {
        /// Pictures kept.
        const KEPT: usize = 24;
        let was = self.edges.last().copied();
        if self.plays || set.held.edges < 0.4 || self.lost > 0 {
            self.edges.clear();
            return None;
        }
        if self.edges.len() >= KEPT {
            self.edges.remove(0);
        }
        let r = &self.references[self.with];
        let back = r.from_first.inverse()?;
        let pose = r.from_first.then(&set.at);
        // They go as the whole of it did.
        let near = was.and_then(|e| Some(e.then(&self.pose.inverse()?).then(&pose))).unwrap_or(pose);
        let near = back.then(&near);
        let trust = Trust { beside: self.trust.beside, ..self.trust.edges(&set.held) };
        let eye = Eye { picture, trust: &trust, solid: None, seen: shown };
        let mut seen = Vec::new();
        let look = near.growth(r.middle).and_then(|g| r.worth(g).last())?;
        let found = r.settle(&eye, look, near, (Free::All, &near, around), &mut seen)?;
        let edges = r.from_first.then(&found.at);
        let all = Trust { parts: vec![1.0; self.trust.parts.len()], frame: 1.0, beside: 0.0 };
        let whole = Eye { trust: &all, ..eye };
        look.read(picture, &found.at, &mut seen);
        let there = look.held(&whole, &found.at, &seen);
        look.read(picture, &set.at, &mut seen);
        let here = look.held(&whole, &set.at, &seen);
        let (a, b) = (edges.quad(&self.corners)?, pose.quad(&self.corners)?);
        let told = r.told(&found, &self.corners)?;
        let apart = (0..4).map(|k| far(a[k], b[k])).fold(0.0, f64::max);
        self.edges.push(edges);
        // They are elsewhere for sure, and what is on it went with the rest.
        let goes = apart > 1.5 && told.apart(&b) > 1.5 && there.outer > 0.6 && there.outer > here.outer - 0.1 && here.on > there.on + 0.2;
        goes.then_some((edges, found.held, told))
    }

    /// Whether the surface may have come to `pose` since it was last seen.
    fn goes(&self, pose: &Warp) -> bool {
        let (Some(was), Some(now)) = (self.pose.quad(&self.corners), pose.quad(&self.corners)) else { return false };
        let (a, b) = (rveg_core::plane::area(&was), rveg_core::plane::area(&now));
        let most = 1.6 + 0.1 * f64::from(self.lost.min(20));
        // Its shape changes little from a picture to the next, wherever it goes and however it turns.
        let most_shape = 0.1 + 0.02 * f64::from(self.lost.min(15));
        a * b > 0.0 && is_flat(&now) && (1.0 / most..most).contains(&(b / a).sqrt()) && reshaped(&was, &now) < most_shape
    }

    /// Goes back to an earlier reference when it will do, or takes a new one.
    fn age(&mut self, picture: &Halvings, (held, off): (Held, f64), shown: Option<Seen>) {
        /// How much more of it has to be seen to take another reference, and how well it has to be known where it is, in
        /// heights of the picture.
        const LESS: f64 = 0.12;
        const KNOWN: f64 = 0.001;
        self.believe(picture, held, shown);
        let mut seen = Vec::new();
        let eye = Eye { picture, trust: &self.trust, solid: self.solid.as_ref().zip(self.facing(picture.size())), seen: shown };
        // What is seen of it now, and what was in the picture it is compared with.
        let share = if self.hole.is_some() { 1.0 } else { self.pose.quad(&self.corners).map_or(0.0, |q| shared(&q, shown, picture.size())) };
        let known = self.references[self.with].share;
        // The first one that it still looks like, unless too much of it was hidden there.
        for k in 0..self.with {
            let r = &self.references[k];
            if r.share + LESS < known.min(share) {
                continue;
            }
            let Some(near) = r.from_first.inverse().map(|back| back.then(&self.pose)) else { continue };
            let Some(look) = near.growth(r.middle).and_then(|g| r.worth(g).last()) else { continue };
            let set = r.settle(&eye, look, near, (Free::All, &near, None), &mut seen);
            if let Some(set) = set.filter(|s| s.held.like >= AGED + 0.03 && s.held.is_it(0.6) && (self.hole.is_none() || s.held.there > 0.6)) {
                let pose = r.from_first.then(&set.at);
                if self.goes(&pose) {
                    (self.pose, self.with) = (pose, k);
                    return;
                }
            }
        }
        let Some(now) = self.pose.quad(&self.corners) else { return };
        // It has changed as a whole: what hides a part of it leaves the rest as it was. What is around is seen little by little.
        // So is the surface, when something was in front of it: once where it is is well known.
        let more = if self.hole.is_some() { held.there < 0.5 } else { share > known + LESS && off < KNOWN * picture.size().1 as f64 };
        if (held.like >= AGED && !more) || held.same < 0.5 {
            return;
        }
        let shows = self.shows(picture);
        let out = self.hole.and_then(|hole| self.pose.quad(&hole)).map(|q| out_of(&q));
        let clear = shown.and_then(|seen| inside_of(&now, seen));
        let shown = |p: [f64; 2]| clear.as_ref().is_none_or(|clear| clear(p)) && shows.iter().min_by(|a, b| far(a.0, p).total_cmp(&far(b.0, p))).is_none_or(|s| s.1);
        if let Some(r) = Reference::new(picture, (now, self.hole.is_none()), self.pose, &|p| out.as_ref().is_none_or(|out| out(p)) && shown(p)) {
            if self.references.len() >= REFERENCES {
                self.references.remove(1);
            }
            self.references.push(Reference { share, ..r });
            self.with = self.references.len() - 1;
        }
    }

    /// Which of its parts go with it in this picture.
    fn believe(&mut self, picture: &Halvings, held: Held, shown: Option<Seen>) {
        if self.plays {
            self.trust = self.trust.edges(&held);
        }
        let mut all = vec![(0.0f32, 0.0f32); self.trust.parts.len()];
        self.squares(picture, shown, |s, like| {
            if s.edge.is_none() && s.counts > 0.0 {
                let (sum, n) = &mut all[s.place];
                (*sum, *n) = (*sum + if like >= SAME { 1.0 } else { 0.0 }, *n + 1.0);
            }
        });
        let from = if self.plays { Trust::SIDE * Trust::SIDE } else { 0 };
        for (t, (sum, n)) in self.trust.parts.iter_mut().zip(all).skip(from).filter(|(_, a)| a.1 > 0.0) {
            *t += Trust::PACE * (sum / n - *t);
        }
    }

    /// Tells `each` how much each square of the surface looks like itself in this picture, where it was just found.
    fn squares(&self, picture: &Halvings, shown: Option<Seen>, mut each: impl FnMut(&Square, f32)) {
        let r = &self.references[self.with];
        let found = r.from_first.inverse().and_then(|back| {
            let to = back.then(&self.pose);
            let grown = to.growth(r.middle)?;
            Some((to, r.worth(grown).last()?))
        });
        if let Some((to, look)) = found {
            let mut seen = Vec::new();
            look.read(picture, &to, &mut seen);
            let eye = Eye { picture, trust: &self.trust, solid: None, seen: shown };
            look.squares.iter().filter(|s| !eye.is_hidden(s, &to)).filter_map(|s| Some((s, look.compared(s, &seen)?.3))).for_each(|(s, like)| each(s, like));
        }
    }

    /// The squares of the surface in this picture, where it was just found, and whether each shows it.
    fn shows(&self, picture: &Halvings) -> Vec<([f64; 2], bool)> {
        let Some(to) = self.references[self.with].from_first.inverse().map(|back| back.then(&self.pose)) else { return Vec::new() };
        let mut all = Vec::new();
        self.squares(picture, None, |s, like| {
            if s.contrast > 0.008 && let Some(at) = to.apply(s.middle) {
                all.push((at, like > 0.5));
            }
        });
        all
    }

    /// Where its corners were in the last pictures, this one included, when it was just found that they were not where they
    /// were said to be: a film on it brought them along.
    pub fn amended(&self) -> Vec<Option<Quad>> {
        if self.plays { self.edges.iter().map(|e| e.quad(&self.corners)).collect() } else { Vec::new() }
    }

    /// Where its corners are, or should be when it is not seen.
    pub fn corners(&self) -> Option<Quad> {
        self.pose.quad(&self.corners)
    }
}

/// How far the corners `b` are from being `a` moved, turned and grown as a whole, of its size.
fn reshaped(a: &Quad, b: &Quad) -> f64 {
    let middle = |q: &Quad| [0, 1].map(|k| q.iter().map(|c| c[k]).sum::<f64>() / 4.0);
    let (ma, mb) = (middle(a), middle(b));
    let pairs = || a.iter().zip(b).map(|(p, q)| ([p[0] - ma[0], p[1] - ma[1]], [q[0] - mb[0], q[1] - mb[1]]));
    let (dot, cross, norm) = pairs().fold((0.0, 0.0, 1e-12), |(d, c, n), (p, q)| (d + p[0] * q[0] + p[1] * q[1], c + p[0] * q[1] - p[1] * q[0], n + p[0] * p[0] + p[1] * p[1]));
    let (c, s) = (dot / norm, cross / norm);
    let off = pairs().map(|(p, q)| far([c * p[0] - s * p[1], s * p[0] + c * p[1]], q)).fold(0.0, f64::max);
    off / (norm.sqrt() * c.hypot(s)).max(1e-9)
}

// ---------------------------------------------------------------------------------------------
// The corners of what is seen

/// The four corners of a flat surface whose outline is `line` (pixels), and how well it is one (0 to 1): the
/// edges go through the sides of the outline, and meet where the corners would be if they were not round.
pub fn corners_of(line: &[[f64; 2]]) -> Option<(Quad, f64)> {
    let mut hull = hull(line);
    if hull.len() < 4 {
        return None;
    }
    // Its sides are taken away one by one: each time, the one whose neighbours meet the nearest beyond it.
    while hull.len() > 4 {
        let n = hull.len();
        let beyond = |i: usize| {
            let (a, b, c, d) = (hull[(i + n - 1) % n], hull[i], hull[(i + 1) % n], hull[(i + 2) % n]);
            let m = meet([a, b], [d, c])?;
            let more = ((b[0] - m[0]) * (c[1] - m[1]) - (b[1] - m[1]) * (c[0] - m[0])).abs();
            // They meet on the other side when they part from each other.
            let past = |from: [f64; 2], to: [f64; 2]| ((m[0] - to[0]) * (to[0] - from[0]) + (m[1] - to[1]) * (to[1] - from[1])) / far(from, to).max(1e-9) > -1e-3;
            let ahead = past(a, b) && past(d, c);
            ahead.then_some((i, m, more))
        };
        let (i, m, _) = (0..n).filter_map(beyond).min_by(|a, b| a.2.total_cmp(&b.2))?;
        hull[i] = m;
        hull.remove((i + 1) % n);
    }
    let mut q: Quad = [hull[0], hull[1], hull[2], hull[3]];
    // Each edge where most of its side is, without its ends.
    for _ in 0..3 {
        let lines: [Option<[[f64; 2]; 2]>; 4] = std::array::from_fn(|k| {
            let (a, b) = (q[k], q[(k + 1) % 4]);
            let (long, along) = (far(a, b), [(b[0] - a[0]) / far(a, b), (b[1] - a[1]) / far(a, b)]);
            let off = |p: &[f64; 2]| { let d = [p[0] - a[0], p[1] - a[1]]; (d[0] * along[0] + d[1] * along[1], d[0] * along[1] - d[1] * along[0]) };
            let near: Vec<([f64; 2], f64)> = line.iter().filter(|p| { let (t, d) = off(p); t > 0.15 * long && t < 0.85 * long && d.abs() < 0.07 * long.min(far(b, q[(k + 2) % 4])) }).map(|p| (*p, 1.0)).collect();
            straight(near)
        });
        q = crossed(&lines).unwrap_or(q);
    }
    let q = in_order(q)?;
    // How far the outline is from these edges, on average.
    let beside = |p: [f64; 2]| (0..4).map(|k| {
        let (a, b) = (q[k], q[(k + 1) % 4]);
        let d = [b[0] - a[0], b[1] - a[1]];
        let t = (((p[0] - a[0]) * d[0] + (p[1] - a[1]) * d[1]) / (d[0] * d[0] + d[1] * d[1]).max(1e-12)).clamp(0.0, 1.0);
        far(p, [a[0] + t * d[0], a[1] + t * d[1]])
    }).fold(f64::MAX, f64::min);
    let (mut off, mut long) = (0.0, 1e-9);
    for i in 0..line.len() {
        let l = far(line[i], line[(i + 1) % line.len()]);
        (off, long) = (off + l * beside(line[i]), long + l);
    }
    let size = (0.5 * rveg_core::plane::area(&q).abs()).sqrt().max(1e-9);
    Some((q, (1.0 - 8.0 * off / long / size).max(0.0)))
}

/// The same corners, each edge brought on the one of `picture` right beside it (pixels).
pub fn sharpened(picture: &Gray, q: &Quad) -> Quad {
    /// Places looked at along an edge.
    const PLACES: usize = 48;
    let (w, h) = (picture.width, picture.height);
    let light = |p: [f64; 2]| crate::tracking::sample(&picture.data, w, h, p[0] as f32, p[1] as f32);
    let size = (0.5 * rveg_core::plane::area(q).abs()).sqrt();
    let reach = (0.012 * size).clamp(2.5, 10.0);
    let mut now = *q;
    for _ in 0..2 {
        let lines: [Option<[[f64; 2]; 2]>; 4] = std::array::from_fn(|k| {
            let (a, b) = (now[k], now[(k + 1) % 4]);
            let long = far(a, b).max(1e-6);
            let out = [(b[1] - a[1]) / long, (a[0] - b[0]) / long];
            let found: Vec<([f64; 2], f64)> = (0..PLACES).filter_map(|i| {
                let t = 0.1 + 0.8 * (i as f64 + 0.5) / PLACES as f64;
                let p = [a[0] + t * (b[0] - a[0]), a[1] + t * (b[1] - a[1])];
                let at = |d: f64| [p[0] + d * out[0], p[1] + d * out[1]];
                let n = (reach / 0.5).round() as i32;
                // How much the light changes across there, the nearer the better.
                let edge = |j: i32| f64::from(light(at(f64::from(j) * 0.5 + 1.0)) - light(at(f64::from(j) * 0.5 - 1.0))).abs();
                let worth = |j: i32| edge(j) * (-(f64::from(j) * 0.5 / reach).powi(2)).exp();
                let inside = at(-reach);
                if inside[0] < 2.0 || inside[1] < 2.0 || inside[0] > w as f64 - 3.0 || inside[1] > h as f64 - 3.0 {
                    return None;
                }
                let j = (-n..=n).max_by(|a, b| worth(*a).total_cmp(&worth(*b)))?;
                let (l, m, r) = (edge(j - 1), edge(j), edge(j + 1));
                let between = (0.5 * (l - r) / (l - 2.0 * m + r).min(-1e-6)).clamp(-0.5, 0.5);
                (m > 0.02).then(|| (at((f64::from(j) + between) * 0.5), m.min(0.3)))
            }).collect();
            if found.len() < PLACES / 3 { Some([a, b]) } else { straight(found) }
        });
        match crossed(&lines).filter(|to| is_flat(to) && (0..4).all(|k| far(to[k], q[k]) < 3.0 * reach)) {
            Some(to) => now = to,
            None => return *q,
        }
    }
    now
}

/// The edges right inside those of `q` (pixels of `picture`): a screen in its frame, a picture in its border.
/// `None`: there are none all around.
pub fn framed(picture: &Gray, q: &Quad) -> Option<Quad> {
    /// Places looked at along an edge, and how deep the frame is at most, in parts of the surface.
    const PLACES: usize = 48;
    const DEEP: f64 = 0.16;
    /// The light changes by this across an edge, at least.
    const SEEN: f64 = 0.03;
    let lines: [Option<[[f64; 2]; 2]>; 4] = std::array::from_fn(|k| {
        let on = Warp::onto(&std::array::from_fn(|i| q[(i + k) % 4]))?;
        let long = far(on.apply([0.5, 0.0])?, on.apply([0.5, 1.0])?);
        let n = (DEEP * long).ceil().min(400.0) as usize;
        // The light at each place, from the edge inwards.
        let rows: Vec<Vec<f64>> = (0..PLACES).filter_map(|i| {
            let t = 0.12 + 0.76 * (i as f64 + 0.5) / PLACES as f64;
            (0..n + 3).map(|j| {
                let p = on.apply([t, (j as f64 - 1.5) / long])?;
                let seen = (0.0..=picture.width as f64 - 1.0).contains(&p[0]) && (0.0..=picture.height as f64 - 1.0).contains(&p[1]);
                seen.then(|| f64::from(crate::tracking::sample(&picture.data, picture.width, picture.height, p[0] as f32, p[1] as f32)))
            }).collect()
        }).collect();
        if rows.len() < PLACES / 2 {
            return None;
        }
        // How much it changes there, and for how many of them alike.
        let edge: Vec<f64> = (0..n).map(|j| {
            let mut all: Vec<f64> = rows.iter().map(|r| r[j + 3] - r[j]).collect();
            all.sort_by(f64::total_cmp);
            let usual = all[all.len() / 2];
            let alike = all.iter().filter(|v| **v * usual > 0.3 * usual * usual).count();
            if alike as f64 > 0.72 * all.len() as f64 { usual.abs() } else { 0.0 }
        }).collect();
        // Beyond the edge itself, which is not that sharp.
        let first = (0.01 * long).max(3.0).ceil() as usize;
        let most = edge.iter().skip(first).copied().fold(SEEN, f64::max);
        let top = |j: usize| edge[j] > 0.5 * most && edge[j] >= SEEN && edge[j] >= edge[j - 1] && edge.get(j + 1).is_none_or(|v| *v <= edge[j]);
        let deep = (first..n).find(|j| top(*j))? as f64 / long;
        Some([on.apply([0.1, deep])?, on.apply([0.9, deep])?])
    });
    let inside = crossed(&lines).filter(is_flat)?;
    Some(sharpened(picture, &inside))
}

/// How round the corners of the surface at `q` (pixels of `picture`) are, `wide` times wider than high: 0 for a sign, 1 when
/// its shortest side is half a circle. Only what is clear, and the same for three of them, counts.
pub fn rounded(picture: &Gray, q: &Quad, wide: f64) -> f64 {
    let Some(onto) = Warp::onto(q) else { return 0.0 };
    let (w, h) = (picture.width as f64, picture.height as f64);
    // Places are counted in halves of its shortest side, from each corner inwards.
    let half = 0.5 * wide.min(1.0);
    let light = |k: usize, s: f64, t: f64| {
        let ([u, v], [s, t]) = (SQUARE[k], [s * half / wide, t * half]);
        let p = onto.apply([if u > 0.5 { u - s } else { u + s }, if v > 0.5 { v - t } else { v + t }])?;
        let there = p[0] >= 0.0 && p[1] >= 0.0 && p[0] <= w - 1.0 && p[1] <= h - 1.0;
        there.then(|| f64::from(crate::tracking::sample(&picture.data, picture.width, picture.height, p[0] as f32, p[1] as f32)))
    };
    let long = half * (0..4).map(|k| far(q[k], q[(k + 1) % 4]) / if k % 2 == 0 { wide } else { 1.0 }).fold(f64::MAX, f64::min);
    if long < 12.0 {
        return 0.0;
    }
    // `None`: it does not tell.
    let corner = |k: usize| -> Option<f64> {
        const SIDE: usize = 40;
        // The light on both sides of its two edges, away from the corner.
        let beside = |off: f64| {
            let along = (0..24).map(|i| 0.55 + 0.4 * f64::from(i) / 24.0);
            let mut all: Vec<f64> = along.flat_map(|t| [light(k, off, t), light(k, t, off)]).flatten().collect();
            if all.len() < 24 {
                return None;
            }
            all.sort_by(f64::total_cmp);
            Some((all[all.len() / 2], all[all.len() * 9 / 10] - all[all.len() / 10]))
        };
        let near = (2.0 / long).max(0.03);
        let ((out, out_varies), (inside, in_varies)) = (beside(-near)?, beside(near)?);
        let apart = inside - out;
        if apart.abs() < (1.5 * (out_varies + in_varies)).max(0.06) {
            return None;
        }
        // How much each place there is what is around the surface: 1, or the surface: 0.
        let at = |k: usize| (k as f64 + 0.5) / SIDE as f64;
        let seen: Vec<(f64, f64, f64)> = (0..SIDE * SIDE).filter_map(|n| {
            let (s, t) = (at(n % SIDE), at(n / SIDE));
            if s + t > 1.0 { None } else { Some((s, t, ((inside - light(k, s, t)?) / apart).clamp(0.0, 1.0))) }
        }).collect();
        let off = |round: f64| seen.iter().map(|(s, t, v)| {
            // How far in from the circle it is, in pixels.
            let d = if *s < round && *t < round { round - (round - s).hypot(round - t) } else { s.min(*t) };
            (v - (0.5 - d * long).clamp(0.0, 1.0)).powi(2)
        }).sum::<f64>();
        let plain = off(0.0);
        let (round, left) = (1..=50).map(|i| f64::from(i) / 50.0).map(|r| (r, off(r))).min_by(|a, b| a.1.total_cmp(&b.1))?;
        // A circle takes little away from the corner: as much as it should has to be there.
        let corner = 0.2146 * (round * SIDE as f64).powi(2);
        if left < 0.35 * plain && plain > 0.6 * corner { Some(round) } else if plain < 8.0 { Some(0.0) } else { None }
    };
    let mut all: Vec<f64> = (0..4).filter_map(corner).collect();
    all.sort_by(f64::total_cmp);
    let alike = all.windows(3).find(|a| a[2] - a[0] <= 0.04 + 0.25 * a[1]);
    alike.map_or(0.0, |a| a[1])
}

/// The points around all the others, clockwise (y down).
fn hull(points: &[[f64; 2]]) -> Vec<[f64; 2]> {
    let mut all = points.to_vec();
    all.sort_by(|a, b| a[0].total_cmp(&b[0]).then(a[1].total_cmp(&b[1])));
    all.dedup();
    let turn = |a: [f64; 2], b: [f64; 2], c: [f64; 2]| (b[0] - a[0]) * (c[1] - a[1]) - (b[1] - a[1]) * (c[0] - a[0]);
    let half = |points: &mut dyn Iterator<Item = [f64; 2]>| {
        let mut out: Vec<[f64; 2]> = Vec::new();
        for p in points {
            while out.len() >= 2 && turn(out[out.len() - 2], out[out.len() - 1], p) <= 0.0 {
                out.pop();
            }
            out.push(p);
        }
        out.pop();
        out
    };
    let mut out = half(&mut all.iter().copied());
    out.extend(half(&mut all.iter().rev().copied()));
    out
}

/// Where two lines meet.
fn meet([a, b]: [[f64; 2]; 2], [c, d]: [[f64; 2]; 2]) -> Option<[f64; 2]> {
    let (u, v) = ([b[0] - a[0], b[1] - a[1]], [d[0] - c[0], d[1] - c[1]]);
    let det = u[0] * v[1] - u[1] * v[0];
    let t = ((c[0] - a[0]) * v[1] - (c[1] - a[1]) * v[0]) / det;
    (det.abs() > 1e-6 * (u[0].hypot(u[1]) * v[0].hypot(v[1])).max(1e-12)).then(|| [a[0] + t * u[0], a[1] + t * u[1]])
}

/// The straight line that goes through most of these points.
fn straight(points: Vec<([f64; 2], f64)>) -> Option<[[f64; 2]; 2]> {
    if points.len() < 4 {
        return None;
    }
    let mut weights: Vec<f64> = points.iter().map(|p| p.1).collect();
    let mut line = None;
    for _ in 0..8 {
        let total = weights.iter().sum::<f64>().max(1e-12);
        let middle = [0, 1].map(|k| points.iter().zip(&weights).map(|(p, w)| w * p.0[k]).sum::<f64>() / total);
        let (mut xx, mut xy, mut yy) = (0.0, 0.0, 0.0);
        for ((p, _), w) in points.iter().zip(&weights) {
            let d = [p[0] - middle[0], p[1] - middle[1]];
            (xx, xy, yy) = (xx + w * d[0] * d[0], xy + w * d[0] * d[1], yy + w * d[1] * d[1]);
        }
        let (s, c) = (0.5 * (2.0 * xy).atan2(xx - yy)).sin_cos();
        line = Some([middle, [middle[0] + c, middle[1] + s]]);
        let off = |p: [f64; 2]| ((p[0] - middle[0]) * s - (p[1] - middle[1]) * c).abs();
        let mut all: Vec<f64> = points.iter().map(|p| off(p.0)).collect();
        all.sort_by(f64::total_cmp);
        let usual = (2.0 * all[all.len() / 2]).max(0.15);
        weights.iter_mut().zip(&points).for_each(|(w, (p, own))| *w = own / (1.0 + (off(*p) / usual).powi(2)).powi(2));
    }
    line
}

/// The corners where these edges meet.
fn crossed(lines: &[Option<[[f64; 2]; 2]>; 4]) -> Option<Quad> {
    let at = |k: usize| meet(lines[(k + 3) % 4]?, lines[k]?);
    Some([at(0)?, at(1)?, at(2)?, at(3)?])
}

/// These corners clockwise, from the one that is the most at the top left.
pub fn in_order(mut q: Quad) -> Option<Quad> {
    if !is_flat(&q) {
        return None;
    }
    if rveg_core::plane::area(&q) < 0.0 {
        q.reverse();
    }
    let edge = |k: usize, most: bool| q.iter().map(|c| c[k]).fold(if most { f64::MIN } else { f64::MAX }, if most { f64::max } else { f64::min });
    let (left, right, top, low) = (edge(0, false), edge(0, true), edge(1, false), edge(1, true));
    let frame = [[left, top], [right, top], [right, low], [left, low]];
    let off = |by: usize| (0..4).map(|k| far(q[(k + by) % 4], frame[k])).sum::<f64>();
    let by = (0..4).min_by(|a, b| off(*a).total_cmp(&off(*b)))?;
    Some(std::array::from_fn(|k| q[(k + by) % 4]))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// A pattern that is nowhere the same (0..1).
    pub fn noise(x: f64, y: f64) -> f64 {
        let cell = |i: i64, j: i64| {
            let mut n = (i.wrapping_mul(374_761_393) ^ j.wrapping_mul(668_265_263)) as u32;
            n = (n ^ (n >> 13)).wrapping_mul(1_274_126_177);
            f64::from((n ^ (n >> 16)) & 0xffff) / 65535.0
        };
        let (i, j) = (x.floor(), y.floor());
        let s = |t: f64| t * t * (3.0 - 2.0 * t);
        let (fx, fy) = (s(x - i), s(y - j));
        let (i, j) = (i as i64, j as i64);
        let row = |j: i64| cell(i, j) * (1.0 - fx) + cell(i + 1, j) * fx;
        row(j) * (1.0 - fy) + row(j + 1) * fy
    }

    /// Where a surface is from the camera: turned (degrees), and how far.
    #[derive(Clone, Copy, Debug, Default)]
    pub struct Place {
        pub at: [f64; 3],
        pub tilt: f64,
        pub swivel: f64,
        pub roll: f64,
        /// Added to the lens (heights of the picture).
        pub zoom: f64,
    }

    /// The corners of a surface `wide` × 1 at `p`, in heights of the picture from its center.
    pub fn corners(p: &Place, wide: f64) -> Quad {
        const LENS: f64 = 1.4;
        let [(st, ct), (ss, cs), (sr, cr)] = [p.tilt, p.swivel, p.roll].map(|a| a.to_radians().sin_cos());
        SQUARE.map(|[u, v]| {
            let (x, y) = ((u - 0.5) * wide, v - 0.5);
            let (x, y) = (x * cr - y * sr, x * sr + y * cr);
            let (y, z) = (y * ct, y * st);
            let (x, z) = (x * cs + z * ss, z * cs - x * ss);
            let (x, y, z) = (x + p.at[0], y + p.at[1], z + p.at[2]);
            [(LENS + p.zoom) * x / z, (LENS + p.zoom) * y / z]
        })
    }

    pub struct Scene<'a> {
        pub name: &'a str,
        pub size: (usize, usize),
        pub wide: f64,
        pub place: &'a (dyn Fn(f64) -> Place + Sync),
        /// What is on the surface at (u, v), in picture `i`.
        pub drawn: &'a (dyn Fn(f64, f64, f64) -> f64 + Sync),
        /// What is followed of it: the corners, in parts of it.
        pub part: Quad,
        /// It goes on beyond its edges: a part of a wall.
        pub beyond: bool,
        /// What passes over everything: its light at a place of the picture (heights from its center).
        pub over: &'a (dyn Fn(f64, [f64; 2]) -> Option<f64> + Sync),
        /// What the light does there: times, and more.
        pub light: &'a (dyn Fn(f64, [f64; 2]) -> (f64, f64) + Sync),
        /// How long the shutter is open, in pictures.
        pub open: f64,
        pub grain: f64,
    }

    impl Scene<'_> {
        pub fn truth(&self, i: f64) -> Quad {
            let (w, h) = (self.size.0 as f64, self.size.1 as f64);
            let all = corners(&(self.place)(i), self.wide).map(|[x, y]| [x * h + w * 0.5 - 0.5, y * h + h * 0.5 - 0.5]);
            Warp::onto(&all).and_then(|w| w.quad(&self.part)).unwrap()
        }

        pub fn picture(&self, i: i64) -> Gray {
            let (w, h) = self.size;
            let instants = if self.open > 0.0 { 7 } else { 1 };
            let at: Vec<(f64, Option<Warp>, Option<Warp>)> = (0..instants).map(|k| {
                let t = i as f64 + self.open * ((f64::from(k) + 0.5) / f64::from(instants) - 0.5);
                // What is behind is farther: it goes less.
                let p = (self.place)(t);
                let behind = Place { at: [p.at[0] * 2.0, p.at[1] * 2.0, p.at[2] * 2.4 + 2.0], ..p };
                let pixels = |q: Quad| q.map(|[x, y]| [x * h as f64 + w as f64 * 0.5 - 0.5, y * h as f64 + h as f64 * 0.5 - 0.5]);
                (t, Warp::onto(&pixels(corners(&p, self.wide))).and_then(|w| w.inverse()), Warp::onto(&pixels(corners(&behind, 4.0))).and_then(|w| w.inverse()))
            }).collect();
            let seen = |x: f64, y: f64, (t, surface, behind): &(f64, Option<Warp>, Option<Warp>)| {
                let place = [(x + 0.5 - 0.5 * w as f64) / h as f64, (y + 0.5 - 0.5 * h as f64) / h as f64];
                if let Some(v) = (self.over)(*t, place) {
                    return v;
                }
                let on = surface.and_then(|s| s.apply([x, y])).filter(|[u, v]| self.beyond || (0.0..=1.0).contains(u) && (0.0..=1.0).contains(v));
                let light = match (on, behind.and_then(|b| b.apply([x, y]))) {
                    (Some([u, v]), _) => (self.drawn)(u, v, *t),
                    (None, Some([u, v])) => 0.25 + 0.3 * noise(u * 30.0 + 500.0, v * 12.0) + 0.15 * noise(u * 110.0, v * 50.0),
                    _ => 0.3,
                };
                let (k, more) = (self.light)(*t, place);
                light * k + more
            };
            let data = (0..w * h).map(|n| {
                let (x, y) = ((n % w) as f64, (n / w) as f64);
                // Four places in each pixel.
                let sum: f64 = at.iter().enumerate().map(|(k, a)| {
                    if instants == 1 {
                        [[-0.25, -0.25], [0.25, -0.25], [-0.25, 0.25], [0.25, 0.25]].iter().map(|d| seen(x + d[0], y + d[1], a)).sum::<f64>() / 4.0
                    } else {
                        let d = [(k * 3 % 7) as f64 / 7.0 - 0.43, (k * 5 % 7) as f64 / 7.0 - 0.43];
                        seen(x + d[0], y + d[1], a)
                    }
                }).sum();
                let grain = noise(n as f64 * 7.37 + 0.5, i as f64 * 31.7) - 0.5;
                (sum / instants as f64 + self.grain * 2.0 * grain).clamp(0.0, 1.0) as f32
            }).collect();
            Gray { width: w, height: h, data }
        }
    }

    /// A sign: a border, stripes, letters of sorts.
    pub fn sign(u: f64, v: f64, _: f64) -> f64 {
        if !(0.03..0.97).contains(&u) || !(0.04..0.96).contains(&v) {
            return 0.9;
        }
        let letter = noise((u * 14.0).floor() * 3.1, (v * 5.0).floor() * 7.7) > 0.45 && (v * 5.0).fract() > 0.3 && noise(u * 60.0, v * 26.0) > 0.4;
        if letter { 0.15 } else { 0.55 + 0.2 * noise(u * 3.0, v * 3.0) }
    }

    /// A screen that is off, in its frame.
    pub fn screen(u: f64, v: f64, _: f64) -> f64 {
        if (0.02..0.98).contains(&u) && (0.03..0.97).contains(&v) { 0.06 } else { 0.5 }
    }

    /// The same, a film on it.
    fn playing(u: f64, v: f64, i: f64) -> f64 {
        if !((0.02..0.98).contains(&u) && (0.03..0.97).contains(&v)) {
            return 0.04;
        }
        // Another shot every twelve pictures.
        let shot = (i / 12.0).floor();
        0.15 + 0.7 * noise(u * 6.0 + i * 0.12 + shot * 40.0, v * 4.0 + shot * 17.0)
    }

    fn wall(u: f64, v: f64, _: f64) -> f64 {
        0.5 + 0.05 * (noise(u * 40.0, v * 40.0) - 0.5) + 0.04 * (noise(u * 9.0, v * 9.0) - 0.5)
    }

    fn calm(i: f64) -> Place {
        Place { at: [0.3 * (i / 23.0).sin(), 0.1 * (i / 17.0).cos(), 2.4], tilt: 8.0 * (i / 20.0).sin(), swivel: 25.0 + 12.0 * (i / 26.0).sin(), roll: 2.0 * (i / 15.0).sin(), zoom: 0.0 }
    }

    /// Half of it goes out of the picture, while it turns.
    fn going_out(i: f64) -> Place {
        let p = by_hand(i);
        Place { at: [0.9 * (i / 60.0), 0.0, 2.2], swivel: 15.0 + 0.5 * i, ..p }
    }

    fn by_hand(i: f64) -> Place {
        let n = |k: f64| noise(i * 0.55 + k, k * 3.3) - 0.5;
        let p = calm(i);
        Place { at: [p.at[0] + 0.09 * n(3.0), p.at[1] + 0.09 * n(50.0), p.at[2] + 0.1 * n(90.0)], roll: p.roll + 4.0 * n(130.0), ..p }
    }

    const NOTHING: fn(f64, [f64; 2]) -> Option<f64> = |_, _| None;
    const EVEN: fn(f64, [f64; 2]) -> (f64, f64) = |_, _| (1.0, 0.0);

    /// How far from the truth the corners are found, in pixels: usually, at most, how much they tremble; how
    /// many pictures it was lost in; milliseconds for a picture.
    fn measured(scene: &Scene, pictures: i64, out: &dyn Fn(i64) -> bool) -> (f64, f64, f64, usize, usize, f64) {
        let mut tracker = PlaneTracker::new(scene.picture(0), scene.truth(0.0), None).expect("a surface to follow");
        let (mut errors, mut lost, mut wrong, mut took) = (Vec::new(), 0, 0, 0.0);
        for i in 1..=pictures {
            let picture = scene.picture(i);
            let start = std::time::Instant::now();
            let found = tracker.push(picture, None).and_then(|w| w.quad(&scene.truth(0.0)));
            took += start.elapsed().as_secs_f64() * 1000.0;
            match found {
                Some(_) if out(i) => wrong += 1,
                Some(q) => errors.push((i, scene.truth(i as f64), q)),
                None if !out(i) => lost += 1,
                None => {}
            }
        }
        // Only the corners that are about in the picture: the others are not seen.
        let (w, h) = (scene.size.0 as f64, scene.size.1 as f64);
        let near = |c: [f64; 2]| c[0] > -0.1 * w && c[0] < 1.1 * w && c[1] > -0.1 * h && c[1] < 1.1 * h;
        let (mut sum, mut n, mut most) = (0.0, 0.0, 0.0f64);
        for (_, truth, q) in &errors {
            for k in (0..4).filter(|k| near(truth[*k])) {
                let d = far(truth[k], q[k]);
                (sum, n, most) = (sum + d * d, n + 1.0, most.max(d));
            }
        }
        let (mut shakes, mut m) = (0.0, 0.0);
        for w in errors.windows(3).filter(|w| w[2].0 == w[0].0 + 2) {
            for k in (0..4).filter(|k| near(w[1].1[*k])) {
                let e = |j: usize, c: usize| w[j].2[k][c] - w[j].1[k][c];
                let d = (0..2).map(|c| (e(0, c) - 2.0 * e(1, c) + e(2, c)).powi(2)).sum::<f64>() / 6.0;
                (shakes, m) = (shakes + d, m + 1.0);
            }
        }
        ((sum / f64::max(n, 1.0)).sqrt(), most, (shakes / f64::max(m, 1.0)).sqrt(), lost, wrong, took / pictures as f64)
    }

    /// The pictures where nothing of it is seen.
    type Out<'a> = &'a (dyn Fn(i64) -> bool + Sync);

    #[test]
    #[ignore = "a measure, to read"]
    fn how_well_surfaces_are_followed() {
        const SIZE: (usize, usize) = (1280, 720);
        let base = Scene { name: "", size: SIZE, wide: 1.6, place: &calm, drawn: &sign, part: SQUARE, beyond: false, over: &NOTHING, light: &EVEN, open: 0.0, grain: 0.012 };
        let never = |_: i64| false;
        let fast = |i: f64| Place { at: [1.5 * (i / 11.0).sin(), 0.5 * (i / 8.0).sin(), 2.6], swivel: 20.0, ..Place::default() };
        let turning = |i: f64| Place { at: [0.0, 0.0, 2.5], swivel: -62.0 + 2.1 * i, tilt: 10.0, ..Place::default() };
        let zoom = |i: f64| Place { at: [0.2, 0.1, 7.0 * (-i / 36.0).exp() + 0.9], swivel: 20.0, ..Place::default() };
        let small = |i: f64| Place { at: [0.9 * (i / 20.0).sin(), 0.3, 11.0], swivel: 30.0, ..Place::default() };
        let leaving = |i: f64| Place { at: [3.2 * (i / 60.0 * std::f64::consts::PI).sin(), 0.0, 2.4], swivel: 20.0, ..Place::default() };
        let passer = |i: f64, p: [f64; 2]| { let x = p[0] - (i * 0.045 - 1.3); (x.abs() < 0.28).then(|| 0.2 + 0.3 * noise(x * 40.0, p[1] * 30.0)) };
        let crowd = |i: f64, p: [f64; 2]| { let x = p[0] - (i * 0.07 - 2.0); (x.abs() < 0.9).then(|| 0.2 + 0.3 * noise(x * 40.0, p[1] * 30.0)) };
        let reflected = |i: f64, p: [f64; 2]| (1.0 + 0.3 * (i / 9.0).sin(), 0.35 * (-((p[0] - 0.02 * i + 0.5) / 0.12).powi(2) - (p[1] / 0.2).powi(2)).exp());
        let covered = |i: i64| (i as f64 * 0.07 - 2.0).abs() < 0.3;
        let all: Vec<(&str, Scene, i64, Out)> = vec![
            ("a sign, calm", Scene { ..base }, 60, &never),
            ("by hand", Scene { place: &by_hand, ..base }, 60, &never),
            ("fast, blurred", Scene { place: &fast, open: 0.5, ..base }, 60, &never),
            ("turning", Scene { place: &turning, ..base }, 60, &never),
            ("nearer and nearer", Scene { place: &zoom, ..base }, 60, &never),
            ("a small one", Scene { place: &small, ..base }, 60, &never),
            ("a screen that is off", Scene { place: &by_hand, drawn: &screen, ..base }, 60, &never),
            ("off, reflections", Scene { drawn: &screen, light: &reflected, ..base }, 60, &never),
            ("a sign, reflections", Scene { place: &by_hand, light: &reflected, ..base }, 60, &never),
            ("a film on it", Scene { place: &by_hand, drawn: &playing, ..base }, 60, &never),
            ("a part of a wall", Scene { drawn: &wall, grain: 0.02, beyond: true, ..base }, 60, &never),
            ("a faint door", Scene { drawn: &|u, v, i| wall(u, v, i) + 0.3, grain: 0.02, ..base }, 60, &never),
            ("faint on a busy one", Scene { drawn: &wall, grain: 0.02, ..base }, 60, &never),
            ("someone passes", Scene { over: &passer, ..base }, 60, &never),
            ("all covered", Scene { over: &crowd, ..base }, 60, &covered),
            ("a zoom", Scene { place: &|i| Place { zoom: 1.4 * (i / 30.0).min(1.0), at: [0.0, 0.0, 3.4], ..by_hand(i) }, ..base }, 60, &never),
            ("a zoom, half out", Scene { place: &|i| Place { zoom: 1.4 * (i / 30.0).min(1.0), at: [0.05 * i - 0.2, 0.0, 3.0], ..by_hand(i) }, ..base }, 60, &never),
            ("off, half out", Scene { place: &going_out, drawn: &screen, ..base }, 60, &never),
            ("a sign, half out", Scene { place: &going_out, ..base }, 60, &never),
            ("no rectangle", Scene { place: &by_hand, drawn: &wall, grain: 0.02, beyond: true, part: [[0.1, 0.1], [0.8, 0.3], [0.9, 0.95], [0.2, 0.6]], ..base }, 60, &never),
            ("no rectangle, half out", Scene { place: &going_out, drawn: &wall, grain: 0.02, beyond: true, part: [[0.1, 0.1], [0.8, 0.3], [0.9, 0.95], [0.2, 0.6]], ..base }, 60, &never),
            ("out and back", Scene { place: &leaving, ..base }, 60, &|i| (18..=42).contains(&i)),
        ];
        let said: Vec<String> = std::thread::scope(|s| {
            let jobs: Vec<_> = all.iter().map(|(name, scene, n, out)| s.spawn(move || {
                let (usual, most, shakes, lost, wrong, ms) = measured(&Scene { name, ..*scene }, *n, out);
                format!("{name:22} usual {usual:7.3} most {most:7.3} trembles {shakes:6.3} lost {lost:2} wrong {wrong:2} {ms:6.1} ms")
            })).collect();
            jobs.into_iter().map(|j| j.join().unwrap_or_else(|_| "failed".into())).collect()
        });
        said.iter().for_each(|l| println!("{l}"));
    }

    /// The outline of a surface whose corners are round, with a thumb over one of its edges.
    fn round_phone(q: &Quad, round: f64, thumb: bool) -> Vec<[f64; 2]> {
        let onto = Warp::onto(q).unwrap();
        let mut out = Vec::new();
        for k in 0..4 {
            let (a, b, c) = (SQUARE[k], SQUARE[(k + 1) % 4], SQUARE[(k + 2) % 4]);
            for i in 0..60 {
                let t = round + (1.0 - 2.0 * round) * f64::from(i) / 60.0;
                let inwards = if thumb && k == 1 && (20..30).contains(&i) { 0.12 } else { 0.0 };
                out.push([a[0] + t * (b[0] - a[0]) - inwards * (k == 1) as i32 as f64, a[1] + t * (b[1] - a[1])]);
            }
            for i in 0..12 {
                let (s, co) = (f64::from(i) / 12.0 * std::f64::consts::FRAC_PI_2).sin_cos();
                let (along, down) = ([b[0] - a[0], b[1] - a[1]], [c[0] - b[0], c[1] - b[1]]);
                let m = [b[0] - round * along[0] + round * down[0], b[1] - round * along[1] + round * down[1]];
                out.push([m[0] + round * (s * along[0] - co * down[0]), m[1] + round * (s * along[1] - co * down[1])]);
            }
        }
        out.into_iter().filter_map(|p| onto.apply(p)).collect()
    }

    #[test]
    fn the_corners_of_a_phone_are_found_past_its_round_ones_and_a_thumb() {
        let q: Quad = [[300.0, 120.0], [610.0, 160.0], [580.0, 560.0], [260.0, 470.0]];
        for (round, thumb) in [(0.0, false), (0.1, false), (0.14, true)] {
            let (found, share) = corners_of(&round_phone(&q, round, thumb)).unwrap();
            let off = (0..4).map(|k| far(found[k], q[k])).fold(0.0, f64::max);
            assert!(off < 2.0 && share > 0.9, "round {round}: {off} {share} {found:?}");
        }
        // A ball is none.
        let ball: Vec<[f64; 2]> = (0..90).map(|i| { let (s, c) = (f64::from(i) * 4f64.to_radians()).sin_cos(); [300.0 + 80.0 * c, 200.0 + 80.0 * s] }).collect();
        assert!(corners_of(&ball).is_none_or(|(_, share)| share < 0.8));
    }

    #[test]
    fn a_surface_is_followed_when_it_grows_and_when_half_of_it_goes_out() {
        let base = Scene { name: "", size: (640, 360), wide: 1.6, place: &calm, drawn: &sign, part: SQUARE, beyond: false, over: &NOTHING, light: &EVEN, open: 0.0, grain: 0.01 };
        let nearer = |i: f64| Place { at: [0.2, 0.1, 3.6 * (-i / 30.0).exp() + 0.9], swivel: 20.0, ..Place::default() };
        // The picture is small: twice as far in a film of today.
        for (scene, [usual, most]) in [(Scene { name: "nearer", place: &nearer, ..base }, [0.4, 1.0]), (Scene { name: "half out", place: &going_out, drawn: &screen, ..base }, [1.2, 4.0]), (Scene { name: "a film on it", place: &by_hand, drawn: &playing, ..base }, [0.8, 3.5])] {
            let (found_usual, found_most, _, lost, ..) = measured(&scene, 45, &|_| false);
            assert!(found_usual < usual && found_most < most && lost == 0, "{}: {found_usual} {found_most} lost {lost}", scene.name);
        }
    }

    #[test]
    fn a_plain_surface_is_held_while_someone_passes_in_front_of_it() {
        // Wider than a third of it, as high as the picture: nothing on a screen that is off says where the rest of it is.
        let someone = |i: f64, p: [f64; 2]| { let x = p[0] - (i * 0.03 - 0.9); (x.abs() < 0.2).then(|| 0.2 + 0.4 * noise(x * 20.0, p[1] * 12.0)) };
        let scene = Scene { name: "", size: (640, 360), wide: 1.6, place: &by_hand, drawn: &screen, part: [[0.02, 0.03], [0.98, 0.03], [0.98, 0.97], [0.02, 0.97]], beyond: true, over: &someone, light: &EVEN, open: 0.0, grain: 0.01 };
        let clear = |i: i64| move |p: [f64; 2]| someone(i as f64, [(p[0] + 0.5 - 320.0) / 360.0, (p[1] + 0.5 - 180.0) / 360.0]).is_none();
        let mut tracker = PlaneTracker::new(scene.picture(0), scene.truth(0.0), Some(&clear(0))).unwrap();
        for i in 1..=54 {
            tracker.push(scene.picture(i), Some(&clear(i))).expect("most of it is seen");
            let (truth, q) = (scene.truth(i as f64), tracker.corners().unwrap());
            let off = (0..4).map(|k| far(truth[k], q[k])).fold(0.0, f64::max);
            assert!(off < 3.0, "picture {i}: {off}");
        }
    }

    #[test]
    fn a_film_that_slides_on_a_screen_does_not_bring_it_along() {
        // A town at night, half a pixel from a picture to the next: never enough to tell by itself. The edges of the screen
        // are nearly as dark as its frame.
        let sliding = |u: f64, v: f64, i: f64| {
            let (x, y) = (u * 24.0 + i * 0.04, v * 14.0);
            let window = y > 5.0 && noise(x.floor() * 3.3, y.floor() * 5.1) > 0.62 && (0.2..0.8).contains(&x.fract()) && (0.2..0.7).contains(&y.fract());
            if !((0.02..0.98).contains(&u) && (0.03..0.97).contains(&v)) { 0.05 } else if window { 0.8 } else { 0.12 - 0.04 * v }
        };
        let scene = Scene { name: "", size: (640, 360), wide: 1.6, place: &calm, drawn: &sliding, part: SQUARE, beyond: false, over: &NOTHING, light: &EVEN, open: 0.0, grain: 0.01 };
        let mut tracker = PlaneTracker::new(scene.picture(0), scene.truth(0.0), None).unwrap();
        let (mut all, mut amended) = (vec![tracker.corners()], 0);
        for i in 1..=60 {
            tracker.push(scene.picture(i), None);
            all.push(tracker.corners());
            let again = tracker.amended();
            let from = all.len() - again.len();
            amended += usize::from(!again.is_empty());
            all.splice(from.., again);
        }
        assert!(tracker.plays && amended == 1, "{amended}");
        for (i, q) in all.iter().enumerate() {
            let (truth, q) = (scene.truth(i as f64), q.unwrap());
            let off = (0..4).map(|k| far(truth[k], q[k])).fold(0.0, f64::max);
            assert!(off < 2.0, "picture {i}: {off}");
        }
    }

    #[test]
    fn a_screen_is_found_in_its_frame() {
        let phone = |u: f64, v: f64, _: f64| if (0.05..0.95).contains(&u) && (0.03..0.90).contains(&v) { 0.5 + 0.1 * v } else { 0.05 };
        // A thumb over its edge.
        let thumb = |_: f64, p: [f64; 2]| (p[0].hypot(p[1] - 0.05) < 0.05).then_some(0.7);
        for (drawn, over, edges) in [(&screen as &(dyn Fn(f64, f64, f64) -> f64 + Sync), &NOTHING as &(dyn Fn(f64, [f64; 2]) -> Option<f64> + Sync), [0.02, 0.03, 0.98, 0.97]), (&sign, &NOTHING, [0.03, 0.04, 0.97, 0.96]), (&phone, &thumb, [0.05, 0.03, 0.95, 0.90])] {
            let scene = Scene { name: "", size: (1280, 720), wide: 1.5, place: &calm, drawn, part: SQUARE, beyond: false, over, light: &EVEN, open: 0.0, grain: 0.01 };
            let (truth, picture) = (scene.truth(0.0), scene.picture(0));
            let (on, [a, b, c, d]) = (Warp::onto(&truth).unwrap(), edges);
            let wanted = [[a, b], [c, b], [c, d], [a, d]].map(|p| on.apply(p).unwrap());
            let found = framed(&picture, &truth).expect("its frame");
            let off = (0..4).map(|k| far(found[k], wanted[k])).fold(0.0, f64::max);
            assert!(off < 1.5, "{off} {found:?} {wanted:?}");
        }
        // A bare wall has none, nor has what is only painted here and there.
        let painted = |u: f64, v: f64, _: f64| if noise(u * 9.0, v * 7.0) > 0.6 { 0.1 } else { 0.6 };
        for drawn in [&wall as &(dyn Fn(f64, f64, f64) -> f64 + Sync), &painted] {
            let scene = Scene { name: "", size: (1280, 720), wide: 1.5, place: &calm, drawn, part: SQUARE, beyond: false, over: &NOTHING, light: &EVEN, open: 0.0, grain: 0.01 };
            assert!(framed(&scene.picture(0), &scene.truth(0.0)).is_none());
        }
    }

    #[test]
    fn the_round_corners_of_a_phone_are_told_from_those_of_a_sign() {
        // A screen in the frame of a phone, something on it, and a thumb over one of its corners.
        let phone = |round: f64| move |u: f64, v: f64, _: f64| {
            let (x, y) = (((u - 0.5) * 0.5).abs(), (v - 0.5).abs());
            let (half, radius) = ([0.5 * 0.9 * 0.5, 0.5 * 0.94], round * 0.5 * 0.9 * 0.5);
            let past = [(x - half[0] + radius).max(0.0), (y - half[1] + radius).max(0.0)];
            if x < half[0] && y < half[1] && (radius == 0.0 || past[0].hypot(past[1]) < radius) { 0.55 + 0.1 * noise(u * 5.0, v * 9.0) } else { 0.06 }
        };
        let thumb = |_: f64, p: [f64; 2]| (p[0].hypot(p[1] - 0.05) < 0.03).then_some(0.7);
        for round in [0.0, 0.16, 0.3, 0.6] {
            for over in [&NOTHING as &(dyn Fn(f64, [f64; 2]) -> Option<f64> + Sync), &thumb] {
                let scene = Scene { name: "", size: (1280, 720), wide: 0.5, place: &calm, drawn: &phone(round), part: [[0.05, 0.03], [0.95, 0.03], [0.95, 0.97], [0.05, 0.97]], beyond: false, over, light: &EVEN, open: 0.0, grain: 0.01 };
                let found = rounded(&scene.picture(0), &scene.truth(0.0), 0.5 * 0.9 / 0.94);
                assert!((found - round).abs() < 0.05, "{round}: {found}");
            }
        }
        // A sign on a busy street, letters up to its corners; a bare wall.
        for drawn in [&sign as &(dyn Fn(f64, f64, f64) -> f64 + Sync), &wall, &screen] {
            let scene = Scene { name: "", size: (1280, 720), wide: 1.5, place: &calm, drawn, part: SQUARE, beyond: false, over: &NOTHING, light: &EVEN, open: 0.0, grain: 0.01 };
            assert_eq!(rounded(&scene.picture(0), &scene.truth(0.0), 1.5), 0.0);
        }
    }

    #[test]
    fn corners_put_beside_the_edges_come_on_them() {
        let scene = Scene { name: "", size: (640, 360), wide: 1.5, place: &calm, drawn: &sign, part: SQUARE, beyond: false, over: &NOTHING, light: &EVEN, open: 0.0, grain: 0.01 };
        let truth = scene.truth(0.0);
        let beside: Quad = std::array::from_fn(|k| [truth[k][0] + [1.5, -1.2, 1.0, -1.4][k], truth[k][1] + [-1.0, 1.3, 1.2, -0.8][k]]);
        let found = sharpened(&scene.picture(0), &beside);
        let off = (0..4).map(|k| far(found[k], truth[k])).fold(0.0, f64::max);
        assert!(off < 0.5, "{off}");
    }
}
