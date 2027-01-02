//! Color science (step 5): camera spaces, grading, curves and `.cube` 3D LUTs.
//!
//! Per-pixel chain ("straight", non-premultiplied color), in this order:
//! 1. optional "source" LUT (camera LUT);
//! 2. decoding of the input space (Rec.709, sRGB, HLG, PQ, camera logs) → linear light,
//!    converted to the ACES AP1 primaries;
//! 3. in linear: exposure, white balance (temperature, tint);
//! 4. in ACEScct (log): offset, contrast around a pivot, shadows / midtones / highlights log
//!    wheels;
//! 5. rendering ("scene" sources: log, HDR) — filmic to the SDR screen, or to the peak of an HDR
//!    output ([`Hdr`]) —, back to the Rec.709 primaries and gamma 2.4 encoding;
//! 6. on the viewed image: lift / gamma / gain, RGB curves, hue and saturation curves,
//!    saturation, vibrance;
//! 7. optional "output" LUT (look);
//! 8. correction layers (secondaries, windows: [`crate::secondary`] module), then
//!    intensity (blend with the original image).
//!
//! No step clips: a highlight pushed too far can be recovered later. With no
//! adjustment, a Rec.709 source comes out identical (steps 2 to 5 are skipped).
//!
//! HDR output: the working image keeps the same encoding (Rec.709 primaries, gamma 2.4), 1.0 being
//! the reference white (203 cd/m², BT.2408); it goes beyond that up to the project's peak and
//! leaves the Rec.709 primaries through negative values. Titles, generators and SDR sources
//! need no change: their white lands on the reference white. [`Hdr::encode`] converts it to
//! Rec.2020 PQ or HLG at export.
//!
//! The computation is exact for each pixel (no intermediate LUT, which loses precision on log
//! sources), the image being shared between the cores. A 3D LUT of the grade can be exported as
//! `.cube`.

use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::SystemTime;

use rveg_core::i18n::{n_, tr};
use rveg_core::{Envelope, Lerp, Time};
use serde::{Deserialize, Serialize};

use crate::gpu::Grading;
use crate::secondary::{Layer, LayerOp, MaskView, apply_layers, layer_passes, par_chunks};
use crate::{Frame, Rgba};

// ---------------------------------------------------------------------------------------------
// Matrices and gamuts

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

/// Primaries and white point of a space (CIE 1931 xy coordinates).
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
const S_GAMUT3: Gamut = Gamut { r: (0.730, 0.280), g: (0.140, 0.855), b: (0.100, -0.050), white: D65 };
const AWG4: Gamut = Gamut { r: (0.7347, 0.2653), g: (0.1424, 0.8576), b: (0.0991, -0.0308), white: D65 };
const BMD_WG: Gamut = Gamut { r: (0.717_721_5, 0.317_118_1), g: (0.228_041, 0.861_569), b: (0.100_584_1, -0.082_045_2), white: (0.312_717, 0.329_031_2) };
const RED_WG: Gamut = Gamut { r: (0.780_308, 0.304_253), g: (0.121_595, 1.493_994), b: (0.095_612, -0.084_589), white: D65 };
const DAVINCI_WG: Gamut = Gamut { r: (0.8000, 0.3130), g: (0.1682, 0.9877), b: (0.0790, -0.1155), white: D65 };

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

/// Chromatic adaptation (Bradford) from one white point to another.
fn adaptation(from: (f64, f64), to: (f64, f64)) -> D3 {
    let (s, d) = (dmulv(&BRADFORD, xyz(from)), dmulv(&BRADFORD, xyz(to)));
    let scale = [[d[0] / s[0], 0.0, 0.0], [0.0, d[1] / s[1], 0.0], [0.0, 0.0, d[2] / s[2]]];
    dmul(&dinv(&BRADFORD), &dmul(&scale, &BRADFORD))
}

/// Linear RGB matrix `from` → linear RGB `to`.
fn conversion(from: &Gamut, to: &Gamut) -> M3 {
    let m = dmul(&dinv(&to.matrix()), &dmul(&adaptation(from.white, to.white), &from.matrix()));
    m.map(|row| row.map(|x| x as f32))
}

// ---------------------------------------------------------------------------------------------
// Transfer functions

/// x^p for x > 0 (0 otherwise): log2 then exp2, a quarter faster than `powf`.
#[inline]
fn fpow(x: f32, p: f32) -> f32 {
    if x > 0.0 { (p * x.log2()).exp2() } else { 0.0 }
}

const LOG2_10: f32 = std::f32::consts::LOG2_10;
const LOG2_E: f32 = std::f32::consts::LOG2_E;

/// Display curve (BT.1886, gamma 2.4) with a short linear toe below 0.001: the pure power has an
/// infinite slope at black, which would amplify the slightest computation error. Symmetric
/// around zero: an out-of-gamut color (negative component) is neither lost nor amplified.
const TOE: f32 = 0.001;
const TOE_Y: f32 = 0.056_234_13;
const TOE_SLOPE: f32 = TOE_Y / TOE;

pub(crate) fn display_encode(x: f32) -> f32 {
    let a = x.abs();
    (if a >= TOE { fpow(a, 1.0 / 2.4) } else { a * TOE_SLOPE }).copysign(x)
}

pub(crate) fn display_decode(y: f32) -> f32 {
    let a = y.abs();
    (if a >= TOE_Y { fpow(a, 2.4) } else { a / TOE_SLOPE }).copysign(y)
}

/// No correction makes anything brighter: the largest number a half-precision picture holds. Without
/// it, a few extreme corrections in a row give what is not a number.
pub(crate) const BRIGHTEST: f32 = 65504.0;

/// Power applied to positive values only (the rest passes through unchanged).
fn gpow(x: f32, p: f32) -> f32 {
    if x > 0.0 { fpow(x, p).min(BRIGHTEST) } else { x }
}

/// Linear light → ACEScct.
pub fn lin_to_cct(x: f32) -> f32 {
    if x <= 0.007_812_5 { 10.540_237 * x + 0.072_905_53 } else { (f32::log2(x) + 9.72) / 17.52 }
}

/// ACEScct → linear light.
pub fn cct_to_lin(y: f32) -> f32 {
    if y <= 0.155_251_14 { (y - 0.072_905_53) / 10.540_237 } else { f32::exp2(y * 17.52 - 9.72).min(BRIGHTEST) }
}

/// Default contrast pivot: 18% gray in ACEScct.
pub const GREY_CCT: f32 = 0.413_588_4;

/// Gain applied to decoded HLG: reference gray (38%) lands on 0.18.
const HLG_SCENE: f32 = 3.74;
/// PQ luminance (cd/m²) that becomes 1.0: reference gray (26 cd/m²) lands near 0.18.
const PQ_SCENE_NITS: f32 = 145.0;

/// Reference white of an HDR output (cd/m², BT.2408): the value 1.0 of the working image.
pub const REFERENCE_WHITE: f32 = 203.0;

/// PQ signal (0..1) → luminance (cd/m²), SMPTE ST 2084.
fn pq_eotf(y: f32) -> f32 {
    let (m1, m2, c1, c2, c3) = (0.159_301_76, 78.843_75, 0.835_937_5, 18.851_563, 18.6875);
    let e = fpow(y, 1.0 / m2);
    fpow((e - c1).max(0.0) / (c2 - c3 * e), 1.0 / m1) * 10000.0
}

/// Luminance (cd/m²) → PQ signal.
fn pq_inverse_eotf(nits: f32) -> f32 {
    let (m1, m2, c1, c2, c3) = (0.159_301_76, 78.843_75, 0.835_937_5, 18.851_563, 18.6875);
    let y = fpow((nits / 10000.0).max(0.0), m1);
    fpow((c1 + c2 * y) / (1.0 + c3 * y), m2)
}

/// HLG scene light (0..1) → signal, BT.2100.
fn hlg_oetf(e: f32) -> f32 {
    let (a, b, c) = (0.178_832_77, 0.284_668_92, 0.559_910_7);
    let e = e.max(0.0);
    if e <= 1.0 / 12.0 { (3.0 * e).sqrt() } else { a * (12.0 * e - b).ln() + c }
}

/// HLG signal → scene light (0..1).
fn hlg_inverse_oetf(y: f32) -> f32 {
    let (a, b, c) = (0.178_832_77, 0.284_668_92, 0.559_910_7);
    let y = y.max(0.0);
    if y <= 0.5 { y * y / 3.0 } else { (f32::exp2((y - c) / a * LOG2_E) + b) / 12.0 }
}

/// Space of a source: primaries and encoding curve.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ColorSpace {
    /// From the file (HDR detected by FFmpeg), otherwise Rec.709.
    #[default]
    Auto,
    Rec709,
    Srgb,
    Rec2020,
    Hlg,
    Pq,
    SLog3,
    SLog3SGamut3,
    VLog,
    LogC3,
    LogC4,
    CanonLog2,
    CanonLog3,
    DLog,
    NLog,
    FLog,
    FLog2,
    AppleLog,
    BmdFilm5,
    Log3G10,
    DavinciIntermediate,
    AcesCct,
}

impl ColorSpace {
    pub const ALL: [ColorSpace; 22] = [
        ColorSpace::Auto,
        ColorSpace::Rec709,
        ColorSpace::Srgb,
        ColorSpace::Rec2020,
        ColorSpace::Hlg,
        ColorSpace::Pq,
        ColorSpace::SLog3,
        ColorSpace::SLog3SGamut3,
        ColorSpace::VLog,
        ColorSpace::LogC3,
        ColorSpace::LogC4,
        ColorSpace::CanonLog2,
        ColorSpace::CanonLog3,
        ColorSpace::DLog,
        ColorSpace::NLog,
        ColorSpace::FLog,
        ColorSpace::FLog2,
        ColorSpace::AppleLog,
        ColorSpace::BmdFilm5,
        ColorSpace::Log3G10,
        ColorSpace::DavinciIntermediate,
        ColorSpace::AcesCct,
    ];

    pub fn label(self) -> &'static str {
        tr(match self {
            ColorSpace::Auto => n_("Automatic (from the file)"),
            ColorSpace::Rec709 => n_("Rec.709 (standard video)"),
            ColorSpace::Srgb => n_("sRGB (images, screenshots)"),
            ColorSpace::Rec2020 => "Rec.2020 SDR",
            ColorSpace::Hlg => n_("Rec.2020 HLG (phone HDR)"),
            ColorSpace::Pq => "Rec.2020 PQ (HDR10)",
            ColorSpace::SLog3 => "Sony S-Log3 / S-Gamut3.Cine",
            ColorSpace::SLog3SGamut3 => "Sony S-Log3 / S-Gamut3",
            ColorSpace::VLog => "Panasonic V-Log / V-Gamut",
            ColorSpace::LogC3 => "ARRI LogC3 / Wide Gamut 3",
            ColorSpace::LogC4 => "ARRI LogC4 / Wide Gamut 4",
            ColorSpace::CanonLog2 => "Canon Log 2 / Cinema Gamut",
            ColorSpace::CanonLog3 => "Canon Log 3 / Cinema Gamut",
            ColorSpace::DLog => "DJI D-Log / D-Gamut",
            ColorSpace::NLog => "Nikon N-Log / Rec.2020",
            ColorSpace::FLog => "Fujifilm F-Log / F-Gamut",
            ColorSpace::FLog2 => "Fujifilm F-Log2 / F-Gamut",
            ColorSpace::AppleLog => "Apple Log (iPhone) / Rec.2020",
            ColorSpace::BmdFilm5 => "Blackmagic Film Gen 5 / Wide Gamut",
            ColorSpace::Log3G10 => "RED Log3G10 / RED Wide Gamut",
            ColorSpace::DavinciIntermediate => "DaVinci Intermediate / Wide Gamut",
            ColorSpace::AcesCct => "ACEScct",
        })
    }

    /// Short name.
    pub fn short(self) -> &'static str {
        match self {
            ColorSpace::Auto => tr(n_("Auto")),
            ColorSpace::Rec709 => "Rec.709",
            ColorSpace::Srgb => "sRGB",
            ColorSpace::Rec2020 => "Rec.2020",
            ColorSpace::Hlg => "HLG",
            ColorSpace::Pq => "PQ",
            ColorSpace::SLog3 => "S-Log3",
            ColorSpace::SLog3SGamut3 => "S-Log3 S-Gamut3",
            ColorSpace::VLog => "V-Log",
            ColorSpace::LogC3 => "LogC3",
            ColorSpace::LogC4 => "LogC4",
            ColorSpace::CanonLog2 => "Canon Log 2",
            ColorSpace::CanonLog3 => "Canon Log 3",
            ColorSpace::DLog => "D-Log",
            ColorSpace::NLog => "N-Log",
            ColorSpace::FLog => "F-Log",
            ColorSpace::FLog2 => "F-Log2",
            ColorSpace::AppleLog => "Apple Log",
            ColorSpace::BmdFilm5 => "BMD Film Gen 5",
            ColorSpace::Log3G10 => "Log3G10",
            ColorSpace::DavinciIntermediate => "DaVinci Intermediate",
            ColorSpace::AcesCct => "ACEScct",
        }
    }

    /// `Auto` replaced by the space detected in the file (Rec.709 by default).
    pub fn resolve(self, detected: ColorSpace) -> ColorSpace {
        match (self, detected) {
            (ColorSpace::Auto, ColorSpace::Auto) => ColorSpace::Rec709,
            (ColorSpace::Auto, d) => d,
            (s, _) => s,
        }
    }

    /// "Scene" light (log, HDR): it goes through the filmic rendering to fit on a screen.
    pub fn is_scene_referred(self) -> bool {
        !matches!(self, ColorSpace::Auto | ColorSpace::Rec709 | ColorSpace::Srgb | ColorSpace::Rec2020)
    }

    /// The manufacturer's formulas work on 10-bit code values (video black at 64).
    fn code_domain(self) -> bool {
        matches!(
            self,
            ColorSpace::SLog3
                | ColorSpace::SLog3SGamut3
                | ColorSpace::VLog
                | ColorSpace::LogC3
                | ColorSpace::LogC4
                | ColorSpace::NLog
                | ColorSpace::FLog
                | ColorSpace::FLog2
                | ColorSpace::BmdFilm5
                | ColorSpace::Log3G10
                | ColorSpace::DavinciIntermediate
        )
    }

    /// Number of the decoding formula in the grading shader (`wgsl/grade.wgsl`).
    fn gpu_id(self) -> u32 {
        match self {
            ColorSpace::Auto | ColorSpace::Rec709 | ColorSpace::Rec2020 => 0,
            ColorSpace::Srgb => 1,
            ColorSpace::Hlg => 2,
            ColorSpace::Pq => 3,
            ColorSpace::SLog3 | ColorSpace::SLog3SGamut3 => 4,
            ColorSpace::VLog => 5,
            ColorSpace::LogC3 => 6,
            ColorSpace::LogC4 => 7,
            ColorSpace::CanonLog2 => 8,
            ColorSpace::FLog => 9,
            ColorSpace::FLog2 => 10,
            ColorSpace::AppleLog => 11,
            ColorSpace::BmdFilm5 => 12,
            ColorSpace::Log3G10 => 13,
            ColorSpace::DavinciIntermediate => 14,
            ColorSpace::CanonLog3 => 15,
            ColorSpace::DLog => 16,
            ColorSpace::NLog => 17,
            ColorSpace::AcesCct => 18,
        }
    }

    fn gamut(self) -> &'static Gamut {
        match self {
            ColorSpace::Auto | ColorSpace::Rec709 | ColorSpace::Srgb => &REC709,
            ColorSpace::Rec2020 | ColorSpace::Hlg | ColorSpace::Pq | ColorSpace::NLog | ColorSpace::FLog | ColorSpace::FLog2 | ColorSpace::AppleLog => &REC2020,
            ColorSpace::SLog3 => &S_GAMUT3_CINE,
            ColorSpace::SLog3SGamut3 => &S_GAMUT3,
            ColorSpace::VLog => &V_GAMUT,
            ColorSpace::LogC3 => &AWG3,
            ColorSpace::LogC4 => &AWG4,
            ColorSpace::CanonLog2 | ColorSpace::CanonLog3 => &CINEMA_GAMUT,
            ColorSpace::DLog => &D_GAMUT,
            ColorSpace::BmdFilm5 => &BMD_WG,
            ColorSpace::Log3G10 => &RED_WG,
            ColorSpace::DavinciIntermediate => &DAVINCI_WG,
            ColorSpace::AcesCct => &AP1,
        }
    }

    /// Decoded signal (0..1, black at 0) → value expected by the formula. `data_levels`: the file is
    /// read as is (0..1023) while the camera wrote video levels (64..940).
    fn signal(self, v: f32, data_levels: bool) -> f32 {
        let code = if data_levels { v } else { (v * 876.0 + 64.0) / 1023.0 };
        if self.code_domain() { code } else { (code * 1023.0 - 64.0) / 876.0 }
    }

    /// Formula value → linear light (18% gray = 0.18; diffuse white ≈ 1).
    pub fn decode(self, y: f32) -> f32 {
        match self {
            ColorSpace::Auto | ColorSpace::Rec709 | ColorSpace::Rec2020 => display_decode(y),
            ColorSpace::Srgb => {
                let a = y.abs();
                let l = if a <= 0.040_45 { a / 12.92 } else { fpow((a + 0.055) / 1.055, 2.4) };
                l.copysign(y)
            }
            ColorSpace::Hlg => hlg_inverse_oetf(y) * HLG_SCENE,
            ColorSpace::Pq => pq_eotf(y) / PQ_SCENE_NITS,
            ColorSpace::SLog3 | ColorSpace::SLog3SGamut3 => {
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
            ColorSpace::LogC4 => {
                let (a, b, c, s, t) = (2_231.826_3, 0.907_135_9, 0.092_864_125, 0.113_597_2, -0.018_057);
                if y >= 0.0 { (f32::exp2(14.0 * (y - c) / b + 6.0) - 64.0) / a } else { y * s + t }
            }
            ColorSpace::CanonLog2 => {
                let (k, a, c) = (87.099_37, 0.241_360_77, 0.092_864_125);
                let x = if y < c { -(f32::exp2((c - y) / a * LOG2_10) - 1.0) / k } else { (f32::exp2((y - c) / a * LOG2_10) - 1.0) / k };
                x * 0.9
            }
            ColorSpace::FLog => {
                if y >= 0.100_537_78 { (f32::exp2((y - 0.790_453) / 0.344_676 * LOG2_10) - 0.009_468) / 0.555_556 } else { (y - 0.092_864) / 8.735_631 }
            }
            ColorSpace::FLog2 => {
                if y >= 0.100_686_69 { (f32::exp2((y - 0.384_316) / 0.245_281 * LOG2_10) - 0.064_829) / 5.555_556 } else { (y - 0.092_864) / 8.799_461 }
            }
            ColorSpace::AppleLog => {
                let (r0, c, beta, gamma, delta) = (-0.056_410_88, 47.287_113, 0.009_640_52, 0.085_504_79, 0.693_369_45);
                if y >= 0.208_555_32 {
                    f32::exp2((y - delta) / gamma) - beta
                } else {
                    (y.max(0.0) / c).sqrt() + r0
                }
            }
            ColorSpace::BmdFilm5 => {
                let (a, b, c, d, e) = (0.086_928_76, 0.005_494_072, 0.530_013_3, 8.283_606, 0.092_465_75);
                if y < 0.133_883_78 { (y - e) / d } else { f32::exp2((y - c) / a * LOG2_E) - b }
            }
            ColorSpace::Log3G10 => {
                if y < 0.0 { y / 15.1927 - 0.01 } else { (f32::exp2(y / 0.224_282 * LOG2_10) - 1.0) / 155.975_33 - 0.01 }
            }
            ColorSpace::DavinciIntermediate => {
                if y <= 0.027_406_7 { y / 10.444_269 } else { f32::exp2(y / 0.073_292_48 - 7.0) - 0.0075 }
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

    /// Linear light → formula value (inverse of [`ColorSpace::decode`]).
    pub fn encode(self, x: f32) -> f32 {
        match self {
            ColorSpace::Auto | ColorSpace::Rec709 | ColorSpace::Rec2020 => display_encode(x),
            ColorSpace::Srgb => {
                let a = x.abs();
                let v = if a <= 0.003_130_8 { a * 12.92 } else { 1.055 * a.powf(1.0 / 2.4) - 0.055 };
                v.copysign(x)
            }
            ColorSpace::Hlg => hlg_oetf(x / HLG_SCENE),
            ColorSpace::Pq => pq_inverse_eotf(x * PQ_SCENE_NITS),
            ColorSpace::SLog3 | ColorSpace::SLog3SGamut3 => {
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
            ColorSpace::LogC4 => {
                let (a, b, c, s, t) = (2_231.826_3, 0.907_135_9, 0.092_864_125, 0.113_597_2, -0.018_057);
                if x >= t { ((a * x + 64.0).log2() - 6.0) / 14.0 * b + c } else { (x - t) / s }
            }
            ColorSpace::CanonLog2 => {
                let (k, a, c) = (87.099_37, 0.241_360_77, 0.092_864_125);
                let r = x / 0.9;
                if r < 0.0 { -a * (-r * k + 1.0).log10() + c } else { a * (r * k + 1.0).log10() + c }
            }
            ColorSpace::FLog => {
                if x >= 0.000_89 { 0.344_676 * (0.555_556 * x + 0.009_468).log10() + 0.790_453 } else { 8.735_631 * x + 0.092_864 }
            }
            ColorSpace::FLog2 => {
                if x >= 0.000_889 { 0.245_281 * (5.555_556 * x + 0.064_829).log10() + 0.384_316 } else { 8.799_461 * x + 0.092_864 }
            }
            ColorSpace::AppleLog => {
                let (r0, rt, c, beta, gamma, delta) = (-0.056_410_88, 0.01, 47.287_113, 0.009_640_52, 0.085_504_79, 0.693_369_45);
                if x >= rt {
                    gamma * (x + beta).log2() + delta
                } else if x >= r0 {
                    c * (x - r0) * (x - r0)
                } else {
                    0.0
                }
            }
            ColorSpace::BmdFilm5 => {
                let (a, b, c, d, e) = (0.086_928_76, 0.005_494_072, 0.530_013_3, 8.283_606, 0.092_465_75);
                if x < 0.005 { d * x + e } else { a * (x + b).ln() + c }
            }
            ColorSpace::Log3G10 => {
                let x = x + 0.01;
                if x < 0.0 { x * 15.1927 } else { 0.224_282 * (x * 155.975_33 + 1.0).log10() }
            }
            ColorSpace::DavinciIntermediate => {
                if x <= 0.002_624_09 { x * 10.444_269 } else { ((x + 0.0075).log2() + 7.0) * 0.073_292_48 }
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

/// Filmic rendering (adjusted ACES curve): scene light → display light, highlights softened
/// instead of being cut.
fn filmic(x: f32) -> f32 {
    let x = x * 0.6;
    if x <= 0.0 {
        return x * (0.03 / 0.14);
    }
    (x * (2.51 * x + 0.03)) / (x * (2.43 * x + 0.59) + 0.14)
}

// ---------------------------------------------------------------------------------------------
// HDR output

/// Transfer curve of an HDR output.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HdrTransfer {
    /// PQ (SMPTE ST 2084): HDR10, video platforms, TVs.
    #[default]
    Pq,
    /// HLG (BT.2100): television, phones; also displays on an SDR screen.
    Hlg,
}

impl HdrTransfer {
    pub const ALL: [HdrTransfer; 2] = [HdrTransfer::Pq, HdrTransfer::Hlg];

    pub fn label(self) -> &'static str {
        match self {
            HdrTransfer::Pq => "HDR10 — PQ (ST 2084)",
            HdrTransfer::Hlg => "HDR — HLG (BT.2100)",
        }
    }
}

/// HDR output of a project: Rec.2020, PQ or HLG, up to `peak` cd/m².
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Hdr {
    pub transfer: HdrTransfer,
    /// Target peak luminance (cd/m²): that of the mastering display.
    pub peak: f32,
}

impl Default for Hdr {
    fn default() -> Self {
        Hdr { transfer: HdrTransfer::Pq, peak: 1000.0 }
    }
}

/// Rec.709 primaries → Rec.2020 (HDR output).
static REC709_TO_2020: LazyLock<M3> = LazyLock::new(|| conversion(&REC709, &REC2020));
static REC2020_TO_709: LazyLock<M3> = LazyLock::new(|| conversion(&REC2020, &REC709));
/// Luminance (in the Rec.2020 sense) of a linear AP1 color.
static AP1_LUMA: LazyLock<[f32; 3]> = LazyLock::new(|| {
    let m = conversion(&AP1, &REC2020);
    [0, 1, 2].map(|j| LUMA_2020[0] * m[0][j] + LUMA_2020[1] * m[1][j] + LUMA_2020[2] * m[2][j])
});
const LUMA_2020: [f32; 3] = [0.2627, 0.6780, 0.0593];

fn dot3(a: [f32; 3], b: [f32; 3]) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

/// Knee of the SDR preview of an HDR image (light relative to the reference white), and its
/// image value (0.75^(1/2.4)).
const PREVIEW_KNEE: f32 = 0.75;
const PREVIEW_KNEE_VALUE: f32 = 0.887_038;

impl Hdr {
    /// "HDR10 (PQ) · 1000 cd/m²", "HDR HLG · 1000 cd/m²".
    pub fn label(&self) -> String {
        let t = match self.transfer {
            HdrTransfer::Pq => "HDR10 (PQ)",
            HdrTransfer::Hlg => "HDR HLG",
        };
        format!("{t} · {} cd/m²", self.peak.round())
    }

    /// Peak in light relative to the reference white (4.93 for 1000 cd/m²).
    pub fn peak_relative(&self) -> f32 {
        self.peak.max(REFERENCE_WHITE) / REFERENCE_WHITE
    }

    /// Image value of the peak (1.94 for 1000 cd/m²).
    pub fn peak_value(&self) -> f32 {
        display_encode(self.peak_relative())
    }

    /// HLG system gamma for this peak (1.2 at 1000 cd/m², BT.2390).
    fn hlg_gamma(&self) -> f32 {
        1.2 * 1.111f32.powf((self.peak.max(100.0) / 1000.0).log2())
    }

    /// Luminance (cd/m²) of an image value.
    pub fn nits(value: f32) -> f32 {
        display_decode(value) * REFERENCE_WHITE
    }

    /// Image value of a luminance (cd/m²).
    pub fn value_of_nits(nits: f32) -> f32 {
        display_encode(nits / REFERENCE_WHITE)
    }

    /// PQ signal (0..1) of a luminance: the scale of the HDR scopes.
    pub fn pq_signal(nits: f32) -> f32 {
        pq_inverse_eotf(nits)
    }

    /// The luminance (cd/m²) of a PQ signal.
    pub fn nits_of_signal(signal: f32) -> f32 {
        pq_eotf(signal.clamp(0.0, 1.0))
    }

    /// Image color (extended Rec.709, screen-encoded) → Rec.2020 output signal (0..1), clipped at
    /// the peak.
    pub fn encode(&self, c: [f32; 3]) -> [f32; 3] {
        let nits = mul3(&REC709_TO_2020, c.map(display_decode)).map(|v| (v * REFERENCE_WHITE).clamp(0.0, self.peak));
        match self.transfer {
            HdrTransfer::Pq => nits.map(pq_inverse_eotf),
            HdrTransfer::Hlg => {
                // Inverse OOTF (BT.2100): display light → scene light.
                let y = dot3(LUMA_2020, nits);
                if y <= 0.0 {
                    return [0.0; 3];
                }
                let g = self.hlg_gamma();
                let k = fpow(y / self.peak, (1.0 - g) / g) / self.peak;
                nits.map(|v| hlg_oetf(v * k))
            }
        }
    }

    /// What [`Hdr::encode`] computes with, for the graphics card (`yuv_out`): the matrix from a linear
    /// image color to cd/m² in Rec.2020, the peak, the HLG gamma.
    pub(crate) fn params(&self) -> Vec<f32> {
        let mut p: Vec<f32> = REC709_TO_2020.iter().flatten().map(|v| v * REFERENCE_WHITE).collect();
        p.extend([self.peak, self.hlg_gamma()]);
        p
    }

    /// Output signal → image color (inverse of [`Hdr::encode`] below the peak).
    pub fn decode(&self, s: [f32; 3]) -> [f32; 3] {
        let nits = match self.transfer {
            HdrTransfer::Pq => s.map(pq_eotf),
            HdrTransfer::Hlg => {
                let e = s.map(hlg_inverse_oetf);
                let y = dot3(LUMA_2020, e);
                let k = self.peak * fpow(y, self.hlg_gamma() - 1.0);
                e.map(|v| v * k)
            }
        };
        mul3(&REC2020_TO_709, nits.map(|v| v / REFERENCE_WHITE)).map(display_encode)
    }

    /// Preview on an SDR screen: highlights beyond 0.75 × the reference white are gently brought
    /// back under 1.0 (the peak lands exactly on 1.0), hues preserved.
    pub fn to_sdr(&self, c: [f32; 3]) -> [f32; 3] {
        // Almost the whole image is below the knee: a single test, no computation.
        if c[0].max(c[1]).max(c[2]) <= PREVIEW_KNEE_VALUE {
            return c;
        }
        let lin = c.map(display_decode);
        let m = lin[0].max(lin[1]).max(lin[2]);
        let k = PREVIEW_KNEE;
        let u = (m - k) / (1.0 - k);
        let w = self.preview_span();
        let f = k + (1.0 - k) * (u * (1.0 + u / (w * w)) / (1.0 + u)).min(1.0);
        let r = f / m;
        lin.map(|v| display_encode(v * r))
    }

    /// Inverse of [`Hdr::to_sdr`]: the image color of a point of the preview (eyedropper).
    pub fn from_sdr(&self, c: [f32; 3]) -> [f32; 3] {
        if c[0].max(c[1]).max(c[2]) <= PREVIEW_KNEE_VALUE {
            return c;
        }
        let lin = c.map(display_decode);
        let m = lin[0].max(lin[1]).max(lin[2]);
        let k = PREVIEW_KNEE;
        let f = ((m - k) / (1.0 - k)).clamp(0.0, 1.0);
        // u (1 + u / w²) / (1 + u) = f  ⇔  u² / w² + (1 − f) u − f = 0.
        let w2 = self.preview_span().powi(2);
        let u = (-(1.0 - f) + ((1.0 - f).powi(2) + 4.0 * f / w2).sqrt()) * w2 / 2.0;
        let r = (k + (1.0 - k) * u) / m;
        lin.map(|v| display_encode(v * r))
    }

    /// Extent of the preview's highlights, from the knee to the peak (in widths from knee to white).
    pub fn preview_span(&self) -> f32 {
        ((self.peak_relative() - PREVIEW_KNEE) / (1.0 - PREVIEW_KNEE)).max(1.0)
    }
}

/// Rendering of "scene" sources to an HDR output (light relative to the reference white).
#[derive(Clone, Copy, Debug, PartialEq)]
enum HdrRender {
    /// Light × `scale` (PQ: exactly the inverse of decoding).
    Linear(f32),
    /// Like `Linear`, with a shoulder that leads the highlights toward the peak.
    Shoulder(f32, f32),
    /// HLG scene light → display through the BT.2100 OOTF.
    Hlg { peak: f32, gamma: f32 },
}

impl HdrRender {
    fn apply(self, lin: [f32; 3]) -> [f32; 3] {
        match self {
            HdrRender::Linear(k) => lin.map(|v| v * k),
            HdrRender::Shoulder(k, p) => lin.map(|v| shoulder(v * k, p)),
            HdrRender::Hlg { peak, gamma } => {
                let e = lin.map(|v| v / HLG_SCENE);
                let y = dot3(*AP1_LUMA, e);
                let k = if y > 0.0 { peak * fpow(y, gamma - 1.0) / REFERENCE_WHITE } else { 0.0 };
                e.map(|v| v * k)
            }
        }
    }
}

/// Linear up to half the peak `p`, then exponential approach to `p` (continuous slope).
fn shoulder(d: f32, p: f32) -> f32 {
    let knee = 0.5 * p;
    if d <= knee { d } else { knee + (p - knee) * (1.0 - (-(d - knee) / (p - knee)).exp()) }
}

pub(crate) fn luma709(c: [f32; 3]) -> f32 {
    0.2126 * c[0] + 0.7152 * c[1] + 0.0722 * c[2]
}

/// Hue (0..1, red = 0, green = ⅓, blue = ⅔) and saturation (0..1) of a color.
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
// Settings saved in the project

/// A wheel: color offset (disc, vectorscope orientation) and overall level.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Wheel {
    /// Blue − luminance axis (to the right).
    pub x: f32,
    /// Red − luminance axis (upward).
    pub y: f32,
    /// Overall level (−1..1).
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

    /// Zero-luminance RGB offset in the disc's direction (red at top left,
    /// blue at right, green at bottom left, as on the vectorscope).
    pub fn chroma(&self) -> [f32; 3] {
        let (cb, cr) = (self.x, self.y);
        [1.5748 * cr, -0.187_324 * cb - 0.468_124 * cr, 1.8556 * cb]
    }

    /// Per-channel value: `master × m + chroma × k`.
    fn rgb(&self, m: f32, k: f32) -> [f32; 3] {
        self.chroma().map(|c| self.master * m + c * k)
    }
}

/// Rendering of "scene" sources (log, HDR).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Rendering {
    /// Filmic for log and HDR sources, none for standard video.
    #[default]
    Auto,
    Filmic,
    None,
}

impl Rendering {
    pub const ALL: [Rendering; 3] = [Rendering::Auto, Rendering::Filmic, Rendering::None];

    pub fn label(self) -> &'static str {
        tr(match self {
            Rendering::Auto => n_("Automatic"),
            Rendering::Filmic => n_("Filmic (soft highlights)"),
            Rendering::None => n_("None (linear)"),
        })
    }
}

/// Position of the LUT in the chain.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LutStage {
    /// On the source image, before anything else (camera LUT: log → Rec.709).
    Source,
    /// On the graded image (creative look).
    #[default]
    Output,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct LutRef {
    /// Path of the `.cube` file (relative to the project if possible).
    pub path: String,
    pub intensity: Envelope<f32>,
    #[serde(default)]
    pub stage: LutStage,
}

/// Curves: `[x, y]` points in 0..1. An empty list = neutral curve.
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
        tr(match self {
            CurveKind::Master => n_("Luminance"),
            CurveKind::Red => n_("Red"),
            CurveKind::Green => n_("Green"),
            CurveKind::Blue => n_("Blue"),
            CurveKind::HueHue => n_("Hue / Hue"),
            CurveKind::HueSat => n_("Hue / Saturation"),
            CurveKind::HueLum => n_("Hue / Luminance"),
            CurveKind::LumSat => n_("Luminance / Saturation"),
            CurveKind::SatSat => n_("Saturation / Saturation"),
        })
    }

    /// Tone curve (diagonal by default) rather than value curve (flat at ½).
    pub fn is_tone(self) -> bool {
        matches!(self, CurveKind::Master | CurveKind::Red | CurveKind::Green | CurveKind::Blue)
    }

    /// The horizontal axis is a hue (the curve wraps around).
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

    /// Smooth function through the points (`None`: neutral curve).
    pub fn spline(self, points: &[[f32; 2]]) -> Option<Spline> {
        if self.is_tone() { Spline::tone(points) } else { Spline::value(points, self.is_hue()) }
    }
}

/// Grade of an event, a track or the output. Numeric settings and wheels are animated by
/// keyframes; curves and the LUT are not animated (except the intensity).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Grade {
    pub enabled: bool,
    pub input: ColorSpace,
    /// File read at "data" levels while the camera wrote video levels.
    pub data_levels: bool,
    pub rendering: Rendering,
    /// Blend with the original image (0..1).
    pub intensity: Envelope<f32>,
    /// Exposure, in stops.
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
    /// Limits (ACEScct) between shadows and midtones, and between midtones and highlights.
    pub low_range: f32,
    pub high_range: f32,
    pub curves: Curves,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lut: Option<LutRef>,
    /// Correction layers, applied after the primary correction, from top to bottom.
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

/// The envelope of `g` a setting is called by its name (`&` or `&mut`).
macro_rules! number {
    ($g:ident, $name:ident, $lut:expr, $($m:tt)+) => {
        match $name {
            "exposure" => Some($($m)+ $g.exposure),
            "temperature" => Some($($m)+ $g.temperature),
            "tint" => Some($($m)+ $g.tint),
            "contrast" => Some($($m)+ $g.contrast),
            "pivot" => Some($($m)+ $g.pivot),
            "saturation" => Some($($m)+ $g.saturation),
            "vibrance" => Some($($m)+ $g.vibrance),
            "intensity" => Some($($m)+ $g.intensity),
            "lut" => $lut.map(|l| $($m)+ l.intensity),
            _ => None,
        }
    };
}

macro_rules! wheel {
    ($g:ident, $name:ident, $($m:tt)+) => {
        match $name {
            "lift" => Some($($m)+ $g.lift),
            "gamma" => Some($($m)+ $g.gamma),
            "gain" => Some($($m)+ $g.gain),
            "offset" => Some($($m)+ $g.offset),
            "shadows" => Some($($m)+ $g.shadows),
            "midtones" => Some($($m)+ $g.midtones),
            "highlights" => Some($($m)+ $g.highlights),
            _ => None,
        }
    };
}

impl Grade {
    /// The numbers that keyframes can move, by the name of their field; the last one is how much of the LUT.
    pub const NUMBERS: [&'static str; 9] = ["exposure", "temperature", "tint", "contrast", "pivot", "saturation", "vibrance", "intensity", "lut"];
    /// The wheels, by the name of their field.
    pub const WHEELS: [&'static str; 7] = ["lift", "gamma", "gain", "offset", "shadows", "midtones", "highlights"];

    /// One of [`Grade::NUMBERS`]; `None`: no such one, or no LUT.
    pub fn number(&self, name: &str) -> Option<&Envelope<f32>> {
        number!(self, name, self.lut.as_ref(), &)
    }

    pub fn number_mut(&mut self, name: &str) -> Option<&mut Envelope<f32>> {
        number!(self, name, self.lut.as_mut(), &mut)
    }

    /// One of [`Grade::WHEELS`].
    pub fn wheel(&self, name: &str) -> Option<&Envelope<Wheel>> {
        wheel!(self, name, &)
    }

    pub fn wheel_mut(&mut self, name: &str) -> Option<&mut Envelope<Wheel>> {
        wheel!(self, name, &mut)
    }

    /// Only the source's interpretation (before / after comparison).
    pub fn input_only(&self) -> Grade {
        Grade { input: self.input, data_levels: self.data_levels, rendering: self.rendering, ..Grade::default() }
    }

    /// No adjustment (the source's interpretation aside).
    pub fn is_neutral(&self) -> bool {
        Grade { layers: Vec::new(), ..self.clone() } == self.input_only() && self.layers.iter().all(Layer::is_neutral)
    }

    /// The envelopes shifted by `dt` (trimmed event start).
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

    /// The envelopes `factor` times as long, around 0.
    pub fn stretched(&self, factor: f64) -> Grade {
        let mut g = self.clone();
        macro_rules! stretch {
            ($($f:ident),*) => { $( g.$f = self.$f.stretched(factor); )* };
        }
        each_envelope!(stretch);
        if let Some(l) = &mut g.lut {
            l.intensity = l.intensity.stretched(factor);
        }
        g.layers = self.layers.iter().map(|l| l.stretched(factor)).collect();
        g
    }

    /// Cuts at local time `at` (event split in two).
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

    /// Animated settings (at least one envelope with several keys).
    pub fn is_animated(&self) -> bool {
        let mut any = false;
        macro_rules! anim {
            ($($f:ident),*) => { $( any |= !self.$f.is_constant(); )* };
        }
        each_envelope!(anim);
        any || self.lut.as_ref().is_some_and(|l| !l.intensity.is_constant()) || self.layers.iter().any(Layer::is_animated)
    }
}

/// Temperature and tint that make a linear color neutral (before white balance).
pub fn neutralize(lin: [f32; 3]) -> Option<(f32, f32)> {
    if lin.iter().any(|v| *v <= 1e-6 || !v.is_finite()) {
        return None;
    }
    let [r, g, b] = lin.map(f32::log2);
    Some((b - r, (2.0 * g - r - b) / 1.5))
}

/// White balance gains (log2): warm temperature = red ↑ blue ↓, positive tint =
/// magenta (green ↓).
fn white_balance(temperature: f32, tint: f32) -> [f32; 3] {
    [0.5 * temperature + 0.25 * tint, -0.5 * tint, -0.5 * temperature + 0.25 * tint]
}

// ---------------------------------------------------------------------------------------------
// Smooth curves

/// Piecewise monotone cubic Hermite curve (Fritsch-Carlson): it passes through the points
/// without overshooting between them.
#[derive(Clone, Debug, PartialEq)]
pub struct Spline {
    xs: Vec<f32>,
    ys: Vec<f32>,
    ms: Vec<f32>,
    /// Outside the points: extended as a straight line (tone) or flat (value).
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

    /// Tone curve: neutral without at least two points, extended as a straight line.
    pub fn tone(points: &[[f32; 2]]) -> Option<Spline> {
        let s = Spline::build(points.to_vec(), true, false)?;
        let identity = s.xs.iter().zip(&s.ys).all(|(x, y)| (x - y).abs() < 1e-6);
        (!identity).then_some(s)
    }

    /// Value curve (½ = neutral), possibly circular (hue).
    pub fn value(points: &[[f32; 2]], periodic: bool) -> Option<Spline> {
        if points.iter().all(|p| (p[1] - 0.5).abs() < 1e-6) {
            return None;
        }
        match points {
            [] => None,
            [p] => Spline::build(vec![[0.0, p[1]], [1.0, p[1]]], false, false),
            _ if periodic => {
                // Points copied on both sides: the curve closes without a break.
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

/// 1D or 3D LUT (Adobe / Resolve `.cube` format).
#[derive(Clone, Debug, PartialEq)]
pub struct Lut {
    pub title: String,
    pub size: usize,
    pub three_d: bool,
    pub min: [f32; 3],
    pub max: [f32; 3],
    /// 3D: red fastest, then green, then blue.
    pub data: Vec<[f32; 3]>,
}

fn triple(words: &[&str]) -> Option<[f32; 3]> {
    let number = |w: &str| w.parse::<f32>().ok().filter(|v| v.is_finite());
    match words {
        [a, b, c, ..] => Some([number(a)?, number(b)?, number(c)?]),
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
            let bad = || rveg_core::tr!("line {n} is unreadable: “{text}”", n = n + 1, text = line);
            match words[0] {
                "TITLE" => title = line[5..].trim().trim_matches('"').to_owned(),
                "LUT_3D_SIZE" | "LUT_1D_SIZE" => {
                    size = Some(words.get(1).and_then(|s| s.parse::<usize>().ok()).ok_or_else(bad)?);
                    three_d = words[0] == "LUT_3D_SIZE";
                }
                "DOMAIN_MIN" => min = triple(&words[1..]).ok_or_else(bad)?,
                "DOMAIN_MAX" => max = triple(&words[1..]).ok_or_else(bad)?,
                "LUT_1D_INPUT_RANGE" | "LUT_3D_INPUT_RANGE" => {
                    let ends = [words.get(1), words.get(2)].map(|w| w.and_then(|w| w.parse::<f32>().ok()).filter(|v| v.is_finite()));
                    let [Some(lo), Some(hi)] = ends else { return Err(bad().to_string()) };
                    (min, max) = ([lo; 3], [hi; 3]);
                }
                w if w.starts_with(|c: char| c.is_ascii_digit() || matches!(c, '-' | '+' | '.')) => data.push(triple(&words).ok_or_else(bad)?),
                _ => {} // unknown keyword: ignored, as other software does
            }
        }
        let size = size.ok_or_else(|| rveg_core::tr!("LUT_3D_SIZE or LUT_1D_SIZE missing").to_owned())?;
        if !(2..=256).contains(&size) {
            return Err(rveg_core::tr!("invalid LUT size: {size}", size = size));
        }
        let expected = if three_d { size * size * size } else { size };
        if data.len() != expected {
            return Err(rveg_core::tr!("{count} values instead of {expected}", count = data.len(), expected = expected));
        }
        if (0..3).any(|i| max[i] <= min[i]) {
            return Err(rveg_core::tr!("invalid LUT domain").into());
        }
        Ok(Lut { title, size, three_d, min, max, data })
    }

    /// `.cube` text.
    pub fn to_cube(&self) -> String {
        let mut s = String::new();
        if !self.title.is_empty() {
            s.push_str(&format!("TITLE \"{}\"\n", self.title.replace('"', "'")));
        }
        s.push_str(&format!("# Created by Rustyveg\n{} {}\n", if self.three_d { "LUT_3D_SIZE" } else { "LUT_1D_SIZE" }, self.size));
        if self.min != [0.0; 3] || self.max != [1.0; 3] {
            s.push_str(&format!("DOMAIN_MIN {} {} {}\nDOMAIN_MAX {} {} {}\n", self.min[0], self.min[1], self.min[2], self.max[0], self.max[1], self.max[2]));
        }
        for c in &self.data {
            s.push_str(&format!("{:.6} {:.6} {:.6}\n", c[0], c[1], c[2]));
        }
        s
    }

    /// Transformed color (input brought back to the LUT's domain).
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
        // Tetrahedral interpolation: 4 cube vertices, according to the order of the fractions.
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

/// LUTs read from disk (path, modification date, result).
type LutFile = (PathBuf, Option<SystemTime>, Result<Arc<Lut>, String>);
static FILES: Mutex<Vec<LutFile>> = Mutex::new(Vec::new());

/// Reads a `.cube` file (kept in memory as long as it does not change on disk).
pub fn load_cube(path: &Path) -> Result<Arc<Lut>, String> {
    let modified = std::fs::metadata(path).and_then(|m| m.modified()).ok();
    let mut files = FILES.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((_, m, r)) = files.iter().find(|(p, _, _)| p == path) {
        if *m == modified {
            return r.clone();
        }
    }
    let r = std::fs::read_to_string(path).map_err(|e| rveg_core::tr!("{file}: {error}", file = path.display(), error = e)).and_then(|t| Lut::parse_cube(&t)).map(Arc::new);
    files.retain(|(p, _, _)| p != path);
    files.push((path.to_owned(), modified, r.clone()));
    if files.len() > 16 {
        drop(files.remove(0));
    }
    r
}

// ---------------------------------------------------------------------------------------------
// Evaluation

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
            // Grays do not move: the effect follows the saturation.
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

/// Log wheels in ACEScct: shadows, midtones, highlights, low and high ranges.
type LogWheels = ([f32; 3], [f32; 3], [f32; 3], f32, f32);

/// Grade evaluated at an instant: ready to process pixels.
pub struct GradeOp {
    input: ColorSpace,
    data_levels: bool,
    to_ap1: M3,
    to_709: M3,
    /// Steps 2 to 5 (skipped for a Rec.709 source with no scene adjustment).
    scene: bool,
    lin_gain: [f32; 3],
    cct: bool,
    offset: [f32; 3],
    contrast: f32,
    pivot: f32,
    log_wheels: Option<LogWheels>,
    rendering: Rendering,
    filmic: bool,
    /// Rendering to an HDR output (replaces the SDR filmic).
    hdr: Option<HdrRender>,
    /// Lift, gain, 1 / gamma.
    lgg: Option<([f32; 3], [f32; 3], [f32; 3])>,
    tone: Option<[Option<Spline>; 4]>,
    color: Option<ColorStage>,
    lut: Option<(Arc<Lut>, f32, LutStage)>,
    mix: f32,
    /// The primary correction changes nothing.
    base_identity: bool,
    layers: Vec<LayerOp>,
    identity: bool,
}

impl GradeOp {
    /// `detected`: space detected in the source file; `lut`: the LUT of `g.lut`, already read.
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
            rendering: g.rendering,
            filmic,
            hdr: None,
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

    /// For an HDR output (`None`: SDR, nothing changes). "Scene" sources (log, HLG, PQ) then
    /// aim for the peak instead of SDR white: PQ passes as is, HLG through the BT.2100 OOTF,
    /// log through a soft shoulder; 18% gray lands on 26 cd/m² (BT.2408). SDR sources
    /// do not change: their white becomes the reference white.
    pub fn for_output(mut self, hdr: Option<&Hdr>) -> GradeOp {
        let Some(h) = hdr else { return self };
        if !self.scene {
            return self;
        }
        let scene_referred = self.input.is_scene_referred();
        let scale = if scene_referred { PQ_SCENE_NITS / REFERENCE_WHITE } else { 1.0 };
        let p = h.peak_relative();
        self.hdr = Some(match self.rendering {
            Rendering::None => HdrRender::Linear(scale),
            Rendering::Filmic => HdrRender::Shoulder(scale, p),
            Rendering::Auto => match self.input {
                ColorSpace::Pq => HdrRender::Linear(scale),
                ColorSpace::Hlg => HdrRender::Hlg { peak: h.peak, gamma: h.hlg_gamma() },
                _ if scene_referred => HdrRender::Shoulder(scale, p),
                _ => HdrRender::Linear(scale),
            },
        });
        self
    }

    /// Changes no pixel.
    pub fn is_identity(&self) -> bool {
        self.identity
    }

    /// Changes the image, or shows the mask `view` of one of its layers.
    pub fn changes(&self, view: Option<MaskView>) -> bool {
        !self.identity || view.is_some_and(|v| self.layers.iter().any(|l| l.index == v.layer))
    }

    /// Effective input space.
    pub fn input(&self) -> ColorSpace {
        self.input
    }

    /// Linear light (AP1) of a source color, before exposure and white balance.
    pub fn input_linear(&self, src: [f32; 3]) -> [f32; 3] {
        let mut c = src;
        if let Some((lut, k, LutStage::Source)) = &self.lut {
            c = mix3(c, lut.apply(c), *k);
        }
        mul3(&self.to_ap1, c.map(|v| self.input.decode(self.input.signal(v, self.data_levels))))
    }

    /// Straight source color → color graded by the primary correction (layers, which depend on the
    /// pixel's position and its neighbors, are not included).
    pub fn pixel(&self, src: [f32; 3]) -> [f32; 3] {
        if self.mix == 0.0 || self.base_identity {
            return src;
        }
        let c = self.base(src);
        if self.mix < 1.0 { mix3(src, c, self.mix) } else { c }
    }

    /// Primary correction, without the intensity blend.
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
            match self.hdr {
                Some(h) => lin = h.apply(lin),
                None if self.filmic => lin = lin.map(filmic),
                None => {}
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

    /// Source color that gives `out` (numerical inversion); `None` if the grade destroys the
    /// information (zero saturation…).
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

    /// 3D LUT of the primary correction (`size`³ points over 0..1).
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

    /// The passes that grade a picture `h` pixels high on the graphics card, as [`GradeOp::apply_with`]
    /// does on the processor.
    pub fn gpu(&self, h: u32, view: Option<MaskView>) -> Grading {
        let view = self.shown(view);
        let mut base = self.gpu_block(Vec::new());
        let plain = view.is_none() && self.layers.iter().all(LayerOp::is_noop);
        if plain {
            return Grading { base, groups: Vec::new(), view: None, mix: self.mix, plain };
        }
        // Straight colors, at full strength: that of the grade scales the layers too, at the end.
        (base.params[71], base.params[112]) = (1.0, 1.0);
        let (groups, shown) = layer_passes(&self.layers, h, view);
        Grading { base, groups, view: shown, mix: if view.is_some() { 1.0 } else { self.mix }, plain }
    }

    /// The mask to show, if it is that of an active layer.
    fn shown(&self, view: Option<MaskView>) -> Option<MaskView> {
        view.filter(|v| self.layers.iter().any(|l| l.index == v.layer))
    }

    /// Settings of the `grade` GPU pass (layout described in `wgsl/grade.wgsl`); its tables come after
    /// `t`, which the pass reads for something else.
    pub(crate) fn gpu_block(&self, mut t: Vec<f32>) -> crate::gpu::Block {
        let mut p = vec![0.0f32; 113];
        let flag = |b: bool| if b { 1.0 } else { 0.0 };
        fn put(p: &mut [f32], i: usize, v: [f32; 3]) {
            p[i..i + 3].copy_from_slice(&v);
        }
        for r in 0..3 {
            put(&mut p, 3 * r, self.to_ap1[r]);
            put(&mut p, 9 + 3 * r, self.to_709[r]);
        }
        put(&mut p, 18, self.lin_gain);
        put(&mut p, 21, self.offset);
        (p[24], p[25]) = (self.contrast, self.pivot);
        if let Some((s, m, h, lo, hi)) = self.log_wheels {
            put(&mut p, 26, s);
            put(&mut p, 29, m);
            put(&mut p, 32, h);
            (p[35], p[36], p[42]) = (lo, hi, 1.0);
        }
        p[37] = self.input.gpu_id() as f32;
        p[38] = flag(self.data_levels);
        p[39] = flag(self.input.code_domain());
        p[40] = flag(self.scene);
        p[41] = flag(self.cct);
        (p[43], p[44], p[45]) = match self.hdr {
            Some(HdrRender::Linear(k)) => (2.0, k, 0.0),
            Some(HdrRender::Shoulder(k, peak)) => (3.0, k, peak),
            Some(HdrRender::Hlg { peak, gamma }) => (4.0, peak, gamma),
            None if self.filmic => (1.0, 0.0, 0.0),
            None => (0.0, 0.0, 0.0),
        };
        if let Some((lift, gain, inv_gamma)) = self.lgg {
            p[46] = 1.0;
            put(&mut p, 47, lift);
            put(&mut p, 50, gain);
            put(&mut p, 53, inv_gamma);
        }
        // Curves: points, slopes, then the header (start in the tables, number of points,
        // extended, circular).
        let mut curve = |p: &mut [f32], k: usize, s: &Option<Spline>| {
            if let Some(s) = s {
                let h = 76 + 4 * k;
                (p[h], p[h + 1], p[h + 2], p[h + 3]) = (t.len() as f32, s.xs.len() as f32, flag(s.extend), flag(s.periodic));
                t.extend(s.xs.iter().chain(&s.ys).chain(&s.ms));
            }
        };
        if let Some(tone) = &self.tone {
            p[56] = 1.0;
            for (k, s) in tone.iter().enumerate() {
                curve(&mut p, k, s);
            }
        }
        if let Some(c) = &self.color {
            (p[57], p[58], p[59]) = (1.0, c.saturation, c.vibrance);
            for (k, s) in [&c.hue_hue, &c.hue_sat, &c.hue_lum, &c.lum_sat, &c.sat_sat].into_iter().enumerate() {
                curve(&mut p, 4 + k, s);
            }
        }
        if let Some((lut, k, stage)) = &self.lut {
            p[60] = match stage {
                LutStage::Source => 1.0,
                LutStage::Output => 2.0,
            };
            (p[61], p[62], p[63]) = (*k, lut.size as f32, flag(lut.three_d));
            put(&mut p, 64, lut.min);
            put(&mut p, 67, lut.max);
            p[70] = t.len() as f32;
            t.extend(lut.data.iter().flatten());
        }
        (p[71], p[72]) = (self.mix, flag(self.base_identity));
        put(&mut p, 73, *AP1_LUMA);
        crate::gpu::Block { params: p, tables: t }
    }

    /// Grades a frame (premultiplied alpha preserved); a large frame is shared between
    /// the cores.
    pub fn apply(&self, frame: &mut Frame) {
        self.apply_with(frame, None);
    }

    /// Like [`GradeOp::apply`]; with `view`, shows a layer's mask (or the image entering it)
    /// instead of the result.
    pub fn apply_with(&self, frame: &mut Frame, view: Option<MaskView>) {
        let view = self.shown(view);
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

    /// Primary correction then layers (which need the whole frame: mask blur,
    /// windows).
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
        // 18% grays published by the manufacturers (10-bit code values / 1023).
        assert!((ColorSpace::SLog3.encode(0.18) - 420.0 / 1023.0).abs() < 1e-3);
        assert!((ColorSpace::VLog.encode(0.18) - 0.4232).abs() < 1e-3);
        assert!((ColorSpace::LogC3.encode(0.18) - 0.3910).abs() < 1e-3);
        assert!((ColorSpace::AcesCct.encode(0.18) - GREY_CCT).abs() < 1e-5);
        // HLG: 38% = gray, 75% = diffuse white.
        assert!((ColorSpace::Hlg.decode(0.38) - 0.18).abs() < 0.005);
        assert!((ColorSpace::Hlg.decode(0.75) - 0.99).abs() < 0.02);
        // Recent logs (published grays, or fixed by construction: 1/3 for Log3G10).
        assert!((ColorSpace::LogC4.encode(0.18) - 0.278_396).abs() < 1e-4);
        assert!((ColorSpace::FLog.encode(0.18) - 470.0 / 1023.0).abs() < 1e-3);
        assert!((ColorSpace::Log3G10.encode(0.18) - 1.0 / 3.0).abs() < 1e-4);
        assert!((ColorSpace::DavinciIntermediate.encode(0.18) - 0.336).abs() < 1e-3);
        assert!((ColorSpace::BmdFilm5.encode(0.18) - 0.3836).abs() < 1e-3);
        assert!((ColorSpace::AppleLog.encode(0.18) - 0.4883).abs() < 1e-3);
        // Curves continuous at their joins (a step would show in the shadows).
        for (cs, cut) in [(ColorSpace::LogC4, -0.018_057), (ColorSpace::FLog, 0.000_89), (ColorSpace::FLog2, 0.000_889), (ColorSpace::AppleLog, 0.01), (ColorSpace::BmdFilm5, 0.005), (ColorSpace::DavinciIntermediate, 0.002_624_09), (ColorSpace::Log3G10, -0.01)] {
            let (a, b) = (cs.encode(cut - 1e-5), cs.encode(cut + 1e-5));
            assert!((a - b).abs() < 1e-3, "{cs:?} : {a} / {b}");
        }
    }

    #[test]
    fn hdr_output_passes_hdr_sources_through_and_puts_sdr_white_at_203_nits() {
        let pq = Hdr::default();
        let hlg = Hdr { transfer: HdrTransfer::Hlg, peak: 1000.0 };
        // A PQ (or HLG) source with no adjustment comes out identical in a PQ (or HLG) project.
        for (input, out) in [(ColorSpace::Pq, pq), (ColorSpace::Hlg, hlg)] {
            let op = GradeOp::new(&Grade::default(), Time::ZERO, input, None).for_output(Some(&out));
            for s in [[0.3, 0.5, 0.7], [0.62, 0.62, 0.62], [0.1, 0.05, 0.2], [0.0, 0.0, 0.0]] {
                let back = out.encode(op.pixel(s));
                assert!(close(back, s, 2e-3), "{input:?} : {s:?} → {back:?}");
            }
        }
        // SDR white (titles, generators) = reference white: PQ 58%, HLG 75% (BT.2408).
        assert!(close(pq.encode([1.0; 3]), [0.5807; 3], 1e-3), "{:?}", pq.encode([1.0; 3]));
        assert!(close(hlg.encode([1.0; 3]), [0.75; 3], 3e-3), "{:?}", hlg.encode([1.0; 3]));
        // Round trip: decode ∘ encode = identity below the peak, non-Rec.709 colors included.
        for out in [pq, hlg] {
            for c in [[0.4, 0.2, 0.9], [1.5, 1.2, 1.0], [-0.05, 0.8, 0.3]] {
                assert!(close(out.decode(out.encode(c)), c, 3e-3), "{out:?} {c:?} → {:?}", out.decode(out.encode(c)));
            }
            // Beyond the peak: clipped.
            assert!(close(out.encode([5.0; 3]), out.encode([out.peak_value(); 3]), 1e-4));
        }
        // Log: 18% gray lands on 26 cd/m², an extreme highlight stays under the peak.
        let op = GradeOp::new(&Grade::default(), Time::ZERO, ColorSpace::SLog3, None).for_output(Some(&pq));
        let grey = op.pixel([ColorSpace::SLog3.encode(0.18); 3].map(|v| (v * 1023.0 - 64.0) / 876.0));
        assert!((Hdr::nits(grey[1]) - 26.0).abs() < 1.0, "{}", Hdr::nits(grey[1]));
        let hot = op.pixel([ColorSpace::SLog3.encode(40.0); 3].map(|v| (v * 1023.0 - 64.0) / 876.0));
        let nits = Hdr::nits(hot[1]);
        assert!(nits > 850.0 && nits <= 1000.0, "{nits}");
        // Without HDR output, nothing changes (SDR filmic).
        let sdr = GradeOp::new(&Grade::default(), Time::ZERO, ColorSpace::SLog3, None).for_output(None);
        assert!(sdr.pixel([0.9; 3])[0] < 1.0);
    }

    #[test]
    fn hdr_preview_rolls_highlights_off_below_white() {
        let h = Hdr::default();
        let mid = [0.5, 0.4, 0.3];
        assert_eq!(h.to_sdr(mid), mid);
        let peak = h.to_sdr([h.peak_value(); 3]);
        assert!(close(peak, [1.0; 3], 1e-3), "{peak:?}");
        let mut last = 0.0;
        for i in 0..=40 {
            let v = i as f32 / 40.0 * h.peak_value();
            let o = h.to_sdr([v; 3])[0];
            assert!(o >= last - 1e-6 && o <= 1.0 + 1e-4, "{v} → {o}");
            last = o;
        }
        assert!((PREVIEW_KNEE_VALUE - display_encode(PREVIEW_KNEE)).abs() < 1e-6);
        // The eyedropper finds the image color under the preview.
        for c in [[0.5, 0.4, 0.3], [1.2, 0.9, 0.5], [1.8, 1.7, 1.6], [0.95, 0.95, 0.95]] {
            assert!(close(h.from_sdr(h.to_sdr(c)), c, 2e-3), "{c:?} → {:?}", h.from_sdr(h.to_sdr(c)));
        }
        // Hue preserved: the ratio of the linear components does not change.
        let c = h.to_sdr([1.6, 1.2, 0.8]).map(display_decode);
        let src = [1.6f32, 1.2, 0.8].map(display_decode);
        assert!((c[1] / c[0] - src[1] / src[0]).abs() < 1e-3);
    }

    #[test]
    fn gamut_matrices_keep_white_and_match_aces() {
        let m = conversion(&REC709, &AP1);
        assert!(close(mul3(&m, [1.0; 3]), [1.0; 3], 1e-4));
        // Published Rec.709 → AP1 matrix (Bradford).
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
        // No short-circuited identity: zero exposure and a temperature back at 0 must not change
        // anything either, up to the exact computation.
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
        // A wheel pushed toward red (top left) reddens the image.
        let red = at(&|g| g.gain = Envelope::constant(Wheel { x: -0.1, y: 0.6, master: 0.0 }));
        assert!(red[0] > 0.55 && red[1] < 0.5 && red[2] < 0.5);
        // Contrast moves values away from the pivot (18% gray) without touching the pivot itself.
        let pivot = 0.18f32.powf(1.0 / 2.4);
        let g = Grade { contrast: Envelope::constant(1.5), ..Grade::default() };
        let op = GradeOp::new(&g, Time::ZERO, ColorSpace::Rec709, None);
        assert!(close(op.pixel([pivot; 3]), [pivot; 3], 1e-3));
        assert!(op.pixel([0.8; 3])[0] > 0.8 && op.pixel([0.2; 3])[0] < 0.2);
        // Desaturating keeps the luminance.
        let c = [0.8, 0.3, 0.2];
        let g = Grade { saturation: Envelope::constant(0.0), ..Grade::default() };
        let o = GradeOp::new(&g, Time::ZERO, ColorSpace::Rec709, None).pixel(c);
        assert!(close(o, [luma709(c); 3], 1e-4));
    }

    #[test]
    fn log_footage_is_rendered_for_the_screen() {
        // An 18% gray shot in S-Log3 comes out as mid gray on screen, and the diffuse white
        // is softened but not clipped.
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
        // Extended beyond 1: no clipping.
        assert!(s.eval(1.2) > 1.0);
        assert!(Spline::tone(&[[0.0, 0.0], [1.0, 1.0]]).is_none());
        // Hue curve: it wraps around.
        let h = Spline::value(&[[0.0, 0.8], [0.5, 0.5]], true).unwrap();
        assert!((h.eval(0.999) - h.eval(0.0)).abs() < 0.02);
        assert!(Spline::value(&[[0.3, 0.5]], true).is_none());
    }

    #[test]
    fn hue_curves_only_touch_the_chosen_hue() {
        let mut g = Grade::default();
        // Hue / Saturation: the reds desaturated, the rest intact.
        g.curves.hue_sat = vec![[0.0, 0.0], [0.15, 0.5], [0.85, 0.5]];
        let op = GradeOp::new(&g, Time::ZERO, ColorSpace::Rec709, None);
        let red = op.pixel([0.8, 0.2, 0.2]);
        assert!((red[0] - red[1]).abs() < 0.02, "{red:?}");
        let blue = [0.2, 0.3, 0.8];
        assert!(close(op.pixel(blue), blue, 1e-3));
        // Hue / Hue: a half turn changes red into cyan.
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
        for damaged in ["0 0 0\n1e99 1 1\n", "DOMAIN_MAX 1 inf 1\n0 0 0\n1 1 1\n", "DOMAIN_MIN NaN 0 0\n0 0 0\n1 1 1\n", "LUT_1D_INPUT_RANGE NaN 1\n0 0 0\n1 1 1\n"] {
            assert!(Lut::parse_cube(&format!("LUT_1D_SIZE 2\n{damaged}")).is_err(), "{damaged}");
        }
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
        let cast = [0.55, 0.5, 0.38]; // yellowish gray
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

    #[test]
    fn every_setting_has_its_name() {
        let moving = |g: &Grade| {
            let numbers = Grade::NUMBERS.iter().filter(|n| g.number(n).is_some_and(|e| !e.is_constant()));
            numbers.chain(Grade::WHEELS.iter().filter(|n| g.wheel(n).is_some_and(|e| !e.is_constant()))).copied().collect::<Vec<_>>()
        };
        let whole = Grade { lut: Some(LutRef { path: String::new(), intensity: Envelope::constant(1.0), stage: LutStage::Output }), ..Grade::default() };
        for name in Grade::NUMBERS {
            let mut g = whole.clone();
            g.number_mut(name).unwrap().insert(rveg_core::Keyframe::new(Time::from_seconds(1.0), 0.3, rveg_core::Curve::Linear));
            assert_eq!((moving(&g), g.is_animated()), (vec![name], true));
        }
        for name in Grade::WHEELS {
            let mut g = whole.clone();
            g.wheel_mut(name).unwrap().insert(rveg_core::Keyframe::new(Time::from_seconds(1.0), Wheel::ZERO, rveg_core::Curve::Linear));
            assert_eq!((moving(&g), g.is_animated()), (vec![name], true));
        }
        assert!(Grade::default().number("lut").is_none() && whole.number("lift").is_none() && whole.wheel("tint").is_none());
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
        eprintln!("full: {:.1} ns/pixel ({acc})", t0.elapsed().as_nanos() as f64 / n as f64);
        let simple = GradeOp::new(&Grade { exposure: Envelope::constant(0.5), ..Grade::default() }, Time::ZERO, ColorSpace::Rec709, None);
        let t0 = std::time::Instant::now();
        for k in 0..n {
            acc += simple.pixel([(k % 997) as f32 / 997.0, 0.5, 0.25])[0];
        }
        eprintln!("exposure only: {:.1} ns/pixel ({acc})", t0.elapsed().as_nanos() as f64 / n as f64);
        let mut frame = Frame::from_fn(1920, 1080, |x, y| Rgba::rgb(x as f32 / 1920.0, y as f32 / 1080.0, 0.4));
        let t0 = std::time::Instant::now();
        op.apply(&mut frame);
        eprintln!("1080p frame, all cores: {:.1} ms", t0.elapsed().as_secs_f64() * 1000.0);
        // Two layers: a secondary (blurred qualifier) and a window, in parallel.
        use crate::secondary::{Layer, Qualifier, Window, WindowKind};
        let skin = Layer { qualifier: Some(Qualifier { blur: 1.0, hue_center: 0.05, ..Qualifier::default() }), correction: Grade { saturation: Envelope::constant(0.8), ..Grade::default() }, ..Layer::default() };
        let sky = Layer { parallel: true, windows: vec![Window::new(WindowKind::Gradient), Window::new(WindowKind::Polygon)], correction: Grade { exposure: Envelope::constant(-0.5), ..Grade::default() }, ..Layer::default() };
        let layered = GradeOp::new(&Grade { layers: vec![skin, sky], ..g }, Time::ZERO, ColorSpace::Rec709, None);
        let mut frame = Frame::from_fn(1920, 1080, |x, y| Rgba::rgb(x as f32 / 1920.0, y as f32 / 1080.0, 0.4));
        let t0 = std::time::Instant::now();
        layered.apply(&mut frame);
        eprintln!("with two layers (blurred secondary, windows): {:.1} ms", t0.elapsed().as_secs_f64() * 1000.0);
    }
}

