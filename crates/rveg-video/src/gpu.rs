//! GPU (WGSL) port of the reference renderer.
//!
//! The shaders reproduce this crate's CPU functions pass by pass: reduction, Pan/Crop, fades,
//! transitions, track compositing, primary grading, effects, display conversion. This module
//! depends on no graphics library: it provides the WGSL code and the parameters of each pass; the
//! application's GPU engine runs them (wgpu) and its tests compare each pass with the CPU result.
//!
//! A GPU frame is an array of premultiplied floating-point RGBA pixels laid out like [`Frame`];
//! each pass receives a block of [`PARAMS`] values (the frame sizes, then its settings starting
//! at [`K`]) and tables (curves, LUTs, blur kernel).
//!
//! [`Frame`]: crate::Frame

/// Bindings and functions shared by the render passes.
pub const PRELUDE: &str = include_str!("wgsl/prelude.wgsl");
/// Reduction, Pan/Crop, fades, transitions, compositing, effects.
pub const KERNELS: &str = include_str!("wgsl/kernels.wgsl");
/// Primary grading.
pub const GRADE: &str = include_str!("wgsl/grade.wgsl");
/// Conversion to 8-bit pixels for the screen (and HDR signal for the scopes).
pub const DISPLAY: &str = include_str!("wgsl/display.wgsl");

/// Number of values in a pass's parameter block.
pub const PARAMS: usize = 256;
/// Start of a pass's own settings in the block (before it: the frame sizes).
pub const K: usize = 8;

/// Settings of a pass: its values (placed from [`K`]) and its tables.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Block {
    pub params: Vec<f32>,
    pub tables: Vec<f32>,
}

/// A video effect as the GPU engine runs it (settings already evaluated at the rendered instant).
#[derive(Clone, Debug, PartialEq)]
pub enum FxKernel {
    /// Changes nothing.
    Identity,
    /// Straight color c' = M·c + o (brightness and contrast, black and white, sepia, negative).
    Affine { m: [[f32; 3]; 3], o: [f32; 3] },
    ColorCorrector { saturation: f32, inv_gamma: f32, gain: f32, offset: f32, tint: [f32; 3] },
    /// Key in (cb, cr); softness already clamped.
    ChromaKey { kb: f32, kr: f32, tolerance: f32, softness: f32 },
    Vignette { amount: f32, radius: f32, softness: f32 },
    /// Separable Gaussian blur (`sigma` in render pixels).
    Blur { sigma: f32 },
    Sharpen { amount: f32, sigma: f32 },
    Glow { threshold: f32, intensity: f32, sigma: f32 },
    /// Blocks of `size` render pixels.
    Pixelate { size: u32 },
    /// Offset (render pixels) and rotation (sine, cosine).
    Shake { dx: f32, dy: f32, sin: f32, cos: f32 },
}
