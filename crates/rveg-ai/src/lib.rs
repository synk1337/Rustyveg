//! # rveg-ai
//!
//! AI models on this computer, run in a program of their own: whatever a model or a graphics driver
//! does, the edit goes on.
//!
//! - [`Engine`]: the editor's side. It starts the program when there is work, gives it models and
//!   numbers, and starts again when the program stops, on the processor if the graphics card is what
//!   stops it;
//! - [`serve_if_asked`]: the other side, the first thing the editor does when it is started as its own
//!   engine: one file to install, and both sides always of the same version;
//! - [`Tensor`]: what goes from one to the other;
//! - [`separate`]: the voice, the music and the noises of a sound, each on its own;
//! - [`check`]: a small model whose answer is known, to see whether all of it works here.
//!
//! Its libraries (ONNX Runtime and DirectML, from Microsoft) are in a folder beside the editor, put there
//! by `packaging/ai-engine.ps1`.
//!
//! The program knows nothing of what the models are for: it runs them, and keeps on the graphics card
//! the numbers that go from one to the next. What they mean is written on the editor's side, where it
//! can be tested without them.

mod adapters;
pub mod apart;
pub mod bare;
pub mod between;
mod check;
mod client;
pub mod cutout;
mod dbs;
mod draft;
mod onnx;
mod ort;
mod packed;
mod rife;
mod sam;
mod scnet;
pub mod separate;
mod serve;
mod system;
mod tensor;
mod weights;
mod wire;

pub use apart::pack_apart;
pub use check::{Checked, check};
pub use client::{Asked, Device, Engine, Feed, Got, Job, Kept, Model, Trouble, Want};
pub use rife::pack_rife;
pub use sam::pack_sam;
pub use serve::serve_if_asked;
pub use tensor::{Kind, Tensor};
pub use wire::{About, Port};
