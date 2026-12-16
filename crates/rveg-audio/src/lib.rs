//! # rveg-audio
//!
//! Audio de Rustyveg (priorité n°2, « SFX ») :
//!
//! - [`AudioBuffer`] : tampons planaires `f32` ;
//! - [`source`] : contrat des médias audio + générateurs (synthé, tonalité, bruitages
//!   whoosh/impact), exposés comme plug-ins ;
//! - [`fx`] : effets de piste (gain, égaliseur, compresseur, porte de bruit, délai,
//!   réverbération), séparés en *plug-in* (paramètres déclarés) et *processeur* (état DSP),
//!   comme les standards CLAP/VST3.

pub mod buffer;
pub mod fx;
pub mod source;
pub mod wav;

pub use buffer::AudioBuffer;
pub use fx::{AudioContext, AudioFx, AudioProcessor};
pub use source::{AudioGenerator, AudioSource};

/// Décibels → gain linéaire (−96 dB et moins = silence).
pub fn db_to_gain(db: f32) -> f32 {
    if db <= -96.0 { 0.0 } else { 10f32.powf(db / 20.0) }
}

/// Gain linéaire → décibels (plancher à −120 dB).
pub fn gain_to_db(gain: f32) -> f32 {
    20.0 * gain.abs().max(1e-6).log10()
}
