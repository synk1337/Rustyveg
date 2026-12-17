//! Corrections secondaires et couches de correction (étape 5, § 4.6 points 4 et 5).
//!
//! Une **couche** est une correction complète (les mêmes réglages que l'étalonnage primaire),
//! limitée par un masque :
//! - un **qualificateur** TSL isole une couleur (teinte, saturation, luminance), avec affinage du
//!   masque (nettoyage des noirs et des blancs, flou) ;
//! - des **fenêtres** adoucies (ellipse, rectangle, polygone, dégradé) limitent la correction à
//!   une zone ; plusieurs fenêtres s'additionnent, et le qualificateur est restreint à leur zone.
//!
//! Les couches s'appliquent après l'étalonnage primaire, sur l'image vue (Rec.709), de haut en
//! bas. En **série**, une couche lit le résultat de la précédente ; en **parallèle**, elle lit la
//! même image que la précédente et leurs corrections s'additionnent (deux secondaires sur des
//! couleurs différentes ne se gênent pas).
//!
//! Tout se mesure en fraction de la hauteur de l'image (fenêtres, douceur, flou) : l'aperçu
//! réduit donne le même masque que l'export.

use rveg_core::{Envelope, Lerp, Time};
use serde::{Deserialize, Serialize};

use crate::color::{ColorSpace, Grade, GradeOp, Rendering, hue_sat};
use crate::tracking::Motion;

// ---------------------------------------------------------------------------------------------
// Qualificateur

/// Sélection d'une couleur par plages de teinte, saturation et luminance (sur l'image vue).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Qualifier {
    pub enabled: bool,
    pub use_hue: bool,
    /// Centre de la plage de teintes (0..1, rouge = 0, vert = ⅓, bleu = ⅔).
    pub hue_center: f32,
    /// Largeur de la plage (0..1 ; 1 = toutes les teintes).
    pub hue_width: f32,
    pub hue_soft: f32,
    pub use_sat: bool,
    pub sat_low: f32,
    pub sat_high: f32,
    pub sat_soft: f32,
    pub use_lum: bool,
    pub lum_low: f32,
    pub lum_high: f32,
    pub lum_soft: f32,
    /// Tout sauf la couleur choisie.
    pub invert: bool,
    /// Flou du masque : rayon en % de la hauteur de l'image.
    pub blur: f32,
    /// Nettoyage, après le flou : sous `clean_black` le masque tombe à 0 (les points isolés
    /// disparaissent), au-dessus de 1 − `clean_white` il monte à 1 (les petits trous se bouchent).
    pub clean_black: f32,
    pub clean_white: f32,
}

impl Default for Qualifier {
    fn default() -> Qualifier {
        Qualifier {
            enabled: true,
            use_hue: true,
            hue_center: 0.0,
            hue_width: 0.12,
            hue_soft: 0.06,
            use_sat: true,
            sat_low: 0.12,
            sat_high: 1.0,
            sat_soft: 0.08,
            use_lum: false,
            lum_low: 0.0,
            lum_high: 1.0,
            lum_soft: 0.08,
            invert: false,
            clean_black: 0.0,
            clean_white: 0.0,
            blur: 0.0,
        }
    }
}

/// 1 entre `lo` et `hi`, 0 au-delà de `soft`, transition douce ; une borne à 0 (ou 1) n'exclut
/// rien en dessous (ou au-dessus).
fn band(x: f32, lo: f32, hi: f32, soft: f32) -> f32 {
    let soft = soft.max(1e-4);
    let low = if lo <= 0.0 { 1.0 } else { smoothstep(lo - soft, lo, x) };
    let high = if hi >= 1.0 { 1.0 } else { 1.0 - smoothstep(hi, hi + soft, x) };
    low * high
}

/// Distance entre deux teintes (0..0,5).
fn hue_distance(a: f32, b: f32) -> f32 {
    let d = (a - b).rem_euclid(1.0);
    d.min(1.0 - d)
}

fn luma(c: [f32; 3]) -> f32 {
    0.2126 * c[0] + 0.7152 * c[1] + 0.0722 * c[2]
}

impl Qualifier {
    /// Poids (0..1) d'une couleur vue, avant affinage et inversion.
    pub fn weight(&self, c: [f32; 3]) -> f32 {
        let c = c.map(|v| v.max(0.0));
        let (h, s) = hue_sat(c);
        let mut m = 1.0;
        if self.use_hue && self.hue_width < 1.0 {
            let half = self.hue_width.max(0.0) * 0.5;
            m *= 1.0 - smoothstep(half, half + self.hue_soft.max(1e-4), hue_distance(h, self.hue_center));
        }
        if self.use_sat {
            m *= band(s, self.sat_low, self.sat_high, self.sat_soft);
        }
        if self.use_lum {
            m *= band(luma(c), self.lum_low, self.lum_high, self.lum_soft);
        }
        m
    }

    /// Pipette : règle les plages sur une couleur vue ; `extend` les élargit pour l'inclure.
    pub fn pick(&mut self, c: [f32; 3], extend: bool) {
        let c = c.map(|v| v.max(0.0));
        let (h, s) = hue_sat(c);
        let y = luma(c);
        if !extend {
            self.enabled = true;
            if s < 0.08 {
                // Un gris : sa teinte ne veut rien dire, on choisit par saturation et luminance.
                self.use_hue = false;
                (self.sat_low, self.sat_high) = (0.0, (s + 0.08).min(1.0));
            } else {
                self.use_hue = true;
                self.hue_center = h;
                self.hue_width = 0.06;
                (self.sat_low, self.sat_high) = ((s - 0.2).max(0.02), if s > 0.75 { 1.0 } else { s + 0.25 });
            }
            self.use_sat = true;
            self.use_lum = true;
            (self.lum_low, self.lum_high) = ((y - 0.25).max(0.0), if y > 0.75 { 1.0 } else { y + 0.25 });
            return;
        }
        if self.use_hue && s >= 0.08 && hue_distance(h, self.hue_center) > self.hue_width * 0.5 {
            // Élargir l'arc de teintes du côté le plus proche.
            let (lo, hi) = (self.hue_center - self.hue_width * 0.5, self.hue_center + self.hue_width * 0.5);
            let up = (h - hi).rem_euclid(1.0);
            let down = (lo - h).rem_euclid(1.0);
            let (lo, hi) = if up <= down { (lo, hi + up + 0.01) } else { (lo - down - 0.01, hi) };
            self.hue_width = (hi - lo).min(1.0);
            self.hue_center = ((lo + hi) * 0.5).rem_euclid(1.0);
        }
        self.sat_low = self.sat_low.min((s - 0.05).max(0.0));
        self.sat_high = self.sat_high.max(if s > 0.9 { 1.0 } else { s + 0.05 });
        self.lum_low = self.lum_low.min((y - 0.05).max(0.0));
        self.lum_high = self.lum_high.max(if y > 0.9 { 1.0 } else { y + 0.05 });
    }
}

// ---------------------------------------------------------------------------------------------
// Fenêtres

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WindowKind {
    Ellipse,
    Rectangle,
    Polygon,
    Gradient,
}

impl WindowKind {
    pub const ALL: [WindowKind; 4] = [WindowKind::Ellipse, WindowKind::Rectangle, WindowKind::Polygon, WindowKind::Gradient];

    pub fn label(self) -> &'static str {
        match self {
            WindowKind::Ellipse => "Ellipse",
            WindowKind::Rectangle => "Rectangle",
            WindowKind::Polygon => "Polygone",
            WindowKind::Gradient => "Dégradé",
        }
    }
}

/// Place d'une fenêtre (animable). Unité : la hauteur de l'image ; origine : son centre, y vers
/// le bas. Pour un dégradé, `angle` est la direction vers laquelle la correction s'efface.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct WindowShape {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
    /// Degrés, sens horaire.
    pub angle: f32,
    /// Largeur de la transition douce.
    pub soft: f32,
}

impl Lerp for WindowShape {
    fn lerp(a: WindowShape, b: WindowShape, t: f64) -> WindowShape {
        let t = t as f32;
        let l = |x: f32, y: f32| x + (y - x) * t;
        WindowShape { x: l(a.x, b.x), y: l(a.y, b.y), width: l(a.width, b.width), height: l(a.height, b.height), angle: l(a.angle, b.angle), soft: l(a.soft, b.soft) }
    }
}

/// Fenêtre adoucie : la correction ne s'applique qu'à l'intérieur (ou à l'extérieur).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Window {
    pub kind: WindowKind,
    pub enabled: bool,
    pub invert: bool,
    pub shape: Envelope<WindowShape>,
    /// Polygone : sommets dans le repère de la fenêtre (−0,5..0,5 sur sa largeur et sa
    /// hauteur), qui suivent donc sa place, sa taille et sa rotation.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub points: Vec<[f32; 2]>,
    /// Suivi de mouvement (module [`crate::tracking`]) : le déplacement de ce que la fenêtre
    /// entoure, une clé par image suivie. Il s'ajoute à sa place, qui reste réglable.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub track: Option<Envelope<Motion>>,
}

impl Default for Window {
    fn default() -> Window {
        Window::new(WindowKind::Ellipse)
    }
}

impl Window {
    pub fn new(kind: WindowKind) -> Window {
        let shape = |width, height, angle, soft| Envelope::constant(WindowShape { x: 0.0, y: 0.0, width, height, angle, soft });
        let (shape, points) = match kind {
            WindowKind::Ellipse => (shape(0.55, 0.7, 0.0, 0.12), Vec::new()),
            WindowKind::Rectangle => (shape(0.7, 0.5, 0.0, 0.05), Vec::new()),
            WindowKind::Polygon => {
                let pts = (0..5).map(|k| (k as f32 / 5.0 * std::f32::consts::TAU - std::f32::consts::FRAC_PI_2).sin_cos()).map(|(s, c)| [c * 0.5, s * 0.5]).collect();
                (shape(0.6, 0.6, 0.0, 0.04), pts)
            }
            // Correction en haut de l'image, qui s'efface vers le bas (un ciel).
            WindowKind::Gradient => (shape(0.6, 0.6, 90.0, 0.5), Vec::new()),
        };
        Window { kind, enabled: true, invert: false, shape, points, track: None }
    }

    /// Mouvement suivi à l'instant `t` (l'identité sans suivi).
    pub fn motion_at(&self, t: Time) -> Motion {
        self.track.as_ref().map_or(Motion::IDENTITY, |m| m.value_at(t))
    }

    /// Place de la fenêtre à l'instant `t`, suivi compris.
    pub fn shape_at(&self, t: Time) -> WindowShape {
        self.motion_at(t).shape(&self.shape.value_at(t))
    }

    /// Distance signée au bord de la fenêtre placée en `s` (négative dedans), en hauteurs
    /// d'image, sans tenir compte de l'inversion.
    pub fn distance(&self, s: &WindowShape, u: f32, v: f32) -> f32 {
        WindowOp::with_shape(self, *s).distance(u, v)
    }

    /// Sommets du polygone dans le repère de l'image (unité : hauteur), à une place donnée.
    pub fn polygon(&self, s: &WindowShape) -> Vec<[f32; 2]> {
        let (sin, cos) = s.angle.to_radians().sin_cos();
        self.points
            .iter()
            .map(|p| {
                let (lx, ly) = (p[0] * s.width, p[1] * s.height);
                [s.x + lx * cos - ly * sin, s.y + lx * sin + ly * cos]
            })
            .collect()
    }
}

/// Fenêtre évaluée à un instant.
struct WindowOp {
    kind: WindowKind,
    invert: bool,
    shape: WindowShape,
    sin: f32,
    cos: f32,
    /// Polygone, dans le repère local (centré, non tourné).
    local: Vec<[f32; 2]>,
}

impl WindowOp {
    fn new(w: &Window, t: Time) -> WindowOp {
        WindowOp::with_shape(w, w.shape_at(t))
    }

    fn with_shape(w: &Window, shape: WindowShape) -> WindowOp {
        let (sin, cos) = shape.angle.to_radians().sin_cos();
        let local = w.points.iter().map(|p| [p[0] * shape.width, p[1] * shape.height]).collect();
        WindowOp { kind: w.kind, invert: w.invert, shape, sin, cos, local }
    }

    /// Distance signée au bord (négative dedans), en hauteurs d'image.
    fn distance(&self, u: f32, v: f32) -> f32 {
        let (dx, dy) = (u - self.shape.x, v - self.shape.y);
        // Rotation inverse : repère de la fenêtre.
        let lx = dx * self.cos + dy * self.sin;
        let ly = -dx * self.sin + dy * self.cos;
        let (a, b) = ((self.shape.width * 0.5).max(1e-4), (self.shape.height * 0.5).max(1e-4));
        match self.kind {
            WindowKind::Gradient => lx,
            WindowKind::Rectangle => {
                let (qx, qy) = (lx.abs() - a, ly.abs() - b);
                (qx.max(0.0).powi(2) + qy.max(0.0).powi(2)).sqrt() + qx.max(qy).min(0.0)
            }
            WindowKind::Ellipse => {
                let r = ((lx / a).powi(2) + (ly / b).powi(2)).sqrt();
                if r < 1e-6 {
                    return -a.min(b);
                }
                let grad = ((lx / (a * a)).powi(2) + (ly / (b * b)).powi(2)).sqrt() / r;
                (r - 1.0) / grad.max(1e-6)
            }
            WindowKind::Polygon => polygon_distance(&self.local, [lx, ly]),
        }
    }

    /// Poids (0..1) au point (u, v) ; `pixel` : taille d'un pixel (douceur minimale).
    fn weight(&self, u: f32, v: f32, pixel: f32) -> f32 {
        let soft = self.shape.soft.max(pixel);
        let m = 1.0 - smoothstep(-soft * 0.5, soft * 0.5, self.distance(u, v));
        if self.invert { 1.0 - m } else { m }
    }
}

/// Distance signée d'un point à un polygone (négative dedans).
fn polygon_distance(poly: &[[f32; 2]], p: [f32; 2]) -> f32 {
    let n = poly.len();
    if n < 3 {
        return 1.0;
    }
    let sub = |a: [f32; 2], b: [f32; 2]| [a[0] - b[0], a[1] - b[1]];
    let dot = |a: [f32; 2], b: [f32; 2]| a[0] * b[0] + a[1] * b[1];
    let mut d = dot(sub(p, poly[0]), sub(p, poly[0]));
    let mut sign = 1.0;
    let mut j = n - 1;
    for i in 0..n {
        let (vi, vj) = (poly[i], poly[j]);
        let e = sub(vj, vi);
        let w = sub(p, vi);
        let k = (dot(w, e) / dot(e, e).max(1e-12)).clamp(0.0, 1.0);
        let b = [w[0] - e[0] * k, w[1] - e[1] * k];
        d = d.min(dot(b, b));
        let c = [p[1] >= vi[1], p[1] < vj[1], e[0] * w[1] > e[1] * w[0]];
        if c.iter().all(|x| *x) || c.iter().all(|x| !*x) {
            sign = -sign;
        }
        j = i;
    }
    sign * d.sqrt()
}

// ---------------------------------------------------------------------------------------------
// Couches

/// Une couche de correction : une correction complète, limitée par son masque.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Layer {
    pub name: String,
    pub enabled: bool,
    /// Lit la même image que la couche précédente (au lieu de son résultat).
    pub parallel: bool,
    pub opacity: Envelope<f32>,
    /// Ses réglages (l'espace de la source, le rendu et la LUT sont ceux de la primaire).
    pub correction: Grade,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub qualifier: Option<Qualifier>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub windows: Vec<Window>,
}

impl Default for Layer {
    fn default() -> Layer {
        Layer { name: String::new(), enabled: true, parallel: false, opacity: Envelope::constant(1.0), correction: Grade::default(), qualifier: None, windows: Vec::new() }
    }
}

impl Layer {
    /// Ne change rien à l'image.
    pub fn is_neutral(&self) -> bool {
        !self.enabled || self.correction.is_neutral() || (self.opacity.is_constant() && self.opacity.value_at(Time::ZERO) <= 0.0)
    }

    /// Les enveloppes décalées de `dt` (début d'événement rogné).
    pub fn shifted(&self, dt: Time) -> Layer {
        let mut l = self.clone();
        l.opacity = self.opacity.shifted(dt);
        l.correction = self.correction.shifted(dt);
        for w in &mut l.windows {
            w.shape = w.shape.shifted(dt);
            w.track = w.track.as_ref().map(|m| m.shifted(dt));
        }
        l
    }

    /// Coupe à l'instant local `at`.
    pub fn split_at(&self, at: Time) -> (Layer, Layer) {
        let (mut a, mut b) = (self.clone(), self.clone());
        (a.opacity, b.opacity) = self.opacity.split_at(at);
        (a.correction, b.correction) = self.correction.split_at(at);
        for ((wa, wb), w) in a.windows.iter_mut().zip(b.windows.iter_mut()).zip(&self.windows) {
            (wa.shape, wb.shape) = w.shape.split_at(at);
            if let Some(m) = &w.track {
                let (ma, mb) = m.split_at(at);
                (wa.track, wb.track) = (Some(ma), Some(mb));
            }
        }
        (a, b)
    }

    pub fn is_animated(&self) -> bool {
        !self.opacity.is_constant() || self.correction.is_animated() || self.windows.iter().any(|w| !w.shape.is_constant() || w.track.is_some())
    }
}

/// Montrer le masque d'une couche dans l'aperçu.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MaskStyle {
    /// La zone choisie en couleur (corrigée), le reste en gris.
    Highlight,
    /// Le masque en noir et blanc.
    Matte,
    /// L'image qui entre dans la couche (pour les pipettes).
    Input,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MaskView {
    /// Indice dans `Grade::layers`.
    pub layer: usize,
    pub style: MaskStyle,
}

/// Couche évaluée à un instant.
pub(crate) struct LayerOp {
    pub(crate) index: usize,
    parallel: bool,
    opacity: f32,
    op: GradeOp,
    qualifier: Option<Qualifier>,
    windows: Vec<WindowOp>,
}

impl LayerOp {
    pub(crate) fn new(l: &Layer, index: usize, t: Time) -> Option<LayerOp> {
        if !l.enabled {
            return None;
        }
        let correction = Grade { input: ColorSpace::Rec709, data_levels: false, rendering: Rendering::None, lut: None, layers: Vec::new(), ..l.correction.clone() };
        Some(LayerOp {
            index,
            parallel: l.parallel,
            opacity: l.opacity.value_at(t).clamp(0.0, 1.0),
            op: GradeOp::new(&correction, t, ColorSpace::Rec709, None),
            qualifier: l.qualifier.clone().filter(|q| q.enabled),
            windows: l.windows.iter().filter(|w| w.enabled).map(|w| WindowOp::new(w, t)).collect(),
        })
    }

    /// Ne change aucun pixel.
    pub(crate) fn is_noop(&self) -> bool {
        self.opacity <= 0.0 || self.op.is_identity()
    }

    /// Masque (0..1) de la couche sur l'image `colors` (couleurs droites, `w` × `h`).
    fn mask(&self, colors: &[[f32; 3]], w: usize, h: usize) -> Vec<f32> {
        let n = colors.len();
        let mut m = vec![self.opacity; n];
        if let Some(q) = &self.qualifier {
            par_chunks(&mut m, 1, |start, chunk| {
                for (k, v) in chunk.iter_mut().enumerate() {
                    *v = q.weight(colors[start + k]);
                }
            });
            box_blur3(&mut m, w, h, q.blur.max(0.0) / 100.0 * h as f32);
            let span = 1.0 - q.clean_white - q.clean_black;
            if (q.clean_black > 0.0 || q.clean_white > 0.0) && span > 0.01 {
                for v in &mut m {
                    *v = ((*v - q.clean_black) / span).clamp(0.0, 1.0);
                }
            }
            for v in &mut m {
                *v = if q.invert { 1.0 - *v } else { *v } * self.opacity;
            }
        }
        if !self.windows.is_empty() {
            let (hw, hh, pixel) = (w as f32 * 0.5, h as f32 * 0.5, 1.0 / h as f32);
            par_chunks(&mut m, 1, |start, chunk| {
                for (k, v) in chunk.iter_mut().enumerate() {
                    let p = start + k;
                    let (u, vv) = (((p % w) as f32 + 0.5 - hw) * pixel, ((p / w) as f32 + 0.5 - hh) * pixel);
                    let wm = self.windows.iter().fold(0.0f32, |acc, win| acc.max(win.weight(u, vv, pixel)));
                    *v *= wm;
                }
            });
        }
        m
    }
}

/// Applique les couches à l'image `colors` (couleurs droites, déjà étalonnées par la primaire).
/// Avec `view`, s'arrête à la couche montrée et affiche son masque à la place.
pub(crate) fn apply_layers(layers: &[LayerOp], colors: &mut [[f32; 3]], w: usize, h: usize, view: Option<MaskView>) {
    let mut i = 0;
    while i < layers.len() {
        let mut j = i + 1;
        while j < layers.len() && layers[j].parallel {
            j += 1;
        }
        let group = &layers[i..j];
        let target = view.and_then(|v| group.iter().position(|l| l.index == v.layer).map(|k| (k, v.style)));
        if let Some((_, MaskStyle::Input)) = target {
            return;
        }
        let active: Vec<&LayerOp> = group.iter().filter(|l| !l.is_noop() || target.is_some()).collect();
        if active.is_empty() {
            i = j;
            continue;
        }
        let masks: Vec<Vec<f32>> = active.iter().map(|l| l.mask(colors, w, h)).collect();
        par_chunks(colors, 1, |start, chunk| {
            for (k, c) in chunk.iter_mut().enumerate() {
                let p = start + k;
                let input = *c;
                let mut out = input;
                for (l, m) in active.iter().zip(&masks) {
                    let m = m[p];
                    if m > 1e-5 && !l.op.is_identity() {
                        let d = l.op.pixel(input);
                        for ch in 0..3 {
                            out[ch] += m * (d[ch] - input[ch]);
                        }
                    }
                }
                *c = out;
            }
        });
        if let Some((k, style)) = target {
            let index = group[k].index;
            let m = &masks[active.iter().position(|l| l.index == index).expect("couche montrée")];
            par_chunks(colors, 1, |start, chunk| {
                for (k, c) in chunk.iter_mut().enumerate() {
                    let m = m[start + k];
                    *c = match style {
                        MaskStyle::Matte => [m; 3],
                        _ => {
                            let grey = luma(*c) * 0.45 + 0.12;
                            [0, 1, 2].map(|ch| grey + (c[ch] - grey) * m)
                        }
                    };
                }
            });
            return;
        }
        i = j;
    }
}

// ---------------------------------------------------------------------------------------------
// Outils

pub(crate) fn smoothstep(a: f32, b: f32, x: f32) -> f32 {
    let t = ((x - a) / (b - a)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// Traite `data` par morceaux (multiples de `align`) répartis sur les cœurs ; `f` reçoit l'indice
/// du premier élément de chaque morceau.
pub(crate) fn par_chunks<T: Send>(data: &mut [T], align: usize, f: impl Fn(usize, &mut [T]) + Sync) {
    let n = data.len();
    let threads = if n >= 150_000 { std::thread::available_parallelism().map_or(1, |t| t.get()).min(16) } else { 1 };
    if threads <= 1 {
        f(0, data);
        return;
    }
    let align = align.max(1);
    let size = n.div_ceil(threads).div_ceil(align) * align;
    std::thread::scope(|s| {
        for (k, chunk) in data.chunks_mut(size).enumerate() {
            let f = &f;
            s.spawn(move || f(k * size, chunk));
        }
    });
}

/// Flou d'un masque (trois passes de moyenne glissante ≈ gaussienne), rayon en pixels.
fn box_blur3(m: &mut [f32], w: usize, h: usize, radius: f32) {
    let b = (radius * 0.5).round() as usize;
    if b == 0 || w == 0 || h == 0 {
        return;
    }
    for _ in 0..3 {
        // Lignes (en parallèle).
        par_chunks(m, w, |_, rows| {
            let mut pre = vec![0.0f64; w + 1];
            for row in rows.chunks_mut(w) {
                for (x, v) in row.iter().enumerate() {
                    pre[x + 1] = pre[x] + *v as f64;
                }
                for (x, v) in row.iter_mut().enumerate() {
                    let (a, z) = (x.saturating_sub(b), (x + b + 1).min(w));
                    *v = ((pre[z] - pre[a]) / (z - a) as f64) as f32;
                }
            }
        });
        // Colonnes : une somme glissante par colonne, ligne après ligne.
        let src = m.to_vec();
        let mut acc = vec![0.0f64; w];
        for row in src.chunks(w).take(b.min(h - 1) + 1) {
            for (a, v) in acc.iter_mut().zip(row) {
                *a += *v as f64;
            }
        }
        for y in 0..h {
            let count = ((y + b).min(h - 1) - y.saturating_sub(b) + 1) as f64;
            for (x, a) in acc.iter().enumerate() {
                m[y * w + x] = (*a / count) as f32;
            }
            if y + b + 1 < h {
                for (a, v) in acc.iter_mut().zip(&src[(y + b + 1) * w..(y + b + 2) * w]) {
                    *a += *v as f64;
                }
            }
            if y >= b {
                for (a, v) in acc.iter_mut().zip(&src[(y - b) * w..(y - b + 1) * w]) {
                    *a -= *v as f64;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::color::Wheel;
    use crate::{Frame, Rgba};

    fn layer(correction: Grade) -> Layer {
        Layer { correction, ..Layer::default() }
    }

    fn graded(layers: Vec<Layer>) -> Grade {
        Grade { layers, ..Grade::default() }
    }

    fn render(g: &Grade, frame: &Frame) -> Frame {
        let mut f = frame.clone();
        GradeOp::new(g, Time::ZERO, ColorSpace::Rec709, None).apply(&mut f);
        f
    }

    fn desaturate() -> Grade {
        Grade { saturation: Envelope::constant(0.0), ..Grade::default() }
    }

    fn is_grey(p: Rgba) -> bool {
        (p.r - p.g).abs() < 1e-3 && (p.g - p.b).abs() < 1e-3
    }

    #[test]
    fn the_qualifier_isolates_one_hue() {
        // Moitié gauche rouge, moitié droite bleue ; on désature seulement le rouge.
        let frame = Frame::from_fn(40, 20, |x, _| if x < 20 { Rgba::rgb(0.8, 0.2, 0.15) } else { Rgba::rgb(0.15, 0.25, 0.8) });
        let mut l = layer(desaturate());
        let mut q = Qualifier::default();
        q.pick([0.8, 0.2, 0.15], false);
        l.qualifier = Some(q.clone());
        let out = render(&graded(vec![l.clone()]), &frame);
        assert!(is_grey(out.get(5, 5)), "le rouge est désaturé : {:?}", out.get(5, 5));
        assert_eq!(out.get(35, 5), frame.get(35, 5), "le bleu ne bouge pas");
        // Inversé : l'inverse.
        l.qualifier = Some(Qualifier { invert: true, ..q.clone() });
        let out = render(&graded(vec![l.clone()]), &frame);
        assert_eq!(out.get(5, 5), frame.get(5, 5));
        assert!(is_grey(out.get(35, 5)));
        // La pipette « élargir » inclut le bleu.
        let mut wide = q.clone();
        wide.pick([0.15, 0.25, 0.8], true);
        l.qualifier = Some(wide);
        let out = render(&graded(vec![l]), &frame);
        assert!(is_grey(out.get(5, 5)) && is_grey(out.get(35, 5)));
        // Un gris n'est jamais pris pour une teinte.
        assert_eq!(q.weight([0.5, 0.5, 0.5]), 0.0);
    }

    #[test]
    fn windows_limit_the_correction_with_soft_edges() {
        let frame = Frame::filled(64, 36, Rgba::rgb(0.6, 0.3, 0.2));
        let mut l = layer(desaturate());
        l.windows = vec![Window::new(WindowKind::Ellipse)];
        let out = render(&graded(vec![l.clone()]), &frame);
        assert!(is_grey(out.get(32, 18)), "le centre est corrigé");
        assert_eq!(out.get(1, 1), frame.get(1, 1), "le coin non");
        // Entre les deux, la douceur donne un mélange.
        let edge = (0..32).map(|x| out.get(x, 18)).find(|p| !is_grey(*p) && *p != frame.get(0, 0));
        assert!(edge.is_some(), "un bord adouci");
        // Rectangle inversé : l'extérieur seulement.
        let mut rect = Window::new(WindowKind::Rectangle);
        rect.invert = true;
        l.windows = vec![rect];
        let out = render(&graded(vec![l.clone()]), &frame);
        assert_eq!(out.get(32, 18), frame.get(32, 18));
        assert!(is_grey(out.get(1, 1)));
        // Dégradé vers le bas : corrigé en haut, intact en bas, entre-deux au milieu.
        l.windows = vec![Window::new(WindowKind::Gradient)];
        let out = render(&graded(vec![l.clone()]), &frame);
        let sat = |p: Rgba| p.r - p.b;
        assert!(sat(out.get(32, 0)) < sat(out.get(32, 18)) && sat(out.get(32, 18)) < sat(out.get(32, 35)));
        // Polygone : dedans / dehors.
        l.windows = vec![Window::new(WindowKind::Polygon)];
        let out = render(&graded(vec![l]), &frame);
        assert!(is_grey(out.get(32, 18)));
        assert_eq!(out.get(2, 2), frame.get(2, 2));
    }

    #[test]
    fn polygon_distance_is_signed() {
        let square = [[-1.0, -1.0], [1.0, -1.0], [1.0, 1.0], [-1.0, 1.0]];
        assert!((polygon_distance(&square, [0.0, 0.0]) + 1.0).abs() < 1e-6);
        assert!((polygon_distance(&square, [3.0, 0.0]) - 2.0).abs() < 1e-6);
    }

    #[test]
    fn masks_do_not_depend_on_the_resolution() {
        // Même image en 160×90 et 80×45 : même masque, au point près.
        let make = |w: u32, h: u32| Frame::from_fn(w, h, |x, _| if x < w / 2 { Rgba::rgb(0.8, 0.2, 0.15) } else { Rgba::rgb(0.2, 0.6, 0.2) });
        let mut l = layer(desaturate());
        l.windows = vec![Window { shape: Envelope::constant(WindowShape { x: 0.3, y: -0.1, width: 0.5, height: 0.4, angle: 30.0, soft: 0.2 }), ..Window::new(WindowKind::Ellipse) }];
        l.qualifier = Some(Qualifier { blur: 5.0, ..Qualifier::default() });
        let g = graded(vec![l]);
        let (big, small) = (render(&g, &make(160, 90)), render(&g, &make(80, 45)));
        let down = big.downscale(80, 45);
        let worst = down.pixels().iter().zip(small.pixels()).map(|(a, b)| (a.r - b.r).abs().max((a.g - b.g).abs())).fold(0.0f32, f32::max);
        assert!(worst < 0.06, "écart {worst}");
    }

    #[test]
    fn refinement_cleans_and_blurs_the_mask() {
        // Un rouge, avec un pixel bleu isolé dedans.
        let frame = Frame::from_fn(60, 40, |x, y| if (x, y) == (15, 20) { Rgba::rgb(0.2, 0.3, 0.8) } else if x < 30 { Rgba::rgb(0.8, 0.2, 0.15) } else { Rgba::rgb(0.2, 0.2, 0.2) });
        let q = Qualifier { hue_center: 0.02, ..Qualifier::default() };
        let mut l = layer(desaturate());
        l.qualifier = Some(q.clone());
        let op = LayerOp::new(&l, 0, Time::ZERO).unwrap();
        let colors: Vec<[f32; 3]> = frame.pixels().iter().map(|p| p.straight()).collect();
        let hard = op.mask(&colors, 60, 40);
        assert!(hard[20 * 60 + 15] < 0.01, "le trou est là");
        // Flou : le trou se bouche à moitié, le bord devient progressif.
        l.qualifier = Some(Qualifier { blur: 10.0, ..q.clone() });
        let soft = LayerOp::new(&l, 0, Time::ZERO).unwrap().mask(&colors, 60, 40);
        assert!(soft[20 * 60 + 15] > 0.5);
        assert!(soft[20 * 60 + 30] > 0.05 && soft[20 * 60 + 30] < 0.95);
        // Nettoyage des blancs : ce qui était à moitié pris l'est entièrement.
        l.qualifier = Some(Qualifier { blur: 10.0, clean_white: 0.5, ..q });
        let clean = LayerOp::new(&l, 0, Time::ZERO).unwrap().mask(&colors, 60, 40);
        assert!(clean[20 * 60 + 15] > 0.99);
    }

    #[test]
    fn serial_layers_see_the_previous_result_parallel_ones_do_not() {
        let frame = Frame::filled(8, 8, Rgba::rgb(0.8, 0.2, 0.15));
        let red = Qualifier { hue_center: 0.0, ..Qualifier::default() };
        let mut second = layer(Grade { exposure: Envelope::constant(1.0), ..Grade::default() });
        second.qualifier = Some(red);
        // Série : la première couche a tout désaturé, le qualificateur du rouge ne trouve rien.
        let serial = render(&graded(vec![layer(desaturate()), second.clone()]), &frame).get(4, 4);
        let grey = render(&graded(vec![layer(desaturate())]), &frame).get(4, 4);
        assert!((serial.r - grey.r).abs() < 1e-5);
        // Parallèle : il voit le rouge d'origine, l'exposition s'ajoute à la désaturation.
        second.parallel = true;
        let parallel = render(&graded(vec![layer(desaturate()), second]), &frame).get(4, 4);
        assert!(parallel.r > grey.r + 0.1, "{parallel:?} contre {grey:?}");
    }

    #[test]
    fn opacity_intensity_and_mask_views() {
        let frame = Frame::from_fn(20, 10, |x, _| if x < 10 { Rgba::rgb(0.8, 0.2, 0.15) } else { Rgba::rgb(0.2, 0.3, 0.8) });
        let mut l = layer(desaturate());
        l.qualifier = Some(Qualifier::default());
        l.opacity = Envelope::constant(0.5);
        let g = graded(vec![l]);
        let half = render(&g, &frame).get(2, 2);
        assert!(half.r < 0.8 && half.r > luma([0.8, 0.2, 0.15]) + 0.05, "à moitié : {half:?}");
        // L'intensité de l'étalonnage dose aussi les couches.
        let none = render(&Grade { intensity: Envelope::constant(0.0), ..g.clone() }, &frame);
        assert_eq!(none, frame);
        let op = GradeOp::new(&g, Time::ZERO, ColorSpace::Rec709, None);
        let view = |style| {
            let mut f = frame.clone();
            op.apply_with(&mut f, Some(MaskView { layer: 0, style }));
            f
        };
        let matte = view(MaskStyle::Matte);
        assert!((matte.get(2, 2).r - 0.5).abs() < 1e-3 && matte.get(15, 2).r < 1e-3);
        let highlight = view(MaskStyle::Highlight);
        assert!(is_grey(highlight.get(15, 2)), "hors masque : gris");
        assert_eq!(view(MaskStyle::Input), frame, "entrée de la couche = image primaire");
    }

    #[test]
    fn layers_split_shift_and_compare() {
        let mut l = layer(Grade { gain: Envelope::constant(Wheel { x: 0.0, y: 0.3, master: 0.0 }), ..Grade::default() });
        assert!(!graded(vec![l.clone()]).is_neutral());
        assert!(graded(vec![Layer { enabled: false, ..l.clone() }]).is_neutral());
        l.windows = vec![Window::new(WindowKind::Ellipse)];
        l.windows[0].shape = Envelope::from_keys([
            rveg_core::Keyframe::at(0.0, WindowShape { x: -0.5, ..l.windows[0].shape.value_at(Time::ZERO) }, rveg_core::Curve::Linear),
            rveg_core::Keyframe::at(2.0, WindowShape { x: 0.5, ..l.windows[0].shape.value_at(Time::ZERO) }, rveg_core::Curve::Linear),
        ]);
        let g = graded(vec![l]);
        assert!(g.is_animated());
        let (a, b) = g.split_at(Time::from_seconds(1.0));
        assert!(b.layers[0].windows[0].shape.value_at(Time::ZERO).x.abs() < 1e-6, "la fenêtre reprend où on a coupé");
        assert!((a.layers[0].windows[0].shape.value_at(Time::ZERO).x + 0.5).abs() < 1e-6);
        let s = g.shifted(Time::ZERO - Time::from_seconds(1.0));
        assert!(s.layers[0].windows[0].shape.value_at(Time::ZERO).x.abs() < 1e-6);
        // Enregistrement : tout revient à l'identique.
        let text = serde_json::to_string(&g).unwrap();
        assert_eq!(serde_json::from_str::<Grade>(&text).unwrap(), g);
    }
}
