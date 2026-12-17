//! Looks prêts à l'emploi (étape 5, § 4.6 point 7).
//!
//! Un look est une ou deux couches de correction faites avec les outils de Rustyveg (roues,
//! réglages, courbes) et posées au bas de la pile : il s'applique à l'image déjà étalonnée.
//! Rien n'est figé dans une LUT : un look reste exact sur toutes les sources, se règle comme
//! n'importe quelle couche et s'anime ; son intensité est l'opacité de ses couches. Les couches
//! d'un look portent son nom (« Look : … ») : en choisir un autre les remplace, les autres
//! couches restent.

use rveg_core::{Envelope, Time};

use crate::color::{Curves, Grade, Wheel};
use crate::secondary::Layer;

/// Début du nom des couches d'un look.
pub const PREFIX: &str = "Look : ";

/// Un look de la bibliothèque.
#[derive(Clone, Copy, Debug)]
pub struct Look {
    /// Nom affiché, et nom de ses couches après [`PREFIX`].
    pub name: &'static str,
    /// Ce qu'il fait, en une phrase.
    pub hint: &'static str,
    build: fn() -> Vec<Grade>,
}

impl PartialEq for Look {
    fn eq(&self, other: &Look) -> bool {
        self.name == other.name
    }
}

impl Eq for Look {}

impl Look {
    /// Ses couches, à pleine intensité.
    pub fn layers(&self) -> Vec<Layer> {
        (self.build)().into_iter().map(|correction| Layer { name: format!("{PREFIX}{}", self.name), correction, ..Layer::default() }).collect()
    }
}

/// La bibliothèque, dans l'ordre d'affichage.
pub const LOOKS: [Look; 13] = [
    Look { name: "Blockbuster", hint: "Ombres bleu-vert, peaux et lumières orangées, contraste appuyé : le look des grands films d'action.", build: blockbuster },
    Look { name: "Ciné doux", hint: "Courbe en S douce, noirs à peine relevés, hautes lumières arrondies, couleurs un peu retenues.", build: cine_doux },
    Look { name: "Pellicule chaude", hint: "Une pellicule ancienne : lumière chaude, noirs laiteux, blancs adoucis.", build: pellicule_chaude },
    Look { name: "Délavé", hint: "Photo vintage : noirs gris, couleurs passées, ombres verdâtres, lumières chaudes.", build: delave },
    Look { name: "Sans blanchiment", hint: "Comme un tirage sans blanchiment : couleurs éteintes, contraste dur, aspect métallique.", build: sans_blanchiment },
    Look { name: "Couleurs pop", hint: "Couleurs vives sans brûler les peaux (vibrance), contraste franc.", build: couleurs_pop },
    Look { name: "Été", hint: "Lumière chaude et dorée, couleurs vives.", build: ete },
    Look { name: "Hiver", hint: "Lumière froide et claire, couleurs retenues.", build: hiver },
    Look { name: "Nuit américaine", hint: "Une nuit tournée en plein jour : sombre, bleutée, peu saturée.", build: nuit_americaine },
    Look { name: "Thriller", hint: "Teinte verte et froide, couleurs éteintes, contraste dur.", build: thriller },
    Look { name: "Procédé croisé", hint: "Couleurs décalées d'une diapositive développée comme un négatif : ombres bleues, lumières jaune-vert.", build: procede_croise },
    Look { name: "Noir et blanc", hint: "Noir et blanc contrasté.", build: noir_et_blanc },
    Look { name: "Sépia", hint: "Noir et blanc viré au brun chaud.", build: sepia },
];

/// Le look d'une couche (par son nom).
pub fn look_of(layer: &Layer) -> Option<&'static Look> {
    let name = layer.name.strip_prefix(PREFIX)?;
    LOOKS.iter().find(|l| l.name == name)
}

/// La couche vient d'un look (même modifiée ou d'un look disparu).
pub fn is_look(layer: &Layer) -> bool {
    layer.name.starts_with(PREFIX)
}

/// Le look posé sur cet étalonnage.
pub fn current(g: &Grade) -> Option<&'static Look> {
    g.layers.iter().find_map(look_of)
}

/// Intensité du look posé (opacité de sa première couche) à l'instant local `t`.
pub fn intensity(g: &Grade, t: Time) -> Option<f32> {
    g.layers.iter().find(|l| is_look(l)).map(|l| l.opacity.value_at(t))
}

/// Pose un look au bas de la pile, à la place de celui qui y était (dont il garde l'intensité).
pub fn apply(g: &mut Grade, look: &Look) {
    let opacity = g.layers.iter().find(|l| is_look(l)).map(|l| l.opacity.clone());
    remove(g);
    g.layers.extend(look.layers().into_iter().map(|l| Layer { opacity: opacity.clone().unwrap_or_else(|| l.opacity.clone()), ..l }));
}

/// Retire le look ; `false` s'il n'y en avait pas.
pub fn remove(g: &mut Grade) -> bool {
    let n = g.layers.len();
    g.layers.retain(|l| !is_look(l));
    g.layers.len() != n
}

// ---------------------------------------------------------------------------------------------
// Les looks. Rappels : une roue (x, y) pousse vers le bleu (x > 0) ou le jaune (x < 0), le rouge
// (y > 0) ou le cyan (y < 0) ; les roues log (ombres, hautes lumières) agissent en ACEScct, avant
// la saturation ; la saturation et la vibrance passent après les roues et les courbes.

fn c(v: f32) -> Envelope<f32> {
    Envelope::constant(v)
}

fn w(x: f32, y: f32, master: f32) -> Envelope<Wheel> {
    Envelope::constant(Wheel { x, y, master })
}

fn curve(points: &[[f32; 2]]) -> Vec<[f32; 2]> {
    points.to_vec()
}

/// Courbe en S douce (contraste sans écraser les noirs ni brûler les blancs).
const S_SOFT: [[f32; 2]; 4] = [[0.0, 0.0], [0.25, 0.215], [0.75, 0.79], [1.0, 1.0]];
/// Courbe en S franche.
const S_FIRM: [[f32; 2]; 4] = [[0.0, 0.0], [0.25, 0.19], [0.75, 0.81], [1.0, 1.0]];

fn blockbuster() -> Vec<Grade> {
    vec![Grade {
        lift: w(0.28, -0.22, 0.0),
        gain: w(-0.22, 0.14, 0.0),
        saturation: c(1.05),
        curves: Curves {
            master: curve(&S_FIRM),
            // Les verts s'éteignent : il ne reste que le bleu-vert et l'orangé.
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

/// Deux couches : la saturation passe après les roues, il faut d'abord ôter la couleur.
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

    /// Couleur après le look seul, sur une image Rec.709.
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
    #[ignore = "réglage des looks : cargo test -- --ignored --nocapture"]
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
                assert!(out.iter().all(|v| v.is_finite() && (-0.02..=1.05).contains(v)), "{} : {s:?} → {out:?}", look.name);
                moved = moved.max((0..3).map(|i| (out[i] - s[i]).abs()).fold(0.0, f32::max));
            }
            assert!(moved > 0.03, "{} ne change presque rien ({moved})", look.name);
        }
    }

    #[test]
    fn looks_do_what_their_name_says() {
        let get = |name: &str| LOOKS.iter().find(|l| l.name == name).unwrap();
        // Noir et blanc : plus de couleur. Sépia : brun chaud (rouge > vert > bleu) partout.
        for s in SAMPLES {
            let [r, g, b] = through(get("Noir et blanc"), s);
            assert!((r - g).abs() < 1e-4 && (g - b).abs() < 1e-4, "{s:?}");
            let [r, g, b] = through(get("Sépia"), s);
            assert!(r >= g && g >= b && r - b > 0.005, "sépia {s:?} → {:?}", [r, g, b]);
        }
        // Blockbuster : ombres vers le bleu-vert, peaux vers l'orange.
        let [r, _, b] = through(get("Blockbuster"), [0.08, 0.08, 0.08]);
        assert!(b > r);
        let skin = [0.75, 0.55, 0.45];
        let out = through(get("Blockbuster"), skin);
        assert!(out[0] - out[2] > skin[0] - skin[2]);
        // Nuit américaine : plus sombre et plus bleue.
        let [r, g, b] = through(get("Nuit américaine"), [0.6, 0.6, 0.6]);
        assert!(g < 0.45 && b > r);
        // Été plus chaud, Hiver plus froid.
        let warm = through(get("Été"), [0.5, 0.5, 0.5]);
        let cold = through(get("Hiver"), [0.5, 0.5, 0.5]);
        assert!(warm[0] > warm[2] && cold[2] > cold[0]);
    }

    #[test]
    fn a_new_look_replaces_the_old_one_and_keeps_other_layers() {
        let mut g = Grade { layers: vec![Layer { name: "Peau".into(), ..Layer::default() }], ..Grade::default() };
        apply(&mut g, &LOOKS[0]);
        assert_eq!(current(&g), Some(&LOOKS[0]));
        // Intensité réglée, puis autre look : il garde l'intensité.
        for l in g.layers.iter_mut().filter(|l| is_look(l)) {
            l.opacity = Envelope::constant(0.4);
        }
        let sepia = LOOKS.iter().find(|l| l.name == "Sépia").unwrap();
        apply(&mut g, sepia);
        assert_eq!(current(&g), Some(sepia));
        assert_eq!(g.layers.len(), 3, "la couche « Peau » et les deux couches du sépia");
        assert_eq!(g.layers[0].name, "Peau");
        assert_eq!(intensity(&g, Time::ZERO), Some(0.4));
        assert!(g.layers[1..].iter().all(|l| l.opacity.value_at(Time::ZERO) == 0.4));
        // Relu depuis le projet : le même look.
        let back: Grade = serde_json::from_str(&serde_json::to_string(&g).unwrap()).unwrap();
        assert_eq!(current(&back), Some(sepia));
        assert!(remove(&mut g));
        assert_eq!(g.layers.len(), 1);
        assert!(current(&g).is_none() && !remove(&mut g));
    }
}
