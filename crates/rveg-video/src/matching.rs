//! Égalisation de plans (« Égaliser sur ce plan ») : statistiques de couleur d'une image, et
//! réglages de la correction primaire qui rapprochent un plan d'une référence.
//!
//! Une image est résumée par des quantiles par canal (des ombres aux hautes lumières) et par sa
//! chrominance (médiane et 90ᵉ centile de la distance au gris). L'égalisation cherche, par moindres
//! carrés (Levenberg-Marquardt, dérivées numériques), les roues lift, gamma et gain et la saturation
//! qui donnent au plan les statistiques de la référence. Le reste de l'étalonnage (entrée,
//! exposition, courbes, LUT, couches) est gardé et compté dans le calcul. Le résultat est un réglage
//! ordinaire du panneau Couleur, qu'on peut retoucher.
//!
//! Les mesures se font sur l'image réduite à [`SAMPLE`] pixels de côté : quelques milliers de
//! pixels suffisent, et l'égalisation prend une fraction de seconde.

use std::sync::Arc;

use rveg_core::{Envelope, Time};

use crate::color::{ColorSpace, Grade, GradeOp, Lut, Wheel};
use crate::frame::Frame;

/// Quantiles mesurés sur chaque canal.
pub const QUANTILES: [f32; 7] = [0.02, 0.1, 0.25, 0.5, 0.75, 0.9, 0.98];

/// Plus grand côté de l'image sur laquelle on mesure.
pub const SAMPLE: u32 = 72;

/// Poids de la chrominance face aux quantiles des canaux.
const CHROMA_WEIGHT: f64 = 2.0;
/// Rappel vers les réglages de départ (évite de dériver là où les mesures ne disent rien).
const PULL: f64 = 0.02;
/// Lift, gamma, gain (trois valeurs chacune) et saturation.
const N: usize = 10;

/// Statistiques de couleur d'une image (valeurs d'écran, pixels opaques seulement).
#[derive(Clone, Debug, PartialEq)]
pub struct ColorStats {
    /// Quantiles [`QUANTILES`] de chaque canal (R, V, B).
    pub channels: [[f32; 7]; 3],
    /// Médiane et 90ᵉ centile de la chrominance.
    pub chroma: [f32; 2],
}

impl ColorStats {
    /// Mesure une image (réduite d'abord à [`SAMPLE`] pixels de côté). `None` si elle est presque
    /// entièrement transparente.
    pub fn of(frame: &Frame) -> Option<ColorStats> {
        let small = reduce(frame, SAMPLE);
        let px: Vec<[f32; 3]> = small.pixels().iter().filter(|p| p.a > 0.5).map(|p| p.straight()).collect();
        ColorStats::of_pixels(&px)
    }

    fn of_pixels(px: &[[f32; 3]]) -> Option<ColorStats> {
        if px.len() < 16 {
            return None;
        }
        let mut v = vec![0.0f32; px.len()];
        let mut channels = [[0.0; 7]; 3];
        for (c, out) in channels.iter_mut().enumerate() {
            for (o, p) in v.iter_mut().zip(px) {
                *o = p[c];
            }
            v.sort_unstable_by(f32::total_cmp);
            *out = QUANTILES.map(|q| quantile(&v, q));
        }
        for (o, p) in v.iter_mut().zip(px) {
            *o = chroma(*p);
        }
        v.sort_unstable_by(f32::total_cmp);
        Some(ColorStats { channels, chroma: [quantile(&v, 0.5), quantile(&v, 0.9)] })
    }

    /// Écart avec une autre mesure : moyenne quadratique des écarts (0 = mêmes statistiques).
    pub fn distance(&self, other: &ColorStats) -> f32 {
        let r = self.residuals(other);
        (r.iter().map(|x| x * x).sum::<f64>() / r.len() as f64).sqrt() as f32
    }

    fn residuals(&self, target: &ColorStats) -> Vec<f64> {
        let mut r = Vec::with_capacity(23);
        for (a, b) in self.channels.iter().zip(&target.channels) {
            r.extend(a.iter().zip(b).map(|(x, y)| (x - y) as f64));
        }
        r.extend(self.chroma.iter().zip(&target.chroma).map(|(x, y)| CHROMA_WEIGHT * (x - y) as f64));
        r
    }
}

/// Image réduite pour que son plus grand côté ne dépasse pas `side` (proportions gardées).
pub fn reduce(frame: &Frame, side: u32) -> Frame {
    let (w, h) = frame.size();
    if w.max(h) <= side || w == 0 || h == 0 {
        return frame.clone();
    }
    let k = side as f32 / w.max(h) as f32;
    frame.downscale(((w as f32 * k).round() as u32).max(1), ((h as f32 * k).round() as u32).max(1))
}

fn quantile(sorted: &[f32], q: f32) -> f32 {
    let x = q * (sorted.len() - 1) as f32;
    let i = x.floor() as usize;
    let j = (i + 1).min(sorted.len() - 1);
    sorted[i] + (sorted[j] - sorted[i]) * (x - i as f32)
}

/// Distance au gris (Cb, Cr de Rec.709).
fn chroma(c: [f32; 3]) -> f32 {
    let y = 0.2126 * c[0] + 0.7152 * c[1] + 0.0722 * c[2];
    let (cb, cr) = ((c[2] - y) / 1.8556, (c[0] - y) / 1.5748);
    (cb * cb + cr * cr).sqrt()
}

/// Réglages trouvés par l'égalisation, à poser au même instant que la mesure.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Matched {
    pub lift: Wheel,
    pub gamma: Wheel,
    pub gain: Wheel,
    pub saturation: f32,
    /// Écart aux statistiques de la référence avant l'égalisation (voir [`ColorStats::distance`]).
    pub before: f32,
    /// Écart restant après.
    pub after: f32,
}

type Params = [f64; N];

fn to_params(g: &Grade, t: Time) -> Params {
    let (l, m, h) = (g.lift.value_at(t), g.gamma.value_at(t), g.gain.value_at(t));
    let s = g.saturation.value_at(t);
    [l.x, l.y, l.master, m.x, m.y, m.master, h.x, h.y, h.master, s].map(|v| v as f64)
}

fn wheel(p: &Params, i: usize) -> Wheel {
    Wheel { x: p[i] as f32, y: p[i + 1] as f32, master: p[i + 2] as f32 }
}

/// Garde les réglages dans les plages du panneau Couleur (disque des roues, saturation 0..2).
fn clamp(mut p: Params) -> Params {
    for i in [0, 3, 6] {
        let r = (p[i] * p[i] + p[i + 1] * p[i + 1]).sqrt();
        if r > 1.0 {
            p[i] /= r;
            p[i + 1] /= r;
        }
        p[i + 2] = p[i + 2].clamp(-1.0, 1.0);
    }
    p[9] = p[9].clamp(0.0, 2.0);
    p
}

/// Égalise un plan sur des statistiques de référence.
///
/// `grade` : l'étalonnage actuel du plan (évalué à l'instant local `t`) ; `detected` et `lut` comme
/// pour [`GradeOp::new`] ; `source` : l'image du plan avant étalonnage. Seuls lift, gamma, gain et
/// saturation changent. `None` si l'image du plan est presque entièrement transparente.
pub fn match_shot(grade: &Grade, t: Time, detected: ColorSpace, lut: Option<Arc<Lut>>, source: &Frame, target: &ColorStats) -> Option<Matched> {
    let source = reduce(source, SAMPLE);
    let start = to_params(grade, t);
    let stats = |p: &Params| -> Option<ColorStats> {
        let g = Grade {
            lift: Envelope::constant(wheel(p, 0)),
            gamma: Envelope::constant(wheel(p, 3)),
            gain: Envelope::constant(wheel(p, 6)),
            saturation: Envelope::constant(p[9] as f32),
            ..grade.clone()
        };
        let mut f = source.clone();
        GradeOp::new(&g, t, detected, lut.clone()).apply(&mut f);
        ColorStats::of(&f)
    };
    let residuals = |p: &Params| -> Option<Vec<f64>> {
        let mut r = stats(p)?.residuals(target);
        r.extend(p.iter().zip(&start).map(|(a, b)| PULL * (a - b)));
        Some(r)
    };
    let before = stats(&start)?.distance(target);
    let mut p = start;
    let mut r = residuals(&p)?;
    let mut cost: f64 = r.iter().map(|x| x * x).sum();
    let mut lambda = 1e-2;
    const H: f64 = 1e-3;
    for _ in 0..40 {
        // Jacobien par différences finies.
        let mut jac = vec![[0.0f64; N]; r.len()];
        for k in 0..N {
            let mut q = p;
            q[k] += H;
            let rk = residuals(&q)?;
            for (row, (a, b)) in jac.iter_mut().zip(rk.iter().zip(&r)) {
                row[k] = (a - b) / H;
            }
        }
        let mut a = [[0.0f64; N]; N];
        let mut g = [0.0f64; N];
        for (row, ri) in jac.iter().zip(&r) {
            for k in 0..N {
                g[k] -= row[k] * ri;
                for l in 0..N {
                    a[k][l] += row[k] * row[l];
                }
            }
        }
        let mut improved = false;
        for _ in 0..10 {
            let mut damped = a;
            for (k, row) in damped.iter_mut().enumerate() {
                row[k] += lambda * (a[k][k] + 1e-9);
            }
            let Some(step) = solve(damped, g) else {
                lambda *= 10.0;
                continue;
            };
            let mut q = p;
            for (v, d) in q.iter_mut().zip(step) {
                *v += d;
            }
            let q = clamp(q);
            let rq = residuals(&q)?;
            let cq: f64 = rq.iter().map(|x| x * x).sum();
            if cq < cost {
                let gained = cost - cq;
                (p, r, cost) = (q, rq, cq);
                lambda = (lambda / 3.0).max(1e-9);
                improved = gained > 1e-9 * cost.max(1e-12);
                break;
            }
            lambda *= 4.0;
        }
        if !improved {
            break;
        }
    }
    let after = stats(&p)?.distance(target);
    Some(Matched { lift: wheel(&p, 0), gamma: wheel(&p, 3), gain: wheel(&p, 6), saturation: p[9] as f32, before, after })
}

/// Résout `a x = b` (pivot de Gauss partiel) ; `None` si la matrice est singulière.
fn solve(mut a: [[f64; N]; N], mut b: [f64; N]) -> Option<[f64; N]> {
    for c in 0..N {
        let pivot = (c..N).max_by(|&i, &j| a[i][c].abs().total_cmp(&a[j][c].abs()))?;
        if a[pivot][c].abs() < 1e-15 {
            return None;
        }
        a.swap(c, pivot);
        b.swap(c, pivot);
        let (top, bottom) = a.split_at_mut(c + 1);
        let row_c = &top[c];
        for (i, row) in bottom.iter_mut().enumerate() {
            let f = row[c] / row_c[c];
            for (x, p) in row[c..].iter_mut().zip(&row_c[c..]) {
                *x -= f * p;
            }
            b[c + 1 + i] -= f * b[c];
        }
    }
    let mut x = [0.0; N];
    for c in (0..N).rev() {
        let s: f64 = (c + 1..N).map(|k| a[c][k] * x[k]).sum();
        x[c] = (b[c] - s) / a[c][c];
    }
    Some(x)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::frame::Rgba;

    /// Une scène variée : rampe de luminance de gauche à droite, teintes de haut en bas.
    fn scene() -> Frame {
        Frame::from_fn(192, 108, |x, y| {
            let l = 0.05 + 0.9 * x as f32 / 191.0;
            let h = y as f32 / 107.0 * std::f32::consts::TAU;
            let c = |k: f32| (l + 0.18 * (h + k).sin()).clamp(0.0, 1.0);
            Rgba::from_straight([c(0.0), c(2.094), c(4.189)], 1.0)
        })
    }

    fn graded(g: &Grade, f: &Frame) -> Frame {
        let mut out = f.clone();
        GradeOp::new(g, Time::ZERO, ColorSpace::Rec709, None).apply(&mut out);
        out
    }

    fn with(m: &Matched, base: &Grade) -> Grade {
        Grade {
            lift: Envelope::constant(m.lift),
            gamma: Envelope::constant(m.gamma),
            gain: Envelope::constant(m.gain),
            saturation: Envelope::constant(m.saturation),
            ..base.clone()
        }
    }

    fn mean_abs_diff(a: &Frame, b: &Frame) -> f32 {
        let n = a.pixels().len() as f32;
        a.pixels().iter().zip(b.pixels()).map(|(p, q)| ((p.r - q.r).abs() + (p.g - q.g).abs() + (p.b - q.b).abs()) / 3.0).sum::<f32>() / n
    }

    #[test]
    fn a_known_grade_is_found_again_from_the_statistics_alone() {
        let c = Envelope::constant;
        let reference = Grade {
            lift: c(Wheel { x: 0.25, y: -0.1, master: 0.06 }),
            gamma: c(Wheel { x: -0.15, y: 0.2, master: 0.12 }),
            gain: c(Wheel { x: 0.1, y: 0.25, master: -0.1 }),
            saturation: Envelope::constant(1.3),
            ..Grade::default()
        };
        let target_image = graded(&reference, &scene());
        let target = ColorStats::of(&target_image).unwrap();
        let start = std::time::Instant::now();
        let m = match_shot(&Grade::default(), Time::ZERO, ColorSpace::Rec709, None, &scene(), &target).unwrap();
        let took = start.elapsed();
        assert!(m.before > 0.03, "le plan de départ est loin de la référence : {}", m.before);
        assert!(m.after < 0.004, "les statistiques sont atteintes : {m:?}");
        // Et l'image elle-même : pixel par pixel, le plan égalisé ressemble à la référence.
        let diff = mean_abs_diff(&graded(&with(&m, &Grade::default()), &scene()), &target_image);
        assert!(diff < 0.015, "écart moyen par pixel {diff} ({m:?})");
        assert!(took.as_secs_f32() < 2.0, "égalisation en {took:?}");
    }

    #[test]
    fn a_shot_matched_to_itself_does_not_move() {
        let target = ColorStats::of(&scene()).unwrap();
        let m = match_shot(&Grade::default(), Time::ZERO, ColorSpace::Rec709, None, &scene(), &target).unwrap();
        assert!(m.before < 1e-6 && m.after < 1e-6);
        for w in [m.lift, m.gamma, m.gain] {
            assert!(w.x.abs() < 1e-3 && w.y.abs() < 1e-3 && w.master.abs() < 1e-3, "{m:?}");
        }
        assert!((m.saturation - 1.0).abs() < 1e-3);
    }

    #[test]
    fn a_warm_dark_shot_is_matched_to_a_neutral_reference() {
        // Même scène, filmée plus chaude et plus sombre.
        let mut warm = scene();
        warm.map_straight(|c| [c[0] * 0.95, c[1] * 0.8, c[2] * 0.6]);
        let target = ColorStats::of(&scene()).unwrap();
        let m = match_shot(&Grade::default(), Time::ZERO, ColorSpace::Rec709, None, &warm, &target).unwrap();
        assert!(m.after < m.before / 5.0, "{m:?}");
        let fixed = ColorStats::of(&graded(&with(&m, &Grade::default()), &warm)).unwrap();
        for c in 0..3 {
            let (got, want) = (fixed.channels[c][3], target.channels[c][3]);
            assert!((got - want).abs() < 0.01, "médiane du canal {c} : {got} au lieu de {want}");
        }
        assert!(m.gain.x > 0.0, "le bleu est relevé (vers la droite du disque) : {m:?}");
    }

    #[test]
    fn the_rest_of_the_grade_is_kept_and_counted() {
        // Un plan déjà poussé (exposition, contraste) : l'égalisation part de là et le compte.
        let base = Grade { exposure: Envelope::constant(0.7), contrast: Envelope::constant(1.3), ..Grade::default() };
        let target = ColorStats::of(&scene()).unwrap();
        let m = match_shot(&base, Time::ZERO, ColorSpace::Rec709, None, &scene(), &target).unwrap();
        assert!(m.before > 0.03 && m.after < m.before / 4.0, "{m:?}");
        let result = with(&m, &base);
        assert_eq!((result.exposure.value_at(Time::ZERO), result.contrast.value_at(Time::ZERO)), (0.7, 1.3));
    }

    #[test]
    fn transparent_images_are_not_measured() {
        let clear = Frame::filled(64, 36, Rgba::TRANSPARENT);
        assert!(ColorStats::of(&clear).is_none());
        let target = ColorStats::of(&scene()).unwrap();
        assert!(match_shot(&Grade::default(), Time::ZERO, ColorSpace::Rec709, None, &clear, &target).is_none());
    }
}
