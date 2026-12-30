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

use std::f32::consts::{PI, TAU};

use rveg_core::i18n::n_;
use rveg_core::{ParamSpec, Params, PluginInfo, Time};

use crate::distort::{CENTER_X, CENTER_Y};
use crate::font::{self, Face, Seg};
use crate::fx::{FxContext, VideoFx, plugin};
use crate::generate::{draw_of, draw_spec, drawn};
use crate::gpu::FxKernel;
use crate::animate::ease;
use crate::secondary::{par_chunks, smoothstep};
use crate::stylize::{hash3, unit};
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
    /// Its character, its line and its word, counted through the text (a space belongs to the
    /// word before it).
    pub ch: char,
    pub line: u32,
    pub word: u32,
}

impl Placed {
    /// How far its pen moves (pixels).
    pub fn advance(&self) -> f32 {
        self.face.advance(self.glyph) * self.scale
    }
    /// Its size: the pixels of an em.
    pub fn em(&self) -> f32 {
        self.face.units_per_em * self.scale
    }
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
    let (mut word, mut words) = (0, 0);
    for (line, text) in text.split('\n').map(|l| l.trim_end_matches('\r')).enumerate() {
        let mut row: Vec<Placed> = Vec::new();
        let mut x = 0.0;
        let mut gap = true;
        for c in text.chars().filter(|c| !c.is_control()) {
            if c.is_whitespace() {
                gap = true;
            } else if gap {
                (word, words, gap) = (words, words + 1, false);
            }
            let (face, glyph) = face_for(&primary, c);
            let scale = style.size / face.units_per_em;
            if let Some(prev) = row.last().filter(|p| Arc::ptr_eq(&p.face, &face)) {
                x += face.kerning(prev.glyph, glyph) * scale;
            }
            let advance = face.advance(glyph) * scale;
            row.push(Placed { face, glyph, x, y: 0.0, scale, ch: c, line: line as u32, word });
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

/// Values a field keeps for each pixel.
pub const CHANNELS: usize = 4;

/// The outlines of a title around a part of the frame: for each pixel of the rectangle at
/// (`x0`, `y0`) of `w` × `h` pixels, the share of it inside the letters, its distance to their
/// edge (pixels; negative inside, at most `reach`), and the opacity and highlight of the letter
/// it belongs to, or of the nearest one (an animated title fades and lights its letters one by
/// one; none near: 0).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Field {
    pub x0: i32,
    pub y0: i32,
    pub w: u32,
    pub h: u32,
    pub reach: f32,
    /// Coverage, distance, opacity and highlight, pixel by pixel, row by row.
    pub data: Vec<f32>,
}

/// How a glyph stands apart from its place in the layout (an animated title): moved by `offset`,
/// turned by `angle` (radians, clockwise on screen) and scaled by `scale` around `pivot` (pixels,
/// from the block's center), with its `alpha` and its `highlight` (0 to 1).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Pose {
    pub pivot: [f32; 2],
    pub offset: [f32; 2],
    pub angle: f32,
    pub scale: f32,
    pub alpha: f32,
    pub highlight: f32,
}

/// A glyph in its place.
pub const REST: Pose = Pose { pivot: [0.0; 2], offset: [0.0; 2], angle: 0.0, scale: 1.0, alpha: 1.0, highlight: 0.0 };

/// The outlines of a layout as line segments (x0, y0, x1, y1) in frame pixels: its center at
/// `center`, turned by `angle` (radians, clockwise on screen), curves flattened to within a
/// twentieth of a pixel.
pub fn segments(l: &Layout, center: [f32; 2], angle: f32) -> Vec<[f32; 4]> {
    posed_segments(l, &[], center, angle, None).0
}

/// [`segments`] with each glyph in its pose (`poses`, one per glyph; none: all at rest), and the
/// opacity and highlight of the glyph each segment belongs to. A glyph that does not show, or
/// lies far outside `cull` (x0, y0, x1, y1), is left out.
pub fn posed_segments(l: &Layout, poses: &[Pose], center: [f32; 2], angle: f32, cull: Option<[i32; 4]>) -> (Vec<[f32; 4]>, Vec<[f32; 2]>) {
    let (sin, cos) = angle.sin_cos();
    let block = |lx: f32, ly: f32| [center[0] + lx * cos - ly * sin, center[1] + lx * sin + ly * cos];
    let (mut out, mut attrs) = (Vec::new(), Vec::new());
    for (i, g) in l.glyphs.iter().enumerate() {
        let pose = poses.get(i).copied().unwrap_or(REST);
        if pose.alpha < 1e-3 || pose.scale.abs() < 1e-4 {
            continue;
        }
        let (ps, pc) = pose.angle.sin_cos();
        let posed = |lx: f32, ly: f32| {
            let (qx, qy) = (lx - pose.pivot[0], ly - pose.pivot[1]);
            [pose.pivot[0] + pose.offset[0] + pose.scale * (qx * pc - qy * ps), pose.pivot[1] + pose.offset[1] + pose.scale * (qx * ps + qy * pc)]
        };
        if let Some(c) = cull {
            let em = g.em();
            let m = posed(g.x + 0.5 * g.advance(), g.y - 0.35 * em);
            let [x, y] = block(m[0], m[1]);
            let r = 1.5 * em * pose.scale.abs().max(1.0) + g.advance();
            if x + r < c[0] as f32 || y + r < c[1] as f32 || x - r > c[2] as f32 || y - r > c[3] as f32 {
                continue;
            }
        }
        let place = |p: [f32; 2]| {
            let q = posed(g.x + p[0] * g.scale, g.y - p[1] * g.scale);
            block(q[0], q[1])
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
        attrs.resize(out.len(), [pose.alpha.min(1.0), pose.highlight.clamp(0.0, 1.0)]);
    }
    (out, attrs)
}

/// Adds the signed area of segment `a` → `b`, times `k`, to the accumulation rows of a raster
/// `h` rows high, `stride` cells wide (two more than its width; x within [0, width]).
fn raster_line(acc: &mut [f32], stride: usize, h: usize, a: [f32; 2], b: [f32; 2], k: f32) {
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
        let d = dy * dir * k;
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

/// The field of `segs` within `reach` of them and inside `clip` (x0, y0, x1, y1); `attrs`, the
/// opacity and highlight of each segment's glyph (none: all shown, none lit).
pub fn field(segs: &[[f32; 4]], attrs: Option<&[[f32; 2]]>, reach: f32, clip: [i32; 4]) -> Field {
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
    // Coverage: the signed areas, summed along each row; and, for an animated title, the same
    // weighted by each glyph's opacity and highlight (their share inside a letter is its own).
    let stride = w + 2;
    let layers = if attrs.is_some() { 3 } else { 1 };
    let mut acc = vec![0.0f32; layers * stride * h];
    let mut parts = Vec::new();
    for (i, s) in local.iter().enumerate() {
        parts.clear();
        clip_x([s[0], s[1]], [s[2], s[3]], 0.0, w as f32, &mut parts);
        let (main, rest) = acc.split_at_mut(stride * h);
        for &(a, b) in &parts {
            raster_line(main, stride, h, a, b, 1.0);
            if let Some(at) = attrs {
                let (alpha, lit) = rest.split_at_mut(stride * h);
                raster_line(alpha, stride, h, a, b, at[i][0]);
                if at[i][1] > 0.0 {
                    raster_line(lit, stride, h, a, b, at[i][1]);
                }
            }
        }
    }
    const C: usize = CHANNELS;
    let mut data = vec![0.0f32; C * w * h];
    let plane = stride * h;
    for row in 0..h {
        let (mut sum, mut sa, mut sh) = (0.0, 0.0, 0.0);
        for col in 0..w {
            let o = row * stride + col;
            sum += acc[o];
            let px = &mut data[C * (row * w + col)..C * (row * w + col + 1)];
            px[0] = sum.abs().min(1.0);
            px[1] = reach;
            if attrs.is_none() {
                px[2] = 1.0;
            } else {
                sa += acc[plane + o];
                sh += acc[2 * plane + o];
                if px[0] > 1e-3 {
                    px[2] = (sa / sum).clamp(0.0, 1.0);
                    px[3] = (sh / sum).clamp(0.0, 1.0);
                }
            }
        }
    }
    // Distance: from each pixel's center to the nearest segment, rows spread over the cores (and
    // outside the letters, the opacity and highlight of that segment's glyph).
    par_chunks(&mut data, C * w, |start, chunk| {
        let (row0, rows) = (start / (C * w), chunk.len() / (C * w));
        for (i, s) in local.iter().enumerate() {
            let (sy0, sy1) = (s[1].min(s[3]) - reach, s[1].max(s[3]) + reach);
            let r0 = ((sy0 - 0.5).floor().max(row0 as f32) as usize).min(row0 + rows);
            let r1 = ((sy1 + 0.5).ceil().max(0.0) as usize).min(row0 + rows);
            if r0 >= r1 {
                continue;
            }
            let (sx0, sx1) = (s[0].min(s[2]) - reach, s[0].max(s[2]) + reach);
            let c0 = (sx0 - 0.5).floor().max(0.0) as usize;
            let c1 = ((sx1 + 0.5).ceil().max(0.0) as usize).min(w);
            let attr = attrs.map(|a| a[i]);
            for row in r0..r1 {
                let py = row as f32 + 0.5;
                let line = &mut chunk[C * (row - row0) * w..C * (row - row0 + 1) * w];
                for col in c0..c1 {
                    let d = seg_distance(s, col as f32 + 0.5, py);
                    let px = &mut line[C * col..C * col + C];
                    if d < px[1] {
                        px[1] = d;
                        if let Some([alpha, lit]) = attr
                            && px[0] <= 1e-3
                        {
                            px[2] = alpha;
                            px[3] = lit;
                        }
                    }
                }
            }
        }
        for px in chunk.chunks_exact_mut(C) {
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
    let f = field(&segments(&l, [w as f32 / 2.0, h as f32 / 2.0], 0.0), None, 0.0, [0, 0, w as i32, h as i32]);
    let mut out = vec![0.0; (w * h) as usize];
    for j in 0..f.h {
        for i in 0..f.w {
            let (x, y) = (f.x0 + i as i32, f.y0 + j as i32);
            out[(y as u32 * w + x as u32) as usize] = f.data[CHANNELS * (j * f.w + i) as usize];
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
    /// An animated title's glyphs and poses ([`key_of`]); empty at rest.
    anim: Vec<f32>,
    /// [`font::edition`].
    fonts: u64,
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
        // At most 16, and 256 MB (a 4K title with a wide glow is 130 MB), the last one kept.
        let mut bytes = 0;
        let keep = c.iter().take(16).take_while(|(_, f)| {
            bytes += f.data.len() * 4;
            bytes <= 256 << 20
        });
        let keep = keep.count().max(1);
        c.truncate(keep);
    }
    f
}

// ---------------------------------------------------------------------------------------------
// Animation: letters, words or lines that come in, go out, keep moving or light up

/// How the letters, words or lines of a title come in and go out.
pub const TEXT_MOTIONS: &[&str] = &[
    n_("None"),
    n_("Typewriter"),
    n_("Fade"),
    n_("Rise"),
    n_("Drop"),
    n_("Pop"),
    n_("Slam"),
    n_("Spin"),
    n_("Spread"),
    n_("Scramble"),
];
/// What moves on its own.
const UNITS: &[&str] = &[n_("Letter by letter"), n_("Word by word"), n_("Line by line")];
/// In what order.
const ORDERS: &[&str] = &[n_("Forward"), n_("Backward"), n_("From the center"), n_("From the edges"), n_("Random")];
/// How the letters keep moving.
const LOOPS: &[&str] = &[n_("None"), n_("Wave"), n_("Bounce"), n_("Jitter"), n_("Flicker")];
/// What lights up as the clip plays (karaoke).
const HIGHLIGHTS: &[&str] = &[n_("None"), n_("Current word"), n_("Words so far"), n_("Letters so far")];
/// The whole title crossing the frame over its clip.
const ROLLS: &[&str] = &[n_("None"), n_("Credits (upward)"), n_("Crawl (to the left)")];

/// What a scrambled letter shows before it settles.
const SCRAMBLE: &[char] = &[
    'A', 'B', 'C', 'D', 'E', 'F', 'G', 'H', 'J', 'K', 'L', 'M', 'N', 'P', 'Q', 'R', 'S', 'T', 'U', 'V', 'W', 'X', 'Y', 'Z', '0', '1', '2', '3', '4', '5', '6', '7', '8', '9', '#',
    '$', '%', '&', '@', '*', '+', '=', '?',
];

/// The seconds over which highlights play and titles roll on a chain with no length (a track's).
const SPAN: f64 = 10.0;

/// A clip's length in seconds, when it has one.
fn seconds(length: Option<Time>) -> Option<f64> {
    length.map(Time::seconds).filter(|s| *s > 0.0)
}

/// When a title comes in and goes out on a clip `length` long: how long it comes in, when it
/// starts going out and how long that lasts (both shortened together on a clip shorter than
/// their sum; never out without a length).
fn phases(p: &Params, length: Option<f64>) -> (f64, f64, f64) {
    let duration = |kind: &str, id: &str| if p.choice(kind) != 0 { p.float(id, Time::ZERO).max(0.01) as f64 } else { 0.0 };
    let (mut din, mut dout) = (duration("anim_in", "in_duration"), duration("anim_out", "out_duration"));
    let Some(len) = length else { return (din, f64::INFINITY, 0.0) };
    if din + dout > len {
        let k = len / (din + dout);
        (din, dout) = (din * k, dout * k);
    }
    (din, if dout > 0.0 { len - dout } else { f64::INFINITY }, dout)
}

/// How a unit comes in with motion `kind`, `p` of the way (1: in place), for glyphs an `em`
/// high; `vertical`: spread along the lines, not the letters.
fn come_in(kind: u32, p: f64, em: f32, vertical: bool, pose: &mut Pose) {
    let (q, e) = (p as f32, ease(0, p) as f32);
    match kind {
        1 => pose.alpha *= q,
        2 => pose.alpha *= smoothstep(0.0, 1.0, q),
        3 => {
            pose.offset[1] += (1.0 - e) * 0.6 * em;
            pose.alpha *= (2.0 * q).min(1.0);
        }
        4 => {
            pose.offset[1] -= (1.0 - ease(4, p) as f32) * em;
            pose.alpha *= (4.0 * q).min(1.0);
        }
        5 => {
            pose.scale *= ease(3, p) as f32;
            pose.alpha *= (4.0 * q).min(1.0);
        }
        6 => {
            pose.scale *= 1.0 + 2.0 * (1.0 - e);
            pose.alpha *= (2.5 * q).min(1.0);
        }
        7 => {
            pose.angle -= (1.0 - e) * 2.4;
            pose.scale *= 0.4 + 0.6 * e;
            pose.alpha *= (2.0 * q).min(1.0);
        }
        8 => {
            let axis = usize::from(vertical);
            pose.offset[axis] += (1.0 - e) * 1.2 * pose.pivot[axis];
            pose.alpha *= e;
        }
        _ => {}
    }
}

/// How a unit goes out with motion `kind`, `q` of the way (0: still in place).
fn go_out(kind: u32, q: f64, em: f32, vertical: bool, seed: u32, pose: &mut Pose) {
    let q = q as f32;
    let e = q * q * q;
    match kind {
        1 => pose.alpha *= 1.0 - q,
        2 => pose.alpha *= 1.0 - smoothstep(0.0, 1.0, q),
        3 => {
            pose.offset[1] -= e * 0.6 * em;
            pose.alpha *= 1.0 - q;
        }
        4 => {
            pose.offset[1] += q * q * 1.4 * em;
            pose.angle += (unit(hash3(seed, 3, 0x7a11)) - 0.5) * 0.8 * q;
            pose.alpha *= (2.0 * (1.0 - q)).min(1.0);
        }
        5 => {
            let (c1, c3) = (1.70158, 2.70158);
            pose.scale *= 1.0 - (c3 * q * q * q - c1 * q * q);
            pose.alpha *= (3.0 * (1.0 - q)).min(1.0);
        }
        6 => {
            pose.scale *= 1.0 + 2.0 * e;
            pose.alpha *= 1.0 - q;
        }
        7 => {
            pose.angle += e * 2.4;
            pose.scale *= 1.0 - 0.6 * e;
            pose.alpha *= 1.0 - q;
        }
        8 => {
            let axis = usize::from(vertical);
            pose.offset[axis] += e * 1.2 * pose.pivot[axis];
            pose.alpha *= 1.0 - e;
        }
        9 => pose.alpha *= 1.0 - smoothstep(0.6, 1.0, q),
        _ => {}
    }
}

/// What an animated title shows at `t` (seconds) on a clip `length` seconds long: its layout,
/// with what a scramble or a typing cursor change, and each glyph's pose. `None` when nothing
/// moves: the title is drawn at rest.
pub fn animate(p: &Params, t: f64, length: Option<f64>, l: &Layout) -> Option<(Layout, Vec<Pose>)> {
    let (kin, kout, moving, lit, cursor) = (p.choice("anim_in"), p.choice("anim_out"), p.choice("letters_loop"), p.choice("highlight"), p.toggle("cursor"));
    if (kin == 0 && kout == 0 && moving == 0 && lit == 0 && !cursor) || l.glyphs.is_empty() {
        return None;
    }
    let shown = |g: &Placed| !g.ch.is_whitespace();
    // The units: letters (a space goes with the letter before), words or lines.
    let by = p.choice("anim_by");
    let mut letter = Vec::with_capacity(l.glyphs.len());
    let mut letters = 0u32;
    for g in &l.glyphs {
        letter.push(if shown(g) { letters } else { letters.saturating_sub(1) });
        letters += u32::from(shown(g));
    }
    let units: Vec<usize> = l.glyphs.iter().zip(&letter).map(|(g, &i)| (match by { 1 => g.word, 2 => g.line, _ => i }) as usize).collect();
    let n = units.iter().copied().max().unwrap_or(0) + 1;
    // Each unit's rank in the order asked.
    let last = (n - 1) as f64;
    let order = p.choice("anim_order");
    let rank: Vec<f64> = match order {
        1 => (0..n).map(|u| last - u as f64).collect(),
        2 | 3 if n > 1 => (0..n)
            .map(|u| {
                let r = (u as f64 - last / 2.0).abs() * 2.0;
                if order == 2 { r } else { last - r }
            })
            .collect(),
        4 => {
            let mut ids: Vec<usize> = (0..n).collect();
            ids.sort_by_key(|&u| hash3(u as u32, 7, 0x5eed));
            let mut r = vec![0.0; n];
            for (k, u) in ids.into_iter().enumerate() {
                r[u] = k as f64;
            }
            r
        }
        _ => (0..n).map(|u| u as f64).collect(),
    };
    // Each unit's pivot: the middle of its letters, halfway up their lowercase.
    let mut bounds = vec![[f32::MAX, f32::MIN, 0.0, 0.0]; n];
    for (g, &u) in l.glyphs.iter().zip(&units) {
        if shown(g) {
            let b = &mut bounds[u];
            *b = [b[0].min(g.x), b[1].max(g.x + g.advance()), b[2] + g.y - 0.35 * g.em(), b[3] + 1.0];
        }
    }
    let pivots: Vec<[f32; 2]> = bounds.iter().map(|b| if b[3] > 0.0 { [(b[0] + b[1]) / 2.0, b[2] / b[3]] } else { [0.0; 2] }).collect();
    // When each unit moves: one after the other, overlapping as asked (all together at 100 %);
    // typed, each appears at once.
    let (din, out_at, dout) = phases(p, length);
    let overlap = (p.float("anim_overlap", Time::ZERO) / 100.0).clamp(0.0, 1.0) as f64;
    let progress = |d: f64, since: f64, r: f64, typed: bool| {
        if typed {
            return if since >= d * r / n as f64 { 1.0 } else { 0.0 };
        }
        let u = d / (1.0 + last * (1.0 - overlap));
        ((since - r * u * (1.0 - overlap)) / u).clamp(0.0, 1.0)
    };
    // What lights up: the words in turn (as long as their letters) or the letters, between the
    // end of the coming in and the start of the going out; or where its keyframes say.
    let from = din;
    let to = if out_at.is_finite() { out_at } else { length.unwrap_or(from + SPAN) };
    let along = match p.float("highlight_at", Time::from_seconds(t)) / 100.0 {
        at if at > 0.0 || p.is_animated("highlight_at") => at,
        _ => ((t - from) / (to - from).max(1e-3)).clamp(0.0, 1.0) as f32,
    };
    let words = l.glyphs.iter().filter(|g| shown(g)).map(|g| g.word as usize + 1).max().unwrap_or(1);
    let mut starts = vec![0.0f32; words + 1];
    for g in l.glyphs.iter().filter(|g| shown(g)) {
        starts[g.word as usize + 1] += 1.0;
    }
    for w in 1..=words {
        starts[w] += starts[w - 1];
    }
    let reached = along * letters as f32;
    let (amount, speed) = ((p.float("loop_amount", Time::from_seconds(t)) / 100.0).max(0.0), (p.float("loop_speed", Time::ZERO) / 100.0).max(0.01) as f64);
    let vertical = by == 2;
    let tick = (t * 18.0).floor().max(0.0) as u32;
    let mut glyphs = l.glyphs.clone();
    let mut poses = Vec::with_capacity(glyphs.len() + 1);
    for (i, g) in l.glyphs.iter().enumerate() {
        let (u, em, seed) = (units[i], g.em(), i as u32);
        let mut pose = Pose { pivot: pivots[u], ..REST };
        let mut scrambled = false;
        if kin != 0 {
            let p = progress(din, t, rank[u], kin == 1);
            come_in(kin, p, em, vertical, &mut pose);
            scrambled |= kin == 9 && p < 1.0;
        }
        if kout != 0 && t >= out_at {
            let r = if kout == 1 { last - rank[u] } else { rank[u] };
            let q = progress(dout, t - out_at, r, kout == 1);
            go_out(kout, q, em, vertical, seed, &mut pose);
            scrambled |= kout == 9 && q > 0.0;
        }
        let li = letter[i] as f32;
        let phase = t * speed;
        match moving {
            1 => pose.offset[1] += (TAU * (phase as f32 / 1.2 - li * 0.09)).sin() * 0.12 * em * amount,
            2 => pose.offset[1] -= (PI * (phase as f32 / 0.7 - li * 0.12)).sin().abs() * 0.2 * em * amount,
            3 => {
                let f = (phase * 12.0).floor().max(0.0) as u32;
                let h = |k: u32| unit(hash3(seed, f, k)) - 0.5;
                pose.offset[0] += h(1) * 0.08 * em * amount;
                pose.offset[1] += h(2) * 0.08 * em * amount;
                pose.angle += h(3) * 0.15 * amount;
            }
            4 => {
                let f = (phase * 14.0).floor().max(0.0) as u32;
                if unit(hash3(seed, f, 9)) < 0.1 * amount.min(3.0) {
                    pose.alpha *= 0.2;
                }
                if unit(hash3(0xfff, f, 4)) < 0.03 * amount {
                    pose.alpha *= 0.45;
                }
            }
            _ => {}
        }
        if shown(g) {
            pose.highlight = match lit {
                1 | 2 => {
                    let (a, b) = (starts[g.word as usize], starts[g.word as usize + 1]);
                    let on = ((reached - a) / 0.5).clamp(0.0, 1.0);
                    if lit == 1 { on * ((b - reached) / 0.5).clamp(0.0, 1.0) } else { on }
                }
                3 => (reached - li).clamp(0.0, 1.0),
                _ => 0.0,
            };
        }
        if scrambled && shown(g) {
            let mut c = SCRAMBLE[hash3(seed, tick, 0x5c) as usize % SCRAMBLE.len()];
            if g.ch.is_lowercase() {
                c = c.to_ascii_lowercase();
            }
            let (face, glyph) = face_for(&g.face, c);
            let scale = em / face.units_per_em;
            let advance = face.advance(glyph) * scale;
            glyphs[i] = Placed { face, glyph, x: g.x + (g.advance() - advance) / 2.0, scale, ..g.clone() };
        }
        poses.push(pose);
    }
    // The typing cursor: after the last letter showing, steady while typing, blinking otherwise.
    if cursor {
        let last = (0..l.glyphs.len()).rev().find(|&i| shown(&l.glyphs[i]) && poses[i].alpha > 0.5);
        let g = &l.glyphs[last.unwrap_or(0)];
        let x = if last.is_some() { g.x + g.advance() + 0.04 * g.em() } else { g.x };
        let typing = (kin == 1 && t < din) || (kout == 1 && t >= out_at && t < out_at + dout);
        let on = typing || (t * 1.6).fract() < 0.55;
        let (face, glyph) = face_for(&g.face, '|');
        let scale = g.em() / face.units_per_em;
        glyphs.push(Placed { face, glyph, x, scale, ch: '|', ..g.clone() });
        poses.push(Pose { alpha: if on { 1.0 } else { 0.0 }, ..REST });
    }
    Some((Layout { glyphs, half: l.half }, poses))
}

/// What a field of an animated title depends on beyond its text and style.
fn key_of(l: &Layout, poses: &[Pose]) -> Vec<f32> {
    l.glyphs
        .iter()
        .zip(poses)
        .flat_map(|(g, p)| [g.glyph as f32, g.x, p.offset[0], p.offset[1], p.angle, p.scale, p.alpha, p.highlight])
        .collect()
}

/// A moment of a 4-second clip at which an animated title shows how it moves (the library's
/// thumbnails); `None` for a title at rest.
pub fn showcase(p: &Params) -> Option<f64> {
    const LENGTH: f64 = 4.0;
    let (din, out_at, dout) = phases(p, Some(LENGTH));
    if p.choice("anim_in") != 0 {
        Some(din * if p.choice("anim_in") == 1 { 0.6 } else { 0.5 })
    } else if p.choice("anim_out") != 0 {
        Some(out_at + 0.5 * dout)
    } else if p.choice("roll") != 0 {
        Some(0.42 * LENGTH)
    } else if p.choice("letters_loop") != 0 || p.choice("highlight") != 0 || p.toggle("cursor") {
        Some(0.45 * LENGTH)
    } else {
        None
    }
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

/// A title's settings laid out in a frame of `w` × `h` pixels at `t` of a clip `length` long:
/// its layout, center, angle and background half size. A rolling title crosses the frame over
/// the clip: credits from below it to above it, a crawl from its right to its left.
fn arrange(p: &Params, t: Time, length: Option<Time>, w: u32, h: u32) -> (TextStyle, Layout, Placement) {
    let style = style_of(p, t, h);
    let l = layout(p.text("text"), &style);
    let mut center = [(0.5 + p.float("center_x", t) / 100.0) * w as f32, (0.5 + p.float("center_y", t) / 100.0) * h as f32];
    let margin = if l.half[0] > 0.0 && p.color("box")[3] > 0.0 { p.float("box_margin", t).max(0.0) / 100.0 * style.size } else { 0.0 };
    let half = if l.half[0] > 0.0 { [l.half[0] + margin, l.half[1] + margin] } else { [0.0; 2] };
    let roll = p.choice("roll");
    if roll != 0 {
        let u = (t.seconds() / seconds(length).unwrap_or(SPAN)).clamp(0.0, 1.0) as f32;
        let (axis, size) = if roll == 1 { (1, h) } else { (0, w) };
        let far = half[axis] + 0.3 * style.size;
        center[axis] = (size as f32 + far) * (1.0 - u) - far * u;
    }
    let angle = p.float("angle", t).to_radians();
    (style, l, Placement { center, half, angle })
}

/// Where a title's block stands at rest, with another text than its own.
pub fn placement_of(p: &Params, text: &str, w: u32, h: u32) -> Placement {
    let mut values = p.values().clone();
    values.insert("text".to_owned(), rveg_core::ParamValue::Text(text.to_owned()));
    placement(&Params::new(Title::INFO.params, &values), Time::ZERO, None, w, h)
}

/// Where a title's block stands at `t` of a clip `length` long (for the handles of the preview).
pub fn placement(p: &Params, t: Time, length: Option<Time>, w: u32, h: u32) -> Placement {
    arrange(p, t, length, w, h).2
}

/// A title's settings for both engines (`fx_title`), and its field.
pub fn prepare(p: &Params, ctx: &FxContext, w: u32, h: u32) -> (Vec<f32>, Arc<Field>) {
    let t = ctx.time;
    let (style, l, at) = arrange(p, t, ctx.length, w, h);
    let moving = animate(p, t.seconds(), seconds(ctx.length), &l);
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
    let anim = moving.as_ref().map_or_else(Vec::new, |(l, poses)| key_of(l, poses));
    let key = FieldKey { text, style, center: at.center, angle: at.angle, reach, clip, anim, fonts: font::edition() };
    let f = cached_field(key, || match &moving {
        Some((l, poses)) => {
            let (segs, attrs) = posed_segments(l, poses, at.center, at.angle, Some(clip));
            field(&segs, Some(&attrs), reach, clip)
        }
        None => field(&posed_segments(&l, &[], at.center, at.angle, Some(clip)).0, None, reach, clip),
    });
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
    k.extend(straight("highlight_color"));
    (k, f)
}

/// Field cell (`i`, `j`): outside, nothing, far and no letter (`title_texel`).
fn texel(k: &[f32], f: &[f32], i: i32, j: i32) -> [f32; 4] {
    let (fw, fh) = (k[4] as i32, k[5] as i32);
    if i < 0 || j < 0 || i >= fw || j >= fh {
        return [0.0, k[6], 0.0, 0.0];
    }
    let o = CHANNELS * (j * fw + i) as usize;
    [f[o], f[o + 1], f[o + 2], f[o + 3]]
}

fn mix4(a: [f32; 4], b: [f32; 4], t: f32) -> [f32; 4] {
    std::array::from_fn(|c| a[c] * (1.0 - t) + b[c] * t)
}

/// The field between its cells, at (`x`, `y`) of the frame (`title_bilinear`).
fn bilinear(k: &[f32], f: &[f32], x: f32, y: f32) -> [f32; 4] {
    let (gx, gy) = (x - k[2] - 0.5, y - k[3] - 0.5);
    let (fx, fy) = (gx.floor(), gy.floor());
    let (tx, ty) = (gx - fx, gy - fy);
    let (i, j) = (fx as i32, fy as i32);
    let top = mix4(texel(k, f, i, j), texel(k, f, i + 1, j), tx);
    let bottom = mix4(texel(k, f, i, j + 1), texel(k, f, i + 1, j + 1), tx);
    mix4(top, bottom, ty)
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

/// The letters' color: theirs, toward the highlight's as much as they are lit (`title_fill`).
fn fill_layer(k: &[f32], lit: f32, a: f32) -> Rgba {
    let c = |i: usize| k[8 + i] * (1.0 - lit) + k[41 + i] * lit;
    let a = c(3) * a;
    Rgba { r: c(0) * a, g: c(1) * a, b: c(2) * a, a }
}

/// The title at pixel (`x`, `y`): its shadow, background, glow, outline and letters, each over
/// the one before, each letter as opaque and as lit as its pose says (`fx_title`).
pub fn title_pixel(k: &[f32], f: &[f32], x: u32, y: u32) -> Rgba {
    let (px, py) = (x as f32 + 0.5, y as f32 + 0.5);
    let [cov, d, shown, lit] = texel(k, f, x as i32 - k[2] as i32, y as i32 - k[3] as i32);
    let w = k[7];
    let fill = fill_layer(k, lit, cov * shown);
    let ring = if w > 0.0 { (w + 0.5 - d).clamp(0.0, 1.0) * w.min(1.0) } else { 0.0 };
    let fill_alpha = k[11] * (1.0 - lit) + k[44] * lit;
    let outline = layer(k, 12, ring * (1.0 - cov * (1.0 - fill_alpha)) * shown);
    let glow = if k[16] > 0.0 {
        let g = (d - w).max(0.0) / k[17];
        layer(k, 18, k[16] * (-g * g).exp() * shown)
    } else {
        Rgba::TRANSPARENT
    };
    let boxed = k[38] > 0.0 && k[33] > 0.0;
    let shadow = if k[22] > 0.0 {
        let (sx, sy) = (px - k[23], py - k[24]);
        let soft = k[25].max(0.5);
        let s = bilinear(k, f, sx, sy);
        let mut a = (1.0 - smoothstep(-soft, soft, s[1] - w)) * s[2];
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

/// The settings of a title, folded in sections after its text (the parameter each starts with).
pub const SECTIONS: &[(&str, &str)] = &[("outline", n_("Style")), ("anim_in", n_("Animation"))];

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
    ParamSpec::choice("anim_in", n_("Comes in"), TEXT_MOTIONS, 0),
    ParamSpec::float("in_duration", n_("Coming in duration"), "s", 0.1, 10.0, 1.0),
    ParamSpec::choice("anim_out", n_("Goes out"), TEXT_MOTIONS, 0),
    ParamSpec::float("out_duration", n_("Going out duration"), "s", 0.1, 10.0, 0.8),
    ParamSpec::choice("anim_by", n_("Moves"), UNITS, 0),
    ParamSpec::choice("anim_order", n_("Order"), ORDERS, 0),
    ParamSpec::float("anim_overlap", n_("Overlap"), "%", 0.0, 100.0, 70.0),
    ParamSpec::toggle("cursor", n_("Typing cursor"), false),
    ParamSpec::choice("letters_loop", n_("Letters keep moving"), LOOPS, 0),
    ParamSpec::float("loop_amount", n_("Movement amount"), "%", 0.0, 300.0, 100.0),
    ParamSpec::float("loop_speed", n_("Movement speed"), "%", 10.0, 400.0, 100.0),
    ParamSpec::choice("highlight", n_("Highlight"), HIGHLIGHTS, 0),
    ParamSpec::color("highlight_color", n_("Highlight color"), [1.0, 0.84, 0.1, 1.0]),
    ParamSpec::float("highlight_at", n_("Highlight position"), "%", 0.0, 100.0, 0.0),
    ParamSpec::choice("roll", n_("Roll"), ROLLS, 0),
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
        let f = field(&sq, None, 3.0, [-100, -100, 100, 100]);
        let at = |x: i32, y: i32| {
            let o = CHANNELS * ((y - f.y0) * f.w as i32 + x - f.x0) as usize;
            (f.data[o], f.data[o + 1])
        };
        assert!((at(4, 4).0 - 1.0).abs() < 1e-5 && (at(4, 4).1 + 2.0).abs() < 1e-5);
        assert!((at(2, 4).0 - 0.5).abs() < 1e-5, "an edge pixel half covered");
        assert!((at(2, 2).0 - 0.25).abs() < 1e-5, "a corner pixel a quarter covered");
        assert_eq!(at(0, 4), (0.0, 2.0));
        assert_eq!(at(-2, 4).1, 3.0, "beyond the reach");
        // Turned the other way round, the same coverage.
        let back: Vec<[f32; 4]> = sq.iter().rev().map(|s| [s[2], s[3], s[0], s[1]]).collect();
        assert_eq!(field(&back, None, 3.0, [-100, -100, 100, 100]), f);
        // Cut by its clip, the inside stays covered.
        let cut = field(&sq, None, 3.0, [4, -100, 100, 100]);
        assert_eq!(cut.x0, 4);
        assert!((cut.data[CHANNELS * ((4 - cut.y0) as usize * cut.w as usize)] - 1.0).abs() < 1e-5);
        // Half shown and lit: inside, to its middle (beyond the reach of its edges), and around.
        let big = [[0.0, 0.0, 20.0, 0.0], [20.0, 0.0, 20.0, 20.0], [20.0, 20.0, 0.0, 20.0], [0.0, 20.0, 0.0, 0.0]];
        let f = field(&big, Some(&[[0.5, 0.25]; 4]), 3.0, [-100, -100, 100, 100]);
        let at = |x: i32, y: i32| {
            let o = CHANNELS * ((y - f.y0) * f.w as i32 + x - f.x0) as usize;
            [f.data[o], f.data[o + 1], f.data[o + 2], f.data[o + 3]]
        };
        for (x, y) in [(10, 10), (1, 10), (-2, 10)] {
            let [_, _, a, lit] = at(x, y);
            assert!((a - 0.5).abs() < 1e-5 && (lit - 0.25).abs() < 1e-5, "({x}, {y}): {a} {lit}");
        }
        assert_eq!(at(10, 10)[1], -3.0);
    }

    fn anim(v: &[(&'static str, ParamValue)]) -> ParamValues {
        let mut all = values([("font", ParamValue::Text("Arial".into())), ("size", 20.0.into())]);
        all.extend(v.iter().map(|(k, v)| (k.to_string(), v.clone())));
        all
    }

    fn poses(v: &ParamValues, t: f64, length: f64) -> (Layout, Vec<Pose>) {
        let p = Params::new(Title::INFO.params, v);
        let l = layout(p.text("text"), &style_of(&p, Time::from_seconds(t), 180));
        animate(&p, t, Some(length), &l).expect("animated")
    }

    #[test]
    fn letters_come_in_one_after_the_other_in_the_order_asked_and_go_out() {
        if !fonts() {
            return;
        }
        let v = anim(&[
            ("text", ParamValue::Text("ABCD".into())),
            ("anim_in", ParamValue::Choice(2)),
            ("in_duration", 1.0.into()),
            ("anim_overlap", 0.0.into()),
            ("anim_out", ParamValue::Choice(3)),
            ("out_duration", 1.0.into()),
        ]);
        // A quarter of a second each: at 0.3 s, A in, B a fifth of the way, C and D not yet.
        let (_, at) = poses(&v, 0.3, 4.0);
        let alpha: Vec<f32> = at.iter().map(|p| p.alpha).collect();
        assert!(alpha[0] > 0.999 && alpha[1] > 0.0 && alpha[1] < 0.3 && alpha[2] == 0.0 && alpha[3] == 0.0, "{alpha:?}");
        // In place between; rising out over the last second, A first.
        assert!(poses(&v, 2.0, 4.0).1.iter().all(|p| *p == Pose { pivot: p.pivot, ..REST }));
        let (_, out) = poses(&v, 3.4, 4.0);
        assert!(out[0].offset[1] < out[1].offset[1] && out[1].offset[1] <= 0.0 && out[3].offset[1] == 0.0);
        assert!(out[0].alpha < out[3].alpha);
        // Backward: D first; from the center: B and C first; at random, each once.
        let order = |k: u32| {
            let mut v = v.clone();
            v.insert("anim_order".into(), ParamValue::Choice(k));
            poses(&v, 0.3, 4.0).1.iter().map(|p| p.alpha).collect::<Vec<f32>>()
        };
        let back = order(1);
        assert!(back[3] > 0.999 && back[0] == 0.0);
        let center = order(2);
        assert!(center[1] > 0.0 && center[2] > 0.0 && center[0] == 0.0 && center[3] == 0.0);
        let random = order(4);
        assert_eq!(random.iter().filter(|a| **a > 0.999).count(), 1);
        // Word by word: a word's letters move together, around the word's middle.
        let mut words = v.clone();
        words.insert("text".into(), ParamValue::Text("ab cd".into()));
        words.insert("anim_by".into(), ParamValue::Choice(1));
        let (l, w) = poses(&words, 0.3, 4.0);
        assert_eq!(w[0].alpha, w[1].alpha);
        assert!(w[3].alpha < w[0].alpha && w[0].pivot == w[1].pivot && w[3].pivot[0] > l.glyphs[3].x);
    }

    #[test]
    fn a_typewriter_types_with_its_cursor_and_takes_its_letters_back() {
        if !fonts() {
            return;
        }
        let v = anim(&[
            ("text", ParamValue::Text("Hi you".into())),
            ("anim_in", ParamValue::Choice(1)),
            ("in_duration", 1.0.into()),
            ("anim_out", ParamValue::Choice(1)),
            ("out_duration", 1.0.into()),
            ("cursor", ParamValue::Toggle(true)),
        ]);
        // Five letters in a second: at 0.45 s, H, i and y typed; the cursor after the y.
        let (l, at) = poses(&v, 0.45, 4.0);
        assert_eq!(l.glyphs.len(), 7);
        let typed: String = l.glyphs.iter().zip(&at).filter(|(g, p)| p.alpha > 0.5 && g.ch != ' ').map(|(g, _)| g.ch).collect();
        assert_eq!(typed, "Hiy|");
        let cursor = &l.glyphs[6];
        let y = &l.glyphs[3];
        assert!(cursor.x >= y.x + y.advance() && cursor.x < l.glyphs[5].x, "just after the y");
        // Typed, it blinks; going out, the last letters go first.
        let blinks: Vec<f32> = (0..8).map(|k| poses(&v, 1.5 + k as f64 * 0.1, 4.0).1[6].alpha).collect();
        assert!(blinks.contains(&0.0) && blinks.contains(&1.0));
        let (_, out) = poses(&v, 3.45, 4.0);
        assert!(out[0].alpha == 1.0 && out[5].alpha == 0.0 && out[6].alpha == 1.0);
    }

    #[test]
    fn words_light_up_in_turn_and_a_scramble_settles_on_the_text() {
        if !fonts() {
            return;
        }
        let v = anim(&[("text", ParamValue::Text("one two three".into())), ("highlight", ParamValue::Choice(1))]);
        // Eleven letters over three seconds: "one" lit first, then "two", alone.
        let lit = |v: &ParamValues, t: f64| poses(v, t, 3.0).1.iter().map(|p| p.highlight).collect::<Vec<f32>>();
        let early = lit(&v, 0.5);
        assert!(early[0] == 1.0 && early[4] == 0.0 && early[8] == 0.0);
        let middle = lit(&v, 1.5);
        assert!(middle[0] == 0.0 && middle[4] == 1.0 && middle[8] == 0.0);
        let mut so_far = v.clone();
        so_far.insert("highlight".into(), ParamValue::Choice(2));
        let middle = lit(&so_far, 1.5);
        assert!(middle[0] == 1.0 && middle[4] == 1.0 && middle[8] == 0.0);
        // Where its keyframes say: the third word from the first second on.
        let mut told = v.clone();
        let at = |t: f64, letter: f32| rveg_core::Keyframe::new(Time::from_seconds(t), 100.0 * letter / 11.0, rveg_core::Curve::Hold);
        told.insert("highlight_at".into(), rveg_core::Envelope::from_keys([at(0.0, 0.5), at(0.2, 3.5), at(1.0, 6.5)]).into());
        for (t, word) in [(0.1, 0), (0.5, 4), (1.2, 8), (2.9, 8)] {
            let lit = lit(&told, t);
            assert!([0, 4, 8].iter().all(|&g| (lit[g] - f32::from(u8::from(g == word))).abs() < 1e-3), "{t}: {lit:?}");
        }
        // Scrambled: other glyphs halfway, the text's own once settled.
        let v = anim(&[("text", ParamValue::Text("DECODE".into())), ("anim_in", ParamValue::Choice(9)), ("in_duration", 1.0.into())]);
        let p = Params::new(Title::INFO.params, &v);
        let rest = layout("DECODE", &style_of(&p, Time::ZERO, 180));
        let (half, _) = poses(&v, 0.5, 4.0);
        assert!(half.glyphs.iter().zip(&rest.glyphs).any(|(a, b)| a.glyph != b.glyph));
        let (done, _) = poses(&v, 1.2, 4.0);
        assert!(done.glyphs.iter().zip(&rest.glyphs).all(|(a, b)| a.glyph == b.glyph && a.x == b.x));
    }

    #[test]
    fn credits_roll_from_below_the_frame_to_above_it() {
        if !fonts() {
            return;
        }
        let v = anim(&[("text", ParamValue::Text("Directed by\nSomeone".into())), ("roll", ParamValue::Choice(1))]);
        let p = Params::new(Title::INFO.params, &v);
        let at = |t: f64| placement(&p, Time::from_seconds(t), Some(Time::from_seconds(10.0)), 320, 180);
        let (start, middle, end) = (at(0.0), at(5.0), at(10.0));
        assert!(start.center[1] - start.half[1] > 180.0, "below the frame");
        assert!((middle.center[1] - 90.0).abs() < 1e-3);
        assert!(end.center[1] + end.half[1] < 0.0, "above it");
        // Drawn moving, nothing of it shows at the start, all of it halfway.
        let frame = |t: f64| {
            let mut f = Frame::filled(320, 180, Rgba::BLACK);
            let ctx = FxContext { length: Some(Time::from_seconds(10.0)), ..FxContext::at(Time::from_seconds(t)) };
            Title.apply(&mut f, &p, &ctx);
            f.pixels().iter().filter(|c| c.r > 0.5).count()
        };
        assert_eq!(frame(0.0), 0);
        assert!(frame(5.0) > 200);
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
        let twice = || [0.0, 2.0].map(|t| prepare(&p, &FxContext::at(Time::from_seconds(t)), 320, 180));
        // Those kept are shared with the other tests: one of them may push this one out in between.
        let [(a, fa), (b, _)] = (0..20).map(|_| twice()).find(|[a, b]| Arc::ptr_eq(&a.1, &b.1)).expect("drawn again each time");
        assert!(a == b);
        let moved = values([("text", ParamValue::Text("Once".into())), ("font", ParamValue::Text("Arial".into())), ("center_x", 10.0.into())]);
        let (_, fc) = prepare(&Params::new(Title::INFO.params, &moved), &FxContext::at(Time::ZERO), 320, 180);
        assert!(!Arc::ptr_eq(&fa, &fc) && fc.x0 > fa.x0 + 25);
    }
}
