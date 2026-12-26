//! The transitions, effects and blend modes that other programs share with Rustyveg, by the names
//! they give them.

use rveg_core::{ParamValue, ParamValues, PluginRef};
use rveg_video::blend::BlendMode;

/// A transition of another program.
#[derive(Clone, Debug, PartialEq)]
pub enum Look {
    /// One picture through the other.
    Dissolve,
    Known(PluginRef),
    /// Nothing here looks like it.
    Foreign,
}

fn plugin<const N: usize>(id: &str, params: [(&str, ParamValue); N]) -> Look {
    let values: ParamValues = params.into_iter().map(|(name, value)| (name.to_owned(), value)).collect();
    Look::Known(PluginRef::new(id, values))
}

/// The direction a name speaks of: to the left, to the right, upward, downward.
fn direction(name: &str, usual: u32) -> ParamValue {
    let named = ["left", "right", "up", "down"].iter().position(|d| name.split(|c: char| !c.is_alphanumeric()).any(|w| w == *d));
    ParamValue::Choice(named.map_or(usual, |d| d as u32))
}

/// The transition called `name`; `from`: the color it goes through, if it says so.
pub fn transition(name: &str, through: Option<[f32; 4]>) -> Look {
    let name = name.to_lowercase();
    let has = |words: &[&str]| words.iter().any(|w| name.contains(w));
    let hard = ("feather", ParamValue::from(0.02));
    let black = through.unwrap_or([0.0, 0.0, 0.0, 1.0]);
    match () {
        _ if has(&["dip to white", "fade to white", "dip white"]) => plugin("rveg.dip_to_color", [("color", [1.0f32; 4].into())]),
        _ if has(&["dip to", "fade to color", "fade to black", "fade through", "fade in fade out"]) => plugin("rveg.dip_to_color", [("color", black.into())]),
        _ if has(&["additive"]) && !has(&["non-additive", "non additive"]) => plugin("rveg.additive_dissolve", []),
        _ if has(&["dither"]) => plugin("rveg.noise_dissolve", []),
        _ if has(&["blur dissolve"]) => plugin("rveg.blur_dissolve", []),
        _ if has(&["morph cut", "smooth cut", "flow"]) => plugin("rveg.smooth_cut", []),
        _ if name.trim().is_empty() || has(&["dissolve", "cross fade", "crossfade", "constant power", "constant gain", "exponential fade"]) => Look::Dissolve,
        _ if has(&["clock wipe", "radial wipe", "clock"]) => plugin("rveg.clock_wipe", []),
        _ if has(&["gradient wipe", "luma"]) => plugin("rveg.luma_wipe", []),
        _ if has(&["checker"]) => plugin("rveg.checkerboard", []),
        _ if has(&["blind"]) => plugin("rveg.blinds", []),
        _ if has(&["barn door"]) => plugin("rveg.barn_doors", []),
        _ if has(&["star"]) => plugin("rveg.star", []),
        _ if has(&["iris"]) => {
            let shape = ["box", "diamond", "cross"].iter().position(|s| name.contains(s));
            shape.map_or_else(|| plugin("rveg.iris", []), |s| plugin("rveg.shape_iris", [("shape", ParamValue::Choice(s as u32))]))
        }
        _ if has(&["page"]) => plugin("rveg.page_curl", []),
        _ if has(&["whip"]) => plugin("rveg.whip_pan", [("direction", direction(&name, 0))]),
        _ if has(&["push"]) => plugin("rveg.push", [("direction", direction(&name, 0)), ("blur", 0.0.into())]),
        _ if has(&["slide"]) => plugin("rveg.slide", [("direction", direction(&name, 0)), ("blur", 0.0.into())]),
        _ if has(&["cube"]) => plugin("rveg.cube", []),
        _ if has(&["flip"]) => plugin("rveg.flip", []),
        _ if has(&["swap"]) => plugin("rveg.swap", []),
        _ if has(&["swirl"]) => plugin("rveg.swirl", []),
        _ if has(&["zoom"]) => plugin("rveg.zoom", []),
        _ if has(&["spin"]) => plugin("rveg.spin", []),
        _ if has(&["flash"]) => plugin("rveg.flash", []),
        _ if has(&["linear wipe", "edge wipe"]) || name.trim() == "wipe" => {
            let angle = match direction(&name, 1) {
                ParamValue::Choice(0) => 180.0,
                ParamValue::Choice(2) => -90.0,
                ParamValue::Choice(3) => 90.0,
                _ => 0.0,
            };
            plugin("rveg.linear_wipe", [("angle", angle.into()), hard])
        }
        _ => Look::Foreign,
    }
}

/// The wipe of number `code`, as film and television count them (SMPTE 258M).
pub fn wipe(code: u32) -> Look {
    let hard = || ("feather", ParamValue::from(0.02));
    let line = |angle: f32| plugin("rveg.linear_wipe", [("angle", angle.into()), hard()]);
    match code % 1000 {
        1 => line(0.0),
        2 => line(90.0),
        3 | 41 => line(45.0),
        4 | 42 => line(135.0),
        5 => line(-135.0),
        6 => line(-45.0),
        21 => plugin("rveg.barn_doors", [("opening", ParamValue::Choice(0)), hard()]),
        22 => plugin("rveg.barn_doors", [("opening", ParamValue::Choice(1)), hard()]),
        101 | 111 => plugin("rveg.shape_iris", [("shape", ParamValue::Choice(0)), hard()]),
        102 => plugin("rveg.shape_iris", [("shape", ParamValue::Choice(1)), hard()]),
        119 | 120 => plugin("rveg.iris", [hard()]),
        201..=208 => plugin("rveg.clock_wipe", []),
        _ => Look::Foreign,
    }
}

/// The effect called `name`, if it only has to be there: no setting is read.
pub fn effect(name: &str) -> Option<PluginRef> {
    let name = name.trim().to_lowercase();
    let make = |id: &str, params: &[(&str, ParamValue)]| Some(PluginRef::new(id, params.iter().map(|(n, v)| ((*n).to_owned(), v.clone())).collect()));
    match name.as_str() {
        "horizontal flip" | "flop" | "flipped" => make("rveg.flip_picture", &[("horizontal", true.into()), ("vertical", false.into())]),
        "vertical flip" | "flip" => make("rveg.flip_picture", &[("horizontal", false.into()), ("vertical", true.into())]),
        "black & white" | "black and white" | "desaturate" => make("rveg.black_white", &[]),
        "invert" => make("rveg.invert", &[]),
        "sepia" => make("rveg.sepia", &[]),
        _ => None,
    }
}

/// The blend mode called `name`; `None`: there is no such one.
pub fn blend(name: &str) -> Option<BlendMode> {
    let plain: String = name.chars().filter(|c| c.is_alphanumeric()).flat_map(char::to_lowercase).collect();
    Some(match plain.as_str() {
        "" | "normal" | "composite" | "sourcealpha" => BlendMode::SourceAlpha,
        "add" | "lineardodge" | "lineardodgeadd" | "additive" => BlendMode::Add,
        "subtract" => BlendMode::Subtract,
        "difference" => BlendMode::Difference,
        "exclusion" => BlendMode::Exclusion,
        "divide" => BlendMode::Divide,
        "multiply" => BlendMode::Multiply,
        "screen" => BlendMode::Screen,
        "overlay" => BlendMode::Overlay,
        "hardlight" => BlendMode::HardLight,
        "softlight" => BlendMode::SoftLight,
        "vividlight" => BlendMode::VividLight,
        "linearlight" => BlendMode::LinearLight,
        "pinlight" => BlendMode::PinLight,
        "hardmix" => BlendMode::HardMix,
        "darken" => BlendMode::Darken,
        "lighten" => BlendMode::Lighten,
        "darkercolor" => BlendMode::DarkerColor,
        "lightercolor" => BlendMode::LighterColor,
        "colorburn" => BlendMode::ColorBurn,
        "linearburn" => BlendMode::LinearBurn,
        "colordodge" => BlendMode::ColorDodge,
        "hue" => BlendMode::Hue,
        "saturation" => BlendMode::Saturation,
        "color" => BlendMode::Color,
        "luminosity" => BlendMode::Luminosity,
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Registry;

    /// Everything these names become is there, with settings that exist.
    #[test]
    fn what_the_names_become_exists() {
        let r = Registry::builtin();
        let known = |look: Look| {
            let Look::Known(p) = look else { panic!("{look:?}") };
            let info = r.info(&p.plugin).unwrap_or_else(|| panic!("{}", p.plugin));
            assert!(r.transition(&p.plugin).is_some());
            assert!(p.params.keys().all(|k| info.params.iter().any(|s| s.id == k)), "{p:?}");
            p
        };
        let names = [
            "Dip to Black", "Dip to White", "Dip To Color Dissolve", "Additive Dissolve", "Dither Dissolve", "Morph Cut", "Clock Wipe", "Gradient Wipe", "Checker Wipe", "Venetian Blinds", "Barn Doors", "Star Iris",
            "Iris Round", "Iris Box", "Iris Diamond", "Iris Cross", "Page Peel", "Whip Up", "Push", "Push Up", "Slide", "Cube Spin", "Flip Over", "Swap", "Swirl", "Cross Zoom", "Spin Away", "Flash", "Linear Wipe", "Wipe",
        ];
        names.into_iter().for_each(|n| drop(known(transition(n, None))));
        assert_eq!(known(transition("Push Up", None)).params["direction"], ParamValue::Choice(2));
        assert_eq!(known(transition("Dip to Color", Some([1.0, 0.0, 0.0, 1.0]))).params["color"], ParamValue::Color([1.0, 0.0, 0.0, 1.0]));
        for n in ["Cross Dissolve", "Film Dissolve", "Non-Additive Dissolve", "Cross Fade (+3dB)", "Constant Power", ""] {
            assert_eq!(transition(n, None), Look::Dissolve, "{n}");
        }
        assert_eq!(transition("Portals", None), Look::Foreign);
        for code in [1, 2, 3, 4, 5, 6, 21, 22, 101, 102, 119, 201, 1001] {
            known(wipe(code));
        }
        assert_eq!(wipe(77), Look::Foreign);
        for n in ["Horizontal Flip", "Flop", "Vertical Flip", "Black & White", "Desaturate", "Invert", "Sepia"] {
            let p = effect(n).unwrap();
            assert!(r.video_fx(&p.plugin).is_some_and(|f| p.params.keys().all(|k| f.info().params.iter().any(|s| s.id == k))), "{n}");
        }
        assert_eq!(effect("Lumetri Color"), None);
        assert_eq!((blend("Hard Light"), blend("normal"), blend("Dissolve")), (Some(BlendMode::HardLight), Some(BlendMode::SourceAlpha), None));
    }
}
