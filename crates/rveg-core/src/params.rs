//! Declarative plug-in parameters (effects, transitions, generators).
//!
//! A plug-in **declares** its parameters ([`ParamSpec`]: identifier, label, bounds, default).
//! The project only stores the **values** ([`ParamValues`]), by identifier. Consequences:
//! - the UI automatically generates the settings window of any effect;
//! - a project file stays readable and does not depend on the internal structure of the code;
//! - a missing value takes the default, an out-of-range or corrupted value is clamped into the
//!   bounds: a damaged file cannot block rendering (blur radius of 10⁹, NaN…).

use std::borrow::Cow;
use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::window::Window;
use crate::{Attach, Chunk, Curve, Envelope, Keyframe, Time};

/// Kind and bounds of a parameter.
#[derive(Clone, Debug, PartialEq)]
pub enum ParamKind {
    /// Animatable real number; `step`: the slider moves by it (1: whole numbers), 0: freely.
    Float { min: f32, max: f32, default: f32, step: f32 },
    Toggle { default: bool },
    /// Straight (non-premultiplied) RGBA color (0..1).
    Color { default: [f32; 4] },
    Choice { options: &'static [&'static str], default: u32 },
    Text { default: &'static str },
    /// The name of a font family, stored as a text (the fonts of the computer are offered).
    Font { default: &'static str },
    /// A picture of the user, stored as a text: its name in [`crate::pictures`]; empty, none.
    Picture,
}

/// Declaration of a parameter.
#[derive(Clone, Debug, PartialEq)]
pub struct ParamSpec {
    pub id: &'static str,
    pub label: &'static str,
    /// Displayed unit ("px", "dB", "%"…).
    pub unit: &'static str,
    pub kind: ParamKind,
}

impl ParamSpec {
    pub const fn float(id: &'static str, label: &'static str, unit: &'static str, min: f32, max: f32, default: f32) -> Self {
        ParamSpec { id, label, unit, kind: ParamKind::Float { min, max, default, step: 0.0 } }
    }

    /// A whole number (slats, samples…), stored as an animatable real number like the others.
    pub const fn count(id: &'static str, label: &'static str, min: f32, max: f32, default: f32) -> Self {
        ParamSpec { id, label, unit: "", kind: ParamKind::Float { min, max, default, step: 1.0 } }
    }

    pub const fn toggle(id: &'static str, label: &'static str, default: bool) -> Self {
        ParamSpec { id, label, unit: "", kind: ParamKind::Toggle { default } }
    }

    pub const fn color(id: &'static str, label: &'static str, default: [f32; 4]) -> Self {
        ParamSpec { id, label, unit: "", kind: ParamKind::Color { default } }
    }

    pub const fn choice(id: &'static str, label: &'static str, options: &'static [&'static str], default: u32) -> Self {
        ParamSpec { id, label, unit: "", kind: ParamKind::Choice { options, default } }
    }

    pub const fn text(id: &'static str, label: &'static str, default: &'static str) -> Self {
        ParamSpec { id, label, unit: "", kind: ParamKind::Text { default } }
    }

    pub const fn font(id: &'static str, label: &'static str, default: &'static str) -> Self {
        ParamSpec { id, label, unit: "", kind: ParamKind::Font { default } }
    }

    pub const fn picture(id: &'static str, label: &'static str) -> Self {
        ParamSpec { id, label, unit: "", kind: ParamKind::Picture }
    }

    /// Default value, in the form stored in a project.
    pub fn default_value(&self) -> ParamValue {
        match &self.kind {
            ParamKind::Float { default, .. } => ParamValue::Float(Envelope::constant(*default)),
            ParamKind::Toggle { default } => ParamValue::Toggle(*default),
            ParamKind::Color { default } => ParamValue::Color(*default),
            ParamKind::Choice { default, .. } => ParamValue::Choice(*default),
            ParamKind::Text { default } | ParamKind::Font { default } => ParamValue::Text((*default).to_owned()),
            ParamKind::Picture => ParamValue::Text(String::new()),
        }
    }

    /// How many values it has, if there is nothing between two of them: on or off, one of a list. Animated, it is an
    /// envelope like a number: of the places of these values, each held until the next keyframe ([`held`]).
    pub fn steps(&self) -> Option<u32> {
        match &self.kind {
            ParamKind::Toggle { .. } => Some(2),
            ParamKind::Choice { options, .. } => Some(options.len() as u32),
            _ => None,
        }
    }

    /// The place at instant `t` of what `v` says, among its [`steps`](ParamSpec::steps).
    pub fn step(&self, v: Option<&ParamValue>, t: Time) -> u32 {
        let most = self.steps().unwrap_or(1).max(1) - 1;
        match (v, &self.kind) {
            (Some(ParamValue::Float(env)), _) => env.held_at(t).round().clamp(0.0, most as f32) as u32,
            (Some(ParamValue::Toggle(on)), ParamKind::Toggle { .. }) => (*on).into(),
            (Some(ParamValue::Choice(k)), ParamKind::Choice { .. }) if *k <= most => *k,
            (_, ParamKind::Toggle { default }) => (*default).into(),
            (_, ParamKind::Choice { default, .. }) => *default,
            _ => 0,
        }
    }

    /// The value at this place, that does not move.
    pub fn of_step(&self, k: u32) -> ParamValue {
        if matches!(self.kind, ParamKind::Toggle { .. }) { ParamValue::Toggle(k > 0) } else { ParamValue::Choice(k) }
    }

    /// What `v` says as an envelope of places, to change it like a number; [`ParamSpec::of_steps`] brings it back.
    pub fn stepped(&self, v: Option<&ParamValue>) -> Envelope<f32> {
        match v {
            Some(ParamValue::Float(env)) if env.is_animated() => env.clone(),
            v => Envelope::from_keys([Keyframe::new(Time::ZERO, self.step(v, Time::ZERO) as f32, Curve::Hold)]),
        }
    }

    /// The value of an envelope of places: held from one keyframe to the next, or a plain one if there are none.
    pub fn of_steps(&self, mut env: Envelope<f32>) -> ParamValue {
        if !env.is_animated() {
            return self.of_step(self.step(Some(&ParamValue::Float(env)), Time::ZERO));
        }
        let most = (self.steps().unwrap_or(1).max(1) - 1) as f32;
        env.each_value(|v| *v = v.round().clamp(0.0, most));
        (0..env.keys().len()).for_each(|i| env.set_curve(i, Curve::Hold));
        ParamValue::Float(env)
    }
}

/// `values` as they are at instant `t` for an effect that asks what is on and what is chosen without saying when: those
/// that are animated ([`ParamSpec::steps`]) have the value they hold then. The numbers are left as they are.
pub fn held<'v>(specs: &[ParamSpec], values: &'v ParamValues, t: Time) -> Cow<'v, ParamValues> {
    let mut out = Cow::Borrowed(values);
    for s in specs.iter().filter(|s| s.steps().is_some()) {
        if let Some(v @ ParamValue::Float(_)) = values.get(s.id) {
            out.to_mut().insert(s.id.to_owned(), s.of_step(s.step(Some(v), t)));
        }
    }
    out
}

/// Whether one of these settings that have nothing between two values is animated.
pub fn any_steps(specs: &[ParamSpec], values: &ParamValues) -> bool {
    specs.iter().any(|s| s.steps().is_some() && matches!(values.get(s.id), Some(ParamValue::Float(_))))
}

/// Value stored in a project.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ParamValue {
    Float(Envelope<f32>),
    Toggle(bool),
    Color([f32; 4]),
    Choice(u32),
    Text(String),
    /// Where what it is attached to brings a number for an instant: a point may leave the picture,
    /// past the bounds of its setting. Made at render time, never in a project.
    #[serde(skip)]
    Placed(f32),
}

/// How far a number may be brought past its bounds ([`ParamValue::Placed`]), in times their width.
const PAST: f32 = 10.0;

impl From<f32> for ParamValue {
    fn from(v: f32) -> Self {
        ParamValue::Float(Envelope::constant(v))
    }
}

impl From<Envelope<f32>> for ParamValue {
    fn from(env: Envelope<f32>) -> Self {
        ParamValue::Float(env)
    }
}

impl From<bool> for ParamValue {
    fn from(v: bool) -> Self {
        ParamValue::Toggle(v)
    }
}

impl From<[f32; 4]> for ParamValue {
    fn from(v: [f32; 4]) -> Self {
        ParamValue::Color(v)
    }
}

impl From<&str> for ParamValue {
    fn from(v: &str) -> Self {
        ParamValue::Text(v.to_owned())
    }
}

/// Values of a plug-in instance, by parameter identifier (stable order in the file).
pub type ParamValues = BTreeMap<String, ParamValue>;

/// Builds values from `(id, value)` pairs.
pub fn values<const N: usize>(pairs: [(&str, ParamValue); N]) -> ParamValues {
    pairs.into_iter().map(|(k, v)| (k.to_owned(), v)).collect()
}

/// All the default values of a parameter list.
pub fn defaults(specs: &[ParamSpec]) -> ParamValues {
    specs.iter().map(|s| (s.id.to_owned(), s.default_value())).collect()
}

/// Safe reading of an instance's values: default if missing or of the wrong type, bounds
/// applied, NaN replaced by the default.
#[derive(Copy, Clone, Debug)]
pub struct Params<'a> {
    specs: &'a [ParamSpec],
    values: &'a ParamValues,
    state: Option<&'a Chunk>,
}

impl<'a> Params<'a> {
    pub fn new(specs: &'a [ParamSpec], values: &'a ParamValues) -> Self {
        Params { specs, values, state: None }
    }

    /// With what the plug-in keeps besides them ([`PluginRef::state`]).
    pub fn with(self, state: Option<&'a Chunk>) -> Self {
        Params { state, ..self }
    }

    pub fn state(&self) -> Option<&'a Chunk> {
        self.state
    }

    pub fn values(&self) -> &'a ParamValues {
        self.values
    }

    /// Whether the plug-in declares the parameter `id`.
    pub fn declares(&self, id: &str) -> bool {
        self.specs.iter().any(|s| s.id == id)
    }

    fn spec(&self, id: &str) -> &ParamSpec {
        self.specs
            .iter()
            .find(|s| s.id == id)
            .unwrap_or_else(|| panic!("parameter “{id}” not declared by the plug-in"))
    }

    /// Real number at instant `t` (time local to the plug-in's owner).
    pub fn float(&self, id: &str, t: Time) -> f32 {
        let ParamKind::Float { min, max, default, .. } = self.spec(id).kind else {
            panic!("“{id}” is not a number");
        };
        let v = match self.values.get(id) {
            Some(ParamValue::Float(env)) => env.value_at(t),
            Some(ParamValue::Placed(v)) if v.is_finite() => return v.clamp(min - PAST * (max - min), max + PAST * (max - min)),
            _ => default,
        };
        if v.is_finite() { v.clamp(min, max) } else { default }
    }

    /// Whether the plug-in declares the number `id`.
    pub fn is_number(&self, id: &str) -> bool {
        self.specs.iter().any(|s| s.id == id && matches!(s.kind, ParamKind::Float { .. }))
    }

    /// Whether the number `id` has keyframes.
    pub fn is_animated(&self, id: &str) -> bool {
        matches!(self.values.get(id), Some(ParamValue::Float(env)) if env.is_animated())
    }

    pub fn toggle(&self, id: &str) -> bool {
        match (self.values.get(id), &self.spec(id).kind) {
            (Some(ParamValue::Toggle(v)), _) => *v,
            // Animated: what it begins by. What renders does not get there ([`held`]).
            (v, ParamKind::Toggle { .. }) => self.spec(id).step(v, Time::ZERO) > 0,
            _ => panic!("“{id}” is not a checkbox"),
        }
    }

    pub fn color(&self, id: &str) -> [f32; 4] {
        match (self.values.get(id), &self.spec(id).kind) {
            (Some(ParamValue::Color(c)), _) if c.iter().all(|v| v.is_finite()) => c.map(|v| v.clamp(0.0, 1.0)),
            (_, ParamKind::Color { default }) => *default,
            _ => panic!("“{id}” is not a color"),
        }
    }

    pub fn choice(&self, id: &str) -> u32 {
        match &self.spec(id).kind {
            ParamKind::Choice { .. } => self.spec(id).step(self.values.get(id), Time::ZERO),
            _ => panic!("“{id}” is not a choice list"),
        }
    }

    pub fn text(&self, id: &str) -> &'a str {
        match (self.values.get(id), &self.spec(id).kind) {
            (Some(ParamValue::Text(s)), _) => s,
            (_, ParamKind::Text { default } | ParamKind::Font { default }) => default,
            (_, ParamKind::Picture) => "",
            _ => panic!("“{id}” is not a text"),
        }
    }
}

/// Identity card of a plug-in.
#[derive(Debug)]
pub struct PluginInfo {
    /// Stable identifier written in files (`"rveg.gaussian_blur"`).
    pub id: &'static str,
    /// Display name.
    pub name: &'static str,
    /// Category in the browser ("Blur", "Color"…).
    pub category: &'static str,
    pub params: &'static [ParamSpec],
}

/// Reference to a plug-in in a project: identifier + values.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PluginRef {
    pub plugin: String,
    /// A plug-in of others: what it is called, for a computer that does not have it.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub name: String,
    #[serde(default = "enabled_by_default", skip_serializing_if = "is_true")]
    pub enabled: bool,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub params: ParamValues,
    /// A plug-in of others: what it keeps besides its settings, from the last time something was done in its
    /// window. The settings above are right when the two do not agree.
    #[serde(default, skip_serializing_if = "Option::is_none", deserialize_with = "crate::chunk::if_whole")]
    pub state: Option<Chunk>,
    /// Video effects: the area where the effect shows (its windows add up); empty, the whole
    /// frame.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub mask: Vec<Window>,
    /// Video effects: their points attached to a tracked detail of a clip, by the name of the point
    /// (`center` for the settings `center_x` and `center_y`).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub attach: BTreeMap<String, Attach>,
}

fn enabled_by_default() -> bool {
    true
}

fn is_true(v: &bool) -> bool {
    *v
}

impl PluginRef {
    pub fn new(plugin: &str, params: ParamValues) -> Self {
        PluginRef { plugin: plugin.to_owned(), name: String::new(), enabled: true, params, state: None, mask: Vec::new(), attach: BTreeMap::new() }
    }

    /// Instance with all parameters at their default value.
    pub fn with_defaults(info: &PluginInfo) -> Self {
        PluginRef::new(info.id, defaults(info.params))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Curve;

    const SPECS: &[ParamSpec] = &[
        ParamSpec::float("radius", "Radius", "px", 0.0, 100.0, 6.0),
        ParamSpec::toggle("invert", "Invert", false),
        ParamSpec::color("tint", "Tint", [1.0, 1.0, 1.0, 1.0]),
        ParamSpec::choice("mode", "Mode", &["A", "B", "C"], 1),
        ParamSpec::text("label", "Text", "HELLO"),
    ];

    #[test]
    fn missing_values_fall_back_to_defaults() {
        let empty = ParamValues::new();
        let p = Params::new(SPECS, &empty);
        assert_eq!(p.float("radius", Time::ZERO), 6.0);
        assert!(!p.toggle("invert"));
        assert_eq!(p.choice("mode"), 1);
        assert_eq!(p.text("label"), "HELLO");
    }

    #[test]
    fn corrupt_values_are_clamped_or_replaced() {
        let v = values([
            ("radius", 1e9.into()),
            ("tint", [2.0, -1.0, 0.5, f32::NAN].into()),
            ("mode", ParamValue::Choice(99)),
            ("invert", ParamValue::Choice(1)), // wrong type → default
        ]);
        let p = Params::new(SPECS, &v);
        assert_eq!(p.float("radius", Time::ZERO), 100.0);
        assert_eq!(p.color("tint"), [1.0, 1.0, 1.0, 1.0]);
        assert_eq!(p.choice("mode"), 1);
        assert!(!p.toggle("invert"));
        let nan = values([("radius", f32::NAN.into())]);
        assert_eq!(Params::new(SPECS, &nan).float("radius", Time::ZERO), 6.0);
        // As it is written when it is animated: off is 0, on is 1, there is nothing more.
        assert!(Params::new(SPECS, &values([("invert", 3.0.into())])).toggle("invert"));
    }

    #[test]
    fn what_is_on_or_chosen_is_held_from_one_keyframe_to_the_next() {
        let s = Time::from_seconds;
        let of = |id: &str| SPECS.iter().find(|p| p.id == id).unwrap();
        let (mode, invert) = (of("mode"), of("invert"));
        assert_eq!((mode.steps(), invert.steps(), of("radius").steps()), (Some(3), Some(2), None));
        // As an envelope and back: nothing moved, nothing changes.
        for (spec, v) in [(mode, ParamValue::Choice(2)), (invert, ParamValue::Toggle(true))] {
            assert_eq!(spec.of_steps(spec.stepped(Some(&v))), v);
        }
        // Whatever the curves and the numbers were.
        let env = Envelope::from_keys([Keyframe::at(1.0, 0.2, Curve::Smooth), Keyframe::at(2.0, 7.0, Curve::Linear), Keyframe::at(3.0, 1.4, Curve::Fast)]);
        let v = values([("mode", mode.of_steps(env)), ("invert", ParamValue::Float(Envelope::from_keys([Keyframe::at(0.0, 0.0, Curve::Hold), Keyframe::at(2.5, 1.0, Curve::Hold)]))), ("radius", 4.0.into())]);
        assert!(any_steps(SPECS, &v));
        let at = |t: f64| {
            let now = held(SPECS, &v, s(t));
            assert!(matches!(now, Cow::Owned(_)) && !any_steps(SPECS, &now) && now.get("radius") == v.get("radius"));
            let p = Params::new(SPECS, &now);
            (p.choice("mode"), p.toggle("invert"))
        };
        assert_eq!([0.0, 1.5, 1.999, 2.0, 2.499, 2.5, 3.0, 99.0].map(at), [(0, false), (0, false), (0, false), (2, false), (2, false), (2, true), (1, true), (1, true)]);
        // Nothing to do, nothing is copied; asked without an instant, how it begins.
        let still = values([("mode", ParamValue::Choice(2))]);
        assert!(matches!(held(SPECS, &still, s(1.0)), Cow::Borrowed(_)));
        assert_eq!(Params::new(SPECS, &v).choice("mode"), 0);
    }

    #[test]
    fn animated_values_and_json_round_trip() {
        let env = Envelope::ramp(Time::ZERO, 0.0, Time::from_seconds(2.0), 50.0, Curve::Linear);
        let r = PluginRef::new("rveg.blur", values([("radius", env.into()), ("label", "HI".into())]));
        let json = serde_json::to_string(&r).unwrap();
        let back: PluginRef = serde_json::from_str(&json).unwrap();
        assert_eq!(back, r);
        let p = Params::new(SPECS, &back.params);
        assert_eq!(p.float("radius", Time::from_seconds(1.0)), 25.0);
        assert!(!json.contains("enabled"), "default value omitted: {json}");
    }

    #[test]
    fn empty_envelope_is_rejected() {
        let bad = r#"{"plugin":"x","params":{"radius":{"float":[]}}}"#;
        assert!(serde_json::from_str::<PluginRef>(bad).is_err());
    }
}
