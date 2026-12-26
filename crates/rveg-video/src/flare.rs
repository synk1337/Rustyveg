//! Open Flare: lens flares built from elements, as in the dedicated tools of the big studios.
//!
//! A flare is a **stack of elements** ([`Element`]): glows, rays, glints, anamorphic streaks,
//! ghosts of the iris, halos, dust on the lens… Each has its own settings, declared as those of an
//! effect ([`Kind::specs`]), so the interface, the keyframes and the reading of a damaged file work
//! as everywhere else. The settings of the whole flare (the light, the center of the lens, the
//! brightness, how it flickers, what it does near the edges and behind objects) are the declared
//! settings of the plug-in.
//!
//! **In a project**, the elements are values of the effect like the others, named after their
//! place in the stack: `03.kind`, `03.size`… ([`elements`], [`set_elements`]). A flare without any
//! is [`LOOKS`]`[0]`, unless it was emptied by hand.
//!
//! **Rendering**: the processor turns the elements into simple shapes placed for the instant
//! ([`layout`]: a series of ghosts is one shape per ghost), and lists which ones reach each tile of
//! the picture. The graphics card (`fx_open_flare`) and the processor ([`draw`]) then add the light
//! of the same shapes with the same formulas, in linear light and without a ceiling: a strong
//! colored light goes to white by itself, as on film. What formulas draw too cleanly (the star of a
//! real iris, the dirt of the lens, a picture of the user) is read from pictures
//! ([`crate::flare_matter`]).
//!
//! **What the flare reads in the picture** is measured first ([`sense`]): every pixel of the zone,
//! gathered in cells ([`cells`]), then the one light of the zone ([`one`]), or the brightest points of
//! it ([`several`]), each with its flare: where it is, how large it looks, its color ([`Light`]). A
//! light is what stands out from what is around it: a lamp, a shot, not a white wall. On the graphics
//! card: `fx_flare_cells`, `fx_flare_one`, `fx_flare_peaks` and `fx_flare_several`; with several
//! lights, `fx_flare_bins` then lists which shapes reach each tile, since only the card knows where
//! they are.

use std::f32::consts::{PI, TAU};
use std::sync::Arc;

use rveg_core::i18n::n_;
use rveg_core::{ParamSpec, ParamValue, ParamValues, Params, PluginInfo, PluginRef};

use crate::color::{display_decode, display_encode, luma709 as luma};
pub use crate::flare_looks::LOOKS;
use crate::flare_matter::{Dirt, Matter, Recipe, made};
use crate::fx::{FxContext, VideoFx, plugin, value_noise};
use crate::gpu::FxKernel;
use crate::stylize::{hash3, unit};
use crate::transition::{PresetValue, cell_noise, fbm_2d, par_frame};
use crate::{Frame, Rgba};

/// The effect's identifier.
pub const ID: &str = "rveg.open_flare";

/// The basic flare that Open Flare replaces: rendered as before in the projects that have it,
/// no longer offered.
pub const FORMER: &str = "rveg.fx_lens_flare";

/// What names the settings of the elements, for [`crate::fx::tip`].
pub const ELEMENT: &str = "rveg.open_flare.element";

/// Most elements a flare has.
pub const MOST: usize = 60;

/// Most lights a flare finds in the picture.
pub const LIGHTS: usize = 16;

plugin!(OpenFlare, "rveg.open_flare", n_("Open Flare"), n_("Light"), [
    ParamSpec::float("center_x", n_("Light X"), "%", -150.0, 150.0, -25.0),
    ParamSpec::float("center_y", n_("Light Y"), "%", -100.0, 100.0, -20.0),
    ParamSpec::float("intensity", n_("Brightness"), "%", 0.0, 500.0, 100.0),
    ParamSpec::float("size", n_("Size"), "%", 5.0, 500.0, 100.0),
    ParamSpec::float("rotation", n_("Rotation"), "°", -360.0, 360.0, 0.0),
    ParamSpec::choice("blend", n_("Blending"), &[n_("Natural"), n_("Add"), n_("Screen"), n_("Flare alone")], 0),
    ParamSpec::color("tint", n_("Color of the light"), [1.0, 1.0, 1.0, 1.0]),
    ParamSpec::float("hue", n_("Hue"), "°", -180.0, 180.0, 0.0),
    ParamSpec::float("saturation", n_("Saturation"), "%", 0.0, 200.0, 100.0),
    ParamSpec::float("lens_x", n_("Lens center X"), "%", -100.0, 100.0, 0.0),
    ParamSpec::float("lens_y", n_("Lens center Y"), "%", -100.0, 100.0, 0.0),
    ParamSpec::float("anamorphic", n_("Anamorphic"), "%", -100.0, 100.0, 0.0),
    ParamSpec::float("fringe", n_("Color fringes"), "%", 0.0, 400.0, 100.0),
    ParamSpec::float("flicker", n_("Flicker"), "%", 0.0, 100.0, 0.0),
    ParamSpec::float("flicker_speed", n_("Flicker speed"), "/s", 0.1, 60.0, 8.0),
    ParamSpec::choice("flicker_style", n_("Flicker style"), &[n_("Gentle"), n_("Nervous"), n_("Failing lamp")], 0),
    ParamSpec::count("flicker_seed", n_("Seed"), 0.0, 999.0, 1.0),
    ParamSpec::float("edge_boost", n_("Edge flash"), "%", 0.0, 400.0, 0.0),
    ParamSpec::float("edge_width", n_("Edge width"), "%", 1.0, 60.0, 18.0),
    ParamSpec::float("outside", n_("Off-screen"), "%", 0.0, 200.0, 60.0),
    ParamSpec::choice("react", n_("Reacts to"), &[n_("Nothing"), n_("The light of the picture"), n_("What is in front")], 0),
    ParamSpec::count("lights", n_("Lights"), 1.0, LIGHTS as f32, 1.0),
    ParamSpec::float("zone", n_("Zone"), "%", 0.5, 150.0, 5.0),
    ParamSpec::float("threshold", n_("Threshold"), "%", 0.0, 100.0, 60.0),
    ParamSpec::float("smoothness", n_("Smoothness"), "%", 1.0, 100.0, 20.0),
    ParamSpec::float("contrast", n_("Stands out"), "%", 0.0, 100.0, 25.0),
    ParamSpec::float("smallest", n_("Smallest light"), "%", 0.1, 20.0, 1.0),
    ParamSpec::toggle("stick", n_("Stick to the light"), false),
    ParamSpec::float("depth", n_("Depth"), "%", 0.0, 100.0, 50.0),
    ParamSpec::float("sampled", n_("Color of the picture"), "%", 0.0, 100.0, 0.0),
]);

/// The sections of the settings of the whole flare (see [`crate::fx::sections`]).
pub const SECTIONS: &[(&str, &str)] = &[
    ("tint", n_("Color")),
    ("lens_x", n_("Lens")),
    ("flicker", n_("Flicker")),
    ("edge_boost", n_("Edges of the picture")),
    ("react", n_("Reaction to the picture")),
];

/// What the settings do, where their name is not enough.
pub fn tip(param: &str) -> Option<&'static str> {
    Some(match param {
        "blend" => n_("Natural: like light on film, bright without harsh edges. Add: stronger. Screen: softer. Flare alone: without the picture, to lay it over another track"),
        "lens_x" | "lens_y" => n_("The ghosts line up from the light through this point: the center of the lens, usually the middle of the picture"),
        "anamorphic" => n_("Ghosts and glows stretched as by the lenses of widescreen cinema: above zero, upright ovals; below, flat ones"),
        "edge_boost" => n_("The flare grows brighter as the light reaches the edge of the picture, like a real lens"),
        "outside" => n_("How far out of the picture the light still makes a flare (in % of the height)"),
        "react" => n_("The light of the picture: the flare lights up when the picture is bright around it (a shot, a lamp that goes on) and goes out when something dark passes in front. What is in front: hidden by the parts of the clip that are not transparent"),
        "lights" => n_("Above 1, the flare looks for the lights of the picture by itself, this many at most, and each gets its own: the lamps of a street, the windows of a tower. The zone says where it looks"),
        "zone" => n_("How far around the light the picture is looked at (in % of the height)"),
        "threshold" => n_("From this brightness on, the picture counts as a light"),
        "contrast" => n_("How much brighter than what is around it a light must be. A white wall or the sky does not stand out: raise it if the flare lights up on them"),
        "smallest" => n_("Lights smaller than this (in % of the height) count less and less: raise it to leave out glints and small writings"),
        "depth" => n_("A light that looks small, far away, makes a smaller flare; it grows as the light comes nearer. For a flare that sticks to the light, or for several lights"),
        "stick" => n_("The flare moves onto the brightest part of the zone"),
        "sampled" => n_("The flare takes the color of the light in the picture"),
        _ => return None,
    })
}

// ---------------------------------------------------------------------------------------------
// Elements

/// What an element of a flare is.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub enum Kind {
    Glow,
    Rays,
    Glint,
    Starburst,
    Burst,
    Streak,
    Shimmer,
    Sparkle,
    Plasma,
    Ghost,
    Ghosts,
    Halo,
    Hoop,
    Caustic,
    Orbs,
    Lens,
    Diffraction,
    Picture,
}

/// The settings every element has, around its own ones.
macro_rules! element {
    ($name:ident, light: $light:expr, size: $size:expr, colors: $c1:expr, $c2:expr, at: $at:expr, toward: $toward:expr, [$($spec:expr),* $(,)?]) => {
        const $name: &[ParamSpec] = &[
            ParamSpec::float("brightness", n_("Brightness"), "%", 0.0, 1000.0, $light),
            ParamSpec::float("size", n_("Size"), "%", 0.5, 1000.0, $size),
            ParamSpec::color("color", n_("Color"), $c1),
            ParamSpec::color("color_2", n_("Outer color"), $c2),
            ParamSpec::float("spectrum", n_("Rainbow"), "%", 0.0, 100.0, 0.0),
            $($spec,)*
            ParamSpec::float("distance", n_("Distance"), "%", -200.0, 400.0, $at),
            ParamSpec::float("offset_x", n_("Shift X"), "%", -200.0, 200.0, 0.0),
            ParamSpec::float("offset_y", n_("Shift Y"), "%", -200.0, 200.0, 0.0),
            ParamSpec::float("stretch", n_("Stretch"), "%", -100.0, 100.0, 0.0),
            ParamSpec::float("rotation", n_("Rotation"), "°", -360.0, 360.0, 0.0),
            ParamSpec::float("spin", n_("Spin"), "°/s", -720.0, 720.0, 0.0),
            ParamSpec::toggle("toward", n_("Faces the light"), $toward),
            ParamSpec::float("where", n_("Center or edges"), "%", -100.0, 100.0, 0.0),
        ];
    };
}

const WHITE: [f32; 4] = [1.0, 1.0, 1.0, 1.0];
const WARM: [f32; 4] = [1.0, 0.94, 0.84, 1.0];
const ORANGE: [f32; 4] = [1.0, 0.62, 0.3, 1.0];
const BLUE: [f32; 4] = [0.35, 0.6, 1.0, 1.0];
const SKY: [f32; 4] = [0.6, 0.8, 1.0, 1.0];

const BLADES: ParamSpec = ParamSpec::count("blades", n_("Blades of the iris"), 0.0, 16.0, 6.0);
const ROUNDNESS: ParamSpec = ParamSpec::float("roundness", n_("Roundness"), "%", 0.0, 100.0, 15.0);
const EDGE: ParamSpec = ParamSpec::float("softness", n_("Softness"), "%", 0.0, 100.0, 12.0);
const RIM: ParamSpec = ParamSpec::float("rim", n_("Rim"), "%", 0.0, 100.0, 25.0);
const FILL: ParamSpec = ParamSpec::float("fill", n_("Filling"), "%", 0.0, 100.0, 60.0);
const GRADIENT: ParamSpec = ParamSpec::float("gradient", n_("Gradient"), "%", -100.0, 100.0, 40.0);
const FRINGE: ParamSpec = ParamSpec::float("fringe", n_("Color fringes"), "%", 0.0, 100.0, 25.0);
const SEED: ParamSpec = ParamSpec::count("seed", n_("Seed"), 0.0, 999.0, 1.0);
const SHIMMER: ParamSpec = ParamSpec::float("shimmer", n_("Shimmer"), "%", 0.0, 100.0, 0.0);
const SHIMMER_SPEED: ParamSpec = ParamSpec::float("shimmer_speed", n_("Shimmer speed"), "%", 0.0, 1000.0, 100.0);
const RANDOM_LENGTH: ParamSpec = ParamSpec::float("irregularity", n_("Irregularity"), "%", 0.0, 100.0, 60.0);

element!(GLOW, light: 100.0, size: 120.0, colors: WARM, ORANGE, at: 0.0, toward: false, [ParamSpec::float("softness", n_("Softness"), "%", 0.0, 100.0, 45.0)]);
element!(RAYS, light: 60.0, size: 60.0, colors: WARM, ORANGE, at: 0.0, toward: false, [
    ParamSpec::count("count", n_("Count"), 2.0, 240.0, 60.0),
    RANDOM_LENGTH,
    ParamSpec::float("thickness", n_("Thickness"), "%", 0.5, 100.0, 35.0),
    ParamSpec::float("hollow", n_("Hollow"), "%", 0.0, 95.0, 0.0),
    SHIMMER,
    SHIMMER_SPEED,
    SEED,
]);
element!(GLINT, light: 100.0, size: 70.0, colors: WHITE, SKY, at: 0.0, toward: false, [
    ParamSpec::count("count", n_("Points"), 2.0, 24.0, 4.0),
    ParamSpec::float("thickness", n_("Thickness"), "%", 0.5, 100.0, 10.0),
    ParamSpec::float("second", n_("Every other point"), "%", 0.0, 100.0, 100.0),
    SHIMMER,
    SHIMMER_SPEED,
]);
element!(STARBURST, light: 100.0, size: 80.0, colors: WARM, ORANGE, at: 0.0, toward: false, [
    ParamSpec::count("blades", n_("Blades of the iris"), 3.0, 18.0, 7.0),
    ParamSpec::float("thickness", n_("Thickness"), "%", 0.5, 100.0, 14.0),
    ParamSpec::float("split", n_("Split ends"), "%", 0.0, 100.0, 12.0),
    ParamSpec::float("irregularity", n_("Irregularity"), "%", 0.0, 100.0, 25.0),
    SHIMMER,
    SHIMMER_SPEED,
    SEED,
]);
element!(BURST, light: 150.0, size: 45.0, colors: [1.0, 0.95, 0.75, 1.0], [1.0, 0.45, 0.1, 1.0], at: 0.0, toward: false, [
    ParamSpec::count("count", n_("Points"), 3.0, 24.0, 7.0),
    ParamSpec::float("irregularity", n_("Irregularity"), "%", 0.0, 100.0, 60.0),
    ParamSpec::float("thickness", n_("Thickness"), "%", 0.5, 100.0, 40.0),
    ParamSpec::float("changes", n_("New shapes per second"), "", 0.0, 60.0, 0.0),
    SEED,
]);
element!(STREAK, light: 100.0, size: 180.0, colors: SKY, BLUE, at: 0.0, toward: false, [
    ParamSpec::float("thickness", n_("Thickness"), "%", 0.05, 60.0, 2.5),
    ParamSpec::float("halo", n_("Halo"), "%", 0.0, 100.0, 35.0),
    ParamSpec::count("lines", n_("Fine lines"), 0.0, 24.0, 0.0),
    ParamSpec::float("spread", n_("Spread"), "%", 0.0, 100.0, 12.0),
    SEED,
]);
element!(SHIMMERS, light: 40.0, size: 90.0, colors: WHITE, SKY, at: 0.0, toward: false, [
    ParamSpec::count("count", n_("Count"), 8.0, 240.0, 140.0),
    ParamSpec::float("irregularity", n_("Irregularity"), "%", 0.0, 100.0, 80.0),
    ParamSpec::float("thickness", n_("Thickness"), "%", 0.5, 100.0, 25.0),
    ParamSpec::float("hollow", n_("Hollow"), "%", 0.0, 95.0, 25.0),
    ParamSpec::float("shimmer", n_("Shimmer"), "%", 0.0, 100.0, 60.0),
    SHIMMER_SPEED,
    SEED,
]);
element!(SPARKLE, light: 120.0, size: 60.0, colors: WHITE, SKY, at: 0.0, toward: false, [
    ParamSpec::count("count", n_("Count"), 3.0, 240.0, 70.0),
    ParamSpec::float("length", n_("Stroke length"), "%", 1.0, 100.0, 14.0),
    ParamSpec::float("thickness", n_("Thickness"), "%", 0.5, 100.0, 12.0),
    ParamSpec::float("hollow", n_("Hollow"), "%", 0.0, 95.0, 25.0),
    ParamSpec::float("shimmer", n_("Shimmer"), "%", 0.0, 100.0, 50.0),
    SHIMMER_SPEED,
    SEED,
]);
element!(PLASMA, light: 120.0, size: 60.0, colors: SKY, BLUE, at: 0.0, toward: false, [
    ParamSpec::float("detail", n_("Detail"), "%", 1.0, 100.0, 35.0),
    ParamSpec::float("contrast", n_("Contrast"), "%", 0.0, 100.0, 60.0),
    ParamSpec::float("speed", n_("Speed"), "%", 0.0, 1000.0, 100.0),
    SEED,
]);
element!(GHOST, light: 25.0, size: 22.0, colors: SKY, BLUE, at: 130.0, toward: false, [BLADES, ROUNDNESS, EDGE, RIM, FILL, GRADIENT, FRINGE]);
element!(GHOSTS, light: 25.0, size: 22.0, colors: ORANGE, BLUE, at: 0.0, toward: false, [
    ParamSpec::count("count", n_("Count"), 1.0, 60.0, 9.0),
    ParamSpec::float("from", n_("From"), "%", -200.0, 400.0, 30.0),
    ParamSpec::float("to", n_("To"), "%", -200.0, 400.0, 230.0),
    ParamSpec::float("variety", n_("Variety of sizes"), "%", 0.0, 100.0, 80.0),
    ParamSpec::float("colors", n_("Color variety"), "%", 0.0, 100.0, 25.0),
    ParamSpec::float("scatter", n_("Off the axis"), "%", 0.0, 100.0, 0.0),
    SEED,
    BLADES,
    ROUNDNESS,
    EDGE,
    RIM,
    FILL,
    GRADIENT,
    FRINGE,
]);
element!(HALO, light: 30.0, size: 90.0, colors: WHITE, WHITE, at: 0.0, toward: true, [
    ParamSpec::float("thickness", n_("Thickness"), "%", 0.5, 100.0, 12.0),
    ParamSpec::float("arc", n_("Arc"), "°", 5.0, 360.0, 360.0),
    ParamSpec::float("arc_softness", n_("Softness of the ends"), "%", 0.0, 100.0, 40.0),
    ParamSpec::float("texture", n_("Fine rays"), "%", 0.0, 100.0, 0.0),
    ParamSpec::count("count", n_("Number of rays"), 8.0, 600.0, 160.0),
    SEED,
]);
element!(HOOP, light: 45.0, size: 110.0, colors: SKY, BLUE, at: 0.0, toward: true, [
    ParamSpec::float("thickness", n_("Thickness"), "%", 0.5, 100.0, 45.0),
    ParamSpec::float("arc", n_("Arc"), "°", 5.0, 360.0, 150.0),
    ParamSpec::float("arc_softness", n_("Softness of the ends"), "%", 0.0, 100.0, 70.0),
    ParamSpec::float("texture", n_("Fine rays"), "%", 0.0, 100.0, 85.0),
    ParamSpec::count("count", n_("Number of rays"), 8.0, 600.0, 260.0),
    SEED,
]);
element!(CAUSTIC, light: 60.0, size: 30.0, colors: WARM, ORANGE, at: 170.0, toward: true, [
    ParamSpec::float("sharpness", n_("Sharpness"), "%", 0.0, 100.0, 60.0),
    ParamSpec::float("opening", n_("Crescent width"), "%", 0.0, 100.0, 45.0),
    ParamSpec::float("fill", n_("Filling"), "%", 0.0, 100.0, 12.0),
    FRINGE,
]);
element!(ORBS, light: 22.0, size: 9.0, colors: ORANGE, SKY, at: 60.0, toward: false, [
    ParamSpec::count("count", n_("Count"), 1.0, 120.0, 24.0),
    ParamSpec::float("spread", n_("Spread"), "%", 1.0, 400.0, 90.0),
    ParamSpec::float("variety", n_("Variety of sizes"), "%", 0.0, 100.0, 70.0),
    ParamSpec::float("colors", n_("Color variety"), "%", 0.0, 100.0, 20.0),
    ParamSpec::float("speed", n_("Speed"), "%", 0.0, 1000.0, 30.0),
    SEED,
    BLADES,
    ROUNDNESS,
    EDGE,
    RIM,
    FILL,
    GRADIENT,
    FRINGE,
]);
element!(LENS, light: 60.0, size: 160.0, colors: WARM, ORANGE, at: 0.0, toward: false, [
    ParamSpec::choice("on_lens", n_("On the lens"), &[n_("Dust"), n_("Scratches"), n_("Drops"), n_("Smudges"), n_("Frost"), n_("Grime"), n_("Fingerprints"), n_("Hairs")], 0),
    ParamSpec::float("amount", n_("Quantity"), "%", 1.0, 100.0, 50.0),
    ParamSpec::float("grain", n_("Size of the marks"), "%", 5.0, 500.0, 100.0),
    SEED,
]);

element!(DIFFRACTION, light: 100.0, size: 110.0, colors: WHITE, WHITE, at: 0.0, toward: false, [
    ParamSpec::count("blades", n_("Blades of the iris"), 0.0, 16.0, 7.0),
    ROUNDNESS,
    ParamSpec::float("dust", n_("Dust on the glass"), "%", 0.0, 100.0, 40.0),
    ParamSpec::float("reach", n_("Length of the rays"), "%", 0.0, 100.0, 60.0),
    ParamSpec::float("natural", n_("Its own colors"), "%", 0.0, 100.0, 100.0),
    SEED,
]);
element!(PICTURE, light: 100.0, size: 100.0, colors: WHITE, WHITE, at: 0.0, toward: false, [
    ParamSpec::picture("file", n_("Picture")),
    ParamSpec::choice("laid", n_("Laid"), &[n_("At its place on the axis"), n_("Over the whole lens")], 0),
    ParamSpec::float("feather", n_("Soft edges"), "%", 0.0, 100.0, 0.0),
    ParamSpec::float("natural", n_("Its own colors"), "%", 0.0, 100.0, 100.0),
]);

/// The section of an element's settings where it goes and how it turns (see
/// [`crate::fx::sections`]).
pub const ELEMENT_SECTIONS: &[(&str, &str)] = &[("distance", n_("Placement"))];

/// What the settings of an element do, where their name is not enough.
pub fn element_tip(param: &str) -> Option<&'static str> {
    Some(match param {
        "size" => n_("In % of the height of the picture"),
        "color_2" => n_("The color goes from the first one, in the middle, to this one"),
        "spectrum" => n_("How much the colors of the rainbow replace its own"),
        "distance" => n_("Where it is on the axis: 0 % on the light, 100 % on the center of the lens, 200 % as far on the other side"),
        "offset_x" | "offset_y" => n_("Beside the axis, in % of the height of the picture"),
        "stretch" => n_("Above zero, wider; below, taller"),
        "toward" => n_("It turns so as to keep looking at the center of the lens"),
        "where" => n_("Above zero, it only shows when the light nears the edges of the picture; below, only near the middle"),
        "second" => n_("How long every other point is: at 0 %, half as many points"),
        "split" => n_("Each branch opens in two at its end"),
        "blades" => n_("How many sides the shape has; under 3, a circle"),
        "roundness" => n_("From straight sides to a circle"),
        "gradient" => n_("Above zero, brighter on one side; below, on the other"),
        "scatter" => n_("How far from the axis the ghosts may be"),
        "changes" => n_("The shape changes this many times a second: a burst of fire. 0: it stays the same"),
        "irregularity" => n_("How different they are from one another"),
        "hollow" => n_("The part left empty around the light"),
        "dust" => n_("Dust and scratches bend the light too: they add fine rays between the branches"),
        "natural" => n_("At 0 %, grey: only the colors chosen above show"),
        "laid" => n_("Over the whole lens: the picture covers everything and only shows near the light, like dirt on the glass. The size is then how far the light reveals it"),
        _ => return None,
    })
}

impl Kind {
    pub const ALL: [Kind; 18] = [
        Kind::Glow,
        Kind::Rays,
        Kind::Glint,
        Kind::Starburst,
        Kind::Diffraction,
        Kind::Burst,
        Kind::Streak,
        Kind::Shimmer,
        Kind::Sparkle,
        Kind::Plasma,
        Kind::Ghost,
        Kind::Ghosts,
        Kind::Halo,
        Kind::Hoop,
        Kind::Caustic,
        Kind::Orbs,
        Kind::Lens,
        Kind::Picture,
    ];

    /// Its name in a project.
    pub fn id(self) -> &'static str {
        match self {
            Kind::Glow => "glow",
            Kind::Rays => "rays",
            Kind::Glint => "glint",
            Kind::Starburst => "starburst",
            Kind::Burst => "burst",
            Kind::Streak => "streak",
            Kind::Shimmer => "shimmer",
            Kind::Sparkle => "sparkle",
            Kind::Plasma => "plasma",
            Kind::Ghost => "ghost",
            Kind::Ghosts => "ghosts",
            Kind::Halo => "halo",
            Kind::Hoop => "hoop",
            Kind::Caustic => "caustic",
            Kind::Orbs => "orbs",
            Kind::Lens => "lens",
            Kind::Diffraction => "diffraction",
            Kind::Picture => "picture",
        }
    }

    pub fn of(id: &str) -> Option<Kind> {
        Kind::ALL.into_iter().find(|k| k.id() == id)
    }

    /// Its name in the interface, to be translated.
    pub fn name(self) -> &'static str {
        match self {
            Kind::Glow => n_("Glow"),
            Kind::Rays => n_("Light rays"),
            Kind::Glint => n_("Glint"),
            Kind::Starburst => n_("Star of the iris"),
            Kind::Burst => n_("Burst"),
            Kind::Streak => n_("Streak"),
            Kind::Shimmer => n_("Shimmer"),
            Kind::Sparkle => n_("Sparks"),
            Kind::Plasma => n_("Plasma"),
            Kind::Ghost => n_("Lens ghost"),
            Kind::Ghosts => n_("Row of ghosts"),
            Kind::Halo => n_("Halo"),
            Kind::Hoop => n_("Hoop"),
            Kind::Caustic => n_("Crescent"),
            Kind::Orbs => n_("Bokeh"),
            Kind::Lens => n_("Dirty lens"),
            Kind::Diffraction => n_("Diffraction"),
            Kind::Picture => n_("Your picture"),
        }
    }

    /// What it is, in a few words, to be translated.
    pub fn hint(self) -> &'static str {
        match self {
            Kind::Glow => n_("The soft light around the source, from a hot core to a wide haze"),
            Kind::Rays => n_("Fine rays of all lengths around the light"),
            Kind::Glint => n_("A star with a few long points: 4, 6 or 8"),
            Kind::Starburst => n_("The star drawn by the blades of the iris around a strong light"),
            Kind::Burst => n_("Thick pointed flames: a gunshot, an explosion, an impact"),
            Kind::Streak => n_("The long line of the anamorphic lenses of cinema"),
            Kind::Shimmer => n_("A ring of very fine rays that never stop moving"),
            Kind::Sparkle => n_("Small bright strokes scattered around the light"),
            Kind::Plasma => n_("A cloud of energy that boils"),
            Kind::Ghost => n_("One reflection of the iris, placed where you want on the axis"),
            Kind::Ghosts => n_("Many reflections of the iris along the axis, all different"),
            Kind::Halo => n_("A ring around the light, plain or in the colors of the rainbow"),
            Kind::Hoop => n_("A wide arc made of fine rays, on the side of the lens center"),
            Kind::Caustic => n_("A bright crescent, the light bent by the edge of a lens"),
            Kind::Orbs => n_("Out-of-focus discs scattered in the picture"),
            Kind::Lens => n_("Dust, scratches, drops, smudges, frost, grime, fingerprints or hairs, lit by the light"),
            Kind::Diffraction => n_("The star of a real lens, worked out from its iris and the dust on its glass"),
            Kind::Picture => n_("An image of yours laid in the light: a texture, a photo of dirt, a logo"),
        }
    }

    /// Whether it is made by the lens (reflections, dirt), not by the light itself.
    pub fn is_lens(self) -> bool {
        matches!(self, Kind::Ghost | Kind::Ghosts | Kind::Halo | Kind::Hoop | Kind::Caustic | Kind::Orbs | Kind::Lens | Kind::Picture)
    }

    /// Its settings.
    pub fn specs(self) -> &'static [ParamSpec] {
        match self {
            Kind::Glow => GLOW,
            Kind::Rays => RAYS,
            Kind::Glint => GLINT,
            Kind::Starburst => STARBURST,
            Kind::Burst => BURST,
            Kind::Streak => STREAK,
            Kind::Shimmer => SHIMMERS,
            Kind::Sparkle => SPARKLE,
            Kind::Plasma => PLASMA,
            Kind::Ghost => GHOST,
            Kind::Ghosts => GHOSTS,
            Kind::Halo => HALO,
            Kind::Hoop => HOOP,
            Kind::Caustic => CAUSTIC,
            Kind::Orbs => ORBS,
            Kind::Lens => LENS,
            Kind::Diffraction => DIFFRACTION,
            Kind::Picture => PICTURE,
        }
    }
}

/// One element of a flare.
#[derive(Clone, Debug, PartialEq)]
pub struct Element {
    pub kind: Kind,
    /// Given by hand; empty, the name of its kind.
    pub name: String,
    pub on: bool,
    /// Only the elements in solo show, if any is.
    pub solo: bool,
    /// The settings that are not at their default.
    pub values: ParamValues,
}

impl Element {
    pub fn new(kind: Kind) -> Self {
        Element { kind, name: String::new(), on: true, solo: false, values: ParamValues::new() }
    }

    pub fn params(&self) -> Params<'_> {
        Params::new(self.kind.specs(), &self.values)
    }
}

/// The name of the setting `id` of the element at `i` among the values of the effect.
pub fn key(i: usize, id: &str) -> String {
    format!("{i:02}.{id}")
}

/// The element and the setting that `key` names.
fn split_key(key: &str) -> Option<(usize, &str)> {
    let (i, id) = key.split_once('.')?;
    if i.len() != 2 || !i.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    Some((i.parse().ok()?, id))
}

/// The mark of a flare emptied by hand.
const EMPTY: &str = "empty";

/// The elements in the values of an Open Flare, first to last: those of the first ready-made flare
/// if it has none and was not emptied.
pub fn elements(values: &ParamValues) -> Vec<Element> {
    let mut out: Vec<(usize, Option<Element>)> = Vec::new();
    for (key, v) in values {
        let Some((i, id)) = split_key(key) else { continue };
        if out.last().is_none_or(|(k, _)| *k != i) {
            let kind = match values.get(&self::key(i, "kind")) {
                Some(ParamValue::Text(k)) => Kind::of(k),
                _ => None,
            };
            out.push((i, kind.map(Element::new)));
        }
        let Some((_, Some(e))) = out.last_mut() else { continue };
        match (id, v) {
            ("name", ParamValue::Text(name)) => e.name = name.clone(),
            ("on", ParamValue::Toggle(on)) => e.on = *on,
            ("solo", ParamValue::Toggle(solo)) => e.solo = *solo,
            _ if e.kind.specs().iter().any(|s| s.id == id) => {
                e.values.insert(id.to_owned(), v.clone());
            }
            _ => {}
        }
    }
    let out: Vec<Element> = out.into_iter().filter_map(|(_, e)| e).take(MOST).collect();
    if out.is_empty() && !matches!(values.get(EMPTY), Some(ParamValue::Toggle(true))) {
        return LOOKS[0].elements();
    }
    out
}

/// Puts `list` in the values of an Open Flare, in place of its elements.
pub fn set_elements(values: &mut ParamValues, list: &[Element]) {
    values.retain(|k, _| split_key(k).is_none());
    values.remove(EMPTY);
    if list.is_empty() {
        values.insert(EMPTY.to_owned(), true.into());
    }
    for (i, e) in list.iter().take(MOST).enumerate() {
        values.insert(key(i, "kind"), e.kind.id().into());
        if !e.name.is_empty() {
            values.insert(key(i, "name"), e.name.as_str().into());
        }
        if !e.on {
            values.insert(key(i, "on"), false.into());
        }
        if e.solo {
            values.insert(key(i, "solo"), true.into());
        }
        for (id, v) in &e.values {
            values.insert(key(i, id), v.clone());
        }
    }
}

/// The setting of an element that the value `name` of an Open Flare holds: the place of the
/// element in the stack, and the declaration of the setting.
pub fn element_setting(values: &ParamValues, name: &str) -> Option<(usize, &'static ParamSpec)> {
    let (i, id) = split_key(name)?;
    let Some(ParamValue::Text(kind)) = values.get(&key(i, "kind")) else { return None };
    Some((i, Kind::of(kind)?.specs().iter().find(|s| s.id == id)?))
}

/// The names of the elements in the interface: the ones given by hand, or those of their kinds,
/// numbered when there are several.
pub fn names(list: &[Element]) -> Vec<String> {
    let name = |e: &Element| if e.name.is_empty() { rveg_core::i18n::tr(e.kind.name()).to_owned() } else { e.name.clone() };
    let bare: Vec<String> = list.iter().map(name).collect();
    let same = |upto: usize, n: &str| bare[..upto].iter().filter(|b| *b == n).count();
    bare.iter().enumerate().map(|(i, n)| if same(bare.len(), n) > 1 { format!("{n} {}", same(i, n) + 1) } else { n.clone() }).collect()
}

/// The flare without what it reads in the picture: what its thumbnails show.
pub fn unmoved(values: &ParamValues) -> ParamValues {
    let mut out = values.clone();
    out.insert("react".to_owned(), ParamValue::Choice(0));
    out.insert("stick".to_owned(), false.into());
    for (id, v) in [("lights", 1.0), ("sampled", 0.0)] {
        out.insert(id.to_owned(), v.into());
    }
    out
}

/// Only the element at `i`, shown whether it is on or not.
pub fn alone(values: &ParamValues, i: usize) -> ParamValues {
    let mut out = unmoved(values);
    let one: Vec<Element> = elements(values).into_iter().skip(i).take(1).map(|e| Element { name: String::new(), on: true, solo: false, ..e }).collect();
    set_elements(&mut out, &one);
    out
}

/// Another flare of the same family as `values`: other random draws, the sizes, distances and
/// colors a little different. What is animated stays as it is.
pub fn variation(values: &ParamValues, seed: u32) -> ParamValues {
    let mut out = values.clone();
    let mut list = elements(values);
    for (i, e) in list.iter_mut().enumerate() {
        let i = i as u32;
        for (k, spec) in e.kind.specs().iter().enumerate() {
            let r = random(i, seed, k as u32 + 40);
            let now = match e.values.get(spec.id) {
                Some(ParamValue::Float(v)) if v.is_animated() => continue,
                Some(ParamValue::Float(v)) => v.keys()[0].value,
                None => match spec.default_value() {
                    ParamValue::Float(v) => v.keys()[0].value,
                    _ => continue,
                },
                _ => continue,
            };
            let rveg_core::ParamKind::Float { min, max, .. } = spec.kind else { continue };
            let v = match spec.id {
                "seed" => (r * 999.0).round(),
                "size" | "thickness" => now * (0.75 + 0.5 * r),
                "brightness" => now * (0.8 + 0.4 * r),
                "distance" if now != 0.0 => now * (0.75 + 0.5 * r),
                "from" | "to" => now + (r - 0.5) * 60.0,
                "count" if now > 24.0 => (now * (0.7 + 0.6 * r)).round(),
                _ => continue,
            };
            e.values.insert(spec.id.to_owned(), v.clamp(min, max).into());
        }
    }
    if !matches!(values.get("hue"), Some(ParamValue::Float(v)) if v.is_animated()) {
        out.insert("hue".to_owned(), ((random(0, seed, 39) - 0.5) * 50.0).into());
    }
    set_elements(&mut out, &list);
    out
}

/// An Open Flare in the place of a flare of before ([`FORMER`]): its light, its brightness and its
/// color, with their keyframes.
pub fn from_former(old: &ParamValues) -> ParamValues {
    let mut out = LOOKS[0].values();
    for id in ["center_x", "center_y", crate::fx::MIX.id] {
        out.extend(old.get(id).map(|v| (id.to_owned(), v.clone())));
    }
    if let Some(c) = old.get("color") {
        out.insert("tint".to_owned(), c.clone());
    }
    if let Some(ParamValue::Float(v)) = old.get("strength") {
        // From 1 to 100 %.
        let keys = v.keys().iter().map(|k| rveg_core::Keyframe { value: k.value * 100.0, ..k.clone() });
        let v = if v.is_animated() { rveg_core::Envelope::from_keys(keys).animated() } else { rveg_core::Envelope::constant(v.keys()[0].value * 100.0) };
        out.insert("intensity".to_owned(), ParamValue::Float(v));
    }
    out
}

/// Which flare of the library the values come from.
const LOOK: &str = "look";

/// The key in the library of the flare `values` come from (a [`Look`]'s `id`, or what
/// [`set_look`] gave).
pub fn look(values: &ParamValues) -> Option<&str> {
    match values.get(LOOK) {
        Some(ParamValue::Text(id)) => Some(id),
        // As it is without any element.
        _ => values.keys().all(|k| split_key(k).is_none() && k != EMPTY).then_some(LOOKS[0].id),
    }
}

pub fn set_look(values: &mut ParamValues, key: &str) {
    values.insert(LOOK.to_owned(), key.into());
}

/// The flare that the values of something else carry (the lens flare transition): elements of its
/// own, or the ready-made one whose name is there; at rest, it reads nothing in the picture.
pub fn carried(values: &ParamValues) -> ParamValues {
    let own = values.keys().any(|k| k == EMPTY || split_key(k).is_some());
    let named = |id: &str| LOOKS.iter().find(|l| l.id == id);
    let v = if own { values.clone() } else { named(carried_look(values)).or(named(CARRIED)).unwrap_or(&LOOKS[0]).values() };
    unmoved(&v)
}

/// The flare carried when nothing says which.
const CARRIED: &str = "flare.midday_sun";

/// The key in the library of the flare that `values` carry.
pub fn carried_look(values: &ParamValues) -> &str {
    match values.get(LOOK) {
        Some(ParamValue::Text(id)) => id,
        _ => CARRIED,
    }
}

/// Puts the flare `new` among the values of something that carries one, in the place of the one there
/// is: its elements and the settings of the whole, except those that say where it is.
pub fn carry(values: &mut ParamValues, new: &ParamValues, own: &[ParamSpec]) {
    let settings = |k: &str| k == LOOK || OpenFlare::INFO.params.iter().any(|s| s.id == k);
    let theirs = |k: &str| own.iter().any(|s| s.id == k);
    values.retain(|k, _| k != EMPTY && split_key(k).is_none() && (theirs(k) || !settings(k)));
    values.extend(new.iter().filter(|(k, _)| !theirs(k) && !PLACE.contains(&k.as_str())).map(|(k, v)| (k.clone(), v.clone())));
}

/// The color of a flare on the whole: that of its first glow, mostly around it, at full brightness.
pub fn hue_of(values: &ParamValues) -> [f32; 3] {
    let list = elements(values);
    let Some(e) = list.iter().find(|e| e.on && e.kind == Kind::Glow).or(list.first()) else { return [1.0; 3] };
    let p = e.params();
    let (a, b) = (p.color("color"), p.color("color_2"));
    let c: [f32; 3] = std::array::from_fn(|i| 0.3 * a[i] + 0.7 * b[i]);
    let top = c[0].max(c[1]).max(c[2]).max(1e-3);
    c.map(|v| (v / top).powf(1.3))
}

/// A family of ready-made flares.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub enum Family {
    Natural,
    Cinema,
    Gaming,
    Energy,
    Lamps,
    Vintage,
    Subtle,
    Titles,
}

impl Family {
    pub const ALL: [Family; 8] = [Family::Natural, Family::Cinema, Family::Gaming, Family::Energy, Family::Lamps, Family::Vintage, Family::Subtle, Family::Titles];

    pub fn name(self) -> &'static str {
        match self {
            Family::Natural => n_("Natural light"),
            Family::Cinema => n_("Cinema"),
            Family::Gaming => n_("Gaming"),
            Family::Energy => n_("Energy"),
            Family::Lamps => n_("Lamps"),
            Family::Vintage => n_("Vintage"),
            Family::Subtle => n_("Subtle"),
            Family::Titles => n_("Titles and glints"),
        }
    }
}

type Values = &'static [(&'static str, PresetValue)];

/// A ready-made flare.
#[derive(Debug)]
pub struct Look {
    pub id: &'static str,
    pub name: &'static str,
    pub family: Family,
    /// The settings of the whole flare that are not at their default.
    pub settings: Values,
    pub stack: &'static [(Kind, Values)],
}

impl Look {
    pub fn elements(&self) -> Vec<Element> {
        let of = |v: Values| v.iter().map(|(k, v)| ((*k).to_owned(), (*v).into())).collect();
        self.stack.iter().map(|(kind, v)| Element { values: of(v), ..Element::new(*kind) }).collect()
    }

    /// All its values: the settings of the whole flare and the elements.
    pub fn values(&self) -> ParamValues {
        let mut values = rveg_core::params::defaults(OpenFlare::INFO.params);
        values.extend(self.settings.iter().map(|(k, v)| ((*k).to_owned(), (*v).into())));
        set_elements(&mut values, &self.elements());
        values.insert(LOOK.to_owned(), self.id.into());
        values
    }

    pub fn plugin(&self) -> PluginRef {
        PluginRef::new(ID, self.values())
    }
}

/// The settings that say where the flare is and how it is laid, kept when another ready-made flare
/// takes its place.
pub const PLACE: [&str; 18] =
    ["mix", "center_x", "center_y", "lens_x", "lens_y", "intensity", "size", "blend", "react", "lights", "zone", "threshold", "smoothness", "contrast", "smallest", "stick", "depth", "sampled"];

/// `new` (a ready-made flare, or one of the user's) put in the place of the flare `old`: its light
/// stays where it is, with its keyframes.
pub fn replaced(old: &ParamValues, new: &ParamValues) -> ParamValues {
    let mut out = new.clone();
    for id in PLACE {
        // A ready-made flare that reacts to the picture comes with it.
        if let Some(v) = old.get(id)
            && (id.starts_with("center") || id.starts_with("lens") || new.get(id).is_none_or(|n| OpenFlare::INFO.params.iter().any(|s| s.id == id && s.default_value() == *n)))
        {
            out.insert(id.to_owned(), v.clone());
        }
    }
    out
}

// ---------------------------------------------------------------------------------------------
// Shapes

const S_GLOW: u32 = 0;
const S_RAYS: u32 = 1;
const S_STREAK: u32 = 2;
const S_IRIS: u32 = 3;
const S_RING: u32 = 4;
const S_CAUSTIC: u32 = 5;
const S_PLASMA: u32 = 6;
const S_LENS: u32 = 7;
const S_PICTURE: u32 = 8;

/// Values per shape in the table of `fx_open_flare`, in the order of [`Shape::table`].
pub const STRIDE: usize = 32;
/// Values per ray ([`Shape::rays`]): how far off its place (in steps), the cosine and sine of its
/// angle, its length, its half width, its brightness, and where it starts.
pub const RAY: usize = 7;

/// A mark on the lens: it stays where it is, and each light reveals it from nearer or farther.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Mark {
    /// Not one: a shape that goes with its light.
    No,
    /// Lit as a whole.
    Speck,
    /// A scratch, which shines when it runs around the light, as those of a car's paint.
    Scratch,
    /// One picture over the whole lens, lit point by point.
    Sheet,
}

/// One shape as drawn: its center (pixels), the matrix that turns pixels into its own coordinates
/// (reach 1), how much of the light's shift it follows, its inner and outer colors times its
/// brightness (linear light), how much of the rainbow, the values of its form, its rays, and how
/// far it reaches from its center. Then what depends on where the light is: whether it turns to the
/// center of the lens, how much it keeps to the middle or to the edges, and for a mark of the lens
/// how far the light reveals it (pixels). Last, the picture it lays, and the size of it to read.
#[derive(Clone, Debug, PartialEq)]
pub struct Shape {
    pub form: u32,
    pub x: f32,
    pub y: f32,
    pub m: [f32; 4],
    pub follow: f32,
    pub c1: [f32; 3],
    pub c2: [f32; 3],
    pub spectrum: f32,
    pub p: [f32; 9],
    pub rays: Vec<[f32; RAY]>,
    pub reach: [f32; 2],
    toward: bool,
    shown: f32,
    mark: Mark,
    reveal: f32,
    picture: Option<(Arc<Matter>, usize)>,
}

impl Shape {
    fn table(&self, rays: usize, picture: usize) -> [f32; STRIDE] {
        let mut t = [0f32; STRIDE];
        t[..8].copy_from_slice(&[self.form as f32, self.x, self.y, self.m[0], self.m[1], self.m[2], self.m[3], self.follow]);
        t[8..11].copy_from_slice(&self.c1);
        t[11..14].copy_from_slice(&self.c2);
        t[14] = self.spectrum;
        t[15..24].copy_from_slice(&self.p);
        if let Some((m, level)) = &self.picture {
            let size = &m.levels[*level];
            t[15..18].copy_from_slice(&[picture as f32, size.w as f32, size.h as f32]);
        }
        t[24] = rays as f32;
        t[25] = self.rays.len() as f32;
        t[26] = self.shown;
        t[27] = self.reveal;
        t[28] = self.mark as u32 as f32;
        t[29..31].copy_from_slice(&self.reach);
        t[31] = if self.toward { 1.0 } else { 0.0 };
        t
    }

    fn is_mark(&self) -> bool {
        self.mark != Mark::No
    }
}

fn smooth01(t: f32) -> f32 {
    t * t * (3.0 - 2.0 * t)
}

fn ramp(v: f32, from: f32, to: f32) -> f32 {
    smooth01(((v - from) / (to - from).max(1e-5)).clamp(0.0, 1.0))
}

fn bump(u: f32, center: f32, width: f32) -> f32 {
    let t = (u - center) / width;
    (1.0 - t * t).max(0.0)
}

/// The color of the rainbow at `u`, violet (0) to red (1) (`of_spectral`).
pub(crate) fn spectral(u: f32) -> [f32; 3] {
    [1.7 * bump(u, 0.82, 0.36) + 0.5 * bump(u, 0.02, 0.16), 1.45 * bump(u, 0.5, 0.31), 1.8 * bump(u, 0.18, 0.28)]
}

/// The color of a shape: inner to outer at `t`, taking the rainbow's at `u` (`of_color`).
fn color(s: &Shape, t: f32, u: f32) -> [f32; 3] {
    let k = t.clamp(0.0, 1.0);
    let mut c = [0f32; 3];
    let rainbow = if s.spectrum > 0.0 { spectral(u) } else { [1.0; 3] };
    for i in 0..3 {
        c[i] = (s.c1[i] + (s.c2[i] - s.c1[i]) * k) * (1.0 + (rainbow[i] - 1.0) * s.spectrum);
    }
    c
}

/// Noise around a circle of `count` cells at `f` (in cells), the same at both ends (`of_around`).
fn around(f: f32, count: f32, salt: u32) -> f32 {
    let i = f.floor();
    let at = |k: f32| (cell_noise((k - count * (k / count).floor()) as u32, 0, salt) >> 8) as f32 / 16_777_216.0;
    let (a, b) = (at(i), at(i + 1.0));
    a + (b - a) * smooth01(f - i)
}

/// `form` with an iris of `blades`: how far the point is, 1 on the outline (`of_iris`).
fn iris(lx: f32, ly: f32, r: f32, blades: f32, roundness: f32) -> f32 {
    if blades < 2.5 || r < 1e-5 {
        return r;
    }
    let step = TAU / blades;
    let a = ly.atan2(lx);
    let off = a - step * (a / step + 0.5).floor();
    let flat = r * off.cos() / (step * 0.5).cos();
    flat + (r - flat) * roundness
}

/// How much an element that keeps to the middle or to the edges shows, for a light `away` from the
/// center of the lens (`of_there`).
fn there(shown: f32, away: f32) -> f32 {
    let c = smooth01(away);
    if shown >= 0.0 { 1.0 - shown + shown * c } else { 1.0 + shown - shown * (1.0 - c) }
}

/// How much the light, at `at` in the picture and showing as `l`, reveals the mark `s` at (`x`, `y`)
/// (`of_reveal`).
fn reveal(s: &Shape, l: &Light, at: [f32; 2], x: f32, y: f32) -> f32 {
    let (cx, cy) = if s.mark == Mark::Sheet { (x, y) } else { (s.x, s.y) };
    let (dx, dy) = (cx - at[0] - l.shift[0], cy - at[1] - l.shift[1]);
    let d = (dx * dx + dy * dy).sqrt();
    let far = d / (s.reveal * l.scale).max(1.0);
    let mut k = (1.0 - far * far).max(0.0);
    k *= k;
    if s.mark == Mark::Scratch {
        let long = (s.m[0] * s.m[0] + s.m[1] * s.m[1]).sqrt().max(1e-9);
        let across = (s.m[0] * dy - s.m[1] * dx).abs() / (long * d.max(1e-3));
        k *= across * across * across * across;
    }
    k
}

/// The light that `s` brings at the pixel center (`x`, `y`): that of the light `l`, or for a mark of
/// the lens that of all of them. `at`: where the light is without its shift (`of_lit`).
fn lit(s: &Shape, x: f32, y: f32, l: &Light, all: &[Light], at: [f32; 2]) -> [f32; 3] {
    let mut c = shape_light(s, x, y, l);
    if c == [0.0; 3] {
        return c;
    }
    if s.is_mark() {
        let mut sum = [0f32; 3];
        for l in all {
            let k = there(s.shown, l.away) * reveal(s, l, at, x, y);
            (0..3).for_each(|i| sum[i] += l.color[i] * k);
        }
        (0..3).for_each(|i| c[i] *= sum[i]);
    } else {
        let k = there(s.shown, l.away);
        (0..3).for_each(|i| c[i] *= l.color[i] * k);
    }
    c
}

/// What the form of `s` brings at the pixel center (`x`, `y`) for the light `l` (`of_shape`).
fn shape_light(s: &Shape, x: f32, y: f32, l: &Light) -> [f32; 3] {
    let (mut dx, mut dy) = (x - s.x, y - s.y);
    if !s.is_mark() {
        (dx, dy) = ((dx - l.shift[0] * s.follow) / l.scale, (dy - l.shift[1] * s.follow) / l.scale);
        if s.toward {
            (dx, dy) = (dx * l.turn[0] + dy * l.turn[1], dy * l.turn[0] - dx * l.turn[1]);
        }
    }
    let (lx, ly) = (s.m[0] * dx + s.m[1] * dy, s.m[2] * dx + s.m[3] * dy);
    let r = (lx * lx + ly * ly).sqrt();
    let p = &s.p;
    let none = [0f32; 3];
    match s.form {
        S_GLOW => {
            if r >= 1.0 {
                return none;
            }
            let k = 1.0 - r * r;
            let e = p[0] * p[0];
            let v = k * k * e / (r * r + e);
            color(s, r.sqrt(), r).map(|c| c * v)
        }
        S_RAYS => {
            if r >= 1.0 || s.rays.is_empty() {
                return none;
            }
            let n = s.rays.len() as f32;
            let f = ly.atan2(lx) / TAU * n;
            let near = (f + 0.5).floor();
            let mut sum = none;
            let beside = if n < 2.5 { 0 } else { 1 };
            for d in -beside..=1i32 {
                let i = near + d as f32;
                let ray = &s.rays[(i - n * (i / n).floor()) as usize % s.rays.len()];
                let [off, cos, sin, len, half, gain, start] = *ray;
                let along = lx * cos + ly * sin;
                if along <= start || along >= len {
                    continue;
                }
                let u = (along - start) / (len - start);
                let needle = 1.0 - u;
                let petal = 2.6 * u.sqrt() * (1.0 - u);
                let wide = half * (needle + (petal - needle) * p[0]);
                let w = wide.max(p[1]);
                let v = (ly * cos - lx * sin) / w;
                let q = 1.0 - v * v;
                if q <= 0.0 {
                    continue;
                }
                let apart = if n < 3.5 { 1.0 } else { 1.0 - smooth01((((f - i - off).abs() - 0.5) / 0.5).clamp(0.0, 1.0)) };
                let born = if p[3] > 0.0 { smooth01((u / p[3]).min(1.0)) } else { 1.0 };
                let k = q * q * (wide / w) * (p[2] * (1.0 - u).max(1e-6).log2()).exp2() * gain * apart * born;
                let c = color(s, along, u);
                for (sum, c) in sum.iter_mut().zip(c) {
                    *sum += c * k;
                }
            }
            sum
        }
        S_STREAK => {
            let ax = lx.abs();
            if ax >= 1.0 {
                return none;
            }
            let w = 1.0 - 0.8 * ax * ax;
            let v = ly / w;
            let q = 1.0 - v * v;
            if q <= 0.0 {
                return none;
            }
            // A line as fine as light on film, in its halo.
            let q4 = q * q * q * q;
            let along = (1.0 - ax) * (1.0 - ax) * (0.12 / (0.12 + ax) * 0.6 + 0.4);
            let k = along * (q4 * q4 * q4 + 0.6 * p[0] * q * q * q);
            color(s, ax * 1.6, ax).map(|c| c * k)
        }
        S_IRIS => {
            let q = iris(lx, ly, r, p[0], p[1]);
            let top = 1.0 + p[5];
            if q >= top {
                return none;
            }
            let c = color(s, q * q, 0.5 + 0.5 * lx);
            let mut out = none;
            for (i, out) in out.iter_mut().enumerate() {
                let qc = q / (1.0 + p[5] * (1.0 - i as f32));
                if qc >= 1.0 {
                    continue;
                }
                let body = 1.0 - ramp(qc, 1.0 - p[2], 1.0);
                let fill = if p[4] >= 0.0 { 1.0 - p[4] + p[4] * qc * qc } else { 1.0 + p[4] * qc * qc };
                let t = (qc - (1.0 - p[2] * 0.5 - p[7])) / p[7];
                let rim = (1.0 - t * t).max(0.0);
                *out = c[i] * (body * fill * p[6] + rim * rim * p[3]) * (1.0 + p[8] * lx.clamp(-1.0, 1.0));
            }
            out
        }
        S_RING => {
            let t = (r - (1.0 - p[0])) / p[0];
            let q = 1.0 - t * t;
            if q <= 0.0 {
                return none;
            }
            let a = ly.atan2(lx);
            let mut k = q * q;
            if p[1] < PI {
                k *= 1.0 - ramp(a.abs(), p[1] - p[2], p[1] + 1e-3);
            }
            if p[3] > 0.0 && k > 0.0 {
                let f = (a / TAU + 0.5) * p[4];
                let n = around(f, p[4], p[5] as u32) * (0.4 + 0.6 * around(f * 3.0, p[4] * 3.0, p[5] as u32 + 1));
                k *= 1.0 + (3.2 * n * n - 1.0) * p[3];
            }
            color(s, 0.5 + 0.5 * t, 0.5 + 0.5 * t).map(|c| c * k)
        }
        S_CAUSTIC => {
            let top = 1.0 + p[4];
            if r >= top {
                return none;
            }
            let side = if r > 1e-5 { 0.5 + 0.5 * lx / r } else { 0.5 };
            let lit = (p[1] * side.max(1e-6).log2()).exp2();
            let c = color(s, r, r);
            let mut out = none;
            for (i, out) in out.iter_mut().enumerate() {
                let q = r / (1.0 + p[4] * (1.0 - i as f32));
                if q >= 1.0 {
                    continue;
                }
                let body = 1.0 - ramp(q, 0.94, 1.0);
                *out = c[i] * body * ((p[0] * q.max(1e-6).log2()).exp2() * lit + p[2]);
            }
            out
        }
        S_PLASMA => {
            if r >= 1.0 {
                return none;
            }
            let (px, py) = (lx * p[0] + 64.0, ly * p[0] + 64.0);
            let salt = p[4] as u32;
            // Two clouds that slide over each other: it boils without going anywhere.
            let a = fbm_2d(px + p[2], py + 0.6 * p[2], salt);
            let b = fbm_2d(px * 1.3 - 0.8 * p[2] + 3400.0, py * 1.3 + 0.5 * p[2] + 31.0, salt + 7);
            let n = 1.0 - (a - b).abs() * 2.2;
            let k = 1.0 - r;
            let body = k * k * (p[3] / (r + p[3]));
            let v = body * (1.0 - p[1] + p[1] * 2.2 * fine_pow(n.max(0.0), 3.0 + 9.0 * p[1]));
            color(s, r * 1.3, r).map(|c| c * v)
        }
        S_PICTURE => {
            let side = lx.abs().max(ly.abs());
            let Some((m, level)) = s.picture.as_ref().filter(|_| side < 1.0) else { return none };
            let v = m.levels[*level].at(lx * 0.5 + 0.5, ly * 0.5 + 0.5);
            let grey = (v[0] + v[1] + v[2]) / 3.0;
            let k = if p[4] > 0.0 { 1.0 - ramp(side, 1.0 - p[4], 1.0) } else { 1.0 };
            let c = color(s, r, r);
            std::array::from_fn(|i| c[i] * (grey + (v[i] - grey) * p[3]) * k)
        }
        _ => {
            if r >= 1.0 {
                return none;
            }
            let (px, py) = (x * p[0] + 40.0, y * p[0] + 40.0);
            let salt = p[4] as u32;
            let n = if p[1] < 0.5 {
                // Smudges: large soft patches wiped in one direction.
                let v = fbm_2d(px * 0.7, py * 2.2 + 0.8 * fbm_2d(px * 0.5, py * 0.5, salt + 3), salt);
                ramp(v, 1.0 - p[2] - 0.12, 1.0 - p[2] + 0.35)
            } else {
                // Frost: crystals large and small, their edges catching the light.
                let grown = ramp(fbm_2d(px * 0.45, py * 0.45, salt + 3), 0.75 - 0.75 * p[2], 1.05 - 0.55 * p[2]);
                let (large, small) = (crystals(px, py, salt), crystals(px * 2.7 + 9.0, py * 2.7 + 4.0, salt + 5));
                grown * (0.65 * large + 0.55 * small * (0.4 + large))
            };
            let k = 1.0 - r;
            color(s, r, r).map(|c| c * n * k * k)
        }
    }
}

/// The light of a sheet of ice crystals at a point: facets each at their own angle, and the bright
/// line where two meet (`of_crystals`).
fn crystals(x: f32, y: f32, salt: u32) -> f32 {
    let (cx, cy) = (x.floor(), y.floor());
    let (mut first, mut second, mut facet, mut tilt) = (9f32, 9f32, 0f32, 0f32);
    for j in -1..=1 {
        for i in -1..=1 {
            let (gx, gy) = (cx + i as f32, cy + j as f32);
            let h = cell_noise(gx as u32, gy as u32, salt);
            let (hx, hy) = ((h & 1023) as f32 / 1023.0, ((h >> 10) & 1023) as f32 / 1023.0);
            let (dx, dy) = (gx + 0.1 + 0.8 * hx - x, gy + 0.1 + 0.8 * hy - y);
            let d = (dx * dx + dy * dy).sqrt();
            if d < first {
                second = first;
                first = d;
                facet = (h >> 20) as f32 / 4095.0;
                tilt = dx * (hx - 0.5) + dy * (hy - 0.5);
            } else if d < second {
                second = d;
            }
        }
    }
    let line = 1.0 - ramp(second - first, 0.0, 0.09);
    0.45 * facet * facet * (0.6 + 1.6 * tilt).max(0.0) + 0.8 * line * line * (0.25 + 0.75 * facet)
}

fn fine_pow(v: f32, e: f32) -> f32 {
    if v > 0.0 { (e * v.log2()).exp2() } else { 0.0 }
}

// ---------------------------------------------------------------------------------------------
// The flare at an instant

/// What the flare looks for in the picture ([`sense`]). Distances are in pixels.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Sense {
    /// The light of the settings, and how far around it to look.
    pub at: [f32; 2],
    pub zone: f32,
    /// From which brightness on it is a light, how soft the limit is, how much it stands out.
    pub threshold: f32,
    pub soft: f32,
    pub contrast: f32,
    /// Radius from which a light counts whole.
    pub smallest: f32,
    /// What is read: 1, the light; 2, the transparency.
    pub mode: u32,
    /// Whether the flare goes onto the light, how much its size follows that of the light, how much
    /// of its color it takes.
    pub stick: bool,
    pub depth: f32,
    pub color: f32,
    /// How many lights to find.
    pub count: usize,
    /// The center of the lens, and the size of the picture.
    pub lens: [f32; 2],
    pub size: [f32; 2],
    /// How much brighter at the edges of the picture, and how wide those are (in heights).
    pub edge: [f32; 2],
}

impl Sense {
    /// Its values for the shaders.
    fn table(&self) -> Vec<f32> {
        let flag = |b: bool| if b { 1.0 } else { 0.0 };
        vec![
            self.at[0], self.at[1], self.zone, self.threshold, self.soft, self.contrast, self.mode as f32, flag(self.stick), self.depth, self.color,
            self.count as f32, self.lens[0], self.lens[1], self.size[0], self.size[1], self.edge[0], self.edge[1],
            self.smallest,
        ]
    }

    fn several(&self) -> bool {
        self.count > 1
    }

    /// Whether the flare moves and changes size with what it finds.
    fn moves(&self) -> bool {
        self.stick || self.several()
    }

    /// Half the side of the square looked at. For one light, a little more than the zone: what is
    /// around it says whether it stands out.
    fn half(&self) -> f32 {
        if self.several() { self.zone } else { self.zone * AROUND }
    }

    /// The side of a cell.
    fn cell(&self) -> f32 {
        2.0 * self.half() / CELLS as f32
    }
}

/// A light and how its flare shows: how far it is from the light of the settings (pixels), how large
/// its flare is, how far from the center of the lens (0 to 1), its color times how much it shows, and
/// the turn (cosine, sine) of what faces the center of the lens.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Light {
    pub shift: [f32; 2],
    pub scale: f32,
    pub away: f32,
    pub color: [f32; 3],
    pub turn: [f32; 2],
}

impl Light {
    /// Values per light in the tables of the shaders ([`Light::table`]).
    const SIZE: usize = 9;
    const NONE: Light = Light { shift: [0.0; 2], scale: 1.0, away: 0.0, color: [0.0; 3], turn: [1.0, 0.0] };

    /// The one of the settings.
    fn plain(away: f32) -> Light {
        Light { away, color: [1.0; 3], ..Light::NONE }
    }

    fn table(&self) -> [f32; Light::SIZE] {
        [self.shift[0], self.shift[1], self.scale, self.away, self.color[0], self.color[1], self.color[2], self.turn[0], self.turn[1]]
    }

    fn shows(&self) -> bool {
        self.color.iter().any(|c| *c > 1e-4)
    }
}

/// A flare at an instant, for a picture of a given size.
#[derive(Clone, Debug, PartialEq)]
pub struct Flare {
    pub shapes: Vec<Shape>,
    pub blend: u32,
    pub sense: Option<Sense>,
    /// Where the light of the settings is (pixels), and how it shows.
    pub at: [f32; 2],
    pub light: Light,
}

/// The settings of the whole flare at an instant.
struct Whole {
    secs: f64,
    w: f32,
    h: f32,
    light: [f32; 2],
    lens: [f32; 2],
    bright: f32,
    size: f32,
    rotation: f32,
    /// Stretch of the picture of the lens.
    squeeze: [f32; 2],
    fringe: f32,
    tint: [f32; 3],
    hue: f32,
    saturation: f32,
    /// The flare is drawn for lights found in the picture: they may be anywhere.
    anywhere: bool,
}

impl Whole {
    /// A color of the settings, with the flare's hue, saturation and tint, in linear light.
    fn color(&self, c: [f32; 4]) -> [f32; 3] {
        let mut c = [c[0], c[1], c[2]];
        if self.hue != 0.0 {
            c = turned(c, self.hue);
        }
        let l = luma(c);
        let mut out = [0f32; 3];
        for i in 0..3 {
            out[i] = display_decode((l + (c[i] - l) * self.saturation).clamp(0.0, 1.0)) * self.tint[i];
        }
        out
    }
}

/// `c` with its hue turned by `degrees`, its lightness kept.
fn turned(c: [f32; 3], degrees: f32) -> [f32; 3] {
    let (sin, cos) = degrees.to_radians().sin_cos();
    let (third, root) = (1.0 / 3.0, (1.0f32 / 3.0).sqrt());
    let m = |a: f32, b: f32, d: f32| {
        let (k0, k1, k2) = (cos + (1.0 - cos) * third, third * (1.0 - cos) - root * sin, third * (1.0 - cos) + root * sin);
        (a * k0 + b * k1 + d * k2).clamp(0.0, 1.0)
    };
    [m(c[0], c[1], c[2]), m(c[1], c[2], c[0]), m(c[2], c[0], c[1])]
}

fn lerp(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t
}

/// A random number of [0, 1).
fn random(i: u32, seed: u32, salt: u32) -> f32 {
    unit(hash3(i, seed, salt.wrapping_add(0x0F1A_4E00)))
}

/// The flicker of a light: what it is multiplied by.
fn flicker(style: u32, amount: f32, speed: f32, seed: u32, secs: f64) -> f32 {
    if amount <= 0.0 {
        return 1.0;
    }
    let t = (secs * speed as f64) as f32;
    let dip = match style {
        0 => 0.5 + 0.5 * value_noise(t, seed.wrapping_add(71)),
        1 => {
            let n = random(t.max(0.0) as u32, seed, 5);
            n * n
        }
        // A lamp that fails: long stretches lit, sudden cuts.
        _ => {
            let slow = 0.5 + 0.5 * value_noise(t * 0.18, seed.wrapping_add(13));
            if slow > 0.52 && random((t * 1.7).max(0.0) as u32, seed, 9) > 0.45 { 1.0 } else { 0.08 * random(t.max(0.0) as u32, seed, 11) }
        }
    };
    (1.0 - amount * dip).max(0.0)
}

/// The shapes of the flare whose values are read from `p`, at the clip's local time, in a
/// `w × h` picture.
pub fn layout(p: &Params, ctx: &FxContext, w: u32, h: u32) -> Flare {
    let t = ctx.time;
    let (wf, hf) = (w as f32, h.max(1) as f32);
    let percent = |id: &str| p.float(id, t) / 100.0;
    let light = [wf * (0.5 + percent("center_x")), hf * (0.5 + percent("center_y"))];
    let lens = [wf * (0.5 + percent("lens_x")), hf * (0.5 + percent("lens_y"))];
    let secs = t.seconds();
    // How near the edge of the picture the light is, and how far out.
    let inside = light[0].min(wf - light[0]).min(light[1]).min(hf - light[1]) / hf;
    let near = 1.0 - ramp(inside, 0.0, percent("edge_width"));
    let out = (-inside).max(0.0);
    let gone = if out > 0.0 { 1.0 - ramp(out, 0.0, percent("outside").max(1e-3)) } else { 1.0 };
    let boost = percent("edge_boost") * near;
    let flick = flicker(p.choice("flicker_style"), percent("flicker"), p.float("flicker_speed", t), p.float("flicker_seed", t).max(0.0) as u32, secs);
    let squeeze = (percent("anamorphic") * 0.5).exp2();
    let count = (p.float("lights", t).round().max(1.0) as usize).min(LIGHTS);
    let mode = if count > 1 { 1 } else { p.choice("react") };
    let sense = (mode > 0 || p.toggle("stick") || percent("sampled") > 0.0).then(|| Sense {
        at: light,
        zone: (percent("zone") * hf).max(1.0),
        threshold: percent("threshold"),
        soft: percent("smoothness") * 0.5,
        contrast: percent("contrast"),
        smallest: (0.5 * percent("smallest") * hf).max(0.5),
        mode,
        stick: p.toggle("stick"),
        depth: percent("depth"),
        color: percent("sampled"),
        count,
        lens,
        size: [wf, hf],
        edge: [percent("edge_boost"), percent("edge_width")],
    });
    // Lights found in the picture swell at its edges by themselves.
    let boost = if sense.is_some_and(|s| s.moves()) { 0.0 } else { boost };
    let gone = if count > 1 { 1.0 } else { gone };
    let tint = p.color("tint");
    let whole = Whole {
        secs,
        w: wf,
        h: hf,
        light,
        lens,
        bright: percent("intensity") * flick * gone * (1.0 + boost),
        size: percent("size") * (1.0 + 0.3 * boost),
        rotation: p.float("rotation", t),
        squeeze: [1.0 / squeeze, squeeze],
        fringe: percent("fringe"),
        tint: [display_decode(tint[0]), display_decode(tint[1]), display_decode(tint[2])],
        hue: p.float("hue", t),
        saturation: percent("saturation"),
        anywhere: sense.is_some_and(|s| s.moves()),
    };
    let list = elements(p.values());
    let solo = list.iter().any(|e| e.solo && e.on);
    let mut shapes = Vec::new();
    if whole.bright > 1e-4 {
        for (i, e) in list.iter().enumerate().filter(|(_, e)| e.on && (!solo || e.solo)) {
            // Its draws are its own among those of its kind, wherever it is in the stack.
            let nth = list[..i].iter().filter(|o| o.kind == e.kind).count() as u32;
            build(&whole, e, e.kind as u32 * 64 + nth, t, &mut shapes);
        }
    }
    shapes.retain(|s| {
        let lit = s.c1.iter().chain(&s.c2).any(|c| *c > 1e-5);
        // Out of the picture, wherever the light goes.
        let inside = s.x + s.reach[0] > 0.0 && s.x - s.reach[0] < wf && s.y + s.reach[1] > 0.0 && s.y - s.reach[1] < hf;
        lit && (inside || whole.anywhere && !s.is_mark())
    });
    let away = ((light[0] - lens[0]).hypot(light[1] - lens[1]) / (0.75 * hf)).min(1.0);
    Flare { shapes, blend: p.choice("blend"), sense, at: light, light: Light::plain(away) }
}

/// Where a shape goes: its center (pixels), half sizes (pixels), turn (radians), and how much of
/// the light's moves it follows.
struct Place {
    at: [f32; 2],
    half: [f32; 2],
    turn: f32,
    follow: f32,
}

/// Adds the shapes of the element `e` to `out`. `own`: what makes its draws different from those of
/// the others.
fn build(g: &Whole, e: &Element, own: u32, t: rveg_core::Time, out: &mut Vec<Shape>) {
    let p = e.params();
    let f = |id: &str| p.float(id, t);
    let pc = |id: &str| p.float(id, t) / 100.0;
    let shown = pc("where");
    let bright = pc("brightness") * g.bright;
    if bright <= 1e-5 {
        return;
    }
    let (c1, c2) = (g.color(p.color("color")), g.color(p.color("color_2")));
    let spectrum = pc("spectrum") * g.saturation.min(1.0);
    let axis = [g.lens[0] - g.light[0], g.lens[1] - g.light[1]];
    let toward = if p.toggle("toward") && axis[0].hypot(axis[1]) > 1e-3 { axis[1].atan2(axis[0]) } else { 0.0 };
    let turn = (f("rotation") + g.rotation) .to_radians() + toward + ((f("spin") as f64 * g.secs) % 360.0).to_radians() as f32;
    let stretch = (pc("stretch")).exp2();
    let along = pc("distance");
    let shift = [pc("offset_x") * g.h, pc("offset_y") * g.h];
    let radius = pc("size") * 0.5 * g.h * g.size;
    let place = |d: f32, r: f32| Place {
        at: [g.light[0] + axis[0] * d + shift[0], g.light[1] + axis[1] * d + shift[1]],
        half: [r * stretch, r / stretch],
        turn,
        follow: 1.0 - d,
    };
    let seed = if p.declares("seed") { f("seed").max(0.0) as u32 } else { 0 };
    let seed = seed.wrapping_mul(97).wrapping_add(own.wrapping_mul(7919));
    let times = |c: [f32; 3], k: f32| c.map(|v| v * k);
    let shape = |form: u32, at: Place, colors: ([f32; 3], [f32; 3]), k: f32, reach: [f32; 2], v: &[f32], rays: Vec<[f32; RAY]>, out: &mut Vec<Shape>| {
        let (sin, cos) = at.turn.sin_cos();
        let (hx, hy) = (at.half[0].max(0.25), at.half[1].max(0.25));
        let (qx, qy) = (g.squeeze[0], g.squeeze[1]);
        let mut values = [0f32; 9];
        values[..v.len()].copy_from_slice(v);
        out.push(Shape {
            form,
            x: at.at[0],
            y: at.at[1],
            m: [cos / (hx * qx), sin / (hx * qy), -sin / (hy * qx), cos / (hy * qy)],
            follow: at.follow,
            c1: times(colors.0, k * bright),
            c2: times(colors.1, k * bright),
            spectrum,
            p: values,
            rays,
            reach: [qx * (cos.abs() * hx * reach[0] + sin.abs() * hy * reach[1]), qy * (sin.abs() * hx * reach[0] + cos.abs() * hy * reach[1])],
            toward: p.toggle("toward"),
            shown,
            mark: Mark::No,
            reveal: 0.0,
            picture: None,
        });
    };
    // Rays: `count` of them, each given its place, length, width, brightness and start.
    let ray = |i: u32, n: u32, off: f32, len: f32, half: f32, gain: f32, start: f32| {
        let (sin, cos) = ((i as f32 + off) * TAU / n as f32).sin_cos();
        [off, cos, sin, len.clamp(0.01, 1.0), half.max(1e-5), gain, start.min(len - 0.005).max(0.0)]
    };
    let shimmer = |i: u32, k: f32, speed: f32| 1.0 - k * (0.5 + 0.5 * value_noise((g.secs * speed as f64 * 1.6) as f32 + i as f32 * 13.7, seed.wrapping_add(i)));
    // Half a pixel, in the coordinates of a shape of this radius: finer rays would break up.
    let hair = 0.8 / radius.max(1.0);
    let whole = [1.0, 1.0];
    match e.kind {
        Kind::Glow => {
            let s = pc("softness");
            shape(S_GLOW, place(along, radius), (c1, c2), 1.0, whole, &[0.012 + 0.75 * s * s], Vec::new(), out);
        }
        Kind::Rays | Kind::Shimmer => {
            let n = f("count").round().max(2.0) as u32;
            let (irregular, thick, hollow, k, speed) = (pc("irregularity"), pc("thickness"), pc("hollow"), pc("shimmer"), pc("shimmer_speed"));
            let rays = (0..n)
                .map(|i| {
                    let r = |salt| random(i, seed, salt);
                    let len = lerp(1.0, 0.18 + 0.82 * r(2) * r(3), irregular) * shimmer(i, k * 0.6, speed);
                    let half = thick * PI / n as f32 * lerp(1.0, 0.4 + 1.2 * r(4), irregular);
                    let start = if hollow > 0.0 { hollow * len * lerp(1.0, 0.5 + r(6), irregular * 0.8) } else { 0.0 };
                    ray(i, n, (r(1) - 0.5) * 0.9 * irregular, len, half, 1.6 * lerp(1.0, 0.2 + 1.0 * r(5) * r(5), irregular) * shimmer(i + 500, k, speed), start)
                })
                .collect();
            // A hollow ring of rays fades at both ends.
            shape(S_RAYS, place(along, radius), (c1, c2), 1.0, whole, &[if hollow > 0.0 { 0.7 } else { 0.0 }, hair, 1.4, if hollow > 0.0 { 0.45 } else { 0.0 }], rays, out);
        }
        Kind::Glint => {
            let n = f("count").round().max(2.0) as u32;
            let (thick, second, k, speed) = (pc("thickness"), pc("second"), pc("shimmer"), pc("shimmer_speed"));
            let rays = (0..n).map(|i| {
                let len = if i % 2 == 1 { second.max(0.02) } else { 1.0 };
                ray(i, n, 0.0, len * shimmer(i, k * 0.7, speed), thick * 0.16 * len.sqrt(), 2.2, 0.0)
            });
            shape(S_RAYS, place(along, radius), (c1, c2), 1.0, whole, &[0.0, hair, 2.2], rays.collect(), out);
        }
        Kind::Starburst => {
            let blades = f("blades").round().max(3.0) as u32;
            // An iris with an odd number of blades makes twice as many points.
            let points = if blades % 2 == 0 { blades } else { 2 * blades };
            let n = 2 * points;
            let (thick, split, irregular, k, speed) = (pc("thickness"), pc("split"), pc("irregularity"), pc("shimmer"), pc("shimmer_speed"));
            let rays = (0..n).map(|i| {
                let r = |salt| random(i, seed, salt);
                let pair = random(i / 2, seed, 8);
                let len = lerp(1.0, 0.45 + 0.55 * pair, irregular) * lerp(1.0, 0.8 + 0.2 * r(2), split) * shimmer(i, k * 0.6, speed);
                let off = if i % 2 == 0 { 0.5 - 0.5 * split } else { -0.5 + 0.5 * split };
                ray(i, n, off, len, thick * 0.9 / points as f32, 1.3 * lerp(1.0, 0.5 + r(5), irregular), 0.0)
            });
            shape(S_RAYS, place(along, radius), (c1, c2), 1.0, whole, &[0.0, hair, 2.0], rays.collect(), out);
        }
        Kind::Burst => {
            let n = f("count").round().max(3.0) as u32;
            let (irregular, thick) = (pc("irregularity"), pc("thickness"));
            let seed = seed.wrapping_add((g.secs * f("changes") as f64).max(0.0) as u32 * 31);
            let rays = (0..n).map(|i| {
                let r = |salt| random(i, seed, salt);
                let len = lerp(1.0, 0.3 + 0.7 * r(2), irregular);
                ray(i, n, (r(1) - 0.5) * 0.8 * irregular, len, thick * 0.9 / n as f32 * 1.6 * lerp(1.0, 0.5 + r(4), irregular) * len, 1.6, 0.0)
            });
            shape(S_RAYS, place(along, radius), (c1, c2), 1.0, whole, &[0.8, hair, 0.7], rays.collect(), out);
        }
        Kind::Sparkle => {
            let n = f("count").round().max(3.0) as u32;
            let (length, thick, hollow, k, speed) = (pc("length"), pc("thickness"), pc("hollow"), pc("shimmer"), pc("shimmer_speed"));
            let rays = (0..n).map(|i| {
                let r = |salt| random(i, seed, salt);
                let long = length * (0.35 + 0.9 * r(3));
                let start = lerp(hollow, (1.0 - long).max(hollow), r(2) * r(7).sqrt());
                ray(i, n, (r(1) - 0.5) * 0.9, start + long, thick * 0.05 * (0.35 + 0.65 * r(4)) * length.sqrt(), 2.4 * r(5) * r(5) * (1.0 - 0.75 * start) * shimmer(i, k, speed * 2.0), start)
            });
            shape(S_RAYS, place(along, radius), (c1, c2), 1.0, whole, &[1.0, hair * 0.8, 1.2], rays.collect(), out);
        }
        Kind::Streak => {
            let half = pc("thickness") * 0.5 * g.h * g.size;
            let line = |at: [f32; 2], long: f32, half: f32| {
                // Never thinner than a pixel, but fainter.
                let drawn = half.max(1.6);
                (Place { at, half: [long * stretch, drawn], turn, follow: 1.0 - along }, (half / drawn).max(0.05))
            };
            let base = place(along, radius);
            let (at, k) = line(base.at, radius, half * 3.0);
            shape(S_STREAK, at, (c1, c2), k * 1.6, whole, &[pc("halo")], Vec::new(), out);
            let (sin, cos) = turn.sin_cos();
            for i in 0..f("lines").round().max(0.0) as u32 {
                let r = |salt| random(i, seed, salt);
                let off = (r(1) + r(2) - 1.0) * pc("spread") * 0.5 * g.h * g.size;
                let slide = (r(6) - 0.5) * 0.25 * radius;
                let (at, k) = line([base.at[0] - sin * off + cos * slide, base.at[1] + cos * off + sin * slide], radius * (0.25 + 0.75 * r(3)), half * (0.35 + 0.65 * r(4)));
                shape(S_STREAK, at, (c1, c2), k * (0.15 + 0.6 * r(5)), whole, &[0.0], Vec::new(), out);
            }
        }
        Kind::Plasma => {
            let slide = ((g.secs * pc("speed") as f64 * 0.45) % 4096.0) as f32;
            shape(S_PLASMA, place(along, radius), (c1, c2), 1.6, whole, &[1.5 + 8.0 * pc("detail"), pc("contrast"), slide, 0.35, (seed % 65_536) as f32], Vec::new(), out);
        }
        Kind::Ghost => {
            let mut v = iris_values(&p, t, g.fringe, radius);
            v[8] = 0.2;
            shape(S_IRIS, place(along, radius), (c1, c2), 1.0, [1.0 + v[5]; 2], &v, Vec::new(), out);
        }
        Kind::Ghosts => {
            let n = f("count").round().max(1.0) as u32;
            let (from, to, variety, colors, scatter) = (pc("from"), pc("to"), pc("variety"), pc("colors"), pc("scatter"));
            for i in 0..n {
                let r = |salt| random(i, seed, salt);
                let d = along + lerp(from, to, (i as f32 + 0.5 + (r(1) - 0.5) * 0.9) / n as f32);
                let big = lerp(1.0, 0.12 + 1.9 * r(2) * r(2), variety);
                let mut at = place(d, radius * big);
                for (k, at) in at.at.iter_mut().enumerate() {
                    *at += (r(10 + k as u32) - 0.5) * scatter * g.h * 0.6;
                }
                let mut v = iris_values(&p, t, g.fringe * (0.5 + r(4)), radius * big);
                v[8] = (r(8) - 0.5) * 1.1;
                let own = |c: [f32; 3]| varied(c, colors, r(6), r(7));
                let mix = r(3);
                let c = [lerp(c1[0], c2[0], mix), lerp(c1[1], c2[1], mix), lerp(c1[2], c2[2], mix)];
                // The small ones are the brightest: the same light in less room.
                shape(S_IRIS, at, (own(c), own(c)), (0.25 + 1.1 * r(5)) / (0.45 + 0.55 * big), [1.0 + v[5]; 2], &v, Vec::new(), out);
            }
        }
        Kind::Halo | Kind::Hoop => {
            let thick = (pc("thickness") * 0.5).clamp(0.004, 0.5).max(1.2 / radius.max(1.0));
            let arc = (f("arc") * 0.5).to_radians();
            let v = [thick, arc, (arc * pc("arc_softness")).max(0.01), pc("texture"), f("count").round().max(8.0), (seed % 65_536) as f32];
            shape(S_RING, place(along, radius), (c1, c2), 1.0, whole, &v, Vec::new(), out);
        }
        Kind::Caustic => {
            let fringe = (pc("fringe") * 0.16 * g.fringe).min(0.5);
            shape(S_CAUSTIC, place(along, radius), (c1, c2), 2.0, [1.0 + fringe; 2], &[2.0 + 22.0 * pc("sharpness"), 1.0 + 12.0 * (1.0 - pc("opening")), pc("fill") * 0.5, 0.0, fringe], Vec::new(), out);
        }
        Kind::Orbs => {
            let n = f("count").round().max(1.0) as u32;
            let (spread, variety, colors, speed) = (pc("spread"), pc("variety"), pc("colors"), pc("speed"));
            for i in 0..n {
                let r = |salt| random(i, seed, salt);
                let (a, far) = (r(1) * TAU, r(2).sqrt() * spread * 0.5 * g.h * g.size);
                let drift = |k: u32| value_noise((g.secs * speed as f64 * 0.4) as f32 + i as f32 * 9.1, seed.wrapping_add(i * 2 + k)) * 0.06 * g.h * speed.min(2.0);
                let big = lerp(1.0, 0.3 + 1.5 * r(3), variety);
                let mut at = place(along, radius * big);
                at.at = [at.at[0] + a.cos() * far * 1.4 + drift(0), at.at[1] + a.sin() * far + drift(1)];
                let v = iris_values(&p, t, g.fringe, radius * big);
                let mix = r(4);
                let c = varied([lerp(c1[0], c2[0], mix), lerp(c1[1], c2[1], mix), lerp(c1[2], c2[2], mix)], colors, r(6), r(7));
                shape(S_IRIS, at, (c, c), 0.3 + 0.9 * r(5), [1.0 + v[5]; 2], &v, Vec::new(), out);
            }
        }
        Kind::Lens => {
            let (amount, grain) = (pc("amount"), pc("grain"));
            let (sizes, kind) = (g.h * grain, p.choice("on_lens"));
            // The marks stay where they are on the lens: the light only reveals those near it.
            let dark = |x: f32, y: f32| !g.anywhere && (x - g.light[0]).hypot(y - g.light[1]) > radius * 0.95;
            let spot = |x: f32, y: f32, half: [f32; 2], turn: f32| Place { at: [x, y], half, turn, follow: 0.0 };
            let from = out.len();
            let mut mark = Mark::Speck;
            let mut add = |form: u32, at: Place, k: f32, reach: f32, v: &[f32]| shape(form, at, (c1, c2), k, [reach; 2], v, Vec::new(), out);
            match kind {
                0 => {
                    for i in 0..(260.0 * amount) as u32 {
                        let r = |salt| random(i, seed, salt);
                        let (x, y) = (r(1) * g.w, r(2) * g.h);
                        if dark(x, y) {
                            continue;
                        }
                        let big = (0.0022 + 0.02 * r(3).powi(5)) * sizes;
                        let half = [big * (0.8 + 0.4 * r(4)), big];
                        let soft = 0.35 + 0.6 * r(6);
                        add(S_IRIS, spot(x, y, half, r(5) * TAU), (0.15 + 0.85 * r(7) * r(7)) * 0.9, 1.0, &[0.0, 1.0, soft, 0.3 * r(8), 0.5, 0.0, 0.8, 0.12]);
                    }
                }
                1 => {
                    mark = Mark::Scratch;
                    for i in 0..(90.0 * amount) as u32 {
                        let r = |salt| random(i, seed, salt);
                        let (x, y) = (r(1) * g.w, r(2) * g.h);
                        if dark(x, y) {
                            continue;
                        }
                        let half = (0.0011 * (0.5 + r(5)) * sizes).max(1.2);
                        add(S_STREAK, spot(x, y, [(0.02 + 0.1 * r(4) * r(4)) * sizes, half], r(3) * PI), (0.2 + 0.8 * r(6)) * 0.8, 1.0, &[0.1]);
                    }
                }
                2 => {
                    for i in 0..(120.0 * amount) as u32 {
                        let r = |salt| random(i, seed, salt);
                        let (x, y) = (r(1) * g.w, r(2) * g.h);
                        if dark(x, y) {
                            continue;
                        }
                        // Bright on the side away from the light, as a small lens.
                        let to = (y - g.light[1]).atan2(x - g.light[0]);
                        let big = (0.005 + 0.03 * r(3).powi(3)) * sizes;
                        add(S_CAUSTIC, spot(x, y, [big, big * (0.85 + 0.3 * r(4))], to), 0.6 + 1.2 * r(5), 1.08, &[3.0 + 4.0 * r(6), 1.5, 0.1, 0.0, 0.05]);
                    }
                }
                3 | 4 => {
                    let at = Place { at: place(along, radius).at, half: [radius * stretch, radius / stretch], turn, follow: 1.0 - along };
                    let frost = kind == 4;
                    add(S_LENS, at, if frost { 1.3 } else { 0.7 }, 1.0, &[if frost { 5.0 } else { 3.2 } / sizes.max(1.0), if frost { 1.0 } else { 0.0 }, amount, 0.0, (seed % 65_536) as f32]);
                    return;
                }
                _ => {
                    mark = Mark::Sheet;
                    let kind = [Dirt::Grime, Dirt::Fingerprints, Dirt::Hairs][(kind as usize - 5).min(2)];
                    let whole = |v: f32| (v * 100.0).round() as u32;
                    if let Some(m) = made(&Recipe::Marks { kind, amount: whole(amount), grain: whole(grain), seed, ratio: whole(g.w / g.h) }) {
                        let at = over(g, m.ratio());
                        let level = m.level(2.0 * at.half[0] * g.squeeze[0]);
                        add(S_PICTURE, at, 1.4, 1.0, &[0.0, 0.0, 0.0, 1.0, 0.0]);
                        out.iter_mut().skip(from).for_each(|s| s.picture = Some((m.clone(), level)));
                    }
                }
            }
            for s in out.iter_mut().skip(from) {
                (s.mark, s.reveal) = (mark, radius);
            }
        }
        Kind::Diffraction => {
            let recipe = Recipe::Star {
                blades: f("blades").round().max(0.0) as u32,
                roundness: f("roundness").round() as u32,
                dust: f("dust").round() as u32,
                reach: f("reach").round() as u32,
                seed: f("seed").max(0.0) as u32,
            };
            let Some(m) = made(&recipe) else { return };
            // Its rays fade well before the edge of its picture.
            let at = place(along, radius * 1.25);
            let level = m.level(2.0 * at.half[0].max(at.half[1]));
            shape(S_PICTURE, at, (c1, c2), 1.6, whole, &[0.0, 0.0, 0.0, pc("natural"), 0.0], Vec::new(), out);
            out.iter_mut().rev().take(1).for_each(|s| s.picture = Some((m.clone(), level)));
        }
        Kind::Picture => {
            let Some(m) = made(&Recipe::Own(p.text("file").to_owned())) else { return };
            let sheet = p.choice("laid") == 1;
            let at = if sheet {
                over(g, m.ratio())
            } else {
                let at = place(along, radius);
                Place { half: [at.half[0] * m.ratio(), at.half[1]], ..at }
            };
            let level = m.level(2.0 * at.half[0]);
            shape(S_PICTURE, at, (c1, c2), 1.0, whole, &[0.0, 0.0, 0.0, pc("natural"), pc("feather")], Vec::new(), out);
            for s in out.iter_mut().rev().take(1) {
                s.picture = Some((m.clone(), level));
                if sheet {
                    (s.mark, s.reveal) = (Mark::Sheet, radius);
                }
            }
        }
    }
}

/// Where a picture `ratio` times as wide as it is high covers the whole lens.
fn over(g: &Whole, ratio: f32) -> Place {
    let half = (0.5 * g.w / ratio).max(0.5 * g.h);
    Place { at: [0.5 * g.w, 0.5 * g.h], half: [half * ratio / g.squeeze[0], half / g.squeeze[1]], turn: 0.0, follow: 0.0 }
}

/// The values of an iris of radius `radius` (pixels): blades, roundness, softness, rim, gradient,
/// fringes, fill, width of the rim, and how much brighter one side is than the other.
fn iris_values(p: &Params, t: rveg_core::Time, fringe: f32, radius: f32) -> [f32; 9] {
    let pc = |id: &str| p.float(id, t) / 100.0;
    let fine = 1.5 / radius.max(1.0);
    [
        p.float("blades", t).round(),
        pc("roundness"),
        pc("softness").max(fine).min(1.0),
        pc("rim") * 1.6,
        pc("gradient"),
        (pc("fringe") * 0.09 * fringe).min(0.5),
        pc("fill"),
        (0.035 + 0.1 * pc("softness")).max(fine),
        0.0,
    ]
}

/// `c` with another hue and brightness, by up to `amount`.
fn varied(c: [f32; 3], amount: f32, a: f32, b: f32) -> [f32; 3] {
    let c = turned(c.map(|v| v.min(1.0)), (a - 0.5) * 360.0 * amount);
    c.map(|v| v * (1.0 + (b - 0.5) * amount))
}

// ---------------------------------------------------------------------------------------------
// Drawing

/// The side of the tiles of a picture (pixels), and how many across and down.
fn grid(w: u32, h: u32) -> (usize, usize, usize) {
    let side = (w.max(h).div_ceil(72)).max(16) as usize;
    (side, (w as usize).div_ceil(side), (h as usize).div_ceil(side))
}

/// Which shapes reach each tile of the picture: the side of the tiles (pixels), how many across,
/// where the list of each tile starts, and the lists.
struct Tiles {
    side: usize,
    across: usize,
    starts: Vec<u32>,
    lists: Vec<u32>,
}

/// Where a shape is, as far as the tiles are concerned: what the lists call it, its center, how far
/// it reaches, and whether it leaves the corners of its box empty.
struct Spot {
    id: u32,
    at: [f32; 2],
    reach: [f32; 2],
    round: bool,
}

impl Shape {
    /// Its place for the light `l`.
    fn spot(&self, id: usize, l: &Light) -> Spot {
        let (scale, k) = if self.is_mark() { (1.0, 0.0) } else { (l.scale, self.follow) };
        // What turns with the light reaches as far on all sides.
        let far = self.reach[0].max(self.reach[1]);
        let turned = self.toward && l.turn[1].abs() > 1e-4;
        let reach = if turned { [far * std::f32::consts::SQRT_2; 2] } else { self.reach };
        Spot {
            id: id as u32,
            at: [self.x + l.shift[0] * k, self.y + l.shift[1] * k],
            reach: reach.map(|r| r * scale),
            round: !turned && !matches!(self.form, S_STREAK | S_PICTURE) && (reach[0] - reach[1]).abs() < 0.01 * reach[0],
        }
    }
}

fn tiles(spots: impl Iterator<Item = Spot>, w: u32, h: u32) -> Tiles {
    let (side, across, down) = grid(w, h);
    let mut lists: Vec<Vec<u32>> = vec![Vec::new(); across * down];
    for s in spots {
        let span = |c: f32, r: f32, n: usize| {
            let from = ((c - r - 1.0) / side as f32).floor().clamp(0.0, n as f32) as usize;
            let to = ((c + r + 1.0) / side as f32).floor().clamp(-1.0, n as f32 - 1.0) as i64;
            (from as i64, to)
        };
        let ((x0, x1), (y0, y1)) = (span(s.at[0], s.reach[0], across), span(s.at[1], s.reach[1], down));
        for y in y0..=y1 {
            for x in x0..=x1 {
                if s.round {
                    let away = |c: f32, k: i64| (k as f32 * side as f32 - c).max(c - (k + 1) as f32 * side as f32).max(0.0);
                    let r = s.reach[0] + 1.0;
                    if away(s.at[0], x).powi(2) + away(s.at[1], y).powi(2) > r * r {
                        continue;
                    }
                }
                lists[y as usize * across + x as usize].push(s.id);
            }
        }
    }
    let mut starts = Vec::with_capacity(lists.len() + 1);
    let mut all = Vec::new();
    for l in lists {
        starts.push(all.len() as u32);
        all.extend(l);
    }
    starts.push(all.len() as u32);
    Tiles { side, across, starts, lists: all }
}

/// The light `l` laid on the pixel `s` (`of_laid`).
fn laid(s: Rgba, l: [f32; 3], blend: u32) -> Rgba {
    let s = if blend == 3 { Rgba::TRANSPARENT } else { s };
    let c = [s.r, s.g, s.b];
    let mut out = [0f32; 3];
    let mut most = 0f32;
    for i in 0..3 {
        let l = l[i].max(0.0);
        let k = match blend {
            1 => {
                let v = display_decode(c[i]);
                out[i] = display_encode((v + l).min(v.max(1.0)));
                display_encode(l.min(1.0))
            }
            2 => {
                let k = display_encode(l.min(1.0));
                out[i] = c[i] + k * (1.0 - c[i]).max(0.0);
                k
            }
            _ => {
                let k = 1.0 - (-l).exp();
                let v = display_decode(c[i]);
                out[i] = display_encode(v + k * (1.0 - v).max(0.0));
                display_encode(k)
            }
        };
        most = most.max(k);
    }
    Rgba { r: out[0], g: out[1], b: out[2], a: s.a + most * (1.0 - s.a).max(0.0) }
}

// ---------------------------------------------------------------------------------------------
// The lights of the picture

/// Cells across the square looked at, and points of the picture read across a cell, at most.
const CELLS: usize = 64;
/// Lights looked at, at most, from the top of the square (two are three cells apart: there cannot be
/// more).
const PEAKS: usize = 512;
const POINTS: f32 = 24.0;
/// For one light, how far the square goes past the zone.
const AROUND: f32 = 1.6;
/// Radius of a light whose flare is as large as set (in heights of the picture).
const USUAL: f32 = 0.02;

/// What a cell of the square holds of light: how much, where (times how much, from the light of the
/// settings), how bright it is on the whole (below zero: out of the picture); its color (times how
/// much), and the area lit (square pixels).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Cell {
    lit: f32,
    at: [f32; 2],
    mean: f32,
    color: [f32; 3],
    area: f32,
}

/// How bright a color looks as a light: a red lamp or a blue neon is one, though its luminance is
/// low (`of_bright`).
fn bright(c: [f32; 3]) -> f32 {
    0.4 * luma(c) + 0.6 * c[0].max(c[1]).max(c[2])
}

/// The square around the light, cell by cell (`fx_flare_cells`).
fn cells(src: &Frame, s: &Sense) -> Vec<Cell> {
    let (w, h) = (src.width() as f32, src.height() as f32);
    let (half, cell) = (s.half(), s.cell());
    let n = cell.ceil().clamp(1.0, POINTS);
    // One line of cells is one pixel of a frame `CELLS` high: shared between the cores.
    let mut out = vec![Cell::default(); CELLS * CELLS];
    let line = |y: usize, line: &mut [Cell]| {
        for (x, out) in line.iter_mut().enumerate() {
            let mut c = Cell::default();
            let mut seen_points = 0.0;
            for j in 0..n as u32 {
                for i in 0..n as u32 {
                    let dx = (x as f32 + (i as f32 + 0.5) / n) * cell - half;
                    let dy = (y as f32 + (j as f32 + 0.5) / n) * cell - half;
                    let (px, py) = ((s.at[0] + dx).floor(), (s.at[1] + dy).floor());
                    if px < 0.0 || py < 0.0 || px >= w || py >= h {
                        continue;
                    }
                    let p = src.get(px as u32, py as u32);
                    let b = bright([p.r, p.g, p.b]);
                    let seen = if s.mode == 2 { 1.0 - p.a } else { ramp(b, s.threshold - s.soft, s.threshold + s.soft) };
                    // The brightest part counts most.
                    let pull = seen * seen * (0.02 + b * b * b * b);
                    seen_points += 1.0;
                    c.lit += pull;
                    c.at[0] += pull * dx;
                    c.at[1] += pull * dy;
                    c.mean += b;
                    c.color[0] += pull * p.r;
                    c.color[1] += pull * p.g;
                    c.color[2] += pull * p.b;
                    c.area += seen;
                }
            }
            c.mean = if seen_points > 0.0 { c.mean / seen_points } else { -1.0 };
            c.area *= cell * cell / (n * n);
            *out = c;
        }
    };
    let line = &line;
    let threads = std::thread::available_parallelism().map_or(1, |t| t.get()).min(16);
    let threads = if n * n * (CELLS * CELLS) as f32 > 200_000.0 { threads } else { 1 };
    std::thread::scope(|scope| {
        let rows = CELLS.div_ceil(threads);
        for (k, part) in out.chunks_mut(rows * CELLS).enumerate() {
            let mut work = move || part.chunks_mut(CELLS).enumerate().for_each(|(y, l)| line(k * rows + y, l));
            if threads == 1 { work() } else { drop(scope.spawn(work)) }
        }
    });
    out
}

/// How much a light of brightness `lit` stands out from what is around it.
fn stands(s: &Sense, lit: f32, around: f32) -> f32 {
    if s.contrast <= 0.0 { 1.0 } else { ramp(lit - around, 0.5 * s.contrast, 1.5 * s.contrast) }
}

/// The light found `shift` away from that of the settings, showing by `gain`, of `area` square
/// pixels, its color being `color` (`of_found`).
fn found(s: &Sense, shift: [f32; 2], gain: f32, area: f32, color: [f32; 3]) -> Light {
    let (w, h) = (s.size[0], s.size[1]);
    let at = [s.at[0] + shift[0], s.at[1] + shift[1]];
    let mut out = Light { shift, ..Light::NONE };
    let mut gain = gain;
    if s.moves() {
        let size = ((area / PI).sqrt() / (h * USUAL)).sqrt().clamp(0.4, 1.5);
        let inside = at[0].min(w - at[0]).min(at[1]).min(h - at[1]) / h;
        let boost = s.edge[0] * (1.0 - ramp(inside, 0.0, s.edge[1]));
        out.scale = (size.log2() * s.depth).exp2() * (1.0 + 0.3 * boost);
        gain *= 1.0 + boost;
    }
    // To the center of the lens, from here and from the light of the settings.
    let (a, b) = ([s.lens[0] - s.at[0], s.lens[1] - s.at[1]], [s.lens[0] - at[0], s.lens[1] - at[1]]);
    let (la, lb) = ((a[0] * a[0] + a[1] * a[1]).sqrt(), (b[0] * b[0] + b[1] * b[1]).sqrt());
    out.away = (lb / (0.75 * h)).min(1.0);
    if la > 1e-3 && lb > 1e-3 {
        out.turn = [(a[0] * b[0] + a[1] * b[1]) / (la * lb), (a[0] * b[1] - a[1] * b[0]) / (la * lb)];
    }
    // Its hue only: how bright the flare is does not change.
    let top = color[0].max(color[1]).max(color[2]).max(1e-4);
    out.color = color.map(|v| (1.0 + (display_decode((v / top).clamp(0.0, 1.0)) - 1.0) * s.color) * gain);
    out
}

/// Where the middle of the cell (`x`, `y`) is, the middle of the square being 0 and its sides 1.
fn middle(x: usize, y: usize) -> (f32, f32) {
    ((x as f32 + 0.5) / CELLS as f32 * 2.0 - 1.0, (y as f32 + 0.5) / CELLS as f32 * 2.0 - 1.0)
}

/// The light of the zone, all of it as one (`fx_flare_one`).
fn one(cells: &[Cell], s: &Sense) -> Light {
    let (mut weight, mut lit, mut area, mut sum, mut at, mut color) = (0f32, 0f32, 0f32, 0f32, [0f32; 2], [0f32; 3]);
    let (mut ring, mut ring_cells) = (0f32, 0f32);
    for (i, c) in cells.iter().enumerate() {
        let (u, v) = middle(i % CELLS, i / CELLS);
        let d = (u * u + v * v) * AROUND * AROUND;
        if d < 1.0 {
            let k = 1.0 - d;
            weight += k;
            lit += k * c.area;
            area += c.area;
            sum += k * c.lit;
            at = [at[0] + k * c.at[0], at[1] + k * c.at[1]];
            (0..3).for_each(|i| color[i] += k * c.color[i]);
        } else if d > 1.3 && c.mean >= 0.0 {
            ring += c.mean;
            ring_cells += 1.0;
        }
    }
    let room = weight * s.cell() * s.cell();
    if sum <= 1e-6 {
        let gain = if s.mode == 0 { 1.0 } else if s.mode == 2 { lit / room } else { 0.0 };
        return found(s, [0.0; 2], gain, PI * (s.size[1] * USUAL).powi(2), [1.0; 3]);
    }
    let color = color.map(|v| v / sum);
    // A lamp is small in the zone: from a twelfth of it on, or a few pixels, the flare is whole.
    let gain = match s.mode {
        0 => 1.0,
        2 => lit / room,
        _ => {
            let apart = if ring_cells > 0.0 { stands(s, bright(color), ring / ring_cells) } else { 1.0 };
            (lit / (room / 12.0).min(PI * (1.5 * s.smallest).powi(2))).min(1.0) * apart
        }
    };
    found(s, if s.stick { at.map(|v| v / sum) } else { [0.0; 2] }, gain, area, color)
}

/// The light centered on the cell (`x`, `y`), if there is one (`fx_flare_peaks`).
fn peak(cells: &[Cell], s: &Sense, x: usize, y: usize) -> Option<Peak> {
    let n = CELLS as i32;
    let (x, y) = (x as i32, y as i32);
    let get = |i: i32, j: i32| if i < 0 || j < 0 || i >= n || j >= n { Cell { mean: -1.0, ..Cell::default() } } else { cells[(j * n + i) as usize] };
    let (u, v) = middle(x as usize, y as usize);
    let d = (u * u + v * v).sqrt();
    if d >= 1.0 {
        return None;
    }
    // The light here and beside it: a lamp may be over several cells.
    let near = |i: i32, j: i32| {
        let mut sum = 0.0;
        for b in -1..=1i32 {
            for a in -1..=1i32 {
                sum += get(i + a, j + b).lit * [1.0, 0.5, 0.25][(a.abs() + b.abs()) as usize];
            }
        }
        sum
    };
    let here = near(x, y);
    if here <= 1e-6 {
        return None;
    }
    for b in -2..=2i32 {
        for a in -2..=2i32 {
            if a == 0 && b == 0 {
                continue;
            }
            let other = near(x + a, y + b);
            let first = b < 0 || b == 0 && a < 0;
            if other > here || first && other == here {
                return None;
            }
        }
    }
    let (mut sum, mut at, mut color, mut area) = (0f32, [0f32; 2], [0f32; 3], 0f32);
    let (mut ring, mut ring_cells) = (0f32, 0f32);
    for b in -4..=4i32 {
        for a in -4..=4i32 {
            let c = get(x + a, y + b);
            let far = a.abs().max(b.abs());
            if far <= 1 {
                sum += c.lit;
                at = [at[0] + c.at[0], at[1] + c.at[1]];
                (0..3).for_each(|i| color[i] += c.color[i]);
                area += c.area;
            } else if far >= 3 && c.mean >= 0.0 {
                ring += c.mean;
                ring_cells += 1.0;
            }
        }
    }
    let color = color.map(|v| v / sum);
    let lit = bright(color);
    let apart = if ring_cells > 0.0 { stands(s, lit, ring / ring_cells) } else { 1.0 };
    // It goes out gently at the edge of the zone.
    let gain = (area / (PI * s.smallest * s.smallest)).min(1.0) * apart * (1.0 - ramp(d, 0.85, 1.0));
    let score = gain * lit * (0.2 + ((area / PI).sqrt() / (USUAL * s.size[1])).min(2.0));
    (score > 1e-4).then(|| Peak { score, at: at.map(|v| v / sum), gain, area, color })
}

/// A light found among the cells: how strong it is among the others, where (from the light of the
/// settings), how much it shows, its area, its color.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Peak {
    score: f32,
    at: [f32; 2],
    gain: f32,
    area: f32,
    color: [f32; 3],
}

/// How much is left of what is `far` pixels away from the light `p`, stronger: a lamp seen from
/// close is over many cells, and is one light all the same (`of_apart`).
fn left(p: &Peak, far: f32, cell: f32) -> f32 {
    let filled = (p.area / (9.0 * cell * cell)).min(1.0).powi(2);
    ramp(far / cell, 2.0 + 4.0 * filled, 3.0 + 6.0 * filled)
}

/// The strongest lights of the zone, the first one first (`fx_flare_several`).
fn several(cells: &[Cell], s: &Sense) -> Vec<Light> {
    let mut all: Vec<Peak> = (0..CELLS * CELLS).filter_map(|i| peak(cells, s, i % CELLS, i / CELLS)).take(PEAKS).collect();
    let mut out = Vec::new();
    while out.len() < s.count {
        let Some(best) = (0..all.len()).reduce(|a, b| if all[b].score > all[a].score { b } else { a }).filter(|b| all[*b].score > 1e-4) else { break };
        let best = all[best];
        for p in &mut all {
            let k = left(&best, (p.at[0] - best.at[0]).hypot(p.at[1] - best.at[1]), s.cell());
            p.score *= k;
            p.gain *= k;
        }
        out.push(found(s, best.at, best.gain, best.area, best.color));
    }
    out
}

/// The lights that the flare finds in the picture.
pub fn sense(src: &Frame, s: &Sense) -> Vec<Light> {
    let cells = cells(src, s);
    if s.several() { several(&cells, s) } else { vec![one(&cells, s)] }
}

/// The flare over `src`.
pub fn draw(src: &Frame, f: &Flare) -> Frame {
    let (w, h) = src.size();
    let lights = f.sense.as_ref().map_or_else(|| vec![f.light], |s| sense(src, s));
    let n = f.shapes.len();
    // The marks of the lens once, for all the lights.
    let spots = lights.iter().enumerate().filter(|(_, l)| l.shows()).flat_map(|(k, l)| f.shapes.iter().enumerate().filter(move |(_, s)| k == 0 || !s.is_mark()).map(move |(i, s)| s.spot(k * n + i, l)));
    let t = tiles(spots, w, h);
    par_frame(w, h, |x, y| {
        let tile = (y as usize / t.side) * t.across + x as usize / t.side;
        let mut l = [0f32; 3];
        for &i in &t.lists[t.starts[tile] as usize..t.starts[tile + 1] as usize] {
            let c = lit(&f.shapes[i as usize % n], x as f32 + 0.5, y as f32 + 0.5, &lights[i as usize / n], &lights, f.at);
            for (l, c) in l.iter_mut().zip(c) {
                *l += c;
            }
        }
        laid(src.get(x, y), l, f.blend)
    })
}

/// Shapes named by a pixel of the lists of `fx_flare_bins`: four numbers of 24 bits.
const NAMED: usize = 96;

/// The flare for the graphics card (`fx_open_flare`).
pub(crate) fn kernel(f: &Flare, w: u32, h: u32) -> FxKernel {
    if f.shapes.is_empty() && f.blend != 3 {
        return FxKernel::Identity;
    }
    let mut table: Vec<f32> = Vec::new();
    let first = f.shapes.len() * STRIDE;
    let total: usize = f.shapes.iter().map(|s| s.rays.len()).sum();
    // The pictures after the rays, each once.
    let mut pictures: Vec<(&Arc<Matter>, usize, usize)> = Vec::new();
    let mut end = first + total * RAY;
    for (m, level) in f.shapes.iter().filter_map(|s| s.picture.as_ref()) {
        if !pictures.iter().any(|(o, l, _)| Arc::ptr_eq(o, m) && l == level) {
            pictures.push((m, *level, end));
            end += m.levels[*level].texels.len();
        }
    }
    let mut rays = 0;
    for s in &f.shapes {
        let picture = s.picture.as_ref().and_then(|(m, level)| pictures.iter().find(|(o, l, _)| Arc::ptr_eq(o, m) && l == level)).map_or(0, |p| p.2);
        table.extend(s.table(first + rays * RAY, picture));
        rays += s.rays.len();
    }
    table.extend(f.shapes.iter().flat_map(|s| s.rays.iter().flatten()));
    pictures.iter().for_each(|(m, level, _)| table.extend_from_slice(&m.levels[*level].texels));
    let (side, across, down) = grid(w, h);
    let (starts, mut lists) = (table.len(), 0);
    let several = f.sense.filter(|s| s.several());
    let wide = several.map_or(0, |s| (s.count * f.shapes.len()).div_ceil(NAMED).max(1));
    if several.is_none() {
        // Wherever the light goes in its zone, and as large as the flare may be there.
        let (slack, most) = f.sense.filter(|s| s.stick).map_or((0.0, 1.0), |s| (s.zone, 1.5 * (1.0 + 0.3 * s.edge[0])));
        let spots = f.shapes.iter().enumerate().map(|(i, s)| {
            let turn = if slack > 0.0 { [0.0, 1.0] } else { [1.0, 0.0] };
            let mut spot = s.spot(i, &Light { scale: most, turn, ..Light::NONE });
            if !s.is_mark() {
                spot.reach = spot.reach.map(|r| r + slack * s.follow.abs());
            }
            spot
        });
        let t = tiles(spots, w, h);
        table.extend(t.starts.iter().map(|v| *v as f32));
        lists = table.len();
        table.extend(t.lists.iter().map(|v| *v as f32));
    }
    if table.is_empty() {
        table.push(0.0);
    }
    let found = if several.is_some() { 2.0 } else if f.sense.is_some() { 1.0 } else { 0.0 };
    let mut params = vec![side as f32, across as f32, starts as f32, lists as f32, f.blend as f32, found];
    params.extend(f.light.table());
    params.extend([f.at[0], f.at[1], f.shapes.len() as f32, f.sense.map_or(1, |s| s.count) as f32, wide as f32, if several.is_some() { down as f32 } else { 0.0 }]);
    // The lists of the tiles, and on a last line the lights.
    let bins = several.map(|s| ((across * wide).max(3 * s.count) as u32, down as u32 + 1));
    FxKernel::OpenFlare { sense: f.sense.map(|s| s.table()), bins, params, table }
}

impl VideoFx for OpenFlare {
    fn info(&self) -> &'static PluginInfo {
        &Self::INFO
    }
    fn apply(&self, frame: &mut Frame, p: &Params, ctx: &FxContext) {
        let f = layout(p, ctx, frame.width(), frame.height());
        if !f.shapes.is_empty() || f.blend == 3 {
            *frame = draw(frame, &f);
        }
    }
    fn kernel(&self, p: &Params, ctx: &FxContext, w: u32, h: u32) -> Option<FxKernel> {
        Some(kernel(&layout(p, ctx, w, h), w, h))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rveg_core::params::values;
    use rveg_core::{Envelope, FrameRate, Keyframe, Time};

    const SPECS: &[ParamSpec] = OpenFlare::INFO.params;

    fn at(secs: f64) -> FxContext {
        FxContext { time: Time::from_seconds(secs), scale: 1.0, frame_rate: FrameRate::new(30, 1), length: None }
    }

    fn over(back: Rgba, v: &ParamValues, secs: f64) -> Frame {
        let mut f = Frame::filled(96, 54, back);
        OpenFlare.apply(&mut f, &Params::new(SPECS, v), &at(secs));
        f
    }

    fn light(f: &Frame) -> f32 {
        f.pixels().iter().map(|p| p.r + p.g + p.b).sum()
    }

    /// One element alone, the light in the middle.
    fn alone(kind: Kind, set: ParamValues) -> ParamValues {
        let mut v = values([("center_x", 0.0.into()), ("center_y", 0.0.into())]);
        set_elements(&mut v, &[Element { values: set, ..Element::new(kind) }]);
        v
    }

    #[test]
    fn the_elements_live_among_the_values_of_the_effect() {
        // Without any: the first ready-made flare. Emptied by hand: nothing.
        let mut v = ParamValues::new();
        assert_eq!(elements(&v), LOOKS[0].elements());
        set_elements(&mut v, &[]);
        assert!(elements(&v).is_empty() && light(&over(Rgba::BLACK, &v, 0.0)) == 0.0);
        // Written and read again, in the order of the stack, past ten.
        let list: Vec<Element> = (0..13)
            .map(|i| {
                let kind = Kind::ALL[i % 18];
                let mut e = Element { name: if i == 3 { "Mine".into() } else { String::new() }, on: i != 5, solo: i == 7, ..Element::new(kind) };
                e.values.insert("size".into(), (i as f32 + 1.0).into());
                e
            })
            .collect();
        v.insert("intensity".into(), 80.0.into());
        set_elements(&mut v, &list);
        assert_eq!(elements(&v), list);
        assert_eq!(v["intensity"], 80.0.into());
        let json = serde_json::to_string(&v).unwrap();
        assert_eq!(elements(&serde_json::from_str(&json).unwrap()), list);
        // Fewer: nothing is left of the others.
        set_elements(&mut v, &list[..2]);
        assert_eq!(v.keys().filter(|k| split_key(k).is_some()).count(), 4);
        // Unknown kinds and settings of a later version are left out.
        v.insert(key(1, "kind"), "wormhole".into());
        v.insert(key(0, "depth"), 3.0.into());
        assert_eq!(elements(&v), list[..1]);
        assert_eq!(element_setting(&v, "00.size").map(|(n, s)| (n, s.id)), Some((0, "size")));
        assert!(element_setting(&v, "center_x").is_none() && element_setting(&v, "00.kind").is_none());
    }

    #[test]
    fn a_variation_keeps_the_elements_and_what_is_animated() {
        let look = LOOKS.iter().find(|l| l.stack.iter().any(|e| e.0 == Kind::Ghosts)).unwrap();
        let mut v = look.values();
        let ramp = ParamValue::Float(rveg_core::Envelope::ramp(rveg_core::Time::ZERO, 10.0, rveg_core::Time::from_seconds(1.0), 90.0, rveg_core::Curve::Linear));
        v.insert(key(0, "size"), ramp.clone());
        let (a, b) = (variation(&v, 1), variation(&v, 2));
        assert!(a != v && a != b);
        assert_eq!(a, variation(&v, 1));
        assert_eq!(a[&key(0, "size")], ramp);
        let kinds = |v: &ParamValues| elements(v).iter().map(|e| e.kind).collect::<Vec<_>>();
        assert_eq!(kinds(&a), kinds(&v));
        for e in elements(&a) {
            let known = |id: &String| e.kind.specs().iter().any(|s| s.id == id);
            assert!(e.values.keys().all(known));
        }
        // One element alone, even one that is off.
        let mut list = elements(&v);
        list[1].on = false;
        set_elements(&mut v, &list);
        let one = elements(&super::alone(&v, 1));
        assert_eq!((one.len(), one[0].kind, one[0].on), (1, list[1].kind, true));
    }

    #[test]
    fn elements_of_the_same_name_are_numbered() {
        let mut list = vec![Element::new(Kind::Glow), Element::new(Kind::Ghost), Element::new(Kind::Ghost), Element { name: "Mine".into(), ..Element::new(Kind::Ghost) }];
        assert_eq!(names(&list), ["Glow", "Lens ghost 1", "Lens ghost 2", "Mine"]);
        list.remove(1);
        assert_eq!(names(&list), ["Glow", "Lens ghost", "Mine"]);
    }

    #[test]
    fn a_former_flare_becomes_an_open_flare() {
        let ramp = |a: f32, b: f32| ParamValue::Float(rveg_core::Envelope::ramp(rveg_core::Time::ZERO, a, rveg_core::Time::from_seconds(1.0), b, rveg_core::Curve::Linear));
        let old = rveg_core::params::values([("strength", ramp(0.5, 1.5)), ("color", ParamValue::Color([0.2, 0.4, 1.0, 1.0])), ("center_x", ramp(-20.0, 20.0)), ("center_y", 5.0.into())]);
        let new = from_former(&old);
        assert_eq!((&new["center_x"], &new["center_y"], &new["tint"]), (&old["center_x"], &old["center_y"], &old["color"]));
        assert_eq!(new["intensity"], ramp(50.0, 150.0));
        assert_eq!(elements(&new).len(), LOOKS[0].stack.len());
    }

    #[test]
    fn every_ready_made_flare_is_sound() {
        let mut ids = std::collections::BTreeSet::new();
        for look in LOOKS {
            assert!(ids.insert(look.id), "{} twice", look.id);
            for (id, v) in look.settings {
                let spec = SPECS.iter().find(|s| s.id == *id).unwrap_or_else(|| panic!("{}: {id}", look.id));
                assert!(kept(spec, &(*v).into()), "{}: {id}", look.id);
            }
            for (kind, set) in look.stack {
                for (id, v) in *set {
                    let spec = kind.specs().iter().find(|s| s.id == *id).unwrap_or_else(|| panic!("{} {kind:?}: {id}", look.id));
                    assert!(kept(spec, &(*v).into()), "{} {kind:?}: {id}", look.id);
                }
            }
            // It lights the picture, never darkens it, and stays within bounds.
            let back = Rgba::rgb(0.2, 0.3, 0.25);
            let f = over(back, &look.values(), 1.0);
            assert!(f.pixels().iter().all(|p| p.r >= 0.199 && p.g >= 0.299 && p.b >= 0.249 && p.r.max(p.g).max(p.b) <= 1.001 && p.a > 0.999), "{}", look.id);
            assert!((0..40).any(|k| light(&over(Rgba::BLACK, &look.values(), k as f64 * 0.21)) > 60.0), "{}", look.id);
        }
        assert!(Family::ALL.iter().all(|f| LOOKS.iter().filter(|l| l.family == *f).count() >= 4) && LOOKS.len() >= 60);
    }

    /// Whether the value is of the setting's type and within its bounds.
    fn kept(spec: &ParamSpec, v: &ParamValue) -> bool {
        match (&spec.kind, v) {
            (rveg_core::ParamKind::Float { min, max, .. }, ParamValue::Float(e)) => (*min..=*max).contains(&e.value_at(Time::ZERO)),
            (rveg_core::ParamKind::Choice { options, .. }, ParamValue::Choice(c)) => (*c as usize) < options.len(),
            (rveg_core::ParamKind::Toggle { .. }, ParamValue::Toggle(_)) | (rveg_core::ParamKind::Color { .. }, ParamValue::Color(_)) => true,
            _ => false,
        }
    }

    #[test]
    fn each_kind_of_element_shines_and_none_reaches_past_its_box() {
        let own = rveg_core::pictures::keep(crate::flare_matter::small(32, 16, &[200; 32 * 16 * 3]));
        for kind in Kind::ALL {
            let mut set = values([("rotation", 20.0.into()), ("stretch", 20.0.into())]);
            if kind == Kind::Picture {
                assert_eq!(light(&over(Rgba::BLACK, &alone(kind, set.clone()), 0.5)), 0.0, "none chosen yet");
                set.insert("file".into(), own.as_str().into());
            }
            let mut v = alone(kind, set);
            v.insert("anamorphic".into(), 30.0.into());
            v.insert("center_x".into(), (-20.0).into());
            assert!(light(&over(Rgba::BLACK, &v, 0.5)) > 0.5, "{kind:?}");
            let f = layout(&Params::new(SPECS, &v), &at(0.5), 96, 54);
            for s in &f.shapes {
                // Around the box it says it reaches, nothing.
                for k in 0..64 {
                    let (sin, cos) = (k as f32 / 64.0 * TAU).sin_cos();
                    let m = cos.abs().max(sin.abs());
                    let (x, y) = (s.x + cos / m * (s.reach[0] + 0.01), s.y + sin / m * (s.reach[1] + 0.01));
                    assert_eq!(shape_light(s, x, y, &f.light), [0.0; 3], "{kind:?}");
                }
            }
        }
    }

    #[test]
    fn ghosts_line_up_through_the_center_of_the_lens() {
        let mut v = alone(Kind::Ghost, values([("distance", 200.0.into()), ("size", 10.0.into())]));
        v.insert("center_x".into(), (-30.0).into());
        v.insert("center_y".into(), (-20.0).into());
        let shapes = |v: &ParamValues| layout(&Params::new(SPECS, v), &at(0.0), 1000, 500).shapes;
        // Right across from the light: the other side of the center.
        assert!((shapes(&v)[0].x - 800.0).abs() < 0.1 && (shapes(&v)[0].y - 350.0).abs() < 0.1);
        v.insert("lens_x".into(), 10.0.into());
        assert!((shapes(&v)[0].x - 1000.0).abs() < 0.1);
        // Its settings take keyframes, like those of any effect.
        let env = Envelope::from_keys([Keyframe::at(0.0, 0.0, rveg_core::Curve::Linear), Keyframe::at(2.0, 200.0, rveg_core::Curve::Linear)]);
        v.insert(key(0, "distance"), env.into());
        let half = layout(&Params::new(SPECS, &v), &at(1.0), 1000, 500).shapes;
        assert!((half[0].x - 600.0).abs() < 0.1, "{}", half[0].x);
    }

    #[test]
    fn the_flare_swells_at_the_edge_and_goes_out_beyond() {
        let mut v = alone(Kind::Glow, values([]));
        v.insert("edge_boost".into(), 200.0.into());
        v.insert("outside".into(), 40.0.into());
        let power = |x: f32| {
            let mut v = v.clone();
            v.insert("center_x".into(), x.into());
            layout(&Params::new(SPECS, &v), &at(0.0), 1600, 900).shapes.first().map_or(0.0, |s| s.c1[0])
        };
        assert!((power(50.0) / power(0.0) - 3.0).abs() < 0.01, "{} {}", power(50.0), power(0.0));
        assert!(power(60.0) < power(50.0) && power(60.0) > 0.0 && power(80.0) == 0.0);
        // Off: the same everywhere in the picture.
        v.insert("edge_boost".into(), 0.0.into());
    }

    #[test]
    fn it_reads_the_picture_around_its_light() {
        let lit = |bright: f32| {
            let mut f = Frame::filled(96, 54, Rgba::rgb(0.1, 0.1, 0.1));
            for y in 24..30 {
                for x in 50..56 {
                    f.set(x, y, Rgba::rgb(bright, bright * 0.5, bright * 0.5));
                }
            }
            f
        };
        let s = Sense {
            at: [48.0, 27.0], zone: 12.0, threshold: 0.4, soft: 0.1, contrast: 0.25, smallest: 0.3, mode: 1, stick: true, depth: 0.0, color: 1.0, count: 1, lens: [48.0, 27.0], size: [96.0, 54.0], edge: [0.0, 0.1],
        };
        let one = |f: &Frame, s: &Sense| sense(f, s)[0];
        let (dark, bright) = (one(&lit(0.1), &s), one(&lit(0.9), &s));
        assert_eq!(dark.color, [0.0; 3]);
        // Onto the square, in its color.
        assert!((bright.shift[0] - 5.0).abs() < 0.5 && bright.shift[1].abs() < 0.5, "{bright:?}");
        assert!(bright.color[0] > 0.9 && bright.color[1] < 0.5, "{bright:?}");
        assert_eq!(bright.scale, 1.0);
        // A wall as bright all around is not a light, unless it is said to be.
        let wall = Frame::filled(96, 54, Rgba::rgb(0.9, 0.9, 0.9));
        assert_eq!(one(&wall, &s).color, [0.0; 3]);
        assert!(one(&wall, &Sense { contrast: 0.0, ..s }).color[0] > 0.99);
        // A blue neon is one.
        let mut neon = Frame::filled(96, 54, Rgba::rgb(0.05, 0.05, 0.05));
        (40..56).for_each(|x| (26..28).for_each(|y| neon.set(x, y, Rgba::rgb(0.1, 0.2, 1.0))));
        assert!(one(&neon, &s).color[2] > 0.9);
        // Behind an opaque clip, hidden.
        let front = Sense { mode: 2, stick: false, color: 0.0, ..s };
        assert_eq!(one(&lit(0.9), &front).color, [0.0; 3]);
        assert!((one(&Frame::filled(96, 54, Rgba::TRANSPARENT), &front).color[0] - 1.0).abs() < 1e-3);
    }

    /// A dark picture, 480 × 270, with a square lamp at each place, of each half size.
    fn street(lamps: &[(i32, i32, i32)]) -> Frame {
        let mut f = Frame::filled(480, 270, Rgba::rgb(0.08, 0.08, 0.1));
        for &(x, y, r) in lamps {
            for j in y - r..y + r {
                for i in x - r..x + r {
                    if (0..480).contains(&i) && (0..270).contains(&j) {
                        f.set(i as u32, j as u32, Rgba::rgb(1.0, 0.8, 0.5));
                    }
                }
            }
        }
        f
    }

    #[test]
    fn each_lamp_of_the_street_gets_its_flare() {
        let lamps = [(60, 60, 6), (180, 80, 4), (260, 95, 3), (300, 100, 2), (420, 200, 5)];
        let f = street(&lamps);
        let s = Sense {
            at: [240.0, 135.0], zone: 300.0, threshold: 0.6, soft: 0.1, contrast: 0.25, smallest: 1.35, mode: 1, stick: false, depth: 1.0, color: 0.0, count: 8, lens: [240.0, 135.0], size: [480.0, 270.0], edge: [0.0, 0.1],
        };
        let found = sense(&f, &s);
        assert_eq!(found.len(), lamps.len());
        // Each on its lamp, within a pixel, and the larger the lamp the larger its flare.
        for (x, y, r) in lamps {
            let near = |l: &Light| (240.0 + l.shift[0] - x as f32).hypot(135.0 + l.shift[1] - y as f32);
            let l = found.iter().min_by(|a, b| near(a).total_cmp(&near(b))).unwrap();
            assert!(near(l) < 1.0, "{x} {y} {l:?}");
            assert!(l.color[0] > if r > 2 { 0.99 } else { 0.7 }, "{r} {l:?}");
        }
        assert!(found.windows(2).all(|w| w[0].scale >= w[1].scale), "{found:?}");
        // Fewer are wanted: the strongest ones.
        let two = sense(&f, &Sense { count: 2, ..s });
        assert_eq!(two, found[..2]);
        // Out of the zone, none.
        assert_eq!(sense(&f, &Sense { at: [60.0, 60.0], zone: 50.0, ..s }).len(), 1);
        // Small ones left out.
        let large = sense(&f, &Sense { smallest: 9.0, ..s });
        assert!(large.iter().filter(|l| l.color[0] > 0.45).count() == 1 && large.iter().all(|l| l.color[0] < 0.7), "{large:?}");
        // Seen from close, one lamp has one flare, all over the picture as it may be.
        for r in [20, 40, 60] {
            let l = sense(&street(&[(230, 130, r)]), &s);
            assert_eq!(l.iter().filter(|l| l.color[0] > 0.05).count(), 1, "{r}: {l:?}");
        }
        // A lamp that moves by a third of a pixel at a time: its flare follows without a jump.
        let mut last: Option<[f32; 2]> = None;
        for k in 0..60 {
            let mut f = street(&[]);
            let x = 100.0 + k as f32 / 3.0;
            for j in 95..106 {
                for i in 80..140 {
                    let d = (i as f32 + 0.5 - x).hypot(j as f32 + 0.5 - 100.0);
                    let v = (4.5 - d).clamp(0.0, 1.0);
                    f.set(i, j, Rgba::rgb(0.08 + 0.92 * v, 0.08 + 0.8 * v, 0.1 + 0.5 * v));
                }
            }
            let l = sense(&f, &s);
            assert_eq!(l.len(), 1, "{k}");
            if let Some(last) = last.replace(l[0].shift) {
                assert!((l[0].shift[0] - last[0] - 1.0 / 3.0).abs() < 0.3 && (l[0].shift[1] - last[1]).abs() < 0.1, "{k}: {last:?} {:?}", l[0].shift);
            }
        }
    }

    #[test]
    fn a_flare_for_each_light_adds_up() {
        let mut v = alone(Kind::Glow, values([("size", 20.0.into())]));
        v.extend(values([("zone", 120.0.into()), ("depth", 0.0.into()), ("lights", 6.0.into())]));
        let added = |v: &ParamValues, lamps: &[(i32, i32, i32)]| {
            let mut f = street(lamps);
            let before = light(&f);
            OpenFlare.apply(&mut f, &Params::new(SPECS, v), &at(0.0));
            light(&f) - before
        };
        let (one, two) = (added(&v, &[(100, 100, 6)]), added(&v, &[(100, 100, 6), (330, 150, 6)]));
        assert!(one > 100.0 && (two / one - 2.0).abs() < 0.02, "{one} {two}");
        assert_eq!(added(&v, &[]), 0.0);
        // Dust on the lens, lit by each of the two.
        let marks = alone(Kind::Lens, values([("size", 60.0.into()), ("on_lens", ParamValue::Choice(5))]));
        v.retain(|k, _| split_key(k).is_none());
        v.extend(marks.into_iter().filter(|(k, _)| split_key(k).is_some()));
        assert!(added(&v, &[(100, 100, 6), (330, 150, 6)]) > 1.4 * added(&v, &[(100, 100, 6)]));
    }

    #[test]
    fn another_flare_takes_the_place_of_the_first() {
        let mut old = LOOKS[0].values();
        let path: ParamValue = Envelope::from_keys([Keyframe::at(0.0, -40.0, rveg_core::Curve::Linear), Keyframe::at(2.0, 40.0, rveg_core::Curve::Linear)]).into();
        old.insert("center_x".into(), path.clone());
        old.insert("intensity".into(), 60.0.into());
        old.insert("hue".into(), 90.0.into());
        let new = replaced(&old, &LOOKS[9].values());
        assert_eq!((&new["center_x"], &new["intensity"], &new["hue"]), (&path, &60.0.into(), &0.0.into()));
        assert_eq!(elements(&new), LOOKS[9].elements());
    }

    #[test]
    fn flickering_never_adds_light_and_a_failing_lamp_goes_out() {
        for style in 0..3 {
            let k: Vec<f32> = (0..600).map(|i| flicker(style, 1.0, 12.0, 3, i as f64 / 30.0)).collect();
            assert!(k.iter().all(|v| (0.0..=1.0).contains(v)) && k.iter().any(|v| *v > 0.8), "{style}");
            assert!(k.iter().any(|v| *v < 0.3), "{style}");
        }
        assert_eq!(flicker(0, 0.0, 8.0, 1, 3.0), 1.0);
    }
}
