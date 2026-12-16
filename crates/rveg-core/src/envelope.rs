//! Enveloppes et images clés génériques.
//!
//! Le même type sert pour une enveloppe de volume, la vélocité, un rayon de flou ou un cadre de
//! Pan/Crop complet : il suffit que la valeur sache s'interpoler ([`Lerp`]).
//! Les temps sont **locaux** au propriétaire (début de l'événement, de la piste ou du projet).

use serde::{Deserialize, Serialize};

use crate::{Curve, Time};

/// Valeur interpolable linéairement ; la forme de la courbe est appliquée avant l'appel.
pub trait Lerp: Copy {
    fn lerp(a: Self, b: Self, t: f64) -> Self;
}

impl Lerp for f64 {
    fn lerp(a: f64, b: f64, t: f64) -> f64 {
        a + (b - a) * t
    }
}

impl Lerp for f32 {
    fn lerp(a: f32, b: f32, t: f64) -> f32 {
        a + (b - a) * t as f32
    }
}

/// Une image clé : à `time`, le paramètre vaut `value` ; `curve` façonne le segment qui suit.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Keyframe<T> {
    pub time: Time,
    pub value: T,
    pub curve: Curve,
}

impl<T> Keyframe<T> {
    pub fn new(time: Time, value: T, curve: Curve) -> Self {
        Keyframe { time, value, curve }
    }

    /// Raccourci : temps exprimé en secondes.
    pub fn at(seconds: f64, value: T, curve: Curve) -> Self {
        Keyframe::new(Time::from_seconds(seconds), value, curve)
    }
}

/// Suite d'images clés triées par temps, jamais vide.
/// Avant la première clé et après la dernière, la valeur est constante.
///
/// Dans un fichier, une enveloppe est une simple liste de clés ; une liste vide est refusée.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(try_from = "Vec<Keyframe<T>>", into = "Vec<Keyframe<T>>")]
#[serde(bound(serialize = "T: Clone + Serialize", deserialize = "T: Lerp + Deserialize<'de>"))]
pub struct Envelope<T> {
    keys: Vec<Keyframe<T>>,
}

impl<T: Lerp> TryFrom<Vec<Keyframe<T>>> for Envelope<T> {
    type Error = String;
    fn try_from(keys: Vec<Keyframe<T>>) -> Result<Self, String> {
        if keys.is_empty() {
            return Err("une enveloppe doit avoir au moins une clé".into());
        }
        Ok(Envelope::from_keys(keys))
    }
}

impl<T> From<Envelope<T>> for Vec<Keyframe<T>> {
    fn from(env: Envelope<T>) -> Self {
        env.keys
    }
}

/// Paramètre d'effet animable.
pub type Param = Envelope<f32>;

impl<T: Lerp> Envelope<T> {
    /// Valeur fixe (une seule clé à t = 0).
    pub fn constant(value: T) -> Self {
        Envelope { keys: vec![Keyframe::new(Time::ZERO, value, Curve::Linear)] }
    }

    /// Construit une enveloppe à partir de clés dans n'importe quel ordre.
    /// Deux clés au même instant : la dernière fournie l'emporte.
    ///
    /// # Panics
    /// Si `keys` est vide.
    pub fn from_keys(keys: impl IntoIterator<Item = Keyframe<T>>) -> Self {
        let mut env = Envelope { keys: Vec::new() };
        for k in keys {
            env.insert(k);
        }
        assert!(!env.keys.is_empty(), "une enveloppe a au moins une clé");
        env
    }

    /// Rampe de `from` (à `t0`) vers `to` (à `t1`) avec la forme `curve`.
    pub fn ramp(t0: Time, from: T, t1: Time, to: T, curve: Curve) -> Self {
        Envelope::from_keys([Keyframe::new(t0, from, curve), Keyframe::new(t1, to, Curve::Linear)])
    }

    /// Ajoute (ou remplace) une clé ; style constructeur.
    pub fn key(mut self, time: Time, value: T, curve: Curve) -> Self {
        self.insert(Keyframe::new(time, value, curve));
        self
    }

    /// Ajoute (ou remplace) une clé.
    pub fn insert(&mut self, key: Keyframe<T>) {
        match self.keys.binary_search_by_key(&key.time, |k| k.time) {
            Ok(i) => self.keys[i] = key,
            Err(i) => self.keys.insert(i, key),
        }
    }

    pub fn keys(&self) -> &[Keyframe<T>] {
        &self.keys
    }

    pub fn is_constant(&self) -> bool {
        self.keys.len() == 1
    }

    /// Supprime la clé `index` (la dernière clé restante ne peut pas être supprimée).
    pub fn remove(&mut self, index: usize) -> bool {
        if self.keys.len() <= 1 || index >= self.keys.len() {
            return false;
        }
        self.keys.remove(index);
        true
    }

    /// Déplace la clé `index` ; renvoie son nouvel index après retri.
    pub fn move_key(&mut self, index: usize, time: Time, value: T) -> usize {
        let curve = self.keys[index].curve;
        self.keys.remove(index);
        // Une clé déjà présente à cet instant est remplacée.
        self.insert(Keyframe::new(time, value, curve));
        self.keys.binary_search_by_key(&time, |k| k.time).unwrap_or(0)
    }

    pub fn set_curve(&mut self, index: usize, curve: Curve) {
        if let Some(k) = self.keys.get_mut(index) {
            k.curve = curve;
        }
    }

    /// Décale toutes les clés de `dt`.
    pub fn shifted(&self, dt: Time) -> Self {
        Envelope { keys: self.keys.iter().map(|k| Keyframe { time: k.time + dt, ..k.clone() }).collect() }
    }

    /// Coupe l'enveloppe à l'instant `t` (quand on coupe un événement) ; la partie droite est
    /// ramenée à 0. La coupe est **exacte** : chaque partie garde les clés qui encadrent `t`
    /// (une clé peut donc dépasser de la partie), car une portion de courbe douce ou rapide
    /// n'est pas elle-même une courbe douce ou rapide.
    pub fn split_at(&self, t: Time) -> (Self, Self) {
        let after = self.keys.partition_point(|k| k.time < t); // première clé ≥ t
        let before = self.keys.partition_point(|k| k.time <= t).saturating_sub(1); // dernière ≤ t
        let left = self.keys[..=after.min(self.keys.len() - 1)].to_vec();
        let right = self.keys[before..].iter().map(|k| Keyframe { time: k.time - t, ..k.clone() }).collect();
        (Envelope { keys: left }, Envelope { keys: right })
    }

    /// Valeur du paramètre à l'instant `t`.
    pub fn value_at(&self, t: Time) -> T {
        let keys = &self.keys;
        let i = keys.partition_point(|k| k.time <= t);
        if i == 0 {
            return keys[0].value;
        }
        if i == keys.len() {
            return keys[i - 1].value;
        }
        let (a, b) = (&keys[i - 1], &keys[i]);
        let x = (t - a.time).0 as f64 / (b.time - a.time).0 as f64;
        T::lerp(a.value, b.value, a.curve.shape(x))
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
                    assert!((part - env.value_at(s(t))).abs() < 1e-12, "{curve:?}, coupe {cut}, t {t}");
                }
            }
        }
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
    fn curve_belongs_to_segment_start() {
        let env = Envelope::constant(0.0f64)
            .key(Time::ZERO, 0.0, Curve::Hold)
            .key(s(1.0), 1.0, Curve::Linear);
        assert_eq!(env.value_at(s(0.99)), 0.0);
        assert_eq!(env.value_at(s(1.0)), 1.0);
    }
}
