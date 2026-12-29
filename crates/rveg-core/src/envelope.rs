//! Generic envelopes and keyframes.
//!
//! The same type serves a volume envelope, velocity, a blur radius or a full Pan/Crop frame: the
//! value only needs to know how to interpolate ([`Lerp`]).
//! Times are **local** to the owner (start of the event, track or project).

use serde::{Deserialize, Serialize};

use crate::velocity::{speed_at_height, speed_height};
use crate::{Curve, Time};

/// Linearly interpolable value; the curve shape is applied before the call.
pub trait Lerp: Clone {
    fn lerp(a: Self, b: Self, t: f64) -> Self;

    /// The same for a keyframe that is [`even`](Keyframe::even).
    fn lerp_even(a: Self, b: Self, t: f64) -> Self {
        Self::lerp(a, b, t)
    }
}

impl Lerp for f64 {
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
}

impl Envelope<f32> {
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
        let way = if a.even { T::lerp_even } else { T::lerp };
        way(a.value.clone(), b.value.clone(), a.curve.shape(x))
    }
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
        for curve in Curve::ALL {
            let env = Envelope::from_keys([Keyframe::at(0.0, 0.0f64, curve), Keyframe::at(2.0, 4.0, Curve::Smooth), Keyframe::at(3.0, 1.0, Curve::Linear)]);
            for cut in [0.0, 0.7, 2.0, 2.5, 3.0, 4.0] {
                let (left, right) = env.split_at(s(cut));
                for k in 0..=40 {
                    let t = k as f64 * 0.1;
                    let part = if t <= cut { left.value_at(s(t)) } else { right.value_at(s(t - cut)) };
                    assert!((part - env.value_at(s(t))).abs() < 1e-12, "{curve:?}, cut {cut}, t {t}");
                }
            }
        }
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
