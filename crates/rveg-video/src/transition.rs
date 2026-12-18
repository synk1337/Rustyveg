//! Transitions vidéo (priorité n°4).
//!
//! Comme dans Vegas, une transition vit dans le **chevauchement** de deux événements d'une même
//! piste : `a` est l'événement sortant, `b` l'entrant, `progress` va de 0 (tout `a`) à 1 (tout `b`).
//! Sans transition choisie, le chevauchement est un fondu enchaîné.

use std::f32::consts::{PI, TAU};
use std::fmt::Debug;
use std::sync::Arc;

use rveg_core::{ParamSpec, Params, PluginInfo};

use crate::fx::FxContext;
use crate::{Frame, Rgba};

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum Direction {
    Left,
    Right,
    Up,
    Down,
}

#[derive(Copy, Clone, Debug, PartialEq)]
pub enum Transition {
    /// Fondu enchaîné (« Cross Fade », défaut des chevauchements).
    CrossFade,
    /// Fondu par une couleur (fondu au noir, flash blanc…).
    DipToColor { color: Rgba },
    /// Volet linéaire ; `angle` en degrés (0 = de gauche à droite), `feather` en fraction d'écran.
    LinearWipe { angle: f32, feather: f32 },
    /// Iris circulaire qui s'ouvre depuis le centre.
    Iris { feather: f32 },
    /// Volet d'horloge, dans le sens horaire depuis midi ; `feather` en fraction de tour.
    ClockWipe { feather: f32 },
    /// `b` pousse `a` hors de l'écran dans la direction donnée.
    Push { direction: Direction },
    /// Zoom avant dans `a`, puis `b` arrive en dézoomant, avec flou radial (très utilisé en edit).
    Zoom { amount: f32, blur_samples: u32 },
}

impl Transition {
    /// Mélange `a` et `b` (même taille) à l'avancement `progress ∈ [0, 1]`.
    pub fn apply(&self, a: &Frame, b: &Frame, progress: f32) -> Frame {
        assert_eq!(a.size(), b.size(), "les deux images d'une transition ont la taille du projet");
        let p = progress.clamp(0.0, 1.0);
        let (w, h) = a.size();
        let (wf, hf) = (w as f32, h as f32);
        match *self {
            Transition::CrossFade => a.lerp(b, p),
            Transition::DipToColor { color } => {
                if p < 0.5 {
                    a.lerp(&Frame::filled(w, h, color), p * 2.0)
                } else {
                    Frame::filled(w, h, color).lerp(b, p * 2.0 - 1.0)
                }
            }
            Transition::LinearWipe { angle, feather } => {
                let (sin, cos) = angle.to_radians().sin_cos();
                // Coordonnées normalisées par la hauteur pour un angle visuellement juste.
                let aspect = wf / hf;
                let reach = 0.5 * (cos.abs() * aspect + sin.abs());
                let f = feather.max(1e-4);
                let edge = -reach - f / 2.0 + p * (2.0 * reach + f);
                mask_mix(a, b, |x, y| {
                    let (u, v) = ((x / wf - 0.5) * aspect, y / hf - 0.5);
                    (edge - (u * cos + v * sin)) / f + 0.5
                })
            }
            Transition::Iris { feather } => {
                let f = feather.max(1e-4);
                let radius = -f / 2.0 + p * (1.0 + f);
                let half_diag = (wf * wf + hf * hf).sqrt() / 2.0;
                mask_mix(a, b, |x, y| {
                    let r = ((x - wf / 2.0).powi(2) + (y - hf / 2.0).powi(2)).sqrt() / half_diag;
                    (radius - r) / f + 0.5
                })
            }
            Transition::ClockWipe { feather } => {
                let f = feather.max(1e-4);
                let sweep = -f / 2.0 + p * (1.0 + f);
                mask_mix(a, b, |x, y| {
                    let turn = ((x - wf / 2.0).atan2(hf / 2.0 - y) / TAU).rem_euclid(1.0);
                    (sweep - turn) / f + 0.5
                })
            }
            Transition::Push { direction } => {
                let (dx, dy) = match direction {
                    Direction::Left => (-wf, 0.0),
                    Direction::Right => (wf, 0.0),
                    Direction::Up => (0.0, -hf),
                    Direction::Down => (0.0, hf),
                };
                let e = smooth(p);
                Frame::from_fn(w, h, |x, y| {
                    let (px, py) = (x as f32 + 0.5, y as f32 + 0.5);
                    let ca = a.sample(px - dx * e, py - dy * e);
                    let cb = b.sample(px - dx * (e - 1.0), py - dy * (e - 1.0));
                    cb.over(ca)
                })
            }
            Transition::Zoom { amount, blur_samples } => {
                let za = 1.0 + amount * smooth(p);
                let zb = 1.0 + amount * (1.0 - smooth(p));
                let mix = ((p - 0.5) * 4.0 + 0.5).clamp(0.0, 1.0);
                let blur = 0.25 * amount * (p * PI).sin();
                let n = blur_samples.max(1);
                let (cx, cy) = (wf / 2.0, hf / 2.0);
                let radial = |src: &Frame, zoom: f32, x: f32, y: f32| {
                    let mut acc = Rgba::TRANSPARENT;
                    for k in 0..n {
                        let z = zoom * (1.0 + blur * k as f32 / n as f32);
                        acc = acc + src.sample(cx + (x - cx) / z, cy + (y - cy) / z);
                    }
                    acc.scale(1.0 / n as f32)
                };
                Frame::from_fn(w, h, |x, y| {
                    let (px, py) = (x as f32 + 0.5, y as f32 + 0.5);
                    match mix {
                        m if m <= 0.0 => radial(a, za, px, py),
                        m if m >= 1.0 => radial(b, zb, px, py),
                        m => radial(a, za, px, py).lerp(radial(b, zb, px, py), m),
                    }
                })
            }
        }
    }
}

fn smooth(x: f32) -> f32 {
    x * x * (3.0 - 2.0 * x)
}

/// Transition sous forme de plug-in (identifiant + paramètres déclarés).
pub trait TransitionFx: Debug + Send + Sync {
    fn info(&self) -> &'static PluginInfo;
    fn apply(&self, a: &Frame, b: &Frame, progress: f32, p: &Params, ctx: &FxContext) -> Frame;
    /// La transition intégrée équivalente, que le moteur GPU sait rendre (None : processeur).
    fn builtin(&self, _p: &Params, _ctx: &FxContext) -> Option<Transition> {
        None
    }
}

/// Plug-in intégré : construit la [`Transition`] à partir des paramètres.
#[derive(Debug)]
pub struct BuiltinTransition {
    info: &'static PluginInfo,
    build: fn(&Params, &FxContext) -> Transition,
}

impl TransitionFx for BuiltinTransition {
    fn info(&self) -> &'static PluginInfo {
        self.info
    }
    fn apply(&self, a: &Frame, b: &Frame, progress: f32, p: &Params, ctx: &FxContext) -> Frame {
        (self.build)(p, ctx).apply(a, b, progress)
    }
    fn builtin(&self, p: &Params, ctx: &FxContext) -> Option<Transition> {
        Some((self.build)(p, ctx))
    }
}

/// Identifiant de la transition par défaut d'un chevauchement.
pub const CROSSFADE_ID: &str = "rveg.crossfade";

static CROSSFADE: PluginInfo = PluginInfo { id: CROSSFADE_ID, name: "Fondu enchaîné", category: "Fondu", params: &[] };
static DIP: PluginInfo = PluginInfo {
    id: "rveg.dip_to_color",
    name: "Fondu par une couleur",
    category: "Fondu",
    params: &[ParamSpec::color("color", "Couleur", [0.0, 0.0, 0.0, 1.0])],
};
static WIPE: PluginInfo = PluginInfo {
    id: "rveg.linear_wipe",
    name: "Volet linéaire",
    category: "Volet",
    params: &[
        ParamSpec::float("angle", "Angle", "°", -180.0, 180.0, 0.0),
        ParamSpec::float("feather", "Adoucissement", "", 0.0, 1.0, 0.1),
    ],
};
static IRIS: PluginInfo = PluginInfo {
    id: "rveg.iris",
    name: "Iris",
    category: "Volet",
    params: &[ParamSpec::float("feather", "Adoucissement", "", 0.0, 1.0, 0.05)],
};
static CLOCK: PluginInfo = PluginInfo {
    id: "rveg.clock_wipe",
    name: "Volet horloge",
    category: "Volet",
    params: &[ParamSpec::float("feather", "Adoucissement", "", 0.0, 0.5, 0.02)],
};
const DIRECTIONS: &[&str] = &["Vers la gauche", "Vers la droite", "Vers le haut", "Vers le bas"];
static PUSH: PluginInfo = PluginInfo {
    id: "rveg.push",
    name: "Poussée",
    category: "Mouvement",
    params: &[ParamSpec::choice("direction", "Direction", DIRECTIONS, 0)],
};
static ZOOM: PluginInfo = PluginInfo {
    id: "rveg.zoom",
    name: "Zoom",
    category: "Mouvement",
    params: &[
        ParamSpec::float("amount", "Intensité", "", 0.0, 4.0, 1.4),
        ParamSpec::float("blur_samples", "Qualité du flou", "", 1.0, 32.0, 10.0),
    ],
};

/// Toutes les transitions intégrées.
pub fn builtin() -> Vec<Arc<dyn TransitionFx>> {
    let t = |info: &'static PluginInfo, build: fn(&Params, &FxContext) -> Transition| -> Arc<dyn TransitionFx> {
        Arc::new(BuiltinTransition { info, build })
    };
    vec![
        t(&CROSSFADE, |_, _| Transition::CrossFade),
        t(&DIP, |p, _| {
            let c = p.color("color");
            Transition::DipToColor { color: Rgba::with_alpha(c[0], c[1], c[2], c[3]) }
        }),
        t(&WIPE, |p, ctx| Transition::LinearWipe { angle: p.float("angle", ctx.time), feather: p.float("feather", ctx.time) }),
        t(&IRIS, |p, ctx| Transition::Iris { feather: p.float("feather", ctx.time) }),
        t(&CLOCK, |p, ctx| Transition::ClockWipe { feather: p.float("feather", ctx.time) }),
        t(&PUSH, |p, _| Transition::Push {
            direction: [Direction::Left, Direction::Right, Direction::Up, Direction::Down][p.choice("direction") as usize],
        }),
        t(&ZOOM, |p, ctx| Transition::Zoom {
            amount: p.float("amount", ctx.time),
            blur_samples: p.float("blur_samples", ctx.time).round() as u32,
        }),
    ]
}

/// Mélange par masque : `mask(x, y)` (centre de pixel) vaut ≤ 0 pour `a`, ≥ 1 pour `b`.
fn mask_mix(a: &Frame, b: &Frame, mask: impl Fn(f32, f32) -> f32) -> Frame {
    let (w, _) = a.size();
    let mut out = a.clone();
    for (i, px) in out.pixels_mut().iter_mut().enumerate() {
        let (x, y) = ((i as u32 % w) as f32 + 0.5, (i as u32 / w) as f32 + 0.5);
        let m = smooth(mask(x, y).clamp(0.0, 1.0));
        if m > 0.0 {
            *px = px.lerp(b.pixels()[i], m);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const ALL: [Transition; 8] = [
        Transition::CrossFade,
        Transition::DipToColor { color: Rgba::BLACK },
        Transition::LinearWipe { angle: 30.0, feather: 0.1 },
        Transition::Iris { feather: 0.05 },
        Transition::ClockWipe { feather: 0.02 },
        Transition::Push { direction: Direction::Left },
        Transition::Push { direction: Direction::Down },
        Transition::Zoom { amount: 1.0, blur_samples: 6 },
    ];

    #[test]
    fn every_transition_starts_on_a_and_ends_on_b() {
        let a = Frame::filled(32, 18, Rgba::rgb(1.0, 0.0, 0.0));
        let b = Frame::filled(32, 18, Rgba::rgb(0.0, 0.0, 1.0));
        for t in ALL {
            let start = t.apply(&a, &b, 0.0);
            let end = t.apply(&a, &b, 1.0);
            // On ignore la bordure : le zoom et la poussée rééchantillonnent les bords.
            for y in 2..16 {
                for x in 2..30 {
                    assert!((start.get(x, y).r - 1.0).abs() < 1e-4, "{t:?} au début");
                    assert!((end.get(x, y).b - 1.0).abs() < 1e-4, "{t:?} à la fin");
                }
            }
        }
    }

    #[test]
    fn plugins_have_unique_ids_and_run_with_defaults() {
        let a = Frame::filled(16, 9, Rgba::rgb(1.0, 0.0, 0.0));
        let b = Frame::filled(16, 9, Rgba::rgb(0.0, 0.0, 1.0));
        let all = builtin();
        let mut ids: Vec<_> = all.iter().map(|t| t.info().id).collect();
        ids.sort();
        ids.dedup();
        assert_eq!(ids.len(), all.len());
        assert!(ids.contains(&CROSSFADE_ID));
        for t in all {
            let v = rveg_core::params::defaults(t.info().params);
            let ctx = FxContext::at(rveg_core::Time::ZERO);
            let end = t.apply(&a, &b, 1.0, &Params::new(t.info().params, &v), &ctx);
            assert!(end.get(8, 4).b > 0.99, "{}", t.info().name);
        }
    }

    #[test]
    fn wipe_halfway_shows_both_sides() {
        let a = Frame::filled(40, 20, Rgba::rgb(1.0, 0.0, 0.0));
        let b = Frame::filled(40, 20, Rgba::rgb(0.0, 0.0, 1.0));
        let mid = Transition::LinearWipe { angle: 0.0, feather: 0.01 }.apply(&a, &b, 0.5);
        assert!(mid.get(2, 10).b > 0.99, "b entre par la gauche");
        assert!(mid.get(37, 10).r > 0.99, "a reste à droite");
    }
}
