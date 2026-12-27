//! The outline of an object cut out of a picture: on which side of it each point of a grid is, and
//! where it goes between them. An [`Outline`] is what the project keeps for each picture (a few
//! hundred bytes); a [`Figure`] is what a mask reads: how far each place is from the outline.

use std::sync::Arc;

/// Points on each side of the grid laid over the picture, whatever its shape: the middles of
/// `SIDE` × `SIDE` equal cells.
pub const SIDE: usize = 256;

/// Steps the outline is placed with between two points of the grid.
const STEPS: f32 = 16.0;

/// How far from the outline everything is when there is none, in heights of the picture.
const FAR: f32 = 10.0;

/// The outline of an object in a picture, written as short as it can be.
#[derive(Clone, PartialEq, Eq)]
pub struct Outline(Arc<[u8]>);

impl std::fmt::Debug for Outline {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Outline({} bytes)", self.0.len())
    }
}

/// The sides of the points of the grid, and where the outline goes between two neighbors, in steps
/// from the first one: `across`, to the point on its right; `down`, to the one beneath it.
struct Sides {
    inside: Vec<bool>,
    across: Vec<u8>,
    down: Vec<u8>,
}

/// The points around one that are known before it when they are read in order: those of the row
/// before from two to its left to two to its right, those just above, those before it.
const AROUND: [(i32, i32); 10] = [(-1, 0), (-2, 0), (-3, 0), (-2, -1), (-1, -1), (0, -1), (1, -1), (2, -1), (0, -2), (1, -2)];

impl Sides {
    fn context(inside: &[bool], x: usize, y: usize) -> usize {
        AROUND.iter().enumerate().fold(0, |all, (k, (dx, dy))| {
            let (x, y) = (x as i32 + dx, y as i32 + dy);
            let there = (0..SIDE as i32).contains(&x) && y >= 0 && inside[y as usize * SIDE + x as usize];
            all | usize::from(there) << k
        })
    }

    fn neighbors(at: usize) -> [(bool, usize); 2] {
        [(at % SIDE + 1 < SIDE, at + 1), (at + SIDE < SIDE * SIDE, at + SIDE)]
    }
}

impl Outline {
    /// The outline where `values`, given at the points of the grid, go through 0: the object is
    /// where they are above.
    pub fn of(values: &[f32]) -> Outline {
        assert_eq!(values.len(), SIDE * SIDE);
        let inside: Vec<bool> = values.iter().map(|v| *v > 0.0).collect();
        if !inside.contains(&true) {
            return Outline::nothing();
        }
        let mut to = Writer::default();
        let mut sides = vec![EVEN; 1 << AROUND.len()];
        for (i, b) in inside.iter().enumerate() {
            to.bit(&mut sides[Sides::context(&inside, i % SIDE, i / SIDE)], *b);
        }
        let mut places = [[EVEN; STEPS as usize]; 2];
        for i in 0..inside.len() {
            for (k, (there, n)) in Sides::neighbors(i).into_iter().enumerate() {
                if there && inside[i] != inside[n] {
                    let part = values[i] / (values[i] - values[n]);
                    let step = if part.is_finite() { (part * STEPS).clamp(0.0, STEPS - 1.0) as usize } else { STEPS as usize / 2 };
                    let mut node = 1;
                    for bit in (0..4).rev().map(|b| step >> b & 1) {
                        to.bit(&mut places[k][node], bit == 1);
                        node = node * 2 + bit;
                    }
                }
            }
        }
        Outline(to.end().into())
    }

    /// The object is not in this picture.
    pub fn nothing() -> Outline {
        Outline(Arc::new([]))
    }

    /// Whether the object is not in the picture.
    pub fn is_nothing(&self) -> bool {
        self.0.is_empty()
    }

    pub fn bytes(&self) -> &[u8] {
        &self.0
    }

    /// What was written ([`Outline::bytes`]); damaged, it is another shape.
    pub fn from_bytes(bytes: &[u8]) -> Outline {
        Outline(bytes.into())
    }

    /// Values at the points of the grid that go through 0 along it, above 0 inside ([`Outline::of`]).
    pub fn values(&self) -> Vec<f32> {
        Figure::of(self, 1.0).far.iter().map(|d| -d * SIDE as f32).collect()
    }

    /// Whether `other` is the outline of the same thing, but for an edge that is a little off: no part
    /// is missing from either.
    pub fn is_like(&self, other: &Outline) -> bool {
        /// Points around one that are all on one side: it is not at the edge.
        const AWAY: usize = 2;
        /// Those that may be where they should not.
        const FEW: usize = 4;
        if self == other {
            return true;
        }
        let (a, b) = (self.sides().inside, other.sides().inside);
        // What is far from the edge of one of them, and not in the other one.
        let deep = |all: &[bool], i: usize| {
            let (x, y) = (i % SIDE, i / SIDE);
            let (left, right) = (x.saturating_sub(AWAY), (x + AWAY).min(SIDE - 1));
            (y.saturating_sub(AWAY)..=(y + AWAY).min(SIDE - 1)).all(|y| all[y * SIDE + left..=y * SIDE + right].iter().all(|v| *v == all[i]))
        };
        (0..a.len()).filter(|i| a[*i] != b[*i] && (deep(&a, *i) || deep(&b, *i))).take(FEW + 1).count() <= FEW
    }

    fn sides(&self) -> Sides {
        let n = SIDE * SIDE;
        let mut read = Sides { inside: vec![false; n], across: vec![0; n], down: vec![0; n] };
        if self.is_nothing() {
            return read;
        }
        let mut from = Reader::new(&self.0);
        let mut sides = vec![EVEN; 1 << AROUND.len()];
        for i in 0..n {
            read.inside[i] = from.bit(&mut sides[Sides::context(&read.inside, i % SIDE, i / SIDE)]);
        }
        let mut places = [[EVEN; STEPS as usize]; 2];
        for i in 0..n {
            for (k, (there, next)) in Sides::neighbors(i).into_iter().enumerate() {
                if there && read.inside[i] != read.inside[next] {
                    let mut node = 1;
                    for _ in 0..4 {
                        node = node * 2 + usize::from(from.bit(&mut places[k][node]));
                    }
                    let step = (node - STEPS as usize) as u8;
                    if k == 0 { read.across[i] = step } else { read.down[i] = step }
                }
            }
        }
        read
    }
}

/// A piece of the outline within a square between four points of the grid, by its two ends, in
/// cells from the first point.
type Piece = [[f32; 2]; 2];

/// The pieces of the outline, each with the first point of its square.
fn pieces(s: &Sides) -> Vec<(usize, Piece)> {
    let mut out = Vec::new();
    let part = |step: u8| (f32::from(step) + 0.5) / STEPS;
    for y in 0..SIDE - 1 {
        for x in 0..SIDE - 1 {
            let i = y * SIDE + x;
            let corners = [s.inside[i], s.inside[i + 1], s.inside[i + SIDE + 1], s.inside[i + SIDE]];
            if corners.iter().all(|c| *c == corners[0]) {
                continue;
            }
            let (fx, fy) = (x as f32, y as f32);
            // Above, right, below, left.
            let sides = [
                [fx + part(s.across[i]), fy],
                [fx + 1.0, fy + part(s.down[i + 1])],
                [fx + part(s.across[i + SIDE]), fy + 1.0],
                [fx, fy + part(s.down[i])],
            ];
            let crossed: Vec<usize> = (0..4).filter(|k| corners[*k] != corners[(*k + 1) % 4]).collect();
            match crossed[..] {
                [a, b] => out.push((i, [sides[a], sides[b]])),
                // Two corners across from each other: what is inside is held to be in one piece.
                _ if corners[0] => out.extend([(i, [sides[0], sides[1]]), (i, [sides[2], sides[3]])]),
                _ => out.extend([(i, [sides[3], sides[0]]), (i, [sides[1], sides[2]])]),
            }
        }
    }
    out
}

/// How far each place of a picture is from the outline of an object, negative inside, in heights of
/// the picture.
#[derive(Clone, PartialEq)]
pub struct Figure {
    /// The width of the picture for a height of 1.
    aspect: f32,
    /// At the points of the grid.
    far: Arc<[f32]>,
}

impl std::fmt::Debug for Figure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Figure({})", self.aspect)
    }
}

impl Figure {
    /// The object in a picture `aspect` times wider than high.
    pub fn of(outline: &Outline, aspect: f32) -> Figure {
        let sides = outline.sides();
        let cell = [aspect / SIDE as f32, 1.0 / SIDE as f32];
        let pieces = pieces(&sides);
        let mut far = vec![f32::MAX; SIDE * SIDE];
        let mut nearest = vec![u32::MAX; SIDE * SIDE];
        let measure = |k: u32, i: usize| {
            let (_, [a, b]) = pieces[k as usize];
            let v = |p: [f32; 2], q: [f32; 2]| [(p[0] - q[0]) * cell[0], (p[1] - q[1]) * cell[1]];
            let p = [(i % SIDE) as f32, (i / SIDE) as f32];
            let (e, w) = (v(b, a), v(p, a));
            let t = ((w[0] * e[0] + w[1] * e[1]) / (e[0] * e[0] + e[1] * e[1]).max(1e-20)).clamp(0.0, 1.0);
            (w[0] - e[0] * t).powi(2) + (w[1] - e[1] * t).powi(2)
        };
        let mut near = |k: u32, i: usize, nearest: &mut [u32]| {
            if nearest[i] != k {
                let d = measure(k, i);
                if d < far[i] {
                    (far[i], nearest[i]) = (d, k);
                }
            }
        };
        for (k, (i, _)) in pieces.iter().enumerate() {
            for n in [*i, i + 1, i + SIDE, i + SIDE + 1] {
                near(k as u32, n, &mut nearest);
            }
        }
        // The nearest piece of a point is that of one of its neighbors.
        let mut pass = |order: &mut dyn Iterator<Item = usize>, around: [(i32, i32); 4]| {
            for i in order {
                let (x, y) = ((i % SIDE) as i32, (i / SIDE) as i32);
                for (dx, dy) in around {
                    let (nx, ny) = (x + dx, y + dy);
                    if (0..SIDE as i32).contains(&nx) && (0..SIDE as i32).contains(&ny) {
                        let k = nearest[ny as usize * SIDE + nx as usize];
                        if k != u32::MAX {
                            near(k, i, &mut nearest);
                        }
                    }
                }
            }
        };
        const BEFORE: [(i32, i32); 4] = [(-1, 0), (-1, -1), (0, -1), (1, -1)];
        const AFTER: [(i32, i32); 4] = [(1, 0), (1, 1), (0, 1), (-1, 1)];
        pass(&mut (0..SIDE * SIDE), BEFORE);
        pass(&mut (0..SIDE * SIDE).rev(), AFTER);
        let far = far.iter().zip(&sides.inside).map(|(d, inside)| {
            let d = if *d == f32::MAX { FAR } else { d.sqrt() };
            if *inside { -d } else { d }
        });
        Figure { aspect, far: far.collect() }
    }

    /// The width of the picture for a height of 1.
    pub fn aspect(&self) -> f32 {
        self.aspect
    }

    /// The middle of the object, in cells of the grid, and how many it covers.
    fn middle(&self) -> ([f32; 2], f32) {
        let (mut sum, mut n) = ([0.0f32; 2], 0.0f32);
        for (y, row) in self.far.chunks(SIDE).enumerate() {
            let (mut across, mut there) = (0.0f32, 0.0f32);
            for (x, _) in row.iter().enumerate().filter(|(_, d)| **d < 0.0) {
                across += x as f32;
                there += 1.0;
            }
            sum = [sum[0] + across, sum[1] + there * y as f32];
            n += there;
        }
        (sum.map(|v| v / n.max(1.0)), n)
    }

    /// Between two figures of the same object, `part` of the way (0 to 1): it goes from one place to
    /// the other as its shape changes.
    pub fn between(a: &Figure, b: &Figure, part: f32) -> Figure {
        let ((from, size), (to, then)) = (a.middle(), b.middle());
        if size == 0.0 || then == 0.0 {
            // It comes or goes at once.
            return if part < 0.5 { a.clone() } else { b.clone() };
        }
        // Not the same thing any more, or partly hidden: its middle says nothing of its move.
        let like = (size / then).min(then / size);
        let way = if like > 0.6 { [to[0] - from[0], to[1] - from[1]] } else { [0.0; 2] };
        let (one, other) = (a.moved(way.map(|v| v * part)), b.moved(way.map(|v| v * (part - 1.0))));
        Figure { aspect: a.aspect, far: one.iter().zip(&other).map(|(a, b)| a + (b - a) * part).collect() }
    }

    /// The distances once everything is `by` cells further.
    fn moved(&self, by: [f32; 2]) -> Vec<f32> {
        let places = |by: f32| -> Vec<([usize; 2], f32)> {
            (0..SIDE).map(|i| {
                let p = (i as f32 - by).clamp(0.0, (SIDE - 1) as f32);
                let whole = (p as usize).min(SIDE - 2);
                ([whole, whole + 1], p - whole as f32)
            }).collect()
        };
        let (xs, ys) = (places(by[0]), places(by[1]));
        ys.iter().flat_map(|([top, bottom], v)| {
            let (top, bottom) = (&self.far[top * SIDE..][..SIDE], &self.far[bottom * SIDE..][..SIDE]);
            xs.iter().map(move |([left, right], u)| {
                let (above, below) = (top[*left] + (top[*right] - top[*left]) * u, bottom[*left] + (bottom[*right] - bottom[*left]) * u);
                above + (below - above) * v
            })
        }).collect()
    }

    /// The distances at the points of the grid, row by row.
    pub fn grid(&self) -> &[f32] {
        &self.far
    }

    /// The distance at a place, in heights of the picture from its center (`cut_figure` on the
    /// graphics card).
    pub fn distance(&self, u: f32, v: f32) -> f32 {
        let place = |p: f32| {
            let p = (p + 0.5) * SIDE as f32 - 0.5;
            let whole = p.floor();
            (whole as i32, smooth_weights(p - whole))
        };
        let ((x, wx), (y, wy)) = (place(u / self.aspect), place(v));
        let inner = |i: i32| i.clamp(0, SIDE as i32 - 1) as usize;
        let mut sum = 0.0;
        for (j, wy) in wy.iter().enumerate() {
            let row = &self.far[inner(y + j as i32 - 1) * SIDE..][..SIDE];
            sum += wy * wx.iter().enumerate().map(|(i, wx)| wx * row[inner(x + i as i32 - 1)]).sum::<f32>();
        }
        sum
    }

    /// The lines of the outline, where it is found again from the distances, in heights of the
    /// picture from its center: closed, or from an edge of the picture to another.
    pub fn lines(&self) -> Vec<Vec<[f32; 2]>> {
        self.lines_at(0.0)
    }

    /// The same with the edge pushed `out` farther (inward below 0).
    pub fn lines_at(&self, out: f32) -> Vec<Vec<[f32; 2]>> {
        let n = SIDE * SIDE;
        let far = |i: usize| self.far[i] - out;
        let inside: Vec<bool> = (0..n).map(|i| far(i) < 0.0).collect();
        // Where the outline goes between each point and the next, across then down.
        let edge = |i: usize, k: usize| i + k * n;
        let at = |e: usize| {
            let (i, down) = (e % n, e >= n);
            let next = if down { i + SIDE } else { i + 1 };
            let part = far(i) / (far(i) - far(next));
            let (x, y) = ((i % SIDE) as f32, (i / SIDE) as f32);
            let (x, y) = if down { (x, y + part) } else { (x + part, y) };
            [((x + 0.5) / SIDE as f32 - 0.5) * self.aspect, (y + 0.5) / SIDE as f32 - 0.5]
        };
        // Each crossing is joined to one or two others.
        let mut joined = std::collections::HashMap::<usize, [Option<usize>; 2]>::new();
        let mut join = |a: usize, b: usize| {
            for (a, b) in [(a, b), (b, a)] {
                let slots = joined.entry(a).or_default();
                if let Some(free) = slots.iter_mut().find(|s| s.is_none()) {
                    *free = Some(b);
                }
            }
        };
        for i in (0..n - SIDE).filter(|i| i % SIDE + 1 < SIDE) {
            let corners = [inside[i], inside[i + 1], inside[i + SIDE + 1], inside[i + SIDE]];
            let sides = [edge(i, 0), edge(i + 1, 1), edge(i + SIDE, 0), edge(i, 1)];
            let crossed: Vec<usize> = (0..4).filter(|k| corners[*k] != corners[(*k + 1) % 4]).collect();
            match crossed[..] {
                [] => {}
                [a, b] => join(sides[a], sides[b]),
                _ if corners[0] => {
                    join(sides[0], sides[1]);
                    join(sides[2], sides[3]);
                }
                _ => {
                    join(sides[3], sides[0]);
                    join(sides[1], sides[2]);
                }
            }
        }
        // Those that start at an edge of the picture first, then the closed ones.
        let mut starts: Vec<usize> = joined.keys().copied().collect();
        starts.sort_unstable_by_key(|e| (joined[e][1].is_some(), *e));
        let mut lines = Vec::new();
        for start in starts {
            let Some(mut next) = joined.remove(&start) else { continue };
            let mut line = vec![at(start)];
            let mut before = start;
            while let Some(e) = next.into_iter().flatten().find(|e| *e != before && joined.contains_key(e)) {
                line.push(at(e));
                before = e;
                next = joined.remove(&e).unwrap_or_default();
            }
            if next.contains(&Some(start)) {
                line.push(line[0]);
            }
            lines.push(line);
        }
        lines
    }
}

/// The weights of four neighbors for a place `t` of the way from the second to the third (a cubic
/// spline: the outline has no corner between two points of the grid).
fn smooth_weights(t: f32) -> [f32; 4] {
    let s = 1.0 - t;
    [s * s * s / 6.0, (3.0 * t * t * t - 6.0 * t * t + 4.0) / 6.0, (3.0 * s * s * s - 6.0 * s * s + 4.0) / 6.0, t * t * t / 6.0]
}

/// How likely a bit is to be 0, out of 2048, learned as they go.
type Odds = u16;
const EVEN: Odds = 1024;

/// Writes bits, the likely ones in less than one each (a range coder).
struct Writer {
    out: Vec<u8>,
    low: u64,
    range: u32,
    held: u8,
    waiting: usize,
}

impl Default for Writer {
    fn default() -> Writer {
        Writer { out: Vec::new(), low: 0, range: u32::MAX, held: 0, waiting: 0 }
    }
}

impl Writer {
    fn bit(&mut self, odds: &mut Odds, bit: bool) {
        let bound = (self.range >> 11) * u32::from(*odds);
        if bit {
            self.low += u64::from(bound);
            self.range -= bound;
            *odds -= *odds >> 5;
        } else {
            self.range = bound;
            *odds += (2048 - *odds) >> 5;
        }
        while self.range < 1 << 24 {
            self.range <<= 8;
            self.shift();
        }
    }

    fn shift(&mut self) {
        let carry = (self.low >> 32) as u8;
        if self.low < 0xff00_0000 || carry > 0 {
            self.out.push(self.held.wrapping_add(carry));
            self.out.extend(std::iter::repeat_n(0xffu8.wrapping_add(carry), self.waiting));
            (self.held, self.waiting) = ((self.low >> 24) as u8, 0);
        } else {
            self.waiting += 1;
        }
        self.low = (self.low & 0x00ff_ffff) << 8;
    }

    /// What was written, never empty.
    fn end(mut self) -> Vec<u8> {
        (0..5).for_each(|_| self.shift());
        // The first byte is always 0, and zeros at the end are read there anyway.
        self.out.remove(0);
        while self.out.len() > 1 && self.out.last() == Some(&0) {
            self.out.pop();
        }
        self.out
    }
}

/// Reads what a [`Writer`] wrote.
struct Reader<'a> {
    from: std::slice::Iter<'a, u8>,
    code: u32,
    range: u32,
}

impl<'a> Reader<'a> {
    fn new(bytes: &'a [u8]) -> Reader<'a> {
        let mut r = Reader { from: bytes.iter(), code: 0, range: u32::MAX };
        (0..4).for_each(|_| r.byte());
        r
    }

    fn byte(&mut self) {
        self.code = self.code << 8 | u32::from(self.from.next().copied().unwrap_or(0));
    }

    fn bit(&mut self, odds: &mut Odds) -> bool {
        let bound = (self.range >> 11) * u32::from(*odds);
        let bit = self.code >= bound;
        if bit {
            self.code -= bound;
            self.range -= bound;
            *odds -= *odds >> 5;
        } else {
            self.range = bound;
            *odds += (2048 - *odds) >> 5;
        }
        while self.range < 1 << 24 {
            self.range <<= 8;
            self.byte();
        }
        bit
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Values at the points of the grid of a picture `aspect` wide, from a place in it.
    fn values(aspect: f32, f: impl Fn(f32, f32) -> f32) -> Vec<f32> {
        (0..SIDE * SIDE).map(|i| f((((i % SIDE) as f32 + 0.5) / SIDE as f32 - 0.5) * aspect, ((i / SIDE) as f32 + 0.5) / SIDE as f32 - 0.5)).collect()
    }

    fn ring(u: f32, v: f32) -> f32 {
        let d = (u - 0.2).hypot(v + 0.05);
        (0.3 - d).min(d - 0.12)
    }

    #[test]
    fn it_is_read_back_within_a_fraction_of_a_point() {
        let aspect = 16.0 / 9.0;
        let outline = Outline::of(&values(aspect, ring));
        assert!((100..700).contains(&outline.bytes().len()), "{} bytes", outline.bytes().len());
        let read = Outline::from_bytes(outline.bytes());
        assert_eq!(read, outline);
        let f = Figure::of(&read, aspect);
        for k in 0..20_000 {
            let (u, v) = ((k % 200) as f32 / 200.0 * aspect - aspect / 2.0, (k / 200) as f32 / 100.0 - 0.5);
            let (got, want) = (f.distance(u, v), -ring(u, v));
            // Half-way between the two edges, the smoothing rounds the ridge off; the last half of a
            // cell is that of its neighbor.
            let ridge = (want + 0.09).abs() < 0.02 || (u - 0.2).hypot(v + 0.05) < 0.02;
            let side = u.abs() > aspect * 0.496 || v.abs() > 0.496;
            assert!((got - want).abs() < if ridge || side { 0.006 } else { 0.0012 } + 0.025 * want.abs(), "{got} for {want} at {u}, {v}");
        }
    }

    #[test]
    fn nothing_and_everything() {
        let none = Figure::of(&Outline::nothing(), 1.5);
        assert!(none.distance(0.0, 0.0) > 1.0 && none.lines().is_empty());
        let all = Outline::of(&vec![1.0; SIDE * SIDE]);
        assert!(!all.is_nothing() && Figure::of(&all, 1.5).distance(0.7, 0.4) < -1.0);
        assert!(Outline::of(&vec![-1.0; SIDE * SIDE]).is_nothing(), "nothing found is nothing there");
    }

    #[test]
    fn a_part_that_is_missing_is_told_from_an_edge_that_moves() {
        let disc = |radius: f32, barrel: f32| Outline::of(&values(1.0, |u, v| {
            let thin = (v.abs() - 1.0 / SIDE as f32).max(u - barrel).max(-u);
            (radius - u.hypot(v)).max(-thin)
        }));
        let one = disc(0.2, 0.0);
        assert!(one.is_like(&disc(0.204, 0.0)) && one.is_like(&disc(0.196, 0.0)));
        // As thin as the barrel of a gun, or a hole of a few points.
        assert!(!one.is_like(&disc(0.2, 0.3)) && !disc(0.2, 0.3).is_like(&one));
        let pierced = Outline::of(&values(1.0, |u, v| (0.2 - u.hypot(v)).min(u.hypot(v) - 0.015)));
        assert!(!one.is_like(&pierced) && !one.is_like(&disc(0.22, 0.0)));
        assert!(!one.is_like(&Outline::nothing()) && Outline::nothing().is_like(&Outline::nothing()));
        // Written again from its values, it is where it was.
        for o in [one, pierced, disc(0.3, 0.45)] {
            let again = Outline::of(&o.values());
            assert_eq!(again.sides().inside, o.sides().inside);
            let (a, b) = (Figure::of(&o, 1.0), Figure::of(&again, 1.0));
            let off = a.grid().iter().zip(b.grid()).map(|(a, b)| (a - b).abs()).sum::<f32>() / a.grid().len() as f32;
            assert!(off * (SIDE as f32) < 0.1, "{} points", off * SIDE as f32);
        }
        assert!(Outline::of(&Outline::nothing().values()).is_nothing());
    }

    #[test]
    fn noise_and_damage_are_read_without_harm() {
        let mut seed = 1u32;
        let mut dice = || {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (seed >> 16) as f32 / 32768.0 - 1.0
        };
        let noise: Vec<f32> = (0..SIDE * SIDE).map(|_| dice()).collect();
        let outline = Outline::of(&noise);
        let sides = outline.sides();
        assert!(sides.inside.iter().zip(&noise).all(|(s, v)| *s == (*v > 0.0)));
        for cut in [0, 1, 5, 1000] {
            let broken = Outline::from_bytes(&outline.bytes()[..cut]);
            assert!(Figure::of(&broken, 1.0).far.iter().all(|d| d.is_finite()));
        }
        let garbage: Vec<u8> = (0..500).map(|_| (dice() * 127.0) as i8 as u8).collect();
        assert!(Figure::of(&Outline::from_bytes(&garbage), 1.0).lines().iter().flatten().flatten().all(|v| v.is_finite()));
    }

    #[test]
    fn its_lines_are_closed_or_go_to_the_edges() {
        let aspect = 1.6;
        let lines = Figure::of(&Outline::of(&values(aspect, ring)), aspect).lines();
        assert_eq!(lines.len(), 2, "the outside and the hole");
        for line in &lines {
            assert_eq!(line.first(), line.last());
            assert!(line.iter().all(|p| ring(p[0], p[1]).abs() < 0.002));
        }
        // Standing on the bottom of the picture: open there, not closed along it.
        let half = Figure::of(&Outline::of(&values(aspect, |u, v| 0.3 - u.hypot(v - 0.5))), aspect);
        let lines = half.lines();
        assert_eq!(lines.len(), 1);
        assert_ne!(lines[0].first(), lines[0].last());
        assert!(half.distance(0.0, 0.49) < -0.25, "far from its outline, however near the edge");
    }

    #[test]
    fn half_way_between_two_pictures() {
        let at = |x: f32| Figure::of(&Outline::of(&values(1.0, |u, v| 0.2 - (u - x).hypot(v))), 1.0);
        let half = Figure::between(&at(0.0), &at(0.02), 0.5);
        assert!(half.distance(0.21, 0.0).abs() < 0.002 && half.distance(-0.19, 0.0).abs() < 0.002);
    }

    #[test]
    #[ignore = "a measure"]
    fn how_long_it_takes() {
        let v = values(1.78, |u, v| 0.3 - u.hypot(v) + 0.03 * (u * 60.0).sin() * (v * 50.0).cos());
        let (n, outline) = (50, Outline::of(&v));
        let time = |what: &str, f: &mut dyn FnMut()| {
            let start = std::time::Instant::now();
            (0..n).for_each(|_| f());
            println!("{what}: {:.2} ms", start.elapsed().as_secs_f64() * 1000.0 / f64::from(n));
        };
        println!("{} bytes", outline.bytes().len());
        time("write", &mut || drop(std::hint::black_box(Outline::of(&v))));
        time("read", &mut || drop(std::hint::black_box(outline.sides())));
        time("figure", &mut || drop(std::hint::black_box(Figure::of(&outline, 1.78))));
        let f = Figure::of(&outline, 1.78);
        time("lines", &mut || drop(std::hint::black_box(f.lines())));
    }
}
