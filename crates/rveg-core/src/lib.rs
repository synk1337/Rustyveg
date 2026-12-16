//! # rveg-core
//!
//! Fondations de Rustyveg :
//!
//! - [`Time`] / [`FrameRate`] : temps entier exact (flicks), jamais de dérive ;
//! - [`Curve`] : les six formes d'interpolation (linéaire, rapide, lente, douce, nette, maintien) ;
//! - [`Envelope`] : enveloppes et images clés génériques, pour tout paramètre animable ;
//! - [`params`] : paramètres déclaratifs des plug-ins et lecture sûre de leurs valeurs ;
//! - [`VelocityMap`] : l'enveloppe de vélocité (remappage temporel) et son intégrale exacte.

pub mod curve;
pub mod envelope;
pub mod params;
pub mod time;
pub mod velocity;

pub use curve::Curve;
pub use envelope::{Envelope, Keyframe, Lerp, Param};
pub use params::{ParamKind, ParamSpec, ParamValue, ParamValues, Params, PluginInfo, PluginRef};
pub use time::{FLICKS_PER_SECOND, FrameRate, Time};
pub use velocity::{MAX_VELOCITY, MIN_VELOCITY, VelocityMap};
