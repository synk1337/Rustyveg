//! Images RGBA en virgule flottante, alpha **prémultiplié**.
//!
//! Le prémultiplié rend l'échantillonnage bilinéaire, les fondus et la composition corrects sans
//! franges sombres sur les bords transparents. Les valeurs sont dans l'espace gamma de la source
//! (comme le mode 8 bits de Vegas) ; un pipeline linéaire/ACES est prévu (voir ARCHITECTURE.md).

use std::ops::{Add, Mul};

#[derive(Copy, Clone, Debug, Default, PartialEq)]
pub struct Rgba {
    pub r: f32,
    pub g: f32,
    pub b: f32,
    pub a: f32,
}

impl Rgba {
    pub const TRANSPARENT: Rgba = Rgba { r: 0.0, g: 0.0, b: 0.0, a: 0.0 };
    pub const BLACK: Rgba = Rgba::rgb(0.0, 0.0, 0.0);
    pub const WHITE: Rgba = Rgba::rgb(1.0, 1.0, 1.0);

    /// Couleur opaque.
    pub const fn rgb(r: f32, g: f32, b: f32) -> Rgba {
        Rgba { r, g, b, a: 1.0 }
    }

    /// Couleur « droite » (non prémultipliée) avec opacité `a`.
    pub fn with_alpha(r: f32, g: f32, b: f32, a: f32) -> Rgba {
        Rgba { r: r * a, g: g * a, b: b * a, a }
    }

    /// `0xRRGGBB` → couleur opaque.
    pub fn hex(rgb: u32) -> Rgba {
        let c = |shift: u32| ((rgb >> shift) & 0xFF) as f32 / 255.0;
        Rgba::rgb(c(16), c(8), c(0))
    }

    /// Multiplie tous les canaux (opacité appliquée à une couleur prémultipliée).
    pub fn scale(self, k: f32) -> Rgba {
        Rgba { r: self.r * k, g: self.g * k, b: self.b * k, a: self.a * k }
    }

    pub fn lerp(self, other: Rgba, t: f32) -> Rgba {
        self + (other + self.scale(-1.0)).scale(t)
    }

    /// Composition « source sur destination » (Porter-Duff over).
    pub fn over(self, below: Rgba) -> Rgba {
        self + below.scale(1.0 - self.a)
    }

    /// Couleur droite `[r, g, b]` (noir si totalement transparent).
    pub fn straight(self) -> [f32; 3] {
        if self.a <= 1e-6 {
            [0.0; 3]
        } else {
            [self.r / self.a, self.g / self.a, self.b / self.a]
        }
    }

    /// Reconstruit une couleur prémultipliée à partir d'une couleur droite et d'un alpha.
    pub fn from_straight(rgb: [f32; 3], a: f32) -> Rgba {
        Rgba::with_alpha(rgb[0], rgb[1], rgb[2], a)
    }

    /// Luminance Rec.709 (sur les valeurs prémultipliées).
    pub fn luma(self) -> f32 {
        0.2126 * self.r + 0.7152 * self.g + 0.0722 * self.b
    }
}

impl Add for Rgba {
    type Output = Rgba;
    fn add(self, o: Rgba) -> Rgba {
        Rgba { r: self.r + o.r, g: self.g + o.g, b: self.b + o.b, a: self.a + o.a }
    }
}

impl Mul<f32> for Rgba {
    type Output = Rgba;
    fn mul(self, k: f32) -> Rgba {
        self.scale(k)
    }
}

/// Image de `width × height` pixels, rangée ligne par ligne.
#[derive(Clone, Debug, PartialEq)]
pub struct Frame {
    width: u32,
    height: u32,
    pixels: Vec<Rgba>,
}

impl Frame {
    /// Image transparente.
    pub fn new(width: u32, height: u32) -> Frame {
        Frame::filled(width, height, Rgba::TRANSPARENT)
    }

    pub fn filled(width: u32, height: u32, color: Rgba) -> Frame {
        Frame { width, height, pixels: vec![color; width as usize * height as usize] }
    }

    /// Image calculée pixel par pixel : `f(x, y)`.
    pub fn from_fn(width: u32, height: u32, mut f: impl FnMut(u32, u32) -> Rgba) -> Frame {
        let mut pixels = Vec::with_capacity(width as usize * height as usize);
        for y in 0..height {
            for x in 0..width {
                pixels.push(f(x, y));
            }
        }
        Frame { width, height, pixels }
    }

    /// Image depuis des pixels RVBA 8 bits à alpha « droit » (sortie de décodeur, PNG…).
    pub fn from_rgba8(width: u32, height: u32, rgba: &[u8]) -> Frame {
        assert_eq!(rgba.len(), width as usize * height as usize * 4, "taille des pixels");
        let pixels = rgba
            .chunks_exact(4)
            .map(|p| {
                let a = p[3] as f32 / 255.0;
                let k = a / 255.0;
                Rgba { r: p[0] as f32 * k, g: p[1] as f32 * k, b: p[2] as f32 * k, a }
            })
            .collect();
        Frame { width, height, pixels }
    }

    /// Image depuis des pixels RVBA 16 bits petit-boutistes (`rgba64le`) à alpha « droit ».
    pub fn from_rgba16(width: u32, height: u32, rgba: &[u8]) -> Frame {
        assert_eq!(rgba.len(), width as usize * height as usize * 8, "taille des pixels");
        let v = |p: &[u8], i: usize| u16::from_le_bytes([p[2 * i], p[2 * i + 1]]) as f32 / 65535.0;
        let pixels = rgba
            .chunks_exact(8)
            .map(|p| {
                let a = v(p, 3);
                Rgba { r: v(p, 0) * a, g: v(p, 1) * a, b: v(p, 2) * a, a }
            })
            .collect();
        Frame { width, height, pixels }
    }

    /// Image opaque depuis des pixels RVB 10 bits tassés dans 32 bits (`x2rgb10le` : 2 bits
    /// inutilisés, puis R, V, B de 10 bits).
    pub fn from_x2rgb10(width: u32, height: u32, data: &[u8]) -> Frame {
        assert_eq!(data.len(), width as usize * height as usize * 4, "taille des pixels");
        let k = 1.0 / 1023.0;
        let pixels = data
            .chunks_exact(4)
            .map(|p| {
                let w = u32::from_le_bytes([p[0], p[1], p[2], p[3]]);
                Rgba { r: ((w >> 20) & 0x3ff) as f32 * k, g: ((w >> 10) & 0x3ff) as f32 * k, b: (w & 0x3ff) as f32 * k, a: 1.0 }
            })
            .collect();
        Frame { width, height, pixels }
    }

    pub fn width(&self) -> u32 {
        self.width
    }

    pub fn height(&self) -> u32 {
        self.height
    }

    pub fn size(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    pub fn pixels(&self) -> &[Rgba] {
        &self.pixels
    }

    pub fn pixels_mut(&mut self) -> &mut [Rgba] {
        &mut self.pixels
    }

    #[inline]
    pub fn get(&self, x: u32, y: u32) -> Rgba {
        self.pixels[y as usize * self.width as usize + x as usize]
    }

    #[inline]
    pub fn set(&mut self, x: u32, y: u32, c: Rgba) {
        let w = self.width as usize;
        self.pixels[y as usize * w + x as usize] = c;
    }

    /// Pixel, ou transparent hors de l'image.
    #[inline]
    pub fn get_or_transparent(&self, x: i64, y: i64) -> Rgba {
        if x < 0 || y < 0 || x >= self.width as i64 || y >= self.height as i64 {
            Rgba::TRANSPARENT
        } else {
            self.get(x as u32, y as u32)
        }
    }

    /// Pixel le plus proche à l'intérieur de l'image (bords étendus).
    #[inline]
    pub fn get_clamped(&self, x: i64, y: i64) -> Rgba {
        let x = x.clamp(0, self.width as i64 - 1) as u32;
        let y = y.clamp(0, self.height as i64 - 1) as u32;
        self.get(x, y)
    }

    /// Échantillonnage bilinéaire en coordonnées pixel (le centre du pixel (0,0) est (0.5, 0.5)).
    /// Hors de l'image la couleur est transparente : les bords restent anti-crénelés.
    pub fn sample(&self, x: f32, y: f32) -> Rgba {
        let (fx, fy) = (x - 0.5, y - 0.5);
        let (x0, y0) = (fx.floor(), fy.floor());
        let (tx, ty) = (fx - x0, fy - y0);
        let (x0, y0) = (x0 as i64, y0 as i64);
        let top = self.get_or_transparent(x0, y0).lerp(self.get_or_transparent(x0 + 1, y0), tx);
        let bottom =
            self.get_or_transparent(x0, y0 + 1).lerp(self.get_or_transparent(x0 + 1, y0 + 1), tx);
        top.lerp(bottom, ty)
    }

    /// Applique `f` à chaque pixel.
    pub fn map_in_place(&mut self, f: impl Fn(Rgba) -> Rgba) {
        for p in &mut self.pixels {
            *p = f(*p);
        }
    }

    /// Applique `f` à la couleur **droite** de chaque pixel non transparent (effets colorimétriques).
    pub fn map_straight(&mut self, f: impl Fn([f32; 3]) -> [f32; 3]) {
        for p in &mut self.pixels {
            if p.a > 1e-6 {
                *p = Rgba::from_straight(f(p.straight()), p.a);
            }
        }
    }

    /// Mélange linéaire de deux images de même taille.
    pub fn lerp(&self, other: &Frame, t: f32) -> Frame {
        assert_eq!(self.size(), other.size(), "tailles différentes");
        let pixels = self.pixels.iter().zip(&other.pixels).map(|(a, b)| a.lerp(*b, t)).collect();
        Frame { width: self.width, height: self.height, pixels }
    }

    /// Réduction par moyenne de zone (vignettes, planches contact).
    pub fn downscale(&self, width: u32, height: u32) -> Frame {
        let (sx, sy) = (self.width as f32 / width as f32, self.height as f32 / height as f32);
        Frame::from_fn(width, height, |x, y| {
            let (x0, x1) = ((x as f32 * sx) as u32, (((x + 1) as f32 * sx) as u32).max(1));
            let (y0, y1) = ((y as f32 * sy) as u32, (((y + 1) as f32 * sy) as u32).max(1));
            let (x1, y1) = (x1.max(x0 + 1).min(self.width), y1.max(y0 + 1).min(self.height));
            let mut acc = Rgba::TRANSPARENT;
            for yy in y0..y1 {
                for xx in x0..x1 {
                    acc = acc + self.get(xx, yy);
                }
            }
            acc.scale(1.0 / ((x1 - x0) * (y1 - y0)) as f32)
        })
    }

    /// Pose `src` sur cette image à la position `(x, y)` (composition « over »).
    pub fn blit(&mut self, src: &Frame, x: i64, y: i64) {
        for sy in 0..src.height {
            let dy = y + sy as i64;
            if dy < 0 || dy >= self.height as i64 {
                continue;
            }
            for sx in 0..src.width {
                let dx = x + sx as i64;
                if dx < 0 || dx >= self.width as i64 {
                    continue;
                }
                let below = self.get(dx as u32, dy as u32);
                self.set(dx as u32, dy as u32, src.get(sx, sy).over(below));
            }
        }
    }

    /// Conversion 8 bits RVB, composée sur `background` (pour l'export).
    pub fn to_rgb8(&self, background: Rgba) -> Vec<u8> {
        let q = |v: f32| (v.clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
        let mut out = Vec::with_capacity(self.pixels.len() * 3);
        for p in &self.pixels {
            let c = p.over(background);
            out.extend_from_slice(&[q(c.r), q(c.g), q(c.b)]);
        }
        out
    }

    /// Conversion 16 bits RVB petit-boutiste (`rgb48le`), composée sur `background`.
    pub fn to_rgb16(&self, background: Rgba) -> Vec<u8> {
        let q = |v: f32| ((v.clamp(0.0, 1.0) * 65535.0 + 0.5) as u16).to_le_bytes();
        let mut out = Vec::with_capacity(self.pixels.len() * 6);
        for p in &self.pixels {
            let c = p.over(background);
            for v in [c.r, c.g, c.b] {
                out.extend_from_slice(&q(v));
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deep_pixel_formats_decode_exactly() {
        // x2rgb10le : R = 1023, V = 512, B = 1.
        let w: u32 = (1023 << 20) | (512 << 10) | 1;
        let f = Frame::from_x2rgb10(1, 1, &w.to_le_bytes());
        let p = f.get(0, 0);
        assert_eq!((p.r, p.a), (1.0, 1.0));
        assert!((p.g - 512.0 / 1023.0).abs() < 1e-6 && (p.b - 1.0 / 1023.0).abs() < 1e-6);
        // rgba64le, alpha à moitié : couleurs prémultipliées.
        let px: Vec<u8> = [65535u16, 0, 32768, 32768].iter().flat_map(|v| v.to_le_bytes()).collect();
        let p = Frame::from_rgba16(1, 1, &px).get(0, 0);
        assert!((p.a - 0.5).abs() < 1e-4 && (p.r - 0.5).abs() < 1e-4 && (p.b - 0.25).abs() < 1e-4);
        // Et retour en 16 bits.
        let out = Frame::filled(1, 1, Rgba::rgb(1.0, 0.5, 0.0)).to_rgb16(Rgba::BLACK);
        assert_eq!(out, [255, 255, 0, 128, 0, 0]);
    }

    #[test]
    fn over_is_porter_duff() {
        let half_red = Rgba::with_alpha(1.0, 0.0, 0.0, 0.5);
        let c = half_red.over(Rgba::rgb(0.0, 0.0, 1.0));
        assert_eq!(c, Rgba { r: 0.5, g: 0.0, b: 0.5, a: 1.0 });
    }

    #[test]
    fn bilinear_hits_pixel_centres_and_fades_at_edges() {
        let f = Frame::from_fn(2, 1, |x, _| if x == 0 { Rgba::BLACK } else { Rgba::WHITE });
        assert_eq!(f.sample(0.5, 0.5), Rgba::BLACK);
        assert_eq!(f.sample(1.5, 0.5), Rgba::WHITE);
        let mid = f.sample(1.0, 0.5);
        assert!((mid.r - 0.5).abs() < 1e-6 && (mid.a - 1.0).abs() < 1e-6);
        // Au bord gauche exact, on est à mi-chemin entre le pixel et le vide transparent.
        assert!((f.sample(0.0, 0.5).a - 0.5).abs() < 1e-6);
    }

    #[test]
    fn downscale_averages() {
        let f = Frame::from_fn(4, 2, |x, _| if x % 2 == 0 { Rgba::BLACK } else { Rgba::WHITE });
        let small = f.downscale(2, 1);
        assert!((small.get(0, 0).r - 0.5).abs() < 1e-6);
    }
}
