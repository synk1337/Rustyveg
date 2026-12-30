//! A setting moved by hand while the project plays: what the hand does is written in its keyframes, as it is
//! heard and seen. Wherever it is held: a slider, a fader of the mixer, a knob in the window of a plug-in.
//!
//! Only for a setting that is animated; the others just take their new value. As long as it is held, it stays where
//! the hand has it, whatever was written there, and what was there goes away. Let go, it goes back to what is written
//! after, if something is. Of what the hand did, only the keyframes that say something are kept
//! ([`Envelope::thinned`]).
//!
//! The keyframes are written anew at each picture from what they were before: nothing is left to do when the hand
//! lets go, and it is one step of the history.

use std::time::{Duration, Instant};

use eframe::egui::{Context, Id};
use rveg_core::{Curve, Envelope, Keyframe, Time};

use crate::inspector::set_at;

/// The sound is made a little before it is heard: what the hand holds is written that far ahead.
const AHEAD: f64 = 0.5;
/// How long it takes, once let go, to be back where it was written.
const BACK: f64 = 0.12;
/// A keyframe that changes less than that, over the way of the slider, says nothing.
const FINE: f32 = 0.003;
/// A hand that was not seen for that long is gone.
const GONE: Duration = Duration::from_millis(800);
/// Past that many instants, those before are done with.
const MANY: usize = 1500;

/// One setting in a hand.
#[derive(Clone)]
struct Trace {
    id: Id,
    before: Envelope<f32>,
    /// What was written last: something else changed it if it is not there any more.
    wrote: Envelope<f32>,
    /// Where the hand was, instant after instant.
    drawn: Vec<(Time, f32)>,
    seen: Instant,
}

#[derive(Clone, Default)]
struct Hands {
    playing: bool,
    all: Vec<Trace>,
}

fn with<R>(ctx: &Context, f: impl FnOnce(&mut Hands) -> R) -> R {
    ctx.data_mut(|d| f(d.get_temp_mut_or_default(Id::unique("hands that hold a setting"))))
}

/// Whether the project plays, at each picture.
pub fn playing(ctx: &Context, on: bool) {
    with(ctx, |h| h.playing = on);
}

/// What the hand has `id` at while the project plays: where a control is drawn, and what it moves from.
pub fn value(ctx: &Context, id: Id) -> Option<f32> {
    with(ctx, |h| h.playing.then(|| h.all.iter().find(|t| t.id == id && t.seen.elapsed() < GONE)?.drawn.last().map(|d| d.1)).flatten())
}

/// How a setting is held at this picture.
pub struct Grip<'a> {
    pub id: Id,
    /// The cursor, in the time of the setting, and how close a keyframe is this one.
    pub t: Time,
    pub near: Time,
    /// Still held.
    pub held: bool,
    /// How far along the way of its slider a value is, from 0 to 1.
    pub at: &'a dyn Fn(f32) -> f32,
}

/// `v` is given by hand to `env` (`None`: it did not move), as [`set_at`] does when the project does not play. Returns
/// whether something changed.
pub fn set(ctx: &Context, env: &mut Envelope<f32>, v: Option<f32>, g: Grip) -> bool {
    let (playing, mut trace) = with(ctx, |h| {
        h.all.retain(|t| t.seen.elapsed() < GONE);
        (h.playing, h.all.iter().position(|t| t.id == g.id).map(|k| h.all.swap_remove(k)))
    });
    trace = trace.filter(|t| t.wrote == *env);
    let Some(v) = v.or_else(|| trace.as_ref()?.drawn.last().map(|d| d.1)) else { return false };
    if !(playing && g.held && env.is_animated()) {
        match trace {
            // It ends where the hand was last: a value given as it lets go is that of a mouse that slips.
            Some(t) => *env = t.written(false, g.at),
            None => set_at(env, g.t, g.near, v),
        }
        return true;
    }
    let mut trace = match trace {
        Some(mut t) => {
            let last = t.drawn[t.drawn.len() - 1].0;
            // Played again from elsewhere: another passage of the hand.
            if g.t < last || g.t > last + Time::from_seconds(1.0) {
                t.before = t.written(false, g.at);
                t.drawn.clear();
            } else if t.drawn.len() >= MANY {
                t.before = t.written(false, g.at);
                t.drawn.drain(..t.drawn.len() - 1);
            }
            t
        }
        None => Trace { id: g.id, before: env.clone(), wrote: env.clone(), drawn: Vec::new(), seen: Instant::now() },
    };
    if trace.drawn.is_empty() {
        // From what it was at the picture before.
        let from = (g.t - g.near.scale(2.0)).max(Time::ZERO);
        if from < g.t {
            trace.drawn.push((from, trace.before.value_at(from)));
        }
    }
    match trace.drawn.last_mut() {
        Some(last) if last.0 == g.t => last.1 = v,
        _ => trace.drawn.push((g.t, v)),
    }
    *env = trace.written(true, g.at);
    (trace.wrote, trace.seen) = (env.clone(), Instant::now());
    with(ctx, |h| h.all.push(trace));
    true
}

impl Trace {
    /// The keyframes with what the hand did, `going` on or let go.
    fn written(&self, going: bool, at: &dyn Fn(f32) -> f32) -> Envelope<f32> {
        let ((first, _), (last, v)) = (self.drawn[0], self.drawn[self.drawn.len() - 1]);
        let hand = Envelope::from_keys(self.drawn.iter().map(|(t, v)| Keyframe::new(*t, *v, Curve::Linear))).thinned(first, last, FINE, at);
        let until = if going { last + Time::from_seconds(AHEAD) } else { last };
        let old = self.before.keys();
        let mut keys: Vec<Keyframe<f32>> = old.iter().filter(|k| k.time < first).cloned().chain(hand.keys().iter().cloned()).collect();
        let later = &old[old.partition_point(|k| k.time <= until)..];
        // Nothing is written after: it stays there.
        if let Some(next) = later.first() {
            if going {
                keys.push(Keyframe::new(until, v, Curve::Linear));
            }
            let back = until + Time::from_seconds(BACK);
            if back < next.time {
                // On the way there was, for the part of it that is left.
                let mut there = self.before.clone();
                there.place(back, self.before.value_at(back));
                keys.extend(there.keys().iter().find(|k| k.time == back).cloned());
            }
            keys.extend(later.iter().cloned());
        }
        Envelope::from_keys(keys).animated()
    }
}

/// How far along a slider from `min` to `max` a value is.
pub fn along(min: f32, max: f32) -> impl Fn(f32) -> f32 {
    move |v| (v - min) / (max - min).max(f32::MIN_POSITIVE)
}

#[cfg(test)]
mod tests {
    use super::*;

    const PICTURE: f64 = 1.0 / 60.0;

    fn s(x: f64) -> Time {
        Time::from_seconds(x)
    }

    /// The hand holds a slider from 0 to 1, from one instant to another, at each picture.
    fn hold(ctx: &Context, env: &mut Envelope<f32>, from: f64, to: f64, at: impl Fn(f64) -> f32) {
        let mut last = f32::NAN;
        for i in 0..=((to - from) / PICTURE).round() as usize {
            let t = from + i as f64 * PICTURE;
            // As a slider says it: only what moves.
            let v = Some(at(t)).filter(|v| *v != last);
            last = at(t);
            assert!(set(ctx, env, v, Grip { id: Id::unique("a"), t: s(t), near: s(PICTURE / 2.0), held: true, at: &along(0.0, 1.0) }));
            assert_eq!((value(ctx, Id::unique("a")), env.value_at(s(t))), (Some(last), last), "heard as it is held");
            assert_eq!(env.value_at(s(t + 0.4)), last, "a little ahead too");
        }
    }

    fn let_go(ctx: &Context, env: &mut Envelope<f32>, t: f64) -> bool {
        set(ctx, env, None, Grip { id: Id::unique("a"), t: s(t), near: s(PICTURE / 2.0), held: false, at: &along(0.0, 1.0) })
    }

    #[test]
    fn what_the_hand_does_replaces_what_was_there_and_nothing_else() {
        let ctx = Context::default();
        playing(&ctx, true);
        let old = Envelope::from_keys([(0.0, 0.0), (1.5, 1.0), (2.0, 0.2), (2.1, 0.9), (4.0, 0.0), (6.0, 1.0)].map(|(t, v)| Keyframe::at(t, v, Curve::Linear)));
        let mut env = old.clone();
        // It goes up, stays, and comes down again.
        let way = |t: f64| (if t < 1.5 { t - 0.5 } else if t < 2.5 { 1.0 } else { 3.5 - t }) as f32 * 0.8;
        hold(&ctx, &mut env, 1.0, 3.0, way);
        assert!(let_go(&ctx, &mut env, 3.0));
        for i in 0..700 {
            let t = i as f64 / 100.0;
            let wanted = if (1.0..=3.0).contains(&t) { way(t) } else { old.value_at(s(t)) };
            if !(1.0 - 0.02..1.0).contains(&t) && !(3.0..3.0 + BACK).contains(&t) {
                assert!((env.value_at(s(t)) - wanted).abs() < 0.004, "{t}: {} for {wanted}", env.value_at(s(t)));
            }
        }
        // Two seconds of a hand at sixty pictures a second: only what matters.
        assert!(env.keys().len() <= 10, "{:?}", env.keys());
        assert_eq!((value(&ctx, Id::unique("a")), let_go(&ctx, &mut env, 3.1)), (None, false), "nobody holds it any more");
    }

    #[test]
    fn with_nothing_after_it_stays_where_it_was_left() {
        let ctx = Context::default();
        playing(&ctx, true);
        let mut env = Envelope::constant(0.5f32).animated();
        hold(&ctx, &mut env, 2.0, 3.0, |t| (t - 2.0) as f32);
        let_go(&ctx, &mut env, 3.0);
        assert_eq!([0.0, 1.9, 3.0, 9.0].map(|t| (env.value_at(s(t)) * 1000.0).round()), [500.0, 500.0, 1000.0, 1000.0]);
        assert!(env.keys().len() <= 5, "{:?}", env.keys());
    }

    #[test]
    fn a_loop_writes_again_over_the_last_time() {
        let ctx = Context::default();
        playing(&ctx, true);
        let mut env = Envelope::from_keys([(0.0, 0.0), (5.0, 0.0)].map(|(t, v)| Keyframe::at(t, v, Curve::Linear)));
        hold(&ctx, &mut env, 1.0, 3.0, |_| 1.0);
        // Back to the start of the loop, without letting go.
        hold(&ctx, &mut env, 1.0, 2.0, |_| 0.5);
        let_go(&ctx, &mut env, 2.0);
        assert_eq!([0.5, 1.5, 1.9, 2.5, 2.9, 3.5].map(|t| env.value_at(s(t))), [0.0, 0.5, 0.5, 1.0, 1.0, 0.0]);
    }

    #[test]
    fn a_setting_that_is_not_animated_or_a_project_that_does_not_play_only_take_the_value() {
        let ctx = Context::default();
        let grip = |held: bool| Grip { id: Id::unique("a"), t: s(1.0), near: s(0.01), held, at: &|v| v };
        playing(&ctx, true);
        let mut fixed = Envelope::constant(0.0f32);
        assert!(set(&ctx, &mut fixed, Some(0.7), grip(true)) && !set(&ctx, &mut fixed, None, grip(true)));
        assert_eq!(fixed, Envelope::constant(0.7));
        playing(&ctx, false);
        let mut moving = Envelope::from_keys([(0.0, 0.0), (5.0, 1.0)].map(|(t, v)| Keyframe::at(t, v, Curve::Linear)));
        assert!(set(&ctx, &mut moving, Some(0.7), grip(true)) && !set(&ctx, &mut moving, None, grip(true)));
        assert_eq!(moving.keys().iter().map(|k| (k.time, k.value)).collect::<Vec<_>>(), [(s(0.0), 0.0), (s(1.0), 0.7), (s(5.0), 1.0)]);
        // The project stops while it is held: what was done stays, and what comes next is there alone.
        playing(&ctx, true);
        hold(&ctx, &mut moving, 2.0, 3.0, |_| 0.2);
        playing(&ctx, false);
        assert!(set(&ctx, &mut moving, Some(0.3), Grip { t: s(3.0), ..grip(true) }));
        let n = moving.keys().len();
        assert!(set(&ctx, &mut moving, Some(0.4), Grip { t: s(3.0), ..grip(true) }));
        assert_eq!((moving.keys().len(), moving.value_at(s(3.0)), moving.value_at(s(2.5))), (n, 0.4, 0.3), "one keyframe moved");
    }

    #[test]
    fn what_changed_meanwhile_is_not_written_over() {
        let ctx = Context::default();
        playing(&ctx, true);
        let mut env = Envelope::from_keys([(0.0, 0.0), (5.0, 0.0)].map(|(t, v)| Keyframe::at(t, v, Curve::Linear)));
        let undone = env.clone();
        hold(&ctx, &mut env, 1.0, 2.0, |_| 1.0);
        // Undone while it is held.
        env.clone_from(&undone);
        assert!(!let_go(&ctx, &mut env, 2.0));
        assert_eq!(env, undone);
    }
}
