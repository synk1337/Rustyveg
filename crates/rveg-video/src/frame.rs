//! Floating-point RGBA frames, **premultiplied** alpha.
//!
//! Premultiplication makes bilinear sampling, fades and compositing correct without dark fringes
//! on transparent edges. Values are in the source's gamma space (like Vegas's 8-bit mode); a
//! linear/ACES pipeline is planned (see ARCHITECTURE.md).

use std::sync::Arc;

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

    /// Opaque color.
    pub const fn rgb(r: f32, g: f32, b: f32) -> Rgba {
        Rgba { r, g, b, a: 1.0 }
    }

    /// "Straight" (non-premultiplied) color with opacity `a`.
    pub fn with_alpha(r: f32, g: f32, b: f32, a: f32) -> Rgba {
        Rgba { r: r * a, g: g * a, b: b * a, a }
    }

    /// `0xRRGGBB` → opaque color.
    pub fn hex(rgb: u32) -> Rgba {
        let c = |shift: u32| ((rgb >> shift) & 0xFF) as f32 / 255.0;
        Rgba::rgb(c(16), c(8), c(0))
    }

    /// Multiplies all channels (opacity applied to a premultiplied color).
    pub fn scale(self, k: f32) -> Rgba {
        Rgba { r: self.r * k, g: self.g * k, b: self.b * k, a: self.a * k }
    }

    pub fn lerp(self, other: Rgba, t: f32) -> Rgba {
        self + (other + self.scale(-1.0)).scale(t)
    }

    /// "Source over destination" compositing (Porter-Duff over).
    pub fn over(self, below: Rgba) -> Rgba {
        self + below.scale(1.0 - self.a)
    }

    /// Straight color `[r, g, b]` (black if fully transparent).
    pub fn straight(self) -> [f32; 3] {
        if self.a <= 1e-6 {
            [0.0; 3]
        } else {
            [self.r / self.a, self.g / self.a, self.b / self.a]
        }
    }

    /// Rebuilds a premultiplied color from a straight color and an alpha.
    pub fn from_straight(rgb: [f32; 3], a: f32) -> Rgba {
        Rgba::with_alpha(rgb[0], rgb[1], rgb[2], a)
    }

    /// Rec.709 luminance (on premultiplied values).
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

/// How a renderer writes its light, in floating-point numbers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Light {
    /// One: gray; three: colors; four: with alpha.
    pub planes: u8,
    /// Numbers of 16 bits, not 32.
    pub half: bool,
}

impl Light {
    fn sample(self) -> usize {
        if self.half { 2 } else { 4 }
    }

    /// Bytes of a frame.
    pub fn bytes(self, width: u32, height: u32) -> usize {
        width as usize * height as usize * self.sample() * usize::from(self.planes)
    }
}

/// A number written in 16 bits.
fn half(bits: u16) -> f32 {
    let (sign, rest) = (u32::from(bits >> 15) << 31, u32::from(bits & 0x7fff));
    let size = match rest >> 10 {
        // Too small for an exponent of its own.
        0 => rest as f32 / 16_777_216.0,
        // Infinite, or no number.
        31 => f32::from_bits(0x7f80_0000 | (rest & 0x3ff) << 13),
        _ => f32::from_bits((rest << 13) + (112 << 23)),
    };
    f32::from_bits(size.to_bits() | sign)
}

/// Light to what a screen takes (sRGB), beyond white too. From a table: there are six million numbers in
/// a frame.
fn light_curve() -> impl Fn(f32) -> f32 {
    /// Steps between a number and its double, and the powers of two that the table goes through.
    const STEPS: usize = 256;
    const LOWEST: i32 = -12;
    const POWERS: usize = 28;
    static TABLE: std::sync::LazyLock<Vec<f32>> = std::sync::LazyLock::new(|| {
        let of = |i: usize| ((1.0 + (i % STEPS) as f64 / STEPS as f64) * 2f64.powi(LOWEST + (i / STEPS) as i32)).powf(1.0 / 2.4);
        (0..=POWERS * STEPS).map(|i| (1.055 * of(i) - 0.055) as f32).collect()
    });
    let table: &'static [f32] = &TABLE;
    |v: f32| {
        // Below, the curve is a line. NaN: black.
        if v.is_nan() || v <= 0.003_130_8 {
            return if v.is_nan() { 0.0 } else { v * 12.92 };
        }
        // The exponent of a float, then its first digits: the place in the table.
        let bits = v.to_bits() - (((127 + LOWEST) as u32) << 23);
        let shift = 23 - STEPS.trailing_zeros();
        let i = ((bits >> shift) as usize).min(POWERS * STEPS - 1);
        let part = (bits & ((1 << shift) - 1)) as f32 / (1u32 << shift) as f32;
        table[i] + (table[i + 1] - table[i]) * part
    }
}

/// Frame of `width × height` pixels, stored row by row. A clone shares them, until one of the two
/// is changed.
#[derive(Clone, Debug, PartialEq)]
pub struct Frame {
    width: u32,
    height: u32,
    pixels: Arc<Vec<Rgba>>,
}

impl Frame {
    /// Transparent frame.
    pub fn new(width: u32, height: u32) -> Frame {
        Frame::filled(width, height, Rgba::TRANSPARENT)
    }

    pub fn filled(width: u32, height: u32, color: Rgba) -> Frame {
        Frame { width, height, pixels: vec![color; width as usize * height as usize].into() }
    }

    /// Frame made of these pixels, row by row.
    pub fn from_pixels(width: u32, height: u32, pixels: Vec<Rgba>) -> Frame {
        assert_eq!(pixels.len(), width as usize * height as usize, "number of pixels");
        Frame { width, height, pixels: Arc::new(pixels) }
    }

    /// Frame computed pixel by pixel: `f(x, y)`.
    pub fn from_fn(width: u32, height: u32, mut f: impl FnMut(u32, u32) -> Rgba) -> Frame {
        let mut pixels = Vec::with_capacity(width as usize * height as usize);
        for y in 0..height {
            for x in 0..width {
                pixels.push(f(x, y));
            }
        }
        Frame { width, height, pixels: Arc::new(pixels) }
    }

    /// Frame from 8-bit RGBA pixels with "straight" alpha (decoder output, PNG…).
    pub fn from_rgba8(width: u32, height: u32, rgba: &[u8]) -> Frame {
        assert_eq!(rgba.len(), width as usize * height as usize * 4, "pixel buffer size");
        let pixels = rgba
            .chunks_exact(4)
            .map(|p| {
                let a = p[3] as f32 / 255.0;
                let k = a / 255.0;
                Rgba { r: p[0] as f32 * k, g: p[1] as f32 * k, b: p[2] as f32 * k, a }
            })
            .collect();
        Frame { width, height, pixels: Arc::new(pixels) }
    }

    /// Frame from 16-bit little-endian RGBA pixels (`rgba64le`) with "straight" alpha.
    pub fn from_rgba16(width: u32, height: u32, rgba: &[u8]) -> Frame {
        assert_eq!(rgba.len(), width as usize * height as usize * 8, "pixel buffer size");
        let v = |p: &[u8], i: usize| u16::from_le_bytes([p[2 * i], p[2 * i + 1]]) as f32 / 65535.0;
        let pixels = rgba
            .chunks_exact(8)
            .map(|p| {
                let a = v(p, 3);
                Rgba { r: v(p, 0) * a, g: v(p, 1) * a, b: v(p, 2) * a, a }
            })
            .collect();
        Frame { width, height, pixels: Arc::new(pixels) }
    }

    /// Opaque frame from 10-bit RGB pixels packed in 32 bits (`x2rgb10le`: 2 unused bits, then 10-bit
    /// R, G, B).
    pub fn from_x2rgb10(width: u32, height: u32, data: &[u8]) -> Frame {
        assert_eq!(data.len(), width as usize * height as usize * 4, "pixel buffer size");
        let k = 1.0 / 1023.0;
        let pixels = data
            .chunks_exact(4)
            .map(|p| {
                let w = u32::from_le_bytes([p[0], p[1], p[2], p[3]]);
                Rgba { r: ((w >> 20) & 0x3ff) as f32 * k, g: ((w >> 10) & 0x3ff) as f32 * k, b: (w & 0x3ff) as f32 * k, a: 1.0 }
            })
            .collect();
        Frame { width, height, pixels: Arc::new(pixels) }
    }

    /// Frame of a renderer: its light as it is, each plane apart (green, blue, red, then alpha, by which the
    /// colors are multiplied already), turned into what a screen takes. What is brighter than white is kept.
    pub fn from_light(width: u32, height: u32, light: Light, data: &[u8]) -> Frame {
        let n = width as usize * height as usize;
        assert_eq!(data.len(), light.bytes(width, height), "pixel buffer size");
        let size = light.sample();
        let number = |plane: usize, i: usize| {
            let at = (plane * n + i) * size;
            match light.half {
                true => half(u16::from_le_bytes([data[at], data[at + 1]])),
                false => f32::from_le_bytes([data[at], data[at + 1], data[at + 2], data[at + 3]]),
            }
        };
        let curve = light_curve();
        let pixel = |i: usize| match light.planes {
            1 => {
                let v = curve(number(0, i));
                Rgba { r: v, g: v, b: v, a: 1.0 }
            }
            3 => Rgba { r: curve(number(2, i)), g: curve(number(0, i)), b: curve(number(1, i)), a: 1.0 },
            _ => {
                let a = number(3, i);
                let a = if a.is_nan() { 1.0 } else { a.clamp(0.0, 1.0) };
                // Light without a surface (a glow, a flame) has colors and no alpha.
                let k = if a > 1e-6 { a } else { 1.0 };
                let v = |v: f32| if k == 1.0 { curve(v) } else { curve(v / k) * k };
                Rgba { r: v(number(2, i)), g: v(number(0, i)), b: v(number(1, i)), a }
            }
        };
        Frame { width, height, pixels: Arc::new((0..n).map(pixel).collect()) }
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
        Arc::make_mut(&mut self.pixels).as_mut_slice()
    }

    /// Where the pixels are, and how many frames share them.
    pub fn shared(&self) -> (usize, usize) {
        (Arc::as_ptr(&self.pixels) as usize, Arc::strong_count(&self.pixels))
    }

    #[inline]
    pub fn get(&self, x: u32, y: u32) -> Rgba {
        self.pixels[y as usize * self.width as usize + x as usize]
    }

    #[inline]
    pub fn set(&mut self, x: u32, y: u32, c: Rgba) {
        let w = self.width as usize;
        self.pixels_mut()[y as usize * w + x as usize] = c;
    }

    /// Pixel, or transparent outside the frame.
    #[inline]
    pub fn get_or_transparent(&self, x: i64, y: i64) -> Rgba {
        if x < 0 || y < 0 || x >= self.width as i64 || y >= self.height as i64 {
            Rgba::TRANSPARENT
        } else {
            self.get(x as u32, y as u32)
        }
    }

    /// Nearest pixel inside the frame (extended edges).
    #[inline]
    pub fn get_clamped(&self, x: i64, y: i64) -> Rgba {
        let x = x.clamp(0, self.width as i64 - 1) as u32;
        let y = y.clamp(0, self.height as i64 - 1) as u32;
        self.get(x, y)
    }

    /// Bilinear sampling in pixel coordinates (the center of pixel (0,0) is (0.5, 0.5)).
    /// Outside the frame the color is transparent: edges stay anti-aliased.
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

    /// Pixel where the outside of the frame is its mirror image, repeated (`get_a_mirror` in WGSL).
    #[inline]
    pub fn get_mirrored(&self, x: i64, y: i64) -> Rgba {
        fn fold(i: i64, n: u32) -> u32 {
            let n = n as i64;
            let m = i.rem_euclid(2 * n);
            (if m < n { m } else { 2 * n - 1 - m }) as u32
        }
        self.get(fold(x, self.width), fold(y, self.height))
    }

    /// Bilinear sampling like [`Frame::sample`], but the outside of the frame is its mirror
    /// image: a picture turned or shaken by a transition has no black edge to show.
    pub fn sample_mirror(&self, x: f32, y: f32) -> Rgba {
        let (fx, fy) = (x - 0.5, y - 0.5);
        let (x0, y0) = (fx.floor(), fy.floor());
        let (tx, ty) = (fx - x0, fy - y0);
        let (x0, y0) = (x0 as i64, y0 as i64);
        let top = self.get_mirrored(x0, y0).lerp(self.get_mirrored(x0 + 1, y0), tx);
        let bottom = self.get_mirrored(x0, y0 + 1).lerp(self.get_mirrored(x0 + 1, y0 + 1), tx);
        top.lerp(bottom, ty)
    }

    /// Applies `f` to every pixel.
    pub fn map_in_place(&mut self, f: impl Fn(Rgba) -> Rgba) {
        for p in self.pixels_mut() {
            *p = f(*p);
        }
    }

    /// Applies `f` to the **straight** color of every non-transparent pixel (color effects).
    pub fn map_straight(&mut self, f: impl Fn([f32; 3]) -> [f32; 3]) {
        for p in self.pixels_mut() {
            if p.a > 1e-6 {
                *p = Rgba::from_straight(f(p.straight()), p.a);
            }
        }
    }

    /// Linear blend of two frames of the same size.
    pub fn lerp(&self, other: &Frame, t: f32) -> Frame {
        assert_eq!(self.size(), other.size(), "different sizes");
        let pixels = self.pixels.iter().zip(other.pixels()).map(|(a, b)| a.lerp(*b, t)).collect();
        Frame { width: self.width, height: self.height, pixels: Arc::new(pixels) }
    }

    /// Area-average reduction (thumbnails, contact sheets).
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

    /// Places `src` on this frame at position `(x, y)` ("over" compositing).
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

    /// 8-bit RGB conversion, composited over `background` (for export).
    pub fn to_rgb8(&self, background: Rgba) -> Vec<u8> {
        let q = |v: f32| (v.clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
        let mut out = Vec::with_capacity(self.pixels.len() * 3);
        for p in self.pixels() {
            let c = p.over(background);
            out.extend_from_slice(&[q(c.r), q(c.g), q(c.b)]);
        }
        out
    }

    /// 16-bit little-endian RGB conversion (`rgb48le`), composited over `background`.
    pub fn to_rgb16(&self, background: Rgba) -> Vec<u8> {
        let q = |v: f32| ((v.clamp(0.0, 1.0) * 65535.0 + 0.5) as u16).to_le_bytes();
        let mut out = Vec::with_capacity(self.pixels.len() * 6);
        for p in self.pixels() {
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
        // x2rgb10le: R = 1023, G = 512, B = 1.
        let w: u32 = (1023 << 20) | (512 << 10) | 1;
        let f = Frame::from_x2rgb10(1, 1, &w.to_le_bytes());
        let p = f.get(0, 0);
        assert_eq!((p.r, p.a), (1.0, 1.0));
        assert!((p.g - 512.0 / 1023.0).abs() < 1e-6 && (p.b - 1.0 / 1023.0).abs() < 1e-6);
        // rgba64le, half alpha: premultiplied colors.
        let px: Vec<u8> = [65535u16, 0, 32768, 32768].iter().flat_map(|v| v.to_le_bytes()).collect();
        let p = Frame::from_rgba16(1, 1, &px).get(0, 0);
        assert!((p.a - 0.5).abs() < 1e-4 && (p.r - 0.5).abs() < 1e-4 && (p.b - 0.25).abs() < 1e-4);
        // And back to 16 bits.
        let out = Frame::filled(1, 1, Rgba::rgb(1.0, 0.5, 0.0)).to_rgb16(Rgba::BLACK);
        assert_eq!(out, [255, 255, 0, 128, 0, 0]);
    }

    #[test]
    fn the_light_of_a_renderer_is_seen_as_on_a_screen() {
        let exact = |v: f64| if v > 0.003_130_8 { 1.055 * v.powf(1.0 / 2.4) - 0.055 } else { 12.92 * v };
        let curve = light_curve();
        for i in 0..4000 {
            let v = 1e-5 * 1.0047f64.powi(i);
            assert!((f64::from(curve(v as f32)) / exact(v) - 1.0).abs() < 2e-5, "{v}");
        }
        assert_eq!((curve(0.0), curve(f32::NAN), curve(1.0)), (0.0, 0.0, 1.0));
        assert!(curve(f32::INFINITY).is_finite() && curve(-0.5) < 0.0);
        for (bits, v) in [(0u16, 0.0), (0x3c00, 1.0), (0xc000, -2.0), (0x7bff, 65504.0), (0x3555, 0.333_251_95), (1, 5.960_464_5e-8), (0x03ff, 6.097_555e-5), (0x0400, 6.103_515_6e-5), (0x7c00, f32::INFINITY)] {
            assert_eq!(half(bits), v, "{bits:x}");
        }
        assert!(half(0x7e00).is_nan());

        // Green, blue, red, alpha: half of a surface twice as bright as white, then a glow without any.
        let colors = Light { planes: 4, half: false };
        let data: Vec<u8> = [0.25f32, 0.1, 0.5, 0.0, 1.0, 0.2, 0.5, 0.0].iter().flat_map(|v| v.to_le_bytes()).collect();
        let f = Frame::from_light(2, 1, colors, &data);
        let (p, glow) = (f.get(0, 0), f.get(1, 0));
        let near = |a: f32, b: f64| (f64::from(a) - b).abs() < 1e-4;
        assert!(near(p.a, 0.5) && near(p.r, exact(2.0) / 2.0) && near(p.g, exact(0.5) / 2.0) && near(p.b, exact(1.0) / 2.0), "{p:?}");
        assert!(glow.a == 0.0 && near(glow.r, exact(0.2)) && near(glow.g, exact(0.1)), "{glow:?}");
        let gray = Frame::from_light(1, 1, Light { planes: 1, half: true }, &0x3800u16.to_le_bytes());
        assert!(near(gray.get(0, 0).b, exact(0.5)) && gray.get(0, 0).a == 1.0);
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
        // At the exact left edge, we are halfway between the pixel and the transparent void.
        assert!((f.sample(0.0, 0.5).a - 0.5).abs() < 1e-6);
    }

    #[test]
    fn downscale_averages() {
        let f = Frame::from_fn(4, 2, |x, _| if x % 2 == 0 { Rgba::BLACK } else { Rgba::WHITE });
        let small = f.downscale(2, 1);
        assert!((small.get(0, 0).r - 0.5).abs() < 1e-6);
    }
}
