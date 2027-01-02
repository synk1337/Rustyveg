//! # rveg-video
//!
//! **Reference** CPU video renderer. It is deliberately simple and deterministic: it is the "truth"
//! the GPU engine (wgpu/WGSL) is compared against, frame by frame.
//!
//! - [`Frame`] / [`Rgba`]: floating-point frames with premultiplied alpha;
//! - [`pancrop`]: the Pan/Crop tool (animated frame, rotation, supersampling);
//! - [`transition`]: dissolves, light, wipes, motion, 3D and stylized transitions (plug-ins);
//! - [`flow`]: dense optical flow, followed by the smooth cut;
//! - [`fx`]: animatable video effects (plug-ins with declared parameters);
//! - [`optics`]: blurs, light and lens effects, computed in linear light;
//! - [`distort`] and [`stylize`]: distortions (lens, twirl, waves, mirror…) and looks (grain,
//!   damaged film, VHS, glitch, cartoon…);
//! - [`keying`]: chroma and luma keys, crop with rounded corners, drop shadow and stroke, light
//!   wrap;
//! - [`blend`]: blend modes (multiply, screen, overlay…) between a layer and what lies beneath it;
//! - [`color`]: color science (camera spaces, grading, curves, 3D LUTs);
//! - [`secondary`]: secondary corrections (qualifier, windows) and correction layers;
//! - [`matching`]: shot matching (color statistics, adjustments that bring a shot closer to a
//!   reference);
//! - [`tracking`]: motion tracking of windows, and of the camera;
//! - [`stabilize`]: stabilization of a shaky camera (smoothed or locked path, automatic zoom);
//! - [`creative`]: creative color (gradient maps, one color kept or changed, channel mixer,
//!   levels, photo filters, hue and saturation);
//! - [`enhance`]: noise reduction, skin smoothing, clarity and dehaze (edge-preserving smoothing);
//! - [`artistic`]: oil paint, watercolor, halftone, retro screen and pixel art, threshold and
//!   solarize;
//! - [`transform`]: 3D transform, corner pin, video wall (with a delay between its screens),
//!   tiles, little planet, magnifier and flip;
//! - [`animate`]: entrance, exit and looping animations of a clip, without a keyframe, with a
//!   real motion blur;
//! - [`generate`]: gradients, fractal noise, grids, cells, sunbursts and fills drawn in place of
//!   the picture, over, under or inside it, and turbulent displace;
//! - [`particles`]: particles (snow, rain, sparkles, confetti, dust, bokeh, fireflies) and light
//!   leaks drawn over the frame;
//! - [`time`]: effects of time (echo, choppy frame rate, strobe), which read the clip at other
//!   instants;
//! - [`repair`]: deflicker, dust and dead pixels, temporal noise reduction (along the optical
//!   flow) and a patch that covers what is inside its mask;
//! - [`cutout`]: the mask that cuts a clip out along its windows, its edge settled on the subject;
//! - [`generator`]: video sources and media generators (plug-ins);
//! - [`gpu`]: the WGSL port of this renderer, run by the application's GPU engine.

pub mod animate;
pub mod artistic;
pub mod between;
pub mod blend;
pub mod camera;
pub mod color;
pub mod cutout;
pub mod distort;
pub mod generate;
pub mod draw;
pub mod faces;
pub mod exposure;
pub mod flare;
pub mod ground;
mod flare_looks;
pub mod flare_matter;
pub mod flow;
pub mod frame;
pub mod fx;
pub mod generator;
mod glide;
pub mod gpu;
pub mod laid;
pub mod film;
pub mod looks;
pub mod matching;
pub mod optics;
pub mod pancrop;
pub mod creative;
pub mod enhance;
pub mod objects;
pub mod particles;
pub mod pinpoint;
pub mod plane;
pub mod png;
pub mod font;
pub mod reading;
pub mod repair;
pub mod scope;
pub mod secondary;
mod squash;
pub mod stabilize;
pub mod time;
pub mod stylize;
pub mod keying;
pub mod text;
pub mod title;
pub mod tracking;
pub mod trails;
pub mod transform;
pub mod transition;
pub mod yuv;

pub use frame::{Frame, Rgba};
pub use fx::{FxContext, VideoFx};
pub use generator::{VideoGenerator, VideoSource};
pub use pancrop::{Bars, CropRect, Fit, Follow, PanCrop, Placing, positions};
pub use reading::{Fields, Reading};
pub use transition::{Direction, Opening, Transition, TransitionFx};
pub use yuv::{Coding, Colors, Picture, Planes};
