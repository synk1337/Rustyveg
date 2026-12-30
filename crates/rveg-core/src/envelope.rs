//! Generic envelopes and keyframes.
//!
//! The same type serves a volume envelope, velocity, a blur radius or a full Pan/Crop frame: the
//! value only needs to know how to interpolate ([`Lerp`]).
//! Times are **local** to the owner (start of the event, track or project).

use serde::{Deserialize, Serialize};

use crate::velocity::{speed_at_height, speed_height};
use crate::{Curve, Handles, Time};

/// Linearly interpolable value; the curve shape is applied before the call.
pub trait Lerp: Clone {
    /// A curve drawn by hand ([`Curve::Free`]) may go past the values of its keyframes. Not a speed: a
    /// freeze would become a rewind.
    const PAST: bool = true;

    fn lerp(a: Self, b: Self, t: f64) -> Self;

    /// The same for a keyframe that is [`even`](Keyframe::even).
    fn lerp_even(a: Self, b: Self, t: f64) -> Self {
        Self::lerp(a, b, t)
    }

    /// How high a number is on the line drawn of it, where a handle is so much above its keyframe
    /// ([`Handles`]). `None`: not a number, a handle has the way done from a keyframe to the next.
    fn height(&self) -> Option<f64> {
        None
    }

    /// The value at `height` on a curve drawn by hand from `a` to `b`.
    fn drawn(a: Self, b: Self, height: f64) -> Self {
        // Well past them, a frame would be anywhere.
        Self::lerp(a, b, height.clamp(-FAR, 1.0 + FAR))
    }
}

/// How far a curve drawn by hand leads past two keyframes that are not numbers (parts of the way).
const FAR: f64 = 16.0;

/// The heights a curve drawn by hand goes from and to between two keyframes.
fn heights<T: Lerp>(a: &T, b: &T) -> (f64, f64) {
    a.height().zip(b.height()).unwrap_or((0.0, 1.0))
}

impl Lerp for f64 {
    const PAST: bool = false;

    fn lerp(a: f64, b: f64, t: f64) -> f64 {
        a + (b - a) * t
    }

    fn lerp_even(a: f64, b: f64, t: f64) -> f64 {
        // Up to 100 %, the heights are the speeds.
        if a.max(b) <= 1.0 || t <= 0.0 || t >= 1.0 {
            return if t >= 1.0 { b } else { f64::lerp(a, b, t.max(0.0)) };
        }
        speed_at_height(f64::lerp(speed_height(a), speed_height(b), t))
    }

    /// That of a speed.
    fn height(&self) -> Option<f64> {
        Some(speed_height(*self))
    }

    fn drawn(_: f64, _: f64, height: f64) -> f64 {
        speed_at_height(height)
    }
}

impl Envelope<f32> {
    /// Changes the value of each key in turn, what separates them becoming `k` times as large: the curves
    /// drawn by hand keep their shape.
    pub fn each_scaled(&mut self, k: f64, change: impl FnMut(&mut f32)) {
        for key in &mut self.keys {
            if let Curve::Free(h) = &mut key.curve {
                *h = h.scaled(k);
            }
        }
        self.each_value(change);
    }

    /// Its last keyframe reached at instant `t`: nothing between two of them.
    pub fn held_at(&self, t: Time) -> f32 {
        self.keys[self.keys.partition_point(|k| k.time <= t).max(1) - 1].value
    }

    /// Without the keyframes strictly between `from` and `to` that say nothing: a straight line goes less than
    /// `tolerance` away from them, once `at` has brought the values to a scale (that of a slider). What a hand draws while the project plays has one at each picture, and a few are
    /// enough. Those that are not joined by a straight line stay.
    pub fn thinned(&self, from: Time, to: Time, tolerance: f32, at: impl Fn(f32) -> f32) -> Self {
        let keys = &self.keys;
        let (first, last) = (keys.partition_point(|k| k.time < from), keys.partition_point(|k| k.time <= to));
        if last < first + 3 {
            return self.clone();
        }
        let mut kept = vec![false; keys.len()];
        kept[..=first].fill(true);
        kept[last - 1..].fill(true);
        let mut parts = vec![(first, last - 1)];
        while let Some((a, b)) = parts.pop() {
            let line = |k: usize| keys[a].value + (keys[b].value - keys[a].value) * ((keys[k].time - keys[a].time).0 as f64 / (keys[b].time - keys[a].time).0.max(1) as f64) as f32;
            let away = |k: usize| if keys[a..b].iter().all(|k| k.curve == Curve::Linear) { (at(keys[k].value) - at(line(k))).abs() } else { f32::INFINITY };
            let Some(worst) = (a + 1..b).max_by(|x, y| away(*x).total_cmp(&away(*y))) else { continue };
            if away(worst) > tolerance {
                kept[worst] = true;
                parts.extend([(a, worst), (worst, b)]);
            }
        }
        let mut kept = kept.into_iter();
        Envelope { keys: keys.iter().filter(|_| kept.next().unwrap_or(true)).cloned().collect(), lone: self.lone }
    }
}

impl Lerp for f32 {
    fn lerp(a: f32, b: f32, t: f64) -> f32 {
        a + (b - a) * t as f32
    }

    fn height(&self) -> Option<f64> {
        Some((*self).into())
    }

    fn drawn(_: f32, _: f32, height: f64) -> f32 {
        height as f32
    }
}

/// A keyframe: at `time` the parameter equals `value`; `curve` shapes the segment that follows.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Keyframe<T> {
    pub time: Time,
    pub value: T,
    pub curve: Curve,
    /// How much what has a path (the Pan/Crop frame) glides through this keyframe: 0, a sharp turn;
    /// 1, a curve, without a jump of its speed. The other values take no notice of it.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub glide: f32,
    /// For a speed: the curve is the one drawn on the clip and seen in the picture, where twice as fast
    /// is as far from 100 % as twice as slow ([`speed_height`]). `false`, the plain numbers: from
    /// 50 % to 400 %, most of the change is then seen at once. So are the speeds of the projects made before
    /// (their cuts stay on the same pictures) and those that come from other programs.
    #[serde(default, skip_serializing_if = "is_off")]
    pub even: bool,
}

fn is_zero(x: &f32) -> bool {
    *x == 0.0
}

fn is_off(x: &bool) -> bool {
    !*x
}

impl<T> Keyframe<T> {
    pub fn new(time: Time, value: T, curve: Curve) -> Self {
        Keyframe { time, value, curve, glide: 0.0, even: false }
    }

    /// Shortcut: time given in seconds.
    pub fn at(seconds: f64, value: T, curve: Curve) -> Self {
        Keyframe::new(Time::from_seconds(seconds), value, curve)
    }
}

/// Sequence of keyframes sorted by time, never empty.
/// Before the first key and after the last one, the value is constant.
///
/// A single key usually is a fixed value, changed as a whole. It can also be the first keyframe of
/// an animation ([`Envelope::is_animated`]): a change made elsewhere then adds a key instead.
///
/// In a file, an envelope is a plain list of keys; an empty list is rejected. A single key that is a
/// keyframe is written twice (the versions that do not know it read one key).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(try_from = "Vec<Keyframe<T>>", into = "Vec<Keyframe<T>>")]
#[serde(bound(serialize = "T: Clone + Serialize", deserialize = "T: Lerp + Deserialize<'de>"))]
pub struct Envelope<T> {
    keys: Vec<Keyframe<T>>,
    /// Its only key is a keyframe; `false` when there are several.
    lone: bool,
}

impl<T: Lerp> TryFrom<Vec<Keyframe<T>>> for Envelope<T> {
    type Error = String;
    fn try_from(keys: Vec<Keyframe<T>>) -> Result<Self, String> {
        if keys.is_empty() {
            return Err(crate::tr!("an envelope must have at least one point").into());
        }
        let twice = keys.len() == 2 && keys[0].time == keys[1].time;
        let env = Envelope::from_keys(keys);
        Ok(if twice { env.animated() } else { env })
    }
}

impl<T: Clone> From<Envelope<T>> for Vec<Keyframe<T>> {
    fn from(mut env: Envelope<T>) -> Self {
        if env.lone {
            env.keys.extend_from_within(..);
        }
        env.keys
    }
}

/// Animatable effect parameter.
pub type Param = Envelope<f32>;

impl<T: Lerp> Envelope<T> {
    /// Fixed value (a single key at t = 0).
    pub fn constant(value: T) -> Self {
        Envelope { keys: vec![Keyframe::new(Time::ZERO, value, Curve::Linear)], lone: false }
    }

    /// Builds an envelope from keys in any order.
    /// Two keys at the same instant: the last one supplied wins.
    ///
    /// # Panics
    /// If `keys` is empty.
    pub fn from_keys(keys: impl IntoIterator<Item = Keyframe<T>>) -> Self {
        let mut env = Envelope { keys: Vec::new(), lone: false };
        for k in keys {
            env.insert(k);
        }
        assert!(!env.keys.is_empty(), "an envelope has at least one key");
        env
    }

    /// Ramp from `from` (at `t0`) to `to` (at `t1`) with the `curve` shape.
    pub fn ramp(t0: Time, from: T, t1: Time, to: T, curve: Curve) -> Self {
        Envelope::from_keys([Keyframe::new(t0, from, curve), Keyframe::new(t1, to, Curve::Linear)])
    }

    /// Adds (or replaces) a key; builder style.
    pub fn key(mut self, time: Time, value: T, curve: Curve) -> Self {
        self.insert(Keyframe::new(time, value, curve));
        self
    }

    /// Adds (or replaces) a key.
    pub fn insert(&mut self, key: Keyframe<T>) {
        match self.keys.binary_search_by_key(&key.time, |k| k.time) {
            Ok(i) => self.keys[i] = key,
            Err(i) => self.keys.insert(i, key),
        }
        self.lone &= self.keys.len() == 1;
    }

    pub fn keys(&self) -> &[Keyframe<T>] {
        &self.keys
    }

    pub fn is_constant(&self) -> bool {
        self.keys.len() == 1
    }

    /// Removes the key at `index` (the last remaining key cannot be removed).
    pub fn remove(&mut self, index: usize) -> bool {
        if self.keys.len() <= 1 || index >= self.keys.len() {
            return false;
        }
        self.keys.remove(index);
        true
    }

    /// Whether it has keyframes: several keys, or a single one that is a keyframe.
    pub fn is_animated(&self) -> bool {
        self.keys.len() > 1 || self.lone
    }

    /// The same, its key being a keyframe if it has only one.
    pub fn animated(mut self) -> Self {
        self.lone = self.keys.len() == 1;
        self
    }

    /// Moves the key at `index`; returns its new index after re-sorting.
    pub fn move_key(&mut self, index: usize, time: Time, value: T) -> usize {
        let key = self.keys.remove(index);
        // A key already present at that instant is replaced.
        self.insert(Keyframe { time, value, ..key });
        self.keys.binary_search_by_key(&time, |k| k.time).unwrap_or(0)
    }

    /// Changes the value of each key in turn.
    pub fn each_value(&mut self, mut change: impl FnMut(&mut T)) {
        self.keys.iter_mut().for_each(|k| change(&mut k.value));
    }

    pub fn set_curve(&mut self, index: usize, curve: Curve) {
        if let Some(k) = self.keys.get_mut(index) {
            k.curve = curve;
        }
    }

    /// A key at `t` worth `value`, in the way of the one before it: same curve on both sides. A segment
    /// drawn by hand is cut there, each side keeps its shape.
    pub fn place(&mut self, t: Time, value: T) {
        let before = self.keys.partition_point(|k| k.time <= t).saturating_sub(1);
        let mut key = Keyframe { time: t, value, ..self.keys[before].clone() };
        if let (Curve::Free(_), Some((i, x))) = (key.curve, self.part(t)) {
            (self.keys[i].curve, key.curve) = self.halves(i, x);
        }
        self.insert(key);
    }

    /// A key at `t` that changes nothing at all: what goes through it is what went there before.
    pub fn cut(&mut self, t: Time) {
        self.cut_as(t, self.value_at(t));
    }

    /// [`Envelope::cut`], for what has a `value` of its own there.
    pub fn cut_as(&mut self, t: Time, value: T) {
        if let Some((i, x)) = self.part(t) {
            let (a, b) = self.halves(i, x);
            let key = Keyframe { time: t, value, curve: b, ..self.keys[i].clone() };
            self.keys[i].curve = a;
            self.insert(key);
        } else {
            self.place(t, value);
        }
    }

    /// The curves on both sides of a key put at the part `x` of the segment that starts at the key `i`.
    fn halves(&self, i: usize, x: f64) -> (Curve, Curve) {
        let (a, b) = (&self.keys[i], &self.keys[i + 1]);
        let (low, high) = heights(&a.value, &b.value);
        let curve = if T::PAST { a.curve } else { a.curve.within(low, high) };
        let (left, right) = curve.cut(x, low, high);
        if a.value.height().is_some() {
            return (left, right);
        }
        // Of what is not a number, each side has its own way. None at all: it goes away and comes back, which
        // no part of it can say.
        let middle = curve.shape(x);
        let own = |c: Curve, way: f64| match c {
            Curve::Free(h) => {
                let own = h.scaled(1.0 / way);
                let said = way != 0.0 && [own.leave(), own.arrive()].iter().all(|y| y[1].abs() <= FAR);
                Curve::Free(if said { own } else { h })
            }
            c => c,
        };
        (own(left, middle), own(right, 1.0 - middle))
    }

    /// The segment `t` is strictly inside of: the number of its first key, and the part of it gone by.
    fn part(&self, t: Time) -> Option<(usize, f64)> {
        let i = self.keys.partition_point(|k| k.time <= t).checked_sub(1)?;
        let (a, b) = (&self.keys[i], self.keys.get(i + 1)?);
        (a.time < t).then(|| (i, (t - a.time).0 as f64 / (b.time - a.time).0 as f64))
    }

    /// See [`Keyframe::even`].
    pub fn set_even(&mut self, index: usize, even: bool) {
        if let Some(k) = self.keys.get_mut(index) {
            k.even = even;
        }
    }

    /// The same, all its keys [`even`](Keyframe::even): a speed whose curves are those drawn.
    pub fn even(mut self) -> Self {
        self.keys.iter_mut().for_each(|k| k.even = true);
        self
    }

    pub fn set_glide(&mut self, index: usize, glide: f32) {
        if let Some(k) = self.keys.get_mut(index) {
            k.glide = glide;
        }
    }

    /// Shifts all keys by `dt`.
    pub fn shifted(&self, dt: Time) -> Self {
        Envelope { keys: self.keys.iter().map(|k| Keyframe { time: k.time + dt, ..k.clone() }).collect(), lone: self.lone }
    }

    /// Stretches the envelope in time by `factor` (> 0), around 0.
    pub fn stretched(&self, factor: f64) -> Self {
        let env = Envelope::from_keys(self.keys.iter().map(|k| Keyframe { time: k.time.scale(factor), ..k.clone() }));
        if self.lone { env.animated() } else { env }
    }

    /// Its keys at other instants, in the same order: `at` never goes back.
    pub fn retimed(&self, at: impl Fn(Time) -> Time) -> Self {
        let env = Envelope::from_keys(self.keys.iter().map(|k| Keyframe { time: at(k.time), ..k.clone() }));
        if self.lone { env.animated() } else { env }
    }

    /// Splits the envelope at instant `t` (when an event is split); the right part is rebased to 0.
    /// The split is **exact**: each part keeps the keys that bracket `t` (so a key may extend past
    /// the part), because a slice of a smooth or fast curve is not itself a smooth or fast curve.
    pub fn split_at(&self, t: Time) -> (Self, Self) {
        let after = self.keys.partition_point(|k| k.time < t); // first key ≥ t
        let before = self.keys.partition_point(|k| k.time <= t).saturating_sub(1); // last key ≤ t
        let left = self.keys[..=after.min(self.keys.len() - 1)].to_vec();
        let right = self.keys[before..].iter().map(|k| Keyframe { time: k.time - t, ..k.clone() }).collect();
        // A part left with one key of several still is a part of an animation, but does not move:
        // a fixed value.
        (Envelope { keys: left, lone: self.lone }, Envelope { keys: right, lone: self.lone })
    }

    /// Value of the parameter at instant `t`.
    pub fn value_at(&self, t: Time) -> T {
        let keys = &self.keys;
        let i = keys.partition_point(|k| k.time <= t);
        if i == 0 {
            return keys[0].value.clone();
        }
        if i == keys.len() {
            return keys[i - 1].value.clone();
        }
        let (a, b) = (&keys[i - 1], &keys[i]);
        let x = (t - a.time).0 as f64 / (b.time - a.time).0 as f64;
        if let Curve::Free(h) = a.curve {
            return drawn(&a.value, &b.value, h, x);
        }
        let way = if a.even { T::lerp_even } else { T::lerp };
        way(a.value.clone(), b.value.clone(), a.curve.shape(x))
    }
}

/// The value at the part `x` of the time from `a` to `b`, as the handles `h` say.
fn drawn<T: Lerp>(a: &T, b: &T, h: Handles, x: f64) -> T {
    // On its keyframes, exactly their values.
    if x <= 0.0 || x >= 1.0 {
        return if x <= 0.0 { a.clone() } else { b.clone() };
    }
    let (low, high) = heights(a, b);
    let h = if T::PAST { h } else { h.within(low, high) };
    T::drawn(a.clone(), b.clone(), h.at(low, high, x))
}

impl<T: Lerp> From<T> for Envelope<T> {
    fn from(value: T) -> Self {
        Envelope::constant(value)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(x: f64) -> Time {
        Time::from_seconds(x)
    }

    #[test]
    fn constant_and_clamped_ends() {
        let env = Envelope::ramp(s(1.0), 10.0f64, s(3.0), 20.0, Curve::Linear);
        assert_eq!(env.value_at(s(-5.0)), 10.0);
        assert_eq!(env.value_at(s(1.0)), 10.0);
        assert_eq!(env.value_at(s(2.0)), 15.0);
        assert_eq!(env.value_at(s(3.0)), 20.0);
        assert_eq!(env.value_at(s(99.0)), 20.0);
        assert_eq!(Envelope::constant(4.0f32).value_at(s(7.0)), 4.0);
    }

    #[test]
    fn keys_are_sorted_and_replaced() {
        let env = Envelope::from_keys([
            Keyframe::at(2.0, 2.0f64, Curve::Linear),
            Keyframe::at(0.0, 0.0, Curve::Linear),
            Keyframe::at(2.0, 5.0, Curve::Linear),
        ]);
        let times: Vec<_> = env.keys().iter().map(|k| k.time).collect();
        assert_eq!(times, vec![s(0.0), s(2.0)]);
        assert_eq!(env.value_at(s(2.0)), 5.0);
    }

    #[test]
    fn split_is_exact_for_every_curve() {
        for curve in Curve::ALL.into_iter().chain(by_hand()) {
            let env = Envelope::from_keys([Keyframe::at(0.0, 0.0f32, curve), Keyframe::at(2.0, 4.0, Curve::Smooth), Keyframe::at(3.0, 1.0, Curve::Linear)]);
            for cut in [0.0, 0.7, 2.0, 2.5, 3.0, 4.0] {
                let (left, right) = env.split_at(s(cut));
                for k in 0..=40 {
                    let t = k as f64 * 0.1;
                    let part = if t <= cut { left.value_at(s(t)) } else { right.value_at(s(t - cut)) };
                    assert!((part - env.value_at(s(t))).abs() < 1e-6, "{curve:?}, cut {cut}, t {t}");
                }
            }
        }
    }

    /// Curves drawn by hand; the last one goes too far and comes back.
    fn by_hand() -> [Curve; 2] {
        [([0.8, 0.0], [0.2, 0.0]), ([0.3, 0.4], [0.5, 0.5])].map(|(a, b)| Curve::Free(Handles::new(a, b)))
    }

    #[test]
    fn a_key_cut_into_a_curve_changes_nothing() {
        for curve in Curve::ALL.into_iter().chain(by_hand()) {
            let before = Envelope::from_keys([Keyframe::at(0.0, 1.0f32, curve), Keyframe::at(2.0, 4.0, Curve::Smooth), Keyframe::at(3.0, 1.0, Curve::Linear)]);
            for at in [-1.0, 0.0, 0.5, 1.3, 2.0, 2.5, 4.0] {
                let mut env = before.clone();
                env.cut(s(at));
                assert!(env.keys().iter().any(|k| k.time == s(at)) && env.keys().len() == if [0.0, 2.0].contains(&at) { 3 } else { 4 });
                for t in (0..=80).map(|k| s(k as f64 * 0.05)) {
                    assert!((env.value_at(t) - before.value_at(t)).abs() < 1e-4, "{curve:?}, cut at {at}, {t:?}: {} for {}", env.value_at(t), before.value_at(t));
                }
            }
        }
    }

    #[test]
    fn a_key_placed_takes_the_way_of_the_one_before() {
        let mut env = Envelope::ramp(s(0.0), 0.0f32, s(2.0), 1.0, Curve::Smooth);
        env.place(s(1.0), 0.8);
        assert_eq!(env.keys().iter().map(|k| (k.value, k.curve)).collect::<Vec<_>>(), [(0.0, Curve::Smooth), (0.8, Curve::Smooth), (1.0, Curve::Linear)]);
        // Drawn by hand: each side keeps its part of the drawing.
        let mut env = Envelope::ramp(s(0.0), 0.0f32, s(2.0), 1.0, by_hand()[0]);
        env.place(s(1.0), 0.8);
        let (a, b) = by_hand()[0].cut(0.5, 0.0, 1.0);
        assert_eq!(env.keys().iter().map(|k| k.curve).collect::<Vec<_>>(), [a, b, Curve::Linear]);
        // On a key, its value only; past the last one, the same curve.
        env.place(s(1.0), 0.2);
        env.place(s(3.0), 0.5);
        assert_eq!(env.keys().iter().map(|k| (k.value, k.curve)).collect::<Vec<_>>(), [(0.0, a), (0.2, b), (1.0, Curve::Linear), (0.5, Curve::Linear)]);
    }

    #[test]
    fn a_handle_goes_with_its_key_and_makes_a_bump_between_two_alike() {
        let bump = Curve::Free(Handles::new([0.3, 6.0], [0.7, 6.0]));
        let env = Envelope::ramp(s(0.0), 2.0f32, s(1.0), 2.0, bump);
        assert!((env.value_at(s(0.5)) - 6.5).abs() < 1e-5, "{}", env.value_at(s(0.5)));
        // Louder by 3, the same shape 3 above; twice as large, the same shape twice as large.
        let (mut up, mut twice) = (env.clone(), env.clone());
        up.each_value(|v| *v += 3.0);
        twice.each_scaled(2.0, |v| *v *= 2.0);
        for t in (0..=20).map(|k| s(k as f64 / 20.0)) {
            let v = env.value_at(t);
            assert!((up.value_at(t) - v - 3.0).abs() < 1e-5 && (twice.value_at(t) - 2.0 * v).abs() < 1e-5);
        }
    }

    /// What is not a number: the way done, whatever the two values.
    #[test]
    fn a_shape_of_what_is_not_a_number_is_a_part_of_the_way() {
        #[derive(Clone, Debug, PartialEq)]
        struct Place(f64, f64);
        impl Lerp for Place {
            fn lerp(a: Place, b: Place, t: f64) -> Place {
                Place(f64::lerp(a.0, b.0, t), f64::lerp(a.1, b.1, t))
            }
        }
        for curve in by_hand() {
            let before = Envelope::ramp(s(0.0), Place(0.0, 10.0), s(2.0), Place(100.0, -10.0), curve);
            for at in [0.3, 1.0, 1.7] {
                let mut env = before.clone();
                env.cut(s(at));
                for t in (0..=40).map(|k| k as f64 * 0.05) {
                    let (now, was, way) = (env.value_at(s(t)), before.value_at(s(t)), curve.shape(t / 2.0));
                    assert!((was.0 - 100.0 * way).abs() < 1e-9 && (was.1 - 10.0 + 20.0 * way).abs() < 1e-9);
                    assert!((now.0 - was.0).abs() < 1e-3 && (now.1 - was.1).abs() < 1e-3, "{curve:?}, cut at {at}, {t}: {now:?} for {was:?}");
                }
            }
        }
    }

    #[test]
    fn a_speed_never_goes_past_its_points() {
        let (over, way) = (by_hand()[1], |v: f64| (0..=100).map(|i| s(i as f64 / 100.0)).map(move |t| (t, v)));
        let speed = Envelope::ramp(s(0.0), 1.0f64, s(1.0), 0.0, over);
        assert!(way(0.0).all(|(t, _)| (0.0..=1.0).contains(&speed.value_at(t))) && way(0.0).all(|(t, _)| (0.0..=1.0).contains(&speed.clone().even().value_at(t))));
        let volume = Envelope::ramp(s(0.0), 1.0f32, s(1.0), 0.0, over);
        assert!(way(0.0).any(|(t, _)| volume.value_at(t) > 1.01), "a number may");
    }

    #[test]
    fn what_a_hand_drew_keeps_the_keyframes_that_say_something() {
        // Sixty pictures a second for two seconds: still, up, still; then a key of before that must stay.
        let hand = |t: f64| if t < 0.5 { 1.0 } else if t < 1.5 { 1.0 + 8.0 * (t - 0.5) } else { 9.0 } as f32;
        let keys = (0..=120).map(|i| i as f64 / 60.0).map(|t| Keyframe::at(t, hand(t), Curve::Linear)).chain([Keyframe::at(3.0, 5.0, Curve::Smooth), Keyframe::at(4.0, 5.0, Curve::Linear), Keyframe::at(5.0, 5.0, Curve::Linear)]);
        let drawn = Envelope::from_keys(keys);
        let thin = drawn.thinned(s(0.0), s(2.0), 0.01, |v| v);
        let left: Vec<f64> = thin.keys().iter().map(|k| (k.time.seconds() * 100.0).round() / 100.0).collect();
        assert_eq!(left, [0.0, 0.5, 1.5, 2.0, 3.0, 4.0, 5.0]);
        (0..500).map(|i| s(i as f64 / 100.0)).for_each(|t| assert!((thin.value_at(t) - drawn.value_at(t)).abs() < 0.011, "{t:?}"));
        // A curve that is not straight is not touched, and two keyframes are enough for anyone.
        let curved = Envelope::from_keys([0.0, 1.0, 2.0].map(|t| Keyframe::at(t, 1.0, Curve::Smooth)));
        assert_eq!(curved.thinned(s(0.0), s(2.0), 1.0, |v| v), curved);
        assert_eq!(drawn.thinned(s(0.5), s(0.51), 1.0, |v| v), drawn);
    }

    #[test]
    fn json_is_a_plain_key_list() {
        let env = Envelope::ramp(s(0.0), 1.0f32, s(1.0), 2.0, Curve::Smooth);
        let json = serde_json::to_string(&env).unwrap();
        assert_eq!(json, r#"[{"time":0,"value":1.0,"curve":"smooth"},{"time":705600000,"value":2.0,"curve":"linear"}]"#);
        assert_eq!(serde_json::from_str::<Envelope<f32>>(&json).unwrap(), env);
        assert!(serde_json::from_str::<Envelope<f32>>("[]").is_err());
    }

    #[test]
    fn a_lone_key_can_be_a_keyframe() {
        let fixed = Envelope::constant(2.0f32);
        let first = fixed.clone().animated();
        assert!(!fixed.is_animated() && first.is_animated() && first.is_constant() && first != fixed);
        // Kept in a file; older versions read one key.
        let json = serde_json::to_string(&first).unwrap();
        assert_eq!(json, r#"[{"time":0,"value":2.0,"curve":"linear"},{"time":0,"value":2.0,"curve":"linear"}]"#);
        assert_eq!(serde_json::from_str::<Envelope<f32>>(&json).unwrap(), first);
        // Kept when it moves, is split or stretched.
        let (a, b) = first.split_at(s(1.0));
        assert!([a, b, first.shifted(s(1.0)), first.stretched(2.0)].iter().all(|e| e.is_animated() && e.keys().len() == 1));
        let mut e = first.clone();
        e.move_key(0, s(2.0), 3.0);
        assert!(e.is_animated() && e.keys().len() == 1);
        // With a second key, an animation like any other; back to one, a fixed value.
        let mut two = first.key(s(1.0), 5.0, Curve::Linear);
        assert_eq!(two, Envelope::from_keys(two.keys().to_vec()));
        two.remove(1);
        assert!(!two.is_animated());
    }

    #[test]
    fn curve_belongs_to_segment_start() {
        let env = Envelope::constant(0.0f64)
            .key(Time::ZERO, 0.0, Curve::Hold)
            .key(s(1.0), 1.0, Curve::Linear);
        assert_eq!(env.value_at(s(0.99)), 0.0);
        assert_eq!(env.value_at(s(1.0)), 1.0);
    }
}
