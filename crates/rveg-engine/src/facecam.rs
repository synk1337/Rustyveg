//! The camera of a player laid over a game: a small picture in the picture, always at the same place.
//!
//! What gives it away is a face that stays small and still while everything else changes, and the
//! straight edges around it, which are there in every picture. Its rectangle is the one whose four
//! sides are the most present, all along their length.

use crate::watch::{Edges, Look, Seen};
use rveg_video::faces::Face;

/// A part of a picture: left, top, right and bottom, from 0 to 1.
pub type Part = [f32; 4];

/// The tallest face of a player's camera, of the height of the picture. Beyond, it is someone who is
/// filmed.
const TALLEST: f32 = 0.3;
/// The least share of the pictures with a face in which it is there.
const PRESENT: f32 = 0.4;
/// The least part of a side that must be an edge.
const SIDE: f32 = 0.55;
/// A side that is the edge of the picture is as good as this.
const BORDER: f32 = 0.75;
/// Candidates kept for each side.
const EACH: usize = 14;

/// Where the player's camera is, and whether there is no doubt: its edges were seen, or everything
/// happens elsewhere than around a face that stays in a corner (someone cut out on the game).
/// Otherwise it is what surrounds a face that stays at the same place, which may be a mistake.
pub fn find(seen: &[Seen]) -> Option<(Part, bool)> {
    let looks: Vec<&Look> = seen.iter().flat_map(|s| &s.looks).collect();
    let face = settled(&looks)?;
    // The longest part has the most to say.
    let edges = seen.iter().map(|s| &s.edges).max_by(|a, b| a.n.total_cmp(&b.n))?;
    if let Some(r) = framed(edges, &face) {
        return Some((r, true));
    }
    let (w, h) = (1.7 * face.w, face.h);
    Some(([(face.x - w).max(0.0), (face.y - 1.1 * h).max(0.0), (face.x + w).min(1.0), (face.y + 1.7 * h).min(1.0)], beside(&looks, &face)))
}

/// Everything happens elsewhere than around this face, which is in a corner.
fn beside(looks: &[&Look], face: &Face) -> bool {
    let corner = (face.x - 0.5).abs() > 0.25 && (face.y - 0.5).abs() > 0.15;
    let far = |l: &&&Look| (l.action[0] - face.x).abs() > 0.2 || (l.action[1] - face.y).abs() > 0.3;
    corner && face.h < 0.2 && 10 * looks.iter().filter(far).count() > 8 * looks.len()
}

/// The face that is always at the same place, if there is one (its middle one, among all its looks).
fn settled(looks: &[&Look]) -> Option<Face> {
    let with = looks.iter().filter(|l| !l.faces.is_empty()).count();
    let small = |f: &&Face| f.h < TALLEST;
    let near = |a: &Face, b: &Face| (a.x - b.x).abs() < 0.8 * a.w && (a.y - b.y).abs() < 0.6 * a.h && (0.6..1.7).contains(&(a.h / b.h));
    // A few hundred looks are enough to tell.
    let some: Vec<&&Look> = looks.iter().step_by(looks.len().div_ceil(400).max(1)).collect();
    let count = |f: &Face| some.iter().filter(|l| l.faces.iter().any(|g| near(f, g))).count();
    let best = some.iter().flat_map(|l| l.faces.iter().filter(small)).max_by_key(|f| count(f))?;
    if (count(best) as f32) < PRESENT * with as f32 * some.len() as f32 / looks.len() as f32 || count(best) < 3 {
        return None;
    }
    let same: Vec<Face> = looks.iter().filter_map(|l| l.faces.iter().find(|g| near(best, g)).copied()).collect();
    let middle = |of: fn(&Face) -> f32| {
        let mut v: Vec<f32> = same.iter().map(of).collect();
        v.sort_by(f32::total_cmp);
        v[v.len() / 2]
    };
    Some(Face { x: middle(|f| f.x), y: middle(|f| f.y), w: middle(|f| f.w), h: middle(|f| f.h), score: count(best) as f32 / some.len() as f32 })
}

/// Lines of edges that are always there, in one direction.
struct Lines {
    /// Lines (the columns, for upright ones) and their length.
    count: usize,
    long: usize,
    /// For each line, how many of its points are such an edge, from its start to each point.
    sums: Vec<u32>,
}

impl Lines {
    /// `at(line, along)`: how strong the edge is there on average.
    fn new(count: usize, long: usize, at: impl Fn(usize, usize) -> f32) -> Lines {
        // An edge stands out from those beside it, or it is only the grain of the picture.
        let clear = |l: usize, y: usize| {
            let v = at(l, y);
            let beside = [l.wrapping_sub(3), l.wrapping_sub(2), l + 2, l + 3].into_iter().filter(|k| *k < count);
            let (sum, n) = beside.fold((0.0, 0.0), |(s, n), k| (s + at(k, y), n + 1.0));
            v > 0.012 && v > 1.7 * sum / f32::max(n, 1.0)
        };
        let mut sums = vec![0; count * (long + 1)];
        for l in 1..count {
            for y in 0..long {
                // The edge can fall between two lines.
                let yes = clear(l, y) || l + 1 < count && clear(l + 1, y);
                sums[l * (long + 1) + y + 1] = sums[l * (long + 1) + y] + u32::from(yes);
            }
        }
        Lines { count, long, sums }
    }

    /// The part of the line `l`, from `a` to `b`, that is an edge.
    fn part(&self, l: usize, a: usize, b: usize) -> f32 {
        if l == 0 || l >= self.count {
            return BORDER;
        }
        let row = &self.sums[l * (self.long + 1)..][..=self.long];
        (row[b.min(self.long)] - row[a.min(self.long)]) as f32 / (b.saturating_sub(a)).max(1) as f32
    }

    /// The best lines from `from` to `to`, judged beside the face, from `a` to `b`.
    fn best(&self, from: usize, to: usize, a: usize, b: usize) -> Vec<usize> {
        let mut all: Vec<(f32, usize)> = (from..=to.min(self.count)).map(|l| (self.part(l, a, b), l)).filter(|(p, _)| *p >= SIDE).collect();
        all.sort_by(|p, q| q.0.total_cmp(&p.0));
        all.into_iter().take(EACH).map(|(_, l)| l).collect()
    }
}

/// The rectangle of edges around the face.
fn framed(e: &Edges, face: &Face) -> Option<Part> {
    let (w, h, n) = (e.w, e.h, e.n.max(1.0));
    if w < 16 || h < 16 || e.n < 2.0 {
        return None;
    }
    let up = Lines::new(w, h, |x, y| e.across[y * w + x] / n);
    let flat = Lines::new(h, w, |y, x| e.down[y * w + x] / n);
    let (fw, fh) = (face.w * w as f32, face.h * h as f32);
    let at = |v: f32, most: usize| v.clamp(0.0, most as f32) as usize;
    let (x0, x1) = (at(face.x * w as f32 - 0.5 * fw, w), at(face.x * w as f32 + 0.5 * fw, w));
    let (y0, y1) = (at(face.y * h as f32 - 0.5 * fh, h), at(face.y * h as f32 + 0.5 * fh, h));
    let (lefts, rights) = (up.best(0, x0, y0, y1), up.best(x1, w, y0, y1));
    let (tops, bottoms) = (flat.best(0, y0, x0, x1), flat.best(y1, h, x0, x1));
    let mut best: Option<(f32, [usize; 4])> = None;
    for &l in &lefts {
        for &r in &rights {
            for &t in &tops {
                for &b in &bottoms {
                    let (rw, rh) = ((r - l) as f32, (b - t) as f32);
                    let real = [l > 0, r < w, t > 0, b < h].iter().filter(|x| **x).count();
                    if real < 2 || rw < 1.4 * fw || rh < 1.2 * fh || !(0.5..2.6).contains(&(rw / rh)) || rw * rh > 0.3 * (w * h) as f32 {
                        continue;
                    }
                    let sides = [up.part(l, t, b), up.part(r, t, b), flat.part(t, l, r), flat.part(b, l, r)];
                    if sides.iter().any(|s| *s < SIDE) {
                        continue;
                    }
                    // Real edges count for more than those of the picture; of two alike, the larger.
                    let score = sides.iter().sum::<f32>() / 4.0 + 0.1 * ((rw * rh) / (w * h) as f32).sqrt();
                    if best.is_none_or(|(s, _)| score > s) {
                        best = Some((score, [l, t, r, b]));
                    }
                }
            }
        }
    }
    let [l, t, r, b] = best?.1;
    Some([l as f32 / w as f32, t as f32 / h as f32, r as f32 / w as f32, b as f32 / h as f32])
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A game that changes all the time, and a picture of `cam` pixels laid over it.
    fn edges(cam: Option<[usize; 4]>) -> Edges {
        let (w, h, n) = (320, 180, 30);
        let mut e = Edges { w, h, n: n as f32, across: vec![0.0; w * h], down: vec![0.0; w * h] };
        for k in 0..n {
            let at = |x: usize, y: usize| match cam {
                Some([l, t, r, b]) if (l..r).contains(&x) && (t..b).contains(&y) => 0.35 + 0.1 * ((x as f32 * 0.09).sin() * (y as f32 * 0.07 + k as f32 * 0.05).cos()),
                _ => 0.5 + 0.4 * ((x as f32 * 0.11 + k as f32 * 1.7).sin() * (y as f32 * 0.13 + k as f32 * 0.9).cos()),
            };
            for y in 0..h {
                for x in 0..w {
                    if x > 0 {
                        e.across[y * w + x] += (at(x, y) - at(x - 1, y)).abs().min(0.15);
                    }
                    if y > 0 {
                        e.down[y * w + x] += (at(x, y) - at(x, y - 1)).abs().min(0.15);
                    }
                }
            }
        }
        e
    }

    fn seen(cam: Option<[usize; 4]>, face: Face) -> Vec<Seen> {
        let looks = (0..40).map(|k| {
            let there = k % 5 != 2;
            let shake = 0.1 * face.w * (k as f32).sin();
            Look { frame: k * 5, faces: if there { vec![Face { x: face.x + shake, ..face }] } else { vec![] }, action: [0.5, 0.5, 0.0] }
        });
        vec![Seen { first: 0, last: 199, step: 5, looks: looks.collect(), cuts: vec![], edges: edges(cam) }]
    }

    #[test]
    fn the_camera_of_a_player_is_found() {
        for cam in [[10, 110, 90, 170], [230, 0, 320, 68], [0, 60, 70, 120]] {
            let [l, t, r, b] = cam.map(|v| v as f32);
            let face = Face { x: (l + r) / 640.0, y: (t + 0.45 * (b - t)) / 180.0, w: 0.06, h: 0.14, score: 0.9 };
            let (found, sure) = find(&seen(Some(cam), face)).unwrap();
            let expected = [l / 320.0, t / 180.0, r / 320.0, b / 180.0];
            assert!(sure && found.iter().zip(expected).all(|(a, b)| (a - b).abs() < 0.013), "{found:?} instead of {expected:?}");
        }
    }

    #[test]
    fn someone_filmed_is_not_a_players_camera() {
        let near = Face { x: 0.5, y: 0.4, w: 0.2, h: 0.45, score: 0.9 };
        assert!(find(&seen(None, near)).is_none(), "a large face");
        // Someone cut out on the game: no edges, only a face that stays there.
        let out = seen(None, Face { x: 0.12, y: 0.8, w: 0.06, h: 0.14, score: 0.9 });
        let (part, sure) = find(&out).unwrap();
        assert!(sure && part[0] < 0.06 && part[2] > 0.18 && part[1] < 0.72 && part[3] > 0.9, "{part:?}");
        // Someone in a corner, and nothing else: they are who is filmed.
        let mut still = out;
        still[0].looks.iter_mut().for_each(|l| l.action = [0.15, 0.85, 0.5]);
        assert!(!find(&still).unwrap().1);
        // Someone who walks across.
        let mut walk = seen(None, Face { x: 0.1, y: 0.4, w: 0.06, h: 0.14, score: 0.9 });
        walk[0].looks.iter_mut().enumerate().for_each(|(k, l)| l.faces.iter_mut().for_each(|f| f.x = 0.1 + 0.02 * k as f32));
        assert!(find(&walk).is_none());
        assert!(find(&[]).is_none());
    }
}
