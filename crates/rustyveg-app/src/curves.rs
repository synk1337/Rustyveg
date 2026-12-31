//! What the Curves panel shows and changes ([`crate::curves_ui`]): the settings of a clip or of a track
//! that can move, each as a line, and what is done to it. Nothing here knows of the screen.
//!
//! A line has a *height* at each instant. That of a number is the number itself, but for two: a speed,
//! whose line is the one the timeline draws ([`speed_height`]), and a pan, whose left is up as it is
//! there. What is not a number (a frame, a mask) has the way it has gone since its first keyframe: from
//! 0 to 1 at the last one, each part as high as what moves there.

use rveg_core::i18n::{self, n_, trc};
use rveg_core::window::Window;
use rveg_core::{Curve, Envelope, Handles, Keyframe, Lerp, ParamKind, ParamValue, Time, speed_at_height, speed_height, tr};
use rveg_engine::model::LOUDEST_DB;
use rveg_engine::{Id, Project, Runtime, edit};
use rveg_video::color::Wheel;
use rveg_video::{CropRect, PanCrop};

use crate::app::FxTarget;
use crate::keys_view::{self, WindowKeys};
use crate::mixer::TOP_DB;
use crate::{color_keys, fx_keys};

/// Silence, at the bottom of a volume (dB).
const SILENCE_DB: f32 = -96.0;

/// A setting that can move.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum What {
    Speed,
    /// The frame of Pan/Crop.
    Frame,
    Opacity,
    Volume,
    Pan,
    /// How far behind who listens, on six speakers.
    Depth,
    /// How much of a track or of a bus this bus gets.
    Send(Id),
    /// The setting `name` of the effect number `fx`.
    Setting { fx: usize, name: String },
    /// The window number `nth` of the mask of the effect number `fx`.
    Mask { fx: usize, nth: usize },
    /// A number of the color grade ([`crate::color_keys`]): of the whole, or of its correction layer of this number.
    Color { layer: Option<usize>, name: &'static str },
    /// A color wheel.
    Wheel { layer: Option<usize>, name: &'static str },
    /// The window number `nth` of a correction layer.
    Window { layer: usize, nth: usize },
}

/// The setting of a clip or of a track.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Which {
    pub of: FxTarget,
    pub what: What,
}

/// It, as the project has it.
#[derive(Clone, Debug, PartialEq)]
pub enum Value {
    /// `None`: 100 % all along.
    Speed(Option<Envelope<f64>>),
    Number(Envelope<f32>),
    Frame(Box<PanCrop>),
    Mask(Box<Window>),
    Wheel(Envelope<Wheel>),
}

/// How the heights of a line are read.
#[derive(Clone, Debug, PartialEq)]
pub enum Scale {
    Speed,
    /// In dB, up to this one.
    Volume(f32),
    /// From 0 to 1.
    Opacity,
    /// From −1, the left, to 1.
    Pan,
    /// From 0, in front, to 1, behind.
    Depth,
    /// `plugin`: it is a plug-in of others that says how it is written.
    Setting { min: f32, max: f32, step: f32, usual: f32, unit: &'static str, plugin: Option<(&'static str, &'static str)> },
    Way,
}

/// A keyframe of a line.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Key {
    pub time: Time,
    pub curve: Curve,
    /// Its height.
    pub at: f64,
}

/// A setting drawn as a line.
#[derive(Clone, Debug)]
pub struct Line {
    pub which: Which,
    pub name: String,
    /// The effect it is a setting of; may be empty.
    pub group: String,
    pub scale: Scale,
    pub value: Value,
    /// None: it does not move.
    pub keys: Vec<Key>,
    /// Its clip starts so long after the one the panel is about.
    pub after: Time,
}

/// What is between two keyframes of a line, one after the other.
#[derive(Clone, Copy, Debug)]
pub struct Part {
    pub a: Key,
    pub b: Key,
    /// How many heights of the line one height of its curve is ([`rveg_core::handles`]).
    unit: f64,
    /// Not of a number: its curve is the way from one keyframe to the other.
    way: bool,
    /// It never goes past its two keyframes.
    within: bool,
}

/// Which handle of a part.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Side {
    /// Of its first keyframe.
    Leave,
    Arrive,
}

/// Written as silence from there down, as in the timeline.
const UNHEARD_DB: f64 = -60.0;

impl Scale {
    /// Its lowest and its highest heights.
    pub fn bounds(&self) -> (f64, f64) {
        match self {
            Scale::Speed | Scale::Opacity | Scale::Way => (0.0, 1.0),
            Scale::Depth => (-1.0, 0.0),
            Scale::Volume(top) => (SILENCE_DB.into(), (*top).into()),
            Scale::Pan => (-1.0, 1.0),
            Scale::Setting { min, max, .. } => ((*min).into(), (*max).into()),
        }
    }

    fn kept(&self, height: f64) -> f64 {
        let (low, high) = self.bounds();
        height.clamp(low, high)
    }

    fn height(&self, value: f64) -> f64 {
        match self {
            Scale::Speed => speed_height(value),
            Scale::Pan | Scale::Depth => -value,
            _ => value,
        }
    }

    fn value(&self, height: f64) -> f64 {
        match self {
            Scale::Speed => speed_at_height(height),
            Scale::Pan | Scale::Depth => -height,
            _ => height,
        }
    }

    /// The height of what is written `n`: percents for the parts of 1.
    pub fn height_of(&self, n: f64) -> f64 {
        match self {
            Scale::Speed | Scale::Opacity | Scale::Pan | Scale::Depth => self.height(n / 100.0),
            _ => n,
        }
    }

    pub fn shown(&self, height: f64) -> f64 {
        match self {
            Scale::Speed | Scale::Opacity | Scale::Pan | Scale::Depth | Scale::Way => self.value(height) * 100.0,
            _ => height,
        }
    }

    /// What follows the number.
    pub fn unit(&self) -> String {
        match self {
            Scale::Speed | Scale::Opacity | Scale::Pan | Scale::Depth | Scale::Way => trc("unit suffix", "%").to_owned(),
            Scale::Volume(_) => " dB".to_owned(),
            Scale::Setting { plugin: Some(_), .. } => String::new(),
            Scale::Setting { unit: "", .. } => String::new(),
            Scale::Setting { unit, .. } => format!(" {}", i18n::tr(unit)),
        }
    }

    pub fn decimals(&self) -> usize {
        match self {
            Scale::Speed | Scale::Volume(_) => 1,
            Scale::Opacity | Scale::Pan | Scale::Depth | Scale::Way => 0,
            Scale::Setting { step, .. } if *step > 0.0 && step.fract() == 0.0 => 0,
            // As the sliders of the effects.
            Scale::Setting { min, max, .. } => (3 - (max - min).max(1e-3).log10().floor() as i32).clamp(1, 4) as usize,
        }
    }

    pub fn text(&self, height: f64) -> String {
        match self {
            Scale::Volume(_) if height <= UNHEARD_DB => "−∞ dB".to_owned(),
            Scale::Volume(_) => format!("{height:+.1} dB").replace('-', "−"),
            Scale::Speed => crate::timeline::velocity_text((self.value(height) * 1000.0).round() / 1000.0),
            Scale::Pan if height.abs() < 0.005 => tr!("center").to_owned(),
            Scale::Pan if height > 0.0 => tr!("{value}% left", value = format!("{:.0}", height * 100.0)),
            Scale::Pan => tr!("{value}% right", value = format!("{:.0}", -height * 100.0)),
            Scale::Depth => crate::around_ui::depth_text(-height as f32),
            Scale::Opacity | Scale::Way => tr!("{value}%", value = format!("{:.0}", height * 100.0 + 0.0)),
            Scale::Setting { plugin: Some((id, setting)), .. } => rveg_plugins::text(id, setting, height as f32).unwrap_or_else(|| i18n::decimal(height, 2)),
            Scale::Setting { .. } => format!("{}{}", i18n::decimal(height + 0.0, self.decimals()), self.unit()),
        }
    }

    /// Written beside a line of [`Scale::marks`]: as short as it can be.
    pub fn mark(&self, height: f64) -> String {
        let short = |n: f64| {
            let text = format!("{n:.4}");
            let digits = text.trim_end_matches('0').rsplit_once('.').map_or(0, |(_, d)| d.len());
            i18n::decimal(n + 0.0, digits)
        };
        match self {
            Scale::Volume(_) if height > UNHEARD_DB => format!("{}{} dB", if height > 0.0 { "+" } else { "" }, short(height)).replace('-', "−"),
            Scale::Setting { plugin: None, .. } => format!("{}{}", short(height), self.unit()),
            _ => self.text(height),
        }
    }

    /// The value a double-click gives back; `None`: none is.
    pub fn usual(&self) -> Option<f64> {
        match self {
            Scale::Speed => Some(speed_height(1.0)),
            Scale::Opacity => Some(1.0),
            Scale::Volume(_) | Scale::Pan | Scale::Depth => Some(0.0),
            Scale::Setting { usual, .. } => Some((*usual).into()),
            Scale::Way => None,
        }
    }

    /// The heights that hold what goes by.
    pub fn stops(&self) -> Vec<f64> {
        match self {
            Scale::Speed => vec![speed_height(0.0), speed_height(1.0)],
            _ => self.usual().into_iter().collect(),
        }
    }

    /// The height a hand means: without endless decimals.
    pub fn round(&self, height: f64) -> f64 {
        let to = |v: f64, step: f64| (v / step).round() * step;
        let rounded = match self {
            Scale::Speed | Scale::Opacity | Scale::Pan | Scale::Depth => self.height(to(self.value(height), 0.01)),
            Scale::Volume(_) => to(height, 0.1),
            Scale::Setting { step, min, .. } if *step > 0.0 => f64::from(*min) + to(height - f64::from(*min), (*step).into()),
            Scale::Setting { .. } => to(height, 0.1f64.powi(self.decimals() as i32)),
            Scale::Way => height,
        };
        self.kept(rounded)
    }

    /// Heights worth a line across the panel, between `low` and `high`: `most` of them, no more.
    pub fn marks(&self, low: f64, high: f64, most: usize) -> Vec<f64> {
        let most = most.max(2);
        if *self == Scale::Speed {
            // Those people think of, then fewer of them.
            const ALL: [&[f64]; 6] = [
                &[-1.0, -0.75, -0.5, -0.25, 0.0, 0.25, 0.5, 0.75, 1.0, 1.25, 1.5, 1.75, 2.0, 2.5, 3.0, 3.5, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0, 10.0],
                &[-1.0, -0.5, 0.0, 0.25, 0.5, 0.75, 1.0, 1.5, 2.0, 3.0, 4.0, 6.0, 8.0, 10.0],
                &[-1.0, -0.5, 0.0, 0.5, 1.0, 1.5, 2.0, 3.0, 4.0, 6.0, 10.0],
                &[-1.0, 0.0, 0.5, 1.0, 2.0, 4.0, 10.0],
                &[-1.0, 0.0, 1.0, 3.0, 10.0],
                &[0.0, 1.0, 10.0],
            ];
            let inside = |set: &[f64]| set.iter().map(|v| speed_height(*v)).filter(|h| (low..=high).contains(h)).collect::<Vec<_>>();
            // The closest two of them: the marks are not evenly spread.
            let room = (high - low) / most as f64;
            let apart = |set: &Vec<f64>| set.windows(2).all(|w| w[1] - w[0] >= room);
            return ALL.iter().map(|set| inside(set)).find(apart).unwrap_or_default();
        }
        let steps: &[f64] = if matches!(self, Scale::Volume(_)) { &[1.0, 2.0, 3.0, 6.0] } else { &[1.0, 2.0, 5.0] };
        let least = (high - low) / most as f64;
        let mut size = 10f64.powf(least.max(1e-9).log10().floor());
        if matches!(self, Scale::Volume(_)) {
            // 12 dB, 24 dB: by the double.
            size = size.min(1.0);
        }
        let step = loop {
            if let Some(s) = steps.iter().map(|s| s * size).find(|s| *s >= least) {
                break s;
            }
            size *= if matches!(self, Scale::Volume(_)) && size >= 1.0 { 2.0 } else { 10.0 };
        };
        let first = (low / step).ceil() as i64;
        let all = (first..).map(|n| n as f64 * step).take_while(|h| *h <= high).take(200);
        match self {
            // Silence once, at the bottom.
            Scale::Volume(_) => std::iter::once(SILENCE_DB.into()).filter(|h| (low..=high).contains(h)).chain(all.filter(|h| *h > UNHEARD_DB)).collect(),
            _ => all.collect(),
        }
    }
}

impl What {
    /// The name of its changes in the history.
    pub fn undo_label(&self) -> &'static str {
        match self {
            What::Speed => n_("Velocity curve"),
            What::Frame => n_("Pan/Crop"),
            What::Opacity => n_("Opacity"),
            What::Volume => n_("Volume envelope"),
            What::Pan => n_("Pan envelope"),
            What::Depth => n_("Front / back envelope"),
            What::Send(_) => n_("Level of a send"),
            What::Setting { .. } | What::Mask { .. } | What::Window { .. } => n_("Keyframes"),
            What::Color { .. } => n_("Color setting"),
            What::Wheel { .. } => n_("Color wheels"),
        }
    }

    /// Whether it is of the color grade.
    pub fn is_color(&self) -> bool {
        matches!(self, What::Color { .. } | What::Wheel { .. } | What::Window { .. })
    }
}

/// How far a frame goes from `a` to `b`: so many times its own size, zoom and turn included.
fn away(a: &CropRect, b: &CropRect) -> f64 {
    let size = ((a.width * b.width).abs().sqrt()).max(1e-6);
    let moved = (b.center_x - a.center_x).hypot(b.center_y - a.center_y) / size;
    let grown = (b.width.max(1e-6) / a.width.max(1e-6)).ln().abs().max((b.height.max(1e-6) / a.height.max(1e-6)).ln().abs());
    moved + grown + (b.rotation - a.rotation).abs() / 90.0
}

/// The heights of what goes `ways[i]` from its keyframe `i` to the next one.
fn climbed(ways: &[f64]) -> Vec<f64> {
    let most = ways.iter().copied().fold(0.0, f64::max);
    // None of what moves is too low to be seen, and its handles held.
    let shares: Vec<f64> = ways.iter().map(|w| if *w > 1e-9 { w.max(most * 0.2) } else { 0.0 }).collect();
    let all = shares.iter().sum::<f64>().max(f64::MIN_POSITIVE);
    let mut sum = 0.0;
    let mut heights = vec![0.0];
    for share in shares {
        sum += share;
        heights.push(sum / all);
    }
    heights
}

impl Value {
    /// Its keyframes, with their heights on `scale`.
    fn keys(&self, scale: &Scale) -> Vec<Key> {
        fn numbers<T: Lerp + Copy + Into<f64>>(env: &Envelope<T>, scale: &Scale) -> Vec<Key> {
            env.keys().iter().map(|k| Key { time: k.time, curve: k.curve, at: scale.kept(scale.height(k.value.into())) }).collect()
        }
        let climbing = |keys: Vec<(Time, Curve)>, ways: Vec<f64>| keys.into_iter().zip(climbed(&ways)).map(|((time, curve), at)| Key { time, curve, at }).collect();
        match self {
            Value::Speed(env) => env.iter().flat_map(|env| numbers(env, scale)).collect(),
            Value::Number(env) if env.is_animated() => numbers(env, scale),
            Value::Number(_) => Vec::new(),
            Value::Frame(pc) => climbing(keys_view::Keys::keys(&**pc), pc.frame.keys().windows(2).map(|k| away(&k[0].value, &k[1].value)).collect()),
            Value::Mask(w) => {
                let keys = keys_view::Keys::keys(&WindowKeys(&mut w.as_ref().clone()));
                let moves = |a: Time, b: Time| w.shape.value_at(a) != w.shape.value_at(b) || w.path.value_at(a) != w.path.value_at(b);
                let ways = keys.windows(2).map(|k| if moves(k[0].0, k[1].0) { 1.0 } else { 0.0 }).collect();
                climbing(keys, ways)
            }
            Value::Wheel(env) if env.is_animated() => climbing(keys_view::Keys::keys(env), env.keys().windows(2).map(|k| color_keys::away(&k[0].value, &k[1].value)).collect()),
            Value::Wheel(_) => Vec::new(),
        }
    }

    /// How far it goes between the instants `a` and `b`, as the eye sees it: a number, in what is written of it.
    fn gone(&self, scale: &Scale, a: Time, b: Time) -> Option<f64> {
        let far = |a: f64, b: f64| Some((scale.shown(scale.height(b)) - scale.shown(scale.height(a))).abs());
        match self {
            Value::Number(env) => far(env.value_at(a).into(), env.value_at(b).into()),
            Value::Frame(pc) => Some(away(&pc.keyed_at(a), &pc.keyed_at(b))),
            Value::Wheel(env) => Some(color_keys::away(&env.value_at(a), &env.value_at(b))),
            Value::Speed(_) | Value::Mask(_) => None,
        }
    }

    fn keyed(&mut self) -> Option<Box<dyn keys_view::Keys + '_>> {
        match self {
            Value::Speed(env) => env.as_mut().map(|e| Box::new(e) as Box<dyn keys_view::Keys>),
            Value::Number(env) => Some(Box::new(env)),
            Value::Frame(pc) => Some(Box::new(&mut **pc)),
            Value::Mask(w) => Some(Box::new(WindowKeys(w))),
            Value::Wheel(env) => Some(Box::new(env)),
        }
    }

    /// The curves of the parts that start at these keyframes.
    pub fn set_curves(&mut self, curves: &[(Time, Curve)]) {
        for (t, curve) in curves {
            match self {
                Value::Speed(Some(env)) => {
                    if let Some(i) = env.keys().iter().position(|k| k.time == *t) {
                        edit::set_speed_curve(env, i, *curve);
                    }
                }
                _ => {
                    if let Some(mut keys) = self.keyed() {
                        keys.set_curve(&[*t], *curve);
                    }
                }
            }
        }
    }

    /// The instants of its keyframes, if they can be copied from here.
    pub fn times(&self) -> Vec<Time> {
        match self {
            Value::Speed(env) => env.iter().flat_map(|e| e.keys()).map(|k| k.time).collect(),
            Value::Number(env) if env.is_animated() => env.keys().iter().map(|k| k.time).collect(),
            Value::Wheel(env) if env.is_animated() => env.keys().iter().map(|k| k.time).collect(),
            _ => Vec::new(),
        }
    }

    /// The same with its keyframes at `times` only: those to copy.
    pub fn only(&self, times: &[Time]) -> Value {
        fn some<T: Lerp>(env: &Envelope<T>, times: &[Time]) -> Option<Envelope<T>> {
            let keys: Vec<_> = env.keys().iter().filter(|k| times.contains(&k.time)).cloned().collect();
            (!keys.is_empty()).then(|| Envelope::from_keys(keys).animated())
        }
        match self {
            Value::Speed(env) => Value::Speed(env.as_ref().and_then(|e| some(e, times))),
            Value::Number(env) => Value::Number(some(env, times).unwrap_or_else(|| Envelope::constant(env.value_at(Time::ZERO)))),
            Value::Wheel(env) => Value::Wheel(some(env, times).unwrap_or_else(|| Envelope::constant(env.value_at(Time::ZERO)))),
            other => other.clone(),
        }
    }

    /// Takes the keyframes `copied` ([`Value::only`]), the first one at `at` (`None`: at the same instants); those they
    /// cover give way. Returns their instants.
    pub fn paste(&mut self, copied: &Value, at: Option<Time>) -> Vec<Time> {
        fn all<T: Lerp>(own: Option<&Envelope<T>>, copied: &Envelope<T>, by: Time) -> Envelope<T> {
            let new: Vec<_> = copied.keys().iter().map(|k| Keyframe { time: k.time + by, ..k.clone() }).collect();
            let covered = new[0].time..=new[new.len() - 1].time;
            let own = own.into_iter().flat_map(|e| e.keys()).filter(|k| !covered.contains(&k.time)).cloned();
            Envelope::from_keys(own.chain(new.clone())).animated()
        }
        let times = copied.times();
        let Some(first) = times.iter().min() else { return Vec::new() };
        let by = at.map_or(Time::ZERO, |t| t - *first);
        match (&mut *self, copied) {
            (Value::Speed(own), Value::Speed(Some(copied))) => *own = Some(all(own.as_ref(), copied, by)),
            (Value::Number(own), Value::Number(copied)) => *own = all(Some(&*own).filter(|e| e.is_animated()), copied, by),
            (Value::Wheel(own), Value::Wheel(copied)) => *own = all(Some(&*own).filter(|e| e.is_animated()), copied, by),
            _ => return Vec::new(),
        }
        times.into_iter().map(|t| t + by).collect()
    }

    /// A keyframe at `t` that changes nothing: the line goes through it as it was. The first one of a number is alone.
    pub fn cut(&mut self, t: Time) {
        fn first<T: Lerp>(still: &Envelope<T>, t: Time) -> Envelope<T> {
            Envelope::from_keys([Keyframe { time: t, ..still.keys()[0].clone() }]).animated()
        }
        match self {
            Value::Speed(env @ None) => *env = Some(first(&edit::normal_speed(), t)),
            Value::Speed(Some(env)) => edit::cut_speed(env, t),
            Value::Number(env) if !env.is_animated() => *env = first(env, t),
            Value::Wheel(env) if !env.is_animated() => *env = first(env, t),
            _ => {
                if let Some(mut keys) = self.keyed() {
                    keys.cut(t);
                }
            }
        }
    }

    /// Of a number that does not move: the value at this height.
    pub fn level(&mut self, scale: &Scale, height: f64) {
        if let Value::Number(env) = self {
            *env = Envelope::constant(scale.value(height) as f32);
        }
    }

    /// Without the keyframes at `times`; none left: the value it has at `local`.
    pub fn remove(&mut self, times: &[Time], local: Time) {
        match self {
            Value::Speed(env) => {
                let left: Vec<_> = env.iter().flat_map(|e| e.keys()).filter(|k| !times.contains(&k.time)).cloned().collect();
                *env = (!left.is_empty()).then(|| Envelope::from_keys(left));
            }
            _ => {
                if let Some(mut keys) = self.keyed() {
                    keys.remove(times, local);
                }
            }
        }
    }

    /// The keyframes at `times` moved by `by`, to the heights `to` gives (what is not a number has none).
    pub fn moved(&mut self, scale: &Scale, times: &[Time], by: Time, to: impl Fn(f64) -> f64) {
        fn all<T: Lerp>(env: &mut Envelope<T>, times: &[Time], by: Time, value: impl Fn(&T) -> T) {
            let held = env.is_animated();
            let keys: Vec<Keyframe<T>> = env.keys().iter().map(|k| if times.contains(&k.time) { Keyframe { time: k.time + by, value: value(&k.value), ..k.clone() } } else { k.clone() }).collect();
            *env = Envelope::from_keys(keys);
            if held {
                *env = env.clone().animated();
            }
        }
        // What stays where it is keeps its value to the last decimal.
        let new = |v: f64| {
            let (was, height) = (scale.height(v), to(scale.height(v)));
            if height == was { v } else { scale.value(scale.kept(height)) }
        };
        match self {
            Value::Speed(Some(env)) => {
                let changed: Vec<Time> = env.keys().iter().filter(|k| times.contains(&k.time) && (by != Time::ZERO || new(k.value) != k.value)).map(|k| k.time + by).collect();
                all(env, times, by, |v| new(*v));
                // The parts beside it are the curves drawn.
                for i in 0..env.keys().len() {
                    if changed.contains(&env.keys()[i].time) {
                        env.set_even(i, true);
                        if let Some(before) = i.checked_sub(1) {
                            env.set_even(before, true);
                        }
                    }
                }
            }
            Value::Number(env) => all(env, times, by, |v| new(f64::from(*v)) as f32),
            _ => {
                if let (Some(mut keys), true) = (self.keyed(), by != Time::ZERO) {
                    keys.shift(times, by);
                }
            }
        }
    }
}

impl Part {
    fn span(&self) -> f64 {
        (self.b.time - self.a.time).seconds().max(1e-9)
    }

    /// The heights its curve goes from and to.
    fn ends(&self) -> (f64, f64) {
        if self.way { (0.0, 1.0) } else { (self.a.at / self.unit, self.b.at / self.unit) }
    }

    fn handles(&self) -> Option<Handles> {
        let (low, high) = self.ends();
        let curve = if self.within { self.a.curve.within(low, high) } else { self.a.curve };
        curve.handles(low, high)
    }

    /// Whether its handles can change nothing: a speed that is the same at both ends, and never goes past them.
    pub fn is_stuck(&self) -> bool {
        self.within && self.a.at == self.b.at
    }

    /// Whether its two keyframes are as high.
    pub fn is_level(&self) -> bool {
        (self.b.at - self.a.at).abs() < 1e-9
    }

    /// Its two handles, as parts of the time and of the way ([`Part::shaped`]).
    pub fn way(&self) -> Option<[f64; 4]> {
        let [(t1, h1), (t2, h2)] = self.held_at().filter(|_| !self.is_level())?;
        let part = |t: f64, h: f64| [(t - self.a.time.seconds()) / self.span(), (h - self.a.at) / (self.b.at - self.a.at)];
        let ([x1, y1], [x2, y2]) = (part(t1, h1), part(t2, h2));
        Some([x1, y1, x2, y2])
    }

    /// Where its two handles are: the instant (s) and the height. `None`: it has none, its value is held.
    pub fn held_at(&self) -> Option<[(f64, f64); 2]> {
        let h = self.handles()?;
        let at = |[x, y]: [f64; 2], key: &Key| (self.a.time.seconds() + x * self.span(), key.at + y * self.unit);
        Some([at(h.leave(), &self.a), at(h.arrive(), &self.b)])
    }

    /// Its curve with the handle `side` at this instant (s) and this height, as near as it can be.
    pub fn pulled(&self, scale: &Scale, side: Side, (t, height): (f64, f64)) -> Curve {
        let Some(h) = self.handles() else { return self.a.curve };
        let x = ((t - self.a.time.seconds()) / self.span()).clamp(0.0, 1.0);
        let key = if side == Side::Leave { self.a.at } else { self.b.at };
        let height = if self.within {
            height.clamp(self.a.at.min(self.b.at), self.a.at.max(self.b.at))
        } else if self.way {
            // Up to once too far, or back.
            let (low, high) = (self.a.at, self.b.at);
            height.clamp(2.0 * low - high, 2.0 * high - low)
        } else {
            // The curve never leaves its handles: it stays within what the setting can be.
            scale.kept(height)
        };
        let y = if self.unit == 0.0 { 0.0 } else { (height - key) / self.unit };
        Curve::Free(match side {
            Side::Leave => Handles::new([x, y], h.arrive()),
            Side::Arrive => Handles::new(h.leave(), [x, y]),
        })
    }

    /// The same with handles, if its value was held.
    fn unheld(self) -> Part {
        let curve = if self.a.curve == Curve::Hold { Curve::Linear } else { self.a.curve };
        Part { a: Key { curve, ..self.a }, ..self }
    }

    /// The curve of the shape `way`: its two handles, as parts of the time and of the way.
    pub fn shaped(&self, scale: &Scale, way: [f64; 4]) -> Curve {
        let [x1, y1, x2, y2] = way;
        let rise = self.b.at - self.a.at;
        let at = |x: f64, y: f64| (self.a.time.seconds() + x * self.span(), self.a.at + y * rise);
        let once = Part { a: Key { curve: self.unheld().pulled(scale, Side::Leave, at(x1, y1)), ..self.a }, ..*self };
        once.pulled(scale, Side::Arrive, at(x2, y2))
    }

    /// Whether it is drawn as `curve` would be.
    pub fn is_like(&self, curve: Curve) -> bool {
        let points = |c: Curve| Part { a: Key { curve: c, ..self.a }, ..*self }.held_at();
        let rise = (self.b.at - self.a.at).abs().max(1e-9);
        match (points(self.a.curve), points(curve)) {
            (Some(p), Some(q)) => matches!(self.a.curve, Curve::Free(_)) == matches!(curve, Curve::Free(_)) && p.iter().zip(&q).all(|(p, q)| (p.0 - q.0).abs() < 1e-4 * self.span() && (p.1 - q.1).abs() < 1e-3 * rise),
            _ => self.a.curve == curve,
        }
    }
}

impl Line {
    pub fn moves(&self) -> bool {
        !self.keys.is_empty()
    }

    /// Whether it is a number that does not move, but can be raised and lowered.
    pub fn is_level(&self) -> bool {
        self.keys.is_empty() && matches!(self.value, Value::Number(_))
    }

    /// Whether the value is held on this side of the keyframe number `i`.
    pub fn is_held(&self, i: usize, side: Side) -> bool {
        let start = if side == Side::Leave { Some(i) } else { i.checked_sub(1) };
        start.and_then(|j| self.part(j)).is_some_and(|p| p.a.curve == Curve::Hold)
    }

    /// The part that starts at the keyframe number `i`.
    pub fn part(&self, i: usize) -> Option<Part> {
        let (a, b) = (*self.keys.get(i)?, *self.keys.get(i + 1)?);
        let unit = match self.scale {
            Scale::Way => b.at - a.at,
            Scale::Pan | Scale::Depth => -1.0,
            _ => 1.0,
        };
        Some(Part { a, b, unit, way: self.scale == Scale::Way, within: self.scale == Scale::Speed })
    }

    /// The number of the part `t` is in.
    pub fn part_at(&self, t: Time) -> Option<usize> {
        let i = self.keys.partition_point(|k| k.time <= t).checked_sub(1)?;
        (i + 1 < self.keys.len()).then_some(i)
    }

    /// Its height at `t`.
    pub fn at(&self, t: Time) -> f64 {
        let height = match &self.value {
            Value::Speed(env) => speed_height(env.as_ref().map_or(1.0, |e| e.value_at(t))),
            Value::Number(env) => self.scale.height(env.value_at(t).into()),
            _ => {
                let Some(i) = self.part_at(t) else { return self.keys.iter().rev().find(|k| k.time <= t).map_or(0.0, |k| k.at) };
                let (a, b) = (self.keys[i], self.keys[i + 1]);
                return a.at + (b.at - a.at) * a.curve.shape((t - a.time).0 as f64 / (b.time - a.time).0 as f64);
            }
        };
        self.scale.kept(height)
    }

    /// The line from `from` to `to` (s), a point every `every` seconds or closer: instants and heights.
    pub fn trace(&self, from: f64, to: f64, every: f64) -> Vec<(f64, f64)> {
        let every = every.max(1e-6);
        let mut points = vec![(from, self.at(Time::from_seconds(from)))];
        for i in 0..self.keys.len() {
            let (a, next) = (self.keys[i], self.keys.get(i + 1));
            let start = a.time.seconds();
            if (from..=to).contains(&start) {
                points.push((start, a.at));
            }
            let Some(b) = next.filter(|b| b.time.seconds() > from && start < to) else { continue };
            let (end, span) = (b.time.seconds(), b.time.seconds() - start);
            let n = ((span / every).ceil() as usize).clamp(1, 1500);
            let part = self.part(i).expect("a keyframe follows");
            match a.curve {
                Curve::Hold => points.push((end, a.at)),
                // Along the curve: it may be upright.
                Curve::Free(_) => {
                    let (h, (low, high)) = (part.handles().expect("a hand-drawn curve"), part.ends());
                    let at = |s: f64| (start + h.time(s) * span, if part.way { a.at + part.unit * h.height(low, high, s) } else { self.scale.kept(part.unit * h.height(low, high, s)) });
                    points.extend((1..n.max(24)).map(|k| at(k as f64 / n.max(24) as f64)));
                }
                _ => points.extend((1..n).map(|k| start + span * k as f64 / n as f64).filter(|t| (from..=to).contains(t)).map(|t| (t, self.at(Time::from_seconds(t))))),
            }
        }
        points.push((to, self.at(Time::from_seconds(to))));
        points
    }

    /// How fast it goes from `from` to `to` (s), whichever way, a point every `every` seconds or closer: instants, and
    /// how much a second. Nothing before its first keyframe or after its last one; what jumps has no speed.
    pub fn pace(&self, from: f64, to: f64, every: f64) -> Vec<(f64, f64)> {
        let every = every.max(1e-6);
        let mut points = Vec::new();
        let mut next = self.keys.partition_point(|k| k.time.seconds() <= from).max(1);
        while next < self.keys.len() && self.keys[next - 1].time.seconds() < to {
            // Those closer together than what is drawn (one at each picture, seen from afar) are one part.
            let first = next - 1;
            let close = |i: usize| (self.keys[i].time - self.keys[first].time).seconds() <= every;
            while next + 1 < self.keys.len() && close(next + 1) {
                next += 1;
            }
            let (one, k) = (next == first + 1, &self.keys[first]);
            let (a, b) = (k.time.seconds(), self.keys[next].time.seconds());
            next += 1;
            let (start, end) = (a.max(from), b.min(to));
            if end <= start {
                continue;
            }
            if one && k.curve == Curve::Hold {
                points.extend([(start, 0.0), (end, 0.0)]);
                continue;
            }
            // From one side only at each keyframe: a corner is a jump.
            let half = if one { (every / 2.0).min((b - a) / 4.0) } else { (b - a) / 2.0 };
            let n = (((end - start) / every).ceil() as usize).clamp(1, 1500);
            points.extend((0..=n).map(|i| start + (end - start) * i as f64 / n as f64).map(|t| {
                let (before, after) = (Time::from_seconds((t - half).max(a)), Time::from_seconds((t + half).min(b)));
                let gone = self.value.gone(&self.scale, before, after).unwrap_or_else(|| 100.0 * (self.at(after) - self.at(before)).abs());
                (t, gone / (after - before).seconds().max(1e-9))
            }));
        }
        points
    }

    /// How far the keyframes at `times` can move together: they stay between those that do not, `gap` apart, and
    /// within `length`. A speed starts with its clip.
    pub fn room(&self, times: &[Time], gap: Time, length: Time) -> (Time, Time) {
        let picked = |k: &Key| times.contains(&k.time);
        let (mut low, mut high) = (Time(i64::MIN), Time(i64::MAX));
        for (i, k) in self.keys.iter().enumerate().filter(|(_, k)| picked(k)) {
            let before = self.keys[..i].iter().rev().find(|k| !picked(k)).map_or(Time::ZERO, |k| k.time + gap);
            let after = self.keys[i + 1..].iter().find(|k| !picked(k)).map_or(length, |k| k.time - gap);
            low = low.max(before - k.time);
            high = high.min(after - k.time);
            if self.scale == Scale::Speed && i == 0 && k.time == Time::ZERO {
                (low, high) = (Time::ZERO, Time::ZERO);
            }
        }
        (low.min(Time::ZERO), high.max(Time::ZERO))
    }

    /// The slope (heights a second) of a line that goes smoothly through the keyframe number `i`: flat at both ends of
    /// the line, and where it turns back.
    fn slope(&self, i: usize) -> f64 {
        let (Some(before), Some(after)) = (i.checked_sub(1).and_then(|j| self.part(j)), self.part(i)) else { return 0.0 };
        let (h, k) = (before.span(), after.span());
        let (p, q) = ((before.b.at - before.a.at) / h, (after.b.at - after.a.at) / k);
        if p * q <= 0.0 { 0.0 } else { 3.0 * (h + k) / ((2.0 * k + h) / p + (k + 2.0 * h) / q) }
    }

    /// The curves around the keyframes at `times` once the line goes smoothly through them. What is held stays so.
    pub fn smoothed(&self, times: &[Time]) -> Vec<(Time, Curve)> {
        let mut parts: Vec<Option<Part>> = (0..self.keys.len()).map(|i| self.part(i).filter(|p| p.a.curve != Curve::Hold)).collect();
        for i in (0..self.keys.len()).filter(|i| times.contains(&self.keys[*i].time)) {
            let (slope, key) = (self.slope(i), self.keys[i]);
            for (j, side) in i.checked_sub(1).map(|j| (j, Side::Arrive)).into_iter().chain([(i, Side::Leave)]) {
                let Some(part) = &mut parts[j] else { continue };
                let dt = part.span() / if side == Side::Leave { 3.0 } else { -3.0 };
                part.a.curve = part.pulled(&self.scale, side, (key.time.seconds() + dt, key.at + slope * dt));
            }
        }
        parts.iter().enumerate().filter_map(|(i, p)| Some((self.keys[i].time, p.as_ref()?.a.curve))).filter(|(t, c)| self.keys.iter().any(|k| k.time == *t && k.curve != *c)).collect()
    }

    /// The curves of the parts beside the keyframe number `i` with the handle `side` at (instant, height): the other
    /// handle of this keyframe stays in line with it (`both`), as long as it was. A value held gets handles.
    pub fn pulled(&self, i: usize, side: Side, to: (f64, f64), both: bool) -> Vec<(Time, Curve)> {
        let start = |side: Side| if side == Side::Leave { Some(i) } else { i.checked_sub(1) };
        let mut changed = Vec::new();
        let Some((j, part)) = start(side).and_then(|j| Some((j, self.part(j)?.unheld()))) else { return changed };
        let curve = part.pulled(&self.scale, side, to);
        changed.push((self.keys[j].time, curve));
        let other = if side == Side::Leave { Side::Arrive } else { Side::Leave };
        let beside = start(other).and_then(|j| Some((j, self.part(j)?))).filter(|_| both);
        if let Some((j, beside)) = beside
            && let (Some(now), Some(held)) = (Part { a: Key { curve, ..part.a }, ..part }.held_at(), beside.held_at())
        {
            let (key, n) = (self.keys[i], usize::from(side == Side::Arrive));
            let (dt, up) = (now[n].0 - key.time.seconds(), now[n].1 - key.at);
            let long = held[1 - n].0 - key.time.seconds();
            if dt.abs() > 1e-6 && long.abs() > 1e-6 {
                changed.push((self.keys[j].time, beside.pulled(&self.scale, other, (key.time.seconds() + long, key.at + up / dt * long))));
            }
        }
        changed
    }
}

/// The setting `which`, as it is.
pub fn read(p: &Project, rt: &Runtime, which: &Which) -> Option<Value> {
    let chain = |of: FxTarget| fx_keys::chain(p, of);
    Some(match (&which.what, which.of) {
        (What::Speed, FxTarget::Event(id) | FxTarget::AudioEvent(id)) => {
            edit::span(p, id)?;
            Value::Speed(edit::velocity(p, id).cloned())
        }
        (What::Frame, FxTarget::Event(id)) => {
            let e = edit::video_event(p, id)?;
            Value::Frame(Box::new(e.pan_crop.clone().map(|pc| pc.settled(e.length)).unwrap_or_else(|| {
                let mut pc = PanCrop::default_for(rt.shown(e).size(), (p.settings.width, p.settings.height));
                pc.set_still(true, Time::ZERO);
                pc
            })))
        }
        (What::Opacity, FxTarget::Event(id)) => Value::Number(edit::video_event(p, id)?.opacity.clone()),
        (What::Opacity, FxTarget::VideoTrack(id)) => Value::Number(p.video_tracks.iter().find(|t| t.id == id)?.opacity.clone()),
        (What::Volume, FxTarget::AudioEvent(id)) => {
            let e = edit::audio_event(p, id)?;
            Value::Number(e.volume.clone().map_or_else(|| e.gain_db.into(), Envelope::animated))
        }
        (What::Volume, FxTarget::AudioTrack(id)) => Value::Number(p.audio_tracks.iter().find(|t| t.id == id)?.volume_db.clone()),
        (What::Volume, FxTarget::Bus(id)) => Value::Number(p.bus(id)?.volume_db.clone()),
        (What::Volume, FxTarget::Master) => Value::Number(p.master_volume_db.clone()),
        (What::Pan, FxTarget::AudioTrack(id)) => Value::Number(p.audio_tracks.iter().find(|t| t.id == id)?.pan.clone()),
        (What::Pan, FxTarget::Bus(id)) => Value::Number(p.bus(id)?.pan.clone()),
        (What::Depth, FxTarget::AudioTrack(id) | FxTarget::Bus(id)) => Value::Number(crate::around_ui::of(p, id)?.1.depth.clone()),
        (What::Send(to), FxTarget::AudioTrack(id) | FxTarget::Bus(id)) => Value::Number(crate::buses_ui::sent(p, id, *to)?.level_db.clone()),
        (What::Setting { fx, name }, of) => {
            let fx = chain(of)?.get(*fx)?;
            match fx.params.get(name).cloned().or_else(|| fx_keys::spec(&rt.registry, fx, name).map(|s| s.default_value()))? {
                ParamValue::Float(env) => Value::Number(env),
                _ => return None,
            }
        }
        (What::Mask { fx, nth }, of) => Value::Mask(Box::new(chain(of)?.get(*fx)?.mask.get(*nth)?.clone())),
        (what, of) if what.is_color() => color_keys::read(p, of, what)?,
        _ => return None,
    })
}

/// The setting `which` becomes `value`.
pub fn write(p: &mut Project, which: &Which, value: Value) {
    match (&which.what, which.of, value) {
        (What::Speed, FxTarget::Event(id) | FxTarget::AudioEvent(id), Value::Speed(v)) => {
            if let Some(speed) = edit::velocity_mut(p, id) {
                *speed = v;
            }
        }
        (What::Frame, FxTarget::Event(id), Value::Frame(pc)) => {
            if let Some(e) = edit::video_event_mut(p, id) {
                e.pan_crop = Some(*pc);
            }
        }
        (What::Opacity, FxTarget::Event(id), Value::Number(v)) => {
            if let Some(e) = edit::video_event_mut(p, id) {
                e.opacity = v;
            }
        }
        (What::Opacity, FxTarget::VideoTrack(id), Value::Number(v)) => {
            if let Some(t) = p.video_tracks.iter_mut().find(|t| t.id == id) {
                t.opacity = v;
            }
        }
        (What::Volume, FxTarget::AudioEvent(id), Value::Number(v)) => {
            if let Some(e) = edit::audio_event_mut(p, id) {
                if v.is_animated() { e.volume = Some(v) } else { e.set_gain(v.value_at(Time::ZERO)) }
            }
        }
        (what @ (What::Volume | What::Pan), FxTarget::AudioTrack(id), Value::Number(v)) => {
            if let Some(t) = p.audio_tracks.iter_mut().find(|t| t.id == id) {
                *(if *what == What::Volume { &mut t.volume_db } else { &mut t.pan }) = v;
            }
        }
        (what @ (What::Volume | What::Pan), FxTarget::Bus(id), Value::Number(v)) => {
            if let Some(b) = p.bus_mut(id) {
                *(if *what == What::Volume { &mut b.volume_db } else { &mut b.pan }) = v;
            }
        }
        (What::Volume, FxTarget::Master, Value::Number(v)) => p.master_volume_db = v,
        (What::Depth, FxTarget::AudioTrack(id) | FxTarget::Bus(id), Value::Number(v)) => {
            if let Some((_, around)) = crate::around_ui::of_mut(p, id) {
                around.depth = v;
            }
        }
        (What::Send(to), FxTarget::AudioTrack(id) | FxTarget::Bus(id), Value::Number(v)) => {
            if let Some(s) = crate::buses_ui::sent_mut(p, id, *to) {
                s.level_db = v;
            }
        }
        (what, of, value) if what.is_color() => color_keys::write(p, of, what, value),
        (What::Setting { fx, name }, of, Value::Number(v)) => {
            if let Some(fx) = fx_keys::chain_mut(p, of).and_then(|c| c.get_mut(*fx)) {
                fx.params.insert(name.clone(), ParamValue::Float(v));
            }
        }
        (What::Mask { fx, nth }, of, Value::Mask(w)) => {
            if let Some(mask) = fx_keys::chain_mut(p, of).and_then(|c| c.get_mut(*fx)).and_then(|f| f.mask.get_mut(*nth)) {
                *mask = *w;
            }
        }
        _ => {}
    }
}

/// How the setting `name` of an effect is written.
fn scale_of(rt: &Runtime, p: &Project, of: FxTarget, fx: usize, name: &str) -> Option<Scale> {
    let fx = fx_keys::chain(p, of)?.get(fx)?;
    let spec = fx_keys::spec(&rt.registry, fx, name)?;
    let ParamKind::Float { min, max, default, step } = spec.kind else { return None };
    let plugin = rt.registry.info(&fx.plugin).map(|i| i.id).filter(|id| rveg_plugins::is_plugin(id)).map(|id| (id, spec.id));
    (max > min).then_some(Scale::Setting { min, max, step, usual: default, unit: spec.unit, plugin })
}

/// The settings of the colors and of the effects of these clips or tracks that do not move: which, its name and that of
/// what it belongs to.
pub fn still(p: &Project, rt: &Runtime, all: &[FxTarget]) -> Vec<(Which, String, String)> {
    let every = |of: FxTarget| fx_keys::moving(&rt.registry, p, of, |_, _| true).into_iter().map(move |(what, name, group)| (Which { of, what }, name, group));
    let of_effects = |of: FxTarget| every(of).filter(|(which, ..)| matches!(which.what, What::Setting { .. }) && !matches!(read(p, rt, which), Some(Value::Number(env)) if env.is_animated()));
    let of_colors = |of: FxTarget| color_keys::still(p, of).into_iter().map(move |s| (Which { of, what: s.what }, s.name, s.group));
    all.iter().flat_map(|of| of_effects(*of).chain(of_colors(*of)).collect::<Vec<_>>()).collect()
}

/// Every line of these clips or tracks: what each always has, then what moves in its colors and its effects, and `also`
/// even if it does not. The panel is about the first one.
pub fn lines(p: &Project, rt: &Runtime, all: &[FxTarget], also: Option<&Which>) -> Vec<Line> {
    let mut found = Vec::new();
    let start = all.first().and_then(|of| fx_keys::span(p, *of)).map_or(Time::ZERO, |s| s.0);
    for &of in all {
        let Some((at, _)) = fx_keys::span(p, of) else { continue };
        let own: Vec<(What, Scale, &'static str)> = match of {
            FxTarget::Event(_) => vec![(What::Speed, Scale::Speed, tr!("Speed")), (What::Frame, Scale::Way, tr!("Pan/Crop")), (What::Opacity, Scale::Opacity, tr!("Opacity"))],
            FxTarget::AudioEvent(id) => {
                // A sound that goes as fast as its picture has no speed of its own.
                let speed = (edit::speed_owner(p, id) == id).then(|| (What::Speed, Scale::Speed, tr!("Speed")));
                speed.into_iter().chain([(What::Volume, Scale::Volume(LOUDEST_DB), tr!("Volume"))]).collect()
            }
            FxTarget::VideoTrack(_) => vec![(What::Opacity, Scale::Opacity, tr!("Opacity"))],
            FxTarget::AudioTrack(_) | FxTarget::Bus(_) => {
                let depth = p.settings.is_around().then(|| (What::Depth, Scale::Depth, tr!("Front / back")));
                [(What::Volume, Scale::Volume(TOP_DB), tr!("Volume")), (What::Pan, Scale::Pan, tr!("Pan"))].into_iter().chain(depth).collect()
            }
            FxTarget::Master => vec![(What::Volume, Scale::Volume(TOP_DB), tr!("Volume"))],
            FxTarget::VideoOutput => Vec::new(),
        };
        let asked = |i: usize, setting: &str| also.is_some_and(|w| w.of == of && matches!(&w.what, What::Setting { fx, name } if *fx == i && name == setting));
        let settings = fx_keys::moving(&rt.registry, p, of, asked).into_iter().filter_map(|(what, name, group)| {
            let scale = if let What::Setting { fx, name } = &what { scale_of(rt, p, of, *fx, name)? } else { Scale::Way };
            Some((what, scale, name, group))
        });
        // What it sends to buses, when that moves.
        let sends = match of {
            FxTarget::AudioTrack(id) | FxTarget::Bus(id) => p.sends(id).unwrap_or_default(),
            _ => &[],
        };
        let sends = sends.iter().filter(|s| s.show || s.level_db.is_animated() || also.is_some_and(|w| w.of == of && w.what == What::Send(s.to)));
        let sends = sends.map(|s| (What::Send(s.to), Scale::Volume(TOP_DB), tr!("Part to “{name}”", name = p.bus(s.to).map_or("", |b| b.name.as_str())), String::new()));
        let colors = color_keys::moving(p, of, also).into_iter().map(|s| (s.what, s.scale, s.name, s.group));
        for (what, scale, name, group) in own.into_iter().map(|(what, scale, name)| (what, scale, name.to_owned(), String::new())).chain(sends).chain(colors).chain(settings) {
            let which = Which { of, what };
            let Some(value) = read(p, rt, &which) else { continue };
            let keys = value.keys(&scale);
            found.push(Line { which, name, group, scale, value, keys, after: at - start });
        }
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(x: f64) -> Time {
        Time::from_seconds(x)
    }

    fn line(scale: Scale, value: Value) -> Line {
        let keys = value.keys(&scale);
        Line { which: Which { of: FxTarget::VideoOutput, what: What::Opacity }, name: String::new(), group: String::new(), scale, value, keys, after: Time::ZERO }
    }

    fn number(keys: &[(f64, f32, Curve)]) -> Value {
        Value::Number(Envelope::from_keys(keys.iter().map(|k| Keyframe::at(k.0, k.1, k.2))).animated())
    }

    const PERCENT: Scale = Scale::Setting { min: 0.0, max: 100.0, step: 0.0, usual: 50.0, unit: "%", plugin: None };

    fn changed(l: &Line, curves: &[(Time, Curve)]) -> Line {
        let mut value = l.value.clone();
        value.set_curves(curves);
        line(l.scale.clone(), value)
    }

    /// Every kind of line, with a part up, a flat one, and a part down.
    fn some() -> Vec<Line> {
        let numbers = |a: f32, b: f32| number(&[(0.0, a, Curve::Smooth), (1.0, b, Curve::Linear), (2.0, b, Curve::Fast), (4.0, a, Curve::Linear)]);
        let speed = Envelope::from_keys([(0.0, 0.5, Curve::Smooth), (1.0, 4.0, Curve::Linear), (2.0, 4.0, Curve::Slow), (4.0, -0.5, Curve::Linear)].map(|k| Keyframe::at(k.0, k.1, k.2))).even();
        let at = |x: f64| CropRect::full(1920, 1080).centered_at(x, 540.0);
        let frame = Envelope::from_keys([(0.0, at(900.0), Curve::Smooth), (1.0, at(1000.0), Curve::Linear), (2.0, at(1000.0), Curve::Linear), (4.0, at(600.0), Curve::Linear)].map(|k| Keyframe::at(k.0, k.1, k.2)));
        vec![
            line(PERCENT, numbers(20.0, 80.0)),
            line(Scale::Opacity, numbers(0.2, 1.0)),
            line(Scale::Volume(24.0), numbers(-40.0, 3.0)),
            line(Scale::Pan, numbers(-0.5, 0.7)),
            line(Scale::Depth, numbers(0.2, 0.9)),
            line(Scale::Speed, Value::Speed(Some(speed))),
            line(Scale::Way, Value::Frame(Box::new(PanCrop::new(frame)))),
        ]
    }

    #[test]
    fn a_handle_goes_where_it_is_pulled_and_the_line_follows() {
        for l in some() {
            let part = l.part(0).unwrap();
            let [(t, _), arrive] = part.held_at().unwrap();
            // Half way up, a little later.
            let to = (t + 0.1, (part.a.at + part.b.at) / 2.0);
            let after = changed(&l, &l.pulled(0, Side::Leave, to, true));
            let held = after.part(0).unwrap().held_at().unwrap();
            assert!((held[0].0 - to.0).abs() < 1e-5 && (held[0].1 - to.1).abs() < 1e-3, "{:?}: {held:?} for {to:?}", l.scale);
            assert!((held[1].0 - arrive.0).abs() < 1e-5 && (held[1].1 - arrive.1).abs() < 1e-3, "{:?}: the other one stays", l.scale);
            assert!((after.at(s(0.3)) - l.at(s(0.3))) * (part.b.at - part.a.at) > 0.0, "{:?}: it starts faster", l.scale);
            // What is drawn is what it is.
            for (t, height) in after.trace(0.0, 4.0, 0.01) {
                let upright = 0.004 * (after.scale.bounds().1 - after.scale.bounds().0);
                assert!((after.at(s(t)) - height).abs() < upright, "{:?} at {t}: {height} for {}", l.scale, after.at(s(t)));
            }
        }
    }

    #[test]
    fn no_handle_leads_out_of_what_a_setting_can_be() {
        for l in some() {
            let far = 1e6;
            let after = changed(&l, &l.pulled(0, Side::Leave, (0.5, far), false));
            let after = changed(&after, &after.pulled(3, Side::Arrive, (-50.0, -far), false));
            let (low, high) = l.scale.bounds();
            let trace = after.trace(0.0, 4.0, 0.005);
            if l.scale == Scale::Way {
                assert!(trace.iter().all(|p| (-1.0..=2.0).contains(&p.1)) && trace.iter().any(|p| p.1 > l.keys[1].at + 0.01), "it goes too far, and comes back");
            } else {
                assert!(trace.iter().all(|p| (low - 1e-6..=high + 1e-6).contains(&p.1)), "{:?}", l.scale);
            }
            if l.scale == Scale::Speed {
                assert!(trace.iter().all(|p| p.1 <= l.keys[1].at + 1e-6), "a speed never goes past its points");
            }
        }
    }

    #[test]
    fn the_two_handles_of_a_keyframe_stay_in_line() {
        // Up, then further up: a straight line through the keyframe in the middle.
        let l = line(PERCENT, number(&[(0.0, 10.0, Curve::Linear), (1.0, 40.0, Curve::Linear), (3.0, 70.0, Curve::Linear)]));
        let smooth = changed(&l, &l.smoothed(&[s(1.0)]));
        let slopes = |l: &Line| {
            let (key, a, b) = (l.keys[1], l.part(0).unwrap().held_at().unwrap()[1], l.part(1).unwrap().held_at().unwrap()[0]);
            ((key.at - a.1) / (key.time.seconds() - a.0), (b.1 - key.at) / (b.0 - key.time.seconds()))
        };
        let (before, after) = slopes(&smooth);
        assert!((before - after).abs() < 1e-3 && (15.0..30.0).contains(&before), "{before} and {after}");
        // One pulled, the other turns with it and stays as long; alone, only this one.
        let [_, was] = smooth.part(0).unwrap().held_at().unwrap();
        let turned = changed(&smooth, &smooth.pulled(1, Side::Leave, (1.5, 41.0), true));
        let (before, after) = slopes(&turned);
        assert!((before - 2.0).abs() < 1e-3 && (after - 2.0).abs() < 1e-3);
        assert!((turned.part(0).unwrap().held_at().unwrap()[1].0 - was.0).abs() < 1e-6);
        let alone = changed(&smooth, &smooth.pulled(1, Side::Leave, (1.5, 41.0), false));
        assert_eq!(alone.part(0).unwrap().held_at().unwrap()[1], was);
        // Where it turns back, flat; what is held stays so.
        let turns = line(PERCENT, number(&[(0.0, 10.0, Curve::Hold), (1.0, 40.0, Curve::Linear), (3.0, 20.0, Curve::Linear)]));
        let turns = changed(&turns, &turns.smoothed(&[s(1.0)]));
        assert_eq!(turns.keys[0].curve, Curve::Hold);
        assert!((turns.part(1).unwrap().held_at().unwrap()[0].1 - 40.0).abs() < 1e-6);
    }

    #[test]
    fn a_keyframe_put_on_a_line_does_not_change_it() {
        for l in some() {
            let l = changed(&l, &l.pulled(0, Side::Leave, (0.1, l.keys[1].at), false));
            for at in [0.4, 1.5, 2.7] {
                let mut value = l.value.clone();
                value.cut(s(at));
                let cut = line(l.scale.clone(), value);
                assert_eq!(cut.keys.len(), 5, "{:?}", l.scale);
                // The way gone is shared anew among the parts: what counts is where the frame is.
                let place = |l: &Line, t: f64| if let Value::Frame(pc) = &l.value { pc.keyed_at(s(t)).center_x / 1000.0 } else { l.at(s(t)) };
                let near = 1e-4 * (l.scale.bounds().1 - l.scale.bounds().0);
                assert!((0..=80).map(|k| k as f64 * 0.05).all(|t| (place(&cut, t) - place(&l, t)).abs() < near), "{:?} at {at}", l.scale);
            }
        }
    }

    #[test]
    fn keyframes_move_between_the_others() {
        let l = line(PERCENT, number(&[(0.0, 10.0, Curve::Linear), (1.0, 40.0, Curve::Linear), (3.0, 70.0, Curve::Linear)]));
        let gap = s(0.1);
        let near = |(a, b): (Time, Time), (c, d): (f64, f64)| (a.seconds() - c).abs() < 1e-6 && (b.seconds() - d).abs() < 1e-6;
        assert!(near(l.room(&[s(1.0)], gap, s(4.0)), (-0.9, 1.9)));
        assert!(near(l.room(&[s(1.0), s(3.0)], gap, s(4.0)), (-0.9, 1.0)));
        assert!(near(l.room(&[s(0.0)], gap, s(4.0)), (0.0, 0.9)));
        // A speed starts with its clip.
        let speed = line(Scale::Speed, Value::Speed(Some(Envelope::ramp(s(0.0), 1.0, s(2.0), 2.0, Curve::Smooth))));
        assert!(near(speed.room(&[s(0.0)], gap, s(4.0)), (0.0, 0.0)));
        let mut value = l.value.clone();
        value.moved(&l.scale, &[s(1.0), s(3.0)], s(0.5), |h| h + 45.0);
        let after = line(l.scale.clone(), value);
        assert_eq!(after.keys.iter().map(|k| (k.time.seconds(), k.at)).collect::<Vec<_>>(), [(0.0, 10.0), (1.5, 85.0), (3.5, 100.0)]);
    }

    #[test]
    fn a_shape_is_found_again() {
        const BACK: [f64; 4] = [0.34, 1.56, 0.64, 1.0];
        for l in some() {
            for i in [0, 2] {
                let part = l.part(i).unwrap();
                let curve = part.shaped(&l.scale, [0.8, 0.0, 0.2, 1.0]);
                let after = changed(&l, &[(part.a.time, curve)]);
                let now = after.part(i).unwrap();
                assert!(now.is_like(curve) && !now.is_like(Curve::Smooth) && !part.is_like(curve) && part.is_like(part.a.curve), "{:?}", l.scale);
                let middle = after.at(part.a.time + (part.b.time - part.a.time).scale(0.5));
                assert!((middle - (part.a.at + part.b.at) / 2.0).abs() < 1e-3 * (l.scale.bounds().1 - l.scale.bounds().0), "{:?}", l.scale);
            }
            // Too far where it can.
            let part = l.part(0).unwrap();
            let after = changed(&l, &[(part.a.time, part.shaped(&l.scale, BACK))]);
            let way = (part.b.at - part.a.at).signum();
            let past = after.trace(0.0, 1.0, 0.01).iter().map(|p| (p.1 - part.b.at) * way).fold(f64::MIN, f64::max);
            let most = l.scale == Scale::Speed || l.scale == Scale::Opacity;
            assert_eq!(past > 1e-3, !most, "{:?}: {past}", l.scale);
        }
    }

    #[test]
    fn a_shape_goes_from_a_part_to_any_other() {
        use crate::shapes::Shape;
        for from in some() {
            for (i, part) in (0..from.keys.len()).filter_map(|i| Some((i, from.part(i)?))) {
                let Some(shape) = Shape::of(&part) else {
                    assert!(part.is_level(), "{} {i}", from.name);
                    continue;
                };
                for to in some() {
                    for (j, other) in (0..to.keys.len()).filter_map(|j| Some((j, to.part(j)?))).filter(|(_, p)| !p.is_level() && shape.fits(&to.scale)) {
                        let l = changed(&to, &[(other.a.time, shape.on(&other, &to.scale))]);
                        let new = l.part(j).unwrap();
                        assert!(shape.is_on(&new, &l.scale));
                        let (Some(a), Some(b)) = (part.way(), new.way()) else { continue };
                        // A setting has its bounds, where a handle stops.
                        let bounds = l.scale.bounds();
                        let free = [a[1], a[3]].iter().all(|y| (bounds.0..=bounds.1).contains(&(other.a.at + y * (other.b.at - other.a.at))));
                        assert!(!free || a.iter().zip(&b).all(|(a, b)| (a - b).abs() < 1e-3), "{} {i} to {} {j}: {a:?} then {b:?}", from.name, to.name);
                    }
                }
            }
        }
    }

    #[test]
    fn the_hill_says_how_fast_the_line_goes() {
        let scale = || Scale::Setting { min: 0.0, max: 100.0, step: 0.0, usual: 0.0, unit: "px", plugin: None };
        let l = line(scale(), number(&[(1.0, 10.0, Curve::Linear), (3.0, 0.0, Curve::Hold), (4.0, 50.0, Curve::Smooth), (6.0, 90.0, Curve::Linear)]));
        let at = |t: f64| l.pace(t, t + 0.01, 0.01).first().map(|p| p.1);
        let near = |t: f64, v: f64| assert!((at(t).unwrap() - v).abs() < 0.2, "{:?} at {t}, not {v}", at(t));
        // Going down is as fast as going up; what is held does not move, whatever comes after.
        [(1.0, 5.0), (2.0, 5.0), (3.0, 0.0), (3.9, 0.0), (4.0, 0.0), (5.0, 30.0)].into_iter().for_each(|(t, v)| near(t, v));
        assert!(at(0.5).is_none() && at(6.5).is_none());
        // What is under the hill is the way gone.
        let all = l.pace(0.0, 10.0, 0.01);
        let way: f64 = all.windows(2).map(|w| (w[0].1 + w[1].1) / 2.0 * (w[1].0 - w[0].0)).sum();
        assert!((way - 50.0).abs() < 0.2, "{way}");
        // One keyframe at each picture for ten minutes: only what is drawn is looked at, and it says the same.
        let long = Envelope::from_keys((0..36_000).map(|i| Keyframe::at(f64::from(i) / 60.0, (i % 6000) as f32 / 60.0, Curve::Linear)));
        let long = line(scale(), Value::Number(long));
        let all = long.pace(0.0, 600.0, 1.2);
        assert!(all.len() < 2500 && all.iter().filter(|p| (p.1 - 1.0).abs() < 1e-2).count() > all.len() - 40, "{} points", all.len());
        assert!((long.pace(50.0, 50.1, 0.01)[0].1 - 1.0).abs() < 1e-2);
        // In percents, as they are written.
        let l = line(Scale::Opacity, number(&[(0.0, 0.0, Curve::Linear), (2.0, 1.0, Curve::Linear)]));
        assert!((l.pace(1.0, 1.1, 0.1)[0].1 - 50.0).abs() < 1e-3);
    }

    #[test]
    fn a_wheel_is_a_way_as_a_frame_is() {
        let turn = |x: f32, y: f32| Wheel { x, y, master: 0.0 };
        let keys = [(0.0, turn(0.0, 0.0)), (1.0, turn(0.3, 0.0)), (2.0, turn(0.3, 0.0)), (3.0, turn(0.3, 0.6))];
        let l = line(Scale::Way, Value::Wheel(Envelope::from_keys(keys.map(|(t, v)| Keyframe::new(s(t), v, Curve::Linear)))));
        assert_eq!(l.keys.iter().map(|k| (k.at * 100.0).round()).collect::<Vec<_>>(), [0.0, 33.0, 33.0, 100.0]);
        assert!((l.pace(0.5, 0.6, 0.1)[0].1 - 0.3).abs() < 1e-3 && (l.pace(2.5, 2.6, 0.1)[0].1 - 0.6).abs() < 1e-3);
        // Its keyframes are copied, moved and taken away like the others.
        let mut value = l.value.clone();
        assert_eq!(value.times().len(), 4);
        let copied = value.only(&[s(1.0), s(3.0)]);
        assert_eq!(value.paste(&copied, Some(s(5.0))), [s(5.0), s(7.0)]);
        assert_eq!(value.times().len(), 6);
        value.remove(&value.times(), s(1.5));
        assert_eq!(value, Value::Wheel(Envelope::constant(turn(0.3, 0.0))));
        value.cut(s(2.0));
        assert_eq!(value.times(), [s(2.0)]);
    }

    #[test]
    fn heights_are_written_and_marked_as_people_read_them() {
        assert_eq!((Scale::Speed.text(0.5), Scale::Volume(24.0).text(-6.0), Scale::Pan.text(0.25)), ("100%".to_owned(), "−6.0 dB".to_owned(), "25% left".to_owned()));
        let marks = |scale: Scale, low: f64, high: f64, most: usize| scale.marks(low, high, most).iter().map(|h| scale.mark(*h)).collect::<Vec<_>>();
        assert_eq!(marks(Scale::Opacity, -0.05, 1.05, 5), ["0%", "50%", "100%"]);
        assert_eq!(marks(Scale::Volume(24.0), -96.0, 0.0, 5), ["−∞ dB", "−48 dB", "−24 dB", "0 dB"]);
        let speeds = marks(Scale::Speed, 0.0, 1.0, 9);
        assert!(speeds.contains(&"0%".to_owned()) && speeds.contains(&"100%".to_owned()) && speeds.len() <= 9, "{speeds:?}");
        assert_eq!(Scale::Speed.round(speed_height(1.2345)), speed_height(1.23));
        assert_eq!(PERCENT.round(130.0), 100.0);
        // Typed and shown.
        for (scale, n) in [(Scale::Speed, 250.0), (Scale::Pan, -30.0), (Scale::Depth, 60.0), (Scale::Opacity, 40.0), (Scale::Volume(24.0), -7.5)] {
            assert!((scale.shown(scale.height_of(n)) - n).abs() < 1e-9, "{scale:?}");
        }
    }
}
