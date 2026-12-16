//! Sources vidéo et « générateurs de médias ».
//!
//! [`VideoSource`] est le contrat de tout média vidéo : accès **aléatoire** à n'importe quelle image
//! par son numéro. Le futur décodeur FFmpeg (hors processus, avec cache d'images) l'implémentera
//! aussi ; en attendant, la démo utilise des générateurs synthétiques.

use std::f32::consts::{PI, TAU};
use std::fmt::Debug;
use std::sync::Arc;

use rveg_core::{FrameRate, ParamSpec, Params, PluginInfo, Time};

use crate::draw::{fill_circle, fill_rect, stroke_circle, stroke_line};
use crate::text::{draw_text, text_height, text_width};
use crate::{Frame, Rgba};

pub trait VideoSource: Debug + Send + Sync {
    /// Taille native en pixels.
    fn size(&self) -> (u32, u32);
    /// Cadence native (une image fixe en a une aussi : celle du projet).
    fn frame_rate(&self) -> FrameRate;
    /// Durée du média ; `None` pour un générateur sans fin.
    fn duration(&self) -> Option<Time>;
    /// Image numéro `index`, sans dépendre des images précédentes.
    fn frame(&self, index: i64) -> Frame;
    /// Petite image pour la timeline. Un décodeur peut la produire à part, sans déranger la
    /// lecture en cours ; appelée hors du fil de l'interface.
    fn thumbnail(&self, index: i64, width: u32, height: u32) -> Frame {
        self.frame(index).downscale(width.max(1), height.max(1))
    }
    /// Espace de couleur repéré dans le fichier (HDR, Rec.2020) ; Rec.709 par défaut.
    fn color_space(&self) -> crate::color::ColorSpace {
        crate::color::ColorSpace::Rec709
    }
}

/// Couleur unie (« Solid Color »).
#[derive(Debug, Clone)]
pub struct SolidColor {
    pub width: u32,
    pub height: u32,
    pub color: Rgba,
}

impl VideoSource for SolidColor {
    fn size(&self) -> (u32, u32) {
        (self.width, self.height)
    }
    fn frame_rate(&self) -> FrameRate {
        FrameRate::FPS_30
    }
    fn duration(&self) -> Option<Time> {
        None
    }
    fn frame(&self, _: i64) -> Frame {
        Frame::filled(self.width, self.height, self.color)
    }
}

/// Image fixe (photo importée) : rendue une fois, servie à chaque image.
#[derive(Debug, Clone)]
pub struct StillImage {
    pub image: Frame,
}

impl VideoSource for StillImage {
    fn size(&self) -> (u32, u32) {
        self.image.size()
    }
    fn frame_rate(&self) -> FrameRate {
        FrameRate::FPS_30
    }
    fn duration(&self) -> Option<Time> {
        None
    }
    fn frame(&self, _: i64) -> Frame {
        self.image.clone()
    }
}

/// Carton de titre : texte centré sur fond transparent (« Titres et texte »).
#[derive(Debug, Clone)]
pub struct TextCard {
    image: Frame,
}

impl TextCard {
    pub fn new(width: u32, height: u32, text: &str, scale: u32, color: Rgba, background: Rgba) -> TextCard {
        let mut image = Frame::new(width, height);
        let (tw, th) = (text_width(text, scale) as i64, text_height(scale) as i64);
        let (x, y) = ((width as i64 - tw) / 2, height as i64 - th - height as i64 / 8);
        let pad = 3 * scale as i64;
        fill_rect(&mut image, x - pad, y - pad, x + tw + pad, y + th + pad, background);
        draw_text(&mut image, x, y, scale, color, text);
        TextCard { image }
    }
}

impl VideoSource for TextCard {
    fn size(&self) -> (u32, u32) {
        self.image.size()
    }
    fn frame_rate(&self) -> FrameRate {
        FrameRate::FPS_30
    }
    fn duration(&self) -> Option<Time> {
        None
    }
    fn frame(&self, _: i64) -> Frame {
        self.image.clone()
    }
}

/// Mire « horloge » : une aiguille fait un tour par seconde de média, une balle traverse l'écran
/// en deux secondes et le numéro de l'image source est affiché. Idéale pour vérifier la vélocité
/// (ralenti, arrêt, marche arrière) et le flou de mouvement.
#[derive(Debug, Clone)]
pub struct ClockPattern {
    pub width: u32,
    pub height: u32,
    pub rate: FrameRate,
    pub accent: Rgba,
}

impl VideoSource for ClockPattern {
    fn size(&self) -> (u32, u32) {
        (self.width, self.height)
    }
    fn frame_rate(&self) -> FrameRate {
        self.rate
    }
    fn duration(&self) -> Option<Time> {
        None
    }
    fn frame(&self, index: i64) -> Frame {
        let (w, h) = (self.width as f32, self.height as f32);
        let t = self.rate.time_of_frame(index).seconds() as f32;
        let mut f = Frame::from_fn(self.width, self.height, |x, y| {
            let v = 0.10 + 0.08 * (y as f32 / h);
            let grid = (x % 40 == 0 || y % 40 == 0) as u8 as f32 * 0.05;
            Rgba::rgb(v * 0.6 + grid, v * 0.7 + grid, v + grid)
        });
        let (cx, cy, r) = (w * 0.5, h * 0.46, h * 0.3);
        stroke_circle(&mut f, cx, cy, r, 3.0, Rgba::WHITE);
        for i in 0..12 {
            let a = i as f32 / 12.0 * TAU;
            let (s, c) = a.sin_cos();
            stroke_line(&mut f, (cx + s * r * 0.85, cy - c * r * 0.85), (cx + s * r, cy - c * r), 2.0, Rgba::WHITE);
        }
        let angle = t.rem_euclid(1.0) * TAU;
        let (s, c) = angle.sin_cos();
        stroke_line(&mut f, (cx, cy), (cx + s * r * 0.9, cy - c * r * 0.9), 5.0, self.accent);
        fill_circle(&mut f, cx, cy, 7.0, self.accent);
        let bx = (t / 2.0).rem_euclid(1.0) * (w + 60.0) - 30.0;
        let by = h * 0.86 + (t * PI * 2.0).sin() * h * 0.03;
        fill_circle(&mut f, bx, by, 16.0, Rgba::hex(0xFFD23F));
        let label = format!("SRC {index:04}  {t:6.3}S");
        draw_text(&mut f, 12, 12, 2, Rgba::WHITE, &label);
        f
    }
}

/// Plasma animé (somme de sinusoïdes) : beaucoup de couleurs et de détails, parfait pour juger
/// les effets colorimétriques, le flou et la netteté.
#[derive(Debug, Clone)]
pub struct Plasma {
    pub width: u32,
    pub height: u32,
    pub rate: FrameRate,
}

impl VideoSource for Plasma {
    fn size(&self) -> (u32, u32) {
        (self.width, self.height)
    }
    fn frame_rate(&self) -> FrameRate {
        self.rate
    }
    fn duration(&self) -> Option<Time> {
        None
    }
    fn frame(&self, index: i64) -> Frame {
        let t = self.rate.time_of_frame(index).seconds() as f32;
        let scale = 1.0 / self.height as f32;
        let mut f = Frame::from_fn(self.width, self.height, |x, y| {
            let (u, v) = (x as f32 * scale, y as f32 * scale);
            let a = (u * 9.0 + t * 1.3).sin()
                + (v * 7.0 - t * 1.1).sin()
                + ((u + v) * 6.0 + t * 0.7).sin()
                + ((u * u + v * v).sqrt() * 12.0 - t * 2.0).sin();
            let p = a * 0.25 * PI;
            Rgba::rgb(
                0.5 + 0.5 * p.sin(),
                0.5 + 0.5 * (p + TAU / 3.0).sin(),
                0.5 + 0.5 * (p + 2.0 * TAU / 3.0).sin(),
            )
        });
        // Fines lignes nettes : le flou et la netteté se voient tout de suite.
        for i in 0..8 {
            let x = (i as f32 + 0.5) * self.width as f32 / 8.0;
            stroke_line(&mut f, (x, 0.0), (x, self.height as f32), 1.0, Rgba::with_alpha(1.0, 1.0, 1.0, 0.6));
        }
        f
    }
}

/// Paysage synthétique haute définition (ciel, soleil, montagnes, lac) : la « photo » de la démo
/// Pan/Crop. Rendu une seule fois puis servi par [`StillImage`].
pub fn landscape(width: u32, height: u32) -> Frame {
    let (w, h) = (width as f32, height as f32);
    let horizon = h * 0.62;
    let ridge = |x: f32, amp: f32, freq: f32, phase: f32, base: f32| {
        base - amp * (0.6 * (x * freq + phase).sin().abs() + 0.4 * (x * freq * 2.7 + phase * 1.7).sin())
    };
    let mut f = Frame::from_fn(width, height, |x, y| {
        let (xf, yf) = (x as f32 + 0.5, y as f32 + 0.5);
        let un = xf / w;
        if yf < horizon {
            let k = yf / horizon;
            let mut c = Rgba::rgb(0.10 + 0.75 * k, 0.20 + 0.45 * k, 0.45 + 0.15 * k);
            if yf > ridge(un, h * 0.18, 9.0, 1.3, horizon - h * 0.05) {
                c = Rgba::rgb(0.30, 0.28, 0.42);
            }
            if yf > ridge(un, h * 0.12, 15.0, 0.4, horizon) {
                c = Rgba::rgb(0.12, 0.22, 0.18);
            }
            c
        } else {
            let k = (yf - horizon) / (h - horizon);
            let ripple = 0.03 * ((yf * 0.35).sin() * (xf * 0.02).cos());
            Rgba::rgb(0.55 - 0.35 * k + ripple, 0.45 - 0.25 * k + ripple, 0.45 - 0.10 * k + ripple)
        }
    });
    let (sx, sy, sr) = (w * 0.73, h * 0.28, h * 0.07);
    for i in (1..=6).rev() {
        fill_circle(&mut f, sx, sy, sr * (1.0 + i as f32 * 0.35), Rgba::with_alpha(1.0, 0.8, 0.4, 0.06));
    }
    fill_circle(&mut f, sx, sy, sr, Rgba::hex(0xFFF1C1));
    // Reflet du soleil sur le lac.
    for i in 0..14 {
        let y = horizon + 8.0 + i as f32 * h * 0.02;
        let half = sr * (1.2 - i as f32 * 0.06);
        stroke_line(&mut f, (sx - half, y), (sx + half, y), 3.0, Rgba::with_alpha(1.0, 0.9, 0.6, 0.35));
    }
    f
}

/// Média hors ligne (fichier introuvable, décodeur en échec) : une mire rouge explicite plutôt
/// qu'un plantage — comme « Média hors ligne » dans les autres logiciels.
#[derive(Debug, Clone)]
pub struct OfflineMedia {
    image: Frame,
}

impl OfflineMedia {
    pub fn new(width: u32, height: u32, reason: &str) -> OfflineMedia {
        let mut image = Frame::from_fn(width, height, |x, y| {
            if (x / 24 + y / 24) % 2 == 0 { Rgba::hex(0x5A1010) } else { Rgba::hex(0x3A0A0A) }
        });
        let scale = (height / 120).max(1);
        let title = "MEDIA HORS LIGNE";
        let x = (width as i64 - text_width(title, scale * 2) as i64) / 2;
        draw_text(&mut image, x, height as i64 / 2 - 20 * scale as i64, scale * 2, Rgba::WHITE, title);
        let reason: String = reason.chars().take(60).collect();
        let x = (width as i64 - text_width(&reason, scale) as i64) / 2;
        draw_text(&mut image, x.max(4), height as i64 / 2 + 10 * scale as i64, scale, Rgba::hex(0xFFB0B0), &reason);
        OfflineMedia { image }
    }
}

impl VideoSource for OfflineMedia {
    fn size(&self) -> (u32, u32) {
        self.image.size()
    }
    fn frame_rate(&self) -> FrameRate {
        FrameRate::FPS_30
    }
    fn duration(&self) -> Option<Time> {
        None
    }
    fn frame(&self, _: i64) -> Frame {
        self.image.clone()
    }
}

/// Générateur de média sous forme de plug-in (« Générateurs de médias »).
pub trait VideoGenerator: Debug + Send + Sync {
    fn info(&self) -> &'static PluginInfo;
    /// Crée la source à la taille et à la cadence demandées.
    fn create(&self, p: &Params, width: u32, height: u32, rate: FrameRate) -> Arc<dyn VideoSource>;
}

#[derive(Debug)]
struct BuiltinGenerator {
    info: &'static PluginInfo,
    create: fn(&Params, u32, u32, FrameRate) -> Arc<dyn VideoSource>,
}

impl VideoGenerator for BuiltinGenerator {
    fn info(&self) -> &'static PluginInfo {
        self.info
    }
    fn create(&self, p: &Params, width: u32, height: u32, rate: FrameRate) -> Arc<dyn VideoSource> {
        (self.create)(p, width, height, rate)
    }
}

fn rgba(c: [f32; 4]) -> Rgba {
    Rgba::with_alpha(c[0], c[1], c[2], c[3])
}

static SOLID: PluginInfo = PluginInfo {
    id: "rveg.gen.solid",
    name: "Couleur unie",
    category: "Générateurs",
    params: &[ParamSpec::color("color", "Couleur", [0.1, 0.1, 0.12, 1.0])],
};
const CLOCK_RATES: &[&str] = &["30 i/s", "60 i/s", "120 i/s", "240 i/s"];
static CLOCK: PluginInfo = PluginInfo {
    id: "rveg.gen.clock",
    name: "Mire horloge",
    category: "Générateurs",
    params: &[
        ParamSpec::color("accent", "Couleur de l'aiguille", [1.0, 0.42, 0.21, 1.0]),
        ParamSpec::choice("rate", "Cadence", CLOCK_RATES, 3),
    ],
};
static PLASMA: PluginInfo = PluginInfo { id: "rveg.gen.plasma", name: "Plasma", category: "Générateurs", params: &[] };
static TEXT: PluginInfo = PluginInfo {
    id: "rveg.gen.text",
    name: "Texte",
    category: "Générateurs",
    params: &[
        ParamSpec::text("text", "Texte", "TITRE"),
        ParamSpec::float("size", "Taille", "", 1.0, 20.0, 4.0),
        ParamSpec::color("color", "Couleur", [1.0, 1.0, 1.0, 1.0]),
        ParamSpec::color("background", "Fond", [0.0, 0.0, 0.0, 0.55]),
    ],
};
static LANDSCAPE: PluginInfo = PluginInfo { id: "rveg.gen.landscape", name: "Paysage (photo test)", category: "Générateurs", params: &[] };
static CHECKER: PluginInfo = PluginInfo {
    id: "rveg.gen.checker",
    name: "Damier",
    category: "Générateurs",
    params: &[
        ParamSpec::float("cell", "Taille des cases", "px", 2.0, 512.0, 40.0),
        ParamSpec::color("a", "Couleur 1", [0.9, 0.9, 0.9, 1.0]),
        ParamSpec::color("b", "Couleur 2", [0.2, 0.2, 0.2, 1.0]),
    ],
};

/// Tous les générateurs intégrés.
pub fn builtin() -> Vec<Arc<dyn VideoGenerator>> {
    let g = |info: &'static PluginInfo, create: fn(&Params, u32, u32, FrameRate) -> Arc<dyn VideoSource>| -> Arc<dyn VideoGenerator> {
        Arc::new(BuiltinGenerator { info, create })
    };
    vec![
        g(&SOLID, |p, width, height, _| Arc::new(SolidColor { width, height, color: rgba(p.color("color")) })),
        g(&CLOCK, |p, width, height, _| {
            let rate = [FrameRate::FPS_30, FrameRate::FPS_60, FrameRate::FPS_120, FrameRate::FPS_240][p.choice("rate") as usize];
            Arc::new(ClockPattern { width, height, rate, accent: rgba(p.color("accent")) })
        }),
        g(&PLASMA, |_, width, height, rate| Arc::new(Plasma { width, height, rate })),
        g(&TEXT, |p, width, height, _| {
            let size = p.float("size", Time::ZERO).round() as u32;
            Arc::new(TextCard::new(width, height, p.text("text"), size, rgba(p.color("color")), rgba(p.color("background"))))
        }),
        g(&LANDSCAPE, |_, width, height, _| Arc::new(StillImage { image: landscape(width, height) })),
        g(&CHECKER, |p, width, height, _| {
            let cell = p.float("cell", Time::ZERO).max(1.0) as u32;
            let (a, b) = (rgba(p.color("a")), rgba(p.color("b")));
            Arc::new(StillImage { image: Frame::from_fn(width, height, |x, y| if (x / cell + y / cell) % 2 == 0 { a } else { b }) })
        }),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_generator_builds_with_defaults() {
        for g in builtin() {
            let v = rveg_core::params::defaults(g.info().params);
            let src = g.create(&Params::new(g.info().params, &v), 64, 36, FrameRate::FPS_30);
            assert_eq!(src.frame(3).size(), (64, 36), "{}", g.info().name);
        }
    }

    #[test]
    fn generators_are_random_access() {
        let clock = ClockPattern { width: 64, height: 36, rate: FrameRate::FPS_60, accent: Rgba::WHITE };
        // Même index → même image, quel que soit l'ordre des demandes.
        let a = clock.frame(17);
        let _ = clock.frame(3);
        assert_eq!(a, clock.frame(17));
        assert_ne!(clock.frame(0), clock.frame(30));
    }
}
