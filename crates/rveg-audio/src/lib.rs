//! # rveg-audio
//!
//! Rustyveg audio (priority #2, "SFX"):
//!
//! - [`AudioBuffer`]: planar `f32` buffers;
//! - [`source`]: contract for audio media + generators (synth, tone, whoosh/impact sound
//!   effects), exposed as plug-ins;
//! - [`fx`]: track effects (gain, equalizer, compressor, noise gate, delay, reverb), split into
//!   a *plug-in* (declared parameters) and a *processor* (DSP state), like the CLAP/VST3
//!   standards;
//! - [`effects`]: the library's other effects (filters, restoration, dynamics, modulation,
//!   character, pitch, stereo);
//! - [`presets`]: ready-made chains (telephone, radio, robot voice…) and what each effect does;
//! - [`sounds`]: the sound effects (whooshes, impacts, risers, ambiences…), all synthesized;
//! - [`around`]: sound on six speakers (5.1), and what plays it on others;
//! - [`align`]: recordings of the same moment, placed in time by what they heard;
//! - [`beats`]: the tempo of a piece of music and where its beats fall;
//! - [`ears`]: what is heard in a sound: a voice, a laugh, shots;
//! - [`speech`]: a voice cut into pieces for a speech recognizer, and its words placed in time;
//! - [`talk`]: when someone speaks in a sound;
//! - [`loud`]: how loud a sound is to the ear, and what brings it to a given loudness;
//! - [`recording`]: what a microphone gives, written as it comes, and where it belongs in what was playing;
//! - [`outline`]: the waveform of a sound, at every scale.

pub mod align;
pub mod around;
pub mod beats;
pub mod buffer;
pub mod ears;
pub mod effects;
pub mod fourier;
pub mod fx;
pub mod loud;
pub mod outline;
pub mod presets;
pub mod rates;
pub mod recording;
pub mod sounds;
pub mod source;
pub mod speech;
pub mod stretch;
mod synth;
pub mod talk;
pub mod together;
pub mod voice;
pub mod wav;

pub use buffer::AudioBuffer;
pub use fx::{AudioContext, AudioFx, AudioProcessor};
pub use outline::Outline;
pub use source::{AudioGenerator, AudioSource};
pub use together::{Aside, Together};

/// Decibels → linear gain (−96 dB and below = silence).
pub fn db_to_gain(db: f32) -> f32 {
    if db <= -96.0 { 0.0 } else { 10f32.powf(db / 20.0) }
}

/// Linear gain → decibels (floor at −120 dB).
pub fn gain_to_db(gain: f32) -> f32 {
    20.0 * gain.abs().max(1e-6).log10()
}
