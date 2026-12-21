//! Titles: text set in the fonts of the computer (`font`), as Vegas's Titles & Text, Premiere
//! Pro's type tool, DaVinci Resolve's Text+ and CapCut's text, with what they share: weight and
//! italic, size, alignment, letter and line spacing, rotation, a color, an **outline**, a
//! **glow**, a **shadow** and a **background** with rounded corners.
//!
//! A title is an effect that draws (`VideoFx::generates`): dropped on an empty spot of a track it
//! becomes a clip of its own, which the animations, masks, Pan/Crop and effects of any clip then
//! move and change; on a clip, it is written over its picture, or under it (behind a cut-out
//! subject), or inside it.
//!
//! The text is laid out line by line, glyph by glyph, with the font's kerning; a character the
//! font lacks comes from another font of the computer. The outlines, placed and turned in the
//! frame, are **rasterized exactly** (the area each pixel's square has inside them, the way font
//! renderers do), and the **distance** from each pixel to the outlines is measured from their
//! segments themselves: the outline, the glow and the shadow are drawn from it, as smooth at any
//! width as the letters. This field is computed once for a text, a font, a size and a place, and
//! kept (`FIELDS`); both engines then draw the title from it with the same arithmetic (`fx_title`).

use std::sync::{Arc, Mutex, OnceLock};

use rveg_core::i18n::n_;
use rveg_core::{ParamSpec, Params, PluginInfo};

use crate::distort::{CENTER_X, CENTER_Y};
use crate::font::{self, Face, Seg};
use crate::fx::{FxContext, VideoFx, plugin};
use crate::generate::{draw_of, draw_spec, drawn};
use crate::gpu::FxKernel;
use crate::secondary::{par_chunks, smoothstep};
use crate::transition::par_frame;
use crate::{Frame, Rgba};

const TITLES: &str = n_("Titles");

/// The weights offered, 100 to 900.
pub const WEIGHTS: &[&str] = &[
    n_("Thin (100)"),
    n_("Extra light (200)"),
    n_("Light (300)"),
    n_("Regular (400)"),
    n_("Medium (500)"),
    n_("Semibold (600)"),
    n_("Bold (700)"),
    n_("Extra bold (800)"),
    n_("Black (900)"),
];
const ALIGNS: &[&str] = &[n_("Left"), n_("Center"), n_("Right")];

/// What a text is set in.
#[derive(Clone, Debug, PartialEq)]
pub struct TextStyle {
    pub family: String,
    pub weight: u16,
    pub italic: bool,
    /// The size of an em, in pixels.
    pub size: f32,
    /// Added between letters, in ems.
    pub tracking: f32,
    /// The lines' spacing, as a share of the font's own.
    pub leading: f32,
    /// 0 left, 1 centered, 2 right.
    pub align: u32,
}

/// A glyph laid out: its face, where its pen stands on its baseline (pixels, y down, from the
/// block's center) and its pixels per font unit.
#[derive(Clone, Debug)]
pub struct Placed {
    pub face: Arc<Face>,
    pub glyph: u16,
    pub x: f32,
    pub y: f32,
    pub scale: f32,
}

/// A text laid out around its center.
#[derive(Clone, Debug, Default)]
pub struct Layout {
    pub glyphs: Vec<Placed>,
    /// Half the block's width and height (pixels): from the first line's ascent to the last
    /// one's descent, as wide as its longest line.
    pub half: [f32; 2],
}

/// The face that draws `c`: the chosen one, otherwise the first fallback that has it (the
/// chosen face's missing glyph if none does).
fn face_for(primary: &Arc<Face>, c: char) -> (Arc<Face>, u16) {
    if let Some(g) = primary.glyph(c) {
        return (primary.clone(), g);
    }
    font::fallbacks().iter().find_map(|f| f.glyph(c).map(|g| (f.clone(), g))).unwrap_or_else(|| (primary.clone(), 0))
}

/// `text` laid out in `style`, line by line (`\n`), with the fonts' kerning.
pub fn layout(text: &str, style: &TextStyle) -> Layout {
    let Some(primary) = font::face(&style.family, style.weight, style.italic) else { return Layout::default() };
    let ps = style.size / primary.units_per_em;
    let (ascent, descent) = (primary.ascent * ps, primary.descent * ps);
    let line = (primary.ascent + primary.descent + primary.line_gap) * ps * style.leading;
    let track = style.tracking * style.size;
    let mut rows: Vec<(Vec<Placed>, f32)> = Vec::new();
    for text in text.split('\n').map(|l| l.trim_end_matches('\r')) {
        let mut row: Vec<Placed> = Vec::new();
        let mut x = 0.0;
        for c in text.chars().filter(|c| !c.is_control()) {
            let (face, glyph) = face_for(&primary, c);
            let scale = style.size / face.units_per_em;
            if let Some(prev) = row.last().filter(|p| Arc::ptr_eq(&p.face, &face)) {
                x += face.kerning(prev.glyph, glyph) * scale;
            }
            let advance = face.advance(glyph) * scale;
            row.push(Placed { face, glyph, x, y: 0.0, scale });
            x += advance + track;
        }
        let width = if row.is_empty() { 0.0 } else { x - track };
        rows.push((row, width.max(0.0)));
    }
    let width = rows.iter().map(|r| r.1).fold(0.0, f32::max);
    let height = ascent + descent + line * (rows.len() - 1) as f32;
    let mut glyphs = Vec::new();
    for (k, (row, w)) in rows.into_iter().enumerate() {
        let dx = match style.align {
            0 => -width / 2.0,
            2 => width / 2.0 - w,
            _ => -w / 2.0,
        };
        let baseline = -height / 2.0 + ascent + line * k as f32;
        glyphs.extend(row.into_iter().map(|p| Placed { x: p.x + dx, y: baseline, ..p }));
    }
    Layout { glyphs, half: [width / 2.0, height / 2.0] }
}

// ---------------------------------------------------------------------------------------------
// The field: coverage and distance

/// The outlines of a title around a part of the frame: for each pixel of the rectangle at
/// (`x0`, `y0`) of `w` × `h` pixels, the share of it inside the letters and its distance to their
/// edge (pixels; negative inside, at most `reach`).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Field {
    pub x0: i32,
    pub y0: i32,
    pub w: u32,
    pub h: u32,
    pub reach: f32,
    /// Coverage and distance, pixel by pixel, row by row.
    pub data: Vec<f32>,
}

/// The outlines of a layout as line segments (x0, y0, x1, y1) in frame pixels: its center at
/// `center`, turned by `angle` (radians, clockwise on screen), curves flattened to within a
/// twentieth of a pixel.
pub fn segments(l: &Layout, center: [f32; 2], angle: f32) -> Vec<[f32; 4]> {
    let (sin, cos) = angle.sin_cos();
    let mut out = Vec::new();
    for g in &l.glyphs {
        let place = |p: [f32; 2]| {
            let (lx, ly) = (g.x + p[0] * g.scale, g.y - p[1] * g.scale);
            [center[0] + lx * cos - ly * sin, center[1] + lx * sin + ly * cos]
        };
        let (mut cur, mut start) = ([0.0; 2], [0.0; 2]);
        let push = |a: [f32; 2], b: [f32; 2], out: &mut Vec<[f32; 4]>| {
            if a != b {
                out.push([a[0], a[1], b[0], b[1]]);
            }
        };
        for s in g.face.outline(g.glyph) {
            match s {
                Seg::Move(p) => {
                    if cur != start {
                        push(cur, start, &mut out);
                    }
                    cur = place(p);
                    start = cur;
                }
                Seg::Line(p) => {
                    let p = place(p);
                    push(cur, p, &mut out);
                    cur = p;
                }
                Seg::Quad(c, p) => {
                    let (c, p) = (place(c), place(p));
                    let dd = ((cur[0] - 2.0 * c[0] + p[0]).powi(2) + (cur[1] - 2.0 * c[1] + p[1]).powi(2)).sqrt();
                    let n = ((dd / (8.0 * 0.05)).sqrt().ceil() as usize).clamp(1, 64);
                    let mut prev = cur;
                    for k in 1..=n {
                        let t = k as f32 / n as f32;
                        let u = 1.0 - t;
                        let q = [u * u * cur[0] + 2.0 * u * t * c[0] + t * t * p[0], u * u * cur[1] + 2.0 * u * t * c[1] + t * t * p[1]];
                        push(prev, q, &mut out);
                        prev = q;
                    }
                    cur = p;
                }
                Seg::Cubic(a, b, p) => {
                    let (a, b, p) = (place(a), place(b), place(p));
                    let d1 = ((cur[0] - 2.0 * a[0] + b[0]).powi(2) + (cur[1] - 2.0 * a[1] + b[1]).powi(2)).sqrt();
                    let d2 = ((a[0] - 2.0 * b[0] + p[0]).powi(2) + (a[1] - 2.0 * b[1] + p[1]).powi(2)).sqrt();
                    let n = ((0.75 * d1.max(d2) / 0.05).sqrt().ceil() as usize).clamp(1, 96);
                    let mut prev = cur;
                    for k in 1..=n {
                        let t = k as f32 / n as f32;
                        let u = 1.0 - t;
                        let w = [u * u * u, 3.0 * u * u * t, 3.0 * u * t * t, t * t * t];
                        let q = [w[0] * cur[0] + w[1] * a[0] + w[2] * b[0] + w[3] * p[0], w[0] * cur[1] + w[1] * a[1] + w[2] * b[1] + w[3] * p[1]];
                        push(prev, q, &mut out);
                        prev = q;
                    }
                    cur = p;
                }
                Seg::Close => {
                    push(cur, start, &mut out);
                    cur = start;
                }
            }
        }
        if cur != start {
            push(cur, start, &mut out);
        }
    }
    out
}

/// Adds the signed area of segment `a` → `b` to the accumulation rows of a raster `h` rows high,
/// `stride` cells wide (two more than its width; x within [0, width]).
fn raster_line(acc: &mut [f32], stride: usize, h: usize, a: [f32; 2], b: [f32; 2]) {
    if a[1] == b[1] {
        return;
    }
    let (dir, p0, p1) = if a[1] < b[1] { (1.0, a, b) } else { (-1.0, b, a) };
    let dxdy = (p1[0] - p0[0]) / (p1[1] - p0[1]);
    let (top, bottom) = (p0[1].max(0.0), p1[1].min(h as f32));
    if top >= bottom {
        return;
    }
    let mut x = p0[0] + (top - p0[1]) * dxdy;
    for row in top.floor() as usize..(bottom.ceil() as usize).min(h) {
        let dy = ((row + 1) as f32).min(bottom) - (row as f32).max(top);
        let next = x + dxdy * dy;
        let d = dy * dir;
        let line = &mut acc[row * stride..(row + 1) * stride];
        let (x0, x1) = if x < next { (x, next) } else { (next, x) };
        let x0f = x0.floor();
        let (x0i, x1i) = (x0f as usize, x1.ceil() as usize);
        if x1i <= x0i + 1 {
            let m = 0.5 * (x + next) - x0f;
            line[x0i] += d - d * m;
            line[x0i + 1] += d * m;
        } else {
            let s = 1.0 / (x1 - x0);
            let x0r = x0 - x0f;
            let a0 = 0.5 * s * (1.0 - x0r) * (1.0 - x0r);
            let x1r = x1 - x1.ceil() + 1.0;
            let am = 0.5 * s * x1r * x1r;
            line[x0i] += d * a0;
            if x1i == x0i + 2 {
                line[x0i + 1] += d * (1.0 - a0 - am);
            } else {
                let a1 = s * (1.5 - x0r);
                line[x0i + 1] += d * (a1 - a0);
                for c in &mut line[x0i + 2..x1i - 1] {
                    *c += d * s;
                }
                let a2 = a1 + (x1i - x0i - 3) as f32 * s;
                line[x1i - 1] += d * (1.0 - a2 - am);
            }
            line[x1i] += d * am;
        }
        x = next;
    }
}

/// Segment `a` → `b` cut at x = `lo` and x = `hi`, the parts beyond brought onto those lines
/// (what lies left of the raster covers it all the way, what lies right of it nothing).
fn clip_x(a: [f32; 2], b: [f32; 2], lo: f32, hi: f32, out: &mut Vec<([f32; 2], [f32; 2])>) {
    let mut cuts = vec![0.0f32, 1.0];
    for edge in [lo, hi] {
        if (a[0] - edge) * (b[0] - edge) < 0.0 {
            cuts.push((edge - a[0]) / (b[0] - a[0]));
        }
    }
    cuts.sort_by(f32::total_cmp);
    let at = |t: f32| [(a[0] + (b[0] - a[0]) * t).clamp(lo, hi), a[1] + (b[1] - a[1]) * t];
    for w in cuts.windows(2) {
        out.push((at(w[0]), at(w[1])));
    }
}

/// Distance from (`px`, `py`) to segment `s`.
fn seg_distance(s: &[f32; 4], px: f32, py: f32) -> f32 {
    let (dx, dy) = (s[2] - s[0], s[3] - s[1]);
    let len2 = dx * dx + dy * dy;
    let t = if len2 > 0.0 { (((px - s[0]) * dx + (py - s[1]) * dy) / len2).clamp(0.0, 1.0) } else { 0.0 };
    let (ex, ey) = (s[0] + dx * t - px, s[1] + dy * t - py);
    (ex * ex + ey * ey).sqrt()
}

/// The field of `segs` within `reach` of them and inside `clip` (x0, y0, x1, y1).
pub fn field(segs: &[[f32; 4]], reach: f32, clip: [i32; 4]) -> Field {
    if segs.is_empty() {
        return Field { reach, ..Field::default() };
    }
    let (mut lo, mut hi) = ([f32::MAX; 2], [f32::MIN; 2]);
    for s in segs {
        lo = [lo[0].min(s[0]).min(s[2]), lo[1].min(s[1]).min(s[3])];
        hi = [hi[0].max(s[0]).max(s[2]), hi[1].max(s[1]).max(s[3])];
    }
    let pad = reach + 1.0;
    let x0 = ((lo[0] - pad).floor() as i32).max(clip[0]);
    let y0 = ((lo[1] - pad).floor() as i32).max(clip[1]);
    let x1 = ((hi[0] + pad).ceil() as i32).min(clip[2]);
    let y1 = ((hi[1] + pad).ceil() as i32).min(clip[3]);
    if x1 <= x0 || y1 <= y0 {
        return Field { reach, ..Field::default() };
    }
    let (w, h) = ((x1 - x0) as usize, (y1 - y0) as usize);
    let local: Vec<[f32; 4]> = segs.iter().map(|s| [s[0] - x0 as f32, s[1] - y0 as f32, s[2] - x0 as f32, s[3] - y0 as f32]).collect();
    // Coverage: the signed areas, summed along each row.
    let stride = w + 2;
    let mut acc = vec![0.0f32; stride * h];
    let mut parts = Vec::new();
    for s in &local {
        parts.clear();
        clip_x([s[0], s[1]], [s[2], s[3]], 0.0, w as f32, &mut parts);
        for &(a, b) in &parts {
            raster_line(&mut acc, stride, h, a, b);
        }
    }
    let mut data = vec![0.0f32; 2 * w * h];
    for row in 0..h {
        let mut sum = 0.0;
        for col in 0..w {
            sum += acc[row * stride + col];
            data[2 * (row * w + col)] = sum.abs().min(1.0);
            data[2 * (row * w + col) + 1] = reach;
        }
    }
    // Distance: from each pixel's center to the nearest segment, rows spread over the cores.
    par_chunks(&mut data, 2 * w, |start, chunk| {
        let (row0, rows) = (start / (2 * w), chunk.len() / (2 * w));
        for s in &local {
            let (sy0, sy1) = (s[1].min(s[3]) - reach, s[1].max(s[3]) + reach);
            let r0 = ((sy0 - 0.5).floor().max(row0 as f32) as usize).min(row0 + rows);
            let r1 = ((sy1 + 0.5).ceil().max(0.0) as usize).min(row0 + rows);
            if r0 >= r1 {
                continue;
            }
            let (sx0, sx1) = (s[0].min(s[2]) - reach, s[0].max(s[2]) + reach);
            let c0 = (sx0 - 0.5).floor().max(0.0) as usize;
            let c1 = ((sx1 + 0.5).ceil().max(0.0) as usize).min(w);
            for row in r0..r1 {
                let py = row as f32 + 0.5;
                let line = &mut chunk[2 * (row - row0) * w..2 * (row - row0 + 1) * w];
                for col in c0..c1 {
                    let d = seg_distance(s, col as f32 + 0.5, py);
                    let cell = &mut line[2 * col + 1];
                    if d < *cell {
                        *cell = d;
                    }
                }
            }
        }
        for px in chunk.chunks_exact_mut(2) {
            if px[0] >= 0.5 {
                px[1] = -px[1];
            }
        }
    });
    Field { x0, y0, w: w as u32, h: h as u32, reach, data }
}

/// `text` written in family `family` at `size` pixels: its coverage, `w` × `h` pixels, row by
/// row (the font menu shows each family's name in its own letters). `None` when it draws nothing.
pub fn sample(text: &str, family: &str, size: f32) -> Option<(u32, u32, Vec<f32>)> {
    let l = layout(text, &TextStyle { family: family.to_owned(), weight: 400, italic: false, size, tracking: 0.0, leading: 1.0, align: 0 });
    let (w, h) = ((2.0 * l.half[0]).ceil() as u32 + 4, (2.0 * l.half[1]).ceil() as u32 + 2);
    if l.glyphs.is_empty() || w > 4096 || h > 1024 {
        return None;
    }
    let f = field(&segments(&l, [w as f32 / 2.0, h as f32 / 2.0], 0.0), 0.0, [0, 0, w as i32, h as i32]);
    let mut out = vec![0.0; (w * h) as usize];
    for j in 0..f.h {
        for i in 0..f.w {
            let (x, y) = (f.x0 + i as i32, f.y0 + j as i32);
            out[(y as u32 * w + x as u32) as usize] = f.data[2 * (j * f.w + i) as usize];
        }
    }
    out.iter().any(|c| *c > 0.0).then_some((w, h, out))
}

/// What a field is made from.
#[derive(Clone, Debug, PartialEq)]
struct FieldKey {
    text: String,
    style: TextStyle,
    center: [f32; 2],
    angle: f32,
    reach: f32,
    clip: [i32; 4],
}

type Fields = Mutex<Vec<(FieldKey, Arc<Field>)>>;
/// The fields last computed, the most recent last (a title that does not change is not set again
/// frame after frame).
static FIELDS: OnceLock<Fields> = OnceLock::new();

fn cached_field(key: FieldKey, make: impl FnOnce() -> Field) -> Arc<Field> {
    let cache = FIELDS.get_or_init(Default::default);
    if let Some(f) = cache.lock().ok().and_then(|c| c.iter().find(|(k, _)| *k == key).map(|(_, f)| f.clone())) {
        return f;
    }
    let f = Arc::new(make());
    if let Ok(mut c) = cache.lock() {
        c.retain(|(k, _)| *k != key);
        c.insert(0, (key, f.clone()));
        c.truncate(16);
    }
    f
}

// ---------------------------------------------------------------------------------------------
// Drawing

/// Where a title stands in a frame of `w` × `h` pixels: its block's center (pixels), half its
/// size (pixels, its background's margin included when it has one) and its angle (radians).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Placement {
    pub center: [f32; 2],
    pub half: [f32; 2],
    pub angle: f32,
}

/// The style of a title's settings at `t` in a frame `h` pixels high.
pub fn style_of(p: &Params, t: rveg_core::Time, h: u32) -> TextStyle {
    TextStyle {
        family: p.text("font").to_owned(),
        weight: (p.choice("weight").min(8) as u16 + 1) * 100,
        italic: p.toggle("italic"),
        size: p.float("size", t).max(0.1) / 100.0 * h as f32,
        tracking: p.float("tracking", t) / 100.0,
        leading: p.float("leading", t).max(1.0) / 100.0,
        align: p.choice("align"),
    }
}

/// A title's settings laid out in a frame of `w` × `h` pixels at `t`: its layout, center, angle
/// and background half size.
fn arrange(p: &Params, t: rveg_core::Time, w: u32, h: u32) -> (TextStyle, Layout, Placement) {
    let style = style_of(p, t, h);
    let l = layout(p.text("text"), &style);
    let center = [(0.5 + p.float("center_x", t) / 100.0) * w as f32, (0.5 + p.float("center_y", t) / 100.0) * h as f32];
    let margin = if l.half[0] > 0.0 && p.color("box")[3] > 0.0 { p.float("box_margin", t).max(0.0) / 100.0 * style.size } else { 0.0 };
    let half = if l.half[0] > 0.0 { [l.half[0] + margin, l.half[1] + margin] } else { [0.0; 2] };
    let angle = p.float("angle", t).to_radians();
    (style, l, Placement { center, half, angle })
}

/// Where a title's block stands (for the handles of the preview).
pub fn placement(p: &Params, t: rveg_core::Time, w: u32, h: u32) -> Placement {
    arrange(p, t, w, h).2
}

/// A title's settings for both engines (`fx_title`), and its field.
pub fn prepare(p: &Params, ctx: &FxContext, w: u32, h: u32) -> (Vec<f32>, Arc<Field>) {
    let t = ctx.time;
    let (style, l, at) = arrange(p, t, w, h);
    let size = style.size;
    let pct = |id: &str| p.float(id, t).max(0.0) / 100.0;
    let outline = pct("outline") * size;
    let (glow, glow_size) = (pct("glow").min(1.0), (pct("glow_size") * size).max(0.5));
    let (shadow, distance, soft) = (pct("shadow").min(1.0), pct("shadow_distance") * size, pct("shadow_softness") * size);
    let (sin, cos) = p.float("shadow_angle", t).to_radians().sin_cos();
    let off = [distance * cos, distance * sin];
    let mut reach = outline + 2.0;
    if glow > 0.0 {
        reach = reach.max(outline + 2.5 * glow_size + 1.0);
    }
    if shadow > 0.0 {
        reach = reach.max(outline + soft + 2.0);
    }
    let reach = reach.min(0.6 * h as f32).max(2.0);
    let m = (off[0].abs().max(off[1].abs()) + reach + 2.0).ceil() as i32;
    let clip = [-m, -m, w as i32 + m, h as i32 + m];
    let text = p.text("text").to_owned();
    let key = FieldKey { text, style, center: at.center, angle: at.angle, reach, clip };
    let f = cached_field(key, || field(&segments(&l, at.center, at.angle), reach, clip));
    let straight = |id: &str| {
        let c = p.color(id);
        [c[0], c[1], c[2], c[3].clamp(0.0, 1.0)]
    };
    let box_color = straight("box");
    let radius = p.float("box_round", t).clamp(0.0, 100.0) / 100.0 * at.half[0].min(at.half[1]);
    let [d, code] = draw_of(p);
    let mut k = vec![d, code, f.x0 as f32, f.y0 as f32, f.w as f32, f.h as f32, f.reach, outline];
    k.extend(straight("color"));
    k.extend(straight("outline_color"));
    k.extend([glow, glow_size]);
    k.extend(straight("glow_color"));
    k.extend([shadow, off[0], off[1], soft]);
    k.extend(straight("shadow_color"));
    k.extend(box_color);
    let (bs, bc) = at.angle.sin_cos();
    k.extend([at.center[0], at.center[1], bc, bs, at.half[0], at.half[1], radius]);
    (k, f)
}

/// Field cell (`i`, `j`): outside, nothing and far (`title_texel`).
fn texel(k: &[f32], f: &[f32], i: i32, j: i32) -> [f32; 2] {
    let (fw, fh) = (k[4] as i32, k[5] as i32);
    if i < 0 || j < 0 || i >= fw || j >= fh {
        return [0.0, k[6]];
    }
    let o = 2 * (j * fw + i) as usize;
    [f[o], f[o + 1]]
}

fn mix2(a: [f32; 2], b: [f32; 2], t: f32) -> [f32; 2] {
    [a[0] * (1.0 - t) + b[0] * t, a[1] * (1.0 - t) + b[1] * t]
}

/// The field between its cells, at (`x`, `y`) of the frame (`title_bilinear`).
fn bilinear(k: &[f32], f: &[f32], x: f32, y: f32) -> [f32; 2] {
    let (gx, gy) = (x - k[2] - 0.5, y - k[3] - 0.5);
    let (fx, fy) = (gx.floor(), gy.floor());
    let (tx, ty) = (gx - fx, gy - fy);
    let (i, j) = (fx as i32, fy as i32);
    let top = mix2(texel(k, f, i, j), texel(k, f, i + 1, j), tx);
    let bottom = mix2(texel(k, f, i, j + 1), texel(k, f, i + 1, j + 1), tx);
    mix2(top, bottom, ty)
}

/// Signed distance from (`x`, `y`) to the background's rounded rectangle (`title_box`).
fn box_sdf(k: &[f32], x: f32, y: f32) -> f32 {
    let (qx, qy) = (x - k[34], y - k[35]);
    let (lx, ly) = (qx * k[36] + qy * k[37], -qx * k[37] + qy * k[36]);
    let r = k[40];
    let (ax, ay) = (lx.abs() - (k[38] - r), ly.abs() - (k[39] - r));
    let (mx, my) = (ax.max(0.0), ay.max(0.0));
    (mx * mx + my * my).sqrt() + ax.max(ay).min(0.0) - r
}

/// Premultiplied color of the straight one at `o`, times `a`.
fn layer(k: &[f32], o: usize, a: f32) -> Rgba {
    let a = k[o + 3] * a;
    Rgba { r: k[o] * a, g: k[o + 1] * a, b: k[o + 2] * a, a }
}

/// The title at pixel (`x`, `y`): its shadow, background, glow, outline and letters, each over
/// the one before (`fx_title`).
pub fn title_pixel(k: &[f32], f: &[f32], x: u32, y: u32) -> Rgba {
    let (px, py) = (x as f32 + 0.5, y as f32 + 0.5);
    let [cov, d] = texel(k, f, x as i32 - k[2] as i32, y as i32 - k[3] as i32);
    let w = k[7];
    let fill = layer(k, 8, cov);
    let ring = if w > 0.0 { (w + 0.5 - d).clamp(0.0, 1.0) * w.min(1.0) } else { 0.0 };
    let outline = layer(k, 12, ring * (1.0 - cov * (1.0 - k[11])));
    let glow = if k[16] > 0.0 {
        let g = (d - w).max(0.0) / k[17];
        layer(k, 18, k[16] * (-g * g).exp())
    } else {
        Rgba::TRANSPARENT
    };
    let boxed = k[38] > 0.0 && k[33] > 0.0;
    let shadow = if k[22] > 0.0 {
        let (sx, sy) = (px - k[23], py - k[24]);
        let soft = k[25].max(0.5);
        let mut a = 1.0 - smoothstep(-soft, soft, bilinear(k, f, sx, sy)[1] - w);
        if boxed {
            a = a.max((1.0 - smoothstep(-soft, soft, box_sdf(k, sx, sy))) * k[33]);
        }
        layer(k, 26, k[22] * a)
    } else {
        Rgba::TRANSPARENT
    };
    let background = if boxed { layer(k, 30, (0.5 - box_sdf(k, px, py)).clamp(0.0, 1.0)) } else { Rgba::TRANSPARENT };
    fill.over(outline.over(glow.over(background.over(shadow))))
}

plugin!(Title, "rveg.title", n_("Title"), TITLES, [
    ParamSpec::text("text", n_("Text"), "Title"),
    ParamSpec::font("font", n_("Font"), "Segoe UI"),
    ParamSpec::choice("weight", n_("Weight"), WEIGHTS, 5),
    ParamSpec::toggle("italic", n_("Italic"), false),
    ParamSpec::float("size", n_("Size"), "%", 1.0, 60.0, 12.0),
    ParamSpec::choice("align", n_("Alignment"), ALIGNS, 1),
    CENTER_X,
    CENTER_Y,
    ParamSpec::float("angle", n_("Rotation"), "°", -180.0, 180.0, 0.0),
    ParamSpec::float("tracking", n_("Letter spacing"), "%", -20.0, 100.0, 0.0),
    ParamSpec::float("leading", n_("Line spacing"), "%", 50.0, 300.0, 100.0),
    ParamSpec::color("color", n_("Color"), [1.0, 1.0, 1.0, 1.0]),
    ParamSpec::float("outline", n_("Outline"), "%", 0.0, 30.0, 0.0),
    ParamSpec::color("outline_color", n_("Outline color"), [0.0, 0.0, 0.0, 1.0]),
    ParamSpec::float("glow", n_("Glow"), "%", 0.0, 100.0, 0.0),
    ParamSpec::float("glow_size", n_("Glow size"), "%", 1.0, 100.0, 20.0),
    ParamSpec::color("glow_color", n_("Glow color"), [1.0, 0.75, 0.35, 1.0]),
    ParamSpec::float("shadow", n_("Shadow"), "%", 0.0, 100.0, 0.0),
    ParamSpec::float("shadow_distance", n_("Shadow distance"), "%", 0.0, 50.0, 6.0),
    ParamSpec::float("shadow_angle", n_("Shadow angle"), "°", -180.0, 180.0, 45.0),
    ParamSpec::float("shadow_softness", n_("Shadow softness"), "%", 0.0, 50.0, 6.0),
    ParamSpec::color("shadow_color", n_("Shadow color"), [0.0, 0.0, 0.0, 1.0]),
    ParamSpec::color("box", n_("Background"), [0.0, 0.0, 0.0, 0.0]),
    ParamSpec::float("box_margin", n_("Background margin"), "%", 0.0, 100.0, 30.0),
    ParamSpec::float("box_round", n_("Background roundness"), "%", 0.0, 100.0, 35.0),
    draw_spec(1),
]);

impl VideoFx for Title {
    fn info(&self) -> &'static PluginInfo {
        &Self::INFO
    }
    fn apply(&self, frame: &mut Frame, p: &Params, ctx: &FxContext) {
        let (w, h) = (frame.width(), frame.height());
        let (k, f) = prepare(p, ctx, w, h);
        let src = &*frame;
        let out = par_frame(w, h, |x, y| drawn([k[0], k[1]], src.get(x, y), title_pixel(&k, &f.data, x, y)));
        *frame = out;
    }
    fn kernel(&self, p: &Params, ctx: &FxContext, w: u32, h: u32) -> Option<FxKernel> {
        let (k, f) = prepare(p, ctx, w, h);
        Some(FxKernel::Map { entry: "fx_title", params: k, table: f.data.clone() })
    }
    fn generates(&self) -> bool {
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rveg_core::{ParamValue, ParamValues, Time};

    fn values(v: impl IntoIterator<Item = (&'static str, ParamValue)>) -> ParamValues {
        v.into_iter().map(|(k, v)| (k.to_owned(), v)).collect()
    }

    fn render(v: &ParamValues, w: u32, h: u32) -> Frame {
        let mut f = Frame::filled(w, h, Rgba::BLACK);
        Title.apply(&mut f, &Params::new(Title::INFO.params, v), &FxContext::at(Time::ZERO));
        f
    }

    fn fonts() -> bool {
        font::family("Arial").is_some()
    }

    fn arial() -> TextStyle {
        TextStyle { family: "Arial".into(), weight: 400, italic: false, size: 100.0, tracking: 0.0, leading: 1.0, align: 1 }
    }

    #[test]
    fn a_square_is_covered_exactly_and_its_distance_is_measured() {
        // A square from (2.5, 2.5) to (7.5, 7.5): half of its edge pixels, all of those inside.
        let sq = [[2.5, 2.5, 7.5, 2.5], [7.5, 2.5, 7.5, 7.5], [7.5, 7.5, 2.5, 7.5], [2.5, 7.5, 2.5, 2.5]];
        let f = field(&sq, 3.0, [-100, -100, 100, 100]);
        let at = |x: i32, y: i32| {
            let o = 2 * ((y - f.y0) * f.w as i32 + x - f.x0) as usize;
            (f.data[o], f.data[o + 1])
        };
        assert!((at(4, 4).0 - 1.0).abs() < 1e-5 && (at(4, 4).1 + 2.0).abs() < 1e-5);
        assert!((at(2, 4).0 - 0.5).abs() < 1e-5, "an edge pixel half covered");
        assert!((at(2, 2).0 - 0.25).abs() < 1e-5, "a corner pixel a quarter covered");
        assert_eq!(at(0, 4), (0.0, 2.0));
        assert_eq!(at(-2, 4).1, 3.0, "beyond the reach");
        // Turned the other way round, the same coverage.
        let back: Vec<[f32; 4]> = sq.iter().rev().map(|s| [s[2], s[3], s[0], s[1]]).collect();
        assert_eq!(field(&back, 3.0, [-100, -100, 100, 100]), f);
        // Cut by its clip, the inside stays covered.
        let cut = field(&sq, 3.0, [4, -100, 100, 100]);
        assert_eq!(cut.x0, 4);
        assert!((cut.data[2 * ((4 - cut.y0) as usize * cut.w as usize)] - 1.0).abs() < 1e-5);
    }

    #[test]
    fn a_text_is_laid_out_with_kerning_on_lines_aligned_as_asked() {
        if !fonts() {
            return;
        }
        let one = layout("AV", &arial());
        let face = &one.glyphs[0].face;
        let apart = face.advance(one.glyphs[0].glyph) * one.glyphs[0].scale;
        assert!(one.glyphs[1].x - one.glyphs[0].x < apart - 1.0, "A and V kerned");
        assert!((one.glyphs[0].x + one.half[0]).abs() < 1e-3, "centered");
        // Two lines, left: both start at the block's left; right: both end at its right.
        let two = layout("Long line\nab", &TextStyle { align: 0, ..arial() });
        let starts: Vec<f32> = two.glyphs.iter().filter(|g| g.x <= -two.half[0] + 1e-3).map(|g| g.y).collect();
        assert_eq!(starts.len(), 2);
        assert!(starts[1] > starts[0] + 80.0, "the second line below");
        // Letter spacing widens the block; line spacing heightens it.
        let wide = layout("Long line\nab", &TextStyle { tracking: 0.2, leading: 2.0, ..arial() });
        assert!(wide.half[0] > two.half[0] && wide.half[1] > two.half[1] + 40.0);
        // A character Arial lacks comes from another font.
        let mixed = layout("A漢", &arial());
        if font::fallbacks().iter().any(|f| f.glyph('漢').is_some()) {
            assert!(!Arc::ptr_eq(&mixed.glyphs[0].face, &mixed.glyphs[1].face) && mixed.glyphs[1].glyph != 0);
        }
    }

    #[test]
    fn a_title_is_written_with_its_outline_shadow_and_background() {
        if !fonts() {
            return;
        }
        let base = || {
            values([
                ("text", ParamValue::Text("I".into())),
                ("font", ParamValue::Text("Arial".into())),
                ("weight", ParamValue::Choice(6)),
                ("size", 60.0.into()),
            ])
        };
        let plain = render(&base(), 160, 90);
        // The bar of the "I", white and sharp; the black around it.
        assert!(plain.get(80, 45).r > 0.99 && plain.get(20, 45).r < 1e-6);
        let edge = (60..100).map(|x| plain.get(x, 45).r).filter(|v| *v > 0.02 && *v < 0.98).count();
        assert!(edge <= 2, "{edge} soft pixels across the bar");
        let (left, right) = ((0..80).rev().find(|&x| plain.get(x, 45).r < 0.5).unwrap(), (80..160).find(|&x| plain.get(x, 45).r < 0.5).unwrap());
        // A red outline outside the letter; a blue shadow down and right; a green box.
        let mut v = base();
        v.insert("outline".into(), 10.0.into());
        v.insert("outline_color".into(), ParamValue::Color([1.0, 0.0, 0.0, 1.0]));
        let o = render(&v, 160, 90);
        assert!(o.get(left - 1, 45).r > 0.9 && o.get(left - 1, 45).g < 0.1 && o.get(80, 45).g > 0.99);
        let mut v = base();
        v.insert("shadow".into(), 100.0.into());
        v.insert("shadow_softness".into(), 0.0.into());
        v.insert("shadow_distance".into(), 12.0.into());
        v.insert("shadow_angle".into(), 0.0.into());
        v.insert("shadow_color".into(), ParamValue::Color([0.0, 0.0, 1.0, 1.0]));
        let s = render(&v, 160, 90);
        assert!(s.get(right + 3, 45).b > 0.9 && s.get(right + 3, 45).r < 0.1, "the shadow to the right");
        assert!(s.get(left - 3, 45).b < 0.01);
        let mut v = base();
        v.insert("box".into(), ParamValue::Color([0.0, 1.0, 0.0, 1.0]));
        let b = render(&v, 160, 90);
        assert!(b.get(right + 3, 45).g > 0.99 && b.get(80, 45).r > 0.99 && b.get(2, 2).g < 1e-6);
        // Hollow: the letter's inside shows the picture, its outline stays.
        let mut v = base();
        v.insert("color".into(), ParamValue::Color([1.0, 1.0, 1.0, 0.0]));
        v.insert("outline".into(), 5.0.into());
        v.insert("outline_color".into(), ParamValue::Color([1.0, 1.0, 1.0, 1.0]));
        let hollow = render(&v, 160, 90);
        assert!(hollow.get(80, 45).r < 1e-6 && hollow.get(left, 45).r > 0.5);
    }

    #[test]
    fn a_title_that_does_not_change_is_set_once() {
        if !fonts() {
            return;
        }
        let v = values([("text", ParamValue::Text("Once".into())), ("font", ParamValue::Text("Arial".into()))]);
        let p = Params::new(Title::INFO.params, &v);
        let (a, fa) = prepare(&p, &FxContext::at(Time::ZERO), 320, 180);
        let (b, fb) = prepare(&p, &FxContext::at(Time::from_seconds(2.0)), 320, 180);
        assert!(Arc::ptr_eq(&fa, &fb) && a == b);
        let moved = values([("text", ParamValue::Text("Once".into())), ("font", ParamValue::Text("Arial".into())), ("center_x", 10.0.into())]);
        let (_, fc) = prepare(&Params::new(Title::INFO.params, &moved), &FxContext::at(Time::ZERO), 320, 180);
        assert!(!Arc::ptr_eq(&fa, &fc) && fc.x0 > fa.x0 + 25);
    }
}
