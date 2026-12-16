//! Paramètres déclaratifs des plug-ins (effets, transitions, générateurs).
//!
//! Un plug-in **déclare** ses paramètres ([`ParamSpec`] : identifiant, libellé, bornes, défaut).
//! Le projet ne stocke que les **valeurs** ([`ParamValues`]), par identifiant. Conséquences :
//! - l'interface génère automatiquement la fenêtre de réglages de n'importe quel effet ;
//! - un fichier de projet reste lisible et ne dépend pas de la structure interne du code ;
//! - une valeur absente prend le défaut, une valeur hors bornes ou corrompue est ramenée dans les
//!   bornes : un fichier abîmé ne peut pas bloquer le rendu (flou de rayon 10⁹, NaN…).

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::{Envelope, Time};

/// Nature et bornes d'un paramètre.
#[derive(Clone, Debug, PartialEq)]
pub enum ParamKind {
    /// Réel animable.
    Float { min: f32, max: f32, default: f32 },
    Toggle { default: bool },
    /// Couleur droite RVBA (0..1).
    Color { default: [f32; 4] },
    Choice { options: &'static [&'static str], default: u32 },
    Text { default: &'static str },
}

/// Déclaration d'un paramètre.
#[derive(Clone, Debug, PartialEq)]
pub struct ParamSpec {
    pub id: &'static str,
    pub label: &'static str,
    /// Unité affichée (« px », « dB », « % »…).
    pub unit: &'static str,
    pub kind: ParamKind,
}

impl ParamSpec {
    pub const fn float(id: &'static str, label: &'static str, unit: &'static str, min: f32, max: f32, default: f32) -> Self {
        ParamSpec { id, label, unit, kind: ParamKind::Float { min, max, default } }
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

    /// Valeur par défaut, sous la forme stockée dans un projet.
    pub fn default_value(&self) -> ParamValue {
        match &self.kind {
            ParamKind::Float { default, .. } => ParamValue::Float(Envelope::constant(*default)),
            ParamKind::Toggle { default } => ParamValue::Toggle(*default),
            ParamKind::Color { default } => ParamValue::Color(*default),
            ParamKind::Choice { default, .. } => ParamValue::Choice(*default),
            ParamKind::Text { default } => ParamValue::Text((*default).to_owned()),
        }
    }
}

/// Valeur stockée dans un projet.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ParamValue {
    Float(Envelope<f32>),
    Toggle(bool),
    Color([f32; 4]),
    Choice(u32),
    Text(String),
}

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

/// Valeurs d'une instance de plug-in, par identifiant de paramètre (ordre stable dans le fichier).
pub type ParamValues = BTreeMap<String, ParamValue>;

/// Construit des valeurs à partir de paires `(id, valeur)`.
pub fn values<const N: usize>(pairs: [(&str, ParamValue); N]) -> ParamValues {
    pairs.into_iter().map(|(k, v)| (k.to_owned(), v)).collect()
}

/// Toutes les valeurs par défaut d'une liste de paramètres.
pub fn defaults(specs: &[ParamSpec]) -> ParamValues {
    specs.iter().map(|s| (s.id.to_owned(), s.default_value())).collect()
}

/// Lecture sûre des valeurs d'une instance : défaut si absent ou d'un mauvais type, bornes
/// appliquées, NaN remplacé par le défaut.
#[derive(Copy, Clone, Debug)]
pub struct Params<'a> {
    specs: &'a [ParamSpec],
    values: &'a ParamValues,
}

impl<'a> Params<'a> {
    pub fn new(specs: &'a [ParamSpec], values: &'a ParamValues) -> Self {
        Params { specs, values }
    }

    fn spec(&self, id: &str) -> &ParamSpec {
        self.specs
            .iter()
            .find(|s| s.id == id)
            .unwrap_or_else(|| panic!("paramètre « {id} » non déclaré par le plug-in"))
    }

    /// Réel à l'instant `t` (temps local au propriétaire du plug-in).
    pub fn float(&self, id: &str, t: Time) -> f32 {
        let ParamKind::Float { min, max, default } = self.spec(id).kind else {
            panic!("« {id} » n'est pas un réel");
        };
        let v = match self.values.get(id) {
            Some(ParamValue::Float(env)) => env.value_at(t),
            _ => default,
        };
        if v.is_finite() { v.clamp(min, max) } else { default }
    }

    pub fn toggle(&self, id: &str) -> bool {
        match (self.values.get(id), &self.spec(id).kind) {
            (Some(ParamValue::Toggle(v)), _) => *v,
            (_, ParamKind::Toggle { default }) => *default,
            _ => panic!("« {id} » n'est pas une case à cocher"),
        }
    }

    pub fn color(&self, id: &str) -> [f32; 4] {
        match (self.values.get(id), &self.spec(id).kind) {
            (Some(ParamValue::Color(c)), _) if c.iter().all(|v| v.is_finite()) => c.map(|v| v.clamp(0.0, 1.0)),
            (_, ParamKind::Color { default }) => *default,
            _ => panic!("« {id} » n'est pas une couleur"),
        }
    }

    pub fn choice(&self, id: &str) -> u32 {
        match &self.spec(id).kind {
            ParamKind::Choice { options, default } => match self.values.get(id) {
                Some(ParamValue::Choice(c)) if (*c as usize) < options.len() => *c,
                _ => *default,
            },
            _ => panic!("« {id} » n'est pas une liste de choix"),
        }
    }

    pub fn text(&self, id: &str) -> &'a str {
        match (self.values.get(id), &self.spec(id).kind) {
            (Some(ParamValue::Text(s)), _) => s,
            (_, ParamKind::Text { default }) => default,
            _ => panic!("« {id} » n'est pas un texte"),
        }
    }
}

/// Fiche d'identité d'un plug-in.
#[derive(Debug)]
pub struct PluginInfo {
    /// Identifiant stable écrit dans les fichiers (`"rveg.gaussian_blur"`).
    pub id: &'static str,
    /// Nom affiché.
    pub name: &'static str,
    /// Catégorie dans le navigateur (« Flou », « Couleur »…).
    pub category: &'static str,
    pub params: &'static [ParamSpec],
}

/// Référence à un plug-in dans un projet : identifiant + valeurs.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PluginRef {
    pub plugin: String,
    #[serde(default = "enabled_by_default", skip_serializing_if = "is_true")]
    pub enabled: bool,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub params: ParamValues,
}

fn enabled_by_default() -> bool {
    true
}

fn is_true(v: &bool) -> bool {
    *v
}

impl PluginRef {
    pub fn new(plugin: &str, params: ParamValues) -> Self {
        PluginRef { plugin: plugin.to_owned(), enabled: true, params }
    }

    /// Instance avec tous les paramètres à leur valeur par défaut.
    pub fn with_defaults(info: &PluginInfo) -> Self {
        PluginRef::new(info.id, defaults(info.params))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Curve;

    const SPECS: &[ParamSpec] = &[
        ParamSpec::float("radius", "Rayon", "px", 0.0, 100.0, 6.0),
        ParamSpec::toggle("invert", "Inverser", false),
        ParamSpec::color("tint", "Teinte", [1.0, 1.0, 1.0, 1.0]),
        ParamSpec::choice("mode", "Mode", &["A", "B", "C"], 1),
        ParamSpec::text("label", "Texte", "BONJOUR"),
    ];

    #[test]
    fn missing_values_fall_back_to_defaults() {
        let empty = ParamValues::new();
        let p = Params::new(SPECS, &empty);
        assert_eq!(p.float("radius", Time::ZERO), 6.0);
        assert!(!p.toggle("invert"));
        assert_eq!(p.choice("mode"), 1);
        assert_eq!(p.text("label"), "BONJOUR");
    }

    #[test]
    fn corrupt_values_are_clamped_or_replaced() {
        let v = values([
            ("radius", 1e9.into()),
            ("tint", [2.0, -1.0, 0.5, f32::NAN].into()),
            ("mode", ParamValue::Choice(99)),
            ("invert", 3.0.into()), // mauvais type → défaut
        ]);
        let p = Params::new(SPECS, &v);
        assert_eq!(p.float("radius", Time::ZERO), 100.0);
        assert_eq!(p.color("tint"), [1.0, 1.0, 1.0, 1.0]);
        assert_eq!(p.choice("mode"), 1);
        assert!(!p.toggle("invert"));
        let nan = values([("radius", f32::NAN.into())]);
        assert_eq!(Params::new(SPECS, &nan).float("radius", Time::ZERO), 6.0);
    }

    #[test]
    fn animated_values_and_json_round_trip() {
        let env = Envelope::ramp(Time::ZERO, 0.0, Time::from_seconds(2.0), 50.0, Curve::Linear);
        let r = PluginRef::new("rveg.blur", values([("radius", env.into()), ("label", "SALUT".into())]));
        let json = serde_json::to_string(&r).unwrap();
        let back: PluginRef = serde_json::from_str(&json).unwrap();
        assert_eq!(back, r);
        let p = Params::new(SPECS, &back.params);
        assert_eq!(p.float("radius", Time::from_seconds(1.0)), 25.0);
        assert!(!json.contains("enabled"), "valeur par défaut omise : {json}");
    }

    #[test]
    fn empty_envelope_is_rejected() {
        let bad = r#"{"plugin":"x","params":{"radius":{"float":[]}}}"#;
        assert!(serde_json::from_str::<PluginRef>(bad).is_err());
    }
}
