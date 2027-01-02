//! What is seen of a flat surface whose four corners are known in each picture: all of it, but what passes in
//! front (a hand, someone, a post). It is followed as any object is ([`crate::cutout`]); this finds it in the first
//! picture, and finds again the pieces that are forgotten when something cuts it in two.

use rveg_core::plane::Warp;

use crate::Trouble;
use crate::cutout::{Eye, MASK_SIDE, PICTURE_SIDE, Seen, Told, share, tidy};

/// The corners of a surface in a picture, from 0 to 1 across it and down it.
pub type Corners = [[f32; 2]; 4];

/// Places looked at on each side of a surface.
const SIDE: usize = 64;

/// What a surface looks like by itself, place by place, as it was last seen.
#[derive(Clone, Default)]
pub struct Look(Vec<Option<[f32; 3]>>);

/// A surface in a picture, place by place.
struct Spread {
    /// Where each place is in the picture, from 0 to 1. `None`: out of it.
    at: Vec<Option<[f32; 2]>>,
    color: Vec<[f32; 3]>,
}

impl Spread {
    fn of(rgb: &[u8], corners: &Corners) -> Option<Spread> {
        let onto = Warp::onto(&corners.map(|c| c.map(f64::from)))?;
        let place = |i: usize| {
            let p = [i % SIDE, i / SIDE].map(|v| (v as f64 + 0.5) / SIDE as f64);
            onto.apply(p).map(|p| p.map(|v| v as f32)).filter(|p| p.iter().all(|v| (0.0..1.0).contains(v)))
        };
        let at: Vec<_> = (0..SIDE * SIDE).map(place).collect();
        let color = at.iter().map(|p| p.map_or([0.0; 3], |p| {
            let [x, y] = p.map(|v| ((v * PICTURE_SIDE as f32) as usize).clamp(1, PICTURE_SIDE - 2));
            let mut sum = [0.0; 3];
            for k in 0..9 {
                let i = 3 * ((y + k / 3 - 1) * PICTURE_SIDE + x + k % 3 - 1);
                (0..3).for_each(|c| sum[c] += f32::from(rgb[i + c]) / (9.0 * 255.0));
            }
            sum
        })).collect();
        Some(Spread { at, color })
    }

    /// At each place, whether `mask` is above 0 there.
    fn covered(&self, mask: &[f32]) -> Vec<bool> {
        let cell = |v: f32| ((v * MASK_SIDE as f32) as usize).min(MASK_SIDE - 1);
        self.at.iter().map(|p| p.is_some_and(|[x, y]| mask[cell(y) * MASK_SIDE + cell(x)] > 0.0)).collect()
    }

    /// What the surface is like at each place, as what is seen of it (`covered`) tells: of one color, lighter on a side
    /// maybe; or as it was before (`look`), in another light. `None`: it does not look like anything.
    fn expected(&self, covered: &[bool], look: &Look) -> Option<Expected> {
        /// What changes more than this from a place to the next says nothing.
        const PLAIN: f32 = 0.025;
        let plain = |i: usize, _: usize| Some([(i % SIDE) as f32 / SIDE as f32 - 0.5, (i / SIDE) as f32 / SIDE as f32 - 0.5]);
        let before = |i: usize, c: usize| look.0.get(i).copied().flatten().map(|l| [l[c] - 0.5, 0.0]);
        let ways: [&dyn Fn(usize, usize) -> Option<[f32; 2]>; 2] = [&plain, &before];
        ways.iter().filter_map(|way| self.fitted(covered, *way)).min_by(|a, b| a.off.total_cmp(&b.off)).filter(|e| e.off < PLAIN)
    }

    /// The colors as `a + b·x + c·y` where `of` gives x and y at a place, for a channel.
    fn fitted(&self, covered: &[bool], of: &dyn Fn(usize, usize) -> Option<[f32; 2]>) -> Option<Expected> {
        let mut color = vec![Some([0.0f32; 3]); SIDE * SIDE];
        for c in 0..3 {
            let (mut kept, mut line) = (f32::MAX, [0.0f64; 3]);
            // Several times: without what was the farthest from it, as someone in front taken for the surface.
            for _ in 0..4 {
                let (mut m, mut v, mut n) = ([[0.0f64; 3]; 3], [0.0f64; 3], 0);
                for i in (0..covered.len()).filter(|i| covered[*i]) {
                    let Some([x, y]) = of(i, c) else { continue };
                    let (r, z) = ([1.0, f64::from(x), f64::from(y)], f64::from(self.color[i][c]));
                    if (value(&line, [x, y]) - self.color[i][c]).abs() > kept {
                        continue;
                    }
                    (0..3).for_each(|a| (0..3).for_each(|b| m[a][b] += r[a] * r[b]));
                    (0..3).for_each(|a| v[a] += r[a] * z);
                    n += 1;
                }
                if n < SIDE {
                    return None;
                }
                // It leans on nothing unless it has to.
                (1..3).for_each(|a| m[a][a] += 1e-3 * n as f64);
                line = solved(m, v)?;
                kept = (2.5 * part((0..covered.len()).filter(|i| covered[*i]).filter_map(|i| Some((value(&line, of(i, c)?) - self.color[i][c]).abs())), 0.6)?).max(0.01);
            }
            for (i, color) in color.iter_mut().enumerate() {
                // Never seen there: nobody knows.
                *color = color.and_then(|mut color| {
                    color[c] = value(&line, of(i, c)?);
                    Some(color)
                });
            }
        }
        let far: Vec<f32> = color.iter().zip(&self.color).map(|(e, c)| e.map_or(f32::MAX, |e| (0..3).map(|k| (e[k] - c[k]).abs()).fold(0.0, f32::max))).collect();
        let off = part((0..covered.len()).filter(|i| covered[*i] && far[*i] < f32::MAX).map(|i| far[i]), 0.6)?;
        // In the same measure for all: what the surface itself goes up to.
        let most = (4.5 * off).max(0.03);
        Some(Expected { off, color, strange: far.into_iter().map(|d| d / most).collect() })
    }

    /// Whether these places are the surface itself, only darker: a shadow falls on it.
    fn is_shadow(&self, places: &[usize], expected: &Expected) -> bool {
        let light = |c: usize| part(places.iter().filter_map(|i| Some(self.color[*i][c] / expected.color[*i]?[c].max(0.02))), 0.5).unwrap_or(0.0);
        let bright = part(places.iter().filter_map(|i| Some(expected.color[*i]?[1])), 0.5).unwrap_or(0.0);
        let light = [0, 1, 2].map(light);
        let (least, most) = (light.iter().copied().fold(f32::MAX, f32::min), light.iter().copied().fold(0.0, f32::max));
        bright > 0.2 && least > 0.3 && most < 1.0 && most - least < 0.12
    }
}

/// What a surface is like, place by place.
struct Expected {
    /// How far most of what is seen of it is from that.
    off: f32,
    color: Vec<Option<[f32; 3]>>,
    /// How far each place is from it: 1 is still the surface.
    strange: Vec<f32>,
}

/// The value that `k` (0 to 1) of them do not reach.
fn part(all: impl Iterator<Item = f32>, k: f32) -> Option<f32> {
    let mut all: Vec<f32> = all.collect();
    all.sort_by(f32::total_cmp);
    all.get((all.len() as f32 * k) as usize).copied()
}

fn value(line: &[f64; 3], [x, y]: [f32; 2]) -> f32 {
    (line[0] + line[1] * f64::from(x) + line[2] * f64::from(y)) as f32
}

/// `m`·x = `v` (Cramer).
fn solved(m: [[f64; 3]; 3], v: [f64; 3]) -> Option<[f64; 3]> {
    let det = |m: &[[f64; 3]; 3]| m[0][0] * (m[1][1] * m[2][2] - m[1][2] * m[2][1]) - m[0][1] * (m[1][0] * m[2][2] - m[1][2] * m[2][0]) + m[0][2] * (m[1][0] * m[2][1] - m[1][1] * m[2][0]);
    let all = det(&m);
    (all.abs() > 1e-12).then(|| std::array::from_fn(|k| {
        let mut n = m;
        (0..3).for_each(|r| n[r][k] = v[r]);
        det(&n) / all
    }))
}

impl Look {
    /// That of the surface whose corners are at `corners` in a picture where `mask` is what is seen of it.
    pub fn of(rgb: &[u8], corners: &Corners, mask: &[f32]) -> Look {
        let mut look = Look::default();
        if let Some(s) = Spread::of(rgb, corners) {
            look.learn(&s, &s.covered(mask));
        }
        look
    }

    /// Takes in what is seen of the surface.
    fn learn(&mut self, s: &Spread, covered: &[bool]) {
        self.0.resize(SIDE * SIDE, None);
        // Not right beside what is in front of it.
        for i in (0..SIDE * SIDE).filter(|i| beside(*i).all(|n| covered[n])) {
            self.0[i] = Some(s.color[i]);
        }
    }
}

/// A place and those around it, on the surface.
fn beside(i: usize) -> impl Iterator<Item = usize> {
    let (x, y) = (i % SIDE, i / SIDE);
    (y.saturating_sub(1)..(y + 2).min(SIDE)).flat_map(move |v| (x.saturating_sub(1)..(x + 2).min(SIDE)).map(move |u| v * SIDE + u))
}

/// The middle of the largest patch of `places`, and that patch. `None`: there are only slivers.
fn largest(places: &[bool]) -> Option<(usize, Vec<usize>)> {
    /// In places.
    const LEAST: usize = 16;
    // How deep each one is in it.
    let mut depth = vec![0u32; places.len()];
    let mut now: Vec<bool> = places.to_vec();
    while now.contains(&true) {
        (0..now.len()).filter(|i| now[*i]).for_each(|i| depth[i] += 1);
        now = (0..now.len()).map(|i| now[i] && beside(i).all(|n| now[n])).collect();
    }
    let mut seen = vec![false; places.len()];
    let mut best: Option<Vec<usize>> = None;
    for start in 0..places.len() {
        // One place wide, it is the edge of something.
        if depth[start] < 2 || std::mem::replace(&mut seen[start], true) {
            continue;
        }
        let (mut patch, mut next) = (vec![start], 0);
        while let Some(&i) = patch.get(next) {
            next += 1;
            for n in beside(i) {
                if depth[n] > 1 && !std::mem::replace(&mut seen[n], true) {
                    patch.push(n);
                }
            }
        }
        if best.as_ref().is_none_or(|b| patch.len() > b.len()) {
            best = Some(patch);
        }
    }
    let patch = best.filter(|b| b.len() >= LEAST)?;
    Some((patch.iter().copied().max_by_key(|i| depth[*i])?, patch))
}

/// Whether a piece is one of those looked for: the piece, the patch it was found from, the places that would change.
type Fits<'a> = &'a dyn Fn(&[f32], &[usize], &[usize]) -> bool;

impl Eye<'_, '_> {
    /// What is seen of a surface in a picture where it is not followed yet, above 0. `look`: what it looks like by
    /// itself from now on.
    pub fn bare(&mut self, seen: &Seen, rgb: &[u8], corners: &Corners, look: &mut Look) -> Result<Vec<f32>, Trouble> {
        let surface = within(corners);
        // Something may be in front of its middle: it is pointed at in several places, and framed.
        let on = |u: f32, v: f32| [0, 1].map(|i| (1.0 - v) * ((1.0 - u) * corners[0][i] + u * corners[1][i]) + v * ((1.0 - u) * corners[3][i] + u * corners[2][i]));
        let least = [0, 1].map(|i| corners.iter().map(|c| c[i]).fold(1.0, f32::min).max(0.0));
        let most = [0, 1].map(|i| corners.iter().map(|c| c[i]).fold(0.0, f32::max).min(1.0));
        let mut told = vec![Told { clicks: Vec::new(), frame: Some([least, most]) }];
        for (u, v) in [(0.5, 0.5), (0.2, 0.25), (0.8, 0.25), (0.8, 0.75), (0.2, 0.75)] {
            let at = on(u, v);
            if at.iter().all(|v| (0.0..1.0).contains(v)) {
                told.push(Told { clicks: vec![(at, true)], frame: None });
            }
        }
        let mut all = Vec::new();
        for told in &told {
            all.extend(self.guess(seen, told)?.into_iter().map(|f| f.mask));
        }
        let mut mask = best_on(&surface, all);
        self.mend(seen, rgb, corners, &mut mask, look)?;
        Ok(mask)
    }

    /// What is seen of a surface followed up to this picture: `found`, put right; or looked for again when it was lost
    /// (`None`), or when something else was followed. Whether it is not just what was found.
    pub fn bared(&mut self, seen: &Seen, rgb: &[u8], corners: &Corners, found: Option<Vec<f32>>, look: &mut Look) -> Result<(Vec<f32>, bool), Trouble> {
        /// With less than this part of the surface in it, it is something else.
        const LEAST: f32 = 0.08;
        /// Cells of the mask: smaller than this in the picture, a surface is not looked at.
        const SMALL: usize = 30;
        let surface = within(corners);
        if surface.iter().filter(|v| **v > 0.0).count() < SMALL {
            return Ok((found.unwrap_or(surface), false));
        }
        match found.filter(|m| covered(m, &surface) > LEAST) {
            Some(mut mask) => {
                let changed = self.mend(seen, rgb, corners, &mut mask, look)?;
                Ok((mask, changed))
            }
            None => Ok((self.bare(seen, rgb, corners, look)?, true)),
        }
    }

    /// Puts right `mask`, what is seen of a surface: what is in front and was taken for it goes, and the pieces of it
    /// that are missing come back. Whether something changed.
    pub fn mend(&mut self, seen: &Seen, rgb: &[u8], corners: &Corners, mask: &mut [f32], look: &mut Look) -> Result<bool, Trouble> {
        let Some(spread) = Spread::of(rgb, corners) else { return Ok(false) };
        let surface = within(corners);
        let mut changed = false;
        if let Some(expected) = spread.expected(&spread.covered(mask), look) {
            changed = self.uncover(seen, &spread, &surface, &expected, mask)?;
        }
        if let Some(expected) = spread.expected(&spread.covered(mask), look) {
            changed |= self.complete(seen, &spread, &surface, &expected, mask)?;
        }
        look.learn(&spread, &spread.covered(mask));
        Ok(changed)
    }

    /// Takes away from `mask` what does not look like the surface, and goes beyond it: someone, a hand. What does not go
    /// beyond may be on it, as a reflection, or something in the film that a screen shows.
    fn uncover(&mut self, seen: &Seen, spread: &Spread, surface: &[f32], expected: &Expected, mask: &mut [f32]) -> Result<bool, Trouble> {
        let strange: Vec<bool> = expected.strange.iter().map(|s| *s > 1.3 && *s < f32::MAX).collect();
        let fits = |piece: &[f32], patch: &[usize], new: &[usize]| {
            // In cells of the mask.
            let beyond = piece.iter().zip(surface).filter(|(p, s)| **p > 0.0 && **s < -3.0).count();
            let odd = new.iter().filter(|i| strange[**i]).count();
            beyond > 60 && odd * 10 >= new.len() * 7 && !spread.is_shadow(patch, expected)
        };
        self.pieces(seen, spread, &strange, true, mask, &fits, &|m, p, _| m.min(-p))
    }

    /// Adds to `mask` the pieces of the surface that are missing: those that look like the rest of it.
    fn complete(&mut self, seen: &Seen, spread: &Spread, surface: &[f32], expected: &Expected, mask: &mut [f32]) -> Result<bool, Trouble> {
        let like: Vec<bool> = expected.strange.iter().map(|s| *s < 1.0).collect();
        // A piece of the surface, and nothing of what is in front.
        let fits = |_: &[f32], _: &[usize], new: &[usize]| new.iter().filter(|i| like[**i]).count() * 20 >= new.len() * 17;
        self.pieces(seen, spread, &like, false, mask, &fits, &|m, p, i| m.max(p.min(surface[i] + 1.0)))
    }

    /// Changes in `mask` the pieces around the patches of `places` where it is above 0 or not (`covered`): the AI says
    /// how far each one goes, `fits` whether it is one, and `with` what becomes of each cell. Whether there were some.
    #[expect(clippy::too_many_arguments)]
    fn pieces(&mut self, seen: &Seen, spread: &Spread, places: &[bool], covered: bool, mask: &mut [f32], fits: Fits, with: &dyn Fn(f32, f32, usize) -> f32) -> Result<bool, Trouble> {
        /// Pieces looked for in a picture.
        const MOST: usize = 4;
        let inner = |i: usize| (1..SIDE - 1).contains(&(i % SIDE)) && (1..SIDE - 1).contains(&(i / SIDE)) && spread.at[i].is_some();
        let mut now = spread.covered(mask);
        let mut left: Vec<bool> = (0..places.len()).map(|i| places[i] && now[i] == covered && inner(i)).collect();
        let mut found = false;
        for _ in 0..MOST {
            let Some((middle, patch)) = largest(&left) else { break };
            let Some(at) = spread.at[middle] else { break };
            let guesses = self.guess(seen, &Told { clicks: vec![(at, true)], frame: None })?;
            let best = guesses.iter().filter_map(|f| {
                let new: Vec<usize> = spread.covered(&f.mask).iter().zip(&now).enumerate().filter(|(_, (c, now))| **c && **now == covered).map(|(i, _)| i).collect();
                let whole = patch.iter().filter(|i| new.binary_search(i).is_ok()).count();
                (whole * 10 >= patch.len() * 7 && fits(&f.mask, &patch, &new)).then_some((new.len(), &f.mask))
            });
            if let Some((_, piece)) = best.max_by_key(|(n, _)| *n) {
                mask.iter_mut().zip(piece).enumerate().for_each(|(i, (m, p))| *m = with(*m, *p, i));
                now = spread.covered(mask);
                found = true;
            }
            patch.into_iter().flat_map(beside).for_each(|i| left[i] = false);
            left.iter_mut().zip(&now).for_each(|(l, now)| *l &= *now == covered);
        }
        Ok(found)
    }
}

/// How far each place of the grid is inside four corners (0 to 1 across the picture and down it), in cells; below 0
/// outside.
fn within(corners: &Corners) -> Vec<f32> {
    let q = corners.map(|c| c.map(|v| v * MASK_SIDE as f32 - 0.5));
    let area: f32 = (0..4).map(|k| q[k][0] * q[(k + 1) % 4][1] - q[(k + 1) % 4][0] * q[k][1]).sum();
    let far = |p: [f32; 2]| {
        let side = |k: usize| {
            let (a, b) = (q[k], q[(k + 1) % 4]);
            let d = [b[0] - a[0], b[1] - a[1]];
            (d[0] * (p[1] - a[1]) - d[1] * (p[0] - a[0])) * area.signum() / d[0].hypot(d[1]).max(1e-6)
        };
        (0..4).map(side).fold(f32::MAX, f32::min)
    };
    (0..MASK_SIDE * MASK_SIDE).map(|i| far([(i % MASK_SIDE) as f32, (i / MASK_SIDE) as f32])).collect()
}

/// The part of `surface` that `mask` covers.
fn covered(mask: &[f32], surface: &[f32]) -> f32 {
    let size = surface.iter().filter(|v| **v > 0.0).count() as f32;
    mask.iter().zip(surface).filter(|(m, s)| **m > 0.0 && **s > 0.0).count() as f32 / size.max(1.0)
}

/// Of `all` that may be there, what is seen of `surface`: the one that is the most like it, kept within it.
fn best_on(surface: &[f32], all: Vec<Vec<f32>>) -> Vec<f32> {
    let like = all.iter().map(|m| share(m, surface)).enumerate().max_by(|a, b| a.1.total_cmp(&b.1)).filter(|b| b.1 > 0.3);
    // A part of something larger, as a wall: it is there over most of the surface.
    let larger = || all.iter().map(|m| covered(m, surface)).enumerate().max_by(|a, b| a.1.total_cmp(&b.1)).filter(|b| b.1 > 0.5);
    let Some((k, _)) = like.or_else(larger) else { return surface.to_vec() };
    let mut mask: Vec<f32> = all[k].iter().zip(surface).map(|(m, s)| m.min(*s)).collect();
    tidy(&mut mask);
    mask
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_is_in_front_of_a_surface_is_left_out() {
        let corners = [[0.3, 0.2], [0.8, 0.25], [0.75, 0.7], [0.35, 0.8]];
        let surface = within(&corners);
        let at = |x: f32, y: f32| surface[(y * MASK_SIDE as f32) as usize * MASK_SIDE + (x * MASK_SIDE as f32) as usize];
        assert!(at(0.5, 0.5) > 35.0 && at(0.1, 0.5) < -40.0 && at(0.5, 0.95) < -35.0);
        let turned = within(&[corners[3], corners[2], corners[1], corners[0]]);
        assert!(surface.iter().zip(&turned).all(|(a, b)| (a - b).abs() < 1e-3));
        // Someone stands in front of it.
        let someone = |i: usize| (i % MASK_SIDE).abs_diff(120) < 20 && i / MASK_SIDE > 90;
        let mask = |f: &dyn Fn(usize) -> bool| -> Vec<f32> { (0..MASK_SIDE * MASK_SIDE).map(|i| if f(i) { 3.0 } else { -4.0 }).collect() };
        let count = |m: &[f32], f: &dyn Fn(usize) -> bool| m.iter().enumerate().filter(|(i, v)| **v > 0.0 && f(*i)).count();
        let (own, wall) = (mask(&|i| surface[i] > -1.5 && !someone(i)), mask(&|i| !someone(i)));
        for all in [vec![mask(&someone), own.clone(), wall.clone()], vec![mask(&someone), wall]] {
            let seen = best_on(&surface, all);
            assert_eq!(count(&seen, &someone), 0);
            assert_eq!(count(&seen, &|i| surface[i] <= 0.0), 0, "no more than the surface");
            assert_eq!(count(&seen, &|_| true), count(&surface, &|i| !someone(i)));
        }
        // Nothing like it: all of it.
        assert_eq!(best_on(&surface, vec![mask(&someone)]), surface);
    }

    #[test]
    fn a_shadow_is_told_from_what_is_in_front() {
        let corners = [[0.2, 0.3], [0.8, 0.3], [0.8, 0.7], [0.2, 0.7]];
        let all = vec![1.0; MASK_SIDE * MASK_SIDE];
        // A board lit from the left, and something over a part of it that gives it these colors.
        let strange = |over: &dyn Fn([f32; 3]) -> [f32; 3]| {
            let rgb: Vec<u8> = (0..PICTURE_SIDE * PICTURE_SIDE).flat_map(|i| {
                let [x, y] = [i % PICTURE_SIDE, i / PICTURE_SIDE].map(|v| v as f32 / PICTURE_SIDE as f32);
                let board = [0.8, 0.85, 0.7].map(|v| v * (1.0 - 0.2 * x));
                let here = (0.6..0.75).contains(&x) && y > 0.4;
                (if here { over(board) } else { board }).map(|v| (v * 255.0) as u8)
            }).collect();
            let s = Spread::of(&rgb, &corners).unwrap();
            let expected = s.expected(&s.covered(&all), &Look::default()).unwrap();
            let (middle, patch) = largest(&expected.strange.iter().map(|v| *v > 1.3).collect::<Vec<_>>()).unwrap();
            assert!((0.63..0.72).contains(&s.at[middle].unwrap()[0]), "{:?}", s.at[middle]);
            s.is_shadow(&patch, &expected)
        };
        assert!(strange(&|c| c.map(|v| 0.6 * v)));
        assert!(!strange(&|_| [0.75, 0.5, 0.4]), "a hand");
        assert!(!strange(&|c| c.map(|v| 0.1 * v)), "someone in black");
        assert!(!strange(&|c| c.map(|v| (1.25 * v).min(1.0))), "lighter");
    }

    /// A picture of a white board with a little shade, someone dark in front of its left part, and a post.
    #[test]
    fn a_piece_that_was_forgotten_looks_like_the_rest() {
        let corners = [[0.2, 0.3], [0.8, 0.3], [0.8, 0.7], [0.2, 0.7]];
        let post = |x: f32| (0.6..0.63).contains(&x);
        let picture = |light: f32, drawn: &dyn Fn(f32, f32) -> f32| -> Vec<u8> {
            (0..PICTURE_SIDE * PICTURE_SIDE).flat_map(|i| {
                let [x, y] = [i % PICTURE_SIDE, i / PICTURE_SIDE].map(|v| v as f32 / PICTURE_SIDE as f32);
                let v = if post(x) { 0.1 } else { light * drawn(x, y) };
                [(v * 250.0) as u8; 3]
            }).collect()
        };
        let mask = |f: &dyn Fn(f32) -> bool| -> Vec<f32> { (0..MASK_SIDE * MASK_SIDE).map(|i| if f((i % MASK_SIDE) as f32 / MASK_SIDE as f32) { 1.0 } else { -1.0 }).collect() };
        let (left, all) = (mask(&|x| x < 0.6), mask(&|x| !post(x)));
        let missing = |rgb: &[u8], look: &Look| {
            let s = Spread::of(rgb, &corners).unwrap();
            let covered = s.covered(&left);
            let expected = s.expected(&covered, look)?;
            let places: Vec<bool> = expected.strange.iter().zip(&covered).map(|(l, c)| *l < 1.0 && !c).collect();
            largest(&places).map(|(middle, patch)| (s.at[middle].unwrap()[0], patch.len()))
        };
        let (x, size) = missing(&picture(0.9, &|x, _| 1.0 - 0.2 * x), &Look::default()).unwrap();
        assert!((0.63..0.8).contains(&x) && size > SIDE * 8, "{x} {size}");
        // Something drawn on it: it has to be known from before, in another light.
        let drawn = |x: f32, y: f32| if ((x * 31.0) as u32 + (y * 23.0) as u32) % 2 == 0 { 0.9 } else { 0.3 };
        assert_eq!(missing(&picture(0.8, &drawn), &Look::default()), None);
        let (mut look, first) = (Look::default(), Spread::of(&picture(1.0, &drawn), &corners).unwrap());
        look.learn(&first, &first.covered(&all));
        let (x, size) = missing(&picture(0.8, &drawn), &look).unwrap();
        assert!((0.63..0.8).contains(&x) && size > SIDE * 5, "{x} {size}");
    }
}
