//! # rveg-core
//!
//! Foundations of Rustyveg:
//!
//! - [`Time`] / [`FrameRate`]: exact integer time (flicks), never any drift;
//! - [`Curve`]: the six interpolation shapes (linear, fast, slow, smooth, sharp, hold);
//! - [`Envelope`]: generic envelopes and keyframes, for any animatable parameter;
//! - [`params`]: declarative plug-in parameters and safe reading of their values;
//! - [`chunk`]: what a plug-in of others keeps besides its settings;
//! - [`VelocityMap`]: the velocity envelope (time remapping) and its exact integral;
//! - [`i18n`]: interface translations (English at the source, gettext catalogs);
//! - [`window`]: soft windows and their tracked motion (masks of corrections and effects);
//! - [`path`]: their free shapes, made of Bézier curves;
//! - [`outline`]: the outline of an object cut out of a picture, and the distance to it;
//! - [`pictures`]: the small pictures that settings hold, kept once and saved with the project;
//! - [`program`]: the programs of our own that run beside the editor, for what may crash.

pub mod attach;
pub mod chunk;
pub mod curve;
pub mod envelope;
pub mod handles;
pub mod i18n;
pub mod outline;
pub mod params;
pub mod path;
pub mod pictures;
pub mod plane;
pub mod program;
pub mod space;
pub mod time;
pub mod velocity;
pub mod window;

pub use attach::{Attach, Fill, Id, Lay};
pub use chunk::Chunk;
pub use curve::Curve;
pub use envelope::{Envelope, Keyframe, Lerp, Param};
pub use handles::Handles;
pub use params::{ParamKind, ParamSpec, ParamValue, ParamValues, Params, PluginInfo, PluginRef};
pub use time::{FLICKS_PER_SECOND, FrameRate, Time};
pub use velocity::{MAX_VELOCITY, MIN_VELOCITY, VelocityMap, in_plain_curves, looks_uneven, speed_at_height, speed_height};
