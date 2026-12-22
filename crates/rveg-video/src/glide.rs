//! The frame that glides through its keyframes ([`rveg_core::Keyframe::glide`]): it follows a curve
//! instead of turning sharply at each, and its speed does not jump.
//!
//! Between two keyframes, the frame goes as it would without gliding ([`CropRect::between`]), but
//! for the speed at both ends: that of a keyframe is found from the way in and the way out, the
//! shorter of the two counting for more. So:
//! - a zoom goes at an even pace and the point it goes to does not move, slowing down and starting
//!   again included;
//! - a frame that pauses between two keyframes does not move at all, it does not drift;
//! - a size, an angle never goes past those of the keyframes;
//! - at the first and the last keyframes, and beside a frame on hold, it starts and stops gently.

use rveg_core::{Curve, Keyframe};

use crate::pancrop::CropRect;

type Key = Keyframe<CropRect>;

/// The way from a keyframe to the next one, without gliding: how long it takes (s), and at both
/// ends, for the whole of it as a unit of time, how fast the center moves, the size grows (its
/// logarithm) and the angle turns.
struct Leg {
    seconds: f64,
    center: [[f64; 2]; 2],
    size: [f64; 2],
    turn: f64,
}

impl Leg {
    fn new(a: &Key, b: &Key, even: bool) -> Leg {
        let (p, q) = (&a.value, &b.value);
        let ratio = ((q.width * q.height) / (p.width * p.height)).abs().sqrt();
        let zooms = ratio.is_finite() && ratio > 1e-6 && (ratio - 1.0).abs() > 1e-6;
        // `u` of `CropRect::between`: its slope at both ends.
        let u = if even && zooms { [ratio.ln() / (ratio - 1.0), ratio * ratio.ln() / (ratio - 1.0)] } else { [1.0, 1.0] };
        let size = match (zooms, even) {
            (false, _) => [0.0; 2],
            (true, true) => [ratio.ln(); 2],
            (true, false) => [ratio - 1.0, 1.0 - 1.0 / ratio],
        };
        let way = [q.center_x - p.center_x, q.center_y - p.center_y];
        Leg { seconds: (b.time - a.time).seconds(), center: u.map(|u| way.map(|d| d * u)), size, turn: q.rotation - p.rotation }
    }
}

/// The speed with which something passes through a keyframe, reached at the speed `before.0` in
/// `before.1` seconds and left at `after.0` for `after.1` seconds. None if it was or stays still, or
/// if it turns back.
fn through<const N: usize>(before: ([f64; N], f64), after: ([f64; N], f64)) -> [f64; N] {
    let ((a, ta), (b, tb)) = (before, after);
    let dot = |a: &[f64; N], b: &[f64; N]| a.iter().zip(b).map(|(x, y)| x * y).sum::<f64>();
    let (la, lb) = (dot(&a, &a).sqrt(), dot(&b, &b).sqrt());
    if la < 1e-12 || lb < 1e-12 {
        return [0.0; N];
    }
    // Slower and slower past a turn of 120°, down to a stop for a half turn.
    let turn = (2.0 * ((1.0 + dot(&a, &b) / (la * lb)) / 2.0).max(0.0).sqrt()).min(1.0);
    let mean: [f64; N] = std::array::from_fn(|i| (a[i] * tb + b[i] * ta) / (ta + tb) * turn);
    // Up to twice the slower of the two: beyond, it would go too far and come back.
    let length = dot(&mean, &mean).sqrt();
    mean.map(|v| v * (2.0 * la.min(lb) / length.max(1e-12)).min(1.0))
}

/// How the frame passes through a keyframe, per second.
#[derive(Default)]
struct Pass {
    center: [f64; 2],
    size: f64,
    turn: f64,
}

/// Through the keyframe `i`. `None`: nothing before or after it to glide with.
fn pass(keys: &[Key], i: usize, even: bool) -> Option<Pass> {
    let moving = |k: usize| (k + 1 < keys.len() && keys[k].curve != Curve::Hold).then(|| Leg::new(&keys[k], &keys[k + 1], even));
    let (a, b) = (moving(i.checked_sub(1)?)?, moving(i)?);
    let (ta, tb) = (a.seconds, b.seconds);
    Some(Pass {
        center: through((a.center[1].map(|v| v / ta), ta), (b.center[0].map(|v| v / tb), tb)),
        size: through(([a.size[1] / ta], ta), ([b.size[0] / tb], tb))[0],
        turn: through(([a.turn / ta], ta), ([b.turn / tb], tb))[0],
    })
}

/// From 0 to 1, with these slopes at both ends.
fn progress(x: f64, start: f64, end: f64) -> f64 {
    start * x * (1.0 - x) * (1.0 - x) + x * x * (3.0 - 2.0 * x) - end * x * x * (1.0 - x)
}

/// The frame between the keyframes `i` and `i + 1`, `x` of the way (their curve applied).
pub(crate) fn between(keys: &[Key], i: usize, x: f64, even: bool) -> CropRect {
    let (a, b) = (&keys[i], &keys[i + 1]);
    let leg = Leg::new(a, b, even);
    // At both ends: how much it glides, and how fast it passes. A curve that already starts or stops
    // gently has nothing to add there.
    let ends = [i, i + 1].map(|k| {
        let gentle = a.curve.shape(if k == i { 1e-4 } else { 1.0 - 1e-4 });
        let gentle = if k == i { gentle } else { 1.0 - gentle } < 1e-6;
        let glide = keys[k].glide.clamp(0.0, 1.0) as f64;
        match pass(keys, k, even) {
            Some(pass) => (glide, pass),
            None => (if gentle { 0.0 } else { glide }, Pass::default()),
        }
    });
    let speed = |end: usize, own: f64, pass: f64| own + ends[end].0 * (pass * leg.seconds - own);
    // As much faster or slower than without gliding.
    let pace = |own: [f64; 2], pass: [f64; 2]| {
        let of = |end: usize| if own[end].abs() > 1e-9 { speed(end, own[end], pass[end]) / own[end] } else { 1.0 };
        [of(0), of(1)]
    };
    let size = pace(leg.size, [ends[0].1.size, ends[1].1.size]);
    let turn = pace([leg.turn; 2], [ends[0].1.turn, ends[1].1.turn]);
    let straight = CropRect::way(a.value, b.value, progress(x, size[0], size[1]), even);
    // The center goes with the size; what is left bends its way.
    let bend = |axis: usize| {
        let left = |end: usize| speed(end, leg.center[end][axis], ends[end].1.center[axis]) - leg.center[end][axis] * size[end];
        left(0) * x * (1.0 - x) * (1.0 - x) - left(1) * x * x * (1.0 - x)
    };
    CropRect { center_x: straight.center_x + bend(0), center_y: straight.center_y + bend(1), rotation: a.value.rotation + leg.turn * progress(x, turn[0], turn[1]), ..straight }
}

#[cfg(test)]
mod tests {
    use rveg_core::{Envelope, Time};

    use super::*;
    use crate::pancrop::{Fit, PanCrop, Placing};

    fn s(x: f64) -> Time {
        Time::from_seconds(x)
    }

    const SRC: (u32, u32) = (1600, 900);

    /// A frame of a 1600 × 900 picture: instant, center, zoom, angle, curve.
    type Stop = (f64, (f64, f64), f64, f64, Curve);

    fn path(keys: &[Stop], glide: f32) -> PanCrop {
        PanCrop::new(Envelope::from_keys(keys.iter().map(|(t, c, zoom, turn, curve)| Keyframe { glide, ..Keyframe::at(*t, CropRect::full(1600, 900).zoom(*zoom).centered_at(c.0, c.1).rotated(*turn), *curve) })))
    }

    /// How fast each number of the frame changes at `t`, just before (−1) or after (1).
    fn speed(pc: &PanCrop, t: f64, side: f64) -> [f64; 5] {
        let numbers = |r: CropRect| [r.center_x, r.center_y, r.width, r.height, r.rotation];
        let (a, b) = (numbers(pc.keyed_at(s(t + side * 1e-5))), numbers(pc.keyed_at(s(t + side * 3e-5))));
        std::array::from_fn(|i| (b[i] - a[i]) / (side * 2e-5))
    }

    use Curve::{Hold, Linear, Smooth};

    #[test]
    fn the_speed_does_not_jump_at_the_keyframes_and_the_frame_goes_through_them() {
        let keys = [(0.0, (500.0, 400.0), 2.0, 0.0, Linear), (1.0, (900.0, 420.0), 2.6, 4.0, Linear), (1.6, (1000.0, 600.0), 2.2, 9.0, Linear), (3.0, (600.0, 650.0), 2.2, 2.0, Linear)];
        let (sharp, pc) = (path(&keys, 0.0), path(&keys, 1.0));
        for t in [1.0, 1.6] {
            assert_eq!(pc.keyed_at(s(t)), sharp.keyed_at(s(t)));
            let (a, b) = (speed(&pc, t, -1.0), speed(&pc, t, 1.0));
            let jump = |a: [f64; 5], b: [f64; 5]| (0..5).map(|i| (a[i] - b[i]).abs()).fold(0.0, f64::max);
            assert!(jump(a, b) < 1.5, "at {t}: {a:?} then {b:?}");
            assert!(jump(speed(&sharp, t, -1.0), speed(&sharp, t, 1.0)) > 100.0);
            assert!((a[0].hypot(a[1])) > 50.0, "it does not stop: {a:?}");
        }
        // It starts and stops gently.
        for v in [speed(&pc, 0.0, 1.0), speed(&pc, 3.0, -1.0)] {
            assert!(v.iter().all(|v| v.abs() < 0.2), "{v:?}");
        }
        // Halfway between a corner and a curve.
        let half = path(&keys, 0.5).keyed_at(s(1.3)).center_y;
        let (a, b) = (sharp.keyed_at(s(1.3)).center_y, pc.keyed_at(s(1.3)).center_y);
        assert!((half - (a + b) / 2.0).abs() < 1.0 && (a - b).abs() > 3.0, "{a} {half} {b}");
    }

    #[test]
    fn a_zoom_that_glides_keeps_its_point_still_and_its_pace_even() {
        // Toward the point (1200, 300), at three speeds; back a little at the end.
        let toward = |zoom: f64| (1200.0 - 400.0 / zoom, 300.0 + 150.0 / zoom);
        let keys: Vec<_> = [(0.0, 1.0), (1.0, 1.4), (1.5, 3.0), (4.0, 8.0), (5.0, 5.0)].map(|(t, zoom)| (t, toward(zoom), zoom, 0.0, Linear)).to_vec();
        for n in 2..=keys.len() {
            let pc = path(&keys[..n], 1.0);
            let place = |t: f64| Placing::new(&pc.keyed_at(s(t)), Fit::KEEP, 1600.0, 900.0).output(1200.0, 300.0);
            for k in 0..=50 {
                let p = place(keys[n - 1].0 * k as f64 / 50.0);
                assert!((p.0 - place(0.0).0).abs() < 1e-6 && (p.1 - place(0.0).1).abs() < 1e-6, "{n} keys, {k}: {p:?}");
            }
        }
        // Alone, it grows by the same ratio before and after the middle.
        let pc = path(&keys[..2], 1.0);
        assert!((pc.keyed_at(s(0.5)).width - 1600.0 / 1.4f64.sqrt()).abs() < 1e-6);
        let old = PanCrop { even: false, ..pc };
        assert!((old.keyed_at(s(0.5)).width - (1600.0 + 1600.0 / 1.4) / 2.0).abs() < 1e-6);
    }

    #[test]
    fn a_pause_stays_still_and_nothing_goes_past_its_keyframes() {
        // Across, a pause, down and closer, back up.
        let keys = [(0.0, (400.0, 300.0), 3.0, 0.0, Linear), (1.0, (1100.0, 300.0), 3.0, 0.0, Linear), (2.0, (1100.0, 300.0), 3.0, 0.0, Linear), (2.5, (1100.0, 700.0), 5.0, 10.0, Linear), (4.0, (1100.0, 300.0), 4.0, 0.0, Linear)];
        let pc = path(&keys, 1.0);
        for k in 0..=20 {
            assert_eq!(pc.keyed_at(s(1.0 + k as f64 * 0.05)), pc.keyed_at(s(1.0)));
        }
        for w in pc.frame.keys().windows(2) {
            for k in 0..=100 {
                let r = pc.keyed_at(w[0].time + (w[1].time - w[0].time).scale(k as f64 / 100.0));
                let within = |v: f64, a: f64, b: f64| v >= a.min(b) - 1e-6 && v <= a.max(b) + 1e-6;
                let (a, b) = (w[0].value, w[1].value);
                assert!(within(r.width, a.width, b.width) && within(r.rotation, a.rotation, b.rotation) && within(r.center_y, a.center_y, b.center_y), "{r:?}");
            }
        }
        // Beside a frame on hold: from rest.
        let held = path(&[(0.0, (400.0, 300.0), 3.0, 0.0, Hold), (1.0, (900.0, 300.0), 3.0, 0.0, Linear), (2.0, (600.0, 500.0), 3.0, 0.0, Linear)], 1.0);
        assert_eq!(held.keyed_at(s(0.99)).center_x, 400.0);
        assert!(speed(&held, 1.0, 1.0)[0].abs() < 0.2);
        // A smooth curve already starts and stops gently: the same as without gliding.
        let two = [(0.0, (400.0, 300.0), 3.0, 0.0, Smooth), (1.0, (900.0, 300.0), 3.0, 0.0, Linear)];
        assert_eq!(path(&two, 1.0).keyed_at(s(0.3)), path(&two, 0.0).keyed_at(s(0.3)));
    }

    #[test]
    fn a_turn_is_rounded_without_showing_bars() {
        // Around the four corners of the picture, as close to its edges as can be.
        let z = 2.0;
        let (w, h) = (1600.0 / z / 2.0, 900.0 / z / 2.0);
        let tour = [(w, h), (1600.0 - w, h), (1600.0 - w, 900.0 - h), (w, 900.0 - h), (w, h)];
        let keys: Vec<_> = tour.iter().enumerate().map(|(i, c)| (i as f64, *c, z, 0.0, Linear)).collect();
        let pc = path(&keys, 1.0);
        let rect = |pc: &PanCrop, t: f64| pc.rect_at(s(t), SRC, SRC);
        for k in 0..=400 {
            let r = rect(&pc, k as f64 / 100.0);
            assert!(Placing::new(&r, Fit::KEEP, 1600.0, 900.0).covers(SRC), "{r:?}");
        }
        // With room around, it goes wide of the corners.
        let inner: Vec<_> = keys.iter().map(|k| (k.0, k.1, 4.0, 0.0, Linear)).collect();
        let wide = (0..=400).map(|k| rect(&path(&inner, 1.0), k as f64 / 100.0).center_x).fold(0.0, f64::max);
        assert!((wide - (1600.0 - w + 100.0)).abs() < 1.0, "by an eighth of the side: {wide}");
        // A picture that already shows bars, or a sharp path, is left as it is.
        let small: Vec<_> = keys.iter().map(|k| (k.0, k.1, 0.5, 0.0, Linear)).collect();
        assert_eq!(rect(&path(&small, 1.0), 1.3), path(&small, 1.0).keyed_at(s(1.3)));
    }

    #[test]
    fn splitting_a_gliding_path_changes_nothing() {
        let keys = [(0.0, (500.0, 400.0), 2.0, 0.0, Linear), (1.0, (900.0, 420.0), 2.6, 4.0, Smooth), (1.6, (1000.0, 600.0), 2.2, 9.0, Linear), (3.0, (600.0, 650.0), 2.2, 2.0, Linear)];
        let pc = path(&keys, 1.0);
        for cut in [0.0, 0.4, 1.0, 1.2, 2.0, 3.0, 3.5] {
            let (l, r) = pc.split_at(s(cut));
            for k in 0..=40 {
                let t = k as f64 * 0.1;
                let (part, whole) = (if t <= cut { l.keyed_at(s(t)) } else { r.keyed_at(s(t - cut)) }, pc.keyed_at(s(t)));
                assert!((part.center_x - whole.center_x).abs() < 1e-6 && (part.width - whole.width).abs() < 1e-6, "cut {cut}, {t}: {part:?} {whole:?}");
            }
        }
        // Stretched: the same path, slower.
        let slow = pc.stretched(2.0);
        assert!((slow.keyed_at(s(2.6)).center_y - pc.keyed_at(s(1.3)).center_y).abs() < 1e-6);
    }

    #[test]
    fn gliding_belongs_to_the_keyframe() {
        let two = path(&[(0.0, (500.0, 400.0), 2.0, 0.0, Linear), (1.0, (900.0, 420.0), 2.0, 0.0, Linear)], 0.0);
        assert!(!serde_json::to_string(&two).unwrap().contains("glide"), "nothing more in the file of a sharp path");
        let mut pc = two.clone();
        pc.set_glide(&[s(0.0)], 0.75);
        assert_eq!(pc.frame.keys().iter().map(|k| k.glide).collect::<Vec<_>>(), [0.75, 0.0]);
        assert_eq!(serde_json::from_str::<PanCrop>(&serde_json::to_string(&pc).unwrap()).unwrap(), pc);
        // Kept when the frame of the key changes; a new key glides as the one before it.
        let half = s(1.0 / 60.0);
        pc.set_at(s(0.0), half, CropRect::full(1600, 900).zoom(3.0));
        pc.set_at(s(0.4), half, CropRect::full(1600, 900).zoom(4.0));
        pc.add_key(s(0.6));
        assert_eq!(pc.frame.keys().iter().map(|k| k.glide).collect::<Vec<_>>(), [0.75, 0.75, 0.75, 0.0]);
        let there = pc.keyed_at(s(0.5));
        pc.add_key(s(0.5));
        assert_eq!(pc.keyed_at(s(0.5)), there);
    }
}
