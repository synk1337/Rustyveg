//! Pan/Crop d'événement (priorité n°3).
//!
//! Comme dans Vegas, on anime un **cadre** posé sur l'image source (position du centre, largeur,
//! hauteur, rotation) ; ce que contient le cadre remplit l'image de sortie. Réduire le cadre
//! zoome, le déplacer panoramique, le tourner fait tourner l'image dans l'autre sens.
//! Les images clés utilisent les mêmes courbes que les enveloppes (Linear, Smooth, Hold…).
//!
//! Le rendu inverse la transformation pour chaque pixel de sortie, échantillonne la source en
//! bilinéaire et suréchantillonne quand le cadre est plus grand que la sortie (anti-crénelage
//! du dézoom, l'équivalent de la qualité « Optimale » de Vegas).

use rveg_core::{Envelope, Lerp, Time};

use crate::{Frame, Rgba};

/// Cadre de Pan/Crop, en pixels de la source.
#[derive(Copy, Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct CropRect {
    pub center_x: f64,
    pub center_y: f64,
    pub width: f64,
    pub height: f64,
    /// Rotation du cadre en degrés (sens horaire à l'écran).
    pub rotation: f64,
}

impl Lerp for CropRect {
    fn lerp(a: Self, b: Self, t: f64) -> Self {
        CropRect {
            center_x: f64::lerp(a.center_x, b.center_x, t),
            center_y: f64::lerp(a.center_y, b.center_y, t),
            width: f64::lerp(a.width, b.width, t),
            height: f64::lerp(a.height, b.height, t),
            rotation: f64::lerp(a.rotation, b.rotation, t),
        }
    }
}

impl CropRect {
    /// Toute la source, sans recadrage.
    pub fn full(src_w: u32, src_h: u32) -> CropRect {
        CropRect {
            center_x: src_w as f64 / 2.0,
            center_y: src_h as f64 / 2.0,
            width: src_w as f64,
            height: src_h as f64,
            rotation: 0.0,
        }
    }

    /// Cadre au ratio `out_aspect` qui contient toute la source (« Faire correspondre au
    /// rapport de sortie ») : la source apparaît entière, avec des bandes si besoin.
    pub fn fit(src_w: u32, src_h: u32, out_aspect: f64) -> CropRect {
        let mut r = CropRect::full(src_w, src_h);
        if r.width / r.height > out_aspect {
            r.height = r.width / out_aspect;
        } else {
            r.width = r.height * out_aspect;
        }
        r
    }

    /// Cadre au ratio `out_aspect` entièrement rempli par la source (recadrage, pas de bandes).
    pub fn fill(src_w: u32, src_h: u32, out_aspect: f64) -> CropRect {
        let mut r = CropRect::full(src_w, src_h);
        if r.width / r.height > out_aspect {
            r.width = r.height * out_aspect;
        } else {
            r.height = r.width / out_aspect;
        }
        r
    }

    /// Zoom avant d'un facteur `factor` (> 1 rapproche) autour du centre actuel.
    pub fn zoom(self, factor: f64) -> CropRect {
        CropRect { width: self.width / factor, height: self.height / factor, ..self }
    }

    /// Déplace le centre du cadre.
    pub fn centered_at(self, x: f64, y: f64) -> CropRect {
        CropRect { center_x: x, center_y: y, ..self }
    }

    /// Le même cadre, exprimé dans une source réduite d'un facteur `k` (aperçu basse résolution).
    pub fn scaled(self, k: f64) -> CropRect {
        CropRect { center_x: self.center_x * k, center_y: self.center_y * k, width: self.width * k, height: self.height * k, ..self }
    }

    pub fn rotated(self, degrees: f64) -> CropRect {
        CropRect { rotation: degrees, ..self }
    }
}

#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct PanCrop {
    /// Images clés du cadre (temps local à l'événement).
    pub frame: Envelope<CropRect>,
    /// `false` (défaut Vegas) : conserve les proportions, ajoute des bandes si le cadre n'a pas
    /// le ratio de la sortie. `true` : étire le contenu pour remplir la sortie.
    pub stretch_to_fill: bool,
}

impl PanCrop {
    pub fn new(frame: Envelope<CropRect>) -> PanCrop {
        PanCrop { frame, stretch_to_fill: false }
    }

    /// Réglage par défaut d'un nouvel événement : source entière, au ratio de la sortie.
    pub fn default_for(src: (u32, u32), out: (u32, u32)) -> PanCrop {
        PanCrop::new(Envelope::constant(CropRect::fit(src.0, src.1, out.0 as f64 / out.1 as f64)))
    }

    /// Rend l'image de sortie à l'instant local `t`.
    pub fn render(&self, src: &Frame, t: Time, out_w: u32, out_h: u32) -> Frame {
        render_rect(src, &self.frame.value_at(t), self.stretch_to_fill, out_w, out_h)
    }
}

/// Rend le contenu du cadre `rect` de `src` dans une image `out_w × out_h`.
pub fn render_rect(src: &Frame, rect: &CropRect, stretch: bool, out_w: u32, out_h: u32) -> Frame {
    // Pixels de sortie par pixel source.
    let (mut sx, mut sy) = (out_w as f64 / rect.width, out_h as f64 / rect.height);
    if !stretch {
        let s = sx.min(sy);
        (sx, sy) = (s, s);
    }
    let (sin, cos) = rect.rotation.to_radians().sin_cos();
    // Plus le cadre est grand devant la sortie, plus on prend d'échantillons (max 4×4).
    let n = ((1.0 / sx.min(sy)).ceil() as usize).clamp(1, 4);
    let inv_n = 1.0 / n as f64;
    let weight = 1.0 / (n * n) as f32;
    let (half_w, half_h) = (out_w as f64 / 2.0, out_h as f64 / 2.0);

    Frame::from_fn(out_w, out_h, |ox, oy| {
        let mut acc = Rgba::TRANSPARENT;
        for j in 0..n {
            let dy = (oy as f64 + (j as f64 + 0.5) * inv_n - half_h) / sy;
            for i in 0..n {
                let dx = (ox as f64 + (i as f64 + 0.5) * inv_n - half_w) / sx;
                let x = rect.center_x + dx * cos - dy * sin;
                let y = rect.center_y + dx * sin + dy * cos;
                acc = acc + src.sample(x as f32, y as f32);
            }
        }
        acc.scale(weight)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use rveg_core::Curve;

    fn quadrants(w: u32, h: u32) -> Frame {
        // Haut-gauche rouge, haut-droit vert, bas-gauche bleu, bas-droit blanc.
        Frame::from_fn(w, h, |x, y| match (x < w / 2, y < h / 2) {
            (true, true) => Rgba::rgb(1.0, 0.0, 0.0),
            (false, true) => Rgba::rgb(0.0, 1.0, 0.0),
            (true, false) => Rgba::rgb(0.0, 0.0, 1.0),
            (false, false) => Rgba::WHITE,
        })
    }

    #[test]
    fn identity_reproduces_source() {
        let src = quadrants(16, 8);
        let out = render_rect(&src, &CropRect::full(16, 8), false, 16, 8);
        assert_eq!(out, src);
    }

    #[test]
    fn zoom_on_top_left_quadrant() {
        let src = quadrants(16, 8);
        let rect = CropRect::full(16, 8).zoom(2.0).centered_at(4.0, 2.0);
        let out = render_rect(&src, &rect, false, 16, 8);
        // Le bord extérieur mélange (bilinéaire) avec les quadrants voisins ; l'intérieur est rouge.
        for y in 1..7 {
            for x in 1..15 {
                assert_eq!(out.get(x, y), Rgba::rgb(1.0, 0.0, 0.0), "pixel ({x}, {y})");
            }
        }
    }

    #[test]
    fn rotation_180_swaps_corners() {
        let src = quadrants(16, 8);
        let out = render_rect(&src, &CropRect::full(16, 8).rotated(180.0), false, 16, 8);
        let near = |a: Rgba, b: Rgba| (a.r - b.r).abs() + (a.g - b.g).abs() + (a.b - b.b).abs() < 1e-4;
        assert!(near(out.get(1, 1), Rgba::WHITE));
        assert!(near(out.get(14, 6), Rgba::rgb(1.0, 0.0, 0.0)));
    }

    #[test]
    fn fit_letterboxes_a_square_source() {
        // Source carrée dans une sortie 2:1 : bandes transparentes à gauche et à droite.
        let src = Frame::filled(8, 8, Rgba::WHITE);
        let pc = PanCrop::default_for((8, 8), (16, 8));
        let out = pc.render(&src, Time::ZERO, 16, 8);
        assert_eq!(out.get(0, 4).a, 0.0);
        assert_eq!(out.get(8, 4), Rgba::WHITE);
    }

    #[test]
    fn keyframes_interpolate_the_frame() {
        let a = CropRect::full(100, 50);
        let b = a.zoom(4.0);
        let pc = PanCrop::new(Envelope::ramp(Time::ZERO, a, Time::from_seconds(2.0), b, Curve::Linear));
        let mid = pc.frame.value_at(Time::from_seconds(1.0));
        assert!((mid.width - 62.5).abs() < 1e-9);
    }
}
