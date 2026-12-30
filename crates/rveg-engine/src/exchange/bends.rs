//! Curves between the points of an edit: found again from what they draw. A movement does not say the same thing in
//! two programs (one gives how large a picture is, the other what part of it is seen): the handles that draw it
//! here are not those that draw it there. They are looked for, and kept only where they draw it as well as
//! many small straight lines would.

use rveg_core::{Curve, Handles, Time};
use rveg_video::CropRect;

use super::describe::points;

/// Points of a setting, and the handles of what goes from each to the next: `None`, a straight line.
pub(super) type Bent<const N: usize> = Vec<(Time, [f64; N], Option<[Handles; N]>)>;

/// The handles that go nearest to `line` (the part of the time gone by, the height) between its two ends.
pub(super) fn handles(line: &[(f64, f64)]) -> Handles {
    let ends = |line: &[(f64, f64)]| line.first().map_or(0.0, |p| p.1)..line.last().map_or(0.0, |p| p.1);
    let std::ops::Range { start: low, end: high } = ends(line);
    let few = |n: usize| -> Vec<(f64, f64)> { line.iter().step_by((line.len() / n).max(1)).copied().filter(|p| (1e-6..1.0 - 1e-6).contains(&p.0)).collect() };
    let (some, rough) = (few(32), few(12));
    // For handles at these instants, the best heights are those of two equations; and how far they leave it.
    let tried = |x: [f64; 2], some: &[(f64, f64)]| {
        let at = Handles::new([x[0], 0.0], [x[1], 0.0]);
        let [mut aa, mut ab, mut bb, mut ar, mut br] = [1e-9, 0.0, 1e-9, 0.0, 0.0];
        let terms: Vec<(f64, f64, f64)> = some
            .iter()
            .map(|(x, y)| {
                let s = at.when(*x);
                let (a, b) = (3.0 * (1.0 - s) * (1.0 - s) * s, 3.0 * (1.0 - s) * s * s);
                (a, b, y - at.height(low, high, s))
            })
            .collect();
        for (a, b, r) in &terms {
            (aa, ab, bb, ar, br) = (aa + a * a, ab + a * b, bb + b * b, ar + a * r, br + b * r);
        }
        let whole = (aa * bb - ab * ab).max(1e-18);
        let (up, down) = ((ar * bb - br * ab) / whole, (br * aa - ar * ab) / whole);
        let far: f64 = terms.iter().map(|(a, b, r)| (r - a * up - b * down).powi(2)).sum();
        (far, Handles::new([x[0], up], [x[1], down]))
    };
    // Those of the ready-made curves first.
    let mut x = [1.0 / 3.0, 2.0 / 3.0];
    let mut best = tried(x, &some);
    let enough = 1e-10 * (1.0 + (high - low).powi(2)) * some.len() as f64;
    if best.0 <= enough {
        return best.1;
    }
    let spots = (0..49).map(|i| [i % 7, i / 7].map(|k| 0.05 + 0.15 * f64::from(k))).chain([x]);
    if let Some((_, spot)) = spots.map(|x| (tried(x, &rough).0, x)).min_by(|a, b| a.0.total_cmp(&b.0)) {
        let new = tried(spot, &some);
        if new.0 < best.0 {
            (best, x) = (new, spot);
        }
    }
    let mut step = 0.08;
    while step > 4e-4 && best.0 > enough {
        let around = [(1.0, 0.0), (-1.0, 0.0), (0.0, 1.0), (0.0, -1.0), (1.0, 1.0), (-1.0, -1.0), (1.0, -1.0), (-1.0, 1.0)];
        let near = around.map(|(a, b)| [(x[0] + a * step).clamp(0.0, 1.0), (x[1] + b * step).clamp(0.0, 1.0)]);
        let new = near.into_iter().map(|x| (tried(x, &some), x)).min_by(|a, b| a.0.0.total_cmp(&b.0.0));
        match new.filter(|n| n.0.0 < best.0) {
            Some(n) => (best, x) = n,
            None => step /= 2.0,
        }
    }
    best.1
}

/// As few of the points of `f` at `times` as it takes for curves with handles to stay near it, those at the
/// instants `stops` among them; straight lines alone where they need no more points. `apart`: how far two values are, 1
/// being too far.
pub(super) fn bent<const N: usize>(times: &[Time], stops: &[Time], f: impl Fn(Time) -> [f64; N], apart: impl Fn([f64; N], [f64; N]) -> f64) -> Bent<N> {
    let straight = points(times, &f, &apart);
    let mut all: Vec<Time> = times.iter().chain(stops.iter().filter(|t| (times[0]..times[times.len() - 1]).contains(t))).copied().collect();
    all.sort();
    all.dedup();
    let all: Vec<(Time, [f64; N])> = all.into_iter().map(|t| (t, f(t))).collect();
    if straight.len() > 2 {
        let mut out = vec![(all[0].0, all[0].1, None)];
        let mut from = 0;
        for to in (1..all.len()).filter(|i| *i == all.len() - 1 || stops.contains(&all[*i].0)) {
            join(&all, from, to, &apart, &mut out);
            from = to;
        }
        // What stays where it is before the first of its own points, or after the last one, needs no other.
        let still = |a: &(Time, [f64; N], Option<[Handles; N]>), b: &[f64; N]| a.2.is_none() && apart(a.1, *b) < 0.05;
        while out.len() > 2 && still(&out[0], &out[1].1) {
            out.remove(0);
        }
        while out.len() > 2 && still(&out[out.len() - 2], &out[out.len() - 1].1) {
            out.pop();
        }
        if out.len() < straight.len() {
            return out;
        }
    }
    straight.into_iter().map(|(t, v)| (t, v, None)).collect()
}

/// The part of the time from the point `a` to the point `b` gone by at the point `i`.
fn part<const N: usize>(all: &[(Time, [f64; N])], (a, b): (usize, usize), i: usize) -> f64 {
    (all[i].0 - all[a].0).0 as f64 / (all[b].0 - all[a].0).0.max(1) as f64
}

/// The curves that go nearest to the points between `a` and `b`, and how far they are at the worst of them.
fn drawn<const N: usize>(all: &[(Time, [f64; N])], (a, b): (usize, usize), apart: &impl Fn([f64; N], [f64; N]) -> f64) -> ([Handles; N], f64) {
    let times: Vec<f64> = (a..=b).map(|i| part(all, (a, b), i)).collect();
    let line = |n: usize| -> Vec<(f64, f64)> { times.iter().zip(&all[a..=b]).map(|(x, p)| (*x, p.1[n])).collect() };
    // Most often, the width, the height and the place all go the same way: looked for once.
    let mut found: Vec<(Vec<f64>, Handles)> = Vec::new();
    let own: [Handles; N] = std::array::from_fn(|n| {
        let (low, rise) = (all[a].1[n], all[b].1[n] - all[a].1[n]);
        if rise.abs() < 1e-6 {
            return handles(&line(n));
        }
        let way: Vec<f64> = all[a..=b].iter().map(|p| (p.1[n] - low) / rise).collect();
        if let Some((_, h)) = found.iter().find(|(known, _)| known.iter().zip(&way).all(|(a, b)| (a - b).abs() < 2e-5)) {
            return h.scaled(rise);
        }
        let h = handles(&times.iter().copied().zip(way.iter().copied()).collect::<Vec<_>>());
        found.push((way, h));
        h.scaled(rise)
    });
    let at = |x: f64| std::array::from_fn(|n| own[n].at(all[a].1[n], all[b].1[n], x));
    (own, (a + 1..b).map(|i| apart(all[i].1, at(part(all, (a, b), i)))).fold(0.0, f64::max))
}

/// Goes from the point `a` of `all`, the last of `out`, to the point `b`.
fn join<const N: usize>(all: &[(Time, [f64; N])], a: usize, b: usize, apart: &impl Fn([f64; N], [f64; N]) -> f64, out: &mut Bent<N>) {
    let ((_, low), (to, high)) = (all[a], all[b]);
    let straight = |x: f64| std::array::from_fn(|n| low[n] + (high[n] - low[n]) * x);
    let worst = (a + 1..b).map(|i| (i, apart(all[i].1, straight(part(all, (a, b), i))))).max_by(|p, q| p.1.total_cmp(&q.1)).filter(|w| w.1 > 1.0);
    let Some((mut split, _)) = worst else {
        out.push((to, high, None));
        return;
    };
    // Held, then it jumps: no curve does that.
    if (a + 1..b).all(|i| apart(all[i].1, low) <= 0.5) {
        split = b - 1;
    } else if b - a > 3 {
        let (own, far) = drawn(all, (a, b), apart);
        if far <= 1.0 {
            if let Some(last) = out.last_mut() {
                last.2 = Some(own);
            }
            out.push((to, high, None));
            return;
        }
        // Where both sides are best drawn.
        if b - a > 8 {
            let halves = |k: usize| {
                let i = a + (b - a) * k / 8;
                (i, drawn(all, (a, i), apart).1.max(drawn(all, (i, b), apart).1))
            };
            let middle = halves(4);
            let others = [2, 3, 5, 6].into_iter().filter(|_| middle.1 > 1.0).map(halves);
            split = others.fold(middle, |best, new| if new.1 < best.1 { new } else { best }).0;
        }
    }
    join(all, a, split, apart, out);
    join(all, split, b, apart, out);
}

/// The part of a curve from 0 to 1 between these parts of its time, as a curve from 0 to 1.
pub(super) fn piece(curve: Curve, from: f64, to: f64) -> Curve {
    let (from, to) = (from.clamp(0.0, 1.0), to.clamp(0.0, 1.0));
    if matches!(curve, Curve::Linear | Curve::Hold) || (from, to) == (0.0, 1.0) || to <= from {
        return curve;
    }
    let (low, high) = (curve.shape(from), curve.shape(to));
    let rest = if from > 0.0 { curve.cut(from, 0.0, 1.0).1 } else { curve };
    let own = if to < 1.0 { rest.cut((to - from) / (1.0 - from), low, 1.0).0 } else { rest };
    match own {
        Curve::Free(h) if (high - low).abs() > 1e-6 => Curve::Free(h.scaled(1.0 / (high - low))),
        Curve::Free(_) => Curve::Linear,
        c => c,
    }
}

/// Adds the keyframes that go from `from` to `to`, that is there already, as `at` says: `curve` where it does it, a curve
/// that does, or as many keyframes as it takes. `frame`: how long a picture is.
pub(super) fn follow(from: (Time, CropRect), to: (Time, CropRect), curve: Curve, frame: Time, at: &dyn Fn(Time) -> CropRect, out: &mut Vec<(Time, CropRect, Curve)>) {
    let ((start, a), (end, b)) = (from, to);
    let long = end - start;
    let n = (long.0 / frame.0.max(1)).clamp(0, 60);
    let some: Vec<(f64, CropRect)> = (1..n).map(|k| k as f64 / n as f64).map(|x| (x, at(start + long.scale(x)))).collect();
    // In parts of the frame.
    let (w, h) = (a.width.min(b.width).max(1e-6), a.height.min(b.height).max(1e-6));
    let said = |r: &CropRect| [r.center_x / w, r.center_y / h, r.width / w, r.height / h, r.rotation / 57.3];
    let apart = |a: &CropRect, b: &CropRect| said(a).iter().zip(said(b)).map(|(a, b)| (a - b).abs()).fold(0.0, f64::max) / 2e-3;
    let worst = |c: Curve| some.iter().map(|(x, r)| (*x, apart(r, &CropRect::between(a, b, c.shape(*x))))).max_by(|p, q| p.1.total_cmp(&q.1)).filter(|w| w.1 > 1.0);
    if let Some(c) = [curve, Curve::Linear, Curve::Hold].into_iter().find(|c| worst(*c).is_none()) {
        out.push((start, a, c));
        return;
    }
    let way: [f64; 5] = std::array::from_fn(|i| said(&b)[i] - said(&a)[i]);
    let far = |from: usize, to: usize| way[from..to].iter().map(|v| v * v).sum::<f64>();
    // How far its middle and its size have gone, or how far it has turned if that is all it does.
    let (first, last) = if far(0, 4) > 1e-9 { (0, 4) } else { (4, 5) };
    let long = far(first, last);
    let ratio = ((b.width * b.height) / (a.width * a.height)).abs().sqrt();
    let split = if long > 1e-9 {
        let gone = |r: &CropRect| {
            let part = (first..last).map(|i| (said(r)[i] - said(&a)[i]) * way[i]).sum::<f64>() / long;
            // A size is multiplied by the same at every instant ([`CropRect::between`]).
            if first == 0 && (ratio - 1.0).abs() > 1e-4 { (1.0 + part * (ratio - 1.0)).max(1e-3).ln() / ratio.ln() } else { part }
        };
        let line: Vec<(f64, f64)> = [(0.0, 0.0)].into_iter().chain(some.iter().map(|(x, r)| (*x, gone(r)))).chain([(1.0, 1.0)]).collect();
        let c = Curve::Free(handles(&line));
        let far = worst(c);
        if far.is_none() {
            out.push((start, a, c));
            return;
        }
        far
    } else {
        // It goes away and comes back: from the farthest.
        some.iter().map(|(x, r)| (*x, apart(r, &a))).max_by(|p, q| p.1.total_cmp(&q.1))
    };
    let Some((x, _)) = split.filter(|_| n > 3) else {
        out.push((start, a, curve));
        return;
    };
    let middle = start + (end - start).scale(x);
    let there = at(middle);
    follow((start, a), (middle, there), Curve::Linear, frame, at, out);
    follow((middle, there), (end, b), Curve::Linear, frame, at, out);
}

#[cfg(test)]
mod tests {
    use rveg_core::{Envelope, FrameRate, Keyframe};
    use rveg_video::PanCrop;

    use super::*;

    fn s(x: f64) -> Time {
        Time::from_seconds(x)
    }

    const BY_HAND: [[f64; 4]; 5] = [[0.8, 0.0, 0.2, 1.0], [0.34, 1.56, 0.64, 1.0], [0.36, 0.0, 0.66, -0.56], [0.1, 0.9, 0.9, 0.1], [1.0, 0.0, 0.0, 1.0]];

    fn drawn([x1, y1, x2, y2]: [f64; 4]) -> Curve {
        Curve::Free(Handles::new([x1, y1], [x2, y2 - 1.0]))
    }

    #[test]
    fn the_handles_of_a_curve_are_found_from_its_drawing() {
        let ready = [Curve::Linear, Curve::Fast, Curve::Slow, Curve::Smooth, Curve::Sharp];
        for curve in ready.into_iter().chain(BY_HAND.map(drawn)) {
            for (low, high) in [(0.0, 1.0), (3.0, -40.0)] {
                let line: Vec<(f64, f64)> = (0..=120).map(|i| f64::from(i) / 120.0).map(|x| (x, low + (high - low) * curve.shape(x))).collect();
                let h = handles(&line);
                let worst = line.iter().map(|(x, y)| (h.at(low, high, *x) - y).abs()).fold(0.0, f64::max);
                assert!(worst < 2e-3 * (high - low).abs(), "{curve:?} from {low} to {high}: {worst}");
            }
        }
    }

    #[test]
    fn a_curve_takes_its_own_points_and_no_other() {
        let rate = FrameRate::FPS_60;
        let times: Vec<Time> = (0..=300).map(|k| rate.time_of_frame(k)).collect();
        // Its points are not on the pictures.
        let stops = [0.51, 1.703, 2.9, 4.2].map(s);
        for shape in BY_HAND.map(drawn).into_iter().chain([Curve::Smooth, Curve::Sharp]) {
            let values = [0.0, 50.0, 20.0, 90.0];
            let env = Envelope::from_keys([0, 1, 2, 3].map(|i| {
                let rise: f64 = values.get(i + 1).map_or(0.0, |v| v - values[i]);
                let curve = if let Curve::Free(h) = shape { Curve::Free(h.scaled(rise)) } else { shape };
                Keyframe::new(stops[i], values[i], curve)
            }));
            // Another program says it upside down.
            let f = |t: Time| [env.value_at(t), 1000.0 / (100.0 + env.value_at(t))];
            let apart = |a: [f64; 2], b: [f64; 2]| ((a[0] - b[0]).abs() / 0.3).max((a[1] - b[1]).abs() / 0.03);
            let found = bent(&times, &stops, f, apart);
            assert!(found.len() <= 16, "{shape:?}: {} points", found.len());
            assert!(stops.iter().all(|t| found.iter().any(|p| p.0 == *t)));
            for t in &times {
                let i = found.partition_point(|p| p.0 <= *t).max(1) - 1;
                let (a, b) = (found[i], found[(i + 1).min(found.len() - 1)]);
                let x = ((*t - a.0).0 as f64 / (b.0 - a.0).0.max(1) as f64).max(0.0);
                let there = std::array::from_fn(|n| a.2.map_or(a.1[n] + (b.1[n] - a.1[n]) * x, |h| h[n].at(a.1[n], b.1[n], x)));
                assert!(apart(there, f(*t)) <= 1.0001, "{shape:?} at {t:?}: {there:?} for {:?}", f(*t));
            }
        }
        // What does not move is one point; a straight line, two; what is held then jumps has no curve.
        assert_eq!(bent(&times, &stops, |_| [4.0], |a, b| (a[0] - b[0]).abs()).len(), 1);
        assert_eq!(bent(&times, &stops, |t| [t.seconds()], |a, b| (a[0] - b[0]).abs() * 100.0).len(), 2);
        let jump = bent(&times, &[s(2.0)], |t| [if t < s(2.0) { 0.0 } else { 1.0 }], |a, b| (a[0] - b[0]).abs() * 100.0);
        assert!(jump.len() == 2 && jump.iter().all(|p| p.2.is_none()), "{jump:?}");
    }

    #[test]
    fn a_piece_of_a_curve_is_a_curve() {
        for curve in BY_HAND.map(drawn).into_iter().chain([Curve::Smooth, Curve::Fast, Curve::Linear, Curve::Hold]) {
            for (from, to) in [(0.0, 1.0), (0.0, 0.4), (0.3, 1.0), (0.2, 0.7)] {
                let (own, low, high) = (piece(curve, from, to), curve.shape(from), curve.shape(to));
                for x in [0.0, 0.1, 0.35, 0.5, 0.8, 1.0].into_iter().filter(|_| curve != Curve::Hold) {
                    let (is, was) = (low + (high - low) * own.shape(x), curve.shape(from + (to - from) * x));
                    assert!((is - was).abs() < 1e-3, "{curve:?} from {from} to {to}, at {x}: {is} for {was}");
                }
            }
        }
    }

    #[test]
    fn a_frame_follows_what_the_other_program_showed() {
        let whole = CropRect::full(1920, 1080);
        // Twice as large, evenly: here, it is what is seen that would go evenly.
        let grown = |k: f64, turn: f64| CropRect { center_x: 960.0 + 300.0 * (1.0 - 1.0 / k), width: 1920.0 / k, height: 1080.0 / k, rotation: turn, ..whole };
        let frame = FrameRate::FPS_60.frame_duration();
        let straight = |t: Time| grown(1.0 + 2.0 * t.seconds() / 3.0, 0.0);
        let both = |t: Time| grown(1.0 + 2.0 * t.seconds() / 3.0, 8.0 * t.seconds());
        let bounce = |t: Time| grown(1.0 + (t.seconds() * std::f64::consts::PI / 3.0).sin(), 0.0);
        for (what, at, most) in [("straight", &straight as &dyn Fn(Time) -> CropRect, 1), ("both", &both, 12), ("bounce", &bounce, 6)] {
            let mut out = Vec::new();
            follow((s(0.0), at(s(0.0))), (s(3.0), at(s(3.0))), Curve::Linear, frame, at, &mut out);
            assert!(out.len() <= most, "{what}: {} keyframes", out.len());
            let keys = PanCrop::new(Envelope::from_keys(out.into_iter().chain([(s(3.0), at(s(3.0)), Curve::Linear)]).map(|(t, r, c)| Keyframe::new(t, r, c))));
            for t in (0..=60).map(|k| s(f64::from(k) / 20.0)) {
                let (is, was) = (keys.keyed_at(t), at(t));
                let far = ((is.center_x - was.center_x).abs() / was.width).max((is.width - was.width).abs() / was.width).max((is.rotation - was.rotation).abs() / 57.3);
                assert!(far < 5e-3, "{what} at {t:?}: {is:?} for {was:?}");
            }
        }
    }
}
