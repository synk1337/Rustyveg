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
//! colored light goes to white by itself, as on film. What the flare reads in the picture (is the
//! light hidden, does it flash) is measured first, on a few points around the light ([`sense`],
//! `fx_flare_sense`).

use std::f32::consts::{PI, TAU};

use rveg_core::i18n::n_;
use rveg_core::{ParamSpec, ParamValue, ParamValues, Params, PluginInfo, PluginRef};

use crate::color::{display_decode, display_encode, luma709 as luma};
pub use crate::flare_looks::LOOKS;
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
    ParamSpec::float("zone", n_("Zone"), "%", 0.5, 60.0, 5.0),
    ParamSpec::float("threshold", n_("Threshold"), "%", 0.0, 100.0, 70.0),
    ParamSpec::float("smoothness", n_("Smoothness"), "%", 1.0, 100.0, 20.0),
    ParamSpec::toggle("stick", n_("Stick to the light"), false),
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
        "zone" => n_("How far around the light the picture is looked at (in % of the height)"),
        "threshold" => n_("From this brightness on, the picture counts as a light"),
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
    ParamSpec::choice("on_lens", n_("On the lens"), &[n_("Dust"), n_("Scratches"), n_("Drops"), n_("Smudges"), n_("Frost")], 0),
    ParamSpec::float("amount", n_("Quantity"), "%", 1.0, 100.0, 50.0),
    ParamSpec::float("grain", n_("Size of the marks"), "%", 5.0, 500.0, 100.0),
    SEED,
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
        _ => return None,
    })
}

impl Kind {
    pub const ALL: [Kind; 16] = [
        Kind::Glow,
        Kind::Rays,
        Kind::Glint,
        Kind::Starburst,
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
            Kind::Lens => n_("Dust, scratches, drops, smudges or frost, lit by the light"),
        }
    }

    /// Whether it is made by the lens (reflections, dirt), not by the light itself.
    pub fn is_lens(self) -> bool {
        matches!(self, Kind::Ghost | Kind::Ghosts | Kind::Halo | Kind::Hoop | Kind::Caustic | Kind::Orbs | Kind::Lens)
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
pub const PLACE: [&str; 14] = ["mix", "center_x", "center_y", "lens_x", "lens_y", "intensity", "size", "blend", "react", "zone", "threshold", "smoothness", "stick", "sampled"];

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

/// Values per shape in the table of `fx_open_flare`, in the order of [`Shape::table`].
pub const STRIDE: usize = 26;
/// Values per ray ([`Shape::rays`]): how far off its place (in steps), the cosine and sine of its
/// angle, its length, its half width, its brightness, and where it starts.
pub const RAY: usize = 7;

/// One shape as drawn: its center (pixels), the matrix that turns pixels into its own coordinates
/// (reach 1), how much of the light's shift it follows, its inner and outer colors times its
/// brightness (linear light), how much of the rainbow, the values of its form, its rays, and how
/// far it reaches from its center.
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
}

impl Shape {
    fn table(&self, rays: usize) -> [f32; STRIDE] {
        let mut t = [0f32; STRIDE];
        t[..8].copy_from_slice(&[self.form as f32, self.x, self.y, self.m[0], self.m[1], self.m[2], self.m[3], self.follow]);
        t[8..11].copy_from_slice(&self.c1);
        t[11..14].copy_from_slice(&self.c2);
        t[14] = self.spectrum;
        t[15..24].copy_from_slice(&self.p);
        t[24] = rays as f32;
        t[25] = self.rays.len() as f32;
        t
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
fn spectral(u: f32) -> [f32; 3] {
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

/// The light of a shape at the pixel center (`x`, `y`), the light being shifted by `shift`
/// (`of_shape` in WGSL).
fn shape_light(s: &Shape, x: f32, y: f32, shift: [f32; 2]) -> [f32; 3] {
    let (dx, dy) = (x - s.x - shift[0] * s.follow, y - s.y - shift[1] * s.follow);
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

/// What the flare reads in the picture around the light ([`sense`]): the light and the zone
/// (pixels), the threshold and how soft it is, what is read (1: the light, 2: the transparency),
/// whether the flare goes onto the brightest part, and how much of its color it takes.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Sense {
    pub x: f32,
    pub y: f32,
    pub zone: f32,
    pub threshold: f32,
    pub soft: f32,
    pub mode: u32,
    pub stick: bool,
    pub color: f32,
}

/// What was read: how much of the light shows, where it is from the point given, and its color.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Sensed {
    pub shows: f32,
    pub shift: [f32; 2],
    pub color: [f32; 3],
}

impl Sensed {
    const PLAIN: Sensed = Sensed { shows: 1.0, shift: [0.0; 2], color: [1.0; 3] };
}

/// A flare at an instant, for a picture of a given size.
#[derive(Clone, Debug, PartialEq)]
pub struct Flare {
    pub shapes: Vec<Shape>,
    pub blend: u32,
    pub sense: Option<Sense>,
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
    /// 0 when the light is on the center of the lens, 1 toward the edges.
    away: f32,
    zone: f32,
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
    let mode = p.choice("react");
    let sense = (mode > 0 || p.toggle("stick") || percent("sampled") > 0.0).then(|| Sense {
        x: light[0],
        y: light[1],
        zone: (percent("zone") * hf).max(1.0),
        threshold: percent("threshold"),
        soft: percent("smoothness") * 0.5,
        mode,
        stick: p.toggle("stick"),
        color: percent("sampled"),
    });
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
        away: ((light[0] - lens[0]).hypot(light[1] - lens[1]) / (0.75 * hf)).min(1.0),
        zone: sense.filter(|s| s.stick).map_or(0.0, |s| s.zone),
    };
    let list = elements(p.values());
    let solo = list.iter().any(|e| e.solo && e.on);
    let mut shapes = Vec::new();
    if whole.bright > 1e-4 {
        for (i, e) in list.iter().enumerate().filter(|(_, e)| e.on && (!solo || e.solo)) {
            build(&whole, e, i as u32, t, &mut shapes);
        }
    }
    shapes.retain(|s| {
        let lit = s.c1.iter().chain(&s.c2).any(|c| *c > 1e-5);
        // Out of the picture, wherever the light goes in its zone.
        let slack = whole.zone * s.follow.abs();
        lit && s.x + s.reach[0] + slack > 0.0 && s.x - s.reach[0] - slack < wf && s.y + s.reach[1] + slack > 0.0 && s.y - s.reach[1] - slack < hf
    });
    Flare { shapes, blend: p.choice("blend"), sense }
}

/// Where a shape goes: its center (pixels), half sizes (pixels), turn (radians), and how much of
/// the light's moves it follows.
struct Place {
    at: [f32; 2],
    half: [f32; 2],
    turn: f32,
    follow: f32,
}

/// Adds the shapes of the element `e` (the `index`-th) to `out`.
fn build(g: &Whole, e: &Element, index: u32, t: rveg_core::Time, out: &mut Vec<Shape>) {
    let p = e.params();
    let f = |id: &str| p.float(id, t);
    let pc = |id: &str| p.float(id, t) / 100.0;
    let shown = pc("where");
    let c = smooth01(g.away);
    let there = if shown >= 0.0 { 1.0 - shown + shown * c } else { 1.0 + shown - shown * (1.0 - c) };
    let bright = pc("brightness") * g.bright * there;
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
    let seed = seed.wrapping_mul(97).wrapping_add(index.wrapping_mul(7919));
    let times = |c: [f32; 3], k: f32| c.map(|v| v * k);
    let mut add = |form: u32, at: Place, colors: ([f32; 3], [f32; 3]), k: f32, reach: [f32; 2], v: &[f32], rays: Vec<[f32; RAY]>| {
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
            add(S_GLOW, place(along, radius), (c1, c2), 1.0, whole, &[0.012 + 0.75 * s * s], Vec::new());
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
            add(S_RAYS, place(along, radius), (c1, c2), 1.0, whole, &[if hollow > 0.0 { 0.7 } else { 0.0 }, hair, 1.4, if hollow > 0.0 { 0.45 } else { 0.0 }], rays);
        }
        Kind::Glint => {
            let n = f("count").round().max(2.0) as u32;
            let (thick, second, k, speed) = (pc("thickness"), pc("second"), pc("shimmer"), pc("shimmer_speed"));
            let rays = (0..n).map(|i| {
                let len = if i % 2 == 1 { second.max(0.02) } else { 1.0 };
                ray(i, n, 0.0, len * shimmer(i, k * 0.7, speed), thick * 0.16 * len.sqrt(), 2.2, 0.0)
            });
            add(S_RAYS, place(along, radius), (c1, c2), 1.0, whole, &[0.0, hair, 2.2], rays.collect());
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
            add(S_RAYS, place(along, radius), (c1, c2), 1.0, whole, &[0.0, hair, 2.0], rays.collect());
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
            add(S_RAYS, place(along, radius), (c1, c2), 1.0, whole, &[0.8, hair, 0.7], rays.collect());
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
            add(S_RAYS, place(along, radius), (c1, c2), 1.0, whole, &[1.0, hair * 0.8, 1.2], rays.collect());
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
            add(S_STREAK, at, (c1, c2), k * 1.6, whole, &[pc("halo")], Vec::new());
            let (sin, cos) = turn.sin_cos();
            for i in 0..f("lines").round().max(0.0) as u32 {
                let r = |salt| random(i, seed, salt);
                let off = (r(1) + r(2) - 1.0) * pc("spread") * 0.5 * g.h * g.size;
                let slide = (r(6) - 0.5) * 0.25 * radius;
                let (at, k) = line([base.at[0] - sin * off + cos * slide, base.at[1] + cos * off + sin * slide], radius * (0.25 + 0.75 * r(3)), half * (0.35 + 0.65 * r(4)));
                add(S_STREAK, at, (c1, c2), k * (0.15 + 0.6 * r(5)), whole, &[0.0], Vec::new());
            }
        }
        Kind::Plasma => {
            let slide = ((g.secs * pc("speed") as f64 * 0.45) % 4096.0) as f32;
            add(S_PLASMA, place(along, radius), (c1, c2), 1.6, whole, &[1.5 + 8.0 * pc("detail"), pc("contrast"), slide, 0.35, (seed % 65_536) as f32], Vec::new());
        }
        Kind::Ghost => {
            let mut v = iris_values(&p, t, g.fringe, radius);
            v[8] = 0.2;
            add(S_IRIS, place(along, radius), (c1, c2), 1.0, [1.0 + v[5]; 2], &v, Vec::new());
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
                add(S_IRIS, at, (own(c), own(c)), (0.25 + 1.1 * r(5)) / (0.45 + 0.55 * big), [1.0 + v[5]; 2], &v, Vec::new());
            }
        }
        Kind::Halo | Kind::Hoop => {
            let thick = (pc("thickness") * 0.5).clamp(0.004, 0.5).max(1.2 / radius.max(1.0));
            let arc = (f("arc") * 0.5).to_radians();
            let v = [thick, arc, (arc * pc("arc_softness")).max(0.01), pc("texture"), f("count").round().max(8.0), (seed % 65_536) as f32];
            add(S_RING, place(along, radius), (c1, c2), 1.0, whole, &v, Vec::new());
        }
        Kind::Caustic => {
            let fringe = (pc("fringe") * 0.16 * g.fringe).min(0.5);
            add(S_CAUSTIC, place(along, radius), (c1, c2), 2.0, [1.0 + fringe; 2], &[2.0 + 22.0 * pc("sharpness"), 1.0 + 12.0 * (1.0 - pc("opening")), pc("fill") * 0.5, 0.0, fringe], Vec::new());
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
                add(S_IRIS, at, (c, c), 0.3 + 0.9 * r(5), [1.0 + v[5]; 2], &v, Vec::new());
            }
        }
        Kind::Lens => {
            let (amount, grain) = (pc("amount"), pc("grain"));
            let (sizes, kind) = (g.h * grain, p.choice("on_lens"));
            // The marks stay where they are on the lens: the light only reveals those near it.
            let lit = |x: f32, y: f32| {
                let d = (x - g.light[0] - axis[0] * along).hypot(y - g.light[1] - axis[1] * along) / radius.max(1.0);
                let k = (1.0 - d * d).max(0.0);
                k * k
            };
            let spot = |x: f32, y: f32, half: [f32; 2], turn: f32| Place { at: [x, y], half, turn, follow: 0.0 };
            match kind {
                0 => {
                    for i in 0..(260.0 * amount) as u32 {
                        let r = |salt| random(i, seed, salt);
                        let (x, y) = (r(1) * g.w, r(2) * g.h);
                        let k = lit(x, y);
                        if k < 0.01 {
                            continue;
                        }
                        let big = (0.0022 + 0.02 * r(3).powi(5)) * sizes;
                        let half = [big * (0.8 + 0.4 * r(4)), big];
                        let soft = 0.35 + 0.6 * r(6);
                        add(S_IRIS, spot(x, y, half, r(5) * TAU), (c1, c2), k * (0.15 + 0.85 * r(7) * r(7)) * 0.9, whole, &[0.0, 1.0, soft, 0.3 * r(8), 0.5, 0.0, 0.8, 0.12], Vec::new());
                    }
                }
                1 => {
                    for i in 0..(90.0 * amount) as u32 {
                        let r = |salt| random(i, seed, salt);
                        let (x, y) = (r(1) * g.w, r(2) * g.h);
                        let a = r(3) * PI;
                        // A scratch shines when it runs around the light, as those of a car's paint.
                        let to = (y - g.light[1]).atan2(x - g.light[0]);
                        let across = (a - to).sin().abs();
                        let k = lit(x, y) * across.powi(4);
                        if k < 0.01 {
                            continue;
                        }
                        let half = (0.0011 * (0.5 + r(5)) * sizes).max(1.2);
                        add(S_STREAK, spot(x, y, [(0.02 + 0.1 * r(4) * r(4)) * sizes, half], a), (c1, c2), k * (0.2 + 0.8 * r(6)) * 0.8, whole, &[0.1], Vec::new());
                    }
                }
                2 => {
                    for i in 0..(120.0 * amount) as u32 {
                        let r = |salt| random(i, seed, salt);
                        let (x, y) = (r(1) * g.w, r(2) * g.h);
                        let k = lit(x, y);
                        if k < 0.01 {
                            continue;
                        }
                        // Bright on the side away from the light, as a small lens.
                        let to = (y - g.light[1]).atan2(x - g.light[0]);
                        let big = (0.005 + 0.03 * r(3).powi(3)) * sizes;
                        add(S_CAUSTIC, spot(x, y, [big, big * (0.85 + 0.3 * r(4))], to), (c1, c2), k * (0.6 + 1.2 * r(5)), [1.08; 2], &[3.0 + 4.0 * r(6), 1.5, 0.1, 0.0, 0.05], Vec::new());
                    }
                }
                _ => {
                    let at = Place { at: place(along, radius).at, half: [radius * stretch, radius / stretch], turn, follow: 1.0 - along };
                    let frost = kind == 4;
                    let k = if frost { 1.3 } else { 0.7 };
                    add(S_LENS, at, (c1, c2), k, whole, &[if frost { 5.0 } else { 3.2 } / sizes.max(1.0), if frost { 1.0 } else { 0.0 }, amount, 0.0, (seed % 65_536) as f32], Vec::new());
                }
            }
        }
    }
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

/// Which shapes reach each tile of the picture: the side of the tiles (pixels), how many across,
/// where the list of each tile starts, and the lists.
struct Tiles {
    side: usize,
    across: usize,
    starts: Vec<u32>,
    lists: Vec<u32>,
}

fn tiles(f: &Flare, w: u32, h: u32) -> Tiles {
    let side = (w.max(h).div_ceil(72)).max(16) as usize;
    let (across, down) = ((w as usize).div_ceil(side), (h as usize).div_ceil(side));
    let slack = f.sense.filter(|s| s.stick).map_or(0.0, |s| s.zone);
    let mut lists: Vec<Vec<u32>> = vec![Vec::new(); across * down];
    for (i, s) in f.shapes.iter().enumerate() {
        let more = slack * s.follow.abs() + 1.0;
        let span = |c: f32, r: f32, n: usize| {
            let from = ((c - r - more) / side as f32).floor().clamp(0.0, n as f32) as usize;
            let to = ((c + r + more) / side as f32).floor().clamp(-1.0, n as f32 - 1.0) as i64;
            (from as i64, to)
        };
        let ((x0, x1), (y0, y1)) = (span(s.x, s.reach[0], across), span(s.y, s.reach[1], down));
        // The corners of the box around a round shape are empty.
        let round = !matches!(s.form, S_STREAK) && (s.reach[0] - s.reach[1]).abs() < 0.01 * s.reach[0];
        for y in y0..=y1 {
            for x in x0..=x1 {
                if round {
                    let away = |c: f32, k: i64| (k as f32 * side as f32 - c).max(c - (k + 1) as f32 * side as f32).max(0.0);
                    let r = s.reach[0] + more;
                    if away(s.x, x).powi(2) + away(s.y, y).powi(2) > r * r {
                        continue;
                    }
                }
                lists[y as usize * across + x as usize].push(i as u32);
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

/// Points looked at across the zone.
const POINTS: i32 = 24;

/// What the flare reads in the picture (`fx_flare_sense`).
pub fn sense(src: &Frame, s: &Sense) -> Sensed {
    let (w, h) = (src.width() as i32, src.height() as i32);
    let (mut weight, mut lit, mut at, mut color, mut sum) = (0f32, 0f32, [0f32; 2], [0f32; 3], 0f32);
    for j in 0..POINTS {
        for i in 0..POINTS {
            let (u, v) = ((i as f32 + 0.5) / POINTS as f32 * 2.0 - 1.0, (j as f32 + 0.5) / POINTS as f32 * 2.0 - 1.0);
            let d = u * u + v * v;
            if d >= 1.0 {
                continue;
            }
            let k = 1.0 - d;
            let x = (s.x + u * s.zone).floor().clamp(0.0, w as f32 - 1.0) as u32;
            let y = (s.y + v * s.zone).floor().clamp(0.0, h as f32 - 1.0) as u32;
            let px = src.get(x, y);
            let bright = luma([px.r, px.g, px.b]);
            let seen = if s.mode == 2 { 1.0 - px.a } else { ramp(bright, s.threshold - s.soft, s.threshold + s.soft) };
            weight += k;
            lit += k * seen;
            // The brightest part counts most.
            let pull = k * seen * seen * (0.02 + bright * bright);
            sum += pull;
            at[0] += pull * u;
            at[1] += pull * v;
            color[0] += pull * px.r;
            color[1] += pull * px.g;
            color[2] += pull * px.b;
        }
    }
    sensed(s, weight, lit, at, color, sum)
}

fn sensed(s: &Sense, weight: f32, lit: f32, at: [f32; 2], color: [f32; 3], sum: f32) -> Sensed {
    // A lamp is small in the zone: from a twelfth of it on, the flare is whole.
    let share = lit / weight.max(1e-6);
    let shows = if s.mode == 0 { 1.0 } else if s.mode == 2 { share } else { (share * 12.0).min(1.0) };
    let mut out = Sensed { shows, ..Sensed::PLAIN };
    if sum > 1e-6 {
        if s.stick {
            out.shift = [at[0] / sum * s.zone, at[1] / sum * s.zone];
        }
        // Its hue only: how bright the flare is does not change.
        let c = color.map(|v| v / sum);
        let top = c[0].max(c[1]).max(c[2]).max(1e-4);
        out.color = c.map(|v| 1.0 + (display_decode((v / top).clamp(0.0, 1.0)) - 1.0) * s.color);
    }
    out
}

/// The flare over `src`.
pub fn draw(src: &Frame, f: &Flare) -> Frame {
    let (w, h) = src.size();
    let t = tiles(f, w, h);
    let seen = f.sense.as_ref().map_or(Sensed::PLAIN, |s| sense(src, s));
    par_frame(w, h, |x, y| {
        let tile = (y as usize / t.side) * t.across + x as usize / t.side;
        let mut l = [0f32; 3];
        for &i in &t.lists[t.starts[tile] as usize..t.starts[tile + 1] as usize] {
            let c = shape_light(&f.shapes[i as usize], x as f32 + 0.5, y as f32 + 0.5, seen.shift);
            for (l, c) in l.iter_mut().zip(c) {
                *l += c;
            }
        }
        for (l, c) in l.iter_mut().zip(seen.color) {
            *l *= c * seen.shows;
        }
        laid(src.get(x, y), l, f.blend)
    })
}

/// The flare for the graphics card (`fx_open_flare`).
fn kernel(f: &Flare, w: u32, h: u32) -> FxKernel {
    if f.shapes.is_empty() && f.blend != 3 {
        return FxKernel::Identity;
    }
    let t = tiles(f, w, h);
    let mut table: Vec<f32> = Vec::new();
    let first = f.shapes.len() * STRIDE;
    let mut rays = 0;
    for s in &f.shapes {
        table.extend(s.table(first + rays * RAY));
        rays += s.rays.len();
    }
    table.extend(f.shapes.iter().flat_map(|s| s.rays.iter().flatten()));
    let starts = table.len();
    table.extend(t.starts.iter().map(|v| *v as f32));
    let lists = table.len();
    table.extend(t.lists.iter().map(|v| *v as f32));
    if table.is_empty() {
        table.push(0.0);
    }
    let params = vec![t.side as f32, t.across as f32, starts as f32, lists as f32, f.blend as f32, if f.sense.is_some() { 1.0 } else { 0.0 }];
    let sense = f.sense.map(|s| vec![s.x, s.y, s.zone, s.threshold, s.soft, s.mode as f32, if s.stick { 1.0 } else { 0.0 }, s.color]);
    FxKernel::OpenFlare { sense, params, table }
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
                let kind = Kind::ALL[i % 16];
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
        for kind in Kind::ALL {
            let v = alone(kind, values([("rotation", 20.0.into()), ("stretch", 20.0.into())]));
            let mut v = v;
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
                    assert_eq!(shape_light(s, x, y, [0.0; 2]), [0.0; 3], "{kind:?}");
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
        let s = Sense { x: 48.0, y: 27.0, zone: 12.0, threshold: 0.4, soft: 0.1, mode: 1, stick: true, color: 1.0 };
        let (dark, bright) = (sense(&lit(0.1), &s), sense(&lit(0.9), &s));
        assert_eq!(dark.shows, 0.0);
        assert!(bright.shows > 0.9, "{bright:?}");
        // Onto the square, in its color.
        assert!((bright.shift[0] - 5.0).abs() < 1.0 && bright.shift[1].abs() < 1.0, "{bright:?}");
        assert!(bright.color[0] > 0.99 && bright.color[1] < 0.5);
        // Behind an opaque clip, hidden.
        let front = Sense { mode: 2, ..s };
        assert_eq!(sense(&lit(0.9), &front).shows, 0.0);
        assert_eq!(sense(&Frame::filled(96, 54, Rgba::TRANSPARENT), &front).shows, 1.0);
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
