//! Video sources and "media generators".
//!
//! [`VideoSource`] is the contract of every video media: **random** access to any frame by its
//! number. The files read through FFmpeg implement it in `rveg-media`; the generators are here.

use std::f32::consts::{PI, TAU};
use std::fmt::Debug;
use std::sync::{Arc, Mutex};

use rveg_core::i18n::{decimal, n_};
use rveg_core::{FrameRate, ParamSpec, Params, PluginInfo, Time};

use crate::draw::{fill_circle, fill_rect, stroke_circle, stroke_line};
use crate::text::{draw_text, text_height, text_width};
use crate::{Frame, Picture, Rgba};

pub trait VideoSource: Debug + Send + Sync {
    /// Native size in pixels.
    fn size(&self) -> (u32, u32);
    /// Native frame rate (a still image has one too: the project's).
    fn frame_rate(&self) -> FrameRate;
    /// Media duration; `None` for an endless generator.
    fn duration(&self) -> Option<Time>;
    /// The same picture at every instant (photo, title, plain color): it has no start and no end.
    fn is_still(&self) -> bool {
        false
    }
    /// Its color, when it is the same all over and at every instant: nothing has to be read, and no picture of
    /// it to be kept, to know what it looks like.
    fn plain(&self) -> Option<Rgba> {
        None
    }
    /// Frame number `index`, without depending on the previous frames.
    fn frame(&self, index: i64) -> Frame;
    /// Frame number `index`, about to be reduced to `size`: a decoder can read it smaller than
    /// native, never smaller than that (much faster). `copy`: its light copy
    /// ([`VideoSource::copy_size`]) can stand for it.
    fn frame_for(&self, index: i64, size: (u32, u32), copy: bool) -> Frame {
        let _ = (size, copy);
        self.frame(index)
    }
    /// [`VideoSource::frame_for`], still as the file keeps it when the engine that renders can do the
    /// rest: lighter, and faster to come by.
    fn picture_for(&self, index: i64, size: (u32, u32), copy: bool) -> Picture {
        Picture::Rgb(self.frame_for(index, size, copy))
    }
    /// Size of the frames read for `size`: native, or a whole fraction of it.
    fn read_size(&self, size: (u32, u32)) -> (u32, u32) {
        let _ = size;
        self.size()
    }
    /// It has no pixels of its own: [`VideoSource::frame_for`] draws it at any size, larger than its
    /// own too.
    fn any_size(&self) -> bool {
        false
    }
    /// It has a picture at every instant, not only at its frames: a timeline of the project, slowed
    /// down, shows all the pictures of what is on it.
    fn is_continuous(&self) -> bool {
        false
    }
    /// Size of the light copy of this video (a proxy), if it has one: any of its frames is read in
    /// no time.
    fn copy_size(&self) -> Option<(u32, u32)> {
        None
    }
    /// Whether [`VideoSource::frame_for`] gives this frame, without the copy, in no time.
    fn at_hand(&self, index: i64, size: (u32, u32)) -> bool {
        let _ = (index, size);
        true
    }
    /// Small image for the timeline. A decoder can produce it separately, without disturbing the
    /// playback in progress; called off the interface thread.
    fn thumbnail(&self, index: i64, width: u32, height: u32) -> Frame {
        self.frame(index).downscale(width.max(1), height.max(1))
    }
    /// Color space detected in the file (HDR, Rec.2020); Rec.709 by default.
    fn color_space(&self) -> crate::color::ColorSpace {
        crate::color::ColorSpace::Rec709
    }
}

/// Solid color ("Solid Color").
#[derive(Debug, Clone)]
pub struct SolidColor {
    pub width: u32,
    pub height: u32,
    pub color: Rgba,
}

impl VideoSource for SolidColor {
    fn is_still(&self) -> bool {
        true
    }
    fn any_size(&self) -> bool {
        true
    }
    fn plain(&self) -> Option<Rgba> {
        Some(self.color)
    }
    fn frame_for(&self, _: i64, (width, height): (u32, u32), _: bool) -> Frame {
        Frame::filled(width, height, self.color)
    }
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

/// Still image (imported photo): rendered once, served for every frame.
#[derive(Debug, Clone)]
pub struct StillImage {
    pub image: Frame,
}

impl VideoSource for StillImage {
    fn is_still(&self) -> bool {
        true
    }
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

/// Nothing, at a size: the source of an adjustment clip, which the engine never reads.
#[derive(Debug)]
pub struct Transparent {
    pub width: u32,
    pub height: u32,
}

impl VideoSource for Transparent {
    fn is_still(&self) -> bool {
        true
    }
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
        Frame::filled(self.width, self.height, Rgba::TRANSPARENT)
    }
}

/// Title card: centered text on a transparent background ("Titles & Text").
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
    fn is_still(&self) -> bool {
        true
    }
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

/// "Clock" test pattern: a hand makes one turn per second of media, a ball crosses the screen
/// in two seconds and the source frame number is displayed. Ideal for checking velocity
/// (slow motion, freeze, reverse) and motion blur.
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

/// Animated plasma (sum of sinusoids): lots of colors and detail, perfect for judging color
/// effects, blur and sharpening.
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
        // Fine sharp lines: blur and sharpening show up right away.
        for i in 0..8 {
            let x = (i as f32 + 0.5) * self.width as f32 / 8.0;
            stroke_line(&mut f, (x, 0.0), (x, self.height as f32), 1.0, Rgba::with_alpha(1.0, 1.0, 1.0, 0.6));
        }
        f
    }
}

/// High-definition synthetic landscape (sky, sun, mountains, lake): the demo's Pan/Crop "photo".
/// Rendered once then served by [`StillImage`].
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
    // Reflection of the sun on the lake.
    for i in 0..14 {
        let y = horizon + 8.0 + i as f32 * h * 0.02;
        let half = sr * (1.2 - i as f32 * 0.06);
        stroke_line(&mut f, (sx - half, y), (sx + half, y), 3.0, Rgba::with_alpha(1.0, 0.9, 0.6, 0.35));
    }
    f
}

/// A place to fill in a template. There may be dozens: its card is drawn at the size it is asked for,
/// and only the last one is kept.
#[derive(Debug)]
struct SlotCard {
    width: u32,
    height: u32,
    number: u32,
    length: f32,
    drawn: Mutex<Option<Frame>>,
}

impl VideoSource for SlotCard {
    fn is_still(&self) -> bool {
        true
    }
    fn any_size(&self) -> bool {
        true
    }
    fn size(&self) -> (u32, u32) {
        (self.width, self.height)
    }
    fn frame_rate(&self) -> FrameRate {
        FrameRate::FPS_30
    }
    fn duration(&self) -> Option<Time> {
        None
    }
    fn frame(&self, index: i64) -> Frame {
        self.frame_for(index, self.size(), false)
    }
    fn frame_for(&self, _: i64, size: (u32, u32), _: bool) -> Frame {
        let mut drawn = self.drawn.lock().unwrap_or_else(|e| e.into_inner());
        if drawn.as_ref().is_none_or(|f| f.size() != size) {
            *drawn = Some(slot_card(size.0, size.1, self.number, self.length));
        }
        drawn.clone().expect("drawn just now")
    }
}

/// The card of a place to fill: a color of its own, its number and the footage it needs. Low in the
/// picture: titles are often in the middle.
fn slot_card(width: u32, height: u32, number: u32, length: f32) -> Frame {
    let (w, h) = (width as f32, height as f32);
    let small = w.min(h);
    // Neighbors far apart on the color wheel.
    let hue = (0.55 + number as f32 * 0.381_966).fract() * 6.0;
    let shade = |v: f32| crate::creative::from_hsv(hue, 0.55, v);
    let (top, bottom, line) = (shade(0.40), shade(0.13), shade(0.62));
    let (inset, thin) = (small * 0.055, (small * 0.006).max(1.0));
    let mut f = Frame::from_fn(width, height, |x, y| {
        let (x, y) = (x as f32 + 0.5, y as f32 + 0.5);
        let k = (0.35 * x / w + 0.65 * y / h).clamp(0.0, 1.0);
        let edge = (x.min(w - x) - inset).min(y.min(h - y) - inset);
        let on = if (0.0..thin).contains(&edge) { 0.7 } else { 0.0 };
        let of = |c: usize| {
            let ground = top[c] + (bottom[c] - top[c]) * k;
            ground + (line[c] - ground) * on
        };
        Rgba::rgb(of(0), of(1), of(2))
    });
    let middle = h - small * 0.255;
    write_in(&mut f, &number.to_string(), small * 0.25, middle, [1.0; 3], 0.92);
    if length > 0.0 {
        write_in(&mut f, &format!("{} s", decimal(f64::from(length), 1)), small * 0.085, middle + small * 0.145, line.map(|c| (c * 1.5).min(1.0)), 1.0);
    }
    f
}

/// Writes `text` in the middle of a line, `size` pixels high at `y`.
fn write_in(f: &mut Frame, text: &str, size: f32, y: f32, color: [f32; 3], strength: f32) {
    let (w, h) = f.size();
    let Some((tw, th, cover)) = crate::title::sample(text, "Segoe UI", size.min(700.0)) else {
        // No font: the bitmap one.
        let scale = ((size / 9.0) as u32).max(1);
        draw_text(f, (i64::from(w) - i64::from(text_width(text, scale))) / 2, y as i64 - i64::from(text_height(scale)) / 2, scale, Rgba::rgb(color[0], color[1], color[2]), text);
        return;
    };
    let (left, top) = ((i64::from(w) - i64::from(tw)) / 2, y as i64 - i64::from(th) / 2);
    for (i, c) in cover.iter().enumerate().filter(|(_, c)| **c > 0.0) {
        let (x, y) = (left + i as i64 % i64::from(tw), top + i as i64 / i64::from(tw));
        if (0..i64::from(w)).contains(&x) && (0..i64::from(h)).contains(&y) {
            let p = &mut f.pixels_mut()[(y * i64::from(w) + x) as usize];
            let k = c * strength;
            (p.r, p.g, p.b) = (p.r + (color[0] - p.r) * k, p.g + (color[1] - p.g) * k, p.b + (color[2] - p.b) * k);
        }
    }
}

/// Offline media (file not found, decoder failure): an explicit red test pattern rather than a
/// crash — like "Media Offline" in other software.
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
        // The bitmap font is Latin only: a translation it cannot draw stays in English.
        let title = match rveg_core::tr!("MEDIA OFFLINE") {
            t if crate::text::can_draw(t) => t,
            _ => "MEDIA OFFLINE",
        };
        let x = (width as i64 - text_width(title, scale * 2) as i64) / 2;
        draw_text(&mut image, x, height as i64 / 2 - 20 * scale as i64, scale * 2, Rgba::WHITE, title);
        // Same for the reason given by the caller (translated there).
        let reason: String = if crate::text::can_draw(reason) { reason } else { "MEDIA NOT FOUND" }.chars().take(60).collect();
        let x = (width as i64 - text_width(&reason, scale) as i64) / 2;
        draw_text(&mut image, x.max(4), height as i64 / 2 + 10 * scale as i64, scale, Rgba::hex(0xFFB0B0), &reason);
        OfflineMedia { image }
    }

    /// A media that is still being opened: nothing to see yet.
    pub fn waiting() -> OfflineMedia {
        OfflineMedia { image: Frame::from_fn(16, 9, |_, _| Rgba::TRANSPARENT) }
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

/// Media generator as a plug-in ("Media Generators").
pub trait VideoGenerator: Debug + Send + Sync {
    fn info(&self) -> &'static PluginInfo;
    /// Creates the source at the requested size and frame rate.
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
    name: n_("Solid color"),
    category: n_("Generators"),
    params: &[ParamSpec::color("color", n_("Color"), [0.1, 0.1, 0.12, 1.0])],
};
const CLOCK_RATES: &[&str] = &[n_("30 fps"), n_("60 fps"), n_("120 fps"), n_("240 fps")];
static CLOCK: PluginInfo = PluginInfo {
    id: "rveg.gen.clock",
    name: n_("Clock test pattern"),
    category: n_("Generators"),
    params: &[
        ParamSpec::color("accent", n_("Hand color"), [1.0, 0.42, 0.21, 1.0]),
        ParamSpec::choice("rate", n_("Frame rate"), CLOCK_RATES, 3),
    ],
};
static PLASMA: PluginInfo = PluginInfo { id: "rveg.gen.plasma", name: n_("Plasma"), category: n_("Generators"), params: &[] };
static TEXT: PluginInfo = PluginInfo {
    id: "rveg.gen.text",
    name: n_("Pixel text"),
    category: n_("Generators"),
    params: &[
        ParamSpec::text("text", n_("Text"), "TITLE"),
        ParamSpec::float("size", n_("Size"), "", 1.0, 20.0, 4.0),
        ParamSpec::color("color", n_("Color"), [1.0, 1.0, 1.0, 1.0]),
        ParamSpec::color("background", n_("Background"), [0.0, 0.0, 0.0, 0.55]),
    ],
};
/// Id of the adjustment clip: its picture is what lies beneath its track, so its effects, color
/// grade and Pan/Crop apply to every track below it (Premiere Pro's adjustment layer, DaVinci
/// Resolve's adjustment clip). The engine reads it in place of a source; alone, it is transparent.
pub const ADJUSTMENT_ID: &str = "rveg.gen.adjustment";
static ADJUSTMENT: PluginInfo = PluginInfo { id: ADJUSTMENT_ID, name: n_("Adjustment clip"), category: n_("Generators"), params: &[] };
/// Id of a place to fill in a template: a card with its number and how long it lasts.
pub const SLOT_ID: &str = "rveg.gen.slot";
static SLOT: PluginInfo = PluginInfo {
    id: SLOT_ID,
    name: n_("Clip to choose"),
    category: n_("Generators"),
    params: &[ParamSpec::float("number", n_("Number"), "", 1.0, 9999.0, 1.0), ParamSpec::float("length", n_("Length"), n_("s"), 0.0, 36_000.0, 0.0)],
};
static LANDSCAPE: PluginInfo = PluginInfo { id: "rveg.gen.landscape", name: n_("Landscape (test photo)"), category: n_("Generators"), params: &[] };
static CHECKER: PluginInfo = PluginInfo {
    id: "rveg.gen.checker",
    name: n_("Checkerboard"),
    category: n_("Generators"),
    params: &[
        ParamSpec::float("cell", n_("Square size"), n_("px"), 2.0, 512.0, 40.0),
        ParamSpec::color("a", n_("Color 1"), [0.9, 0.9, 0.9, 1.0]),
        ParamSpec::color("b", n_("Color 2"), [0.2, 0.2, 0.2, 1.0]),
    ],
};

/// All built-in generators.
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
        g(&ADJUSTMENT, |_, width, height, _| Arc::new(Transparent { width, height })),
        g(&SLOT, |p, width, height, _| Arc::new(SlotCard { width, height, number: p.float("number", Time::ZERO).round() as u32, length: p.float("length", Time::ZERO), drawn: Mutex::default() })),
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
        // Same index → same frame, whatever the order of requests.
        let a = clock.frame(17);
        let _ = clock.frame(3);
        assert_eq!(a, clock.frame(17));
        assert_ne!(clock.frame(0), clock.frame(30));
    }
}
