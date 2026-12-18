//! Ready-made looks (step 5, § 4.6 point 7).
//!
//! A look is one or two correction layers made with Rustyveg's tools (wheels, adjustments,
//! curves) and placed at the bottom of the stack: it applies to the already graded image.
//! Nothing is baked into a LUT: a look stays exact on every source, is adjusted like any other
//! layer and can be animated; its intensity is the opacity of its layers. A look's layers carry
//! its name ("Look: …"): choosing another look replaces them, other layers stay.

use rveg_core::i18n::{n_, tr};
use rveg_core::{Envelope, Time};

use crate::color::{Curves, Grade, Wheel};
use crate::secondary::Layer;

/// Start of the name of a look's layers.
pub const PREFIX: &str = "Look: ";
/// Start of the name of a look's layers in projects saved before the interface was in English.
const LEGACY_PREFIX: &str = "Look : ";

/// A look of the library.
#[derive(Clone, Copy, Debug)]
pub struct Look {
    /// Displayed name, and name of its layers after [`PREFIX`].
    pub name: &'static str,
    /// What it does, in one sentence.
    pub hint: &'static str,
    /// Its (French) name in projects saved before the interface was in English.
    legacy: &'static str,
    build: fn() -> Vec<Grade>,
}

impl PartialEq for Look {
    fn eq(&self, other: &Look) -> bool {
        self.name == other.name
    }
}

impl Eq for Look {}

impl Look {
    /// Its layers, at full intensity.
    pub fn layers(&self) -> Vec<Layer> {
        (self.build)().into_iter().map(|correction| Layer { name: format!("{PREFIX}{}", self.name), correction, ..Layer::default() }).collect()
    }
}

/// The library, in display order.
pub const LOOKS: [Look; 13] = [
    Look {
        name: n_("Blockbuster"),
        hint: n_("Teal shadows, orange skin tones and highlights, strong contrast: the look of big action movies."),
        legacy: "Blockbuster",
        build: blockbuster,
    },
    Look {
        name: n_("Soft cinema"),
        hint: n_("Gentle S-curve, barely lifted blacks, rolled-off highlights, slightly restrained colors."),
        legacy: "Ciné doux",
        build: cine_doux,
    },
    Look { name: n_("Warm film"), hint: n_("An old film stock: warm light, milky blacks, softened whites."), legacy: "Pellicule chaude", build: pellicule_chaude },
    Look { name: n_("Faded"), hint: n_("Vintage photo: gray blacks, faded colors, greenish shadows, warm highlights."), legacy: "Délavé", build: delave },
    Look { name: n_("Bleach bypass"), hint: n_("Like a bleach bypass print: muted colors, hard contrast, metallic look."), legacy: "Sans blanchiment", build: sans_blanchiment },
    Look { name: n_("Pop colors"), hint: n_("Vivid colors that do not burn skin tones (vibrance), punchy contrast."), legacy: "Couleurs pop", build: couleurs_pop },
    Look { name: n_("Summer"), hint: n_("Warm, golden light, vivid colors."), legacy: "Été", build: ete },
    Look { name: n_("Winter"), hint: n_("Cold, clear light, restrained colors."), legacy: "Hiver", build: hiver },
    Look { name: n_("Day for night"), hint: n_("A night shot in broad daylight: dark, bluish, low saturation."), legacy: "Nuit américaine", build: nuit_americaine },
    Look { name: n_("Thriller"), hint: n_("Cold green tint, muted colors, hard contrast."), legacy: "Thriller", build: thriller },
    Look {
        name: n_("Cross process"),
        hint: n_("Shifted colors of a slide film developed as a negative: blue shadows, yellow-green highlights."),
        legacy: "Procédé croisé",
        build: procede_croise,
    },
    Look { name: n_("Black and white"), hint: n_("High-contrast black and white."), legacy: "Noir et blanc", build: noir_et_blanc },
    Look { name: n_("Sepia"), hint: n_("Black and white toned warm brown."), legacy: "Sépia", build: sepia },
];

/// The look of a layer (by its name).
pub fn look_of(layer: &Layer) -> Option<&'static Look> {
    if let Some(name) = layer.name.strip_prefix(PREFIX) {
        return LOOKS.iter().find(|l| l.name == name);
    }
    let name = layer.name.strip_prefix(LEGACY_PREFIX)?;
    LOOKS.iter().find(|l| l.legacy == name)
}

/// The layer comes from a look (even modified, or from a look that no longer exists).
pub fn is_look(layer: &Layer) -> bool {
    layer.name.starts_with(PREFIX) || layer.name.starts_with(LEGACY_PREFIX)
}

/// Name to show for a layer of a look: “Look: <name>” in the language of the interface
/// (`None` if the layer is not one of a known look; its own name is then shown).
pub fn display_name(layer: &Layer) -> Option<String> {
    look_of(layer).map(|look| rveg_core::tr!("Look: {name}", name = tr(look.name)))
}

/// The look applied to this grade.
pub fn current(g: &Grade) -> Option<&'static Look> {
    g.layers.iter().find_map(look_of)
}

/// Intensity of the applied look (opacity of its first layer) at local time `t`.
pub fn intensity(g: &Grade, t: Time) -> Option<f32> {
    g.layers.iter().find(|l| is_look(l)).map(|l| l.opacity.value_at(t))
}

/// Applies a look at the bottom of the stack, in place of the one that was there (whose intensity
/// it keeps).
pub fn apply(g: &mut Grade, look: &Look) {
    let opacity = g.layers.iter().find(|l| is_look(l)).map(|l| l.opacity.clone());
    remove(g);
    g.layers.extend(look.layers().into_iter().map(|l| Layer { opacity: opacity.clone().unwrap_or_else(|| l.opacity.clone()), ..l }));
}

/// Removes the look; `false` if there was none.
pub fn remove(g: &mut Grade) -> bool {
    let n = g.layers.len();
    g.layers.retain(|l| !is_look(l));
    g.layers.len() != n
}

// ---------------------------------------------------------------------------------------------
// The looks. Reminders: a wheel (x, y) pushes toward blue (x > 0) or yellow (x < 0), red
// (y > 0) or cyan (y < 0); the log wheels (shadows, highlights) act in ACEScct, before
// saturation; saturation and vibrance come after the wheels and curves.

fn c(v: f32) -> Envelope<f32> {
    Envelope::constant(v)
}

fn w(x: f32, y: f32, master: f32) -> Envelope<Wheel> {
    Envelope::constant(Wheel { x, y, master })
}

fn curve(points: &[[f32; 2]]) -> Vec<[f32; 2]> {
    points.to_vec()
}

/// Soft S-curve (contrast without crushing blacks or burning whites).
const S_SOFT: [[f32; 2]; 4] = [[0.0, 0.0], [0.25, 0.215], [0.75, 0.79], [1.0, 1.0]];
/// Hard S-curve.
const S_FIRM: [[f32; 2]; 4] = [[0.0, 0.0], [0.25, 0.19], [0.75, 0.81], [1.0, 1.0]];

fn blockbuster() -> Vec<Grade> {
    vec![Grade {
        lift: w(0.28, -0.22, 0.0),
        gain: w(-0.22, 0.14, 0.0),
        saturation: c(1.05),
        curves: Curves {
            master: curve(&S_FIRM),
            // The greens fade out: only the teal and the orange remain.
            hue_sat: curve(&[[0.0, 0.5], [0.2, 0.5], [0.33, 0.34], [0.46, 0.5]]),
            ..Curves::default()
        },
        ..Grade::default()
    }]
}

fn cine_doux() -> Vec<Grade> {
    vec![Grade {
        lift: w(0.10, -0.05, 0.0),
        gain: w(-0.06, 0.04, 0.0),
        saturation: c(0.9),
        curves: Curves { master: curve(&[[0.0, 0.025], [0.18, 0.15], [0.5, 0.5], [0.85, 0.875], [1.0, 0.97]]), ..Curves::default() },
        ..Grade::default()
    }]
}

fn pellicule_chaude() -> Vec<Grade> {
    vec![Grade {
        temperature: c(0.3),
        shadows: w(0.04, -0.06, 0.0),
        highlights: w(-0.16, 0.08, 0.0),
        saturation: c(0.92),
        curves: Curves { master: curve(&[[0.0, 0.05], [0.25, 0.235], [0.75, 0.79], [1.0, 0.95]]), ..Curves::default() },
        ..Grade::default()
    }]
}

fn delave() -> Vec<Grade> {
    vec![Grade {
        shadows: w(-0.10, -0.14, 0.0),
        highlights: w(-0.14, 0.06, 0.0),
        contrast: c(0.92),
        saturation: c(0.72),
        curves: Curves { master: curve(&[[0.0, 0.12], [0.5, 0.52], [1.0, 0.9]]), ..Curves::default() },
        ..Grade::default()
    }]
}

fn sans_blanchiment() -> Vec<Grade> {
    vec![Grade {
        gamma: w(0.0, 0.0, -0.1),
        saturation: c(0.4),
        curves: Curves { master: curve(&[[0.0, 0.0], [0.15, 0.08], [0.5, 0.5], [0.85, 0.93], [1.0, 1.0]]), ..Curves::default() },
        ..Grade::default()
    }]
}

fn couleurs_pop() -> Vec<Grade> {
    vec![Grade { vibrance: c(0.55), curves: Curves { master: curve(&S_SOFT), ..Curves::default() }, ..Grade::default() }]
}

fn ete() -> Vec<Grade> {
    vec![Grade { lift: w(-0.05, 0.03, 0.0), gamma: w(-0.25, 0.12, 0.05), vibrance: c(0.3), ..Grade::default() }]
}

fn hiver() -> Vec<Grade> {
    vec![Grade { lift: w(0.12, -0.04, 0.01), gamma: w(0.22, -0.08, 0.04), saturation: c(0.82), ..Grade::default() }]
}

fn nuit_americaine() -> Vec<Grade> {
    vec![Grade { exposure: c(-1.3), temperature: c(-0.8), gamma: w(0.12, -0.04, 0.0), saturation: c(0.55), ..Grade::default() }]
}

fn thriller() -> Vec<Grade> {
    vec![Grade {
        tint: c(-0.25),
        lift: w(0.10, -0.14, 0.0),
        saturation: c(0.7),
        curves: Curves { master: curve(&S_FIRM), ..Curves::default() },
        ..Grade::default()
    }]
}

fn procede_croise() -> Vec<Grade> {
    vec![Grade {
        curves: Curves {
            red: curve(&[[0.0, 0.0], [0.25, 0.2], [0.75, 0.82], [1.0, 1.0]]),
            green: curve(&[[0.0, 0.04], [0.5, 0.56], [1.0, 1.0]]),
            blue: curve(&[[0.0, 0.18], [0.5, 0.48], [1.0, 0.82]]),
            ..Curves::default()
        },
        ..Grade::default()
    }]
}

fn noir_et_blanc() -> Vec<Grade> {
    vec![Grade { saturation: c(0.0), curves: Curves { master: curve(&S_SOFT), ..Curves::default() }, ..Grade::default() }]
}

/// Two layers: saturation comes after the wheels, so the color has to be removed first.
fn sepia() -> Vec<Grade> {
    vec![
        Grade { saturation: c(0.0), curves: Curves { master: curve(&S_SOFT), ..Curves::default() }, ..Grade::default() },
        Grade { lift: w(-0.08, 0.06, 0.0), gamma: w(-0.35, 0.25, 0.0), gain: w(-0.15, 0.08, 0.0), ..Grade::default() },
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::color::{ColorSpace, GradeOp};

    /// Color after the look alone, on a Rec.709 frame.
    fn through(look: &Look, src: [f32; 3]) -> [f32; 3] {
        let g = Grade { layers: look.layers(), ..Grade::default() };
        let op = GradeOp::new(&g, Time::ZERO, ColorSpace::Rec709, None);
        let mut frame = crate::Frame::filled(1, 1, crate::Rgba::rgb(src[0], src[1], src[2]));
        op.apply(&mut frame);
        let p = frame.pixels()[0];
        [p.r, p.g, p.b]
    }

    const SAMPLES: [[f32; 3]; 6] = [[0.18, 0.18, 0.18], [0.75, 0.55, 0.45], [0.2, 0.45, 0.8], [0.1, 0.6, 0.2], [0.95, 0.95, 0.95], [0.03, 0.03, 0.03]];

    #[test]
    #[ignore = "tuning the looks: cargo test -- --ignored --nocapture"]
    fn dump() {
        for look in &LOOKS {
            let out: Vec<String> = SAMPLES.iter().map(|s| through(look, *s)).map(|o| format!("[{:.3} {:.3} {:.3}]", o[0], o[1], o[2])).collect();
            println!("{:18} {}", look.name, out.join(" "));
        }
    }

    #[test]
    fn every_look_changes_the_image_and_stays_in_range() {
        for look in &LOOKS {
            let layers = look.layers();
            assert!(!layers.is_empty() && layers.iter().all(|l| !l.is_neutral() && look_of(l) == Some(look)), "{}", look.name);
            let mut moved = 0.0f32;
            for s in SAMPLES {
                let out = through(look, s);
                assert!(out.iter().all(|v| v.is_finite() && (-0.02..=1.05).contains(v)), "{}: {s:?} → {out:?}", look.name);
                moved = moved.max((0..3).map(|i| (out[i] - s[i]).abs()).fold(0.0, f32::max));
            }
            assert!(moved > 0.03, "{} changes almost nothing ({moved})", look.name);
        }
    }

    #[test]
    fn looks_do_what_their_name_says() {
        let get = |name: &str| LOOKS.iter().find(|l| l.name == name).unwrap();
        // Black and white: no more color. Sepia: warm brown (red > green > blue) everywhere.
        for s in SAMPLES {
            let [r, g, b] = through(get("Black and white"), s);
            assert!((r - g).abs() < 1e-4 && (g - b).abs() < 1e-4, "{s:?}");
            let [r, g, b] = through(get("Sepia"), s);
            assert!(r >= g && g >= b && r - b > 0.005, "sepia {s:?} → {:?}", [r, g, b]);
        }
        // Blockbuster: shadows toward teal, skin toward orange.
        let [r, _, b] = through(get("Blockbuster"), [0.08, 0.08, 0.08]);
        assert!(b > r);
        let skin = [0.75, 0.55, 0.45];
        let out = through(get("Blockbuster"), skin);
        assert!(out[0] - out[2] > skin[0] - skin[2]);
        // American night: darker and bluer.
        let [r, g, b] = through(get("Day for night"), [0.6, 0.6, 0.6]);
        assert!(g < 0.45 && b > r);
        // Summer warmer, Winter cooler.
        let warm = through(get("Summer"), [0.5, 0.5, 0.5]);
        let cold = through(get("Winter"), [0.5, 0.5, 0.5]);
        assert!(warm[0] > warm[2] && cold[2] > cold[0]);
    }

    #[test]
    fn a_new_look_replaces_the_old_one_and_keeps_other_layers() {
        let mut g = Grade { layers: vec![Layer { name: "Skin".into(), ..Layer::default() }], ..Grade::default() };
        apply(&mut g, &LOOKS[0]);
        assert_eq!(current(&g), Some(&LOOKS[0]));
        // Intensity set, then another look: it keeps the intensity.
        for l in g.layers.iter_mut().filter(|l| is_look(l)) {
            l.opacity = Envelope::constant(0.4);
        }
        let sepia = LOOKS.iter().find(|l| l.name == "Sepia").unwrap();
        apply(&mut g, sepia);
        assert_eq!(current(&g), Some(sepia));
        assert_eq!(g.layers.len(), 3, "the “Skin” layer and the two sepia layers");
        assert_eq!(g.layers[0].name, "Skin");
        assert_eq!(intensity(&g, Time::ZERO), Some(0.4));
        assert!(g.layers[1..].iter().all(|l| l.opacity.value_at(Time::ZERO) == 0.4));
        // Read back from the project: the same look.
        let back: Grade = serde_json::from_str(&serde_json::to_string(&g).unwrap()).unwrap();
        assert_eq!(current(&back), Some(sepia));
        assert!(remove(&mut g));
        assert_eq!(g.layers.len(), 1);
        assert!(current(&g).is_none() && !remove(&mut g));
    }

    #[test]
    fn layers_saved_with_french_look_names_are_still_looks() {
        let mut g = Grade { layers: vec![Layer { name: "Look : Ciné doux".into(), ..Layer::default() }], ..Grade::default() };
        assert_eq!(current(&g).map(|l| l.name), Some("Soft cinema"));
        assert_eq!(display_name(&g.layers[0]).as_deref(), Some("Look: Soft cinema"));
        apply(&mut g, &LOOKS[0]);
        assert!(g.layers.iter().all(|l| l.name == "Look: Blockbuster"));
    }
}
