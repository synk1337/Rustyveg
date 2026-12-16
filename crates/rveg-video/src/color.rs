//! Colorimétrie (étape 5) : espaces des caméras, étalonnage, courbes et LUT 3D `.cube`.
//!
//! Chaîne d'un pixel (couleur « droite », non prémultipliée), dans cet ordre :
//! 1. LUT « source » éventuelle (LUT de caméra) ;
//! 2. décodage de l'espace d'entrée (Rec.709, sRGB, HLG, PQ, log des caméras) → lumière
//!    linéaire, convertie dans les primaires ACES AP1 ;
//! 3. en linéaire : exposition, balance des blancs (température, teinte) ;
//! 4. en ACEScct (log) : offset, contraste autour d'un pivot, roues log ombres / tons moyens /
//!    hautes lumières ;
//! 5. rendu filmique (sources « scène » : log, HDR), retour aux primaires Rec.709 et encodage
//!    gamma 2,4 ;
//! 6. sur l'image vue : lift / gamma / gain, courbes RVB, courbes teinte et saturation,
//!    saturation, vibrance ;
//! 7. LUT « sortie » éventuelle (look) ;
//! 8. couches de correction (secondaires, fenêtres : module [`crate::secondary`]), puis
//!    intensité (mélange avec l'image d'origine).
//!
//! Aucune étape n'écrête : une haute lumière poussée trop loin se rattrape plus loin. Sans
//! réglage, une source Rec.709 ressort à l'identique (les étapes 2 à 5 sont sautées).
//!
//! Le calcul est exact pour chaque pixel (pas de LUT intermédiaire, qui perd en précision sur
//! les sources log), l'image étant partagée entre les cœurs. Une LUT 3D de l'étalonnage peut
//! être exportée en `.cube`.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::SystemTime;

use rveg_core::{Envelope, Lerp, Time};
use serde::{Deserialize, Serialize};

use crate::secondary::{Layer, LayerOp, MaskView, apply_layers, par_chunks};
use crate::{Frame, Rgba};

// ---------------------------------------------------------------------------------------------
// Matrices et gamuts

type M3 = [[f32; 3]; 3];
type D3 = [[f64; 3]; 3];

fn mul3(m: &M3, v: [f32; 3]) -> [f32; 3] {
    [
        m[0][0] * v[0] + m[0][1] * v[1] + m[0][2] * v[2],
        m[1][0] * v[0] + m[1][1] * v[1] + m[1][2] * v[2],
        m[2][0] * v[0] + m[2][1] * v[1] + m[2][2] * v[2],
    ]
}

fn dmul(a: &D3, b: &D3) -> D3 {
    let mut m = [[0.0; 3]; 3];
    for (i, row) in m.iter_mut().enumerate() {
        for (j, x) in row.iter_mut().enumerate() {
            *x = (0..3).map(|k| a[i][k] * b[k][j]).sum();
        }
    }
    m
}

fn dmulv(a: &D3, v: [f64; 3]) -> [f64; 3] {
    [0, 1, 2].map(|i| a[i][0] * v[0] + a[i][1] * v[1] + a[i][2] * v[2])
}

fn det(m: &D3) -> f64 {
    let [[a, b, c], [d, e, f], [g, h, i]] = *m;
    a * (e * i - f * h) - b * (d * i - f * g) + c * (d * h - e * g)
}

fn dinv(m: &D3) -> D3 {
    let [[a, b, c], [d, e, f], [g, h, i]] = *m;
    let k = 1.0 / det(m);
    [
        [(e * i - f * h) * k, (c * h - b * i) * k, (b * f - c * e) * k],
        [(f * g - d * i) * k, (a * i - c * g) * k, (c * d - a * f) * k],
        [(d * h - e * g) * k, (b * g - a * h) * k, (a * e - b * d) * k],
    ]
}

/// Primaires et blanc d'un espace (coordonnées xy CIE 1931).
#[derive(Clone, Copy, Debug, PartialEq)]
struct Gamut {
    r: (f64, f64),
    g: (f64, f64),
    b: (f64, f64),
    white: (f64, f64),
}

const D65: (f64, f64) = (0.3127, 0.3290);
const D60: (f64, f64) = (0.32168, 0.33767);
const REC709: Gamut = Gamut { r: (0.64, 0.33), g: (0.30, 0.60), b: (0.15, 0.06), white: D65 };
const REC2020: Gamut = Gamut { r: (0.708, 0.292), g: (0.170, 0.797), b: (0.131, 0.046), white: D65 };
const AP1: Gamut = Gamut { r: (0.713, 0.293), g: (0.165, 0.830), b: (0.128, 0.044), white: D60 };
const S_GAMUT3_CINE: Gamut = Gamut { r: (0.766, 0.275), g: (0.225, 0.800), b: (0.089, -0.087), white: D65 };
const V_GAMUT: Gamut = Gamut { r: (0.730, 0.280), g: (0.165, 0.840), b: (0.100, -0.030), white: D65 };
const AWG3: Gamut = Gamut { r: (0.6840, 0.3130), g: (0.2210, 0.8480), b: (0.0861, -0.1020), white: D65 };
const CINEMA_GAMUT: Gamut = Gamut { r: (0.740, 0.270), g: (0.170, 1.140), b: (0.080, -0.100), white: D65 };
const D_GAMUT: Gamut = Gamut { r: (0.71, 0.31), g: (0.21, 0.88), b: (0.09, -0.08), white: D65 };

fn xyz(c: (f64, f64)) -> [f64; 3] {
    [c.0 / c.1, 1.0, (1.0 - c.0 - c.1) / c.1]
}

impl Gamut {
    fn matrix(self) -> D3 {
        let (r, g, b) = (xyz(self.r), xyz(self.g), xyz(self.b));
        let p = [[r[0], g[0], b[0]], [r[1], g[1], b[1]], [r[2], g[2], b[2]]];
        let s = dmulv(&dinv(&p), xyz(self.white));
        p.map(|row| [row[0] * s[0], row[1] * s[1], row[2] * s[2]])
    }
}

const BRADFORD: D3 = [[0.8951, 0.2664, -0.1614], [-0.7502, 1.7135, 0.0367], [0.0389, -0.0685, 1.0296]];

/// Adaptation chromatique (Bradford) d'un blanc à l'autre.
fn adaptation(from: (f64, f64), to: (f64, f64)) -> D3 {
    let (s, d) = (dmulv(&BRADFORD, xyz(from)), dmulv(&BRADFORD, xyz(to)));
    let scale = [[d[0] / s[0], 0.0, 0.0], [0.0, d[1] / s[1], 0.0], [0.0, 0.0, d[2] / s[2]]];
    dmul(&dinv(&BRADFORD), &dmul(&scale, &BRADFORD))
}

/// Matrice RVB linéaire `from` → RVB linéaire `to`.
fn conversion(from: &Gamut, to: &Gamut) -> M3 {
    let m = dmul(&dinv(&to.matrix()), &dmul(&adaptation(from.white, to.white), &from.matrix()));
    m.map(|row| row.map(|x| x as f32))
}

// ---------------------------------------------------------------------------------------------
// Fonctions de transfert

/// x^p pour x > 0 (0 sinon) : log2 puis exp2, un quart plus rapide que `powf`.
#[inline]
fn fpow(x: f32, p: f32) -> f32 {
    if x > 0.0 { (p * x.log2()).exp2() } else { 0.0 }
}

const LOG2_10: f32 = std::f32::consts::LOG2_10;
const LOG2_E: f32 = std::f32::consts::LOG2_E;

/// Courbe d'écran (BT.1886, gamma 2,4) avec un court pied linéaire sous 0,001 : la puissance
/// pure a une pente infinie au noir, qui amplifierait la moindre erreur de calcul. Symétrique
/// autour de zéro : une couleur hors gamut (composante négative) n'est ni perdue ni amplifiée.
const TOE: f32 = 0.001;
const TOE_Y: f32 = 0.056_234_13;
const TOE_SLOPE: f32 = TOE_Y / TOE;

fn display_encode(x: f32) -> f32 {
    let a = x.abs();
    (if a >= TOE { fpow(a, 1.0 / 2.4) } else { a * TOE_SLOPE }).copysign(x)
}

fn display_decode(y: f32) -> f32 {
    let a = y.abs();
    (if a >= TOE_Y { fpow(a, 2.4) } else { a / TOE_SLOPE }).copysign(y)
}

/// Puissance appliquée aux seules valeurs positives (le reste passe tel quel).
fn gpow(x: f32, p: f32) -> f32 {
    if x > 0.0 { fpow(x, p) } else { x }
}

/// Lumière linéaire → ACEScct.
pub fn lin_to_cct(x: f32) -> f32 {
    if x <= 0.007_812_5 { 10.540_237 * x + 0.072_905_53 } else { (f32::log2(x) + 9.72) / 17.52 }
}

/// ACEScct → lumière linéaire.
pub fn cct_to_lin(y: f32) -> f32 {
    if y <= 0.155_251_14 { (y - 0.072_905_53) / 10.540_237 } else { f32::exp2(y * 17.52 - 9.72).min(65504.0) }
}

/// Pivot du contraste par défaut : le gris 18 % en ACEScct.
pub const GREY_CCT: f32 = 0.413_588_4;

/// Gain appliqué au HLG décodé : le gris de référence (38 %) tombe sur 0,18.
const HLG_SCENE: f32 = 3.74;
/// Luminance PQ (cd/m²) qui devient 1,0 : le gris de référence (26 cd/m²) tombe vers 0,18.
const PQ_SCENE_NITS: f32 = 145.0;

/// Espace d'une source : primaires et courbe d'encodage.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ColorSpace {
    /// D'après le fichier (HDR repéré par FFmpeg), sinon Rec.709.
    #[default]
    Auto,
    Rec709,
    Srgb,
    Rec2020,
    Hlg,
    Pq,
    SLog3,
    VLog,
    LogC3,
    CanonLog3,
    DLog,
    NLog,
    AcesCct,
}

impl ColorSpace {
    pub const ALL: [ColorSpace; 13] = [
        ColorSpace::Auto,
        ColorSpace::Rec709,
        ColorSpace::Srgb,
        ColorSpace::Rec2020,
        ColorSpace::Hlg,
        ColorSpace::Pq,
        ColorSpace::SLog3,
        ColorSpace::VLog,
        ColorSpace::LogC3,
        ColorSpace::CanonLog3,
        ColorSpace::DLog,
        ColorSpace::NLog,
        ColorSpace::AcesCct,
    ];

    pub fn label(self) -> &'static str {
        match self {
            ColorSpace::Auto => "Automatique (d'après le fichier)",
            ColorSpace::Rec709 => "Rec.709 (vidéo standard)",
            ColorSpace::Srgb => "sRGB (images, captures d'écran)",
            ColorSpace::Rec2020 => "Rec.2020 SDR",
            ColorSpace::Hlg => "Rec.2020 HLG (HDR des téléphones)",
            ColorSpace::Pq => "Rec.2020 PQ (HDR10)",
            ColorSpace::SLog3 => "Sony S-Log3 / S-Gamut3.Cine",
            ColorSpace::VLog => "Panasonic V-Log / V-Gamut",
            ColorSpace::LogC3 => "ARRI LogC3 / Wide Gamut 3",
            ColorSpace::CanonLog3 => "Canon Log 3 / Cinema Gamut",
            ColorSpace::DLog => "DJI D-Log / D-Gamut",
            ColorSpace::NLog => "Nikon N-Log / Rec.2020",
            ColorSpace::AcesCct => "ACEScct",
        }
    }

    /// Nom court.
    pub fn short(self) -> &'static str {
        match self {
            ColorSpace::Auto => "Auto",
            ColorSpace::Rec709 => "Rec.709",
            ColorSpace::Srgb => "sRGB",
            ColorSpace::Rec2020 => "Rec.2020",
            ColorSpace::Hlg => "HLG",
            ColorSpace::Pq => "PQ",
            ColorSpace::SLog3 => "S-Log3",
            ColorSpace::VLog => "V-Log",
            ColorSpace::LogC3 => "LogC3",
            ColorSpace::CanonLog3 => "Canon Log 3",
            ColorSpace::DLog => "D-Log",
            ColorSpace::NLog => "N-Log",
            ColorSpace::AcesCct => "ACEScct",
        }
    }

    /// `Auto` remplacé par l'espace repéré dans le fichier (Rec.709 à défaut).
    pub fn resolve(self, detected: ColorSpace) -> ColorSpace {
        match (self, detected) {
            (ColorSpace::Auto, ColorSpace::Auto) => ColorSpace::Rec709,
            (ColorSpace::Auto, d) => d,
            (s, _) => s,
        }
    }

    /// Lumière « de scène » (log, HDR) : elle passe par le rendu filmique pour tenir sur un écran.
    pub fn is_scene_referred(self) -> bool {
        !matches!(self, ColorSpace::Auto | ColorSpace::Rec709 | ColorSpace::Srgb | ColorSpace::Rec2020)
    }

    /// Les formules du constructeur portent sur les valeurs de code 10 bits (noir vidéo à 64).
    fn code_domain(self) -> bool {
        matches!(self, ColorSpace::SLog3 | ColorSpace::VLog | ColorSpace::LogC3 | ColorSpace::NLog)
    }

    fn gamut(self) -> &'static Gamut {
        match self {
            ColorSpace::Auto | ColorSpace::Rec709 | ColorSpace::Srgb => &REC709,
            ColorSpace::Rec2020 | ColorSpace::Hlg | ColorSpace::Pq | ColorSpace::NLog => &REC2020,
            ColorSpace::SLog3 => &S_GAMUT3_CINE,
            ColorSpace::VLog => &V_GAMUT,
            ColorSpace::LogC3 => &AWG3,
            ColorSpace::CanonLog3 => &CINEMA_GAMUT,
            ColorSpace::DLog => &D_GAMUT,
            ColorSpace::AcesCct => &AP1,
        }
    }

    /// Signal décodé (0..1, noir à 0) → valeur attendue par la formule. `data_levels` : le
    /// fichier est lu tel quel (0..1023) alors que la caméra a écrit des niveaux vidéo (64..940).
    fn signal(self, v: f32, data_levels: bool) -> f32 {
        let code = if data_levels { v } else { (v * 876.0 + 64.0) / 1023.0 };
        if self.code_domain() { code } else { (code * 1023.0 - 64.0) / 876.0 }
    }

    /// Valeur de la formule → lumière linéaire (gris 18 % = 0,18 ; blanc diffus ≈ 1).
    pub fn decode(self, y: f32) -> f32 {
        match self {
            ColorSpace::Auto | ColorSpace::Rec709 | ColorSpace::Rec2020 => display_decode(y),
            ColorSpace::Srgb => {
                let a = y.abs();
                let l = if a <= 0.040_45 { a / 12.92 } else { fpow((a + 0.055) / 1.055, 2.4) };
                l.copysign(y)
            }
            ColorSpace::Hlg => {
                let (a, b, c) = (0.178_832_77, 0.284_668_92, 0.559_910_7);
                let y = y.max(0.0);
                let l = if y <= 0.5 { y * y / 3.0 } else { (f32::exp2((y - c) / a * LOG2_E) + b) / 12.0 };
                l * HLG_SCENE
            }
            ColorSpace::Pq => {
                let (m1, m2, c1, c2, c3) = (0.159_301_76, 78.843_75, 0.835_937_5, 18.851_563, 18.6875);
                let e = fpow(y, 1.0 / m2);
                let n = fpow((e - c1).max(0.0) / (c2 - c3 * e), 1.0 / m1) * 10000.0;
                n / PQ_SCENE_NITS
            }
            ColorSpace::SLog3 => {
                if y >= 171.210_3 / 1023.0 {
                    f32::exp2((y * 1023.0 - 420.0) / 261.5 * LOG2_10) * 0.19 - 0.01
                } else {
                    (y * 1023.0 - 95.0) * 0.01125 / (171.210_3 - 95.0)
                }
            }
            ColorSpace::VLog => {
                if y < 0.181 { (y - 0.125) / 5.6 } else { f32::exp2((y - 0.598_206) / 0.241_514 * LOG2_10) - 0.008_73 }
            }
            ColorSpace::LogC3 => {
                let (cut, a, b, c, d, e, f) = (0.010_591, 5.555_556, 0.052_272, 0.247_19, 0.385_537, 5.367_655, 0.092_809);
                if y > e * cut + f { (f32::exp2((y - d) / c * LOG2_10) - b) / a } else { (y - f) / e }
            }
            ColorSpace::CanonLog3 => {
                let x = if y < 0.040_761_62 {
                    -(f32::exp2((0.076_232_09 - y) / 0.428_899_1 * LOG2_10) - 1.0) / 14.983_25
                } else if y <= 0.105_357_1 {
                    (y - 0.073_059_36) / 2.306_981_5
                } else {
                    (f32::exp2((y - 0.069_886_63) / 0.428_899_1 * LOG2_10) - 1.0) / 14.983_25
                };
                x * 0.9
            }
            ColorSpace::DLog => {
                if y <= 0.14 { (y - 0.0929) / 6.025 } else { (f32::exp2((3.896_16 * y - 2.277_52) * LOG2_10) - 0.0108) / 0.9892 }
            }
            ColorSpace::NLog => {
                let (a, b, c, d) = (650.0 / 1023.0, 0.0075, 150.0 / 1023.0, 619.0 / 1023.0);
                if y < 452.0 / 1023.0 { (y / a).powi(3) - b } else { f32::exp2((y - d) / c * LOG2_E) }
            }
            ColorSpace::AcesCct => cct_to_lin(y),
        }
    }

    /// Lumière linéaire → valeur de la formule (inverse de [`ColorSpace::decode`]).
    pub fn encode(self, x: f32) -> f32 {
        match self {
            ColorSpace::Auto | ColorSpace::Rec709 | ColorSpace::Rec2020 => display_encode(x),
            ColorSpace::Srgb => {
                let a = x.abs();
                let v = if a <= 0.003_130_8 { a * 12.92 } else { 1.055 * a.powf(1.0 / 2.4) - 0.055 };
                v.copysign(x)
            }
            ColorSpace::Hlg => {
                let (a, b, c) = (0.178_832_77, 0.284_668_92, 0.559_910_7);
                let l = (x / HLG_SCENE).max(0.0);
                if l <= 1.0 / 12.0 { (3.0 * l).sqrt() } else { a * (12.0 * l - b).ln() + c }
            }
            ColorSpace::Pq => {
                let (m1, m2, c1, c2, c3) = (0.159_301_76, 78.843_75, 0.835_937_5, 18.851_563, 18.6875);
                let y = (x * PQ_SCENE_NITS / 10000.0).max(0.0).powf(m1);
                ((c1 + c2 * y) / (1.0 + c3 * y)).powf(m2)
            }
            ColorSpace::SLog3 => {
                if x >= 0.01125 {
                    (420.0 + ((x + 0.01) / 0.19).log10() * 261.5) / 1023.0
                } else {
                    (x * (171.210_3 - 95.0) / 0.01125 + 95.0) / 1023.0
                }
            }
            ColorSpace::VLog => {
                if x < 0.01 { 5.6 * x + 0.125 } else { 0.241_514 * (x + 0.008_73).log10() + 0.598_206 }
            }
            ColorSpace::LogC3 => {
                if x > 0.010_591 { 0.247_19 * (5.555_556 * x + 0.052_272).log10() + 0.385_537 } else { 5.367_655 * x + 0.092_809 }
            }
            ColorSpace::CanonLog3 => {
                let r = x / 0.9;
                if r < -0.014 {
                    -0.428_899_1 * (-r * 14.983_25 + 1.0).log10() + 0.076_232_09
                } else if r <= 0.014 {
                    2.306_981_5 * r + 0.073_059_36
                } else {
                    0.428_899_1 * (r * 14.983_25 + 1.0).log10() + 0.069_886_63
                }
            }
            ColorSpace::DLog => {
                if x <= 0.0078 { 6.025 * x + 0.0929 } else { (x * 0.9892 + 0.0108).log10() * 0.256_663 + 0.584_555 }
            }
            ColorSpace::NLog => {
                let (a, b, c, d) = (650.0 / 1023.0, 0.0075, 150.0 / 1023.0, 619.0 / 1023.0);
                if x < 0.328 { a * (x + b).cbrt() } else { c * x.ln() + d }
            }
            ColorSpace::AcesCct => lin_to_cct(x),
        }
    }
}

/// Rendu filmique (courbe ACES ajustée) : lumière de scène → lumière d'écran, hautes lumières
/// adoucies au lieu d'être coupées.
fn filmic(x: f32) -> f32 {
    let x = x * 0.6;
    if x <= 0.0 {
        return x * (0.03 / 0.14);
    }
    (x * (2.51 * x + 0.03)) / (x * (2.43 * x + 0.59) + 0.14)
}

fn luma709(c: [f32; 3]) -> f32 {
    0.2126 * c[0] + 0.7152 * c[1] + 0.0722 * c[2]
}

/// Teinte (0..1, rouge = 0, vert = ⅓, bleu = ⅔) et saturation (0..1) d'une couleur.
pub fn hue_sat(c: [f32; 3]) -> (f32, f32) {
    let [r, g, b] = c;
    let (mx, mn) = (r.max(g).max(b), r.min(g).min(b));
    let d = mx - mn;
    let s = if mx > 1e-6 { (d / mx).clamp(0.0, 1.0) } else { 0.0 };
    if d <= 1e-9 {
        return (0.0, s);
    }
    let h = if mx == r {
        ((g - b) / d).rem_euclid(6.0)
    } else if mx == g {
        (b - r) / d + 2.0
    } else {
        (r - g) / d + 4.0
    };
    (h / 6.0, s)
}

fn mix3(a: [f32; 3], b: [f32; 3], t: f32) -> [f32; 3] {
    [a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t, a[2] + (b[2] - a[2]) * t]
}

// ---------------------------------------------------------------------------------------------
// Réglages enregistrés dans le projet

/// Une roue : décalage de couleur (disque, orientation du vecteurscope) et niveau général.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Wheel {
    /// Axe bleu − luminance (vers la droite).
    pub x: f32,
    /// Axe rouge − luminance (vers le haut).
    pub y: f32,
    /// Niveau général (−1..1).
    pub master: f32,
}

impl Lerp for Wheel {
    fn lerp(a: Wheel, b: Wheel, t: f64) -> Wheel {
        let t = t as f32;
        Wheel { x: a.x + (b.x - a.x) * t, y: a.y + (b.y - a.y) * t, master: a.master + (b.master - a.master) * t }
    }
}

impl Wheel {
    pub const ZERO: Wheel = Wheel { x: 0.0, y: 0.0, master: 0.0 };

    pub fn is_zero(&self) -> bool {
        *self == Wheel::ZERO
    }

    /// Décalage RVB de luminance nulle dans la direction du disque (rouge en haut à gauche,
    /// bleu à droite, vert en bas à gauche, comme sur le vecteurscope).
    pub fn chroma(&self) -> [f32; 3] {
        let (cb, cr) = (self.x, self.y);
        [1.5748 * cr, -0.187_324 * cb - 0.468_124 * cr, 1.8556 * cb]
    }

    /// Valeur par canal : `master × m + chroma × k`.
    fn rgb(&self, m: f32, k: f32) -> [f32; 3] {
        self.chroma().map(|c| self.master * m + c * k)
    }
}

/// Rendu des sources « scène » (log, HDR).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Rendering {
    /// Filmique pour les sources log et HDR, aucun pour la vidéo standard.
    #[default]
    Auto,
    Filmic,
    None,
}

impl Rendering {
    pub const ALL: [Rendering; 3] = [Rendering::Auto, Rendering::Filmic, Rendering::None];

    pub fn label(self) -> &'static str {
        match self {
            Rendering::Auto => "Automatique",
            Rendering::Filmic => "Filmique (hautes lumières adoucies)",
            Rendering::None => "Aucun (linéaire)",
        }
    }
}

/// Place de la LUT dans la chaîne.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LutStage {
    /// Sur l'image source, avant tout (LUT de caméra : log → Rec.709).
    Source,
    /// Sur l'image étalonnée (look créatif).
    #[default]
    Output,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct LutRef {
    /// Chemin du fichier `.cube` (relatif au projet si possible).
    pub path: String,
    pub intensity: Envelope<f32>,
    #[serde(default)]
    pub stage: LutStage,
}

/// Courbes : points `[x, y]` dans 0..1. Une liste vide = courbe neutre.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Curves {
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub master: Vec<[f32; 2]>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub red: Vec<[f32; 2]>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub green: Vec<[f32; 2]>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub blue: Vec<[f32; 2]>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub hue_hue: Vec<[f32; 2]>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub hue_sat: Vec<[f32; 2]>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub hue_lum: Vec<[f32; 2]>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub lum_sat: Vec<[f32; 2]>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub sat_sat: Vec<[f32; 2]>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CurveKind {
    Master,
    Red,
    Green,
    Blue,
    HueHue,
    HueSat,
    HueLum,
    LumSat,
    SatSat,
}

impl CurveKind {
    pub const ALL: [CurveKind; 9] =
        [CurveKind::Master, CurveKind::Red, CurveKind::Green, CurveKind::Blue, CurveKind::HueHue, CurveKind::HueSat, CurveKind::HueLum, CurveKind::LumSat, CurveKind::SatSat];

    pub fn label(self) -> &'static str {
        match self {
            CurveKind::Master => "Luminance",
            CurveKind::Red => "Rouge",
            CurveKind::Green => "Vert",
            CurveKind::Blue => "Bleu",
            CurveKind::HueHue => "Teinte / Teinte",
            CurveKind::HueSat => "Teinte / Saturation",
            CurveKind::HueLum => "Teinte / Luminance",
            CurveKind::LumSat => "Luminance / Saturation",
            CurveKind::SatSat => "Saturation / Saturation",
        }
    }

    /// Courbe de tonalité (diagonale par défaut) plutôt que de valeur (plate à ½).
    pub fn is_tone(self) -> bool {
        matches!(self, CurveKind::Master | CurveKind::Red | CurveKind::Green | CurveKind::Blue)
    }

    /// L'axe horizontal est une teinte (la courbe boucle).
    pub fn is_hue(self) -> bool {
        matches!(self, CurveKind::HueHue | CurveKind::HueSat | CurveKind::HueLum)
    }

    pub fn points(self, c: &Curves) -> &Vec<[f32; 2]> {
        match self {
            CurveKind::Master => &c.master,
            CurveKind::Red => &c.red,
            CurveKind::Green => &c.green,
            CurveKind::Blue => &c.blue,
            CurveKind::HueHue => &c.hue_hue,
            CurveKind::HueSat => &c.hue_sat,
            CurveKind::HueLum => &c.hue_lum,
            CurveKind::LumSat => &c.lum_sat,
            CurveKind::SatSat => &c.sat_sat,
        }
    }

    pub fn points_mut(self, c: &mut Curves) -> &mut Vec<[f32; 2]> {
        match self {
            CurveKind::Master => &mut c.master,
            CurveKind::Red => &mut c.red,
            CurveKind::Green => &mut c.green,
            CurveKind::Blue => &mut c.blue,
            CurveKind::HueHue => &mut c.hue_hue,
            CurveKind::HueSat => &mut c.hue_sat,
            CurveKind::HueLum => &mut c.hue_lum,
            CurveKind::LumSat => &mut c.lum_sat,
            CurveKind::SatSat => &mut c.sat_sat,
        }
    }

    /// Fonction lisse passant par les points (`None` : courbe neutre).
    pub fn spline(self, points: &[[f32; 2]]) -> Option<Spline> {
        if self.is_tone() { Spline::tone(points) } else { Spline::value(points, self.is_hue()) }
    }
}

/// Étalonnage d'un événement, d'une piste ou de la sortie. Les réglages numériques et les roues
/// s'animent par images clés ; les courbes et la LUT ne s'animent pas (sauf l'intensité).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Grade {
    pub enabled: bool,
    pub input: ColorSpace,
    /// Fichier lu en niveaux « données » alors que la caméra a écrit des niveaux vidéo.
    pub data_levels: bool,
    pub rendering: Rendering,
    /// Mélange avec l'image d'origine (0..1).
    pub intensity: Envelope<f32>,
    /// Diaphs.
    pub exposure: Envelope<f32>,
    pub temperature: Envelope<f32>,
    pub tint: Envelope<f32>,
    pub contrast: Envelope<f32>,
    pub pivot: Envelope<f32>,
    pub saturation: Envelope<f32>,
    pub vibrance: Envelope<f32>,
    pub lift: Envelope<Wheel>,
    pub gamma: Envelope<Wheel>,
    pub gain: Envelope<Wheel>,
    pub offset: Envelope<Wheel>,
    pub shadows: Envelope<Wheel>,
    pub midtones: Envelope<Wheel>,
    pub highlights: Envelope<Wheel>,
    /// Limites (ACEScct) entre ombres et tons moyens, et entre tons moyens et hautes lumières.
    pub low_range: f32,
    pub high_range: f32,
    pub curves: Curves,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lut: Option<LutRef>,
    /// Couches de correction, appliquées après la correction primaire, de haut en bas.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub layers: Vec<Layer>,
}

impl Default for Grade {
    fn default() -> Grade {
        let c = Envelope::constant;
        let w = || Envelope::constant(Wheel::ZERO);
        Grade {
            enabled: true,
            input: ColorSpace::Auto,
            data_levels: false,
            rendering: Rendering::Auto,
            intensity: c(1.0),
            exposure: c(0.0),
            temperature: c(0.0),
            tint: c(0.0),
            contrast: c(1.0),
            pivot: c(GREY_CCT),
            saturation: c(1.0),
            vibrance: c(0.0),
            lift: w(),
            gamma: w(),
            gain: w(),
            offset: w(),
            shadows: w(),
            midtones: w(),
            highlights: w(),
            low_range: 0.33,
            high_range: 0.55,
            curves: Curves::default(),
            lut: None,
            layers: Vec::new(),
        }
    }
}

macro_rules! each_envelope {
    ($m:ident) => {
        $m!(intensity, exposure, temperature, tint, contrast, pivot, saturation, vibrance, lift, gamma, gain, offset, shadows, midtones, highlights)
    };
}

impl Grade {
    /// Seulement l'interprétation de la source (comparaison avant / après).
    pub fn input_only(&self) -> Grade {
        Grade { input: self.input, data_levels: self.data_levels, rendering: self.rendering, ..Grade::default() }
    }

    /// Aucun réglage (l'interprétation de la source mise à part).
    pub fn is_neutral(&self) -> bool {
        Grade { layers: Vec::new(), ..self.clone() } == self.input_only() && self.layers.iter().all(Layer::is_neutral)
    }

    /// Les enveloppes décalées de `dt` (début d'événement rogné).
    pub fn shifted(&self, dt: Time) -> Grade {
        let mut g = self.clone();
        macro_rules! shift {
            ($($f:ident),*) => { $( g.$f = self.$f.shifted(dt); )* };
        }
        each_envelope!(shift);
        if let Some(l) = &mut g.lut {
            l.intensity = l.intensity.shifted(dt);
        }
        g.layers = self.layers.iter().map(|l| l.shifted(dt)).collect();
        g
    }

    /// Coupe à l'instant local `at` (événement coupé en deux).
    pub fn split_at(&self, at: Time) -> (Grade, Grade) {
        let (mut l, mut r) = (self.clone(), self.clone());
        macro_rules! split {
            ($($f:ident),*) => { $( let (a, b) = self.$f.split_at(at); l.$f = a; r.$f = b; )* };
        }
        each_envelope!(split);
        if let (Some(a), Some(b), Some(s)) = (&mut l.lut, &mut r.lut, &self.lut) {
            let (x, y) = s.intensity.split_at(at);
            a.intensity = x;
            b.intensity = y;
        }
        (l.layers, r.layers) = self.layers.iter().map(|x| x.split_at(at)).unzip();
        (l, r)
    }

    /// Réglages animés (au moins une enveloppe à plusieurs clés).
    pub fn is_animated(&self) -> bool {
        let mut any = false;
        macro_rules! anim {
            ($($f:ident),*) => { $( any |= !self.$f.is_constant(); )* };
        }
        each_envelope!(anim);
        any || self.lut.as_ref().is_some_and(|l| !l.intensity.is_constant()) || self.layers.iter().any(Layer::is_animated)
    }
}

/// Température et teinte qui rendent neutre une couleur linéaire (avant balance des blancs).
pub fn neutralize(lin: [f32; 3]) -> Option<(f32, f32)> {
    if lin.iter().any(|v| *v <= 1e-6 || !v.is_finite()) {
        return None;
    }
    let [r, g, b] = lin.map(f32::log2);
    Some((b - r, (2.0 * g - r - b) / 1.5))
}

/// Gains (log2) de la balance des blancs : température chaude = rouge ↑ bleu ↓, teinte
/// positive = magenta (vert ↓).
fn white_balance(temperature: f32, tint: f32) -> [f32; 3] {
    [0.5 * temperature + 0.25 * tint, -0.5 * tint, -0.5 * temperature + 0.25 * tint]
}

// ---------------------------------------------------------------------------------------------
// Courbes lisses

/// Courbe d'Hermite cubique monotone par morceaux (Fritsch-Carlson) : elle passe par les points
/// sans dépasser entre eux.
#[derive(Clone, Debug, PartialEq)]
pub struct Spline {
    xs: Vec<f32>,
    ys: Vec<f32>,
    ms: Vec<f32>,
    /// Hors des points : prolongée en ligne droite (tonalité) ou à plat (valeur).
    extend: bool,
    periodic: bool,
}

impl Spline {
    fn build(mut pts: Vec<[f32; 2]>, extend: bool, periodic: bool) -> Option<Spline> {
        pts.retain(|p| p[0].is_finite() && p[1].is_finite());
        pts.sort_by(|a, b| a[0].total_cmp(&b[0]));
        pts.dedup_by(|b, a| (b[0] - a[0]).abs() < 1e-5);
        if pts.len() < 2 {
            return None;
        }
        let xs: Vec<f32> = pts.iter().map(|p| p[0]).collect();
        let ys: Vec<f32> = pts.iter().map(|p| p[1]).collect();
        let n = xs.len();
        let d: Vec<f32> = (0..n - 1).map(|k| (ys[k + 1] - ys[k]) / (xs[k + 1] - xs[k])).collect();
        let mut ms = vec![0.0; n];
        ms[0] = d[0];
        ms[n - 1] = d[n - 2];
        for k in 1..n - 1 {
            ms[k] = if d[k - 1] * d[k] <= 0.0 { 0.0 } else { (d[k - 1] + d[k]) / 2.0 };
        }
        for k in 0..n - 1 {
            if d[k] == 0.0 {
                ms[k] = 0.0;
                ms[k + 1] = 0.0;
                continue;
            }
            let (a, b) = (ms[k] / d[k], ms[k + 1] / d[k]);
            let s = a * a + b * b;
            if s > 9.0 {
                let t = 3.0 / s.sqrt();
                ms[k] = t * a * d[k];
                ms[k + 1] = t * b * d[k];
            }
        }
        Some(Spline { xs, ys, ms, extend, periodic })
    }

    /// Courbe de tonalité : neutre sans au moins deux points, prolongée en ligne droite.
    pub fn tone(points: &[[f32; 2]]) -> Option<Spline> {
        let s = Spline::build(points.to_vec(), true, false)?;
        let identity = s.xs.iter().zip(&s.ys).all(|(x, y)| (x - y).abs() < 1e-6);
        (!identity).then_some(s)
    }

    /// Courbe de valeur (½ = neutre), éventuellement circulaire (teinte).
    pub fn value(points: &[[f32; 2]], periodic: bool) -> Option<Spline> {
        if points.iter().all(|p| (p[1] - 0.5).abs() < 1e-6) {
            return None;
        }
        match points {
            [] => None,
            [p] => Spline::build(vec![[0.0, p[1]], [1.0, p[1]]], false, false),
            _ if periodic => {
                // Points recopiés de part et d'autre : la courbe se referme sans cassure.
                let mut ext: Vec<[f32; 2]> = Vec::with_capacity(points.len() * 3);
                for shift in [-1.0, 0.0, 1.0] {
                    ext.extend(points.iter().map(|p| [p[0].rem_euclid(1.0) + shift, p[1]]));
                }
                Spline::build(ext, false, true)
            }
            _ => Spline::build(points.to_vec(), false, false),
        }
    }

    pub fn eval(&self, x: f32) -> f32 {
        let x = if self.periodic { x.rem_euclid(1.0) } else { x };
        let n = self.xs.len();
        if x <= self.xs[0] {
            return if self.extend { self.ys[0] + (x - self.xs[0]) * self.ms[0] } else { self.ys[0] };
        }
        if x >= self.xs[n - 1] {
            return if self.extend { self.ys[n - 1] + (x - self.xs[n - 1]) * self.ms[n - 1] } else { self.ys[n - 1] };
        }
        let k = self.xs.partition_point(|v| *v <= x).saturating_sub(1).min(n - 2);
        let h = self.xs[k + 1] - self.xs[k];
        let t = (x - self.xs[k]) / h;
        let (t2, t3) = (t * t, t * t * t);
        (2.0 * t3 - 3.0 * t2 + 1.0) * self.ys[k] + (t3 - 2.0 * t2 + t) * h * self.ms[k] + (-2.0 * t3 + 3.0 * t2) * self.ys[k + 1] + (t3 - t2) * h * self.ms[k + 1]
    }
}

// ---------------------------------------------------------------------------------------------
// LUT

/// LUT 1D ou 3D (format `.cube` d'Adobe / Resolve).
#[derive(Clone, Debug, PartialEq)]
pub struct Lut {
    pub title: String,
    pub size: usize,
    pub three_d: bool,
    pub min: [f32; 3],
    pub max: [f32; 3],
    /// 3D : rouge le plus rapide, puis vert, puis bleu.
    pub data: Vec<[f32; 3]>,
}

fn triple(words: &[&str]) -> Option<[f32; 3]> {
    match words {
        [a, b, c, ..] => Some([a.parse().ok()?, b.parse().ok()?, c.parse().ok()?]),
        _ => None,
    }
}

impl Lut {
    pub fn parse_cube(text: &str) -> Result<Lut, String> {
        let (mut title, mut size, mut three_d) = (String::new(), None, true);
        let (mut min, mut max) = ([0.0f32; 3], [1.0f32; 3]);
        let mut data = Vec::new();
        for (n, line) in text.lines().enumerate() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let words: Vec<&str> = line.split_whitespace().collect();
            let bad = || format!("ligne {} illisible : « {line} »", n + 1);
            match words[0] {
                "TITLE" => title = line[5..].trim().trim_matches('"').to_owned(),
                "LUT_3D_SIZE" | "LUT_1D_SIZE" => {
                    size = Some(words.get(1).and_then(|s| s.parse::<usize>().ok()).ok_or_else(bad)?);
                    three_d = words[0] == "LUT_3D_SIZE";
                }
                "DOMAIN_MIN" => min = triple(&words[1..]).ok_or_else(bad)?,
                "DOMAIN_MAX" => max = triple(&words[1..]).ok_or_else(bad)?,
                "LUT_1D_INPUT_RANGE" | "LUT_3D_INPUT_RANGE" => {
                    let lo: f32 = words.get(1).and_then(|s| s.parse().ok()).ok_or_else(bad)?;
                    let hi: f32 = words.get(2).and_then(|s| s.parse().ok()).ok_or_else(bad)?;
                    (min, max) = ([lo; 3], [hi; 3]);
                }
                w if w.starts_with(|c: char| c.is_ascii_digit() || matches!(c, '-' | '+' | '.')) => data.push(triple(&words).ok_or_else(bad)?),
                _ => {} // mot-clé inconnu : ignoré, comme le font les autres logiciels
            }
        }
        let size = size.ok_or("LUT_3D_SIZE ou LUT_1D_SIZE manquant")?;
        if !(2..=256).contains(&size) {
            return Err(format!("taille de LUT invalide : {size}"));
        }
        let expected = if three_d { size * size * size } else { size };
        if data.len() != expected {
            return Err(format!("{} valeurs au lieu de {expected}", data.len()));
        }
        if (0..3).any(|i| max[i] <= min[i]) {
            return Err("domaine de la LUT invalide".into());
        }
        Ok(Lut { title, size, three_d, min, max, data })
    }

    /// Texte `.cube`.
    pub fn to_cube(&self) -> String {
        let mut s = String::new();
        if !self.title.is_empty() {
            s.push_str(&format!("TITLE \"{}\"\n", self.title.replace('"', "'")));
        }
        s.push_str(&format!("# Créée par Rustyveg\n{} {}\n", if self.three_d { "LUT_3D_SIZE" } else { "LUT_1D_SIZE" }, self.size));
        if self.min != [0.0; 3] || self.max != [1.0; 3] {
            s.push_str(&format!("DOMAIN_MIN {} {} {}\nDOMAIN_MAX {} {} {}\n", self.min[0], self.min[1], self.min[2], self.max[0], self.max[1], self.max[2]));
        }
        for c in &self.data {
            s.push_str(&format!("{:.6} {:.6} {:.6}\n", c[0], c[1], c[2]));
        }
        s
    }

    /// Couleur transformée (entrée ramenée au domaine de la LUT).
    pub fn apply(&self, c: [f32; 3]) -> [f32; 3] {
        let n = self.size;
        let s = (n - 1) as f32;
        let u: [f32; 3] = [0, 1, 2].map(|i| ((c[i] - self.min[i]) / (self.max[i] - self.min[i])).clamp(0.0, 1.0) * s);
        if !self.three_d {
            return [0, 1, 2].map(|i| {
                let k = (u[i] as usize).min(n - 2);
                let f = u[i] - k as f32;
                self.data[k][i] + (self.data[k + 1][i] - self.data[k][i]) * f
            });
        }
        let ix = u.map(|v| (v as usize).min(n - 2));
        let [fr, fg, fb] = [u[0] - ix[0] as f32, u[1] - ix[1] as f32, u[2] - ix[2] as f32];
        let at = |dr: usize, dg: usize, db: usize| self.data[(ix[0] + dr) + (ix[1] + dg) * n + (ix[2] + db) * n * n];
        let (c000, c111) = (at(0, 0, 0), at(1, 1, 1));
        // Interpolation tétraédrique : 4 sommets du cube, selon l'ordre des fractions.
        let (a, b, cc, wa, wb, wc) = if fr > fg {
            if fg > fb {
                (at(1, 0, 0), at(1, 1, 0), c111, fr, fg, fb)
            } else if fr > fb {
                (at(1, 0, 0), at(1, 0, 1), c111, fr, fb, fg)
            } else {
                (at(0, 0, 1), at(1, 0, 1), c111, fb, fr, fg)
            }
        } else if fb > fg {
            (at(0, 0, 1), at(0, 1, 1), c111, fb, fg, fr)
        } else if fb > fr {
            (at(0, 1, 0), at(0, 1, 1), c111, fg, fb, fr)
        } else {
            (at(0, 1, 0), at(1, 1, 0), c111, fg, fr, fb)
        };
        [0, 1, 2].map(|i| c000[i] + wa * (a[i] - c000[i]) + wb * (b[i] - a[i]) + wc * (cc[i] - b[i]))
    }
}

/// LUT lues sur le disque (chemin, date de modification, résultat).
type LutFile = (PathBuf, Option<SystemTime>, Result<Arc<Lut>, String>);
static FILES: Mutex<Vec<LutFile>> = Mutex::new(Vec::new());

/// Lit un fichier `.cube` (gardé en mémoire tant qu'il ne change pas sur le disque).
pub fn load_cube(path: &Path) -> Result<Arc<Lut>, String> {
    let modified = std::fs::metadata(path).and_then(|m| m.modified()).ok();
    let mut files = FILES.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((_, m, r)) = files.iter().find(|(p, _, _)| p == path) {
        if *m == modified {
            return r.clone();
        }
    }
    let r = std::fs::read_to_string(path).map_err(|e| format!("{} : {e}", path.display())).and_then(|t| Lut::parse_cube(&t)).map(Arc::new);
    files.retain(|(p, _, _)| p != path);
    files.push((path.to_owned(), modified, r.clone()));
    if files.len() > 16 {
        drop(files.remove(0));
    }
    r
}

// ---------------------------------------------------------------------------------------------
// Évaluation

struct ColorStage {
    hue_hue: Option<Spline>,
    hue_sat: Option<Spline>,
    hue_lum: Option<Spline>,
    lum_sat: Option<Spline>,
    sat_sat: Option<Spline>,
    saturation: f32,
    vibrance: f32,
}

impl ColorStage {
    fn apply(&self, c: [f32; 3]) -> [f32; 3] {
        let y = luma709(c);
        let (mut cb, mut cr) = ((c[2] - y) / 1.8556, (c[0] - y) / 1.5748);
        let (h, s) = hue_sat(c);
        let mut k = self.saturation * (1.0 + self.vibrance * (1.0 - s));
        if let Some(sp) = &self.hue_sat {
            k *= 2.0 * sp.eval(h).clamp(0.0, 1.0);
        }
        if let Some(sp) = &self.lum_sat {
            k *= 2.0 * sp.eval(y.clamp(0.0, 1.0)).clamp(0.0, 1.0);
        }
        if let Some(sp) = &self.sat_sat {
            k *= 2.0 * sp.eval(s).clamp(0.0, 1.0);
        }
        let mut yy = y;
        if let Some(sp) = &self.hue_lum {
            // Les gris ne bougent pas : l'effet suit la saturation.
            yy *= f32::exp2(2.0 * (sp.eval(h).clamp(0.0, 1.0) - 0.5) * s);
        }
        if let Some(sp) = &self.hue_hue {
            let a = (sp.eval(h).clamp(0.0, 1.0) - 0.5) * std::f32::consts::TAU;
            let (sn, cs) = a.sin_cos();
            (cb, cr) = (cb * cs - cr * sn, cb * sn + cr * cs);
        }
        cb *= k;
        cr *= k;
        let r = yy + 1.5748 * cr;
        let b = yy + 1.8556 * cb;
        [r, (yy - 0.2126 * r - 0.0722 * b) / 0.7152, b]
    }
}

/// Roues log en ACEScct : ombres, tons moyens, hautes lumières, plages basse et haute.
type LogWheels = ([f32; 3], [f32; 3], [f32; 3], f32, f32);

/// Étalonnage évalué à un instant : prêt à traiter des pixels.
pub struct GradeOp {
    input: ColorSpace,
    data_levels: bool,
    to_ap1: M3,
    to_709: M3,
    /// Étapes 2 à 5 (sautées pour une source Rec.709 sans réglage de scène).
    scene: bool,
    lin_gain: [f32; 3],
    cct: bool,
    offset: [f32; 3],
    contrast: f32,
    pivot: f32,
    log_wheels: Option<LogWheels>,
    filmic: bool,
    /// Lift, gain, 1 / gamma.
    lgg: Option<([f32; 3], [f32; 3], [f32; 3])>,
    tone: Option<[Option<Spline>; 4]>,
    color: Option<ColorStage>,
    lut: Option<(Arc<Lut>, f32, LutStage)>,
    mix: f32,
    /// La correction primaire ne change rien.
    base_identity: bool,
    layers: Vec<LayerOp>,
    identity: bool,
}

impl GradeOp {
    /// `detected` : espace repéré dans le fichier source ; `lut` : la LUT de `g.lut`, déjà lue.
    pub fn new(g: &Grade, t: Time, detected: ColorSpace, lut: Option<Arc<Lut>>) -> GradeOp {
        let input = g.input.resolve(detected);
        let e = g.exposure.value_at(t);
        let wb = white_balance(g.temperature.value_at(t), g.tint.value_at(t));
        let lin_gain = wb.map(|w| (w + e).exp2());
        let offset = g.offset.value_at(t).rgb(0.1, 0.05);
        let contrast = g.contrast.value_at(t).max(0.0);
        let pivot = g.pivot.value_at(t);
        let (sh, mi, hi) = (g.shadows.value_at(t), g.midtones.value_at(t), g.highlights.value_at(t));
        let log_wheels = (!(sh.is_zero() && mi.is_zero() && hi.is_zero())).then(|| (sh.rgb(0.1, 0.05), mi.rgb(0.1, 0.05), hi.rgb(0.1, 0.05), g.low_range, g.high_range.max(g.low_range + 0.01)));
        let filmic = match g.rendering {
            Rendering::Auto => input.is_scene_referred(),
            Rendering::Filmic => true,
            Rendering::None => false,
        };
        let cct = offset != [0.0; 3] || contrast != 1.0 || log_wheels.is_some();
        let scene = input != ColorSpace::Rec709 || lin_gain != [1.0; 3] || cct || filmic;
        let (lift, gamma, gain) = (g.lift.value_at(t), g.gamma.value_at(t), g.gain.value_at(t));
        let lgg = (!(lift.is_zero() && gamma.is_zero() && gain.is_zero())).then(|| {
            (lift.rgb(0.5, 0.1), gain.rgb(1.0, 0.25).map(f32::exp2), gamma.rgb(1.0, 0.25).map(|v| (-v).exp2()))
        });
        let cv = &g.curves;
        let tone = [CurveKind::Master, CurveKind::Red, CurveKind::Green, CurveKind::Blue].map(|k| k.spline(k.points(cv)));
        let tone = tone.iter().any(Option::is_some).then_some(tone);
        let color = ColorStage {
            hue_hue: CurveKind::HueHue.spline(&cv.hue_hue),
            hue_sat: CurveKind::HueSat.spline(&cv.hue_sat),
            hue_lum: CurveKind::HueLum.spline(&cv.hue_lum),
            lum_sat: CurveKind::LumSat.spline(&cv.lum_sat),
            sat_sat: CurveKind::SatSat.spline(&cv.sat_sat),
            saturation: g.saturation.value_at(t).max(0.0),
            vibrance: g.vibrance.value_at(t),
        };
        let active = color.saturation != 1.0
            || color.vibrance != 0.0
            || [&color.hue_hue, &color.hue_sat, &color.hue_lum, &color.lum_sat, &color.sat_sat].iter().any(|s| s.is_some());
        let color = active.then_some(color);
        let lut = g.lut.as_ref().zip(lut).map(|(r, l)| (l, r.intensity.value_at(t).clamp(0.0, 1.0), r.stage)).filter(|(_, k, _)| *k > 0.0);
        let mix = g.intensity.value_at(t).clamp(0.0, 1.0);
        let base_identity = !scene && lgg.is_none() && tone.is_none() && color.is_none() && lut.is_none();
        let layers: Vec<LayerOp> = g.layers.iter().enumerate().filter_map(|(i, l)| LayerOp::new(l, i, t)).collect();
        let identity = mix == 0.0 || (base_identity && layers.iter().all(LayerOp::is_noop));
        GradeOp {
            input,
            data_levels: g.data_levels,
            to_ap1: conversion(input.gamut(), &AP1),
            to_709: conversion(&AP1, &REC709),
            scene,
            lin_gain,
            cct,
            offset,
            contrast,
            pivot,
            log_wheels,
            filmic,
            lgg,
            tone,
            color,
            lut,
            mix,
            base_identity,
            layers,
            identity,
        }
    }

    /// Ne change aucun pixel.
    pub fn is_identity(&self) -> bool {
        self.identity
    }

    /// Espace d'entrée effectif.
    pub fn input(&self) -> ColorSpace {
        self.input
    }

    /// Lumière linéaire (AP1) d'une couleur source, avant exposition et balance des blancs.
    pub fn input_linear(&self, src: [f32; 3]) -> [f32; 3] {
        let mut c = src;
        if let Some((lut, k, LutStage::Source)) = &self.lut {
            c = mix3(c, lut.apply(c), *k);
        }
        mul3(&self.to_ap1, c.map(|v| self.input.decode(self.input.signal(v, self.data_levels))))
    }

    /// Couleur droite source → couleur étalonnée par la correction primaire (les couches, qui
    /// dépendent de la place du pixel et de ses voisins, n'y sont pas).
    pub fn pixel(&self, src: [f32; 3]) -> [f32; 3] {
        if self.mix == 0.0 || self.base_identity {
            return src;
        }
        let c = self.base(src);
        if self.mix < 1.0 { mix3(src, c, self.mix) } else { c }
    }

    /// Correction primaire, sans le mélange de l'intensité.
    fn base(&self, src: [f32; 3]) -> [f32; 3] {
        let mut c = src;
        if self.scene {
            let mut lin = self.input_linear(src);
            for (v, g) in lin.iter_mut().zip(self.lin_gain) {
                *v *= g;
            }
            if self.cct {
                let mut x = lin.map(lin_to_cct);
                for (v, o) in x.iter_mut().zip(self.offset) {
                    *v = (*v + o - self.pivot) * self.contrast + self.pivot;
                }
                if let Some((s, m, h, lo, hi)) = &self.log_wheels {
                    let l = 0.272_228_7 * x[0] + 0.674_081_8 * x[1] + 0.053_689_5 * x[2];
                    let ws = 1.0 - smoothstep(lo - 0.08, lo + 0.08, l);
                    let wh = smoothstep(hi - 0.08, hi + 0.08, l);
                    let wm = (1.0 - ws - wh).max(0.0);
                    for i in 0..3 {
                        x[i] += ws * s[i] + wm * m[i] + wh * h[i];
                    }
                }
                lin = x.map(cct_to_lin);
            }
            if self.filmic {
                lin = lin.map(filmic);
            }
            c = mul3(&self.to_709, lin).map(display_encode);
        } else if let Some((lut, k, LutStage::Source)) = &self.lut {
            c = mix3(c, lut.apply(c), *k);
        }
        if let Some((lift, gain, inv_gamma)) = &self.lgg {
            for i in 0..3 {
                c[i] = gpow((c[i] + lift[i] * (1.0 - c[i])) * gain[i], inv_gamma[i]);
            }
        }
        if let Some([master, r, g, b]) = &self.tone {
            for (i, ch) in [r, g, b].into_iter().enumerate() {
                let mut v = c[i];
                if let Some(m) = master {
                    v = m.eval(v);
                }
                if let Some(s) = ch {
                    v = s.eval(v);
                }
                c[i] = v;
            }
        }
        if let Some(cs) = &self.color {
            c = cs.apply(c);
        }
        if let Some((lut, k, LutStage::Output)) = &self.lut {
            c = mix3(c, lut.apply(c), *k);
        }
        c
    }

    /// Couleur source qui donne `out` (inversion numérique) ; `None` si l'étalonnage écrase
    /// l'information (saturation nulle…).
    pub fn invert(&self, out: [f32; 3]) -> Option<[f32; 3]> {
        let mut x = out.map(|v| v.clamp(0.0, 1.0));
        for _ in 0..30 {
            let f = self.pixel(x);
            let r = [f[0] - out[0], f[1] - out[1], f[2] - out[2]];
            if r.iter().all(|v| v.abs() < 1e-5) {
                return Some(x);
            }
            let h = 1e-3;
            let mut j = [[0.0f64; 3]; 3];
            for k in 0..3 {
                let mut xk = x;
                xk[k] += h;
                let fk = self.pixel(xk);
                for i in 0..3 {
                    j[i][k] = ((fk[i] - f[i]) / h) as f64;
                }
            }
            if det(&j).abs() < 1e-9 {
                return None;
            }
            let dx = dmulv(&dinv(&j), r.map(|v| v as f64));
            for k in 0..3 {
                x[k] = (x[k] - dx[k] as f32).clamp(-0.5, 1.5);
            }
        }
        let f = self.pixel(x);
        (0..3).all(|i| (f[i] - out[i]).abs() < 2e-3).then_some(x)
    }

    /// LUT 3D de la correction primaire (`size`³ points sur 0..1).
    pub fn bake(&self, size: usize) -> Lut {
        let s = (size - 1) as f32;
        let mut data = Vec::with_capacity(size * size * size);
        for b in 0..size {
            for g in 0..size {
                for r in 0..size {
                    data.push(self.pixel([r as f32 / s, g as f32 / s, b as f32 / s]));
                }
            }
        }
        Lut { title: String::new(), size, three_d: true, min: [0.0; 3], max: [1.0; 3], data }
    }

    /// Étalonne une image (alpha prémultiplié conservé) ; une grande image est partagée entre
    /// les cœurs.
    pub fn apply(&self, frame: &mut Frame) {
        self.apply_with(frame, None);
    }

    /// Comme [`GradeOp::apply`] ; avec `view`, montre le masque d'une couche (ou l'image qui y
    /// entre) au lieu du résultat.
    pub fn apply_with(&self, frame: &mut Frame, view: Option<MaskView>) {
        let view = view.filter(|v| self.layers.iter().any(|l| l.index == v.layer));
        if self.identity && view.is_none() {
            return;
        }
        if view.is_some() || !self.layers.iter().all(LayerOp::is_noop) {
            self.apply_layered(frame, view);
            return;
        }
        let work = |chunk: &mut [Rgba]| {
            for p in chunk {
                if p.a > 1e-6 {
                    *p = Rgba::from_straight(self.pixel(p.straight()), p.a);
                }
            }
        };
        let pixels = frame.pixels_mut();
        let threads = if pixels.len() >= 150_000 { std::thread::available_parallelism().map_or(1, |n| n.get()).min(16) } else { 1 };
        if threads <= 1 {
            work(pixels);
            return;
        }
        let size = pixels.len().div_ceil(threads);
        std::thread::scope(|s| {
            for chunk in pixels.chunks_mut(size) {
                s.spawn(|| work(chunk));
            }
        });
    }

    /// Correction primaire puis couches (qui ont besoin de l'image entière : flou du masque,
    /// fenêtres).
    fn apply_layered(&self, frame: &mut Frame, view: Option<MaskView>) {
        let (w, h) = (frame.width() as usize, frame.height() as usize);
        let pixels = frame.pixels_mut();
        let src: Vec<[f32; 3]> = pixels.iter().map(|p| p.straight()).collect();
        let mut cur = src.clone();
        if !self.base_identity {
            par_chunks(&mut cur, 1, |_, chunk| {
                for c in chunk {
                    *c = self.base(*c);
                }
            });
        }
        apply_layers(&self.layers, &mut cur, w, h, view);
        let mix = if view.is_some() { 1.0 } else { self.mix };
        for ((p, c), s) in pixels.iter_mut().zip(&cur).zip(&src) {
            if p.a > 1e-6 {
                *p = Rgba::from_straight(if mix < 1.0 { mix3(*s, *c, mix) } else { *c }, p.a);
            }
        }
    }
}

fn smoothstep(a: f32, b: f32, x: f32) -> f32 {
    let t = ((x - a) / (b - a)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn close(a: [f32; 3], b: [f32; 3], tol: f32) -> bool {
        (0..3).all(|i| (a[i] - b[i]).abs() <= tol)
    }

    #[test]
    fn camera_curves_round_trip_and_hit_their_published_grey() {
        for cs in ColorSpace::ALL {
            for x in [0.0f32, 0.002, 0.05, 0.18, 0.9, 4.0] {
                let back = cs.decode(cs.encode(x));
                assert!((back - x).abs() <= 1e-3 * x.max(1.0), "{cs:?} : {x} → {back}");
            }
        }
        // Gris 18 % publiés par les constructeurs (valeurs de code 10 bits / 1023).
        assert!((ColorSpace::SLog3.encode(0.18) - 420.0 / 1023.0).abs() < 1e-3);
        assert!((ColorSpace::VLog.encode(0.18) - 0.4232).abs() < 1e-3);
        assert!((ColorSpace::LogC3.encode(0.18) - 0.3910).abs() < 1e-3);
        assert!((ColorSpace::AcesCct.encode(0.18) - GREY_CCT).abs() < 1e-5);
        // HLG : 38 % = gris, 75 % = blanc diffus.
        assert!((ColorSpace::Hlg.decode(0.38) - 0.18).abs() < 0.005);
        assert!((ColorSpace::Hlg.decode(0.75) - 0.99).abs() < 0.02);
    }

    #[test]
    fn gamut_matrices_keep_white_and_match_aces() {
        let m = conversion(&REC709, &AP1);
        assert!(close(mul3(&m, [1.0; 3]), [1.0; 3], 1e-4));
        // Matrice Rec.709 → AP1 publiée (Bradford).
        assert!(close(m[0], [0.6131, 0.3395, 0.0474], 2e-3), "{:?}", m[0]);
        let back = conversion(&AP1, &REC709);
        assert!(close(mul3(&back, mul3(&m, [0.2, 0.5, 0.9])), [0.2, 0.5, 0.9], 1e-4));
        for cs in ColorSpace::ALL {
            assert!(close(mul3(&conversion(cs.gamut(), &AP1), [1.0; 3]), [1.0; 3], 1e-3), "{cs:?}");
        }
    }

    #[test]
    fn a_neutral_grade_changes_nothing() {
        let op = GradeOp::new(&Grade::default(), Time::ZERO, ColorSpace::Rec709, None);
        assert!(op.is_identity());
        // Pas d'identité court-circuitée : une exposition nulle et une température revenue à 0
        // ne doivent rien changer non plus, au calcul exact près.
        let mut g = Grade { rendering: Rendering::None, ..Grade::default() };
        g.contrast = Envelope::constant(1.0001);
        let op = GradeOp::new(&g, Time::ZERO, ColorSpace::Rec709, None);
        assert!(!op.is_identity());
        for c in [[0.0, 0.0, 0.0], [0.2, 0.5, 0.9], [1.0, 1.0, 1.0], [1.3, -0.1, 0.5]] {
            assert!(close(op.pixel(c), c, 2e-3), "{c:?} → {:?}", op.pixel(c));
        }
    }

    #[test]
    fn primary_controls_move_the_image_the_right_way() {
        let grey = [0.5, 0.5, 0.5];
        let at = |f: &dyn Fn(&mut Grade)| {
            let mut g = Grade::default();
            f(&mut g);
            GradeOp::new(&g, Time::ZERO, ColorSpace::Rec709, None).pixel(grey)
        };
        let brighter = at(&|g| g.exposure = Envelope::constant(1.0));
        assert!(brighter[0] > 0.6 && (brighter[0] - brighter[2]).abs() < 1e-4);
        let warm = at(&|g| g.temperature = Envelope::constant(0.5));
        assert!(warm[0] > 0.5 && warm[2] < 0.5);
        let lifted = at(&|g| g.lift = Envelope::constant(Wheel { master: 0.4, ..Wheel::ZERO }));
        assert!(lifted[1] > 0.55);
        // Une roue poussée vers le rouge (en haut à gauche) rougit l'image.
        let red = at(&|g| g.gain = Envelope::constant(Wheel { x: -0.1, y: 0.6, master: 0.0 }));
        assert!(red[0] > 0.55 && red[1] < 0.5 && red[2] < 0.5);
        // Le contraste écarte du pivot (gris 18 %) sans toucher au pivot lui-même.
        let pivot = 0.18f32.powf(1.0 / 2.4);
        let g = Grade { contrast: Envelope::constant(1.5), ..Grade::default() };
        let op = GradeOp::new(&g, Time::ZERO, ColorSpace::Rec709, None);
        assert!(close(op.pixel([pivot; 3]), [pivot; 3], 1e-3));
        assert!(op.pixel([0.8; 3])[0] > 0.8 && op.pixel([0.2; 3])[0] < 0.2);
        // Désaturer garde la luminance.
        let c = [0.8, 0.3, 0.2];
        let g = Grade { saturation: Envelope::constant(0.0), ..Grade::default() };
        let o = GradeOp::new(&g, Time::ZERO, ColorSpace::Rec709, None).pixel(c);
        assert!(close(o, [luma709(c); 3], 1e-4));
    }

    #[test]
    fn log_footage_is_rendered_for_the_screen() {
        // Un gris 18 % filmé en S-Log3 ressort en gris moyen sur l'écran, et le blanc diffus
        // est adouci mais pas écrêté.
        let g = Grade { input: ColorSpace::SLog3, ..Grade::default() };
        let op = GradeOp::new(&g, Time::ZERO, ColorSpace::Rec709, None);
        let code = |x: f32| (ColorSpace::SLog3.encode(x) * 1023.0 - 64.0) / 876.0;
        let grey = op.pixel([code(0.18); 3]);
        assert!((0.38..0.5).contains(&grey[0]), "{grey:?}");
        let white = op.pixel([code(4.0); 3]);
        assert!(white[0] > 0.9 && white[0] < 1.02, "{white:?}");
        assert!((grey[0] - grey[2]).abs() < 1e-3);
    }

    #[test]
    fn curves_pass_through_their_points_without_overshoot() {
        let s = Spline::tone(&[[0.0, 0.0], [0.25, 0.15], [0.75, 0.85], [1.0, 1.0]]).unwrap();
        assert!((s.eval(0.25) - 0.15).abs() < 1e-6 && (s.eval(0.75) - 0.85).abs() < 1e-6);
        let mut last = -1.0;
        for k in 0..=100 {
            let v = s.eval(k as f32 / 100.0);
            assert!(v >= last - 1e-6, "monotone");
            last = v;
        }
        // Prolongée au-delà de 1 : pas d'écrêtage.
        assert!(s.eval(1.2) > 1.0);
        assert!(Spline::tone(&[[0.0, 0.0], [1.0, 1.0]]).is_none());
        // Courbe de teinte : elle boucle.
        let h = Spline::value(&[[0.0, 0.8], [0.5, 0.5]], true).unwrap();
        assert!((h.eval(0.999) - h.eval(0.0)).abs() < 0.02);
        assert!(Spline::value(&[[0.3, 0.5]], true).is_none());
    }

    #[test]
    fn hue_curves_only_touch_the_chosen_hue() {
        let mut g = Grade::default();
        // Teinte / Saturation : les rouges désaturés, le reste intact.
        g.curves.hue_sat = vec![[0.0, 0.0], [0.15, 0.5], [0.85, 0.5]];
        let op = GradeOp::new(&g, Time::ZERO, ColorSpace::Rec709, None);
        let red = op.pixel([0.8, 0.2, 0.2]);
        assert!((red[0] - red[1]).abs() < 0.02, "{red:?}");
        let blue = [0.2, 0.3, 0.8];
        assert!(close(op.pixel(blue), blue, 1e-3));
        // Teinte / Teinte : un demi-tour change le rouge en cyan.
        g.curves.hue_sat.clear();
        g.curves.hue_hue = vec![[0.0, 1.0], [0.25, 1.0], [0.5, 1.0], [0.75, 1.0]];
        let op = GradeOp::new(&g, Time::ZERO, ColorSpace::Rec709, None);
        let cyan = op.pixel([0.8, 0.2, 0.2]);
        assert!(cyan[0] < cyan[1] && cyan[0] < cyan[2], "{cyan:?}");
    }

    #[test]
    fn cube_files_parse_apply_and_round_trip() {
        let text = "TITLE \"inverse\"\nLUT_3D_SIZE 2\n1 1 1\n0 1 1\n1 0 1\n0 0 1\n1 1 0\n0 1 0\n1 0 0\n0 0 0\n";
        let lut = Lut::parse_cube(text).unwrap();
        assert_eq!(lut.title, "inverse");
        assert!(close(lut.apply([0.25, 0.5, 1.0]), [0.75, 0.5, 0.0], 1e-6));
        let again = Lut::parse_cube(&lut.to_cube()).unwrap();
        assert!(close(again.apply([0.1, 0.7, 0.3]), lut.apply([0.1, 0.7, 0.3]), 1e-5));
        assert!(Lut::parse_cube("LUT_3D_SIZE 2\n0 0 0\n").is_err());
        let one = Lut::parse_cube("LUT_1D_SIZE 3\n0 0 0\n0.25 0.25 0.25\n1 1 1\n").unwrap();
        assert!((one.apply([0.5, 0.75, 1.0])[0] - 0.25).abs() < 1e-6);
    }

    #[test]
    fn exported_lut_reproduces_the_grade() {
        let mut g = Grade { saturation: Envelope::constant(1.2), gain: Envelope::constant(Wheel { x: 0.1, y: 0.05, master: 0.1 }), ..Grade::default() };
        g.curves.master = vec![[0.0, 0.0], [0.5, 0.45], [1.0, 1.0]];
        let op = GradeOp::new(&g, Time::ZERO, ColorSpace::Rec709, None);
        let lut = Lut::parse_cube(&op.bake(33).to_cube()).unwrap();
        for k in 0..500 {
            let c = [0.1 + 0.8 * (k * 37 % 101) as f32 / 100.0, 0.1 + 0.8 * (k * 53 % 103) as f32 / 102.0, 0.1 + 0.8 * (k * 71 % 97) as f32 / 96.0];
            assert!(close(op.pixel(c), lut.apply(c), 0.01), "{c:?}");
        }
    }

    #[test]
    fn eyedropper_finds_the_balance_that_neutralizes_a_colour() {
        let mut g = Grade { contrast: Envelope::constant(1.3), ..Grade::default() };
        let op = GradeOp::new(&g, Time::ZERO, ColorSpace::Rec709, None);
        let cast = [0.55, 0.5, 0.38]; // gris jaunâtre
        let seen = op.pixel(cast);
        let src = op.invert(seen).unwrap();
        assert!(close(src, cast, 1e-3));
        let (t, tint) = neutralize(op.input_linear(src)).unwrap();
        g.temperature = Envelope::constant(t);
        g.tint = Envelope::constant(tint);
        let o = GradeOp::new(&g, Time::ZERO, ColorSpace::Rec709, None).pixel(cast);
        assert!((o[0] - o[1]).abs() < 2e-3 && (o[1] - o[2]).abs() < 2e-3, "{o:?}");
    }

    #[test]
    fn grades_split_and_shift_with_their_event() {
        let g = Grade { exposure: Envelope::from_keys([rveg_core::Keyframe::at(0.0, 0.0, rveg_core::Curve::Linear), rveg_core::Keyframe::at(2.0, 2.0, rveg_core::Curve::Linear)]), ..Grade::default() };
        assert!(g.is_animated());
        let (a, b) = g.split_at(Time::from_seconds(1.0));
        assert!((a.exposure.value_at(Time::from_seconds(1.0)) - 1.0).abs() < 1e-4);
        assert!((b.exposure.value_at(Time::ZERO) - 1.0).abs() < 1e-4);
        let s = g.shifted(Time::from_seconds(-1.0));
        assert!((s.exposure.value_at(Time::ZERO) - 1.0).abs() < 1e-4);
        assert!(!Grade::default().is_animated() && Grade::default().is_neutral());
    }
}

#[cfg(test)]
mod bench {
    use super::*;

    #[test]
    #[ignore]
    fn speed() {
        let mut g = Grade { input: ColorSpace::VLog, ..Grade::default() };
        g.saturation = Envelope::constant(1.3);
        g.contrast = Envelope::constant(1.2);
        g.gamma = Envelope::constant(Wheel { x: 0.2, y: -0.1, master: 0.2 });
        g.curves.master = vec![[0.0, 0.05], [0.5, 0.45], [1.0, 1.0]];
        g.curves.hue_sat = vec![[0.0, 0.7], [0.5, 0.4]];
        let op = GradeOp::new(&g, Time::ZERO, ColorSpace::Rec709, None);
        let n = 1_000_000;
        let t0 = std::time::Instant::now();
        let mut acc = 0.0;
        for k in 0..n {
            let c = op.pixel([(k % 997) as f32 / 997.0, (k % 991) as f32 / 991.0, (k % 983) as f32 / 983.0]);
            acc += c[0];
        }
        eprintln!("complet : {:.1} ns/pixel ({acc})", t0.elapsed().as_nanos() as f64 / n as f64);
        let simple = GradeOp::new(&Grade { exposure: Envelope::constant(0.5), ..Grade::default() }, Time::ZERO, ColorSpace::Rec709, None);
        let t0 = std::time::Instant::now();
        for k in 0..n {
            acc += simple.pixel([(k % 997) as f32 / 997.0, 0.5, 0.25])[0];
        }
        eprintln!("exposition seule : {:.1} ns/pixel ({acc})", t0.elapsed().as_nanos() as f64 / n as f64);
        let mut frame = Frame::from_fn(1920, 1080, |x, y| Rgba::rgb(x as f32 / 1920.0, y as f32 / 1080.0, 0.4));
        let t0 = std::time::Instant::now();
        op.apply(&mut frame);
        eprintln!("image 1080p, tous les cœurs : {:.1} ms", t0.elapsed().as_secs_f64() * 1000.0);
        // Deux couches : un secondaire (qualificateur flouté) et une fenêtre, en parallèle.
        use crate::secondary::{Layer, Qualifier, Window, WindowKind};
        let skin = Layer { qualifier: Some(Qualifier { blur: 1.0, hue_center: 0.05, ..Qualifier::default() }), correction: Grade { saturation: Envelope::constant(0.8), ..Grade::default() }, ..Layer::default() };
        let sky = Layer { parallel: true, windows: vec![Window::new(WindowKind::Gradient), Window::new(WindowKind::Polygon)], correction: Grade { exposure: Envelope::constant(-0.5), ..Grade::default() }, ..Layer::default() };
        let layered = GradeOp::new(&Grade { layers: vec![skin, sky], ..g }, Time::ZERO, ColorSpace::Rec709, None);
        let mut frame = Frame::from_fn(1920, 1080, |x, y| Rgba::rgb(x as f32 / 1920.0, y as f32 / 1080.0, 0.4));
        let t0 = std::time::Instant::now();
        layered.apply(&mut frame);
        eprintln!("avec deux couches (secondaire flouté, fenêtres) : {:.1} ms", t0.elapsed().as_secs_f64() * 1000.0);
    }
}

