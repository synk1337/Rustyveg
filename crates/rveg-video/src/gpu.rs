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
/// The passes of Open Flare, compiled with [`KERNELS`].
pub const FLARE: &str = include_str!("wgsl/flare.wgsl");
/// The windows of a mask, compiled with [`KERNELS`] and with [`GRADE`].
pub const MASK: &str = include_str!("wgsl/mask.wgsl");
/// Primary grading.
pub const GRADE: &str = include_str!("wgsl/grade.wgsl");
/// Correction layers, compiled with [`GRADE`].
pub const LAYERS: &str = include_str!("wgsl/layers.wgsl");
/// Conversion to 8-bit pixels for the screen (and HDR signal), and the scopes
/// ([`crate::scope::Plan`]).
pub const DISPLAY: &str = include_str!("wgsl/display.wgsl");
/// A picture left on the card, to a texture of the window; and the hatching over its highlights.
pub const SCREEN: &str = include_str!("wgsl/screen.wgsl");
/// Samples of a decoded frame to RGBA pixels ([`crate::yuv::Planes`]).
pub const YUV_IN: &str = include_str!("wgsl/yuv_in.wgsl");
/// Rendered frame to the samples an encoder takes ([`crate::yuv::Coding`]).
pub const YUV_OUT: &str = include_str!("wgsl/yuv_out.wgsl");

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

/// A color grade as the GPU engine runs it ([`crate::color::GradeOp::gpu`]).
#[derive(Clone, Debug, PartialEq)]
pub struct Grading {
    /// The primary correction (`grade`); with layers, it gives straight colors.
    pub base: Block,
    /// The layers, in groups: those of a group read the same picture.
    pub groups: Vec<Vec<LayerPass>>,
    /// The mask of the last layer in place of the picture (`layer_view`): in black and white, or over
    /// the picture.
    pub view: Option<bool>,
    /// How much of the whole is kept (`layer_end`).
    pub mix: f32,
    /// Only the primary correction: none of the passes of the layers.
    pub plain: bool,
}

/// One correction layer.
#[derive(Clone, Debug, PartialEq)]
pub struct LayerPass {
    /// Its qualifier apart (`layer_key`), when its mask is blurred: by three moving averages of so
    /// many pixels on each side (`layer_soft`).
    pub blurred: Option<(Vec<f32>, usize)>,
    /// Its correction and its mask (`layer`).
    pub layer: Block,
}

/// A video effect as the GPU engine runs it (settings already evaluated at the rendered instant).
#[derive(Clone, Debug, PartialEq)]
pub enum FxKernel {
    /// Changes nothing.
    Identity,
    /// Straight color c' = M·c + o (brightness and contrast, black and white, sepia, negative).
    Affine { m: [[f32; 3]; 3], o: [f32; 3] },
    ColorCorrector { saturation: f32, inv_gamma: f32, gain: f32, offset: f32, tint: [f32; 3] },
    Vignette { amount: f32, radius: f32, softness: f32 },
    /// Separable Gaussian blur (`sigma` in render pixels).
    Blur { sigma: f32 },
    Sharpen { amount: f32, sigma: f32 },
    Glow { threshold: f32, intensity: f32, sigma: f32 },
    /// Blocks of `size` render pixels.
    Pixelate { size: u32 },
    /// Offset (render pixels) and rotation (sine, cosine).
    Shake { dx: f32, dy: f32, sin: f32, cos: f32 },
    /// Kernels run one after the other.
    Seq(Vec<FxKernel>),
    /// To linear light (`true`) or back to the display curve (`optics::to_linear`).
    Linear(bool),
    /// Averages of shifted, turned or scaled copies, pass after pass (directional, radial and
    /// zoom blurs; `smear` kernel).
    Smear(Vec<crate::transition::SmearPass>),
    /// Highlights brought up before a lens blur (`optics::lift_highlights`).
    Highlights { threshold: f32, gain: f32 },
    /// Average of offsets (pixels) around each pixel (`optics::bokeh`).
    Bokeh { taps: Vec<[f32; 2]> },
    /// Tilt-shift: blurred levels (sigmas) mixed by the distance to the focus line
    /// (`optics::FocusLine::params`).
    TiltShift { sigmas: [f32; 3], line: [f32; 6] },
    /// The light above a threshold, spread level after level (blur from the previous level,
    /// weight per channel), each added back (`optics::bloom`).
    Bloom { threshold: f32, knee: f32, levels: Vec<(f32, [f32; 3])> },
    /// The light above a threshold, stretched by the passes, added back with a weight.
    Rays { threshold: f32, knee: f32, passes: Vec<crate::transition::SmearPass>, weight: [f32; 3] },
    /// Lens flare: the light (pixels), the frame height, its tint and its ghosts.
    Flare { x: f32, y: f32, hf: f32, tint: [f32; 3], ghosts: Vec<[f32; 6]> },
    /// Open Flare (`fx_open_flare`), after what it reads in the picture, if anything (`sense`: the
    /// parameters of `fx_flare_cells` and of what follows), and for several lights the lists of
    /// shapes made on the card (`bins`: the size of what `fx_flare_bins` writes).
    OpenFlare { sense: Option<Vec<f32>>, bins: Option<(u32, u32)>, params: Vec<f32>, table: Vec<f32> },
    /// Chromatic aberration (`optics::Fringe::params`).
    Chromatic([f32; 6]),
    /// One pass of the kernel `entry` over the picture, with its parameters and table
    /// (distortions, grain, VHS, glitch…).
    Map { entry: &'static str, params: Vec<f32>, table: Vec<f32> },
    /// A plane made from the picture and put back with it (keys, drop shadows, strokes): the
    /// pass `make` on the picture gives the plane (a matte, the shape of a shadow), grown
    /// (`spread` > 0) or shrunk (< 0) by so many pixels (`keying::spread_passes`, `fx_spread`),
    /// blurred by `sigma`, then the pass `join` on the picture and the plane gives the result.
    Layered { make: (&'static str, Vec<f32>), spread: f32, sigma: f32, join: (&'static str, Vec<f32>) },
    /// A plane made from the picture and the picture beneath its layer (the pass `make` on both),
    /// blurred by `sigma`, then the pass `join` on the picture and the plane (light wrap). Without
    /// a picture beneath, the picture stays as it is.
    Backdrop { make: (&'static str, Vec<f32>), sigma: f32, join: (&'static str, Vec<f32>) },
    /// An edge-preserving smoothing (`enhance::guided`): the pass `make` on the picture gives a
    /// plane, each of its channels smoothed over a Gaussian of `sigma` pixels except where it
    /// varies more than √`eps` (a guided filter, each channel guiding itself: `guided_*` passes);
    /// then the pass `join` on the picture and the smoothed plane gives the result (noise
    /// reduction, skin smoothing, clarity, dehaze).
    Guided { make: (&'static str, Vec<f32>), sigma: f32, eps: [f32; 3], join: (&'static str, Vec<f32>) },
    /// The picture cut out along the `windows` of a mask, packed in `table`, its edge settled on
    /// the subject by one pass per value of `sigmas` (`cutout::settle`); then the share kept
    /// `outside`, or the matte shown (`cut_*` kernels).
    Cut { windows: u32, table: Vec<f32>, sigmas: Vec<f32>, outside: f32, view: bool },
}
