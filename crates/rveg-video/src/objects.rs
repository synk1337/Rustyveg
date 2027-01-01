//! The way of a whole object over the pictures, from its outlines and the details inside them.
//!
//! Each says what the other cannot. An outline says where the object is, whatever happened before, but it
//! trembles, and shrinks when something passes in front. Details say to a fraction of a pixel how it
//! moves from a picture to the next ([`shift`]), but little errors add up, and nothing is left of them once
//! the object was hidden. [`way`] finds the path that agrees the most with both, over all the pictures at
//! once: as steady as the details, and never far from the outline.

use rveg_core::outline::{Figure, SIDE};

use crate::tracking::{Motion, Pyramid, Shift, motion_of};

/// What its outline says of an object in a picture, in heights of the picture from its center.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Sight {
    pub middle: [f32; 2],
    /// The side of a square as large as what is seen of it.
    pub size: f32,
    /// What it takes across and down: left, top, right, bottom.
    pub around: [f32; 4],
    /// How much longer it is one way than the other (0: as round as a disc), and which way it leans, in
    /// degrees: an axis, that has no direction.
    pub long: f32,
    pub lean: f32,
}

impl Sight {
    /// Of what is in `figure`, if there is something.
    pub fn of(figure: &Figure) -> Option<Sight> {
        let (aspect, n) = (figure.aspect(), SIDE as f32);
        let (mut total, mut sum, mut spread) = (0.0f64, [0.0f64; 2], [0.0f64; 3]);
        let mut around = [f32::MAX, f32::MAX, f32::MIN, f32::MIN];
        for (y, row) in figure.grid().chunks(SIDE).enumerate() {
            for (x, d) in row.iter().enumerate() {
                // How much of this square is inside.
                let there = (0.5 - d * n).clamp(0.0, 1.0);
                if there > 0.0 {
                    let at = [((x as f32 + 0.5) / n - 0.5) * aspect, (y as f32 + 0.5) / n - 0.5];
                    around = [around[0].min(at[0]), around[1].min(at[1]), around[2].max(at[0]), around[3].max(at[1])];
                    let ([x, y], there) = (at.map(f64::from), f64::from(there));
                    total += there;
                    sum = [sum[0] + there * x, sum[1] + there * y];
                    spread = [spread[0] + there * x * x, spread[1] + there * x * y, spread[2] + there * y * y];
                }
            }
        }
        if total < 1.0 {
            return None;
        }
        let [x, y] = sum.map(|v| v / total);
        let [xx, xy, yy] = [spread[0] / total - x * x, spread[1] / total - x * y, spread[2] / total - y * y];
        let all = (xx + yy).max(1e-9);
        let (across, along) = ((xx - yy) / all, 2.0 * xy / all);
        let size = (total as f32 * aspect).sqrt() / n;
        Some(Sight { middle: [x as f32, y as f32], size, around, long: across.hypot(along) as f32, lean: (0.5 * along.atan2(across)).to_degrees() as f32 })
    }
}

/// How an object moves from picture `a` to picture `b`, by the details that are inside its outline in both;
/// `was`: how it moved just before. `None` when too few of them go together.
pub fn shift(a: (&Pyramid, &Figure, &Sight), b: (&Pyramid, &Figure, &Sight), was: Option<Motion>) -> Option<Shift> {
    /// How far inside the outline details are first taken: on its edge, and where something hides the
    /// object, they are made of both. Closer to it when there are not enough.
    const INSIDE: [f32; 3] = [0.013, 0.006, 0.0];
    /// How many of them there should be.
    const ENOUGH: f32 = 12.0;
    let (from, to) = (a.2, b.2);
    // The same motion as `m`, that brings the middle of the object there.
    let onto = |m: Motion, place: [f32; 2]| {
        let p = Motion { x: 0.0, y: 0.0, ..m }.apply(from.middle);
        Motion { x: place[0] - p[0], y: place[1] - p[1], ..m }
    };
    let mut guesses = vec![onto(was.unwrap_or(Motion::IDENTITY), to.middle)];
    guesses.extend(was.map(|was| onto(was, was.apply(from.middle))));
    guesses.push(Motion::IDENTITY);
    // How far a motion is from that of the outline, in sizes of the object: where something hides one side
    // of it, the other side still goes with it. On a pattern that repeats itself, one step further looks
    // just as good to the details.
    let apart = |m: &Motion| {
        let there = m.apply(from.middle);
        let off = |k: usize| {
            let moved = there[k] - from.middle[k];
            let sides = [to.middle[k] - from.middle[k], to.around[k] - from.around[k], to.around[k + 2] - from.around[k + 2]];
            sides.into_iter().map(|s| (s - moved).abs()).fold(f32::MAX, f32::min)
        };
        off(0).max(off(1)) / from.size
    };
    let mut best: Option<(f32, Shift)> = None;
    for (depth, guess) in INSIDE.into_iter().flat_map(|d| guesses.iter().map(move |g| (d, *g))) {
        let depth = depth.min(0.1 * from.size);
        let Some(s) = motion_of(a.0, b.0, from.around, &|u, v| a.1.distance(u, v) < -depth, &|u, v| b.1.distance(u, v) < 0.004, guess) else { continue };
        let good = (s.agree as f32 / ENOUGH).min(1.0) * s.share() / (1.0 + (apart(&s.motion) / 0.04).powi(2));
        if best.is_none_or(|b| good > b.0) {
            best = Some((good, s));
        }
        if good > 0.7 {
            break;
        }
    }
    best.filter(|b| b.0 > 0.05).map(|b| b.1)
}

/// Where an object is in each picture.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Way {
    /// Where its middle is, in heights of the picture from its center; its size ([`Sight::size`]), and how
    /// far it is turned since the picture where it was shown.
    pub path: Vec<Motion>,
    /// How much of it is seen: 0 when it is hidden, 1 for all of it.
    pub seen: Vec<f32>,
}

/// A value that is known in some pictures, and how much that counts.
type Hint = Option<(f64, f64)>;

/// A curve that is near `places` in the pictures where they are known, and goes by `steps` from a picture to
/// the next where they are. Where nothing is known, it goes on as it went (`onward`: how much it is held to
/// that, for each picture), or stays where it is (`still`).
fn curve(places: &[Hint], steps: &[Hint], onward: &[f64], still: f64) -> Vec<f64> {
    let n = places.len();
    // What is left over is the least where a symmetrical system is solved: its diagonal and the two beside.
    let (mut a, mut y) = (vec![[1e-12, 0.0, 0.0]; n], vec![0.0; n]);
    for i in 0..n {
        if let Some((v, w)) = places[i] {
            a[i][0] += w;
            y[i] += w * v;
        }
        if i + 1 < n {
            let (v, w) = steps.get(i).copied().flatten().unwrap_or_default();
            a[i][0] += w + still;
            a[i + 1][0] += w + still;
            a[i][1] -= w + still;
            y[i] -= w * v;
            y[i + 1] += w * v;
        }
        if i + 2 < n {
            let w = onward[i];
            a[i][0] += w;
            a[i + 1][0] += 4.0 * w;
            a[i + 2][0] += w;
            a[i][1] -= 2.0 * w;
            a[i + 1][1] -= 2.0 * w;
            a[i][2] += w;
        }
    }
    for i in 0..n {
        let [p, q, r] = a[i];
        if i + 1 < n {
            a[i + 1][0] -= q / p * q;
            a[i + 1][1] -= q / p * r;
            y[i + 1] -= q / p * y[i];
        }
        if i + 2 < n {
            a[i + 2][0] -= r / p * r;
            y[i + 2] -= r / p * y[i];
        }
    }
    let mut x = vec![0.0; n + 2];
    for i in (0..n).rev() {
        x[i] = (y[i] - a[i][1] * x[i + 1] - a[i][2] * x[i + 2]) / a[i][0];
    }
    x.truncate(n);
    x
}

/// How much a gap of `r` still counts when `usual` is a common one: much less when it is far more.
fn doubted(r: f64, usual: f64) -> f64 {
    (1.0 + (r / usual).powi(2)).powi(-2)
}

/// The way of an object seen in these pictures (`fps` of them per second), from its outlines and how it
/// moves from each one to the next. It was shown in picture `shown`.
///
/// Everything is weighed against a place given by a good outline, which counts for 1: a motion that is
/// known ten times better counts for a hundred.
pub fn way(sights: &[Option<Sight>], shifts: &[Option<Shift>], shown: usize, fps: f64) -> Way {
    /// How high the pictures are where details are looked for, and how far one is off there.
    const HEIGHT: f64 = 720.0;
    const OFF: f64 = 0.33;
    /// How much motions count over places: more than they are better known, as they do not tremble.
    const MOTION: f64 = 2.25;
    /// A good outline is right to this part of the size of the object, for its place and for its size, and
    /// to so many degrees.
    const PLACE: f64 = 0.01;
    const SIZE: f64 = 0.04;
    const LEAN: f64 = 3.0;
    let n = sights.len();
    let steps = n.saturating_sub(1);
    let shifts: Vec<Option<Shift>> = (0..steps).map(|i| shifts.get(i).copied().flatten()).collect();
    let per_step = |f: &dyn Fn(usize, &Shift) -> (f64, f64)| -> Vec<Hint> { (0..steps).map(|i| shifts[i].as_ref().map(|s| f(i, s))).collect() };
    let onward: Vec<f64> = {
        let pace = 60.0 * (fps / 30.0).powi(4);
        (0..n).map(|i| if (i..(i + 2).min(steps)).any(|i| shifts[i].is_none()) { pace } else { 0.01 * pace }).collect()
    };
    // Details that do not go together: it turns, or changes shape, and they say less of it as a whole.
    let together = |s: &Shift| MOTION * ((f64::from(s.share()) - 0.5) / 0.45).clamp(0.1, 1.0).powi(2);
    // By how much they may be wrong on how it grows and turns: less when they are many, and far apart.
    let wrong = |s: &Shift| OFF / (f64::from(s.spread).max(1e-4) * HEIGHT * (s.agree as f64).sqrt());

    // Its size first. An outline is smaller than it when something hides a part of it, and may take in for a
    // moment what is beside it. Where it was shown, it is as it is meant.
    let sizes: Vec<Option<f64>> = sights.iter().map(|s| s.map(|s| f64::from(s.size).ln())).collect();
    let grows = |s: &Shift| f64::from(s.motion.scale).ln();
    let mut was = sizes.iter().flatten().next().copied().unwrap_or(0.0);
    let mut size: Vec<f64> = sizes.iter().map(|s| { was = s.unwrap_or(was); was }).collect();
    let mut off = vec![0.0; steps];
    for round in 0..30 {
        let weight = |i: usize, r: f64| {
            let (usual, least) = if r > 0.0 { (0.08, 0.02) } else { (0.05, 1e-4) };
            // Gently at first: none is left out too soon.
            let w = if round < 6 { (usual / r.abs().max(1e-9)).min(1.0) } else { doubted(r, usual).max(least) };
            if i == shown { 10.0 * w.max(0.3) } else { w }
        };
        let places: Vec<Hint> = (0..n).map(|i| sizes[i].map(|s| (s, weight(i, s - size[i])))).collect();
        let steps = per_step(&|i, s| (grows(s), together(s) * (SIZE / (wrong(s) + 0.001)).powi(2) / (1.0 + off[i])));
        size = curve(&places, &steps, &onward, 10.0);
        off = shifts.iter().enumerate().map(|(i, s)| s.as_ref().map_or(0.0, |s| ((size[i + 1] - size[i] - grows(s)) / 0.02).powi(2))).collect();
    }

    // How much of it is seen, by its area. Where it is not all there, its middle is not that of what is seen.
    let seen: Vec<f64> = (0..n).map(|i| sizes[i].map_or(0.0, |s| (2.0 * (s - size[i])).exp())).collect();
    // How much it turns or changes shape around a picture, rather than being rigid: the area of its outline
    // changes too, with nothing in front of it.
    let soft = |i: usize| {
        let near: Vec<f64> = (i.saturating_sub(6)..(i + 6).min(steps)).filter_map(|i| shifts[i].as_ref()).map(|s| f64::from(s.share())).collect();
        if near.is_empty() { 0.0 } else { ((0.8 - near.iter().sum::<f64>() / near.len() as f64) / 0.12).clamp(0.0, 1.0) }
    };
    let trust: Vec<f64> = (0..n).map(|i| {
        let fits = seen[i].min(1.0 / seen[i].max(1e-6));
        (-((1.0 - fits) / 0.12).powi(2)).exp().max(0.5 * soft(i) * (2.0 * fits).min(1.0)).max(1e-5)
    }).collect();

    // How far it is turned. An outline longer one way says it too.
    let turns = per_step(&|_, s| (f64::from(s.motion.angle), together(s) * (LEAN / (wrong(s).to_degrees() + 0.05)).powi(2)));
    let start = if trust.get(shown).is_some_and(|t| *t > 0.01) { shown } else { trust.iter().position(|t| *t > 0.5).unwrap_or(0) };
    let straight: Vec<Hint> = (0..n).map(|i| (i == start).then_some((0.0, 1.0))).collect();
    let mut angle = curve(&straight, &turns, &onward, 0.5);
    if let Some(lean) = sights.get(start).copied().flatten().map(|s| f64::from(s.lean)) {
        for _ in 0..8 {
            let places: Vec<Hint> = (0..n).map(|i| {
                let s = sights[i]?;
                let a = f64::from(s.lean) - lean;
                let a = a + 180.0 * ((angle[i] - a) / 180.0).round();
                let w = 0.3 * trust[i] * f64::from(s.long).powi(2) / (1.0 + ((a - angle[i]) / 15.0).powi(2));
                Some(if i == start { (0.0, w.max(1e-3)) } else { (a, w) })
            }).collect();
            angle = curve(&places, &turns, &onward, 0.5);
        }
    }

    // Then where it is.
    let places = |k: usize| -> Vec<Hint> { (0..n).map(|i| Some((f64::from(sights[i]?.middle[k]), trust[i]))).collect() };
    let places = [places(0), places(1)];
    let mut at = [0, 1].map(|k| curve(&places[k], &[], &vec![1e-3; n], 1e-5));
    let mut off = vec![0.0; steps];
    let still = onward.iter().copied().fold(0.0, f64::max) * 0.4 / (fps * fps).max(1.0);
    for _ in 0..10 {
        let moved = |i: usize, s: &Shift| {
            let to = s.motion.apply([at[0][i] as f32, at[1][i] as f32]);
            [0, 1].map(|k| f64::from(to[k]) - at[k][i])
        };
        let weight = |i: usize, s: &Shift| {
            let (far, size) = ((at[0][i] - f64::from(s.middle[0])).hypot(at[1][i] - f64::from(s.middle[1])) / f64::from(s.spread).max(1e-4), size[i].exp());
            let wrong = (0.08f64.powi(2) + 0.2f64.powi(2) * (1.0 + far * far) / s.agree as f64).sqrt() / HEIGHT;
            // What turns, or changes shape, does not go as a whole as its details do.
            let wrong = wrong.hypot(PLACE * size * (1.0 - f64::from(s.share())));
            // Of what is nearly hidden, details are mostly those of what hides it.
            let bare = (seen[i].min(seen[i + 1]) / 0.15).min(1.0);
            MOTION * bare * bare * (PLACE * size / wrong).powi(2) / (1.0 + off[i])
        };
        let next = [0, 1].map(|k| curve(&places[k], &per_step(&|i, s| (moved(i, s)[k], weight(i, s))), &onward, still));
        off = shifts.iter().enumerate().map(|(i, s)| s.as_ref().map_or(0.0, |s| {
            let to = moved(i, s);
            let r = [0, 1].map(|k| next[k][i + 1] - next[k][i] - to[k]);
            (r[0].hypot(r[1]) / (PLACE * size[i].exp())).powi(2)
        })).collect();
        at = next;
    }
    Way {
        path: (0..n).map(|i| Motion { x: at[0][i] as f32, y: at[1][i] as f32, scale: size[i].exp() as f32, angle: angle[i] as f32 }).collect(),
        seen: seen.into_iter().map(|s| s.min(1.0) as f32).collect(),
    }
}
