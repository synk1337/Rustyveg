//! The hand of a camera operator: given where the subject is, where the frame goes.
//!
//! A frame glued to a face shakes with it; one that is averaged over time is late, and never at
//! rest. An operator does neither: the frame stays still while the subject is well placed, then
//! goes with it at an even speed, starting and stopping gently. This is what a path looks like
//! when its speed, the changes of its speed and the jerks of these changes are each kept as close
//! to zero as possible *by their size*, not by their square: most of them are then exactly zero
//! (Grundmann, Kwatra and Essa, "Auto-directed video stabilization with robust L1 optimal camera
//! paths", 2011). It is solved by a few rounds of weighted least squares.

use rveg_core::Curve;

/// Where the subject is at an instant, and how much it counts (0: nobody knows).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Aim {
    pub at: f64,
    pub weight: f64,
}

/// What the operator strives for. Distances are in widths of the frame, times in seconds.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Hand {
    /// How far from the middle the subject may be without the frame moving.
    pub free: f64,
    /// How much moving, changing speed and jerking cost.
    pub cost: [f64; 3],
}

impl Hand {
    /// From lively (0) to calm (1).
    pub fn new(calm: f64) -> Hand {
        let calm = calm.clamp(0.0, 1.0);
        let k = 6.0f64.powf(2.0 * calm - 1.0);
        Hand { free: 0.04 + 0.12 * calm, cost: [0.35 * k, 0.35 * k, 0.08 * k] }
    }
}

/// How much being away from the subject costs (squared widths, per second).
const PULL: f64 = 60.0;
/// Rounds of least squares.
const ROUNDS: usize = 40;
/// Half width of the band of the system: a jerk ties four instants.
const BAND: usize = 3;

/// The path of the frame for a subject seen every `dt` seconds. Without any sighting, it stays at
/// the place of the first.
pub fn path(aims: &[Aim], dt: f64, hand: Hand) -> Vec<f64> {
    let n = aims.len();
    let known: Vec<f64> = aims.iter().filter(|a| a.weight > 0.0).map(|a| a.at).collect();
    if known.is_empty() {
        // Nobody: where it would be.
        return vec![aims.first().map_or(0.5, |a| a.at); n];
    }
    // The middle of where the subject goes, when the frame can take all of it without moving.
    let (lo, hi) = known.iter().fold((f64::MAX, f64::MIN), |(l, h), v| (l.min(*v), h.max(*v)));
    if hi - lo <= 2.0 * hand.free || n <= BAND {
        let mut sorted = known;
        sorted.sort_by(f64::total_cmp);
        return vec![sorted[sorted.len() / 2].clamp(hi - hand.free, (lo + hand.free).max(hi - hand.free)); n];
    }
    // The way to go without a hand: straight from a sighting to the next.
    let mut x = straight(aims);
    // The differences whose sizes are kept small: speed, change of speed, jerk.
    let rows: [(&[f64], f64); 3] = [(&[-1.0, 1.0], 1.0), (&[1.0, -2.0, 1.0], 1.0 / dt), (&[-1.0, 3.0, -3.0, 1.0], 1.0 / (dt * dt))];
    for round in 0..ROUNDS {
        let least = (0.05 * 0.75f64.powi(round as i32)).max(1e-5);
        let mut a = vec![[0.0; BAND + 1]; n];
        let mut b = vec![0.0; n];
        for (i, aim) in aims.iter().enumerate() {
            let w = 2.0 * PULL * dt * aim.weight;
            a[i][0] += w + 1e-9;
            // The subject pulls from the edge of where it is free.
            b[i] += w * x[i].clamp(aim.at - hand.free, aim.at + hand.free) + 1e-9 * x[i];
        }
        for ((row, scale), cost) in rows.iter().zip(hand.cost) {
            for i in 0..n + 1 - row.len() {
                let size = row.iter().zip(&x[i..]).map(|(r, x)| r * x).sum::<f64>().abs();
                let w = cost * scale / size.max(least);
                for (p, rp) in row.iter().enumerate() {
                    for (q, rq) in row.iter().enumerate().skip(p) {
                        a[i + p][q - p] += w * rp * rq;
                    }
                }
            }
        }
        solve(&mut a, &mut b);
        x = b;
    }
    x
}

/// From a sighting to the next, in a straight line.
fn straight(aims: &[Aim]) -> Vec<f64> {
    let seen: Vec<usize> = (0..aims.len()).filter(|i| aims[*i].weight > 0.0).collect();
    (0..aims.len())
        .map(|i| {
            let k = seen.partition_point(|s| *s <= i);
            match (k.checked_sub(1).map(|k| seen[k]), seen.get(k)) {
                (Some(a), Some(b)) => aims[a].at + (aims[*b].at - aims[a].at) * (i - a) as f64 / (b - a) as f64,
                (Some(a), None) => aims[a].at,
                (None, Some(b)) => aims[*b].at,
                (None, None) => 0.5,
            }
        })
        .collect()
}

/// Solves a symmetric system in place (Cholesky); `a[i][k]`: between the unknowns `i` and `i + k`.
fn solve(a: &mut [[f64; BAND + 1]], b: &mut [f64]) {
    let n = b.len();
    for i in 0..n {
        for k in 1..=BAND.min(i) {
            let l = a[i - k][k];
            a[i][0] -= l * l;
            for q in 1..=BAND - k {
                a[i][q] -= l * a[i - k][k + q];
            }
            b[i] -= l * b[i - k];
        }
        let d = a[i][0].max(1e-300).sqrt();
        a[i][0] = d;
        a[i][1..].iter_mut().for_each(|v| *v /= d);
        b[i] /= d;
    }
    for i in (0..n).rev() {
        for k in 1..=BAND.min(n - 1 - i) {
            b[i] -= a[i][k] * b[i + k];
        }
        b[i] /= a[i][0];
    }
}

/// The fewest strokes that draw a way of `n` instants: where each one starts, and its curve; the last
/// instant ends the last one. `away(a, b, curve)`: how far a stroke from `a` to `b` goes from what is
/// between them, 1 being the furthest allowed; `None` beyond. A frame that starts, goes and stops is
/// made of just these curves.
///
/// Comparing all the ways takes a time that grows with the square of what does not move: a long stroke
/// is taken as it comes, what is between them is drawn in pieces, and what never stops moving for
/// too long is drawn with strokes that are only good.
pub fn strokes(n: usize, away: impl Fn(usize, usize, Curve) -> Option<f64>) -> Vec<(usize, Curve)> {
    let mut out = Vec::new();
    let (mut open, mut a, mut compared) = (0, 0, 0);
    while a + 1 < n {
        let (b, curve) = longest(a, n - 1, &away);
        if b - a >= LONG || compared > MANY {
            out.extend(fewest(open, a, &away));
            out.push((a, curve));
            (open, compared) = (b, compared + a - open);
        } else if b - open > PIECE {
            out.extend(fewest(open, b, &away));
            (open, compared) = (b, compared + b - open);
        }
        a = b;
    }
    if n > 0 {
        out.extend(fewest(open, n - 1, &away));
        out.push((n - 1, Curve::Linear));
    }
    out
}

/// A stroke of this many instants is long: two seconds at 60 frames per second.
const LONG: usize = 120;
/// The ways of this many instants are compared together.
const PIECE: usize = 1_500;
/// The ways of this many instants are compared in all.
const MANY: usize = 20_000;
const CURVES: [Curve; 4] = [Curve::Linear, Curve::Smooth, Curve::Slow, Curve::Fast];

/// The longest stroke from `a`, up to `last`: its end, and its curve.
fn longest(a: usize, last: usize, away: &impl Fn(usize, usize, Curve) -> Option<f64>) -> (usize, Curve) {
    let fits = |b: usize| {
        let all = CURVES.iter().filter_map(|c| Some((away(a, b, *c)?, *c)));
        all.min_by(|x, y| x.0.total_cmp(&y.0)).map(|(_, c)| (b, c))
    };
    let mut good = (a + 1, Curve::Linear);
    let mut bad = last + 1;
    while good.0 < last && bad > last {
        let b = (a + 2 * (good.0 - a)).min(last);
        match fits(b) {
            Some(found) => good = found,
            None => bad = b,
        }
    }
    while bad - good.0 > 1 && good.0 < last {
        let b = good.0.midpoint(bad);
        match fits(b) {
            Some(found) => good = found,
            None => bad = b,
        }
    }
    // It went as far as it could: what comes next started a little before.
    let before = (good.0 < last && good.0 - a >= LONG).then(|| fits(good.0 - LONG / 12)).flatten();
    before.unwrap_or(good)
}

/// The fewest strokes from `start` to `end`, all the ways compared.
fn fewest(start: usize, end: usize, away: &impl Fn(usize, usize, Curve) -> Option<f64>) -> Vec<(usize, Curve)> {
    let n = end + 1 - start;
    let away = |a: usize, b: usize, c: Curve| away(start + a, start + b, c);
    // The best way to the end from each instant: what it costs, the next instant and the curve.
    let mut best = vec![(0.0, 0, Curve::Linear); n];
    for a in (0..n - 1).rev() {
        let last = n - 1 - a;
        let mut found = (f64::MAX, a + 1, Curve::Linear);
        let mut long = 1;
        loop {
            for c in CURVES {
                // Of as many strokes, those that are the closest.
                if let Some(d) = away(a, a + long, c)
                    && 1.0 + 0.4 * d + best[a + long].0 < found.0 - 1e-9
                {
                    found = (1.0 + 0.4 * d + best[a + long].0, a + long, c);
                }
            }
            if long == last {
                break;
            }
            // Not all the long ones: those from the instants beside make up for it.
            long = if long < 160 { long + 1 } else { long * 9 / 8 }.min(last);
        }
        best[a] = found;
    }
    let mut out = Vec::new();
    let mut a = 0;
    while a + 1 < n {
        out.push((start + a, best[a].2));
        a = best[a].1;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const DT: f64 = 0.125;

    fn aims(f: impl Fn(f64) -> f64, seconds: f64) -> Vec<Aim> {
        (0..(seconds / DT) as usize).map(|i| Aim { at: f(i as f64 * DT), weight: 1.0 }).collect()
    }

    #[test]
    fn a_subject_that_moves_little_leaves_the_frame_still() {
        let x = path(&aims(|t| 0.5 + 0.08 * (t * 3.0).sin(), 20.0), DT, Hand::new(0.5));
        assert!(x.iter().all(|v| *v == x[0] && (v - 0.5).abs() < 0.03), "{x:?}");
        assert_eq!(path(&[Aim { at: 0.3, weight: 0.0 }; 9], DT, Hand::new(0.5)), [0.3; 9], "nobody");
        assert_eq!(path(&[Aim { at: 0.3, weight: 1.0 }; 2], DT, Hand::new(0.5)), [0.3; 2]);
    }

    #[test]
    fn the_frame_rests_goes_and_rests() {
        // Still for 5 s, two widths to the right in 4 s, still again; it trembles all along.
        let hand = Hand::new(0.5);
        let x = path(&aims(|t| 1.0 + 0.5 * ((t - 5.0) / 1.0).clamp(0.0, 4.0) + 0.02 * (t * 17.0).sin(), 14.0), DT, hand);
        let speed: Vec<f64> = x.windows(2).map(|w| (w[1] - w[0]) / DT).collect();
        assert!(speed[..24].iter().chain(&speed[84..]).all(|v| v.abs() < 0.02), "it rests: {speed:?}");
        assert!(speed[48..66].iter().all(|v| (v - 0.5).abs() < 0.08), "at the pace of the subject: {speed:?}");
        assert!(speed.windows(2).all(|w| (w[1] - w[0]).abs() < 0.25), "without a jolt: {speed:?}");
        // Always with the subject.
        assert!(x.iter().enumerate().all(|(i, v)| (v - (1.0 + 0.5 * (i as f64 * DT - 5.0).clamp(0.0, 4.0))).abs() < 0.25), "{x:?}");
        // Calmer: it moves less.
        let far = |x: &[f64]| x.windows(3).map(|w| (w[2] - 2.0 * w[1] + w[0]).abs()).sum::<f64>();
        let jumpy = aims(|t| 1.0 + 0.6 * (t * 1.1).sin(), 20.0);
        assert!(far(&path(&jumpy, DT, Hand::new(1.0))) < 0.8 * far(&path(&jumpy, DT, Hand::new(0.0))));
    }

    #[test]
    fn a_subject_out_of_sight_is_waited_for() {
        let mut a = aims(|t| if t < 4.0 { 0.4 } else { 1.4 }, 8.0);
        a[20..44].iter_mut().for_each(|a| *a = Aim { at: 9.0, weight: 0.0 });
        let x = path(&a, DT, Hand::new(0.5));
        assert!(x.iter().all(|v| (0.3..1.5).contains(v)) && x[0] < 0.55 && x[63] > 1.25, "{x:?}");
    }

    #[test]
    fn a_way_is_drawn_with_few_strokes() {
        let drawn = |way: &dyn Fn(f64) -> f64, n: usize, near: f64| {
            let v: Vec<f64> = (0..n).map(|i| way(i as f64)).collect();
            let at = |a: usize, b: usize, c: Curve, i: usize| v[a] + (v[b] - v[a]) * c.shape((i - a) as f64 / (b - a) as f64);
            let s = strokes(n, |a, b, c| Some((a..=b).map(|i| (at(a, b, c, i) - v[i]).abs() / near).fold(0.0, f64::max)).filter(|d| *d <= 1.0));
            // Everything is close to a stroke.
            assert!(s.windows(2).all(|w| (w[0].0..=w[1].0).all(|i| (at(w[0].0, w[1].0, w[0].1, i) - v[i]).abs() <= near)), "{s:?}");
            s
        };
        let still = drawn(&|_| 0.3, 500, 1e-6);
        assert_eq!(still, [(0, Curve::Linear), (499, Curve::Linear)]);
        // It waits, starts, goes, stops, waits.
        let go = |t: f64| match t {
            t if t < 40.0 => 0.0,
            t if t < 60.0 => (t - 40.0).powi(2) / 40.0,
            t if t < 100.0 => 10.0 + t - 60.0,
            t if t < 120.0 => 60.0 - (120.0 - t).powi(2) / 40.0,
            _ => 60.0,
        };
        let s = drawn(&go, 200, 0.3);
        assert!(s.len() <= 7, "{s:?}");
        let smooth = drawn(&|t| Curve::Smooth.shape((t - 20.0) / 60.0), 100, 0.002);
        assert!(smooth.len() <= 4 && smooth.iter().any(|(_, c)| *c == Curve::Smooth), "{smooth:?}");
        assert_eq!(drawn(&|t| t, 1, 0.1), [(0, Curve::Linear)]);
        assert!(drawn(&|t| t, 0, 0.1).is_empty());
    }

    #[test]
    fn hours_that_hardly_move_are_drawn_at_once() {
        // Two seconds of movement every `every` instants, at rest in between.
        let every = |i: usize, every: usize| (i / every) as f64 + Curve::Smooth.shape((i % every) as f64 / 120.0);
        let turning = |i: usize| (i as f64 / 90.0).sin() + (i as f64 / 37.0).sin() * 0.3;
        for (n, rest, most) in [(6_000, 1_500, 25), (216_000, 10_000, 130), (6_000, 0, 400), (100_000, 0, 9_000)] {
            let v: Vec<f64> = (0..n).map(|i| if rest > 0 { every(i, rest) } else { turning(i) }).collect();
            let started = std::time::Instant::now();
            let s = strokes(n, |a, b, c| {
                (a..=b).try_fold(0.0, |most: f64, i| {
                    let d = (v[a] + (v[b] - v[a]) * c.shape((i - a) as f64 / (b - a) as f64) - v[i]).abs() / 0.003;
                    (d <= 1.0).then_some(most.max(d))
                })
            });
            assert!(started.elapsed().as_secs() < 20, "{n} instants: {:?}", started.elapsed());
            println!("{n} instants: {:?}, {} strokes", started.elapsed(), s.len());
            assert!(s.len() <= most && s[0].0 == 0 && s[s.len() - 1].0 == n - 1 && s.is_sorted_by(|a, b| a.0 < b.0), "{} strokes: {s:?}", s.len());
        }
    }
}
