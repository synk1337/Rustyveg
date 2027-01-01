//! Scopes (step 5): waveform, RGB parade, vectorscope and histogram of the image
//! shown in the preview; zebras on clipped highlights.
//!
//! What they read is measured where the frame is rendered, on its floating-point pixels
//! ([`rveg_video::scope`]): here it is only drawn, once per displayed frame. HDR project: the
//! waveform, parade and histogram are on the PQ scale, graduated in cd/m², and the zebras mark what
//! reaches the peak, clipped at export.

use eframe::egui::{self, Align2, Color32, ColorImage, Pos2, Rect, Stroke, TextureHandle, TextureOptions, pos2, vec2};

use rveg_core::i18n::{decimal, n_, tr, trc};
use rveg_core::tr;
use rveg_video::color::{Hdr, REFERENCE_WHITE};
use rveg_video::scope::{self, Histogram, Measure, Trace};

use crate::app::State;
use crate::{icons, theme};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ScopeMode {
    Waveform,
    Parade,
    Vector,
    Histogram,
    /// The four of them.
    All,
}

impl ScopeMode {
    const EACH: [ScopeMode; 4] = [ScopeMode::Waveform, ScopeMode::Parade, ScopeMode::Vector, ScopeMode::Histogram];
    pub const ALL: [ScopeMode; 5] = [ScopeMode::Waveform, ScopeMode::Parade, ScopeMode::Vector, ScopeMode::Histogram, ScopeMode::All];

    fn label(self) -> &'static str {
        tr(match self {
            ScopeMode::Waveform => n_("Waveform"),
            ScopeMode::Parade => n_("RGB parade"),
            ScopeMode::Vector => n_("Vectorscope"),
            ScopeMode::Histogram => n_("Histogram"),
            ScopeMode::All => return trc("scopes", "All"),
        })
    }

    /// What it takes to draw it.
    pub fn wanted(self) -> u8 {
        match self {
            ScopeMode::Waveform => scope::WAVEFORM,
            ScopeMode::Parade => scope::PARADE,
            ScopeMode::Vector => scope::VECTOR,
            ScopeMode::Histogram => scope::HISTOGRAM,
            ScopeMode::All => ScopeMode::EACH.iter().fold(0, |all, m| all | m.wanted()),
        }
    }
}

pub struct Scopes {
    pub mode: ScopeMode,
    /// The waveform, the parade and the vectorscope, and the measure each was drawn from.
    textures: [Option<(u64, TextureHandle)>; 3],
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

/// A waveform or a parade (`red, green, blue` side by side) in its colors, to add to what is beneath.
fn waveform(t: &Trace, parade: bool) -> ColorImage {
    const ONE: [[f32; 3]; 1] = [[150.0, 255.0, 175.0]];
    const THREE: [[f32; 3]; 3] = [[255.0, 80.0, 80.0], [80.0, 255.0, 100.0], [100.0, 140.0, 255.0]];
    let tints: &[[f32; 3]] = if parade { &THREE } else { &ONE };
    let tables: Vec<[Color32; 256]> = tints.iter().map(|c| std::array::from_fn(|v| { let [r, g, b] = c.map(|c| (c * v as f32 / 255.0) as u8); Color32::from_rgb_additive(r, g, b) })).collect();
    let part = t.w / tables.len();
    let pixels = t.light.chunks(t.w).flat_map(|row| row.iter().enumerate().map(|(x, v)| tables[(x / part).min(tables.len() - 1)][*v as usize])).collect();
    ColorImage::new([t.w, t.h], pixels)
}

/// A vectorscope: each point has the color it stands for, lightened where the pixels are numerous.
fn vectorscope(t: &Trace) -> ColorImage {
    static COLORS: std::sync::LazyLock<Vec<[u8; 3]>> = std::sync::LazyLock::new(|| {
        let middle = scope::SIDE as f32 / 2.0;
        (0..scope::SIDE * scope::SIDE)
            .map(|i| {
                let (cb, cr) = (((i % scope::SIDE) as f32 - middle) / (2.0 * scope::REACH), (middle - (i / scope::SIDE) as f32) / (2.0 * scope::REACH));
                // That chrominance, as bright as it can be.
                let (r, b) = (1.5748 * cr, 1.8556 * cb);
                let c = [r, (-0.2126 * r - 0.0722 * b) / 0.7152, b];
                let (low, high) = (c[0].min(c[1]).min(c[2]), c[0].max(c[1]).max(c[2]));
                let lift = (1.0 - high).max(-low);
                c.map(|v| ((v + lift) / (high + lift) * 255.0).clamp(0.0, 255.0) as u8)
            })
            .collect()
    });
    let pixels = t
        .light
        .iter()
        .zip(COLORS.iter())
        .map(|(v, c)| {
            if *v == 0 {
                return Color32::TRANSPARENT;
            }
            let v = *v as f32 / 255.0;
            let [r, g, b] = c.map(|c| (((c as f32) * 0.7 + 255.0 * 0.3 * v) * v) as u8);
            Color32::from_rgb_additive(r, g, b)
        })
        .collect();
    ColorImage::new([t.w, t.h], pixels)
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
        Scopes { mode: ScopeMode::Waveform, textures: [None, None, None], zebra: None }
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

    /// `measured`: what the scopes read on the displayed frame, and its number.
    pub fn show(&mut self, ui: &mut egui::Ui, st: &mut State, measured: Option<(u64, std::sync::Arc<Measure>)>) {
        let hdr = st.doc.project.settings.hdr;
        theme::flow(ui, |ui| {
            theme::choice(ui, &mut self.mode, &ScopeMode::ALL.map(|m| (m, m.label(), "")));
            let hint = if hdr.is_some() { tr!("Hatching in the preview over what reaches the HDR peak (clipped on export)") } else { tr!("Hatching in the preview over clipped highlights (≥ 98%)") };
            if theme::switch(ui, icons::ZEBRA, tr!("Zebras"), st.zebra).on_hover_text(hint).clicked() {
                st.zebra ^= true;
            }
            if let Some(h) = &hdr {
                ui.label(egui::RichText::new(tr!("{hdr} · scale in cd/m²", hdr = h.label())).size(theme::SMALL).color(theme::MARK));
            }
        });
        let Some((stamp, measure)) = measured else {
            theme::empty(ui, icons::IMAGE, tr!("The preview has no frame yet."));
            return;
        };
        let avail = ui.available_rect_before_wrap();
        let rect = Rect::from_min_size(avail.min, vec2(avail.width(), avail.height().max(60.0)));
        let hover = ui.allocate_rect(rect, egui::Sense::hover()).hover_pos();
        if self.mode != ScopeMode::All {
            self.paint(ui, rect, self.mode, (stamp, &measure), hdr.as_ref(), hover);
            return;
        }
        for (cell, mode) in cells(rect).into_iter().zip(ScopeMode::EACH) {
            self.paint(ui, cell, mode, (stamp, &measure), hdr.as_ref(), hover.filter(|p| cell.contains(*p)));
            // In a narrow one, its name would cover it: what it is can be seen.
            if cell.width() > 170.0 {
                theme::badge(&ui.painter_at(cell), cell.right_top() + vec2(-4.0, 3.0), Align2::RIGHT_TOP, mode.label(), theme::DIM);
            }
        }
    }

    /// One scope in `rect`; `hover`: where the mouse is on it.
    fn paint(&mut self, ui: &egui::Ui, rect: Rect, mode: ScopeMode, (stamp, measure): (u64, &Measure), hdr: Option<&Hdr>, hover: Option<Pos2>) {
        let painter = ui.painter_at(rect);
        painter.rect_filled(rect, theme::ROUND, theme::STAGE);
        let uv = Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0));
        let (slot, trace) = match mode {
            ScopeMode::Waveform => (0, &measure.waveform),
            ScopeMode::Parade => (1, &measure.parade),
            ScopeMode::Vector => (2, &measure.vector),
            _ => {
                if let Some(h) = &measure.histogram {
                    paint_histogram(&painter, rect.shrink(8.0), h, hdr, hover);
                }
                return;
            }
        };
        let Some(trace) = trace else { return };
        if self.textures[slot].as_ref().is_none_or(|(s, _)| *s != stamp) {
            let image = if mode == ScopeMode::Vector { vectorscope(trace) } else { waveform(trace, mode == ScopeMode::Parade) };
            match &mut self.textures[slot] {
                Some((s, t)) => {
                    t.set(image, TextureOptions::LINEAR);
                    *s = stamp;
                }
                empty => *empty = Some((stamp, ui.ctx().load_texture("oscilloscope", image, TextureOptions::LINEAR))),
            }
        }
        let texture = self.textures[slot].as_ref().expect("texture").1.id();
        if mode == ScopeMode::Vector {
            let side = rect.width().min(rect.height()) - 12.0;
            let r = Rect::from_center_size(rect.center(), vec2(side, side));
            paint_vector_graticule(&painter, r);
            painter.image(texture, r, uv, Color32::WHITE);
            return;
        }
        let r = Rect::from_min_max(rect.min + vec2(34.0, 8.0), rect.max - vec2(8.0, 8.0));
        let scale = Scale { r, span: scope::span(hdr.is_some()) };
        match hdr {
            Some(h) => paint_nits_graticule(&painter, &scale, h),
            None => paint_level_graticule(&painter, &scale),
        }
        if mode == ScopeMode::Parade {
            for k in 1..3 {
                let x = r.left() + r.width() * k as f32 / 3.0;
                painter.line_segment([pos2(x, r.top()), pos2(x, r.bottom())], Stroke::new(1.0, Color32::from_white_alpha(40)));
            }
        }
        painter.image(texture, r, uv, Color32::WHITE);
        if let Some(p) = hover.filter(|p| r.contains(*p)) {
            painter.line_segment([pos2(r.left(), p.y), pos2(r.right(), p.y)], Stroke::new(1.0, Color32::from_white_alpha(110)));
            let up = p.y > r.center().y;
            theme::badge(&painter, p + vec2(10.0, if up { -6.0 } else { 6.0 }), if up { Align2::LEFT_BOTTOM } else { Align2::LEFT_TOP }, &level_text(scale.level(p.y), hdr), theme::BRIGHT);
        }
    }
}

/// The four scopes in `rect`: two by two, or in a line where it is very wide or very tall.
fn cells(rect: Rect) -> [Rect; 4] {
    const GAP: f32 = 4.0;
    let shape = rect.width() / rect.height().max(1.0);
    let across = if shape > 3.0 { 4 } else if shape < 0.45 { 1 } else { 2 };
    let down = 4 / across;
    let size = vec2((rect.width() - GAP * (across - 1) as f32) / across as f32, (rect.height() - GAP * (down - 1) as f32) / down as f32);
    std::array::from_fn(|k| Rect::from_min_size(rect.min + vec2((k % across) as f32 * (size.x + GAP), (k / across) as f32 * (size.y + GAP)), size))
}

/// "62%", or in HDR "203 cd/m²"; past black or white, the file does not have it.
fn level_text(level: f32, hdr: Option<&Hdr>) -> String {
    let (text, white) = match hdr {
        Some(h) => {
            let nits = Hdr::nits_of_signal(level);
            (tr!("{value} cd/m²", value = decimal(nits as f64, if nits < 10.0 { 1 } else { 0 })), Hdr::pq_signal(h.peak))
        }
        None => (tr!("{value}%", value = decimal((level * 100.0) as f64, 1)), 1.0),
    };
    if (0.0..=white).contains(&level) { text } else { tr!("{level} · cut in the file", level = text) }
}

/// Where the levels of a waveform are.
struct Scale {
    r: Rect,
    /// The lowest and the highest.
    span: (f32, f32),
}

impl Scale {
    fn y(&self, level: f32) -> f32 {
        self.r.bottom() - (level - self.span.0) / (self.span.1 - self.span.0) * self.r.height()
    }

    fn level(&self, y: f32) -> f32 {
        self.span.0 + (self.r.bottom() - y) / self.r.height() * (self.span.1 - self.span.0)
    }
}

/// 0 to 100% graduations of a waveform; what is past them, tinted, is cut in the file.
fn paint_level_graticule(painter: &egui::Painter, s: &Scale) {
    let r = s.r;
    let cut = Color32::from_rgba_unmultiplied(255, 90, 80, 16);
    painter.rect_filled(Rect::from_min_max(r.min, pos2(r.right(), s.y(1.0))), 0.0, cut);
    painter.rect_filled(Rect::from_min_max(pos2(r.left(), s.y(0.0)), r.max), 0.0, cut);
    // Fewer numbers where they would touch each other.
    for k in (0..=4).step_by(if r.height() < 70.0 { 2 } else { 1 }) {
        let y = s.y(k as f32 / 4.0);
        painter.line_segment([pos2(r.left(), y), pos2(r.right(), y)], Stroke::new(1.0, Color32::from_white_alpha(if k % 4 == 0 { 60 } else { 28 })));
        painter.text(pos2(r.left() - 4.0, y), Align2::RIGHT_CENTER, format!("{}", k * 25), theme::digits(theme::TINY), theme::DIM);
    }
}

/// Graduations in cd/m² (PQ scale) of an HDR waveform; the project's reference white and peak
/// are underlined, and what is past the peak, tinted, is cut in the file.
fn paint_nits_graticule(painter: &egui::Painter, s: &Scale, h: &Hdr) {
    let r = s.r;
    let y = |nits: f32| s.y(Hdr::pq_signal(nits));
    painter.rect_filled(Rect::from_min_max(r.min, pos2(r.right(), y(h.peak))), 0.0, Color32::from_rgba_unmultiplied(255, 90, 80, 16));
    let label = |nits: f32| if nits >= 1000.0 { format!("{}k", nits / 1000.0) } else { format!("{nits}") };
    for nits in [0.0, 10.0, 100.0, 1000.0, 4000.0, 10_000.0] {
        if (nits - h.peak).abs() < 1.0 {
            continue;
        }
        painter.line_segment([pos2(r.left(), y(nits)), pos2(r.right(), y(nits))], Stroke::new(1.0, Color32::from_white_alpha(28)));
        painter.text(pos2(r.left() - 4.0, y(nits)), Align2::RIGHT_CENTER, label(nits), theme::digits(theme::TINY), theme::DIM);
    }
    for (nits, color, name) in [(REFERENCE_WHITE, Color32::from_rgba_unmultiplied(140, 190, 255, 90), tr!("white")), (h.peak, Color32::from_rgba_unmultiplied(255, 170, 80, 120), tr!("peak"))] {
        painter.line_segment([pos2(r.left(), y(nits)), pos2(r.right(), y(nits))], Stroke::new(1.0, color));
        painter.text(pos2(r.left() - 4.0, y(nits)), Align2::RIGHT_CENTER, label(nits.round()), theme::digits(theme::TINY), color.to_opaque());
        painter.text(pos2(r.right() - 3.0, y(nits) - 1.0), Align2::RIGHT_BOTTOM, name, theme::digits(theme::TINY), color.to_opaque());
    }
}

/// Circles, targets of the primary colors at 75% and the skin-tone line.
fn paint_vector_graticule(painter: &egui::Painter, r: Rect) {
    let c = r.center();
    let scale = r.width() / scope::SIDE as f32;
    let at = |cb: f32, cr: f32| c + vec2(cb * 2.0 * scope::REACH * scale, -cr * 2.0 * scope::REACH * scale);
    let faint = Stroke::new(1.0, Color32::from_white_alpha(30));
    painter.circle_stroke(c, scope::REACH * scale, faint);
    painter.circle_stroke(c, scope::REACH * scale * 0.5, faint);
    painter.line_segment([c - vec2(scope::REACH * scale, 0.0), c + vec2(scope::REACH * scale, 0.0)], faint);
    painter.line_segment([c - vec2(0.0, scope::REACH * scale), c + vec2(0.0, scope::REACH * scale)], faint);
    // Skin-tone line (I axis, at 123°): well-rendered skin falls on it.
    let a = 123f32.to_radians();
    painter.line_segment([c, c + vec2(a.cos(), -a.sin()) * scope::REACH * scale], Stroke::new(1.0, Color32::from_rgba_unmultiplied(255, 190, 140, 90)));
    for (name, rgb) in [
        (trc("vectorscope", "R"), [0.75, 0.0, 0.0]),
        (trc("vectorscope", "Yl"), [0.75, 0.75, 0.0]),
        (trc("vectorscope", "G"), [0.0, 0.75, 0.0]),
        (trc("vectorscope", "Cy"), [0.0, 0.75, 0.75]),
        (trc("vectorscope", "B"), [0.0, 0.0, 0.75]),
        (trc("vectorscope", "Mg"), [0.75, 0.0, 0.75]),
    ] {
        let (cb, cr) = scope::chroma(rgb);
        let p = at(cb, cr);
        painter.rect_stroke(Rect::from_center_size(p, vec2(9.0, 9.0)), 0.0, Stroke::new(1.0, Color32::from_white_alpha(70)), egui::StrokeKind::Middle);
        let out = (p - c).normalized() * 12.0;
        painter.text(p + out, Align2::CENTER_CENTER, name, theme::digits(theme::TINY), theme::DIM);
    }
}

/// The histogram; `hover`: the level under the mouse is told.
fn paint_histogram(painter: &egui::Painter, r: Rect, h: &Histogram, hdr: Option<&Hdr>, hover: Option<Pos2>) {
    let hist = &h.bins;
    // Scale on the inner levels: a clipped black or white does not squash the rest.
    let top = (0..3).flat_map(|c| hist[c][2..254].iter().copied()).max().unwrap_or(1).max(1) as f32;
    let colors = [
        Color32::from_rgba_unmultiplied(255, 70, 70, 110),
        Color32::from_rgba_unmultiplied(70, 255, 100, 110),
        Color32::from_rgba_unmultiplied(90, 130, 255, 110),
    ];
    let bw = r.width() / scope::BINS as f32;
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
    // How much of the picture is at the ends, if that leaves the rest to be seen.
    let share = |v: f32| decimal((v * 100.0) as f64, 1);
    for (k, text) in [tr!("Black: {share}%", share = share(h.black)), tr!("White: {share}%", share = share(h.white))].iter().enumerate().filter(|_| r.height() > 90.0) {
        theme::badge(painter, r.left_top() + vec2(2.0, 2.0 + 16.0 * k as f32), Align2::LEFT_TOP, text, theme::DIM);
    }
    if let Some(p) = hover.filter(|p| r.contains(*p)) {
        painter.line_segment([pos2(p.x, r.top()), pos2(p.x, r.bottom())], Stroke::new(1.0, Color32::from_white_alpha(110)));
        let left = p.x > r.center().x;
        theme::badge(painter, p + vec2(if left { -8.0 } else { 8.0 }, 0.0), if left { Align2::RIGHT_BOTTOM } else { Align2::LEFT_BOTTOM }, &level_text((p.x - r.left()) / r.width(), hdr), theme::BRIGHT);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rveg_video::scope::Plan;

    fn image(f: impl Fn(usize, usize) -> Color32) -> ColorImage {
        let (w, h) = (64, 36);
        ColorImage::new([w, h], (0..w * h).map(|i| f(i % w, i / w)).collect())
    }

    /// What they cost the interface: `cargo test --release -p rustyveg-app what_the_scopes_cost --
    /// --ignored --nocapture`.
    #[test]
    #[ignore = "measure"]
    fn what_the_scopes_cost() {
        for (w, h) in [(1920usize, 1080usize), (3840, 2160)] {
            let img = ColorImage::new([w, h], (0..w * h).map(|i| Color32::from_rgb((i % w * 255 / w) as u8, (i / w * 255 / h) as u8, (i * 7 % 256) as u8)).collect());
            let time = |name: &str, f: &dyn Fn()| {
                f();
                let t0 = std::time::Instant::now();
                (0..5).for_each(|_| f());
                println!("{w} × {h}, {name}: {:.1} ms", t0.elapsed().as_secs_f64() * 200.0);
            };
            let plan = Plan::new(w as u32, h as u32, None, ScopeMode::All.wanted());
            let count = |plan: &Plan| plan.count(|i| { let p = img.pixels()[i]; let c = [p.r(), p.g(), p.b()].map(|v| v as f32 / 255.0); (c, c) });
            let counts = count(&plan);
            let m = plan.measure(&counts);
            let quarter = |mode: ScopeMode| Plan::new(w as u32 / 2, h as u32 / 2, None, mode.wanted());
            time("a pixel out of four counted here for the four", &|| drop(count(&quarter(ScopeMode::All))));
            time("for the waveform", &|| drop(count(&quarter(ScopeMode::Waveform))));
            time("their light", &|| drop(plan.measure(&counts)));
            time("waveform drawn", &|| drop(waveform(m.waveform.as_ref().unwrap(), false)));
            time("parade drawn", &|| drop(waveform(m.parade.as_ref().unwrap(), true)));
            time("vectorscope drawn", &|| drop(vectorscope(m.vector.as_ref().unwrap())));
            time("zebras", &|| drop(zebra_image(&img, 250)));
        }
    }

    #[test]
    fn each_scope_is_drawn_in_its_colors() {
        let plan = Plan::new(64, 36, None, ScopeMode::All.wanted());
        let m = plan.measure(&plan.count(|_| ([0.8, 0.0, 0.0], [0.8, 0.0, 0.0])));
        let lit = |img: &ColorImage| img.pixels().iter().filter(|p| **p != Color32::TRANSPARENT && **p != Color32::from_rgb_additive(0, 0, 0)).copied().collect::<Vec<_>>();
        // The parade: red on the left, blue on the right.
        let parade = waveform(m.parade.as_ref().unwrap(), true);
        let (w, third) = (parade.resolution()[0], parade.resolution()[0] / 3);
        for (c, strongest) in [(0, 0), (1, 1), (2, 2)] {
            let p = (0..parade.resolution()[1]).map(|y| parade.pixels()[y * w + c * third + third / 2]).max_by_key(|p| p[strongest]).unwrap();
            assert!((0..3).all(|k| k == strongest || p[k] < p[strongest]), "{c}: {p:?}");
        }
        // Red is red on the vectorscope.
        let vector = lit(&vectorscope(m.vector.as_ref().unwrap()));
        assert!(!vector.is_empty() && vector.iter().all(|p| p.r() > p.g() && p.r() > p.b()), "{vector:?}");
    }

    #[test]
    fn a_level_past_white_says_that_the_file_cuts_it() {
        assert_eq!(level_text(0.5, None), "50.0%");
        assert_eq!(level_text(1.06, None), "106.0% · cut in the file");
        assert!(level_text(-0.02, None).contains("cut"));
        let h = Hdr::default();
        assert_eq!(level_text(Hdr::pq_signal(203.0), Some(&h)), "203 cd/m²");
        assert!(level_text(Hdr::pq_signal(h.peak * 2.0), Some(&h)).contains("cut"));
    }

    #[test]
    fn the_four_scopes_share_the_room() {
        for (size, across) in [((600.0, 400.0), 2), ((1600.0, 300.0), 4), ((200.0, 900.0), 1)] {
            let whole = Rect::from_min_size(pos2(10.0, 20.0), vec2(size.0, size.1));
            let cells = cells(whole);
            assert_eq!(cells.iter().filter(|c| c.top() == whole.top()).count(), across);
            assert!(cells.iter().all(|c| whole.expand(0.01).contains_rect(*c) && c.area() > 0.2 * whole.area()));
            assert!((0..4).all(|i| (0..i).all(|j| !cells[i].shrink(0.1).intersects(cells[j]))));
        }
    }

    #[test]
    fn zebras_and_the_eyedropper_read_the_picture() {
        let grey = image(|_, _| Color32::from_gray(128));
        let z = zebra_image(&image(|x, _| if x < 32 { Color32::from_gray(100) } else { Color32::WHITE }), zebra_threshold(None));
        assert_eq!(z.pixels()[5], Color32::TRANSPARENT);
        assert_ne!(z.pixels()[40], Color32::TRANSPARENT);
        assert_eq!(sample(&grey, 0.5, 0.5), [128.0 / 255.0; 3]);
    }
}
