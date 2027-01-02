//! Video effects (priority #5), as plug-ins with declared parameters.
//!
//! An effect is **stateless**: frame `n` depends only on the source frame, the parameters and the
//! time. This is what allows rendering any frame in any order, in parallel, with a preview
//! identical to the export.
//!
//! Parameters expressed in pixels are multiplied by [`FxContext::scale`]: a 10 px blur on a 1080p
//! project stays visually identical in a half-resolution preview.

use std::fmt::Debug;
use std::sync::Arc;

use rveg_core::i18n::n_;
use rveg_core::{FrameRate, ParamSpec, ParamValue, ParamValues, Params, PluginInfo, PluginRef, Time};
use rveg_core::path::READY_SHAPES;
use rveg_core::window::{MaskOp, Window, WindowKind, WindowShape};

use crate::gpu::FxKernel;
use crate::distort::{Bulge, Kaleidoscope, LensDistortion, Mirror, Twirl, Wave};
use crate::keying::{ChromaKey, Crop, DropShadow, FrostedGlass, LightWrap, LumaKey, Stroke};
use crate::artistic::{Halftone, OilPaint, PixelArt, RetroScreen, Solarize, Threshold, Watercolor};
use crate::enhance::{Clarity, Dehaze, NoiseReduction, SkinSmoothing};
use crate::creative::{ChangeColor, ChannelMixer, GradientMap, HueSaturation, KeepColor, Levels, PhotoFilter};
use crate::particles::{LightLeak, Particles};
use crate::exposure::MotionBlur;
use crate::time::{ChoppyFrameRate, Echo, Strobe};
use crate::transform::{CornerPin, Flip, LittlePlanet, Magnifier, Tile, Transform3d, VideoWall};
use crate::animate::{AnimateIn, AnimateLoop, AnimateOut};
use crate::cutout::Mask;
use crate::repair::{Deflicker, Dust, Patch, TemporalDenoise};
use crate::title::Title;
use crate::generate::{Cells, Fill, FractalNoise, Gradient, Grid, Sunburst, TurbulentDisplace};
use crate::stylize::{Cartoon, FilmDamage, FilmGrain, FindEdges, Glitch, Posterize, Vhs};
use crate::optics::{Bloom, ChromaticAberration, DirectionalBlur, LensBlur, LensFlare, LightRays, RadialBlur, TiltShift, ZoomBlur};
use crate::text::{draw_label, text_height, text_width};
use crate::transition::PresetValue::{self, Choice, Color, Float, Text, Toggle};
use crate::{Frame, Rgba};

/// Render context passed to effects and transitions.
#[derive(Copy, Clone, Debug)]
pub struct FxContext {
    /// Time local to the owner of the chain (event, track or output).
    pub time: Time,
    /// Render pixels per project pixel (1 = full resolution, 0.5 = "half" preview).
    pub scale: f32,
    pub frame_rate: FrameRate,
    /// The length of the clip whose chain this is (its exit animation ends with it); for a track,
    /// none; for the output, the project's.
    pub length: Option<Time>,
}

impl FxContext {
    /// Full-resolution context at 30 fps (tests, tools).
    pub fn at(time: Time) -> FxContext {
        FxContext { time, scale: 1.0, frame_rate: FrameRate::FPS_30, length: None }
    }
}

pub trait VideoFx: Debug + Send + Sync {
    fn info(&self) -> &'static PluginInfo;
    /// Processes the frame in place.
    fn apply(&self, frame: &mut Frame, p: &Params, ctx: &FxContext);
    /// The same computation for the GPU engine, on a `w` × `h` frame (None: the effect stays on
    /// the CPU).
    fn kernel(&self, _p: &Params, _ctx: &FxContext, _w: u32, _h: u32) -> Option<FxKernel> {
        None
    }
    /// Works on the picture as placed in the frame, after Pan/Crop (drop shadow, stroke): in a
    /// clip's chain, it and the effects below it come after the framing.
    fn framed(&self) -> bool {
        false
    }
    /// Reads the picture beneath its layer, the tracks below (light wrap): see
    /// [`apply_over`](Self::apply_over). Such an effect is framed too.
    fn backdrop(&self) -> bool {
        false
    }
    /// [`apply`](Self::apply) knowing `below`, the picture beneath the layer (the frame's size,
    /// transparent where nothing lies beneath).
    fn apply_over(&self, frame: &mut Frame, _below: &Frame, p: &Params, ctx: &FxContext) {
        self.apply(frame, p, ctx);
    }
    /// A framed effect that draws over the whole frame (particles, light leaks): the library's
    /// thumbnail keeps the picture whole instead of shrinking it to show what goes around it.
    fn overlay(&self) -> bool {
        false
    }
    /// An effect that cleans the picture (noise reduction, skin smoothing): the library's
    /// thumbnail adds grain to the sample first, so that what it takes away shows.
    fn cleans(&self) -> bool {
        false
    }
    /// The scale at which the library's thumbnail applies it (thumbnail pixels per project pixel),
    /// when not the thumbnail's own: its detail (brush strokes, big pixels, the noise it takes
    /// away) would be finer than a pixel of the thumbnail. Those that clean work at 1:1.
    fn thumbnail_scale(&self) -> Option<f32> {
        self.cleans().then_some(1.0)
    }
    /// An effect of time (echo, choppy frame rate): the instants of the clip it reads, which the
    /// engine plans ([`crate::time`]). `None`: an ordinary effect, or nothing to do now.
    fn temporal(&self, _p: &Params, _ctx: &FxContext) -> Option<crate::time::Temporal> {
        None
    }
    /// Draws a picture of its own ([`crate::generate`]): dropped on an empty spot of a track, the
    /// library makes a clip of it.
    fn generates(&self) -> bool {
        false
    }
    /// An animation ([`crate::animate`]): when it moves the picture over its clip.
    fn motion(&self, _p: &Params) -> Option<crate::animate::Motion> {
        None
    }
    /// [`apply`](Self::apply) knowing the effect's `mask`, for an effect whose mask is the area
    /// it works on and not only where its result shows (a patch covers what is inside it).
    fn apply_in(&self, frame: &mut Frame, p: &Params, ctx: &FxContext, _mask: Option<&MaskOp>) {
        self.apply(frame, p, ctx);
    }
    /// Its mask is its own business ([`crate::cutout`]): its result shows everywhere, not only
    /// inside the windows.
    fn owns_mask(&self) -> bool {
        false
    }
    /// [`kernel`](Self::kernel) knowing the effect's `mask` (see [`apply_in`](Self::apply_in)).
    fn kernel_in(&self, p: &Params, ctx: &FxContext, w: u32, h: u32, _mask: Option<&MaskOp>) -> Option<FxKernel> {
        self.kernel(p, ctx, w, h)
    }
}

/// All built-in video effects.
pub fn builtin() -> Vec<Arc<dyn VideoFx>> {
    vec![
        Arc::new(BrightnessContrast),
        Arc::new(ColorCorrector),
        Arc::new(BlackAndWhite),
        Arc::new(Sepia),
        Arc::new(Invert),
        Arc::new(HueSaturation),
        Arc::new(Levels),
        Arc::new(ChannelMixer),
        Arc::new(PhotoFilter),
        Arc::new(GradientMap),
        Arc::new(KeepColor),
        Arc::new(ChangeColor),
        Arc::new(NoiseReduction),
        Arc::new(SkinSmoothing),
        Arc::new(Clarity),
        Arc::new(Dehaze),
        Arc::new(OilPaint),
        Arc::new(Watercolor),
        Arc::new(Halftone),
        Arc::new(RetroScreen),
        Arc::new(PixelArt),
        Arc::new(Threshold),
        Arc::new(Solarize),
        Arc::new(GaussianBlur),
        Arc::new(MotionBlur),
        Arc::new(DirectionalBlur),
        Arc::new(RadialBlur),
        Arc::new(ZoomBlur),
        Arc::new(LensBlur),
        Arc::new(TiltShift),
        Arc::new(Sharpen),
        Arc::new(Glow),
        Arc::new(Bloom),
        Arc::new(LightRays),
        Arc::new(crate::flare::OpenFlare),
        Arc::new(LensFlare),
        Arc::new(ChromaticAberration),
        Arc::new(LensDistortion),
        Arc::new(Twirl),
        Arc::new(Bulge),
        Arc::new(Wave),
        Arc::new(TurbulentDisplace),
        Arc::new(Mirror),
        Arc::new(Kaleidoscope),
        Arc::new(Transform3d),
        Arc::new(CornerPin),
        Arc::new(VideoWall),
        Arc::new(Tile),
        Arc::new(LittlePlanet),
        Arc::new(Magnifier),
        Arc::new(Flip),
        Arc::new(Gradient),
        Arc::new(FractalNoise),
        Arc::new(Grid),
        Arc::new(Cells),
        Arc::new(Sunburst),
        Arc::new(Fill),
        Arc::new(AnimateIn),
        Arc::new(AnimateOut),
        Arc::new(AnimateLoop),
        Arc::new(Deflicker),
        Arc::new(Dust),
        Arc::new(TemporalDenoise),
        Arc::new(Patch),
        Arc::new(Mask),
        Arc::new(Title),
        Arc::new(FilmGrain),
        Arc::new(FilmDamage),
        Arc::new(Vhs),
        Arc::new(Glitch),
        Arc::new(Posterize),
        Arc::new(Cartoon),
        Arc::new(FindEdges),
        Arc::new(ChromaKey),
        Arc::new(LumaKey),
        Arc::new(Crop),
        Arc::new(DropShadow),
        Arc::new(Stroke),
        Arc::new(LightWrap),
        Arc::new(Vignette),
        Arc::new(Pixelate),
        Arc::new(Shake),
        Arc::new(FrostedGlass),
        Arc::new(Particles),
        Arc::new(LightLeak),
        Arc::new(Echo),
        Arc::new(ChoppyFrameRate),
        Arc::new(Strobe),
        Arc::new(Timecode),
    ]
}

/// "Mix" of every video effect, as in Final Cut Pro: how much of the effect's result replaces
/// the picture it receives (100 % by default: all of it). It is stored with the effect's own
/// values, under this id, which no effect declares, and animates like them.
pub const MIX: ParamSpec = ParamSpec::float("mix", n_("Mix"), "%", 0.0, 100.0, 100.0);

/// The mix of an effect at `t`, from 0 to 1.
pub fn mix_at(values: &ParamValues, t: Time) -> f32 {
    Params::new(&[MIX], values).float(MIX.id, t) / 100.0
}

/// Applies `fx`, then keeps `mix` of its result (the rest: the picture it received).
pub fn apply_mixed(fx: &dyn VideoFx, frame: &mut Frame, p: &Params, ctx: &FxContext, mix: f32) {
    apply_masked(fx, frame, p, ctx, mix, None);
}

/// [`apply_mixed`] limited to the area of a `mask` ([`PluginRef::mask`]): outside, the picture
/// received stays.
pub fn apply_masked(fx: &dyn VideoFx, frame: &mut Frame, p: &Params, ctx: &FxContext, mix: f32, mask: Option<&MaskOp>) {
    apply_masked_over(fx, frame, None, p, ctx, mix, mask);
}

/// [`apply_masked`] knowing the picture beneath the layer, for the effects that read it
/// ([`VideoFx::backdrop`]); without it, they leave the picture as it is.
pub fn apply_masked_over(fx: &dyn VideoFx, frame: &mut Frame, below: Option<&Frame>, p: &Params, ctx: &FxContext, mix: f32, mask: Option<&MaskOp>) {
    let run = |frame: &mut Frame| match below {
        Some(below) if fx.backdrop() => fx.apply_over(frame, below, p, ctx),
        _ if fx.backdrop() => {}
        _ => fx.apply_in(frame, p, ctx, mask),
    };
    let Some(mask) = mask.filter(|_| !fx.owns_mask()) else {
        if mix >= 1.0 {
            run(frame);
        } else if mix > 0.0 {
            let before = frame.clone();
            run(frame);
            *frame = before.lerp(frame, mix);
        }
        return;
    };
    if mix <= 0.0 {
        return;
    }
    let before = frame.clone();
    run(frame);
    mix_masked(&before, frame, mix, Some(mask));
}

/// The weights of a `mask` over a `w` × `h` frame, on all the cores.
pub(crate) fn mask_weights(mask: &MaskOp, w: u32, h: u32) -> Vec<f32> {
    let (w, h) = (w as usize, h as usize);
    let mut out = vec![0.0; w * h];
    if w > 0 {
        // Whole bands of the blocks the mask measures at once.
        crate::secondary::par_chunks(&mut out, w * 16, |start, rows| mask.fill_rows(w, h, start / w, rows));
    }
    out
}

/// `after` brought back toward `before` (same size): `before` + (`after` − `before`) × `mix`,
/// times the `mask` where there is one (`fx_mix`, `fx_mask_mix`).
pub fn mix_masked(before: &Frame, after: &mut Frame, mix: f32, mask: Option<&MaskOp>) {
    let (w, h) = after.size();
    if before.size() != (w, h) {
        return;
    }
    let weights = mask.map(|m| mask_weights(m, w, h));
    for (i, (out, a)) in after.pixels_mut().iter_mut().zip(before.pixels()).enumerate() {
        let k = weights.as_ref().map_or(mix, |m| mix.min(1.0) * m[i]);
        *out = a.lerp(*out, k);
    }
}

/// Category of the library for the presets made of several effects.
pub const STYLES: &str = n_("Styles");

/// A built-in preset: one or more effects with chosen settings, applied together. Made of one
/// effect, it shows after that effect in the library; of several, among the [`STYLES`].
pub struct FxPreset {
    /// Stable identifier (favorites refer to it).
    pub id: &'static str,
    pub name: &'static str,
    /// The effects in order, each with the values that differ from its defaults (`mix`: see
    /// [`MIX`]).
    pub chain: &'static [(&'static str, &'static [(&'static str, PresetValue)])],
}

impl FxPreset {
    /// The effects of the preset, ready to be added to a chain.
    pub fn plugins(&self) -> Vec<PluginRef> {
        let all = builtin();
        let mut out: Vec<PluginRef> = self
            .chain
            .iter()
            .filter_map(|(id, values)| {
                let mut plugin = PluginRef::with_defaults(all.iter().find(|f| f.info().id == *id)?.info());
                for (name, value) in *values {
                    plugin.params.insert((*name).to_owned(), (*value).into());
                }
                Some(plugin)
            })
            .collect();
        if let (Some(m), Some(first)) = (PRESET_MASKS.iter().find(|m| m.0 == self.id), out.first_mut()) {
            first.mask = vec![ready_window(m)];
        }
        out
    }
}

/// The shape of a ready mask.
#[derive(Clone, Copy)]
enum MaskShape {
    Plain(WindowKind),
    /// One of the [`READY_SHAPES`], by its identifier. It keeps its proportions: only its height
    /// is read.
    Free(&'static str),
}

use MaskShape::{Free, Plain};

/// A ready mask: whose it is, its shape, inverted or not, and its place (x, y, width, height,
/// softness).
type ReadyMask = (&'static str, MaskShape, bool, [f32; 5]);

/// A ready mask ([`PRESET_MASKS`], [`EFFECT_MASKS`]) as a window.
fn ready_window((_, shape, invert, [x, y, width, height, soft]): &ReadyMask) -> Window {
    let kind = match shape {
        Plain(kind) => kind,
        Free(id) => {
            let shape = READY_SHAPES.iter().find(|s| s.id == *id).expect("a ready shape");
            let mut window = Window { invert: *invert, ..Window::ready(shape, *height) };
            let placed = WindowShape { x: *x, y: *y, soft: *soft, ..window.shape.value_at(Time::ZERO) };
            window.shape = rveg_core::Envelope::constant(placed);
            return window;
        }
    };
    let shape = WindowShape { x: *x, y: *y, width: *width, height: *height, soft: *soft, ..Window::new(*kind).shape.value_at(Time::ZERO) };
    Window { invert: *invert, shape: rveg_core::Envelope::constant(shape), ..Window::new(*kind) }
}

/// The sections an effect's settings are folded in: the parameter each starts with and its
/// heading (most effects have none).
pub fn sections(plugin: &str) -> &'static [(&'static str, &'static str)] {
    match plugin {
        "rveg.title" => crate::title::SECTIONS,
        crate::flare::ID => crate::flare::SECTIONS,
        _ => &[],
    }
}

/// What a setting of an effect does, where its name is not enough.
pub fn tip(plugin: &str, param: &str) -> Option<&'static str> {
    Some(match (plugin, param) {
        ("rveg.mask", "edge") => n_("The edge settles on the outline of the subject, up to this far from the shape: draw it roughly around, then raise this. 0: the edge as drawn"),
        ("rveg.mask", "outside") => n_("How much of the picture stays visible around the shape"),
        ("rveg.title", "highlight_at") => n_("How far through the letters the highlight is: with keyframes, each word lights up when it is said. 0: it goes evenly through the clip"),
        (crate::flare::ID, _) => return crate::flare::tip(param),
        (crate::flare::ELEMENT, _) => return crate::flare::element_tip(param),
        (crate::transition::FLARE_ID, "travel") => n_("How far the light goes across the picture during the transition, in % of its width; below zero, from right to left"),
        (crate::transition::FLARE_ID, "burn") => n_("How much the light floods the whole picture at the cut, which it hides"),
        ("rveg.mask", "view") => n_("Matte: what is kept in white, to check the edge"),
        _ => return None,
    })
}

/// Whether an effect is no longer offered: another one does better, it only renders the projects
/// that have it.
pub fn retired(plugin: &str) -> bool {
    plugin == crate::flare::FORMER
}

/// The effect `info` with its default values, ready to be added to a chain: with its mask if
/// it works on an area ([`EFFECT_MASKS`]: a patch covers what is inside it).
pub fn ready_plugin(info: &'static PluginInfo) -> PluginRef {
    let mut plugin = PluginRef::with_defaults(info);
    if info.id == "rveg.title" {
        plugin.params.insert("text".to_owned(), ParamValue::Text(rveg_core::i18n::tr(n_("Your title")).to_owned()));
    }
    if info.id == crate::flare::ID {
        plugin.params = crate::flare::LOOKS[0].values();
    }
    if let Some(m) = EFFECT_MASKS.iter().find(|m| m.0 == info.id) {
        plugin.mask = vec![ready_window(m)];
    }
    plugin
}

/// The effects that work on an area of their own, and the mask they come with (as
/// [`PRESET_MASKS`]).
const EFFECT_MASKS: &[ReadyMask] = &[
    ("rveg.patch", Plain(WindowKind::Ellipse), false, [0.0, 0.0, 0.25, 0.25, 0.04]),
    ("rveg.mask", Plain(WindowKind::Ellipse), false, [0.0, 0.0, 0.8, 0.8, 0.0]),
];

/// The presets that work on an area: their first effect gets this mask (a window, inverted or
/// not: x, y, width, height, softness), placed then in the preview.
const PRESET_MASKS: &[ReadyMask] = &[
    ("fxpreset.blur_face", Plain(WindowKind::Ellipse), false, [0.0, -0.08, 0.3, 0.4, 0.06]),
    ("fxpreset.pixelate_face", Plain(WindowKind::Ellipse), false, [0.0, -0.08, 0.3, 0.4, 0.0]),
    ("fxpreset.blur_background", Plain(WindowKind::Ellipse), true, [0.0, 0.0, 0.55, 0.8, 0.3]),
    ("fxpreset.spotlight", Plain(WindowKind::Ellipse), true, [0.0, 0.0, 0.7, 0.75, 0.4]),
    ("fxpreset.dramatic_sky", Plain(WindowKind::Gradient), false, [0.0, -0.1, 0.6, 0.6, 0.5]),
    ("fxpreset.remove_logo", Plain(WindowKind::Rectangle), false, [0.68, -0.36, 0.26, 0.14, 0.02]),
    ("fxpreset.remove_spot", Plain(WindowKind::Ellipse), false, [0.0, 0.0, 0.08, 0.08, 0.02]),
    ("fxpreset.erase_object", Plain(WindowKind::Ellipse), false, [0.0, 0.05, 0.3, 0.5, 0.05]),
    ("fxpreset.heart_cutout", Free("heart"), false, [0.0, 0.0, 0.0, 0.85, 0.0]),
    ("fxpreset.star_cutout", Free("star"), false, [0.0, 0.02, 0.0, 0.95, 0.0]),
    ("fxpreset.slanted_cutout", Free("slant"), false, [0.0, 0.0, 0.0, 1.02, 0.0]),
    ("fxpreset.soft_oval", Plain(WindowKind::Ellipse), false, [0.0, 0.0, 1.3, 0.8, 0.3]),
    ("fxpreset.round_sticker", Plain(WindowKind::Ellipse), false, [0.0, 0.0, 0.75, 0.75, 0.0]),
];

/// Built-in presets.
pub const FX_PRESETS: &[FxPreset] = &[
    // One effect.
    FxPreset { id: "fxpreset.warm", name: n_("Warm"), chain: &[("rveg.color_corrector", &[("tint", Color([1.0, 0.92, 0.8, 1.0])), ("saturation", Float(1.1))])] },
    FxPreset { id: "fxpreset.cool", name: n_("Cool"), chain: &[("rveg.color_corrector", &[("tint", Color([0.84, 0.93, 1.0, 1.0]))])] },
    FxPreset { id: "fxpreset.vivid", name: n_("Vivid"), chain: &[("rveg.color_corrector", &[("saturation", Float(1.45)), ("gamma", Float(1.05))])] },
    FxPreset { id: "fxpreset.soft_focus", name: n_("Soft focus"), chain: &[("rveg.gaussian_blur", &[("radius", Float(12.0)), ("mix", Float(45.0))])] },
    FxPreset { id: "fxpreset.crisp", name: n_("Crisp detail"), chain: &[("rveg.sharpen", &[("amount", Float(2.0)), ("radius", Float(1.2))])] },
    FxPreset { id: "fxpreset.strong_glow", name: n_("Strong glow"), chain: &[("rveg.glow", &[("threshold", Float(0.55)), ("intensity", Float(1.4)), ("radius", Float(45.0))])] },
    FxPreset { id: "fxpreset.subtle_vignette", name: n_("Subtle vignette"), chain: &[("rveg.vignette", &[("amount", Float(0.35)), ("radius", Float(0.85)), ("softness", Float(0.9))])] },
    FxPreset { id: "fxpreset.censor", name: n_("Censor"), chain: &[("rveg.pixelate", &[("size", Float(28.0))])] },
    FxPreset { id: "fxpreset.pixelate_face", name: n_("Pixelate a face"), chain: &[("rveg.pixelate", &[("size", Float(18.0))])] },
    FxPreset { id: "fxpreset.blur_face", name: n_("Blur a face"), chain: &[("rveg.gaussian_blur", &[("radius", Float(28.0))])] },
    FxPreset { id: "fxpreset.blur_background", name: n_("Blur the background"), chain: &[("rveg.gaussian_blur", &[("radius", Float(14.0))])] },
    FxPreset { id: "fxpreset.spotlight", name: n_("Spotlight"), chain: &[("rveg.brightness_contrast", &[("brightness", Float(-0.45)), ("contrast", Float(0.1))])] },
    FxPreset { id: "fxpreset.dramatic_sky", name: n_("Dramatic sky"), chain: &[("rveg.color_corrector", &[("saturation", Float(1.35)), ("gamma", Float(0.75)), ("tint", Color([0.9, 0.95, 1.0, 1.0]))])] },
    FxPreset { id: "fxpreset.handheld", name: n_("Handheld camera"), chain: &[("rveg.shake", &[("amplitude", Float(5.0)), ("rotation", Float(0.8)), ("frequency", Float(1.5))])] },
    FxPreset { id: "fxpreset.earthquake", name: n_("Earthquake"), chain: &[("rveg.shake", &[("amplitude", Float(28.0)), ("rotation", Float(3.0)), ("frequency", Float(14.0))])] },
    FxPreset { id: "fxpreset.film_shutter", name: n_("Film camera blur"), chain: &[("rveg.motion_blur", &[("strength", Float(50.0))])] },
    FxPreset { id: "fxpreset.extreme_blur", name: n_("Extreme motion blur"), chain: &[("rveg.motion_blur", &[("strength", Float(250.0))])] },
    FxPreset { id: "fxpreset.whip_pan", name: n_("Whip pan"), chain: &[("rveg.directional_blur", &[("length", Float(140.0))])] },
    FxPreset { id: "fxpreset.fast_spin", name: n_("Fast spin"), chain: &[("rveg.radial_blur", &[("angle", Float(35.0))])] },
    FxPreset { id: "fxpreset.punch_in", name: n_("Punch-in blur"), chain: &[("rveg.zoom_blur", &[("amount", Float(45.0))])] },
    FxPreset { id: "fxpreset.defocus", name: n_("Out of focus"), chain: &[("rveg.lens_blur", &[("radius", Float(18.0)), ("highlights", Float(3.0)), ("threshold", Float(0.75))])] },
    FxPreset {
        id: "fxpreset.hexagon_bokeh",
        name: n_("Hexagon bokeh"),
        chain: &[("rveg.lens_blur", &[("radius", Float(26.0)), ("shape", Choice(2)), ("rotation", Float(15.0)), ("highlights", Float(5.0)), ("threshold", Float(0.7))])],
    },
    FxPreset {
        id: "fxpreset.halation",
        name: n_("Halation"),
        chain: &[("rveg.bloom", &[("threshold", Float(0.6)), ("knee", Float(0.5)), ("radius", Float(24.0)), ("spread", Float(0.5)), ("intensity", Float(1.6)), ("tint", Color([1.0, 0.3, 0.15, 1.0]))])],
    },
    FxPreset { id: "fxpreset.dream_glow", name: n_("Dream glow"), chain: &[("rveg.bloom", &[("threshold", Float(0.45)), ("radius", Float(40.0)), ("spread", Float(0.85)), ("intensity", Float(1.3))])] },
    FxPreset { id: "fxpreset.god_rays", name: n_("God rays"), chain: &[("rveg.fx_light_rays", &[("length", Float(70.0)), ("threshold", Float(0.6)), ("intensity", Float(1.6))])] },
    FxPreset { id: "fxpreset.lens_fringe", name: n_("Lens fringe"), chain: &[("rveg.chromatic_aberration", &[("amount", Float(4.0))])] },
    FxPreset { id: "fxpreset.rgb_split", name: n_("RGB split"), chain: &[("rveg.chromatic_aberration", &[("amount", Float(16.0)), ("mode", Choice(1))])] },
    FxPreset { id: "fxpreset.fisheye", name: n_("Fisheye"), chain: &[("rveg.lens_distortion", &[("amount", Float(100.0))])] },
    FxPreset { id: "fxpreset.whirlpool", name: n_("Whirlpool"), chain: &[("rveg.twirl", &[("angle", Float(540.0)), ("radius", Float(80.0))])] },
    FxPreset { id: "fxpreset.magnifier", name: n_("Bubble"), chain: &[("rveg.bulge", &[("amount", Float(90.0)), ("radius", Float(30.0))])] },
    FxPreset { id: "fxpreset.pinch", name: n_("Pinch"), chain: &[("rveg.bulge", &[("amount", Float(-80.0)), ("radius", Float(60.0))])] },
    FxPreset { id: "fxpreset.heat_haze", name: n_("Heat haze"), chain: &[("rveg.wave", &[("amplitude", Float(3.0)), ("wavelength", Float(40.0)), ("speed", Float(2.0))])] },
    FxPreset {
        id: "fxpreset.water_drop",
        name: n_("Water drop"),
        chain: &[("rveg.wave", &[("shape", Choice(1)), ("amplitude", Float(6.0)), ("wavelength", Float(60.0)), ("speed", Float(1.5))])],
    },
    FxPreset { id: "fxpreset.reflection", name: n_("Reflection"), chain: &[("rveg.mirror", &[("angle", Float(90.0))])] },
    FxPreset { id: "fxpreset.mandala", name: n_("Mandala"), chain: &[("rveg.fx_kaleidoscope", &[("segments", Float(8.0))])] },
    FxPreset { id: "fxpreset.fine_grain", name: n_("Fine grain"), chain: &[("rveg.film_grain", &[("amount", Float(0.18)), ("size", Float(1.0))])] },
    FxPreset { id: "fxpreset.coarse_grain", name: n_("Coarse grain"), chain: &[("rveg.film_grain", &[("amount", Float(0.45)), ("size", Float(2.5))])] },
    FxPreset {
        id: "fxpreset.heavy_glitch",
        name: n_("Heavy glitch"),
        chain: &[("rveg.fx_glitch", &[("amount", Float(1.0)), ("block", Float(90.0)), ("split", Float(30.0)), ("rate", Float(12.0))])],
    },
    FxPreset {
        id: "fxpreset.subtle_glitch",
        name: n_("Subtle glitch"),
        chain: &[("rveg.fx_glitch", &[("amount", Float(0.25)), ("block", Float(30.0)), ("split", Float(6.0)), ("rate", Float(4.0))])],
    },
    FxPreset { id: "fxpreset.comic_book", name: n_("Comic book"), chain: &[("rveg.cartoon", &[("levels", Float(5.0)), ("outlines", Float(1.0)), ("width", Float(2.0))])] },
    FxPreset {
        id: "fxpreset.neon_outlines",
        name: n_("Neon outlines"),
        chain: &[("rveg.find_edges", &[("strength", Float(4.0))]), ("rveg.glow", &[("threshold", Float(0.2)), ("intensity", Float(1.2)), ("radius", Float(20.0))])],
    },
    FxPreset { id: "fxpreset.pencil_sketch", name: n_("Pencil sketch"), chain: &[("rveg.find_edges", &[("look", Choice(1)), ("strength", Float(2.0))])] },
    FxPreset { id: "fxpreset.blue_screen", name: n_("Blue screen"), chain: &[("rveg.chroma_key", &[("key", Color([0.15, 0.3, 0.75, 1.0]))])] },
    FxPreset {
        id: "fxpreset.clean_key",
        name: n_("Clean key"),
        chain: &[("rveg.chroma_key", &[("spill", Float(0.8)), ("shrink", Float(1.0)), ("soften", Float(1.5))])],
    },
    FxPreset { id: "fxpreset.remove_black", name: n_("Remove black"), chain: &[("rveg.luma_key", &[("amount", Float(0.08)), ("softness", Float(0.25))])] },
    FxPreset { id: "fxpreset.remove_white", name: n_("Remove white"), chain: &[("rveg.luma_key", &[("remove", Choice(1)), ("amount", Float(0.08)), ("softness", Float(0.2))])] },
    FxPreset { id: "fxpreset.rounded_corners", name: n_("Rounded corners"), chain: &[("rveg.crop", &[("radius", Float(12.0))])] },
    FxPreset { id: "fxpreset.capsule", name: n_("Capsule"), chain: &[("rveg.crop", &[("radius", Float(50.0))])] },
    // Bars of a 2.39:1 picture in a 16:9 frame.
    FxPreset { id: "fxpreset.cinema_bars", name: n_("Cinema bars"), chain: &[("rveg.crop", &[("top", Float(12.8)), ("bottom", Float(12.8)), ("radius", Float(0.0))])] },
    FxPreset { id: "fxpreset.soft_edges", name: n_("Soft edges"), chain: &[("rveg.crop", &[("radius", Float(0.0)), ("feather", Float(60.0))])] },
    FxPreset { id: "fxpreset.heart_cutout", name: n_("Heart cut-out"), chain: &[("rveg.mask", &[])] },
    FxPreset { id: "fxpreset.star_cutout", name: n_("Star cut-out"), chain: &[("rveg.mask", &[])] },
    FxPreset { id: "fxpreset.slanted_cutout", name: n_("Slanted cut-out"), chain: &[("rveg.mask", &[])] },
    FxPreset { id: "fxpreset.soft_oval", name: n_("Soft oval"), chain: &[("rveg.mask", &[])] },
    // A circle with a white border and a shadow.
    FxPreset {
        id: "fxpreset.round_sticker",
        name: n_("Round sticker"),
        chain: &[("rveg.mask", &[]), ("rveg.stroke", &[("width", Float(10.0))]), ("rveg.drop_shadow", &[("distance", Float(12.0)), ("softness", Float(50.0)), ("opacity", Float(50.0))])],
    },
    FxPreset { id: "fxpreset.soft_shadow", name: n_("Soft shadow"), chain: &[("rveg.drop_shadow", &[("distance", Float(24.0)), ("softness", Float(90.0)), ("opacity", Float(55.0))])] },
    FxPreset { id: "fxpreset.hard_shadow", name: n_("Hard shadow"), chain: &[("rveg.drop_shadow", &[("distance", Float(20.0)), ("softness", Float(0.0)), ("opacity", Float(85.0))])] },
    FxPreset { id: "fxpreset.white_outline", name: n_("White outline"), chain: &[("rveg.stroke", &[("width", Float(12.0))])] },
    FxPreset {
        id: "fxpreset.outer_glow",
        name: n_("Outer glow"),
        chain: &[("rveg.stroke", &[("color", Color([0.35, 0.85, 1.0, 1.0])), ("width", Float(10.0)), ("softness", Float(30.0))])],
    },
    FxPreset { id: "fxpreset.strong_light_wrap", name: n_("Strong light wrap"), chain: &[("rveg.light_wrap", &[("width", Float(60.0)), ("strength", Float(90.0))])] },
    FxPreset { id: "fxpreset.clear_glass", name: n_("Clear glass"), chain: &[("rveg.frosted_glass", &[("blur", Float(6.0)), ("tint", Float(5.0)), ("haze", Float(4.0))])] },
    // Creative color.
    FxPreset { id: "fxpreset.psychedelic", name: n_("Psychedelic"), chain: &[("rveg.hue_saturation", &[("hue", Float(150.0)), ("saturation", Float(170.0))])] },
    FxPreset { id: "fxpreset.muted_colors", name: n_("Muted colors"), chain: &[("rveg.hue_saturation", &[("saturation", Float(55.0))])] },
    FxPreset { id: "fxpreset.faded_blacks", name: n_("Faded blacks"), chain: &[("rveg.levels", &[("out_black", Float(0.12)), ("out_white", Float(0.94))])] },
    FxPreset { id: "fxpreset.crushed_blacks", name: n_("Crushed blacks"), chain: &[("rveg.levels", &[("in_black", Float(0.1)), ("gamma", Float(0.9))])] },
    FxPreset { id: "fxpreset.bright_and_airy", name: n_("Bright and airy"), chain: &[("rveg.levels", &[("gamma", Float(1.4)), ("out_black", Float(0.04))])] },
    FxPreset {
        id: "fxpreset.swap_red_blue",
        name: n_("Swap red and blue"),
        chain: &[("rveg.channel_mixer", &[("rr", Float(0.0)), ("rb", Float(100.0)), ("bb", Float(0.0)), ("br", Float(100.0))])],
    },
    FxPreset {
        id: "fxpreset.false_color_infrared",
        name: n_("False color infrared"),
        chain: &[("rveg.channel_mixer", &[("rr", Float(0.0)), ("rg", Float(100.0)), ("gg", Float(0.0)), ("gr", Float(100.0))])],
    },
    FxPreset { id: "fxpreset.warming_filter", name: n_("Warming filter"), chain: &[("rveg.photo_filter", &[("density", Float(40.0))])] },
    FxPreset { id: "fxpreset.cooling_filter", name: n_("Cooling filter"), chain: &[("rveg.photo_filter", &[("filter", Choice(2)), ("density", Float(40.0))])] },
    FxPreset { id: "fxpreset.thermal_camera", name: n_("Thermal camera"), chain: &[("rveg.gradient_map", &[("palette", Choice(1))])] },
    FxPreset { id: "fxpreset.night_vision", name: n_("Night vision"), chain: &[("rveg.gradient_map", &[("palette", Choice(2))])] },
    FxPreset { id: "fxpreset.infrared", name: n_("Infrared"), chain: &[("rveg.gradient_map", &[("palette", Choice(3))])] },
    FxPreset {
        id: "fxpreset.pink_blue_duotone",
        name: n_("Pink and blue duotone"),
        chain: &[("rveg.gradient_map", &[("shadows", Color([0.1, 0.12, 0.5, 1.0])), ("midtones", Color([0.78, 0.3, 0.62, 1.0])), ("highlights", Color([1.0, 0.72, 0.82, 1.0]))])],
    },
    FxPreset { id: "fxpreset.gold_tone", name: n_("Gold tone"), chain: &[("rveg.gradient_map", &[("palette", Choice(7))])] },
    FxPreset { id: "fxpreset.keep_reds", name: n_("Keep the reds"), chain: &[("rveg.keep_color", &[("color", Color([0.9, 0.1, 0.1, 1.0]))])] },
    FxPreset { id: "fxpreset.keep_greens", name: n_("Keep the greens"), chain: &[("rveg.keep_color", &[("color", Color([0.2, 0.6, 0.15, 1.0])), ("tolerance", Float(40.0))])] },
    FxPreset {
        id: "fxpreset.autumn_foliage",
        name: n_("Autumn foliage"),
        chain: &[("rveg.change_color", &[("from", Color([0.2, 0.6, 0.15, 1.0])), ("to", Color([0.95, 0.45, 0.08, 1.0])), ("tolerance", Float(50.0))])],
    },
    // Enhance.
    FxPreset { id: "fxpreset.light_denoise", name: n_("Light noise reduction"), chain: &[("rveg.noise_reduction", &[("strength", Float(30.0)), ("color", Float(50.0))])] },
    FxPreset {
        id: "fxpreset.strong_denoise",
        name: n_("Strong noise reduction"),
        chain: &[("rveg.noise_reduction", &[("strength", Float(85.0)), ("color", Float(90.0)), ("radius", Float(3.0))])],
    },
    FxPreset { id: "fxpreset.soft_skin", name: n_("Soft skin"), chain: &[("rveg.skin_smoothing", &[("smoothing", Float(40.0)), ("brighten", Float(10.0))])] },
    FxPreset { id: "fxpreset.beauty_glow", name: n_("Beauty glow"), chain: &[("rveg.skin_smoothing", &[("smoothing", Float(70.0)), ("brighten", Float(45.0))])] },
    FxPreset {
        id: "fxpreset.airbrush",
        name: n_("Airbrush"),
        chain: &[("rveg.skin_smoothing", &[("skin_only", Toggle(false)), ("smoothing", Float(55.0)), ("texture", Float(15.0))])],
    },
    FxPreset { id: "fxpreset.strong_clarity", name: n_("Strong clarity"), chain: &[("rveg.clarity", &[("amount", Float(85.0))])] },
    FxPreset { id: "fxpreset.soften", name: n_("Soften"), chain: &[("rveg.clarity", &[("amount", Float(-50.0))])] },
    FxPreset { id: "fxpreset.remove_haze", name: n_("Remove haze"), chain: &[("rveg.dehaze", &[("amount", Float(85.0))])] },
    FxPreset { id: "fxpreset.light_fog", name: n_("Light fog"), chain: &[("rveg.dehaze", &[("amount", Float(-45.0))])] },
    FxPreset { id: "fxpreset.thick_fog", name: n_("Thick fog"), chain: &[("rveg.dehaze", &[("amount", Float(-100.0))])] },
    // Artistic.
    FxPreset { id: "fxpreset.oil_painting", name: n_("Oil painting"), chain: &[("rveg.oil_paint", &[])] },
    FxPreset { id: "fxpreset.impasto", name: n_("Impasto"), chain: &[("rveg.oil_paint", &[("size", Float(9.0)), ("sharpness", Float(80.0)), ("canvas", Float(50.0))])] },
    FxPreset {
        id: "fxpreset.watercolor_wash",
        name: n_("Watercolor wash"),
        chain: &[("rveg.watercolor", &[("bleed", Float(7.0)), ("edges", Float(70.0)), ("wash", Float(45.0))])],
    },
    FxPreset {
        id: "fxpreset.newspaper",
        name: n_("Newspaper"),
        chain: &[("rveg.halftone", &[("size", Float(6.0)), ("ink", Color([0.12, 0.12, 0.13, 1.0])), ("paper", Color([0.9, 0.88, 0.82, 1.0]))])],
    },
    FxPreset { id: "fxpreset.comic_dots", name: n_("Comic dots"), chain: &[("rveg.halftone", &[("inks", Choice(2)), ("size", Float(12.0)), ("angle", Float(15.0))])] },
    FxPreset { id: "fxpreset.magazine_print", name: n_("Magazine print"), chain: &[("rveg.halftone", &[("inks", Choice(1)), ("size", Float(5.0))])] },
    FxPreset {
        id: "fxpreset.old_tv",
        name: n_("Old TV"),
        chain: &[(
            "rveg.retro_screen",
            &[("lines", Float(75.0)), ("spacing", Float(5.0)), ("mask", Choice(2)), ("curvature", Float(70.0)), ("glow", Float(50.0)), ("flicker", Float(45.0))],
        )],
    },
    FxPreset {
        id: "fxpreset.arcade_monitor",
        name: n_("Arcade monitor"),
        chain: &[("rveg.retro_screen", &[("mask_amount", Float(60.0)), ("curvature", Float(25.0)), ("glow", Float(60.0)), ("flicker", Float(0.0))])],
    },
    FxPreset { id: "fxpreset.eight_bit", name: n_("8-bit"), chain: &[("rveg.pixel_art", &[("palette", Choice(5)), ("dither_amount", Float(40.0))])] },
    FxPreset { id: "fxpreset.handheld_game", name: n_("Handheld game"), chain: &[("rveg.pixel_art", &[("size", Float(5.0)), ("palette", Choice(3)), ("dither_amount", Float(70.0))])] },
    FxPreset { id: "fxpreset.one_bit", name: n_("1-bit dither"), chain: &[("rveg.pixel_art", &[("size", Float(2.0)), ("palette", Choice(1)), ("dither_amount", Float(100.0))])] },
    FxPreset { id: "fxpreset.stencil", name: n_("Stencil"), chain: &[("rveg.threshold", &[("softness", Float(2.0))])] },
    FxPreset {
        id: "fxpreset.photocopy",
        name: n_("Photocopy"),
        chain: &[("rveg.threshold", &[("level", Float(45.0)), ("softness", Float(30.0)), ("dark", Color([0.12, 0.12, 0.14, 1.0])), ("light", Color([0.95, 0.94, 0.9, 1.0]))])],
    },
    FxPreset { id: "fxpreset.solarized", name: n_("Solarized"), chain: &[("rveg.solarize", &[])] },
    // Transform.
    FxPreset {
        id: "fxpreset.floating_3d",
        name: n_("Floating in 3D"),
        chain: &[("rveg.transform_3d", &[("scale", Float(80.0)), ("motion", Choice(3)), ("motion_amount", Float(14.0)), ("motion_speed", Float(0.3))])],
    },
    FxPreset {
        id: "fxpreset.swinging",
        name: n_("Swinging"),
        chain: &[("rveg.transform_3d", &[("scale", Float(85.0)), ("motion", Choice(1)), ("motion_amount", Float(25.0)), ("motion_speed", Float(0.5))])],
    },
    FxPreset { id: "fxpreset.spinning_card", name: n_("Spinning card"), chain: &[("rveg.transform_3d", &[("scale", Float(70.0)), ("motion", Choice(2)), ("motion_speed", Float(0.15))])] },
    FxPreset { id: "fxpreset.angled_left", name: n_("Angled left"), chain: &[("rveg.transform_3d", &[("swivel", Float(-28.0)), ("scale", Float(78.0)), ("position_x", Float(-6.0))])] },
    FxPreset { id: "fxpreset.angled_right", name: n_("Angled right"), chain: &[("rveg.transform_3d", &[("swivel", Float(28.0)), ("scale", Float(78.0)), ("position_x", Float(6.0))])] },
    FxPreset {
        id: "fxpreset.lying_flat",
        name: n_("Lying flat"),
        chain: &[("rveg.transform_3d", &[("tilt", Float(58.0)), ("scale", Float(90.0)), ("position_y", Float(12.0)), ("perspective", Float(70.0))])],
    },
    FxPreset { id: "fxpreset.keystone", name: n_("Keystone"), chain: &[("rveg.corner_pin", &[("top_left_x", Float(-38.0)), ("top_right_x", Float(38.0))])] },
    FxPreset { id: "fxpreset.split_screen", name: n_("Split screen"), chain: &[("rveg.video_wall", &[("rows", Float(1.0)), ("gap", Float(0.0))])] },
    FxPreset { id: "fxpreset.split_stacked", name: n_("Split screen, stacked"), chain: &[("rveg.video_wall", &[("columns", Float(1.0)), ("gap", Float(0.0))])] },
    FxPreset { id: "fxpreset.three_columns", name: n_("Three columns"), chain: &[("rveg.video_wall", &[("columns", Float(3.0)), ("rows", Float(1.0)), ("gap", Float(4.0))])] },
    FxPreset { id: "fxpreset.grid_2x2", name: n_("Grid 2 × 2"), chain: &[("rveg.video_wall", &[])] },
    FxPreset { id: "fxpreset.grid_3x3", name: n_("Grid 3 × 3"), chain: &[("rveg.video_wall", &[("columns", Float(3.0)), ("rows", Float(3.0)), ("gap", Float(4.0))])] },
    FxPreset { id: "fxpreset.wall_4x4", name: n_("Video wall 4 × 4"), chain: &[("rveg.video_wall", &[("columns", Float(4.0)), ("rows", Float(4.0)), ("gap", Float(3.0))])] },
    FxPreset { id: "fxpreset.mirror_grid", name: n_("Mirror grid"), chain: &[("rveg.video_wall", &[("gap", Float(0.0)), ("mirror", Choice(3))])] },
    FxPreset {
        id: "fxpreset.delayed_grid",
        name: n_("Delayed grid"),
        chain: &[("rveg.video_wall", &[("columns", Float(3.0)), ("rows", Float(3.0)), ("gap", Float(4.0)), ("delay", Float(0.12))])],
    },
    FxPreset {
        id: "fxpreset.rounded_grid",
        name: n_("Rounded grid"),
        chain: &[("rveg.video_wall", &[("gap", Float(14.0)), ("radius", Float(12.0)), ("gap_color", Color([0.94, 0.93, 0.9, 1.0]))])],
    },
    FxPreset { id: "fxpreset.replicate", name: n_("Replicate"), chain: &[("rveg.tile", &[("size", Float(33.333))])] },
    FxPreset { id: "fxpreset.seamless_wallpaper", name: n_("Seamless wallpaper"), chain: &[("rveg.tile", &[("size", Float(25.0)), ("mirror", Toggle(true))])] },
    FxPreset {
        id: "fxpreset.scrolling_tiles",
        name: n_("Scrolling tiles"),
        chain: &[("rveg.tile", &[("size", Float(33.333)), ("scroll_x", Float(25.0)), ("scroll_y", Float(-12.0)), ("mirror", Toggle(true))])],
    },
    FxPreset { id: "fxpreset.offset_half", name: n_("Offset by half"), chain: &[("rveg.tile", &[("size", Float(100.0)), ("offset_x", Float(50.0)), ("offset_y", Float(50.0))])] },
    FxPreset { id: "fxpreset.spinning_planet", name: n_("Spinning planet"), chain: &[("rveg.little_planet", &[("spin", Float(24.0)), ("zoom", Float(90.0))])] },
    FxPreset { id: "fxpreset.tunnel", name: n_("Tunnel"), chain: &[("rveg.little_planet", &[("mode", Choice(1))])] },
    FxPreset {
        id: "fxpreset.detail_zoom",
        name: n_("Zoom on a detail"),
        chain: &[("rveg.magnifier", &[("size", Float(28.0)), ("zoom", Float(250.0)), ("shape", Choice(1)), ("border", Float(3.0))])],
    },
    FxPreset { id: "fxpreset.upside_down", name: n_("Upside down"), chain: &[("rveg.flip_picture", &[("horizontal", Toggle(false)), ("vertical", Toggle(true))])] },
    // Generate.
    FxPreset {
        id: "fxpreset.sunset_sky",
        name: n_("Sunset sky"),
        chain: &[("rveg.gradient", &[("colors", Float(3.0)), ("color_1", Color([0.18, 0.1, 0.38, 1.0])), ("color_2", Color([0.92, 0.38, 0.5, 1.0])), ("color_3", Color([1.0, 0.72, 0.35, 1.0]))])],
    },
    FxPreset { id: "fxpreset.ocean_depths", name: n_("Ocean depths"), chain: &[("rveg.gradient", &[("color_1", Color([0.25, 0.75, 0.85, 1.0])), ("color_2", Color([0.02, 0.1, 0.3, 1.0]))])] },
    FxPreset {
        id: "fxpreset.pastel_corners",
        name: n_("Pastel corners"),
        chain: &[(
            "rveg.gradient",
            &[("shape", Choice(4)), ("color_1", Color([1.0, 0.75, 0.8, 1.0])), ("color_2", Color([0.75, 0.72, 1.0, 1.0])), ("color_3", Color([0.7, 0.95, 0.85, 1.0])), ("color_4", Color([1.0, 0.86, 0.7, 1.0]))],
        )],
    },
    FxPreset {
        id: "fxpreset.color_wheel",
        name: n_("Color wheel"),
        chain: &[(
            "rveg.gradient",
            &[("shape", Choice(2)), ("start_y", Float(0.0)), ("colors", Float(4.0)), ("color_1", Color([1.0, 0.2, 0.3, 1.0])), ("color_2", Color([0.3, 0.9, 0.4, 1.0])), ("color_3", Color([0.25, 0.4, 1.0, 1.0])), ("color_4", Color([1.0, 0.2, 0.3, 1.0]))],
        )],
    },
    FxPreset {
        id: "fxpreset.graduated_sky",
        name: n_("Graduated sky filter"),
        chain: &[("rveg.gradient", &[("end_y", Float(10.0)), ("color_1", Color([1.0, 0.55, 0.25, 0.9])), ("color_2", Color([1.0, 0.55, 0.25, 0.0])), ("draw", Choice(8))])],
    },
    FxPreset {
        id: "fxpreset.soft_spotlight",
        name: n_("Soft spotlight"),
        chain: &[("rveg.gradient", &[("shape", Choice(1)), ("start_y", Float(0.0)), ("end_y", Float(65.0)), ("color_1", Color([1.0, 0.97, 0.9, 1.0])), ("color_2", Color([0.0, 0.0, 0.0, 1.0])), ("draw", Choice(8))])],
    },
    FxPreset {
        id: "fxpreset.gold_fill",
        name: n_("Gold fill"),
        chain: &[(
            "rveg.gradient",
            &[("colors", Float(3.0)), ("color_1", Color([1.0, 0.92, 0.6, 1.0])), ("color_2", Color([0.8, 0.55, 0.18, 1.0])), ("color_3", Color([1.0, 0.85, 0.45, 1.0])), ("draw", Choice(3))],
        )],
    },
    FxPreset {
        id: "fxpreset.clouds",
        name: n_("Clouds"),
        chain: &[(
            "rveg.fractal_noise",
            &[("size", Float(160.0)), ("complexity", Float(7.0)), ("detail", Float(55.0)), ("contrast", Float(120.0)), ("brightness", Float(5.0)), ("speed", Float(15.0)), ("scroll_x", Float(3.0)), ("color_1", Color([0.3, 0.55, 0.9, 1.0]))],
        )],
    },
    FxPreset {
        id: "fxpreset.drifting_smoke",
        name: n_("Drifting smoke"),
        chain: &[(
            "rveg.fractal_noise",
            &[("kind", Choice(1)), ("size", Float(120.0)), ("contrast", Float(140.0)), ("speed", Float(25.0)), ("scroll_y", Float(-8.0)), ("color_1", Color([0.0, 0.0, 0.0, 0.0])), ("color_2", Color([0.85, 0.85, 0.9, 0.75])), ("draw", Choice(1))],
        )],
    },
    FxPreset {
        id: "fxpreset.marble",
        name: n_("Marble"),
        chain: &[("rveg.fractal_noise", &[("kind", Choice(3)), ("size", Float(140.0)), ("contrast", Float(110.0)), ("speed", Float(0.0)), ("color_1", Color([0.35, 0.33, 0.32, 1.0])), ("color_2", Color([0.94, 0.92, 0.88, 1.0]))])],
    },
    FxPreset {
        id: "fxpreset.water_caustics",
        name: n_("Water caustics"),
        chain: &[(
            "rveg.cells",
            &[
                ("style", Choice(1)),
                ("size", Float(70.0)),
                ("randomness", Float(70.0)),
                ("speed", Float(120.0)),
                ("contrast", Float(400.0)),
                ("brightness", Float(100.0)),
                ("color_1", Color([0.4, 0.8, 1.0, 1.0])),
                ("color_2", Color([0.0, 0.0, 0.0, 1.0])),
                ("draw", Choice(4)),
            ],
        )],
    },
    FxPreset { id: "fxpreset.underwater_wobble", name: n_("Underwater wobble"), chain: &[("rveg.turbulent_displace", &[("amount", Float(12.0)), ("size", Float(150.0)), ("speed", Float(60.0))])] },
    FxPreset { id: "fxpreset.liquid", name: n_("Liquid"), chain: &[("rveg.turbulent_displace", &[("amount", Float(45.0)), ("size", Float(220.0)), ("complexity", Float(3.0)), ("speed", Float(30.0))])] },
    FxPreset {
        id: "fxpreset.graph_paper",
        name: n_("Graph paper"),
        chain: &[("rveg.grid", &[("pattern", Choice(3)), ("size", Float(24.0)), ("thickness", Float(1.0)), ("color", Color([0.35, 0.6, 0.85, 0.9])), ("background", Color([0.97, 0.97, 0.94, 1.0])), ("draw", Choice(0))])],
    },
    FxPreset {
        id: "fxpreset.blueprint",
        name: n_("Blueprint"),
        chain: &[("rveg.grid", &[("pattern", Choice(3)), ("size", Float(30.0)), ("thickness", Float(1.2)), ("color", Color([0.85, 0.92, 1.0, 0.8])), ("background", Color([0.07, 0.27, 0.55, 1.0])), ("draw", Choice(0))])],
    },
    FxPreset {
        id: "fxpreset.polka_dots",
        name: n_("Polka dots"),
        chain: &[("rveg.grid", &[("pattern", Choice(1)), ("size", Float(60.0)), ("thickness", Float(26.0)), ("rotation", Float(45.0)), ("color", Color([1.0, 1.0, 1.0, 1.0])), ("background", Color([0.95, 0.42, 0.55, 1.0])), ("draw", Choice(0))])],
    },
    FxPreset {
        id: "fxpreset.moving_checkerboard",
        name: n_("Moving checkerboard"),
        chain: &[("rveg.grid", &[("pattern", Choice(2)), ("size", Float(60.0)), ("scroll_x", Float(25.0)), ("scroll_y", Float(25.0)), ("color", Color([0.95, 0.95, 0.95, 1.0])), ("background", Color([0.15, 0.15, 0.17, 1.0])), ("draw", Choice(0))])],
    },
    FxPreset { id: "fxpreset.bubbles", name: n_("Bubbles"), chain: &[("rveg.cells", &[("size", Float(110.0)), ("speed", Float(40.0))])] },
    FxPreset {
        id: "fxpreset.ice_crystals",
        name: n_("Ice crystals"),
        chain: &[("rveg.cells", &[("style", Choice(1)), ("size", Float(90.0)), ("speed", Float(10.0)), ("color_1", Color([0.1, 0.2, 0.35, 1.0])), ("color_2", Color([0.85, 0.95, 1.0, 1.0]))])],
    },
    FxPreset { id: "fxpreset.comic_burst", name: n_("Comic burst"), chain: &[("rveg.sunburst", &[("glow", Float(45.0))])] },
    FxPreset {
        id: "fxpreset.retro_rays",
        name: n_("Retro rays"),
        chain: &[("rveg.sunburst", &[("rays", Float(12.0)), ("spin", Float(6.0)), ("glow", Float(0.0)), ("color_1", Color([1.0, 0.93, 0.8, 1.0])), ("color_2", Color([0.86, 0.25, 0.22, 1.0]))])],
    },
    FxPreset {
        id: "fxpreset.hypnotic_spiral",
        name: n_("Hypnotic spiral"),
        chain: &[("rveg.sunburst", &[("rays", Float(8.0)), ("twist", Float(540.0)), ("spin", Float(90.0)), ("glow", Float(0.0)), ("color_1", Color([0.95, 0.95, 0.95, 1.0])), ("color_2", Color([0.05, 0.05, 0.05, 1.0]))])],
    },
    FxPreset { id: "fxpreset.silhouette", name: n_("Silhouette"), chain: &[("rveg.fill", &[("color", Color([0.0, 0.0, 0.0, 1.0]))])] },
    // Animate.
    FxPreset { id: "fxpreset.fade_in", name: n_("Fade in"), chain: &[("rveg.anim_in", &[("kind", Choice(0)), ("duration", Float(0.6)), ("easing", Choice(1))])] },
    FxPreset { id: "fxpreset.rise", name: n_("Rise"), chain: &[("rveg.anim_in", &[("side", Choice(3)), ("strength", Float(8.0)), ("fade", Toggle(true)), ("duration", Float(0.7))])] },
    FxPreset { id: "fxpreset.slide_in_left", name: n_("Slide in from the left"), chain: &[("rveg.anim_in", &[("side", Choice(0))])] },
    FxPreset { id: "fxpreset.slide_in_right", name: n_("Slide in from the right"), chain: &[("rveg.anim_in", &[("side", Choice(1))])] },
    FxPreset { id: "fxpreset.drop_in", name: n_("Drop in"), chain: &[("rveg.anim_in", &[("side", Choice(2)), ("easing", Choice(4)), ("duration", Float(0.9))])] },
    FxPreset { id: "fxpreset.grow", name: n_("Grow"), chain: &[("rveg.anim_in", &[("kind", Choice(2))])] },
    FxPreset { id: "fxpreset.pop_in", name: n_("Pop in"), chain: &[("rveg.anim_in", &[("kind", Choice(2)), ("easing", Choice(3)), ("duration", Float(0.45))])] },
    FxPreset { id: "fxpreset.shrink_into_place", name: n_("Shrink into place"), chain: &[("rveg.anim_in", &[("kind", Choice(2)), ("strength", Float(-60.0)), ("fade", Toggle(true)), ("duration", Float(0.7))])] },
    FxPreset { id: "fxpreset.spin_in", name: n_("Spin in"), chain: &[("rveg.anim_in", &[("kind", Choice(3)), ("duration", Float(0.8))])] },
    FxPreset { id: "fxpreset.swing_in", name: n_("Swing in"), chain: &[("rveg.anim_in", &[("kind", Choice(4)), ("side", Choice(2)), ("easing", Choice(5)), ("duration", Float(1.2))])] },
    FxPreset { id: "fxpreset.flip_in", name: n_("Flip in"), chain: &[("rveg.anim_in", &[("kind", Choice(5)), ("duration", Float(0.6))])] },
    FxPreset { id: "fxpreset.unroll", name: n_("Unroll"), chain: &[("rveg.anim_in", &[("kind", Choice(6)), ("side", Choice(2)), ("duration", Float(0.6))])] },
    FxPreset { id: "fxpreset.wipe_in", name: n_("Wipe in"), chain: &[("rveg.anim_in", &[("kind", Choice(7))])] },
    FxPreset { id: "fxpreset.focus_in", name: n_("Focus in"), chain: &[("rveg.anim_in", &[("kind", Choice(8)), ("fade", Toggle(true)), ("duration", Float(0.8))])] },
    FxPreset { id: "fxpreset.elastic_in", name: n_("Elastic entrance"), chain: &[("rveg.anim_in", &[("side", Choice(1)), ("easing", Choice(5)), ("duration", Float(1.0))])] },
    FxPreset { id: "fxpreset.fade_out", name: n_("Fade out"), chain: &[("rveg.anim_out", &[("kind", Choice(0)), ("duration", Float(0.6)), ("easing", Choice(1))])] },
    FxPreset { id: "fxpreset.sink", name: n_("Sink"), chain: &[("rveg.anim_out", &[("side", Choice(3)), ("strength", Float(8.0)), ("fade", Toggle(true)), ("duration", Float(0.7))])] },
    FxPreset { id: "fxpreset.slide_out_left", name: n_("Slide out to the left"), chain: &[("rveg.anim_out", &[("side", Choice(0))])] },
    FxPreset { id: "fxpreset.slide_out_right", name: n_("Slide out to the right"), chain: &[("rveg.anim_out", &[("side", Choice(1))])] },
    FxPreset { id: "fxpreset.fly_away", name: n_("Fly away"), chain: &[("rveg.anim_out", &[("side", Choice(2)), ("easing", Choice(3)), ("duration", Float(0.6))])] },
    FxPreset { id: "fxpreset.shrink_away", name: n_("Shrink away"), chain: &[("rveg.anim_out", &[("kind", Choice(2))])] },
    FxPreset { id: "fxpreset.burst_out", name: n_("Burst out"), chain: &[("rveg.anim_out", &[("kind", Choice(2)), ("strength", Float(-80.0)), ("fade", Toggle(true)), ("duration", Float(0.5))])] },
    FxPreset { id: "fxpreset.spin_out", name: n_("Spin out"), chain: &[("rveg.anim_out", &[("kind", Choice(3)), ("duration", Float(0.8))])] },
    FxPreset { id: "fxpreset.flip_out", name: n_("Flip out"), chain: &[("rveg.anim_out", &[("kind", Choice(5)), ("side", Choice(1)), ("duration", Float(0.6))])] },
    FxPreset { id: "fxpreset.wipe_out", name: n_("Wipe out"), chain: &[("rveg.anim_out", &[("kind", Choice(7)), ("side", Choice(1))])] },
    FxPreset { id: "fxpreset.blur_out", name: n_("Blur out"), chain: &[("rveg.anim_out", &[("kind", Choice(8)), ("fade", Toggle(true)), ("duration", Float(0.8))])] },
    FxPreset { id: "fxpreset.pulse", name: n_("Pulse"), chain: &[("rveg.anim_loop", &[("kind", Choice(0)), ("cycle", Float(1.2))])] },
    FxPreset { id: "fxpreset.heartbeat", name: n_("Heartbeat"), chain: &[("rveg.anim_loop", &[("kind", Choice(1)), ("cycle", Float(1.1))])] },
    FxPreset { id: "fxpreset.rock", name: n_("Rock"), chain: &[("rveg.anim_loop", &[("kind", Choice(2)), ("cycle", Float(1.6))])] },
    FxPreset { id: "fxpreset.float", name: n_("Float"), chain: &[("rveg.anim_loop", &[("kind", Choice(3)), ("cycle", Float(3.0))])] },
    FxPreset { id: "fxpreset.jitter", name: n_("Jitter"), chain: &[("rveg.anim_loop", &[("kind", Choice(4)), ("cycle", Float(0.8)), ("strength", Float(150.0))])] },
    FxPreset { id: "fxpreset.pendulum", name: n_("Pendulum"), chain: &[("rveg.anim_loop", &[("kind", Choice(5)), ("cycle", Float(2.0))])] },
    FxPreset { id: "fxpreset.endless_spin", name: n_("Endless spin"), chain: &[("rveg.anim_loop", &[("kind", Choice(6)), ("cycle", Float(4.0))])] },
    FxPreset { id: "fxpreset.jelly", name: n_("Jelly"), chain: &[("rveg.anim_loop", &[("kind", Choice(7)), ("cycle", Float(0.8))])] },
    FxPreset { id: "fxpreset.sway_3d", name: n_("Sway in 3D"), chain: &[("rveg.anim_loop", &[("kind", Choice(8)), ("cycle", Float(4.0))])] },
    FxPreset { id: "fxpreset.orbit", name: n_("Orbit"), chain: &[("rveg.anim_loop", &[("kind", Choice(9)), ("cycle", Float(3.0))])] },
    FxPreset { id: "fxpreset.breathe", name: n_("Breathe"), chain: &[("rveg.anim_loop", &[("kind", Choice(0)), ("cycle", Float(8.0)), ("strength", Float(130.0))])] },
    // Titles.
    FxPreset { id: "fxpreset.title_clean", name: n_("Clean title"), chain: &[("rveg.title", &[("text", Text(n_("Your title"))), ("weight", Choice(2)), ("size", Float(11.0)), ("tracking", Float(6.0)), ("shadow", Float(35.0)), ("shadow_distance", Float(3.0)), ("shadow_softness", Float(10.0))])] },
    FxPreset { id: "fxpreset.title_bold", name: n_("Bold title"), chain: &[("rveg.title", &[("text", Text(n_("BIG TITLE"))), ("weight", Choice(8)), ("size", Float(16.0)), ("shadow", Float(50.0)), ("shadow_distance", Float(4.0)), ("shadow_softness", Float(8.0))])] },
    FxPreset { id: "fxpreset.title_outlined", name: n_("Outlined title"), chain: &[("rveg.title", &[("text", Text(n_("OUTLINED"))), ("font", Text("Arial Black")), ("weight", Choice(8)), ("size", Float(14.0)), ("outline", Float(12.0))])] },
    FxPreset { id: "fxpreset.title_hollow", name: n_("Hollow letters"), chain: &[("rveg.title", &[("text", Text(n_("HOLLOW"))), ("weight", Choice(8)), ("size", Float(18.0)), ("color", Color([1.0, 1.0, 1.0, 0.0])), ("outline", Float(4.0)), ("outline_color", Color([1.0, 1.0, 1.0, 1.0]))])] },
    FxPreset {
        id: "fxpreset.title_neon",
        name: n_("Neon"),
        chain: &[("rveg.title", &[("text", Text(n_("Neon"))), ("weight", Choice(2)), ("size", Float(17.0)), ("color", Color([1.0, 0.86, 0.97, 1.0])), ("glow", Float(95.0)), ("glow_size", Float(30.0)), ("glow_color", Color([1.0, 0.15, 0.7, 1.0]))])],
    },
    FxPreset {
        id: "fxpreset.caption_box",
        name: n_("Caption on a box"),
        chain: &[("rveg.title", &[("text", Text(n_("Your caption here"))), ("size", Float(6.0)), ("center_y", Float(36.0)), ("box", Color([0.0, 0.0, 0.0, 0.65])), ("box_margin", Float(45.0)), ("box_round", Float(30.0))])],
    },
    FxPreset { id: "fxpreset.subtitle", name: n_("Subtitle"), chain: &[("rveg.title", &[("text", Text(n_("A line of dialogue"))), ("size", Float(5.5)), ("center_y", Float(40.0)), ("outline", Float(8.0))])] },
    FxPreset {
        id: "fxpreset.lower_third",
        name: n_("Lower third"),
        chain: &[(
            "rveg.title",
            &[("text", Text(n_("First Last\nJob title"))), ("align", Choice(0)), ("center_x", Float(-27.0)), ("center_y", Float(30.0)), ("size", Float(6.5)), ("box", Color([0.07, 0.36, 0.86, 0.92])), ("box_margin", Float(40.0)), ("box_round", Float(18.0))],
        )],
    },
    FxPreset { id: "fxpreset.title_cinematic", name: n_("Cinematic"), chain: &[("rveg.title", &[("text", Text(n_("CINEMATIC"))), ("weight", Choice(2)), ("size", Float(7.0)), ("tracking", Float(60.0)), ("color", Color([1.0, 0.95, 0.86, 1.0]))])] },
    FxPreset { id: "fxpreset.title_meme", name: n_("Meme"), chain: &[("rveg.title", &[("text", Text(n_("TOP TEXT"))), ("font", Text("Impact")), ("weight", Choice(3)), ("size", Float(13.0)), ("center_y", Float(-36.0)), ("outline", Float(9.0))])] },
    FxPreset {
        id: "fxpreset.title_typewriter",
        name: n_("Typewriter"),
        chain: &[(
            "rveg.title",
            &[
                ("text", Text(n_("Typed words"))),
                ("font", Text("Courier New")),
                ("weight", Choice(3)),
                ("size", Float(7.0)),
                ("color", Color([0.12, 0.12, 0.12, 1.0])),
                ("box", Color([0.96, 0.94, 0.88, 1.0])),
                ("box_round", Float(6.0)),
                ("anim_in", Choice(1)),
                ("in_duration", Float(1.5)),
                ("cursor", Toggle(true)),
            ],
        )],
    },
    FxPreset { id: "fxpreset.title_handwritten", name: n_("Handwritten"), chain: &[("rveg.title", &[("text", Text(n_("A handwritten note"))), ("font", Text("Segoe Script")), ("weight", Choice(3)), ("size", Float(9.0)), ("shadow", Float(40.0))])] },
    FxPreset {
        id: "fxpreset.title_retro",
        name: n_("Retro shadow"),
        chain: &[(
            "rveg.title",
            &[("text", Text(n_("RETRO"))), ("weight", Choice(8)), ("size", Float(16.0)), ("color", Color([1.0, 0.82, 0.25, 1.0])), ("shadow", Float(100.0)), ("shadow_distance", Float(9.0)), ("shadow_softness", Float(0.0)), ("shadow_color", Color([0.86, 0.2, 0.36, 1.0]))],
        )],
    },
    FxPreset {
        id: "fxpreset.title_sticker",
        name: n_("Sticker text"),
        chain: &[(
            "rveg.title",
            &[("text", Text(n_("WOW!"))), ("weight", Choice(8)), ("size", Float(15.0)), ("angle", Float(-6.0)), ("color", Color([1.0, 0.84, 0.1, 1.0])), ("outline", Float(14.0)), ("outline_color", Color([1.0, 1.0, 1.0, 1.0])), ("shadow", Float(55.0)), ("shadow_distance", Float(6.0)), ("shadow_softness", Float(4.0))],
        )],
    },
    FxPreset { id: "fxpreset.title_elegant", name: n_("Elegant serif"), chain: &[("rveg.title", &[("text", Text(n_("An elegant title"))), ("font", Text("Georgia")), ("weight", Choice(3)), ("italic", Toggle(true)), ("size", Float(10.0)), ("shadow", Float(30.0))])] },
    FxPreset { id: "fxpreset.title_behind", name: n_("Title behind the subject"), chain: &[("rveg.title", &[("text", Text(n_("BEHIND"))), ("weight", Choice(8)), ("size", Float(30.0)), ("draw", Choice(2))])] },
    // Animated titles: letters, words or lines that come in, go out, keep moving or light up.
    FxPreset {
        id: "fxpreset.title_fade_letters",
        name: n_("Letters fade in"),
        chain: &[("rveg.title", &[("text", Text(n_("Letter by letter"))), ("weight", Choice(2)), ("size", Float(10.0)), ("anim_in", Choice(2)), ("in_duration", Float(1.5)), ("anim_out", Choice(2)), ("out_duration", Float(0.8)), ("shadow", Float(30.0))])],
    },
    FxPreset {
        id: "fxpreset.title_rising_words",
        name: n_("Rising words"),
        chain: &[("rveg.title", &[("text", Text(n_("Words rise into place"))), ("size", Float(9.0)), ("anim_in", Choice(3)), ("anim_by", Choice(1)), ("in_duration", Float(1.2)), ("anim_out", Choice(3)), ("shadow", Float(35.0))])],
    },
    FxPreset {
        id: "fxpreset.title_pop_letters",
        name: n_("Pop-up letters"),
        chain: &[(
            "rveg.title",
            &[("text", Text(n_("POP UP"))), ("weight", Choice(8)), ("size", Float(16.0)), ("color", Color([1.0, 0.84, 0.1, 1.0])), ("outline", Float(10.0)), ("anim_in", Choice(5)), ("in_duration", Float(0.9)), ("anim_overlap", Float(50.0)), ("anim_out", Choice(5)), ("out_duration", Float(0.5))],
        )],
    },
    FxPreset {
        id: "fxpreset.title_slam",
        name: n_("Slam"),
        chain: &[(
            "rveg.title",
            &[("text", Text(n_("BOOM"))), ("font", Text("Impact")), ("weight", Choice(3)), ("size", Float(24.0)), ("anim_in", Choice(6)), ("anim_by", Choice(1)), ("in_duration", Float(0.35)), ("shadow", Float(70.0)), ("shadow_distance", Float(4.0)), ("shadow_softness", Float(10.0))],
        )],
    },
    FxPreset {
        id: "fxpreset.title_spin_letters",
        name: n_("Spinning letters"),
        chain: &[("rveg.title", &[("text", Text(n_("Spin around"))), ("weight", Choice(6)), ("size", Float(11.0)), ("anim_in", Choice(7)), ("in_duration", Float(1.2)), ("anim_out", Choice(7)), ("out_duration", Float(0.8))])],
    },
    FxPreset {
        id: "fxpreset.title_drop_letters",
        name: n_("Falling letters"),
        chain: &[("rveg.title", &[("text", Text(n_("Drop in"))), ("weight", Choice(8)), ("size", Float(15.0)), ("anim_in", Choice(4)), ("in_duration", Float(1.4)), ("anim_out", Choice(4)), ("out_duration", Float(1.0)), ("shadow", Float(40.0))])],
    },
    FxPreset {
        id: "fxpreset.title_together",
        name: n_("Letters come together"),
        chain: &[("rveg.title", &[("text", Text(n_("TOGETHER"))), ("weight", Choice(2)), ("size", Float(9.0)), ("tracking", Float(40.0)), ("anim_in", Choice(8)), ("in_duration", Float(1.6)), ("anim_overlap", Float(100.0)), ("anim_out", Choice(8)), ("out_duration", Float(1.0))])],
    },
    FxPreset {
        id: "fxpreset.title_decode",
        name: n_("Decode"),
        chain: &[(
            "rveg.title",
            &[
                ("text", Text(n_("ACCESS GRANTED"))),
                ("font", Text("Consolas")),
                ("weight", Choice(6)),
                ("size", Float(9.0)),
                ("color", Color([0.45, 1.0, 0.55, 1.0])),
                ("glow", Float(45.0)),
                ("glow_color", Color([0.2, 1.0, 0.35, 1.0])),
                ("anim_in", Choice(9)),
                ("in_duration", Float(1.6)),
                ("anim_overlap", Float(80.0)),
            ],
        )],
    },
    FxPreset {
        id: "fxpreset.title_terminal",
        name: n_("Terminal"),
        chain: &[(
            "rveg.title",
            &[("text", Text(n_("> hello, world"))), ("font", Text("Consolas")), ("weight", Choice(3)), ("size", Float(7.0)), ("align", Choice(0)), ("color", Color([0.6, 1.0, 0.6, 1.0])), ("anim_in", Choice(1)), ("in_duration", Float(1.8)), ("cursor", Toggle(true)), ("box", Color([0.02, 0.05, 0.03, 0.85])), ("box_round", Float(10.0))],
        )],
    },
    FxPreset { id: "fxpreset.title_wave", name: n_("Wavy text"), chain: &[("rveg.title", &[("text", Text(n_("Making waves"))), ("weight", Choice(6)), ("size", Float(12.0)), ("color", Color([0.55, 0.9, 1.0, 1.0])), ("letters_loop", Choice(1)), ("shadow", Float(35.0))])] },
    FxPreset {
        id: "fxpreset.title_bounce",
        name: n_("Bouncing letters"),
        chain: &[("rveg.title", &[("text", Text(n_("Boing boing"))), ("weight", Choice(8)), ("size", Float(13.0)), ("color", Color([1.0, 0.5, 0.75, 1.0])), ("outline", Float(8.0)), ("outline_color", Color([1.0, 1.0, 1.0, 1.0])), ("letters_loop", Choice(2))])],
    },
    FxPreset {
        id: "fxpreset.title_shaky",
        name: n_("Shaky text"),
        chain: &[("rveg.title", &[("text", Text(n_("SCARY"))), ("font", Text("Impact")), ("weight", Choice(3)), ("size", Float(18.0)), ("color", Color([0.85, 0.08, 0.08, 1.0])), ("letters_loop", Choice(3)), ("loop_amount", Float(140.0)), ("glow", Float(35.0)), ("glow_color", Color([0.0, 0.0, 0.0, 1.0]))])],
    },
    FxPreset {
        id: "fxpreset.title_flicker",
        name: n_("Flickering neon"),
        chain: &[(
            "rveg.title",
            &[("text", Text(n_("OPEN LATE"))), ("weight", Choice(2)), ("size", Float(14.0)), ("color", Color([0.85, 0.97, 1.0, 1.0])), ("glow", Float(95.0)), ("glow_size", Float(30.0)), ("glow_color", Color([0.1, 0.7, 1.0, 1.0])), ("letters_loop", Choice(4))],
        )],
    },
    FxPreset {
        id: "fxpreset.title_karaoke",
        name: n_("Karaoke"),
        chain: &[("rveg.title", &[("text", Text(n_("Sing along with every word"))), ("weight", Choice(6)), ("size", Float(6.5)), ("center_y", Float(36.0)), ("outline", Float(10.0)), ("highlight", Choice(2)), ("highlight_color", Color([0.25, 0.85, 1.0, 1.0]))])],
    },
    FxPreset {
        id: "fxpreset.title_word_captions",
        name: n_("Word-by-word captions"),
        chain: &[(
            "rveg.title",
            &[("text", Text(n_("EVERY WORD LIGHTS UP"))), ("weight", Choice(8)), ("size", Float(8.0)), ("center_y", Float(28.0)), ("outline", Float(12.0)), ("highlight", Choice(1)), ("highlight_color", Color([0.45, 1.0, 0.2, 1.0])), ("anim_in", Choice(5)), ("anim_by", Choice(1)), ("in_duration", Float(0.6))],
        )],
    },
    FxPreset {
        id: "fxpreset.caption_punchy",
        name: n_("Punchy captions"),
        chain: &[(
            "rveg.title",
            &[("text", Text(n_("DID YOU SEE THAT?"))), ("font", Text("Arial Black")), ("weight", Choice(8)), ("size", Float(8.0)), ("center_y", Float(24.0)), ("outline", Float(16.0)), ("shadow", Float(80.0)), ("shadow_distance", Float(7.0)), ("shadow_softness", Float(2.0)), ("highlight", Choice(1)), ("highlight_color", Color([1.0, 0.82, 0.1, 1.0])), ("anim_in", Choice(6)), ("anim_by", Choice(2)), ("in_duration", Float(0.25))],
        )],
    },
    FxPreset {
        id: "fxpreset.caption_highlighter",
        name: n_("Highlighter captions"),
        chain: &[("rveg.title", &[("text", Text(n_("Remember this part"))), ("weight", Choice(7)), ("size", Float(6.0)), ("center_y", Float(34.0)), ("color", Color([0.08, 0.08, 0.1, 1.0])), ("box", Color([1.0, 0.86, 0.2, 1.0])), ("box_margin", Float(38.0)), ("box_round", Float(22.0)), ("highlight", Choice(1)), ("highlight_color", Color([0.8, 0.1, 0.12, 1.0]))])],
    },
    FxPreset {
        id: "fxpreset.caption_neon",
        name: n_("Neon captions"),
        chain: &[("rveg.title", &[("text", Text(n_("The night is young"))), ("weight", Choice(6)), ("size", Float(7.0)), ("center_y", Float(32.0)), ("color", Color([1.0, 0.9, 0.98, 1.0])), ("outline", Float(3.0)), ("outline_color", Color([0.35, 0.02, 0.3, 1.0])), ("glow", Float(90.0)), ("glow_size", Float(32.0)), ("glow_color", Color([1.0, 0.12, 0.7, 1.0])), ("highlight", Choice(3)), ("highlight_color", Color([0.45, 0.95, 1.0, 1.0]))])],
    },
    FxPreset {
        id: "fxpreset.caption_quiet",
        name: n_("Quiet captions"),
        chain: &[("rveg.title", &[("text", Text(n_("Said in a low voice"))), ("weight", Choice(3)), ("size", Float(4.6)), ("center_y", Float(41.0)), ("color", Color([0.97, 0.96, 0.93, 1.0])), ("shadow", Float(85.0)), ("shadow_distance", Float(3.0)), ("shadow_softness", Float(14.0)), ("anim_in", Choice(2)), ("anim_by", Choice(2)), ("in_duration", Float(0.2)), ("anim_out", Choice(2)), ("out_duration", Float(0.2))])],
    },
    FxPreset {
        id: "fxpreset.title_credits",
        name: n_("End credits"),
        chain: &[("rveg.title", &[("text", Text(n_("Directed by\nYour Name\n\nMusic by\nSomeone Else\n\nThank you for watching"))), ("size", Float(5.0)), ("leading", Float(130.0)), ("roll", Choice(1)), ("shadow", Float(40.0))])],
    },
    FxPreset {
        id: "fxpreset.title_crawl",
        name: n_("News crawl"),
        chain: &[(
            "rveg.title",
            &[("text", Text(n_("Breaking news: this ticker crosses the screen over its clip"))), ("weight", Choice(6)), ("size", Float(5.0)), ("center_y", Float(42.0)), ("roll", Choice(2)), ("box", Color([0.72, 0.06, 0.08, 0.95])), ("box_margin", Float(50.0)), ("box_round", Float(0.0))],
        )],
    },
    // Repair.
    FxPreset { id: "fxpreset.timelapse_flicker", name: n_("Time-lapse flicker"), chain: &[("rveg.deflicker", &[("frames", Float(6.0)), ("area", Choice(1))])] },
    FxPreset { id: "fxpreset.flickering_lights", name: n_("Flickering lights"), chain: &[("rveg.deflicker", &[("frames", Float(2.0))])] },
    FxPreset { id: "fxpreset.film_flicker", name: n_("Old film flicker"), chain: &[("rveg.deflicker", &[("frames", Float(3.0)), ("strength", Float(80.0))])] },
    FxPreset { id: "fxpreset.film_dust", name: n_("Film dust"), chain: &[("rveg.dust", &[("sensitivity", Float(65.0)), ("pixels", Toggle(false))])] },
    FxPreset { id: "fxpreset.dead_pixels", name: n_("Dead pixels"), chain: &[("rveg.dust", &[("sensitivity", Float(35.0))])] },
    FxPreset { id: "fxpreset.find_dust", name: n_("Find the dust"), chain: &[("rveg.dust", &[("show", Toggle(true))])] },
    FxPreset { id: "fxpreset.gentle_temporal_nr", name: n_("Gentle cleanup across frames"), chain: &[("rveg.temporal_nr", &[("frames", Float(1.0)), ("strength", Float(30.0))])] },
    FxPreset { id: "fxpreset.low_light_frames", name: n_("Low light across frames"), chain: &[("rveg.temporal_nr", &[("frames", Float(2.0)), ("strength", Float(60.0))])] },
    FxPreset { id: "fxpreset.strong_temporal_nr", name: n_("Strong temporal noise reduction"), chain: &[("rveg.temporal_nr", &[("frames", Float(3.0)), ("strength", Float(85.0))])] },
    FxPreset { id: "fxpreset.remove_logo", name: n_("Remove a logo"), chain: &[("rveg.patch", &[("source_x", Float(0.0)), ("source_y", Float(18.0))])] },
    FxPreset { id: "fxpreset.remove_spot", name: n_("Remove a spot"), chain: &[("rveg.patch", &[("mode", Choice(1))])] },
    FxPreset { id: "fxpreset.erase_object", name: n_("Erase an object"), chain: &[("rveg.patch", &[("source_x", Float(40.0))])] },
    // Particles and light.
    FxPreset { id: "fxpreset.gentle_snow", name: n_("Gentle snow"), chain: &[("rveg.particles", &[("amount", Float(35.0)), ("size", Float(80.0)), ("speed", Float(70.0))])] },
    FxPreset {
        id: "fxpreset.blizzard",
        name: n_("Blizzard"),
        chain: &[("rveg.particles", &[("amount", Float(100.0)), ("size", Float(120.0)), ("speed", Float(260.0)), ("wind", Float(35.0)), ("depth", Float(80.0))])],
    },
    FxPreset { id: "fxpreset.heavy_rain", name: n_("Heavy rain"), chain: &[("rveg.particles", &[("kind", Choice(1)), ("amount", Float(100.0)), ("speed", Float(130.0)), ("wind", Float(10.0))])] },
    FxPreset { id: "fxpreset.glitter", name: n_("Glitter"), chain: &[("rveg.particles", &[("kind", Choice(2)), ("amount", Float(90.0)), ("size", Float(120.0)), ("variety", Float(25.0))])] },
    FxPreset { id: "fxpreset.confetti_shower", name: n_("Confetti shower"), chain: &[("rveg.particles", &[("kind", Choice(3)), ("amount", Float(80.0))])] },
    FxPreset { id: "fxpreset.floating_dust", name: n_("Floating dust"), chain: &[("rveg.particles", &[("kind", Choice(4)), ("amount", Float(70.0))])] },
    FxPreset {
        id: "fxpreset.dreamy_bokeh",
        name: n_("Dreamy bokeh"),
        chain: &[("rveg.particles", &[("kind", Choice(5)), ("amount", Float(80.0)), ("size", Float(140.0)), ("variety", Float(60.0)), ("opacity", Float(70.0))])],
    },
    FxPreset { id: "fxpreset.firefly_night", name: n_("Firefly night"), chain: &[("rveg.particles", &[("kind", Choice(6)), ("amount", Float(70.0))])] },
    FxPreset { id: "fxpreset.golden_leak", name: n_("Golden light leak"), chain: &[("rveg.fx_light_leak", &[("style", Choice(1)), ("intensity", Float(80.0))])] },
    FxPreset { id: "fxpreset.rainbow_leak", name: n_("Rainbow leak"), chain: &[("rveg.fx_light_leak", &[("style", Choice(4)), ("side", Choice(4))])] },
    FxPreset { id: "fxpreset.film_burn", name: n_("Film burn"), chain: &[("rveg.fx_light_leak", &[("style", Choice(5)), ("intensity", Float(110.0)), ("size", Float(140.0))])] },
    // Time.
    FxPreset {
        id: "fxpreset.light_trails",
        name: n_("Light trails"),
        chain: &[("rveg.echo", &[("count", Float(10.0)), ("delay", Float(0.03)), ("intensity", Float(55.0)), ("decay", Float(75.0)), ("mode", Choice(1))])],
    },
    FxPreset {
        id: "fxpreset.ghost_trail",
        name: n_("Ghost trail"),
        chain: &[("rveg.echo", &[("count", Float(5.0)), ("delay", Float(0.12)), ("intensity", Float(60.0)), ("decay", Float(60.0)), ("mode", Choice(2))])],
    },
    FxPreset { id: "fxpreset.stop_motion", name: n_("Stop motion"), chain: &[("rveg.choppy", &[("rate", Float(6.0))])] },
    FxPreset {
        id: "fxpreset.club_strobe",
        name: n_("Club strobe"),
        chain: &[("rveg.strobe_light", &[("period", Float(0.15)), ("duration", Float(30.0)), ("strength", Float(90.0)), ("chance", Float(30.0))])],
    },
    // Styles.
    FxPreset {
        id: "fxpreset.frosted_glass_panel",
        name: n_("Frosted glass panel"),
        chain: &[
            ("rveg.crop", &[("left", Float(18.0)), ("right", Float(18.0)), ("top", Float(22.0)), ("bottom", Float(22.0)), ("radius", Float(10.0))]),
            ("rveg.frosted_glass", &[("blur", Float(40.0)), ("tint", Float(12.0)), ("haze", Float(14.0))]),
            ("rveg.stroke", &[("color", Color([1.0, 1.0, 1.0, 0.35])), ("width", Float(2.0)), ("softness", Float(0.0))]),
            ("rveg.drop_shadow", &[("distance", Float(14.0)), ("softness", Float(60.0)), ("opacity", Float(40.0))]),
        ],
    },
    FxPreset {
        id: "fxpreset.winter_wonderland",
        name: n_("Winter wonderland"),
        chain: &[
            ("rveg.color_corrector", &[("saturation", Float(0.85)), ("tint", Color([0.85, 0.92, 1.0, 1.0]))]),
            ("rveg.particles", &[("kind", Choice(5)), ("amount", Float(40.0)), ("opacity", Float(40.0))]),
            ("rveg.particles", &[("amount", Float(60.0))]),
        ],
    },
    FxPreset {
        id: "fxpreset.party",
        name: n_("Party"),
        chain: &[
            ("rveg.fx_light_leak", &[("style", Choice(4)), ("side", Choice(4)), ("intensity", Float(45.0))]),
            ("rveg.particles", &[("kind", Choice(2)), ("amount", Float(70.0)), ("variety", Float(50.0))]),
            ("rveg.particles", &[("kind", Choice(3)), ("amount", Float(70.0))]),
        ],
    },
    FxPreset {
        id: "fxpreset.golden_hour",
        name: n_("Golden hour"),
        chain: &[
            ("rveg.color_corrector", &[("tint", Color([1.0, 0.9, 0.75, 1.0])), ("saturation", Float(1.1))]),
            ("rveg.fx_light_leak", &[("style", Choice(1)), ("intensity", Float(75.0))]),
            ("rveg.particles", &[("kind", Choice(4)), ("amount", Float(60.0))]),
        ],
    },
    FxPreset {
        id: "fxpreset.portrait_retouch",
        name: n_("Portrait retouch"),
        chain: &[
            ("rveg.skin_smoothing", &[("smoothing", Float(55.0)), ("brighten", Float(20.0))]),
            ("rveg.color_corrector", &[("tint", Color([1.0, 0.96, 0.92, 1.0])), ("saturation", Float(1.05))]),
            ("rveg.vignette", &[("amount", Float(0.25))]),
        ],
    },
    FxPreset {
        id: "fxpreset.landscape_pop",
        name: n_("Landscape pop"),
        chain: &[
            ("rveg.dehaze", &[("amount", Float(35.0))]),
            ("rveg.clarity", &[("amount", Float(50.0))]),
            ("rveg.hue_saturation", &[("saturation", Float(115.0))]),
        ],
    },
    FxPreset {
        id: "fxpreset.low_light_cleanup",
        name: n_("Low-light cleanup"),
        chain: &[
            ("rveg.noise_reduction", &[("strength", Float(85.0)), ("color", Float(90.0)), ("radius", Float(3.0))]),
            ("rveg.levels", &[("gamma", Float(1.3))]),
            ("rveg.clarity", &[("amount", Float(20.0))]),
        ],
    },
    FxPreset {
        id: "fxpreset.misty_morning",
        name: n_("Misty morning"),
        chain: &[
            ("rveg.dehaze", &[("amount", Float(-60.0))]),
            ("rveg.photo_filter", &[("filter", Choice(3)), ("density", Float(20.0))]),
            ("rveg.levels", &[("out_black", Float(0.06))]),
        ],
    },
    FxPreset {
        id: "fxpreset.retro_arcade",
        name: n_("Retro arcade"),
        chain: &[
            ("rveg.pixel_art", &[("size", Float(4.0)), ("palette", Choice(5)), ("dither_amount", Float(30.0))]),
            ("rveg.retro_screen", &[("lines", Float(50.0)), ("curvature", Float(20.0)), ("glow", Float(55.0)), ("flicker", Float(0.0))]),
        ],
    },
    FxPreset {
        id: "fxpreset.comic_print",
        name: n_("Comic print"),
        chain: &[
            ("rveg.cartoon", &[("levels", Float(5.0)), ("outlines", Float(0.9))]),
            ("rveg.halftone", &[("inks", Choice(1)), ("size", Float(5.0)), ("mix", Float(45.0))]),
        ],
    },
    FxPreset {
        id: "fxpreset.old_master",
        name: n_("Old master"),
        chain: &[
            ("rveg.oil_paint", &[("size", Float(6.0)), ("canvas", Float(40.0))]),
            ("rveg.photo_filter", &[("density", Float(30.0))]),
            ("rveg.vignette", &[("amount", Float(0.45))]),
        ],
    },
    FxPreset {
        id: "fxpreset.security_monitor",
        name: n_("Security monitor"),
        chain: &[
            ("rveg.black_white", &[]),
            ("rveg.retro_screen", &[("mask", Choice(0)), ("lines", Float(45.0)), ("curvature", Float(40.0)), ("glow", Float(30.0)), ("flicker", Float(35.0))]),
            ("rveg.film_grain", &[("amount", Float(0.4))]),
        ],
    },
    FxPreset {
        id: "fxpreset.photo_card",
        name: n_("Photo card"),
        chain: &[
            ("rveg.transform_3d", &[("scale", Float(74.0)), ("motion", Choice(3)), ("motion_amount", Float(10.0)), ("motion_speed", Float(0.25))]),
            ("rveg.stroke", &[("width", Float(10.0))]),
            ("rveg.drop_shadow", &[("opacity", Float(55.0)), ("distance", Float(18.0)), ("softness", Float(30.0))]),
        ],
    },
    FxPreset {
        id: "fxpreset.tv_wall",
        name: n_("TV wall"),
        chain: &[
            ("rveg.retro_screen", &[("lines", Float(70.0)), ("spacing", Float(9.0)), ("curvature", Float(60.0)), ("glow", Float(40.0))]),
            ("rveg.video_wall", &[("columns", Float(3.0)), ("rows", Float(3.0)), ("gap", Float(6.0)), ("radius", Float(6.0))]),
        ],
    },
    FxPreset {
        id: "fxpreset.comic_strip",
        name: n_("Comic strip"),
        chain: &[
            ("rveg.cartoon", &[]),
            ("rveg.video_wall", &[("columns", Float(3.0)), ("rows", Float(1.0)), ("gap", Float(12.0)), ("gap_color", Color([0.97, 0.96, 0.92, 1.0])), ("delay", Float(0.4))]),
        ],
    },
    FxPreset {
        id: "fxpreset.dream_planet",
        name: n_("Dream planet"),
        chain: &[("rveg.little_planet", &[("spin", Float(12.0))]), ("rveg.glow", &[("threshold", Float(0.6)), ("intensity", Float(0.8)), ("radius", Float(30.0))])],
    },
    FxPreset {
        id: "fxpreset.red_accent",
        name: n_("Red accent"),
        chain: &[
            ("rveg.keep_color", &[("color", Color([0.9, 0.1, 0.1, 1.0])), ("tolerance", Float(20.0))]),
            ("rveg.brightness_contrast", &[("contrast", Float(0.35))]),
            ("rveg.film_grain", &[("amount", Float(0.2))]),
            ("rveg.vignette", &[("amount", Float(0.5)), ("radius", Float(0.7))]),
        ],
    },
    FxPreset {
        id: "fxpreset.heat_vision",
        name: n_("Heat vision"),
        chain: &[
            ("rveg.gaussian_blur", &[("radius", Float(3.0))]),
            ("rveg.gradient_map", &[("palette", Choice(1))]),
            ("rveg.vignette", &[("amount", Float(0.4))]),
        ],
    },
    FxPreset {
        id: "fxpreset.night_vision_goggles",
        name: n_("Night vision goggles"),
        chain: &[
            ("rveg.levels", &[("gamma", Float(1.6))]),
            ("rveg.gradient_map", &[("palette", Choice(2))]),
            ("rveg.film_grain", &[("amount", Float(0.35))]),
            ("rveg.vignette", &[("amount", Float(0.8)), ("radius", Float(0.6)), ("softness", Float(0.4))]),
        ],
    },
    FxPreset {
        id: "fxpreset.faded_summer",
        name: n_("Faded summer"),
        chain: &[
            ("rveg.photo_filter", &[("filter", Choice(1)), ("density", Float(30.0))]),
            ("rveg.levels", &[("out_black", Float(0.08))]),
            ("rveg.hue_saturation", &[("saturation", Float(85.0))]),
        ],
    },
    FxPreset {
        id: "fxpreset.dance_floor",
        name: n_("Dance floor"),
        chain: &[
            ("rveg.choppy", &[("rate", Float(12.0))]),
            ("rveg.echo", &[("count", Float(4.0)), ("delay", Float(0.08)), ("intensity", Float(70.0)), ("decay", Float(60.0)), ("mode", Choice(1))]),
            ("rveg.strobe_light", &[("period", Float(0.5)), ("duration", Float(15.0)), ("strength", Float(70.0)), ("chance", Float(20.0))]),
        ],
    },
    FxPreset {
        id: "fxpreset.green_screen_composite",
        name: n_("Green screen composite"),
        chain: &[
            ("rveg.chroma_key", &[("spill", Float(0.8)), ("shrink", Float(1.0)), ("soften", Float(1.5))]),
            ("rveg.light_wrap", &[("width", Float(24.0)), ("strength", Float(50.0))]),
        ],
    },
    FxPreset {
        id: "fxpreset.old_photo",
        name: n_("Old photo"),
        chain: &[
            ("rveg.sepia", &[("amount", Float(0.9))]),
            ("rveg.brightness_contrast", &[("contrast", Float(-0.12)), ("brightness", Float(0.02))]),
            ("rveg.vignette", &[("amount", Float(0.55)), ("radius", Float(0.7)), ("softness", Float(0.7))]),
        ],
    },
    FxPreset {
        id: "fxpreset.film_noir",
        name: n_("Film noir"),
        chain: &[
            ("rveg.black_white", &[]),
            ("rveg.brightness_contrast", &[("contrast", Float(0.35)), ("brightness", Float(-0.03))]),
            ("rveg.vignette", &[("amount", Float(0.6)), ("radius", Float(0.65)), ("softness", Float(0.6))]),
        ],
    },
    FxPreset {
        id: "fxpreset.dreamy",
        name: n_("Dreamy"),
        chain: &[
            ("rveg.glow", &[("threshold", Float(0.45)), ("intensity", Float(0.7)), ("radius", Float(30.0))]),
            ("rveg.gaussian_blur", &[("radius", Float(6.0)), ("mix", Float(35.0))]),
            ("rveg.color_corrector", &[("saturation", Float(0.9))]),
        ],
    },
    FxPreset {
        id: "fxpreset.faded_film",
        name: n_("Faded film"),
        chain: &[
            ("rveg.brightness_contrast", &[("contrast", Float(-0.2))]),
            ("rveg.color_corrector", &[("saturation", Float(0.75)), ("offset", Float(0.04)), ("tint", Color([1.0, 0.97, 0.9, 1.0]))]),
            ("rveg.vignette", &[("amount", Float(0.25))]),
        ],
    },
    FxPreset {
        id: "fxpreset.punchy",
        name: n_("Punchy"),
        chain: &[
            ("rveg.color_corrector", &[("saturation", Float(1.3))]),
            ("rveg.brightness_contrast", &[("contrast", Float(0.18))]),
            ("rveg.sharpen", &[("amount", Float(0.6)), ("radius", Float(1.5))]),
        ],
    },
    FxPreset {
        id: "fxpreset.miniature",
        name: n_("Miniature"),
        chain: &[
            ("rveg.tilt_shift", &[("radius", Float(32.0)), ("band", Float(12.0)), ("feather", Float(22.0))]),
            ("rveg.color_corrector", &[("saturation", Float(1.5))]),
            ("rveg.brightness_contrast", &[("contrast", Float(0.15))]),
        ],
    },
    FxPreset {
        id: "fxpreset.old_film",
        name: n_("Old film"),
        chain: &[
            ("rveg.sepia", &[("amount", Float(0.85))]),
            ("rveg.film_damage", &[("scratches", Float(0.7)), ("dust", Float(0.6)), ("flicker", Float(0.5)), ("weave", Float(2.0))]),
            ("rveg.film_grain", &[("amount", Float(0.4)), ("size", Float(2.0))]),
            ("rveg.vignette", &[("amount", Float(0.5))]),
        ],
    },
    FxPreset {
        id: "fxpreset.silent_movie",
        name: n_("Silent movie"),
        chain: &[
            ("rveg.black_white", &[]),
            ("rveg.brightness_contrast", &[("contrast", Float(0.25))]),
            ("rveg.film_damage", &[("scratches", Float(0.9)), ("dust", Float(0.8)), ("flicker", Float(0.8)), ("weave", Float(3.0))]),
            ("rveg.film_grain", &[("amount", Float(0.5)), ("size", Float(2.0))]),
            ("rveg.vignette", &[("amount", Float(0.6))]),
        ],
    },
    FxPreset {
        id: "fxpreset.home_video",
        name: n_("Home video"),
        chain: &[
            ("rveg.vhs", &[("amount", Float(0.7)), ("bleed", Float(8.0)), ("noise", Float(0.35)), ("tracking", Float(0.25))]),
            ("rveg.sharpen", &[("amount", Float(0.8)), ("radius", Float(2.0))]),
            ("rveg.color_corrector", &[("saturation", Float(1.15))]),
        ],
    },
    FxPreset {
        id: "fxpreset.underwater",
        name: n_("Underwater"),
        chain: &[
            ("rveg.wave", &[("amplitude", Float(8.0)), ("wavelength", Float(260.0)), ("speed", Float(0.4))]),
            ("rveg.color_corrector", &[("saturation", Float(0.8)), ("tint", Color([0.7, 0.9, 1.0, 1.0]))]),
            ("rveg.gaussian_blur", &[("radius", Float(3.0)), ("mix", Float(50.0))]),
        ],
    },
    FxPreset {
        id: "fxpreset.pop_art",
        name: n_("Pop art"),
        chain: &[("rveg.posterize", &[("levels", Float(4.0))]), ("rveg.color_corrector", &[("saturation", Float(1.6))])],
    },
    FxPreset {
        id: "fxpreset.floating_card",
        name: n_("Floating card"),
        chain: &[("rveg.crop", &[("radius", Float(6.0))]), ("rveg.drop_shadow", &[("distance", Float(18.0)), ("softness", Float(70.0)), ("opacity", Float(55.0))])],
    },
    FxPreset {
        id: "fxpreset.sticker",
        name: n_("Sticker"),
        chain: &[("rveg.stroke", &[("width", Float(14.0))]), ("rveg.drop_shadow", &[("distance", Float(8.0)), ("softness", Float(24.0)), ("opacity", Float(45.0))])],
    },
    FxPreset {
        id: "fxpreset.bleach_bypass",
        name: n_("Bleach bypass"),
        chain: &[("rveg.black_white", &[("amount", Float(0.55))]), ("rveg.brightness_contrast", &[("contrast", Float(0.3))])],
    },
    FxPreset {
        id: "fxpreset.day_for_night",
        name: n_("Day for night"),
        chain: &[
            ("rveg.color_corrector", &[("gain", Float(0.55)), ("saturation", Float(0.6)), ("gamma", Float(0.85)), ("tint", Color([0.7, 0.82, 1.0, 1.0]))]),
            ("rveg.brightness_contrast", &[("contrast", Float(0.1))]),
            ("rveg.vignette", &[("amount", Float(0.45))]),
        ],
    },
    FxPreset {
        id: "fxpreset.synthwave_floor",
        name: n_("Synthwave floor"),
        chain: &[
            ("rveg.grid", &[("size", Float(70.0)), ("thickness", Float(3.0)), ("scroll_y", Float(60.0)), ("color", Color([1.0, 0.25, 0.8, 1.0])), ("background", Color([0.06, 0.02, 0.15, 1.0])), ("draw", Choice(0))]),
            ("rveg.transform_3d", &[("tilt", Float(72.0)), ("scale", Float(260.0)), ("position_y", Float(22.0)), ("perspective", Float(80.0))]),
            ("rveg.gradient", &[("end_y", Float(0.0)), ("colors", Float(3.0)), ("color_1", Color([0.05, 0.02, 0.15, 1.0])), ("color_2", Color([0.55, 0.1, 0.55, 1.0])), ("color_3", Color([1.0, 0.45, 0.35, 1.0])), ("draw", Choice(2))]),
            ("rveg.glow", &[("threshold", Float(0.5)), ("intensity", Float(1.0)), ("radius", Float(18.0))]),
        ],
    },
    FxPreset {
        id: "fxpreset.stained_glass",
        name: n_("Stained glass"),
        chain: &[
            ("rveg.cells", &[("style", Choice(3)), ("size", Float(70.0)), ("speed", Float(0.0)), ("color_1", Color([0.9, 0.3, 0.2, 1.0])), ("color_2", Color([0.2, 0.5, 0.95, 1.0])), ("draw", Choice(7))]),
            ("rveg.cells", &[("style", Choice(2)), ("size", Float(70.0)), ("speed", Float(0.0)), ("thickness", Float(4.0)), ("color_1", Color([0.0, 0.0, 0.0, 0.0])), ("color_2", Color([0.05, 0.05, 0.05, 1.0])), ("draw", Choice(1))]),
        ],
    },
    FxPreset {
        id: "fxpreset.gold_title",
        name: n_("Gold title"),
        chain: &[
            ("rveg.gradient", &[("colors", Float(3.0)), ("color_1", Color([1.0, 0.92, 0.6, 1.0])), ("color_2", Color([0.8, 0.55, 0.18, 1.0])), ("color_3", Color([1.0, 0.85, 0.45, 1.0])), ("draw", Choice(3))]),
            ("rveg.drop_shadow", &[("opacity", Float(60.0)), ("distance", Float(6.0)), ("softness", Float(20.0))]),
        ],
    },
    FxPreset {
        id: "fxpreset.haunted_fog",
        name: n_("Haunted fog"),
        chain: &[
            ("rveg.hue_saturation", &[("saturation", Float(35.0)), ("lightness", Float(-10.0))]),
            ("rveg.fractal_noise", &[("kind", Choice(1)), ("size", Float(140.0)), ("contrast", Float(130.0)), ("speed", Float(20.0)), ("scroll_x", Float(6.0)), ("color_1", Color([0.0, 0.0, 0.0, 0.0])), ("color_2", Color([0.8, 0.85, 0.9, 0.6])), ("draw", Choice(1))]),
            ("rveg.vignette", &[("amount", Float(0.6))]),
        ],
    },
    FxPreset {
        id: "fxpreset.carousel",
        name: n_("Carousel"),
        chain: &[("rveg.anim_in", &[("side", Choice(1)), ("duration", Float(0.6))]), ("rveg.anim_out", &[("side", Choice(0)), ("easing", Choice(1)), ("duration", Float(0.6))])],
    },
    FxPreset {
        id: "fxpreset.card_flip",
        name: n_("Card flip"),
        chain: &[("rveg.anim_in", &[("kind", Choice(5)), ("easing", Choice(3)), ("duration", Float(0.7))]), ("rveg.anim_out", &[("kind", Choice(5)), ("side", Choice(1)), ("duration", Float(0.5))])],
    },
    FxPreset {
        id: "fxpreset.gentle_slideshow",
        name: n_("Gentle slideshow"),
        chain: &[
            ("rveg.anim_loop", &[("kind", Choice(0)), ("cycle", Float(12.0)), ("strength", Float(150.0)), ("motion_blur", Float(0.0))]),
            ("rveg.anim_in", &[("kind", Choice(0)), ("duration", Float(0.8)), ("easing", Choice(1))]),
            ("rveg.anim_out", &[("kind", Choice(0)), ("duration", Float(0.8)), ("easing", Choice(1))]),
        ],
    },
    FxPreset {
        id: "fxpreset.bouncy_title",
        name: n_("Bouncy title"),
        chain: &[
            ("rveg.anim_loop", &[("kind", Choice(7)), ("cycle", Float(1.4)), ("strength", Float(50.0))]),
            ("rveg.anim_in", &[("side", Choice(2)), ("easing", Choice(4)), ("duration", Float(0.9))]),
            ("rveg.anim_out", &[("kind", Choice(2)), ("easing", Choice(3)), ("duration", Float(0.4))]),
        ],
    },
    FxPreset {
        id: "fxpreset.film_restoration",
        name: n_("Film restoration"),
        chain: &[
            ("rveg.dust", &[("sensitivity", Float(60.0)), ("pixels", Toggle(false))]),
            ("rveg.deflicker", &[("frames", Float(3.0)), ("strength", Float(80.0))]),
            ("rveg.temporal_nr", &[("frames", Float(2.0)), ("strength", Float(40.0))]),
            ("rveg.sharpen", &[("amount", Float(0.5)), ("radius", Float(1.5))]),
        ],
    },
    FxPreset {
        id: "fxpreset.night_rescue",
        name: n_("Night video rescue"),
        chain: &[
            ("rveg.temporal_nr", &[("frames", Float(3.0)), ("strength", Float(70.0))]),
            ("rveg.noise_reduction", &[("strength", Float(35.0))]),
            ("rveg.clarity", &[("amount", Float(15.0))]),
        ],
    },
    FxPreset {
        id: "fxpreset.timelapse_finish",
        name: n_("Time-lapse finish"),
        chain: &[
            ("rveg.deflicker", &[("frames", Float(6.0)), ("area", Choice(1))]),
            ("rveg.dust", &[("sensitivity", Float(45.0))]),
            ("rveg.clarity", &[("amount", Float(20.0))]),
        ],
    },
    // Title styles.
    FxPreset {
        id: "fxpreset.title_gold",
        name: n_("Gold letters"),
        chain: &[
            ("rveg.title", &[("text", Text(n_("GOLDEN"))), ("weight", Choice(8)), ("size", Float(17.0)), ("shadow", Float(45.0)), ("shadow_distance", Float(3.0)), ("shadow_softness", Float(6.0))]),
            ("rveg.gradient", &[("start_y", Float(-8.0)), ("end_y", Float(8.0)), ("colors", Float(3.0)), ("color_1", Color([1.0, 0.94, 0.62, 1.0])), ("color_2", Color([0.78, 0.52, 0.16, 1.0])), ("color_3", Color([1.0, 0.86, 0.45, 1.0])), ("draw", Choice(3))]),
        ],
    },
    FxPreset {
        id: "fxpreset.title_slides_in",
        name: n_("Title that slides in"),
        chain: &[
            ("rveg.title", &[("text", Text(n_("Your title"))), ("weight", Choice(5)), ("size", Float(11.0)), ("shadow", Float(40.0)), ("shadow_softness", Float(10.0))]),
            ("rveg.anim_in", &[("side", Choice(0)), ("easing", Choice(1))]),
            ("rveg.anim_out", &[("kind", Choice(0))]),
        ],
    },
    FxPreset {
        id: "fxpreset.pop_caption",
        name: n_("Pop-up caption"),
        chain: &[
            ("rveg.title", &[("text", Text(n_("Your caption here"))), ("weight", Choice(6)), ("size", Float(6.5)), ("center_y", Float(34.0)), ("box", Color([1.0, 1.0, 1.0, 1.0])), ("color", Color([0.08, 0.08, 0.1, 1.0])), ("box_margin", Float(45.0)), ("box_round", Float(60.0))]),
            ("rveg.anim_in", &[("kind", Choice(2)), ("easing", Choice(3)), ("duration", Float(0.4))]),
            ("rveg.anim_out", &[("kind", Choice(2)), ("duration", Float(0.3))]),
        ],
    },
    FxPreset {
        id: "fxpreset.neon_sign",
        name: n_("Neon sign"),
        chain: &[
            ("rveg.title", &[("text", Text(n_("OPEN"))), ("weight", Choice(2)), ("size", Float(20.0)), ("color", Color([0.85, 1.0, 1.0, 1.0])), ("glow", Float(100.0)), ("glow_size", Float(35.0)), ("glow_color", Color([0.1, 0.8, 1.0, 1.0]))]),
            ("rveg.anim_loop", &[("kind", Choice(1)), ("cycle", Float(2.0)), ("strength", Float(40.0))]),
        ],
    },
    FxPreset {
        id: "fxpreset.bouncy_sticker",
        name: n_("Bouncy sticker"),
        chain: &[
            ("rveg.title", &[("text", Text(n_("WOW!"))), ("weight", Choice(8)), ("size", Float(15.0)), ("angle", Float(-6.0)), ("color", Color([1.0, 0.84, 0.1, 1.0])), ("outline", Float(14.0)), ("outline_color", Color([1.0, 1.0, 1.0, 1.0])), ("shadow", Float(55.0)), ("shadow_distance", Float(6.0)), ("shadow_softness", Float(4.0))]),
            ("rveg.anim_in", &[("kind", Choice(2)), ("easing", Choice(4)), ("duration", Float(0.6))]),
            ("rveg.anim_loop", &[("kind", Choice(2)), ("cycle", Float(1.2)), ("strength", Float(60.0))]),
        ],
    },
];

fn mix3(a: [f32; 3], b: [f32; 3], t: f32) -> [f32; 3] {
    [a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t, a[2] + (b[2] - a[2]) * t]
}

fn luma3(c: [f32; 3]) -> f32 {
    0.2126 * c[0] + 0.7152 * c[1] + 0.0722 * c[2]
}

macro_rules! plugin {
    ($name:ident, $id:literal, $label:expr, $cat:expr, [$($spec:expr),* $(,)?]) => {
        #[derive(Debug, Clone, Copy)]
        pub struct $name;
        impl $name {
            pub const INFO: PluginInfo = PluginInfo { id: $id, name: $label, category: $cat, params: &[$($spec),*] };
        }
    };
}
pub(crate) use plugin;

plugin!(BrightnessContrast, "rveg.brightness_contrast", n_("Brightness and contrast"), n_("Color"), [
    ParamSpec::float("brightness", n_("Brightness"), "", -1.0, 1.0, 0.0),
    ParamSpec::float("contrast", n_("Contrast"), "", -1.0, 1.0, 0.0),
]);

impl VideoFx for BrightnessContrast {
    fn info(&self) -> &'static PluginInfo {
        &Self::INFO
    }
    fn apply(&self, frame: &mut Frame, p: &Params, ctx: &FxContext) {
        let (b, c) = (p.float("brightness", ctx.time), 1.0 + p.float("contrast", ctx.time));
        frame.map_straight(|rgb| rgb.map(|v| (v - 0.5) * c + 0.5 + b));
    }
    fn kernel(&self, p: &Params, ctx: &FxContext, _w: u32, _h: u32) -> Option<FxKernel> {
        let (b, c) = (p.float("brightness", ctx.time), 1.0 + p.float("contrast", ctx.time));
        Some(affine(scaled_identity(c), [0.5 - 0.5 * c + b; 3]))
    }
}

plugin!(ColorCorrector, "rveg.color_corrector", n_("Color corrector"), n_("Color"), [
    ParamSpec::float("saturation", n_("Saturation"), "", 0.0, 4.0, 1.0),
    ParamSpec::float("gamma", n_("Gamma"), "", 0.1, 4.0, 1.0),
    ParamSpec::float("gain", n_("Gain"), "", 0.0, 4.0, 1.0),
    ParamSpec::float("offset", n_("Offset"), "", -1.0, 1.0, 0.0),
    ParamSpec::color("tint", n_("Tint"), [1.0, 1.0, 1.0, 1.0]),
]);

impl VideoFx for ColorCorrector {
    fn info(&self) -> &'static PluginInfo {
        &Self::INFO
    }
    fn apply(&self, frame: &mut Frame, p: &Params, ctx: &FxContext) {
        let t = ctx.time;
        let sat = p.float("saturation", t);
        let inv_gamma = 1.0 / p.float("gamma", t);
        let (gain, offset) = (p.float("gain", t), p.float("offset", t));
        let tint = p.color("tint");
        frame.map_straight(|rgb| {
            let mut c = [0.0; 3];
            for i in 0..3 {
                // A power of ten on what is already very bright would not be a number any more.
                c[i] = (rgb[i] * gain * tint[i] + offset).max(0.0).powf(inv_gamma).min(crate::color::BRIGHTEST);
            }
            let y = luma3(c);
            c.map(|v| y + (v - y) * sat)
        });
    }
    fn kernel(&self, p: &Params, ctx: &FxContext, _w: u32, _h: u32) -> Option<FxKernel> {
        let t = ctx.time;
        let tint = p.color("tint");
        Some(FxKernel::ColorCorrector {
            saturation: p.float("saturation", t),
            inv_gamma: 1.0 / p.float("gamma", t),
            gain: p.float("gain", t),
            offset: p.float("offset", t),
            tint: [tint[0], tint[1], tint[2]],
        })
    }
}

plugin!(BlackAndWhite, "rveg.black_white", n_("Black and white"), n_("Color"), [
    ParamSpec::float("amount", n_("Amount"), "", 0.0, 1.0, 1.0),
]);

impl VideoFx for BlackAndWhite {
    fn info(&self) -> &'static PluginInfo {
        &Self::INFO
    }
    fn apply(&self, frame: &mut Frame, p: &Params, ctx: &FxContext) {
        let k = p.float("amount", ctx.time);
        frame.map_straight(|c| mix3(c, [luma3(c); 3], k));
    }
    fn kernel(&self, p: &Params, ctx: &FxContext, _w: u32, _h: u32) -> Option<FxKernel> {
        let k = p.float("amount", ctx.time);
        let l = [0.2126, 0.7152, 0.0722];
        Some(affine(mix_matrix(k, [l, l, l]), [0.0; 3]))
    }
}

plugin!(Sepia, "rveg.sepia", n_("Sepia"), n_("Color"), [ParamSpec::float("amount", n_("Amount"), "", 0.0, 1.0, 1.0)]);

impl VideoFx for Sepia {
    fn info(&self) -> &'static PluginInfo {
        &Self::INFO
    }
    fn apply(&self, frame: &mut Frame, p: &Params, ctx: &FxContext) {
        let k = p.float("amount", ctx.time);
        frame.map_straight(|c| {
            let s = [
                0.393 * c[0] + 0.769 * c[1] + 0.189 * c[2],
                0.349 * c[0] + 0.686 * c[1] + 0.168 * c[2],
                0.272 * c[0] + 0.534 * c[1] + 0.131 * c[2],
            ];
            mix3(c, s, k)
        });
    }
    fn kernel(&self, p: &Params, ctx: &FxContext, _w: u32, _h: u32) -> Option<FxKernel> {
        let k = p.float("amount", ctx.time);
        Some(affine(mix_matrix(k, [[0.393, 0.769, 0.189], [0.349, 0.686, 0.168], [0.272, 0.534, 0.131]]), [0.0; 3]))
    }
}

plugin!(Invert, "rveg.invert", n_("Invert colors"), n_("Color"), [ParamSpec::float("amount", n_("Amount"), "", 0.0, 1.0, 1.0)]);

impl VideoFx for Invert {
    fn info(&self) -> &'static PluginInfo {
        &Self::INFO
    }
    fn apply(&self, frame: &mut Frame, p: &Params, ctx: &FxContext) {
        let k = p.float("amount", ctx.time);
        if k > 0.0 {
            frame.map_straight(|c| mix3(c, c.map(|v| 1.0 - v), k));
        }
    }
    fn kernel(&self, p: &Params, ctx: &FxContext, _w: u32, _h: u32) -> Option<FxKernel> {
        let k = p.float("amount", ctx.time);
        Some(if k > 0.0 { affine(scaled_identity(1.0 - 2.0 * k), [k; 3]) } else { FxKernel::Identity })
    }
}

plugin!(GaussianBlur, "rveg.gaussian_blur", n_("Gaussian blur"), n_("Blur"), [
    ParamSpec::float("radius", n_("Radius"), n_("px"), 0.0, 200.0, 8.0),
    ParamSpec::toggle("linear", n_("Linear light"), true),
]);

impl VideoFx for GaussianBlur {
    fn info(&self) -> &'static PluginInfo {
        &Self::INFO
    }
    fn apply(&self, frame: &mut Frame, p: &Params, ctx: &FxContext) {
        let sigma = p.float("radius", ctx.time) * ctx.scale / 3.0;
        if sigma > 0.15 {
            // In linear light (as a lens blurs): highlights spread without turning grey.
            let linear = p.toggle("linear");
            if linear {
                crate::optics::to_linear(frame);
            }
            *frame = gaussian_blur(frame, sigma);
            if linear {
                crate::optics::to_display(frame);
            }
        }
    }
    fn kernel(&self, p: &Params, ctx: &FxContext, _w: u32, _h: u32) -> Option<FxKernel> {
        let sigma = p.float("radius", ctx.time) * ctx.scale / 3.0;
        Some(match (sigma > 0.15, p.toggle("linear")) {
            (false, _) => FxKernel::Identity,
            (true, false) => FxKernel::Blur { sigma },
            (true, true) => FxKernel::Seq(vec![FxKernel::Linear(true), FxKernel::Blur { sigma }, FxKernel::Linear(false)]),
        })
    }
}

plugin!(Sharpen, "rveg.sharpen", n_("Sharpen"), n_("Blur"), [
    ParamSpec::float("amount", n_("Intensity"), "", 0.0, 5.0, 1.0),
    ParamSpec::float("radius", n_("Radius"), n_("px"), 0.0, 50.0, 2.0),
]);

impl VideoFx for Sharpen {
    fn info(&self) -> &'static PluginInfo {
        &Self::INFO
    }
    fn apply(&self, frame: &mut Frame, p: &Params, ctx: &FxContext) {
        let k = p.float("amount", ctx.time);
        let sigma = p.float("radius", ctx.time) * ctx.scale / 3.0;
        if k <= 0.0 || sigma <= 0.15 {
            return;
        }
        let blurred = gaussian_blur(frame, sigma);
        for (px, b) in frame.pixels_mut().iter_mut().zip(blurred.pixels()) {
            let a = px.a;
            *px = *px + (*px + b.scale(-1.0)).scale(k);
            px.a = a;
        }
    }
    fn kernel(&self, p: &Params, ctx: &FxContext, _w: u32, _h: u32) -> Option<FxKernel> {
        let k = p.float("amount", ctx.time);
        let sigma = p.float("radius", ctx.time) * ctx.scale / 3.0;
        Some(if k <= 0.0 || sigma <= 0.15 { FxKernel::Identity } else { FxKernel::Sharpen { amount: k, sigma } })
    }
}

plugin!(Glow, "rveg.glow", n_("Glow"), n_("Light"), [
    ParamSpec::float("threshold", n_("Threshold"), "", 0.0, 0.99, 0.7),
    ParamSpec::float("intensity", n_("Intensity"), "", 0.0, 5.0, 0.8),
    ParamSpec::float("radius", n_("Radius"), n_("px"), 0.0, 200.0, 12.0),
]);

impl VideoFx for Glow {
    fn info(&self) -> &'static PluginInfo {
        &Self::INFO
    }
    fn apply(&self, frame: &mut Frame, p: &Params, ctx: &FxContext) {
        let t = ctx.time;
        let (th, k) = (p.float("threshold", t), p.float("intensity", t));
        let sigma = p.float("radius", t) * ctx.scale / 3.0;
        if k <= 0.0 {
            return;
        }
        let mut bright = frame.clone();
        bright.map_in_place(|c| {
            let f = |v: f32| (v - th * c.a).max(0.0) / (1.0 - th);
            Rgba { r: f(c.r), g: f(c.g), b: f(c.b), a: 0.0 }
        });
        let halo = if sigma > 0.15 { gaussian_blur(&bright, sigma) } else { bright };
        for (px, h) in frame.pixels_mut().iter_mut().zip(halo.pixels()) {
            px.r += h.r * k;
            px.g += h.g * k;
            px.b += h.b * k;
        }
    }
    fn kernel(&self, p: &Params, ctx: &FxContext, _w: u32, _h: u32) -> Option<FxKernel> {
        let t = ctx.time;
        let (threshold, intensity) = (p.float("threshold", t), p.float("intensity", t));
        let sigma = p.float("radius", t) * ctx.scale / 3.0;
        Some(if intensity <= 0.0 { FxKernel::Identity } else { FxKernel::Glow { threshold, intensity, sigma } })
    }
}

plugin!(Vignette, "rveg.vignette", n_("Vignette"), n_("Stylize"), [
    ParamSpec::float("amount", n_("Intensity"), "", 0.0, 1.0, 0.5),
    ParamSpec::float("radius", n_("Radius"), "", 0.0, 1.5, 0.75),
    ParamSpec::float("softness", n_("Softness"), "", 0.0, 1.5, 0.5),
]);

impl VideoFx for Vignette {
    fn info(&self) -> &'static PluginInfo {
        &Self::INFO
    }
    fn apply(&self, frame: &mut Frame, p: &Params, ctx: &FxContext) {
        let t = ctx.time;
        let (amount, radius) = (p.float("amount", t), p.float("radius", t));
        let soft = p.float("softness", t).max(1e-3);
        let (w, h) = (frame.width() as f32, frame.height() as f32);
        let half_diag = (w * w + h * h).sqrt() / 2.0;
        let width = frame.width();
        for (i, px) in frame.pixels_mut().iter_mut().enumerate() {
            let (x, y) = ((i as u32 % width) as f32 + 0.5, (i as u32 / width) as f32 + 0.5);
            let d = ((x - w / 2.0).powi(2) + (y - h / 2.0).powi(2)).sqrt() / half_diag;
            let e = ((d - radius + soft / 2.0) / soft).clamp(0.0, 1.0);
            let k = 1.0 - amount * e * e * (3.0 - 2.0 * e);
            let a = px.a;
            *px = px.scale(k);
            px.a = a;
        }
    }
    fn kernel(&self, p: &Params, ctx: &FxContext, _w: u32, _h: u32) -> Option<FxKernel> {
        let t = ctx.time;
        Some(FxKernel::Vignette { amount: p.float("amount", t), radius: p.float("radius", t), softness: p.float("softness", t).max(1e-3) })
    }
}

/// Each block of `size` × `size` pixels, from the top left, takes its average
/// (`FxKernel::Pixelate`).
pub fn pixelate(frame: &mut Frame, size: u32) {
    if size <= 1 {
        return;
    }
    let (w, h) = frame.size();
    for by in (0..h).step_by(size as usize) {
        for bx in (0..w).step_by(size as usize) {
            let (x1, y1) = ((bx + size).min(w), (by + size).min(h));
            let mut acc = Rgba::TRANSPARENT;
            for y in by..y1 {
                for x in bx..x1 {
                    acc = acc + frame.get(x, y);
                }
            }
            let avg = acc.scale(1.0 / ((x1 - bx) * (y1 - by)) as f32);
            for y in by..y1 {
                for x in bx..x1 {
                    frame.set(x, y, avg);
                }
            }
        }
    }
}

plugin!(Pixelate, "rveg.pixelate", n_("Pixelate"), n_("Stylize"), [
    ParamSpec::float("size", n_("Block size"), n_("px"), 1.0, 256.0, 12.0),
]);

impl VideoFx for Pixelate {
    fn info(&self) -> &'static PluginInfo {
        &Self::INFO
    }
    fn apply(&self, frame: &mut Frame, p: &Params, ctx: &FxContext) {
        pixelate(frame, (p.float("size", ctx.time) * ctx.scale).round().max(1.0) as u32);
    }
    fn kernel(&self, p: &Params, ctx: &FxContext, _w: u32, _h: u32) -> Option<FxKernel> {
        let size = (p.float("size", ctx.time) * ctx.scale).round().max(1.0) as u32;
        Some(if size <= 1 { FxKernel::Identity } else { FxKernel::Pixelate { size } })
    }
}

plugin!(Shake, "rveg.shake", n_("Shake"), n_("Motion"), [
    ParamSpec::float("amplitude", n_("Amplitude"), n_("px"), 0.0, 200.0, 8.0),
    ParamSpec::float("rotation", n_("Rotation"), "°", 0.0, 45.0, 0.0),
    ParamSpec::float("frequency", n_("Frequency"), n_("Hz"), 0.1, 60.0, 12.0),
    ParamSpec::float("seed", n_("Seed"), "", 0.0, 9999.0, 1.0),
]);

impl VideoFx for Shake {
    fn info(&self) -> &'static PluginInfo {
        &Self::INFO
    }
    fn apply(&self, frame: &mut Frame, p: &Params, ctx: &FxContext) {
        let t = ctx.time;
        let amp = p.float("amplitude", t) * ctx.scale;
        let rot = p.float("rotation", t);
        if amp < 1e-3 && rot < 1e-3 {
            return;
        }
        let (dx, dy, sin, cos) = shake_motion(p, ctx, amp, rot);
        let src = frame.clone();
        let (cx, cy) = (src.width() as f32 / 2.0, src.height() as f32 / 2.0);
        let (maxx, maxy) = (src.width() as f32 - 0.5, src.height() as f32 - 0.5);
        *frame = Frame::from_fn(src.width(), src.height(), |ox, oy| {
            let (px, py) = (ox as f32 + 0.5 - cx - dx, oy as f32 + 0.5 - cy - dy);
            // Revealed edges reuse the nearest pixel (no black bands).
            let (sx, sy) = (cx + px * cos + py * sin, cy - px * sin + py * cos);
            src.sample(sx.clamp(0.5, maxx), sy.clamp(0.5, maxy))
        });
    }
    fn kernel(&self, p: &Params, ctx: &FxContext, _w: u32, _h: u32) -> Option<FxKernel> {
        let t = ctx.time;
        let (amp, rot) = (p.float("amplitude", t) * ctx.scale, p.float("rotation", t));
        if amp < 1e-3 && rot < 1e-3 {
            return Some(FxKernel::Identity);
        }
        let (dx, dy, sin, cos) = shake_motion(p, ctx, amp, rot);
        Some(FxKernel::Shake { dx, dy, sin, cos })
    }
}

/// Offset and rotation (sine, cosine) of the shake at the rendered instant.
fn shake_motion(p: &Params, ctx: &FxContext, amp: f32, rot: f32) -> (f32, f32, f32, f32) {
    let t = ctx.time;
    let seed = p.float("seed", t) as u32;
    let x = t.seconds() as f32 * p.float("frequency", t);
    let dx = amp * value_noise(x, seed);
    let dy = amp * value_noise(x, seed.wrapping_add(17));
    let (sin, cos) = (rot * value_noise(x, seed.wrapping_add(31))).to_radians().sin_cos();
    (dx, dy, sin, cos)
}

fn affine(m: [[f32; 3]; 3], o: [f32; 3]) -> FxKernel {
    FxKernel::Affine { m, o }
}

fn scaled_identity(k: f32) -> [[f32; 3]; 3] {
    [[k, 0.0, 0.0], [0.0, k, 0.0], [0.0, 0.0, k]]
}

/// Matrix of mix3(c, M·c, k).
fn mix_matrix(k: f32, m: [[f32; 3]; 3]) -> [[f32; 3]; 3] {
    let mut r = scaled_identity(1.0 - k);
    for (i, row) in r.iter_mut().enumerate() {
        for (j, v) in row.iter_mut().enumerate() {
            *v += k * m[i][j];
        }
    }
    r
}

/// Smoothed 1D value noise, in [−1, 1].
pub(crate) fn value_noise(x: f32, seed: u32) -> f32 {
    let hash = |i: i32| {
        let mut h = (i as u32).wrapping_mul(0x9E37_79B9) ^ seed.wrapping_mul(0x85EB_CA6B);
        h ^= h >> 15;
        h = h.wrapping_mul(0x2C1B_3C6D);
        h ^= h >> 12;
        (h & 0xFFFF) as f32 / 32767.5 - 1.0
    };
    let i = x.floor();
    let f = x - i;
    let s = f * f * (3.0 - 2.0 * f);
    hash(i as i32) + (hash(i as i32 + 1) - hash(i as i32)) * s
}

const CORNERS: &[&str] = &[n_("Top left"), n_("Top right"), n_("Bottom left"), n_("Bottom right")];

plugin!(Timecode, "rveg.timecode", n_("Timecode"), n_("Text"), [
    ParamSpec::float("size", n_("Size"), "", 1.0, 8.0, 2.0),
    ParamSpec::choice("corner", n_("Position"), CORNERS, 3),
]);

impl VideoFx for Timecode {
    fn info(&self) -> &'static PluginInfo {
        &Self::INFO
    }
    fn apply(&self, frame: &mut Frame, p: &Params, ctx: &FxContext) {
        let scale = (p.float("size", ctx.time) * ctx.scale).round().max(1.0) as u32;
        let tc = ctx.frame_rate.timecode(ctx.time);
        let margin = 4 * scale as i64;
        let (w, h) = (text_width(&tc, scale) as i64, text_height(scale) as i64);
        let corner = p.choice("corner");
        let x = if corner % 2 == 0 { margin } else { frame.width() as i64 - w - margin };
        let y = if corner < 2 { margin } else { frame.height() as i64 - h - margin };
        draw_label(frame, x, y, scale, Rgba::WHITE, &tc);
    }
}

/// Separable Gaussian blur, extended edges. Shared by blur, sharpen and glow.
pub fn gaussian_blur(src: &Frame, sigma: f32) -> Frame {
    let kernel = gaussian_kernel(sigma);
    let radius = (kernel.len() / 2) as i64;
    let (w, h) = src.size();
    let pass = |img: &Frame, horizontal: bool| {
        Frame::from_fn(w, h, |x, y| {
            let mut acc = Rgba::TRANSPARENT;
            for (k, weight) in kernel.iter().enumerate() {
                let o = k as i64 - radius;
                let c = if horizontal {
                    img.get_clamped(x as i64 + o, y as i64)
                } else {
                    img.get_clamped(x as i64, y as i64 + o)
                };
                acc = acc + c.scale(*weight);
            }
            acc
        })
    };
    pass(&pass(src, true), false)
}

/// Normalized Gaussian blur weights, from −radius to +radius (radius = ⌈3σ⌉).
pub fn gaussian_kernel(sigma: f32) -> Vec<f32> {
    let radius = (sigma * 3.0).ceil() as i64;
    let mut kernel: Vec<f32> = (-radius..=radius).map(|i| (-(i * i) as f32 / (2.0 * sigma * sigma)).exp()).collect();
    let sum: f32 = kernel.iter().sum();
    kernel.iter_mut().for_each(|k| *k /= sum);
    kernel
}

#[cfg(test)]
mod tests {
    use super::*;
    use rveg_core::params::values;
    use rveg_core::{Curve, Envelope, ParamValues};

    fn checker() -> Frame {
        Frame::from_fn(32, 32, |x, y| if (x / 4 + y / 4) % 2 == 0 { Rgba::BLACK } else { Rgba::WHITE })
    }

    fn run(fx: &dyn VideoFx, frame: &mut Frame, v: &ParamValues, t: f64) {
        fx.apply(frame, &Params::new(fx.info().params, v), &FxContext::at(Time::from_seconds(t)));
    }

    /// Pushed as far as it goes, on a picture as bright as they come or darker than black, an effect still
    /// makes a picture: one pixel that is not a number spoils all that comes after it.
    #[test]
    fn settings_at_their_ends_still_make_numbers() {
        use rveg_core::ParamKind;
        let bright = Frame::from_fn(32, 32, |x, y| {
            let v = [crate::color::BRIGHTEST, -60.0, 0.0, 1.0, 900.0][((x / 3 + y / 5) % 5) as usize];
            let a = [1.0, 0.5, 0.0, 1.0][(x / 8) as usize];
            Rgba { r: v * a, g: v * 0.2 * a, b: 0.5 * a, a }
        });
        let mut wrong = Vec::new();
        for fx in builtin() {
            let specs = fx.info().params;
            let ends: Vec<(&str, f32, f32)> = specs.iter().filter_map(|s| match s.kind {
                ParamKind::Float { min, max, .. } => Some((s.id, min, max)),
                _ => None,
            }).collect();
            let all = |high: bool| ends.iter().map(|(id, min, max)| (*id, if high { *max } else { *min })).collect::<Vec<_>>();
            let each = ends.iter().flat_map(|(id, min, max)| [vec![(*id, *min)], vec![(*id, *max)]]);
            for set in [all(false), all(true)].into_iter().chain(each) {
                let mut f = bright.clone();
                let told = format!("{} {set:?}", fx.info().id);
                run(fx.as_ref(), &mut f, &set.into_iter().map(|(id, v)| (id.to_owned(), v.into())).collect(), 0.4);
                if f.pixels().iter().any(|p| ![p.r, p.g, p.b, p.a].iter().all(|v| v.is_finite())) {
                    wrong.push(told);
                }
            }
        }
        assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    }

    #[test]
    fn identifiers_are_unique_and_params_declared() {
        let all = builtin();
        let mut ids: Vec<_> = all.iter().map(|f| f.info().id).collect();
        ids.sort();
        ids.dedup();
        assert_eq!(ids.len(), all.len());
        // The mix belongs to every effect: none declares a setting of that name.
        assert!(all.iter().all(|f| f.info().params.iter().all(|s| s.id != MIX.id)));
        // With the default values, no effect panics.
        for fx in all {
            let mut f = checker();
            run(fx.as_ref(), &mut f, &rveg_core::params::defaults(fx.info().params), 0.4);
        }
    }

    #[test]
    fn neutral_settings_do_not_change_the_image() {
        let src = checker();
        let cases: Vec<(Arc<dyn VideoFx>, ParamValues)> = vec![
            (Arc::new(BrightnessContrast), ParamValues::new()),
            (Arc::new(ColorCorrector), ParamValues::new()),
            (Arc::new(BlackAndWhite), values([("amount", 0.0.into())])),
            (Arc::new(Sepia), values([("amount", 0.0.into())])),
            (Arc::new(Invert), values([("amount", 0.0.into())])),
            (Arc::new(GaussianBlur), values([("radius", 0.0.into())])),
            (Arc::new(Sharpen), values([("amount", 0.0.into())])),
            (Arc::new(Glow), values([("intensity", 0.0.into())])),
            (Arc::new(Vignette), values([("amount", 0.0.into())])),
            (Arc::new(Pixelate), values([("size", 1.0.into())])),
            (Arc::new(Shake), values([("amplitude", 0.0.into())])),
        ];
        for (fx, v) in cases {
            let mut f = src.clone();
            run(fx.as_ref(), &mut f, &v, 0.3);
            for (a, b) in f.pixels().iter().zip(src.pixels()) {
                assert!((a.r - b.r).abs() < 1e-4 && (a.a - b.a).abs() < 1e-6, "{}", fx.info().name);
            }
        }
    }

    #[test]
    fn blur_preserves_energy_and_softens_edges() {
        let src = checker();
        let out = gaussian_blur(&src, 2.0);
        let sum = |f: &Frame| f.pixels().iter().map(|p| p.r).sum::<f32>();
        assert!((sum(&out) - sum(&src)).abs() / sum(&src) < 0.02);
        let p = out.get(4, 10).r;
        assert!(p > 0.2 && p < 0.8, "softened edge: {p}");
    }

    #[test]
    fn pixel_parameters_follow_the_preview_scale() {
        // An 8 px blur at half resolution must look like the downscaled 8 px blur.
        let big = Frame::from_fn(64, 64, |x, y| if (x / 8 + y / 8) % 2 == 0 { Rgba::BLACK } else { Rgba::WHITE });
        let v = values([("radius", 8.0.into())]);
        let mut full = big.clone();
        GaussianBlur.apply(&mut full, &Params::new(GaussianBlur::INFO.params, &v), &FxContext::at(Time::ZERO));
        let mut half = big.downscale(32, 32);
        let ctx = FxContext { scale: 0.5, ..FxContext::at(Time::ZERO) };
        GaussianBlur.apply(&mut half, &Params::new(GaussianBlur::INFO.params, &v), &ctx);
        let reference = full.downscale(32, 32);
        let err: f32 = half.pixels().iter().zip(reference.pixels()).map(|(a, b)| (a.r - b.r).abs()).sum::<f32>() / 1024.0;
        assert!(err < 0.03, "mean error {err}");
    }

    #[test]
    fn black_and_white_removes_saturation() {
        let mut f = Frame::filled(4, 4, Rgba::rgb(1.0, 0.2, 0.1));
        run(&BlackAndWhite, &mut f, &ParamValues::new(), 0.0);
        let p = f.get(0, 0);
        assert!((p.r - p.g).abs() < 1e-6 && (p.g - p.b).abs() < 1e-6);
    }

    #[test]
    fn animated_parameters_follow_their_envelope() {
        let env = Envelope::ramp(Time::ZERO, 0.0, Time::from_seconds(1.0), 1.0, Curve::Linear);
        let mut a = Frame::filled(1, 1, Rgba::BLACK);
        run(&Invert, &mut a, &values([("amount", env.into())]), 0.25);
        assert!((a.get(0, 0).r - 0.25).abs() < 1e-6);
    }

    #[test]
    fn presets_name_existing_effects_and_parameters() {
        let all = builtin();
        let mut ids: Vec<_> = FX_PRESETS.iter().map(|p| p.id).collect();
        ids.sort();
        ids.dedup();
        assert_eq!(ids.len(), FX_PRESETS.len());
        // Two tiles of the library never share a name.
        let mut names: Vec<_> = FX_PRESETS.iter().map(|p| p.name).collect();
        names.sort();
        names.dedup();
        assert_eq!(names.len(), FX_PRESETS.len(), "two presets share a name");
        for (id, ..) in PRESET_MASKS {
            let preset = FX_PRESETS.iter().find(|p| p.id == *id).unwrap_or_else(|| panic!("{id}"));
            assert_eq!(preset.plugins()[0].mask.len(), 1, "{id}");
        }
        for preset in FX_PRESETS {
            assert_eq!(preset.plugins().len(), preset.chain.len(), "{}", preset.id);
            for (fx, values) in preset.chain {
                let fx = all.iter().find(|f| f.info().id == *fx).unwrap_or_else(|| panic!("{}: {fx}", preset.id));
                for (id, _) in *values {
                    assert!(*id == MIX.id || fx.info().params.iter().any(|p| p.id == *id), "{}: {id}", preset.id);
                }
            }
        }
        // Each one changes the picture, at least now and then in its first second (a shake starts
        // still, a subtle glitch comes and goes), the whole frame or a picture in picture (a
        // shadow shows around it, a light wrap lights its edges from a bright picture beneath).
        let full = Frame::from_fn(32, 32, |x, y| Rgba::rgb(x as f32 / 31.0, y as f32 / 31.0, 0.4));
        let pip = Frame::from_fn(32, 32, |x, y| if (8..24).contains(&x) && (8..24).contains(&y) { full.get(x, y) } else { Rgba::TRANSPARENT });
        let below = Frame::filled(32, 32, Rgba::rgb(1.0, 0.9, 0.6));
        // A wide frame too: a logo's mask sits in the corner of a 16:9 picture.
        let wide = Frame::from_fn(64, 36, |x, y| Rgba::rgb(x as f32 / 63.0, y as f32 / 35.0, 0.4));
        let wide_below = Frame::filled(64, 36, Rgba::rgb(1.0, 0.9, 0.6));
        for preset in FX_PRESETS {
            // Effects of time read other instants, which the engine plans: they ask for them.
            let timed = preset.plugins().iter().all(|r| {
                let fx = all.iter().find(|f| f.info().id == r.plugin).unwrap();
                fx.temporal(&Params::new(fx.info().params, &r.params), &FxContext::at(Time::from_seconds(0.5))).is_some()
            });
            let changes = timed || (0..10).any(|tenth| {
                [&full, &pip, &wide].into_iter().any(|before| {
                    let below = if before.size() == wide.size() { &wide_below } else { &below };
                    let mut f = before.clone();
                    // In a clip of one second: an exit plays before its end.
                    let ctx = FxContext { length: Some(Time::from_seconds(1.0)), ..FxContext::at(Time::from_seconds(tenth as f64 / 10.0)) };
                    for r in preset.plugins() {
                        let fx = all.iter().find(|f| f.info().id == r.plugin).unwrap();
                        apply_masked_over(fx.as_ref(), &mut f, Some(below), &Params::new(fx.info().params, &r.params), &ctx, mix_at(&r.params, ctx.time), MaskOp::new(&r.mask, ctx.time).as_ref());
                    }
                    f != *before
                })
            });
            assert!(changes, "{}", preset.id);
        }
    }

    #[test]
    fn the_mix_blends_the_effect_with_the_picture_it_receives() {
        let black = Frame::filled(2, 2, Rgba::BLACK);
        assert_eq!(mix_at(&ParamValues::new(), Time::ZERO), 1.0);
        let v = values([("mix", 25.0.into())]);
        let mix = mix_at(&v, Time::ZERO);
        let mut f = black.clone();
        apply_mixed(&Invert, &mut f, &Params::new(Invert::INFO.params, &v), &FxContext::at(Time::ZERO), mix);
        assert!((f.get(0, 0).r - 0.25).abs() < 1e-6 && f.get(0, 0).a == 1.0);
        // At 0 %, the effect does not even run.
        let mut f = black.clone();
        apply_mixed(&Invert, &mut f, &Params::new(Invert::INFO.params, &v), &FxContext::at(Time::ZERO), 0.0);
        assert_eq!(f, black);
    }

    #[test]
    fn a_mask_limits_the_effect_to_its_windows() {
        use rveg_core::window::{Window, WindowKind, WindowShape};
        let black = Frame::filled(64, 36, Rgba::BLACK);
        let shape = |soft| Envelope::constant(WindowShape { x: 0.0, y: 0.0, width: 0.5, height: 0.5, angle: 0.0, soft, ..WindowShape::default() });
        let ellipse = Window { shape: shape(0.1), ..Window::new(WindowKind::Ellipse) };
        let run = |windows: &[Window], mix: f32| {
            let mut f = black.clone();
            let mask = MaskOp::new(windows, Time::ZERO);
            apply_masked(&Invert, &mut f, &Params::new(Invert::INFO.params, &ParamValues::new()), &FxContext::at(Time::ZERO), mix, mask.as_ref());
            f
        };
        // Inside: the effect; outside: the picture received; a soft edge between them.
        let f = run(std::slice::from_ref(&ellipse), 1.0);
        assert!((f.get(32, 18).r - 1.0).abs() < 1e-6 && f.get(32, 18).a == 1.0);
        assert_eq!(f.get(2, 2), Rgba::BLACK);
        let edge = f.get(32 + 9, 18).r;
        assert!(edge > 0.05 && edge < 0.95, "{edge}");
        // Mixed: the weight times the mix.
        assert!((run(std::slice::from_ref(&ellipse), 0.25).get(32, 18).r - 0.25).abs() < 1e-6);
        // Inverted: the outside; with a second window, the areas add up.
        let outside = run(&[Window { invert: true, ..ellipse.clone() }], 1.0);
        assert_eq!(outside.get(32, 18), Rgba::BLACK);
        assert!((outside.get(2, 2).r - 1.0).abs() < 1e-6);
        let corner = Window { shape: Envelope::constant(WindowShape { x: -0.7, y: -0.35, width: 0.3, height: 0.3, angle: 0.0, soft: 0.0, ..WindowShape::default() }), ..Window::new(WindowKind::Rectangle) };
        let both = run(&[ellipse.clone(), corner], 1.0);
        assert!((both.get(2, 2).r - 1.0).abs() < 1e-6 && (both.get(32, 18).r - 1.0).abs() < 1e-6 && both.get(60, 30) == Rgba::BLACK);
        // Only disabled windows: the whole frame.
        assert!(MaskOp::new(&[Window { enabled: false, ..ellipse }], Time::ZERO).is_none());
    }

    #[test]
    fn shake_is_deterministic() {
        let v = values([("amplitude", 6.0.into()), ("rotation", 2.0.into()), ("seed", 7.0.into())]);
        let (mut a, mut b) = (checker(), checker());
        run(&Shake, &mut a, &v, 0.4);
        run(&Shake, &mut b, &v, 0.4);
        assert_eq!(a, b);
        assert_ne!(a, checker());
    }
}
