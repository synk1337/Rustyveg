//! Scopes (step 5): waveform, RGB parade, vectorscope and histogram of the image
//! shown in the preview; zebras on clipped highlights.
//!
//! Everything is computed from the preview image (the one you see), only once per displayed
//! frame: nothing is recomputed while the preview does not change. HDR project: the waveform,
//! parade, histogram and zebras read the image's signal (luminance of each component on the PQ
//! scale, graduated in cd/m²) and not the softened preview; the zebras mark what reaches the
//! peak, clipped at export.

use eframe::egui::{self, Align2, Color32, ColorImage, FontId, Rect, Stroke, TextureHandle, TextureOptions, pos2, vec2};

use rveg_core::i18n::{n_, tr, trc};
use rveg_core::tr;
use rveg_video::color::{Hdr, REFERENCE_WHITE};

use crate::app::State;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ScopeMode {
    Waveform,
    Parade,
    Vector,
    Histogram,
}

impl ScopeMode {
    pub const ALL: [ScopeMode; 4] = [ScopeMode::Waveform, ScopeMode::Parade, ScopeMode::Vector, ScopeMode::Histogram];

    fn label(self) -> &'static str {
        tr(match self {
            ScopeMode::Waveform => n_("Waveform"),
            ScopeMode::Parade => n_("RGB parade"),
            ScopeMode::Vector => n_("Vectorscope"),
            ScopeMode::Histogram => n_("Histogram"),
        })
    }
}

pub struct Scopes {
    pub mode: ScopeMode,
    texture: Option<TextureHandle>,
    key: Option<(u64, ScopeMode)>,
    histogram: Option<(u64, Box<[[u32; 256]; 4]>)>,
    zebra: Option<(u64, TextureHandle)>,
}

/// Average color `[r, g, b]` (0..1) around a point of the image (coordinates 0..1).
pub fn sample(img: &ColorImage, u: f32, v: f32) -> [f32; 3] {
    let (w, h) = (img.resolution()[0] as i64, img.resolution()[1] as i64);
    let (cx, cy) = ((u * w as f32) as i64, (v * h as f32) as i64);
    let mut sum = [0.0f32; 3];
    let mut n = 0.0f32;
    for y in (cy - 2).max(0)..=(cy + 2).min(h - 1) {
        for x in (cx - 2).max(0)..=(cx + 2).min(w - 1) {
            let p = img.pixels()[(y * w + x) as usize];
            sum[0] += p.r() as f32;
            sum[1] += p.g() as f32;
            sum[2] += p.b() as f32;
            n += 1.0;
        }
    }
    sum.map(|s| s / n.max(1.0) / 255.0)
}

/// Sampling step: a large image is read one pixel out of two.
fn step(img: &ColorImage) -> usize {
    if img.resolution()[0] * img.resolution()[1] > 400_000 { 2 } else { 1 }
}

fn luma8(p: Color32) -> usize {
    (0.2126 * p.r() as f32 + 0.7152 * p.g() as f32 + 0.0722 * p.b() as f32).round().clamp(0.0, 255.0) as usize
}

/// Waveform (luminance) or parade (red, green, blue side by side): 256 levels tall.
fn waveform(img: &ColorImage, parade: bool) -> ColorImage {
    let (w, h) = (img.resolution()[0], img.resolution()[1]);
    // About as many columns as the scope displays: more points per cell,
    // a readable trace even for a thin line.
    let cols = w.clamp(3, 384);
    let mut counts = vec![[0u32; 3]; cols * 256];
    let s = step(img);
    let part = cols / 3;
    for y in (0..h).step_by(s) {
        for x in (0..w).step_by(s) {
            let p = img.pixels()[y * w + x];
            if parade {
                for (c, v) in [p.r(), p.g(), p.b()].into_iter().enumerate() {
                    let col = c * part + x * part / w;
                    counts[(255 - v as usize) * cols + col][c] += 1;
                }
            } else {
                let col = x * cols / w;
                counts[(255 - luma8(p)) * cols + col][0] += 1;
            }
        }
    }
    // Average density of a cell if the pixels of a column were spread over 64 levels.
    let samples_per_col = (h / s) as f32 * (w / s) as f32 / if parade { part as f32 } else { cols as f32 };
    let norm = (samples_per_col / 64.0).max(1.0);
    let tint: [[f32; 3]; 3] = if parade { [[255.0, 80.0, 80.0], [80.0, 255.0, 100.0], [100.0, 140.0, 255.0]] } else { [[150.0, 255.0, 175.0]; 3] };
    let pixels = counts
        .iter()
        .map(|c| {
            let mut rgb = [0.0f32; 3];
            for (k, n) in c.iter().enumerate() {
                if *n > 0 {
                    let v = (*n as f32 / norm).powf(0.45).clamp(0.3, 1.0);
                    for i in 0..3 {
                        rgb[i] += tint[k][i] * v;
                    }
                }
            }
            Color32::from_rgb(rgb[0].min(255.0) as u8, rgb[1].min(255.0) as u8, rgb[2].min(255.0) as u8)
        })
        .collect();
    ColorImage::new([cols, 256], pixels)
}

/// (Cb, Cr) position of a color, each in −0.5..0.5.
fn cbcr(r: f32, g: f32, b: f32) -> (f32, f32) {
    let y = 0.2126 * r + 0.7152 * g + 0.0722 * b;
    ((b - y) / 1.8556, (r - y) / 1.5748)
}

const VECTOR_N: usize = 256;
/// Radius (in cells) of a chrominance of 0.5.
const VECTOR_R: f32 = 120.0;

/// Colored vectorscope: each cell takes the average color of the pixels that fall in it.
fn vectorscope(img: &ColorImage) -> ColorImage {
    let n = VECTOR_N;
    let mut count = vec![0u32; n * n];
    let mut sum = vec![[0u32; 3]; n * n];
    let s = step(img);
    let (w, h) = (img.resolution()[0], img.resolution()[1]);
    for y in (0..h).step_by(s) {
        for x in (0..w).step_by(s) {
            let p = img.pixels()[y * w + x];
            let (cb, cr) = cbcr(p.r() as f32 / 255.0, p.g() as f32 / 255.0, p.b() as f32 / 255.0);
            let px = (n as f32 / 2.0 + cb * 2.0 * VECTOR_R).round() as isize;
            let py = (n as f32 / 2.0 - cr * 2.0 * VECTOR_R).round() as isize;
            if (0..n as isize).contains(&px) && (0..n as isize).contains(&py) {
                let i = py as usize * n + px as usize;
                count[i] += 1;
                sum[i][0] += p.r() as u32;
                sum[i][1] += p.g() as u32;
                sum[i][2] += p.b() as u32;
            }
        }
    }
    let total = (h / s * (w / s)) as f32;
    let norm = (total / 4000.0).max(1.0);
    let pixels = (0..n * n)
        .map(|i| {
            if count[i] == 0 {
                return Color32::TRANSPARENT;
            }
            let v = (count[i] as f32 / norm).sqrt().clamp(0.25, 1.0);
            let avg = sum[i].map(|c| c as f32 / count[i] as f32);
            let top = avg.iter().cloned().fold(1.0, f32::max);
            // Color of the pixels, lightened toward white where they are numerous.
            let c = avg.map(|a| ((a / top * 255.0) * 0.7 + 255.0 * 0.3 * v) * v);
            Color32::from_rgb(c[0].min(255.0) as u8, c[1].min(255.0) as u8, c[2].min(255.0) as u8)
        })
        .collect();
    ColorImage::new([n, n], pixels)
}

fn histogram(img: &ColorImage) -> Box<[[u32; 256]; 4]> {
    let mut hist = Box::new([[0u32; 256]; 4]);
    let s = step(img);
    let (w, h) = (img.resolution()[0], img.resolution()[1]);
    for y in (0..h).step_by(s) {
        for x in (0..w).step_by(s) {
            let p = img.pixels()[y * w + x];
            hist[0][p.r() as usize] += 1;
            hist[1][p.g() as usize] += 1;
            hist[2][p.b() as usize] += 1;
            hist[3][luma8(p)] += 1;
        }
    }
    hist
}

/// Zebra threshold (8-bit): 98% in SDR; in HDR, 98% of the peak on the PQ scale.
pub fn zebra_threshold(hdr: Option<&Hdr>) -> u8 {
    hdr.map_or(250, |h| (Hdr::pq_signal(h.peak * 0.98) * 255.0) as u8)
}

/// Hatching on clipped highlights (a component ≥ `threshold`).
fn zebra_image(img: &ColorImage, threshold: u8) -> ColorImage {
    let (w, h) = (img.resolution()[0], img.resolution()[1]);
    let pixels = (0..w * h)
        .map(|i| {
            let p = img.pixels()[i];
            let (x, y) = (i % w, i / w);
            if p.r().max(p.g()).max(p.b()) >= threshold {
                if (x + y) / 4 % 2 == 0 { Color32::from_black_alpha(170) } else { Color32::from_white_alpha(170) }
            } else {
                Color32::TRANSPARENT
            }
        })
        .collect();
    ColorImage::new([w, h], pixels)
}

impl Scopes {
    pub fn new() -> Scopes {
        Scopes { mode: ScopeMode::Waveform, texture: None, key: None, histogram: None, zebra: None }
    }

    /// Zebra overlay of the displayed frame (`stamp`: number of this frame).
    pub fn zebra(&mut self, ctx: &egui::Context, stamp: u64, img: &ColorImage, threshold: u8) -> &TextureHandle {
        if self.zebra.as_ref().is_none_or(|(s, _)| *s != stamp) {
            let image = zebra_image(img, threshold);
            match &mut self.zebra {
                Some((s, t)) => {
                    t.set(image, TextureOptions::LINEAR);
                    *s = stamp;
                }
                None => self.zebra = Some((stamp, ctx.load_texture("zebras", image, TextureOptions::LINEAR))),
            }
        }
        &self.zebra.as_ref().expect("zebras").1
    }

    /// `signal`: in HDR, the signal of the displayed frame (see the module header).
    pub fn show(&mut self, ui: &mut egui::Ui, st: &mut State, image: Option<(u64, &ColorImage)>, signal: Option<&ColorImage>) {
        let hdr = st.doc.project.settings.hdr;
        ui.horizontal_wrapped(|ui| {
            for m in ScopeMode::ALL {
                ui.selectable_value(&mut self.mode, m, m.label());
            }
            ui.separator();
            let hint = if hdr.is_some() { tr!("Hatching in the preview over what reaches the HDR peak (clipped on export)") } else { tr!("Hatching in the preview over clipped highlights (≥ 98%)") };
            ui.toggle_value(&mut st.zebra, tr!("Zebras")).on_hover_text(hint);
            if let Some(h) = &hdr {
                ui.label(egui::RichText::new(tr!("{hdr} · scale in cd/m²", hdr = h.label())).size(11.0).color(Color32::from_rgb(255, 196, 120)));
            }
        });
        let Some((stamp, display)) = image else {
            ui.label(tr!("The preview has no frame yet."));
            return;
        };
        // Levels are read from the HDR signal; the vectorscope (hues) from the image as seen.
        let levels = signal.filter(|_| hdr.is_some()).unwrap_or(display);
        let img = if self.mode == ScopeMode::Vector { display } else { levels };
        let avail = ui.available_rect_before_wrap();
        let rect = Rect::from_min_size(avail.min, vec2(avail.width(), avail.height().max(140.0)));
        ui.allocate_rect(rect, egui::Sense::hover());
        let painter = ui.painter_at(rect);
        painter.rect_filled(rect, 4.0, Color32::from_rgb(10, 11, 14));
        if self.mode == ScopeMode::Histogram {
            if self.histogram.as_ref().is_none_or(|(s, _)| *s != stamp) {
                self.histogram = Some((stamp, histogram(img)));
            }
            let hist = &self.histogram.as_ref().expect("histogram").1;
            paint_histogram(&painter, rect.shrink(8.0), hist);
            return;
        }
        if self.key != Some((stamp, self.mode)) {
            let image = match self.mode {
                ScopeMode::Waveform => waveform(img, false),
                ScopeMode::Parade => waveform(img, true),
                _ => vectorscope(img),
            };
            match &mut self.texture {
                Some(t) => t.set(image, TextureOptions::LINEAR),
                None => self.texture = Some(ui.ctx().load_texture("oscilloscope", image, TextureOptions::LINEAR)),
            }
            self.key = Some((stamp, self.mode));
        }
        let tex = self.texture.as_ref().expect("texture");
        let uv = Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0));
        match self.mode {
            ScopeMode::Vector => {
                let side = rect.width().min(rect.height()) - 12.0;
                let r = Rect::from_center_size(rect.center(), vec2(side, side));
                paint_vector_graticule(&painter, r);
                painter.image(tex.id(), r, uv, Color32::WHITE);
            }
            _ => {
                let r = rect.shrink2(vec2(30.0, 8.0)).translate(vec2(12.0, 0.0));
                painter.image(tex.id(), r, uv, Color32::WHITE);
                match &hdr {
                    Some(h) => paint_nits_graticule(&painter, r, self.mode == ScopeMode::Parade, h),
                    None => paint_level_graticule(&painter, r, self.mode == ScopeMode::Parade),
                }
            }
        }
    }
}

/// 0 to 100% graduations of a waveform.
fn paint_level_graticule(painter: &egui::Painter, r: Rect, parade: bool) {
    let line = Stroke::new(1.0, Color32::from_white_alpha(28));
    for k in 0..=4 {
        let y = r.bottom() - r.height() * k as f32 / 4.0;
        painter.line_segment([pos2(r.left(), y), pos2(r.right(), y)], line);
        painter.text(pos2(r.left() - 4.0, y), Align2::RIGHT_CENTER, format!("{}", k * 25), FontId::proportional(10.0), Color32::from_gray(120));
    }
    if parade {
        for k in 1..3 {
            let x = r.left() + r.width() * k as f32 / 3.0;
            painter.line_segment([pos2(x, r.top()), pos2(x, r.bottom())], Stroke::new(1.0, Color32::from_white_alpha(40)));
        }
    }
}

/// Graduations in cd/m² (PQ scale) of an HDR waveform; the project's reference white and peak
/// are underlined.
fn paint_nits_graticule(painter: &egui::Painter, r: Rect, parade: bool, h: &Hdr) {
    let y = |nits: f32| r.bottom() - r.height() * Hdr::pq_signal(nits);
    let label = |nits: f32| if nits >= 1000.0 { format!("{}k", nits / 1000.0) } else { format!("{nits}") };
    for nits in [0.0, 10.0, 100.0, 1000.0, 4000.0, 10_000.0] {
        if (nits - h.peak).abs() < 1.0 {
            continue;
        }
        painter.line_segment([pos2(r.left(), y(nits)), pos2(r.right(), y(nits))], Stroke::new(1.0, Color32::from_white_alpha(28)));
        painter.text(pos2(r.left() - 4.0, y(nits)), Align2::RIGHT_CENTER, label(nits), FontId::proportional(10.0), Color32::from_gray(120));
    }
    for (nits, color, name) in [(REFERENCE_WHITE, Color32::from_rgba_unmultiplied(140, 190, 255, 90), tr!("white")), (h.peak, Color32::from_rgba_unmultiplied(255, 170, 80, 120), tr!("peak"))] {
        painter.line_segment([pos2(r.left(), y(nits)), pos2(r.right(), y(nits))], Stroke::new(1.0, color));
        painter.text(pos2(r.left() - 4.0, y(nits)), Align2::RIGHT_CENTER, label(nits.round()), FontId::proportional(10.0), color.to_opaque());
        painter.text(pos2(r.right() - 3.0, y(nits) - 1.0), Align2::RIGHT_BOTTOM, name, FontId::proportional(9.5), color.to_opaque());
    }
    if parade {
        for k in 1..3 {
            let x = r.left() + r.width() * k as f32 / 3.0;
            painter.line_segment([pos2(x, r.top()), pos2(x, r.bottom())], Stroke::new(1.0, Color32::from_white_alpha(40)));
        }
    }
}

/// Circles, targets of the primary colors at 75% and the skin-tone line.
fn paint_vector_graticule(painter: &egui::Painter, r: Rect) {
    let c = r.center();
    let scale = r.width() / VECTOR_N as f32;
    let at = |cb: f32, cr: f32| c + vec2(cb * 2.0 * VECTOR_R * scale, -cr * 2.0 * VECTOR_R * scale);
    let faint = Stroke::new(1.0, Color32::from_white_alpha(30));
    painter.circle_stroke(c, VECTOR_R * scale, faint);
    painter.circle_stroke(c, VECTOR_R * scale * 0.5, faint);
    painter.line_segment([c - vec2(VECTOR_R * scale, 0.0), c + vec2(VECTOR_R * scale, 0.0)], faint);
    painter.line_segment([c - vec2(0.0, VECTOR_R * scale), c + vec2(0.0, VECTOR_R * scale)], faint);
    // Skin-tone line (I axis, at 123°): well-rendered skin falls on it.
    let a = 123f32.to_radians();
    painter.line_segment([c, c + vec2(a.cos(), -a.sin()) * VECTOR_R * scale], Stroke::new(1.0, Color32::from_rgba_unmultiplied(255, 190, 140, 90)));
    for (name, rgb) in [
        (trc("vectorscope", "R"), [0.75, 0.0, 0.0]),
        (trc("vectorscope", "Yl"), [0.75, 0.75, 0.0]),
        (trc("vectorscope", "G"), [0.0, 0.75, 0.0]),
        (trc("vectorscope", "Cy"), [0.0, 0.75, 0.75]),
        (trc("vectorscope", "B"), [0.0, 0.0, 0.75]),
        (trc("vectorscope", "Mg"), [0.75, 0.0, 0.75]),
    ] {
        let (cb, cr) = cbcr(rgb[0], rgb[1], rgb[2]);
        let p = at(cb, cr);
        painter.rect_stroke(Rect::from_center_size(p, vec2(9.0, 9.0)), 0.0, Stroke::new(1.0, Color32::from_white_alpha(70)), egui::StrokeKind::Middle);
        let out = (p - c).normalized() * 12.0;
        painter.text(p + out, Align2::CENTER_CENTER, name, FontId::proportional(10.0), Color32::from_gray(130));
    }
}

fn paint_histogram(painter: &egui::Painter, r: Rect, hist: &[[u32; 256]; 4]) {
    // Scale on the inner levels: a clipped black or white does not squash the rest.
    let top = (0..3).flat_map(|c| hist[c][2..254].iter().copied()).max().unwrap_or(1).max(1) as f32;
    let colors = [
        Color32::from_rgba_unmultiplied(255, 70, 70, 110),
        Color32::from_rgba_unmultiplied(70, 255, 100, 110),
        Color32::from_rgba_unmultiplied(90, 130, 255, 110),
    ];
    let bw = r.width() / 256.0;
    for (c, color) in colors.iter().enumerate() {
        for (k, n) in hist[c].iter().enumerate() {
            if *n == 0 {
                continue;
            }
            let hgt = (*n as f32 / top).min(1.0) * r.height();
            let x = r.left() + k as f32 * bw;
            painter.rect_filled(Rect::from_min_max(pos2(x, r.bottom() - hgt), pos2(x + bw.max(1.0), r.bottom())), 0.0, *color);
        }
    }
    // Luminance on top, as a line.
    let pts: Vec<_> = hist[3].iter().enumerate().map(|(k, n)| pos2(r.left() + (k as f32 + 0.5) * bw, r.bottom() - (*n as f32 / top).min(1.0) * r.height())).collect();
    painter.add(egui::Shape::line(pts, Stroke::new(1.2, Color32::from_white_alpha(200))));
    for k in 0..=4 {
        let x = r.left() + r.width() * k as f32 / 4.0;
        painter.line_segment([pos2(x, r.top()), pos2(x, r.bottom())], Stroke::new(1.0, Color32::from_white_alpha(22)));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn image(f: impl Fn(usize, usize) -> Color32) -> ColorImage {
        let (w, h) = (64, 36);
        ColorImage::new([w, h], (0..w * h).map(|i| f(i % w, i / w)).collect())
    }

    #[test]
    fn scopes_place_pixels_where_they_belong() {
        // 50% gray: a single horizontal line in the middle of the waveform.
        let grey = image(|_, _| Color32::from_gray(128));
        let wf = waveform(&grey, false);
        let lit: Vec<usize> = (0..256).filter(|row| wf.pixels()[row * wf.resolution()[0] + 10] != Color32::BLACK).collect();
        assert_eq!(lit, vec![127]);
        // Pure red: top left of the vectorscope; gray: at the center.
        let red = vectorscope(&image(|_, _| Color32::from_rgb(200, 0, 0)));
        let (n, mut found) = (VECTOR_N, None);
        for (i, p) in red.pixels().iter().enumerate() {
            if *p != Color32::TRANSPARENT {
                found = Some((i % n, i / n));
            }
        }
        let (x, y) = found.unwrap();
        assert!(x < n / 2 && y < n / 2, "{x}, {y}");
        let centre = vectorscope(&grey);
        assert_ne!(centre.pixels()[n / 2 * n + n / 2], Color32::TRANSPARENT);
        // Histogram and zebras.
        let h = histogram(&image(|x, _| if x < 32 { Color32::BLACK } else { Color32::WHITE }));
        assert_eq!(h[3][0] + h[3][255], 64 * 36);
        let z = zebra_image(&image(|x, _| if x < 32 { Color32::from_gray(100) } else { Color32::WHITE }), zebra_threshold(None));
        assert_eq!(z.pixels()[5], Color32::TRANSPARENT);
        assert_ne!(z.pixels()[40], Color32::TRANSPARENT);
        assert_eq!(sample(&grey, 0.5, 0.5), [128.0 / 255.0; 3]);
    }
}
