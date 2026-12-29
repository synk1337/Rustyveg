//! Fonts, read straight from their files with no library: TrueType (`glyf`, quadratic curves)
//! and OpenType (`CFF `, cubic curves, CID-keyed faces of Chinese, Japanese and Korean fonts
//! included), single files or collections (`.ttc`).
//!
//! What a title needs is read: the character map (`cmap`), the outlines, the advances (`hmtx`),
//! the kerning (the `kern` feature of `GPOS`, otherwise the old `kern` table), the line metrics
//! (`hhea`) and the names and weight of the face (`name`, `OS/2`). There is no shaping beyond
//! kerning: Latin, Greek, Cyrillic, Chinese, Japanese and Korean read right; scripts that join or
//! reorder their letters (Arabic, Hindi…) do not yet.
//!
//! The fonts installed on the computer are listed once ([`families`]), from the headers of their
//! files only; a face is read whole when a title first uses it ([`face`]) and stays in memory.
//! A character missing from the chosen face is taken from the system's fonts that cover the other
//! scripts ([`fallbacks`]), in the order the interface language prefers (Japanese kanji from a
//! Japanese font, Chinese characters from a Chinese one).

use std::collections::HashMap;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError, RwLock};

/// A glyph's outline in font units (y up), as the font draws it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Seg {
    Move([f32; 2]),
    Line([f32; 2]),
    Quad([f32; 2], [f32; 2]),
    Cubic([f32; 2], [f32; 2], [f32; 2]),
    Close,
}

fn u8_at(d: &[u8], o: usize) -> Option<u8> {
    d.get(o).copied()
}

fn u16_at(d: &[u8], o: usize) -> Option<u16> {
    d.get(o..o.checked_add(2)?).map(|b| u16::from_be_bytes([b[0], b[1]]))
}

fn i16_at(d: &[u8], o: usize) -> Option<i16> {
    u16_at(d, o).map(|v| v as i16)
}

fn u32_at(d: &[u8], o: usize) -> Option<u32> {
    d.get(o..o.checked_add(4)?).map(|b| u32::from_be_bytes([b[0], b[1], b[2], b[3]]))
}

fn tag_at(d: &[u8], o: usize) -> Option<[u8; 4]> {
    d.get(o..o.checked_add(4)?).map(|b| [b[0], b[1], b[2], b[3]])
}

/// F2Dot14: a fixed-point number of composite glyphs' scales.
fn f2dot14(d: &[u8], o: usize) -> Option<f32> {
    i16_at(d, o).map(|v| v as f32 / 16384.0)
}

/// The tables of the face at `at` (a file's start, or one of a collection's offsets): tag, start,
/// length.
fn directory(d: &[u8], at: usize) -> Option<Vec<([u8; 4], usize, usize)>> {
    let n = u16_at(d, at + 4)? as usize;
    (0..n)
        .map(|i| {
            let r = at + 12 + 16 * i;
            Some((tag_at(d, r)?, u32_at(d, r + 8)? as usize, u32_at(d, r + 12)? as usize))
        })
        .collect()
}

/// The start of face `index` in a file (a collection holds several).
fn face_offset(d: &[u8], index: u32) -> Option<usize> {
    if tag_at(d, 0)? == *b"ttcf" {
        let n = u32_at(d, 8)?;
        (index < n).then(|| u32_at(d, 12 + 4 * index as usize)).flatten().map(|o| o as usize)
    } else {
        (index == 0).then_some(0)
    }
}

// ---------------------------------------------------------------------------------------------
// Names, weight, style

/// What a face is called and how it looks, from its `name` and `OS/2` tables.
#[derive(Clone, Debug, PartialEq)]
pub struct FaceInfo {
    /// Its family ("Segoe UI"): the typographic family when the face gives one, so that the
    /// weights of a family are grouped.
    pub family: String,
    /// Its style within the family ("Semibold Italic").
    pub style: String,
    /// 100 (thin) to 900 (black); 400 is regular, 700 bold.
    pub weight: u16,
    pub italic: bool,
}

/// String `id` of a `name` table: in US English from Windows' records, otherwise any Windows
/// record, otherwise a Macintosh one.
fn name_string(name: &[u8], id: u16) -> Option<String> {
    let count = u16_at(name, 2)? as usize;
    let strings = u16_at(name, 4)? as usize;
    let mut best: Option<(u32, String)> = None;
    for i in 0..count {
        let r = 6 + 12 * i;
        let (platform, encoding, language, nid) = (u16_at(name, r)?, u16_at(name, r + 2)?, u16_at(name, r + 4)?, u16_at(name, r + 6)?);
        if nid != id {
            continue;
        }
        let (len, off) = (u16_at(name, r + 8)? as usize, u16_at(name, r + 10)? as usize);
        let Some(bytes) = name.get(strings + off..strings + off + len) else { continue };
        let (rank, text) = match (platform, encoding) {
            (3, 0 | 1 | 10) | (0, _) => {
                let units: Vec<u16> = bytes.chunks_exact(2).map(|c| u16::from_be_bytes([c[0], c[1]])).collect();
                let rank = if platform == 3 && language == 0x409 { 0 } else if platform == 3 { 1 } else { 2 };
                (rank, String::from_utf16_lossy(&units))
            }
            (1, 0) => (3, bytes.iter().map(|&b| b as char).collect()),
            _ => continue,
        };
        if best.as_ref().is_none_or(|(r, _)| rank < *r) {
            best = Some((rank, text));
        }
    }
    best.map(|(_, s)| s.trim().to_owned()).filter(|s| !s.is_empty())
}

fn face_info(name: &[u8], os2: Option<&[u8]>, head: Option<&[u8]>) -> Option<FaceInfo> {
    let family = name_string(name, 16).or_else(|| name_string(name, 1))?;
    let style = name_string(name, 17).or_else(|| name_string(name, 2)).unwrap_or_else(|| "Regular".to_owned());
    let weight = os2.and_then(|t| u16_at(t, 4)).filter(|w| (1..=1000).contains(w)).unwrap_or(400);
    let selection = os2.and_then(|t| u16_at(t, 62)).unwrap_or(0);
    let mac = head.and_then(|t| u16_at(t, 44)).unwrap_or(0);
    let lower = style.to_lowercase();
    let italic = selection & 0x201 != 0 || mac & 2 != 0 || lower.contains("italic") || lower.contains("oblique");
    Some(FaceInfo { family, style, weight: weight.clamp(100, 900), italic })
}

// ---------------------------------------------------------------------------------------------
// A face

/// A face read from its file, ready to give the glyphs, advances and kerning of a text.
pub struct Face {
    data: Arc<Vec<u8>>,
    tables: Vec<([u8; 4], usize, usize)>,
    pub info: FaceInfo,
    pub units_per_em: f32,
    /// Above the baseline, below it (positive) and between lines, in font units (`hhea`).
    pub ascent: f32,
    pub descent: f32,
    pub line_gap: f32,
    num_glyphs: u16,
    num_hmetrics: u16,
    /// The best character map: its start and format.
    cmap: Option<(usize, u16)>,
    /// A symbol font's map (its characters at U+F000 and up).
    symbol: bool,
    loca_long: bool,
    cff: Option<Cff>,
    /// The `kern` feature of `GPOS`: its pair adjustment subtables, by lookup.
    gpos_pairs: Vec<Vec<usize>>,
    /// The old `kern` table's pairs: their start and count.
    kern_pairs: Option<(usize, usize)>,
}

impl std::fmt::Debug for Face {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Face({} {})", self.info.family, self.info.style)
    }
}

impl Face {
    /// Face `index` of a font file's bytes (0 unless it is a collection).
    pub fn parse(data: Arc<Vec<u8>>, index: u32) -> Option<Face> {
        let d = &data[..];
        let at = face_offset(d, index)?;
        let tables = directory(d, at)?;
        let find = |tag: &[u8; 4]| tables.iter().find(|t| &t.0 == tag).and_then(|&(_, o, l)| d.get(o..o + l).map(|_| (o, l)));
        let (head, _) = find(b"head")?;
        let (hhea, _) = find(b"hhea")?;
        let (maxp, _) = find(b"maxp")?;
        let units_per_em = u16_at(d, head + 18).filter(|u| *u > 0)? as f32;
        let loca_long = i16_at(d, head + 50)? != 0;
        let num_glyphs = u16_at(d, maxp + 4)?;
        let (ascent, descent, line_gap) = (i16_at(d, hhea + 4)? as f32, -(i16_at(d, hhea + 6)? as f32), i16_at(d, hhea + 8)? as f32);
        let num_hmetrics = u16_at(d, hhea + 34)?;
        find(b"hmtx")?;
        let cff = match find(b"CFF ") {
            Some((o, l)) => Some(Cff::parse(d, o, l)?),
            None => {
                find(b"glyf")?;
                find(b"loca")?;
                None
            }
        };
        let name = find(b"name").and_then(|(o, l)| d.get(o..o + l))?;
        let os2 = find(b"OS/2").and_then(|(o, l)| d.get(o..o + l));
        let info = face_info(name, os2, d.get(head..head + 54))?;
        let (cmap, symbol) = find(b"cmap").map_or((None, false), |(o, _)| best_cmap(d, o));
        let gpos_pairs = find(b"GPOS").map(|(o, _)| gpos_kern(d, o)).unwrap_or_default();
        let kern_pairs = if gpos_pairs.is_empty() { find(b"kern").and_then(|(o, _)| kern_table(d, o)) } else { None };
        Some(Face { data, tables, info, units_per_em, ascent, descent, line_gap, num_glyphs, num_hmetrics, cmap, symbol, loca_long, cff, gpos_pairs, kern_pairs })
    }

    fn table(&self, tag: &[u8; 4]) -> Option<usize> {
        self.tables.iter().find(|t| &t.0 == tag).map(|t| t.1)
    }

    /// Above the baseline and below it (positive), as it asks typesetting programs to count them, in font units.
    pub fn typographic(&self) -> (f32, f32) {
        let at = |o: usize| i16_at(&self.data, o).map(f32::from);
        let own = self.table(b"OS/2").and_then(|o| Some((at(o + 68)?, -at(o + 70)?)));
        own.filter(|(up, down)| up + down > 0.0).unwrap_or((self.ascent, self.descent))
    }

    /// The glyph of `c`, if the face has one.
    pub fn glyph(&self, c: char) -> Option<u16> {
        let (at, format) = self.cmap?;
        let look = |code: u32| cmap_lookup(&self.data, at, format, code).filter(|g| *g != 0 && *g < self.num_glyphs);
        look(c as u32).or_else(|| (self.symbol && (c as u32) < 0x100).then(|| look(0xF000 + c as u32)).flatten())
    }

    /// How far the pen moves after glyph `g`, in font units.
    pub fn advance(&self, g: u16) -> f32 {
        let Some(hmtx) = self.table(b"hmtx") else { return 0.0 };
        let i = g.min(self.num_hmetrics.saturating_sub(1)) as usize;
        u16_at(&self.data, hmtx + 4 * i).unwrap_or(0) as f32
    }

    /// The kerning between glyphs `a` and `b`, in font units (negative: closer).
    pub fn kerning(&self, a: u16, b: u16) -> f32 {
        let d = &self.data[..];
        if !self.gpos_pairs.is_empty() {
            return self.gpos_pairs.iter().filter_map(|subs| subs.iter().find_map(|&s| pair_adjust(d, s, a, b))).sum();
        }
        let Some((at, n)) = self.kern_pairs else { return 0.0 };
        let key = (a as u32) << 16 | b as u32;
        let (mut lo, mut hi) = (0, n);
        while lo < hi {
            let mid = (lo + hi) / 2;
            let r = at + 6 * mid;
            let k = (u16_at(d, r).unwrap_or(0) as u32) << 16 | u16_at(d, r + 2).unwrap_or(0) as u32;
            match k.cmp(&key) {
                std::cmp::Ordering::Less => lo = mid + 1,
                std::cmp::Ordering::Greater => hi = mid,
                std::cmp::Ordering::Equal => return i16_at(d, r + 4).unwrap_or(0) as f32,
            }
        }
        0.0
    }

    /// The outline of glyph `g`, in font units.
    pub fn outline(&self, g: u16) -> Vec<Seg> {
        let mut out = Vec::new();
        match &self.cff {
            Some(cff) => {
                let _ = cff.outline(&self.data, g, &mut out);
            }
            None => self.glyf_outline(g, [1.0, 0.0, 0.0, 1.0, 0.0, 0.0], 0, &mut out),
        }
        out
    }

    /// Where glyph `g` lies in the `glyf` table.
    fn glyf_range(&self, g: u16) -> Option<(usize, usize)> {
        let (loca, glyf) = (self.table(b"loca")?, self.table(b"glyf")?);
        let d = &self.data[..];
        let i = g as usize;
        let (a, b) = if self.loca_long {
            (u32_at(d, loca + 4 * i)? as usize, u32_at(d, loca + 4 * i + 4)? as usize)
        } else {
            (u16_at(d, loca + 2 * i)? as usize * 2, u16_at(d, loca + 2 * i + 2)? as usize * 2)
        };
        (b > a).then_some((glyf + a, glyf + b))
    }

    /// A TrueType glyph through the transform `m` ([a, b, c, d, e, f]: x' = a·x + c·y + e,
    /// y' = b·x + d·y + f), its components included.
    fn glyf_outline(&self, g: u16, m: [f32; 6], depth: u32, out: &mut Vec<Seg>) {
        let Some((at, end)) = self.glyf_range(g) else { return };
        let d = &self.data[..end.min(self.data.len())];
        let Some(contours) = i16_at(d, at) else { return };
        let tf = |p: [f32; 2]| [m[0] * p[0] + m[2] * p[1] + m[4], m[1] * p[0] + m[3] * p[1] + m[5]];
        if contours >= 0 {
            let _ = simple_glyph(d, at, contours as usize, &tf, out);
            return;
        }
        if depth > 8 {
            return;
        }
        // A composite: its components, each moved and scaled.
        let mut o = at + 10;
        loop {
            let (Some(flags), Some(child)) = (u16_at(d, o), u16_at(d, o + 2)) else { return };
            o += 4;
            let (dx, dy) = if flags & 1 != 0 {
                let r = (i16_at(d, o), i16_at(d, o + 2));
                o += 4;
                (r.0.unwrap_or(0) as f32, r.1.unwrap_or(0) as f32)
            } else {
                let r = (u8_at(d, o), u8_at(d, o + 1));
                o += 2;
                (r.0.unwrap_or(0) as i8 as f32, r.1.unwrap_or(0) as i8 as f32)
            };
            let (dx, dy) = if flags & 2 != 0 { (dx, dy) } else { (0.0, 0.0) };
            let (mut a, mut b, mut c, mut e) = (1.0, 0.0, 0.0, 1.0);
            if flags & 0x8 != 0 {
                a = f2dot14(d, o).unwrap_or(1.0);
                e = a;
                o += 2;
            } else if flags & 0x40 != 0 {
                a = f2dot14(d, o).unwrap_or(1.0);
                e = f2dot14(d, o + 2).unwrap_or(1.0);
                o += 4;
            } else if flags & 0x80 != 0 {
                a = f2dot14(d, o).unwrap_or(1.0);
                b = f2dot14(d, o + 2).unwrap_or(0.0);
                c = f2dot14(d, o + 4).unwrap_or(0.0);
                e = f2dot14(d, o + 6).unwrap_or(1.0);
                o += 8;
            }
            // The child's transform, then ours.
            let child_m = [
                m[0] * a + m[2] * b,
                m[1] * a + m[3] * b,
                m[0] * c + m[2] * e,
                m[1] * c + m[3] * e,
                m[0] * dx + m[2] * dy + m[4],
                m[1] * dx + m[3] * dy + m[5],
            ];
            self.glyf_outline(child, child_m, depth + 1, out);
            if flags & 0x20 == 0 {
                return;
            }
        }
    }
}

/// A simple TrueType glyph: its points, on and off the curve, as quadratic curves.
fn simple_glyph(d: &[u8], at: usize, contours: usize, tf: &dyn Fn([f32; 2]) -> [f32; 2], out: &mut Vec<Seg>) -> Option<()> {
    let ends: Vec<usize> = (0..contours).map(|i| u16_at(d, at + 10 + 2 * i).map(|v| v as usize)).collect::<Option<_>>()?;
    let n = ends.last().map_or(0, |e| e + 1);
    let instructions = u16_at(d, at + 10 + 2 * contours)? as usize;
    let mut o = at + 12 + 2 * contours + instructions;
    let mut flags = Vec::with_capacity(n);
    while flags.len() < n {
        let f = u8_at(d, o)?;
        o += 1;
        flags.push(f);
        if f & 8 != 0 {
            let repeat = u8_at(d, o)?;
            o += 1;
            for _ in 0..repeat {
                flags.push(f);
            }
        }
    }
    flags.truncate(n);
    let mut coords = |short: u8, same: u8| -> Option<Vec<f32>> {
        let mut v = 0i32;
        flags
            .iter()
            .map(|&f| {
                if f & short != 0 {
                    let dv = u8_at(d, o)? as i32;
                    o += 1;
                    v += if f & same != 0 { dv } else { -dv };
                } else if f & same == 0 {
                    v += i16_at(d, o)? as i32;
                    o += 2;
                }
                Some(v as f32)
            })
            .collect()
    };
    let xs = coords(2, 16)?;
    let ys = coords(4, 32)?;
    let mut start = 0;
    for &end in &ends {
        if end < start || end >= n {
            return None;
        }
        let pts: Vec<([f32; 2], bool)> = (start..=end).map(|i| (tf([xs[i], ys[i]]), flags[i] & 1 != 0)).collect();
        start = end + 1;
        quad_contour(&pts, out);
    }
    Some(())
}

fn mid(a: [f32; 2], b: [f32; 2]) -> [f32; 2] {
    [(a[0] + b[0]) * 0.5, (a[1] + b[1]) * 0.5]
}

/// A contour of points on and off the curve: two off-curve points in a row have an on-curve
/// point halfway between them.
fn quad_contour(pts: &[([f32; 2], bool)], out: &mut Vec<Seg>) {
    let n = pts.len();
    if n == 0 {
        return;
    }
    let (start, first, count) = if pts[0].1 {
        (pts[0].0, 1, n - 1)
    } else if pts[n - 1].1 {
        (pts[n - 1].0, 0, n - 1)
    } else {
        (mid(pts[n - 1].0, pts[0].0), 0, n)
    };
    out.push(Seg::Move(start));
    let mut ctrl: Option<[f32; 2]> = None;
    for k in 0..count {
        let (p, on) = pts[(first + k) % n];
        if on {
            out.push(match ctrl.take() {
                Some(c) => Seg::Quad(c, p),
                None => Seg::Line(p),
            });
        } else {
            if let Some(c) = ctrl {
                out.push(Seg::Quad(c, mid(c, p)));
            }
            ctrl = Some(p);
        }
    }
    out.push(match ctrl {
        Some(c) => Seg::Quad(c, start),
        None => Seg::Line(start),
    });
    out.push(Seg::Close);
}

// ---------------------------------------------------------------------------------------------
// Character maps

/// The best character map of a `cmap` table: Unicode with every plane, then the basic plane,
/// then a symbol font's.
fn best_cmap(d: &[u8], at: usize) -> (Option<(usize, u16)>, bool) {
    let Some(n) = u16_at(d, at + 2) else { return (None, false) };
    let mut best: Option<(u32, usize, u16, bool)> = None;
    for i in 0..n as usize {
        let r = at + 4 + 8 * i;
        let (Some(platform), Some(encoding), Some(off)) = (u16_at(d, r), u16_at(d, r + 2), u32_at(d, r + 4)) else { continue };
        let sub = at + off as usize;
        let Some(format) = u16_at(d, sub) else { continue };
        let rank = match (platform, encoding, format) {
            (3, 10, 12) | (0, 4 | 6, 12) => 0,
            (3, 1, 4) | (0, 3, 4) => 1,
            (0, _, 4 | 6 | 12) => 2,
            (3, 0, 4) => 3,
            (1, 0, 0 | 6) => 4,
            _ => continue,
        };
        if best.is_none_or(|b| rank < b.0) {
            best = Some((rank, sub, format, platform == 3 && encoding == 0));
        }
    }
    best.map_or((None, false), |(_, sub, format, symbol)| (Some((sub, format)), symbol))
}

fn cmap_lookup(d: &[u8], at: usize, format: u16, c: u32) -> Option<u16> {
    match format {
        0 => (c < 256).then(|| u8_at(d, at + 6 + c as usize).map(|g| g as u16)).flatten(),
        4 => {
            if c > 0xFFFF {
                return None;
            }
            let seg2 = u16_at(d, at + 6)? as usize;
            let (ends, starts, deltas, ranges) = (at + 14, at + 16 + seg2, at + 16 + 2 * seg2, at + 16 + 3 * seg2);
            let (mut lo, mut hi) = (0, seg2 / 2);
            while lo < hi {
                let m = (lo + hi) / 2;
                if (u16_at(d, ends + 2 * m)? as u32) < c {
                    lo = m + 1;
                } else {
                    hi = m;
                }
            }
            let i = lo;
            if i >= seg2 / 2 {
                return None;
            }
            let start = u16_at(d, starts + 2 * i)? as u32;
            if c < start {
                return None;
            }
            let delta = u16_at(d, deltas + 2 * i)?;
            let range = u16_at(d, ranges + 2 * i)? as usize;
            if range == 0 {
                return Some((c as u16).wrapping_add(delta));
            }
            let g = u16_at(d, ranges + 2 * i + range + 2 * (c - start) as usize)?;
            (g != 0).then(|| g.wrapping_add(delta))
        }
        6 => {
            let (first, count) = (u16_at(d, at + 6)? as u32, u16_at(d, at + 8)? as u32);
            (c >= first && c < first + count).then(|| u16_at(d, at + 10 + 2 * (c - first) as usize)).flatten()
        }
        12 => {
            let n = u32_at(d, at + 12)? as usize;
            let (mut lo, mut hi) = (0, n);
            while lo < hi {
                let m = (lo + hi) / 2;
                let r = at + 16 + 12 * m;
                let (start, end) = (u32_at(d, r)?, u32_at(d, r + 4)?);
                if c < start {
                    hi = m;
                } else if c > end {
                    lo = m + 1;
                } else {
                    return u16::try_from(u32_at(d, r + 8)? + (c - start)).ok();
                }
            }
            None
        }
        _ => None,
    }
}

// ---------------------------------------------------------------------------------------------
// Kerning

/// The pair adjustment subtables of the `kern` feature of a `GPOS` table, lookup by lookup
/// (extension lookups followed).
fn gpos_kern(d: &[u8], at: usize) -> Vec<Vec<usize>> {
    let run = || -> Option<Vec<Vec<usize>>> {
        let (features, lookups) = (at + u16_at(d, at + 6)? as usize, at + u16_at(d, at + 8)? as usize);
        let mut indices: Vec<u16> = Vec::new();
        for i in 0..u16_at(d, features)? as usize {
            let r = features + 2 + 6 * i;
            if tag_at(d, r)? != *b"kern" {
                continue;
            }
            let f = features + u16_at(d, r + 4)? as usize;
            for k in 0..u16_at(d, f + 2)? as usize {
                indices.push(u16_at(d, f + 4 + 2 * k)?);
            }
        }
        indices.sort_unstable();
        indices.dedup();
        let count = u16_at(d, lookups)?;
        let mut out = Vec::new();
        for li in indices.into_iter().filter(|i| *i < count) {
            let l = lookups + u16_at(d, lookups + 2 + 2 * li as usize)? as usize;
            let kind = u16_at(d, l)?;
            let mut subs = Vec::new();
            for s in 0..u16_at(d, l + 4)? as usize {
                let sub = l + u16_at(d, l + 6 + 2 * s)? as usize;
                match kind {
                    2 => subs.push(sub),
                    9 if u16_at(d, sub + 2)? == 2 => subs.push(sub + u32_at(d, sub + 4)? as usize),
                    _ => {}
                }
            }
            if !subs.is_empty() {
                out.push(subs);
            }
        }
        Some(out)
    };
    run().unwrap_or_default()
}

/// The index of glyph `g` in a coverage table, if it is covered.
fn coverage(d: &[u8], at: usize, g: u16) -> Option<usize> {
    match u16_at(d, at)? {
        1 => {
            let n = u16_at(d, at + 2)? as usize;
            let (mut lo, mut hi) = (0, n);
            while lo < hi {
                let m = (lo + hi) / 2;
                let v = u16_at(d, at + 4 + 2 * m)?;
                match v.cmp(&g) {
                    std::cmp::Ordering::Less => lo = m + 1,
                    std::cmp::Ordering::Greater => hi = m,
                    std::cmp::Ordering::Equal => return Some(m),
                }
            }
            None
        }
        2 => {
            let n = u16_at(d, at + 2)? as usize;
            let (mut lo, mut hi) = (0, n);
            while lo < hi {
                let m = (lo + hi) / 2;
                let r = at + 4 + 6 * m;
                let (start, end) = (u16_at(d, r)?, u16_at(d, r + 2)?);
                if g < start {
                    hi = m;
                } else if g > end {
                    lo = m + 1;
                } else {
                    return Some(u16_at(d, r + 4)? as usize + (g - start) as usize);
                }
            }
            None
        }
        _ => None,
    }
}

/// The class of glyph `g` in a class definition table (0 when it has none).
fn class_of(d: &[u8], at: usize, g: u16) -> u16 {
    let run = || -> Option<u16> {
        match u16_at(d, at)? {
            1 => {
                let (start, n) = (u16_at(d, at + 2)?, u16_at(d, at + 4)?);
                (g >= start && g - start < n).then(|| u16_at(d, at + 6 + 2 * (g - start) as usize)).flatten()
            }
            2 => {
                let n = u16_at(d, at + 2)? as usize;
                let (mut lo, mut hi) = (0, n);
                while lo < hi {
                    let m = (lo + hi) / 2;
                    let r = at + 4 + 6 * m;
                    let (start, end) = (u16_at(d, r)?, u16_at(d, r + 2)?);
                    if g < start {
                        hi = m;
                    } else if g > end {
                        lo = m + 1;
                    } else {
                        return u16_at(d, r + 4);
                    }
                }
                None
            }
            _ => None,
        }
    };
    run().unwrap_or(0)
}

/// Bytes of a value record of format `f`.
fn value_size(f: u16) -> usize {
    2 * (f & 0xFF).count_ones() as usize
}

/// The advance adjustment of the first glyph in a value record of format `f` at `at`.
fn x_advance(d: &[u8], at: usize, f: u16) -> f32 {
    if f & 4 == 0 {
        return 0.0;
    }
    i16_at(d, at + value_size(f & 3)).unwrap_or(0) as f32
}

/// A pair adjustment subtable's kerning of `a` then `b`, if it has the pair.
fn pair_adjust(d: &[u8], at: usize, a: u16, b: u16) -> Option<f32> {
    let format = u16_at(d, at)?;
    let index = coverage(d, at + u16_at(d, at + 2)? as usize, a)?;
    let (f1, f2) = (u16_at(d, at + 4)?, u16_at(d, at + 6)?);
    let (s1, s2) = (value_size(f1), value_size(f2));
    match format {
        1 => {
            let set = at + u16_at(d, at + 10 + 2 * index)? as usize;
            let n = u16_at(d, set)? as usize;
            let size = 2 + s1 + s2;
            let (mut lo, mut hi) = (0, n);
            while lo < hi {
                let m = (lo + hi) / 2;
                let r = set + 2 + size * m;
                match u16_at(d, r)?.cmp(&b) {
                    std::cmp::Ordering::Less => lo = m + 1,
                    std::cmp::Ordering::Greater => hi = m,
                    std::cmp::Ordering::Equal => return Some(x_advance(d, r + 2, f1)),
                }
            }
            None
        }
        2 => {
            let (c1, c2) = (class_of(d, at + u16_at(d, at + 8)? as usize, a), class_of(d, at + u16_at(d, at + 10)? as usize, b));
            let (n1, n2) = (u16_at(d, at + 12)?, u16_at(d, at + 14)?);
            if c1 >= n1 || c2 >= n2 {
                return None;
            }
            let r = at + 16 + (s1 + s2) * (c1 as usize * n2 as usize + c2 as usize);
            Some(x_advance(d, r, f1))
        }
        _ => None,
    }
}

/// The pairs of the first horizontal subtable of format 0 of an old `kern` table.
fn kern_table(d: &[u8], at: usize) -> Option<(usize, usize)> {
    if u16_at(d, at)? != 0 {
        return None;
    }
    let mut o = at + 4;
    for _ in 0..u16_at(d, at + 2)? {
        let (len, cov) = (u16_at(d, o + 2)? as usize, u16_at(d, o + 4)?);
        if cov >> 8 == 0 && cov & 1 != 0 {
            return Some((o + 14, u16_at(d, o + 6)? as usize));
        }
        o += len;
    }
    None
}

// ---------------------------------------------------------------------------------------------
// OpenType CFF

/// An INDEX of a CFF table: `count` items whose offsets start at `offsets`, each `size` bytes.
#[derive(Clone, Copy, Debug, Default)]
struct Index {
    count: usize,
    offsets: usize,
    size: usize,
    /// Where the data starts, less one (offsets count from 1).
    base: usize,
}

impl Index {
    fn parse(d: &[u8], at: usize) -> Option<(Index, usize)> {
        let count = u16_at(d, at)? as usize;
        if count == 0 {
            return Some((Index::default(), at + 2));
        }
        let size = u8_at(d, at + 2)? as usize;
        if !(1..=4).contains(&size) {
            return None;
        }
        let offsets = at + 3;
        let base = offsets + (count + 1) * size - 1;
        let index = Index { count, offsets, size, base };
        let end = base + index.offset(d, count)?;
        Some((index, end))
    }

    fn offset(&self, d: &[u8], i: usize) -> Option<usize> {
        let o = self.offsets + i * self.size;
        let b = d.get(o..o + self.size)?;
        Some(b.iter().fold(0usize, |v, &x| v << 8 | x as usize))
    }

    fn get<'a>(&self, d: &'a [u8], i: usize) -> Option<&'a [u8]> {
        if i >= self.count {
            return None;
        }
        d.get(self.base + self.offset(d, i)?..self.base + self.offset(d, i + 1)?)
    }

    /// The bias added to a subroutine's number.
    fn bias(&self) -> i32 {
        match self.count {
            0..1240 => 107,
            1240..33900 => 1131,
            _ => 32768,
        }
    }
}

/// A DICT of a CFF table: its operands, operator by operator (`12 x` as 1200 + x).
fn dict(d: &[u8]) -> HashMap<u16, Vec<f64>> {
    let mut out = HashMap::new();
    let mut ops: Vec<f64> = Vec::new();
    let mut i = 0;
    while i < d.len() {
        let b = d[i];
        i += 1;
        match b {
            0..=21 => {
                let op = if b == 12 {
                    let x = d.get(i).copied().unwrap_or(0);
                    i += 1;
                    1200 + x as u16
                } else {
                    b as u16
                };
                out.insert(op, std::mem::take(&mut ops));
            }
            28 => {
                ops.push(i16_at(d, i).unwrap_or(0) as f64);
                i += 2;
            }
            29 => {
                ops.push(u32_at(d, i).unwrap_or(0) as i32 as f64);
                i += 4;
            }
            30 => {
                // A real number in nibbles.
                let mut s = String::new();
                'real: while i < d.len() {
                    let byte = d[i];
                    i += 1;
                    for nib in [byte >> 4, byte & 15] {
                        match nib {
                            0..=9 => s.push((b'0' + nib) as char),
                            10 => s.push('.'),
                            11 => s.push('E'),
                            12 => s.push_str("E-"),
                            14 => s.push('-'),
                            15 => break 'real,
                            _ => {}
                        }
                    }
                }
                ops.push(s.parse().unwrap_or(0.0));
            }
            32..=246 => ops.push(b as f64 - 139.0),
            247..=250 => {
                ops.push((b as f64 - 247.0) * 256.0 + d.get(i).copied().unwrap_or(0) as f64 + 108.0);
                i += 1;
            }
            251..=254 => {
                ops.push(-(b as f64 - 251.0) * 256.0 - d.get(i).copied().unwrap_or(0) as f64 - 108.0);
                i += 1;
            }
            _ => {}
        }
    }
    out
}

/// The local subroutines of a Private DICT `(size, offset)` from the CFF table's start.
fn private_subrs(d: &[u8], cff: usize, private: Option<&Vec<f64>>) -> Index {
    let Some([size, offset]) = private.and_then(|v| <[f64; 2]>::try_from(v.as_slice()).ok()) else { return Index::default() };
    let (size, offset) = (size as usize, cff + offset as usize);
    let Some(bytes) = d.get(offset..offset + size) else { return Index::default() };
    dict(bytes).get(&19).and_then(|v| v.first()).and_then(|&o| Index::parse(d, offset + o as usize)).map_or(Index::default(), |(i, _)| i)
}

#[derive(Debug)]
struct Cff {
    charstrings: Index,
    global: Index,
    /// One set of local subroutines, or one per Font DICT of a CID-keyed font with its FDSelect.
    local: Vec<Index>,
    fd_select: Option<usize>,
}

impl Cff {
    fn parse(d: &[u8], at: usize, _len: usize) -> Option<Cff> {
        let header = u8_at(d, at + 2)? as usize;
        let (_names, next) = Index::parse(d, at + header)?;
        let (top, next) = Index::parse(d, next)?;
        let (_strings, next) = Index::parse(d, next)?;
        let (global, _) = Index::parse(d, next)?;
        let top = dict(top.get(d, 0)?);
        let charstrings = Index::parse(d, at + *top.get(&17)?.first()? as usize)?.0;
        if top.get(&1206).and_then(|v| v.first()).is_some_and(|t| *t != 2.0) {
            return None;
        }
        let (local, fd_select) = match (top.get(&1236), top.get(&1237)) {
            (Some(fda), Some(fds)) => {
                let (fd_array, _) = Index::parse(d, at + *fda.first()? as usize)?;
                let local = (0..fd_array.count).map(|i| private_subrs(d, at, fd_array.get(d, i).map(dict).as_ref().and_then(|f| f.get(&18)))).collect();
                (local, Some(at + *fds.first()? as usize))
            }
            _ => (vec![private_subrs(d, at, top.get(&18))], None),
        };
        Some(Cff { charstrings, global, local, fd_select })
    }

    /// The Font DICT of glyph `g` in a CID-keyed font.
    fn fd_of(&self, d: &[u8], g: u16) -> usize {
        let Some(at) = self.fd_select else { return 0 };
        let run = || -> Option<usize> {
            match u8_at(d, at)? {
                0 => u8_at(d, at + 1 + g as usize).map(|v| v as usize),
                3 => {
                    let n = u16_at(d, at + 1)? as usize;
                    for i in 0..n {
                        let r = at + 3 + 3 * i;
                        let (first, next) = (u16_at(d, r)?, u16_at(d, r + 3)?);
                        if g >= first && g < next {
                            return u8_at(d, r + 2).map(|v| v as usize);
                        }
                    }
                    None
                }
                _ => None,
            }
        };
        run().unwrap_or(0)
    }

    fn outline(&self, d: &[u8], g: u16, out: &mut Vec<Seg>) -> Option<()> {
        let code = self.charstrings.get(d, g as usize)?;
        let local = self.local.get(self.fd_of(d, g)).copied().unwrap_or_default();
        let mut cs = CharString { d, global: self.global, local, stack: Vec::with_capacity(48), x: 0.0, y: 0.0, stems: 0, width_done: false, open: false, out };
        cs.run(code, 0)?;
        if cs.open {
            cs.out.push(Seg::Close);
        }
        Some(())
    }
}

/// A Type 2 charstring being run.
struct CharString<'a, 'o> {
    d: &'a [u8],
    global: Index,
    local: Index,
    stack: Vec<f32>,
    x: f32,
    y: f32,
    stems: usize,
    width_done: bool,
    open: bool,
    out: &'o mut Vec<Seg>,
}

impl CharString<'_, '_> {
    /// The width that may lead the arguments of the first stack-clearing operator: dropped when
    /// there is one more argument than the operator takes (`odd`) .
    fn drop_width(&mut self, extra: bool) {
        if !self.width_done {
            self.width_done = true;
            if extra && !self.stack.is_empty() {
                self.stack.remove(0);
            }
        }
    }

    fn move_to(&mut self, dx: f32, dy: f32) {
        if self.open {
            self.out.push(Seg::Close);
        }
        self.x += dx;
        self.y += dy;
        self.out.push(Seg::Move([self.x, self.y]));
        self.open = true;
    }

    fn line_to(&mut self, dx: f32, dy: f32) {
        self.x += dx;
        self.y += dy;
        self.out.push(Seg::Line([self.x, self.y]));
    }

    fn curve_to(&mut self, d: [f32; 6]) {
        let a = [self.x + d[0], self.y + d[1]];
        let b = [a[0] + d[2], a[1] + d[3]];
        let c = [b[0] + d[4], b[1] + d[5]];
        self.x = c[0];
        self.y = c[1];
        self.out.push(Seg::Cubic(a, b, c));
    }

    /// Runs `code`; `Some(true)` when the glyph ended.
    fn run(&mut self, code: &[u8], depth: u32) -> Option<bool> {
        if depth > 10 {
            return None;
        }
        let mut i = 0;
        while i < code.len() {
            let b = code[i];
            i += 1;
            match b {
                32..=246 => self.stack.push(b as f32 - 139.0),
                247..=250 => {
                    self.stack.push((b as f32 - 247.0) * 256.0 + *code.get(i)? as f32 + 108.0);
                    i += 1;
                }
                251..=254 => {
                    self.stack.push(-(b as f32 - 251.0) * 256.0 - *code.get(i)? as f32 - 108.0);
                    i += 1;
                }
                28 => {
                    self.stack.push(i16_at(code, i)? as f32);
                    i += 2;
                }
                255 => {
                    self.stack.push(u32_at(code, i)? as i32 as f32 / 65536.0);
                    i += 4;
                }
                // Hints: only counted, for the masks' length.
                1 | 3 | 18 | 23 => {
                    let odd = self.stack.len() % 2 == 1;
                    self.drop_width(odd);
                    self.stems += self.stack.len() / 2;
                    self.stack.clear();
                }
                19 | 20 => {
                    let odd = self.stack.len() % 2 == 1;
                    self.drop_width(odd);
                    self.stems += self.stack.len() / 2;
                    self.stack.clear();
                    i += self.stems.div_ceil(8);
                }
                21 => {
                    let extra = self.stack.len() > 2;
                    self.drop_width(extra);
                    let (dx, dy) = (*self.stack.first()?, *self.stack.get(1)?);
                    self.move_to(dx, dy);
                    self.stack.clear();
                }
                22 | 4 => {
                    let extra = self.stack.len() > 1;
                    self.drop_width(extra);
                    let v = *self.stack.first()?;
                    if b == 22 { self.move_to(v, 0.0) } else { self.move_to(0.0, v) }
                    self.stack.clear();
                }
                5 => {
                    let s = std::mem::take(&mut self.stack);
                    for p in s.chunks_exact(2) {
                        self.line_to(p[0], p[1]);
                    }
                }
                6 | 7 => {
                    let s = std::mem::take(&mut self.stack);
                    for (k, v) in s.iter().enumerate() {
                        if (k % 2 == 0) == (b == 6) { self.line_to(*v, 0.0) } else { self.line_to(0.0, *v) }
                    }
                }
                8 => {
                    let s = std::mem::take(&mut self.stack);
                    for c in s.chunks_exact(6) {
                        self.curve_to([c[0], c[1], c[2], c[3], c[4], c[5]]);
                    }
                }
                24 => {
                    let s = std::mem::take(&mut self.stack);
                    let curves = s.len().saturating_sub(2) / 6;
                    for c in s.chunks_exact(6).take(curves) {
                        self.curve_to([c[0], c[1], c[2], c[3], c[4], c[5]]);
                    }
                    if let [dx, dy] = s[curves * 6..] {
                        self.line_to(dx, dy);
                    }
                }
                25 => {
                    let s = std::mem::take(&mut self.stack);
                    let lines = s.len().saturating_sub(6) / 2;
                    for p in s.chunks_exact(2).take(lines) {
                        self.line_to(p[0], p[1]);
                    }
                    if let Ok(c) = <[f32; 6]>::try_from(&s[lines * 2..]) {
                        self.curve_to(c);
                    }
                }
                26 | 27 => {
                    let s = std::mem::take(&mut self.stack);
                    let (mut first, rest) = if s.len() % 4 == 1 { (s[0], &s[1..]) } else { (0.0, &s[..]) };
                    for c in rest.chunks_exact(4) {
                        if b == 26 {
                            self.curve_to([first, c[0], c[1], c[2], 0.0, c[3]]);
                        } else {
                            self.curve_to([c[0], first, c[1], c[2], c[3], 0.0]);
                        }
                        first = 0.0;
                    }
                }
                30 | 31 => {
                    let s = std::mem::take(&mut self.stack);
                    let mut horizontal = b == 31;
                    let mut k = 0;
                    while k + 4 <= s.len() {
                        let last = if s.len() - k == 5 { s[k + 4] } else { 0.0 };
                        if horizontal {
                            self.curve_to([s[k], 0.0, s[k + 1], s[k + 2], last, s[k + 3]]);
                        } else {
                            self.curve_to([0.0, s[k], s[k + 1], s[k + 2], s[k + 3], last]);
                        }
                        horizontal = !horizontal;
                        k += 4;
                    }
                }
                10 | 29 => {
                    let n = self.stack.pop()? as i32;
                    let subrs = if b == 10 { self.local } else { self.global };
                    let sub = subrs.get(self.d, usize::try_from(n + subrs.bias()).ok()?)?;
                    if self.run(sub, depth + 1)? {
                        return Some(true);
                    }
                }
                11 => return Some(false),
                14 => {
                    let extra = self.stack.len() == 1 || self.stack.len() == 5;
                    self.drop_width(extra);
                    self.stack.clear();
                    return Some(true);
                }
                12 => {
                    let op = *code.get(i)?;
                    i += 1;
                    let s = std::mem::take(&mut self.stack);
                    match (op, s.len()) {
                        (35, 13) => {
                            self.curve_to([s[0], s[1], s[2], s[3], s[4], s[5]]);
                            self.curve_to([s[6], s[7], s[8], s[9], s[10], s[11]]);
                        }
                        (34, 7) => {
                            self.curve_to([s[0], 0.0, s[1], s[2], s[3], 0.0]);
                            self.curve_to([s[4], 0.0, s[5], -s[2], s[6], 0.0]);
                        }
                        (36, 9) => {
                            self.curve_to([s[0], s[1], s[2], s[3], s[4], 0.0]);
                            self.curve_to([s[5], 0.0, s[6], s[7], s[8], -(s[1] + s[3] + s[7])]);
                        }
                        (37, 11) => {
                            let dx = s[0] + s[2] + s[4] + s[6] + s[8];
                            let dy = s[1] + s[3] + s[5] + s[7] + s[9];
                            let (x6, y6) = if dx.abs() > dy.abs() { (s[10], -dy) } else { (-dx, s[10]) };
                            self.curve_to([s[0], s[1], s[2], s[3], s[4], s[5]]);
                            self.curve_to([s[6], s[7], s[8], s[9], x6, y6]);
                        }
                        _ => {}
                    }
                }
                _ => self.stack.clear(),
            }
            if self.stack.len() > 96 {
                return None;
            }
        }
        Some(false)
    }
}

// ---------------------------------------------------------------------------------------------
// The fonts of the computer

/// A face of a family, as found on disk.
#[derive(Clone, Debug, PartialEq)]
pub struct FontFile {
    pub path: PathBuf,
    pub index: u32,
    pub info: FaceInfo,
}

/// A family and its faces (weights and styles).
#[derive(Clone, Debug, PartialEq)]
pub struct Family {
    pub name: String,
    pub faces: Vec<FontFile>,
}

/// The folders where fonts are installed.
fn font_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    let env = |k: &str| std::env::var_os(k).map(PathBuf::from);
    if cfg!(windows) {
        if let Some(w) = env("WINDIR").or_else(|| env("SystemRoot")) {
            dirs.push(w.join("Fonts"));
        }
        if let Some(l) = env("LOCALAPPDATA") {
            dirs.push(l.join("Microsoft").join("Windows").join("Fonts"));
        }
    } else {
        dirs.extend(["/usr/share/fonts", "/usr/local/share/fonts", "/System/Library/Fonts", "/Library/Fonts"].map(PathBuf::from));
        if let Some(h) = env("HOME") {
            dirs.extend([h.join(".local/share/fonts"), h.join(".fonts"), h.join("Library/Fonts")]);
        }
    }
    dirs
}

fn font_files(dir: &Path, depth: u32, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    for e in entries.flatten() {
        let p = e.path();
        if p.is_dir() {
            if depth < 4 {
                font_files(&p, depth + 1, out);
            }
        } else if p.extension().and_then(|x| x.to_str()).is_some_and(|x| ["ttf", "otf", "ttc", "otc"].contains(&x.to_ascii_lowercase().as_str())) {
            out.push(p);
        }
    }
}

/// `len` bytes at `at` of an open file.
fn read_at(f: &mut std::fs::File, at: u64, len: usize) -> Option<Vec<u8>> {
    f.seek(SeekFrom::Start(at)).ok()?;
    let mut buf = vec![0; len];
    f.read_exact(&mut buf).ok()?;
    Some(buf)
}

/// The faces of a font file, from its headers only: those that can be drawn (TrueType or CFF
/// outlines, a character map).
fn scan_file(path: &Path) -> Vec<FontFile> {
    let Ok(mut f) = std::fs::File::open(path) else { return Vec::new() };
    let Some(head) = read_at(&mut f, 0, 12) else { return Vec::new() };
    let starts: Vec<u64> = if tag_at(&head, 0) == Some(*b"ttcf") {
        let n = u32_at(&head, 8).unwrap_or(0).min(64) as usize;
        read_at(&mut f, 12, 4 * n).map(|b| (0..n).filter_map(|i| u32_at(&b, 4 * i).map(u64::from)).collect()).unwrap_or_default()
    } else {
        vec![0]
    };
    let mut out = Vec::new();
    for (index, start) in starts.into_iter().enumerate() {
        let Some(h) = read_at(&mut f, start, 12) else { continue };
        let n = u16_at(&h, 4).unwrap_or(0) as usize;
        let Some(dir) = read_at(&mut f, start + 12, 16 * n) else { continue };
        let table = |tag: &[u8; 4]| (0..n).find(|i| tag_at(&dir, 16 * i) == Some(*tag)).and_then(|i| Some((u32_at(&dir, 16 * i + 8)? as u64, u32_at(&dir, 16 * i + 12)? as usize)));
        let drawable = (table(b"glyf").is_some() || table(b"CFF ").is_some()) && table(b"cmap").is_some() && table(b"hmtx").is_some();
        let Some((name_at, name_len)) = table(b"name").filter(|_| drawable) else { continue };
        let Some(name) = read_at(&mut f, name_at, name_len.min(1 << 20)) else { continue };
        let os2 = table(b"OS/2").and_then(|(o, l)| read_at(&mut f, o, l.min(100)));
        let head = table(b"head").and_then(|(o, l)| read_at(&mut f, o, l.min(54)));
        if let Some(info) = face_info(&name, os2.as_deref(), head.as_deref()) {
            if !info.family.starts_with('.') {
                out.push(FontFile { path: path.to_owned(), index: index as u32, info });
            }
        }
    }
    out
}

/// The families of font files, sorted by name.
fn gathered(files: &[PathBuf]) -> Vec<Family> {
    let mut by_name: HashMap<String, Family> = HashMap::new();
    for face in files.iter().flat_map(|p| scan_file(p)) {
        let key = face.info.family.to_lowercase();
        let fam = by_name.entry(key).or_insert_with(|| Family { name: face.info.family.clone(), faces: Vec::new() });
        if !fam.faces.iter().any(|f| f.info.weight == face.info.weight && f.info.italic == face.info.italic && f.info.style == face.info.style) {
            fam.faces.push(face);
        }
    }
    let mut out: Vec<Family> = by_name.into_values().collect();
    for f in &mut out {
        f.faces.sort_by_key(|a| (a.info.italic, a.info.weight));
    }
    out.sort_by_key(|f| f.name.to_lowercase());
    out
}

/// The font families of the computer (read once).
fn installed() -> &'static [Family] {
    static FAMILIES: OnceLock<Vec<Family>> = OnceLock::new();
    FAMILIES.get_or_init(|| {
        let mut files = Vec::new();
        for d in font_dirs() {
            font_files(&d, 0, &mut files);
        }
        gathered(&files)
    })
}

/// The folder of fonts beside a project.
pub const FOLDER: &str = "Fonts";

/// The fonts that came with projects.
struct Brought {
    /// The folders already read.
    read: Vec<PathBuf>,
    /// The families of the computer and theirs; `None`: only those of the computer.
    all: Option<&'static [Family]>,
}
static BROUGHT: RwLock<Brought> = RwLock::new(Brought { read: Vec::new(), all: None });
static EDITION: AtomicU64 = AtomicU64::new(0);

/// The fonts in the folder [`FOLDER`] of `project` can be used from now on, and until the program
/// closes: a film may still be exported when another project opens. An installed family stays as it is
/// on this computer.
pub fn come_with(project: &Path) {
    let dir = project.join(FOLDER);
    if !dir.is_dir() {
        return;
    }
    let mut brought = BROUGHT.write().unwrap_or_else(PoisonError::into_inner);
    if brought.read.contains(&dir) {
        return;
    }
    let mut files = Vec::new();
    font_files(&dir, 3, &mut files);
    brought.read.push(dir);
    let known = brought.all.unwrap_or_else(installed);
    let new: Vec<Family> = gathered(&files).into_iter().filter(|f| !known.iter().any(|k| k.name.eq_ignore_ascii_case(&f.name))).collect();
    if !new.is_empty() {
        let mut all = [known, &new].concat();
        all.sort_by_key(|f| f.name.to_lowercase());
        // Families are lent for as long as the program runs.
        brought.all = Some(all.leak());
        EDITION.fetch_add(1, Ordering::Relaxed);
    }
}

/// Changes when other fonts can be used: the titles already drawn may not be right any more.
pub fn edition() -> u64 {
    EDITION.load(Ordering::Relaxed)
}

/// The font families that can be used, sorted by name: those of the computer, and those that came
/// with a project ([`come_with`]).
pub fn families() -> &'static [Family] {
    let brought = BROUGHT.read().unwrap_or_else(PoisonError::into_inner).all;
    brought.unwrap_or_else(installed)
}

/// The family called `name` (case ignored).
pub fn family(name: &str) -> Option<&'static Family> {
    families().iter().find(|f| f.name.eq_ignore_ascii_case(name))
}

/// The family titles use when none is chosen, or when the chosen one is not installed.
pub fn default_family() -> Option<&'static Family> {
    ["Segoe UI", "Arial", "Helvetica Neue", "Helvetica", "DejaVu Sans", "Noto Sans", "Liberation Sans"].iter().find_map(|n| family(n)).or_else(|| families().first())
}

/// The face of `fam` nearest to `weight` and `italic`.
pub fn nearest(fam: &Family, weight: u16, italic: bool) -> Option<&FontFile> {
    fam.faces.iter().min_by_key(|f| {
        let w = f.info.weight as i32 - weight as i32;
        // As CSS: past the regular weights, prefer heavier faces for heavier asks.
        let side = if (weight >= 500 && w < 0) || (weight < 400 && w > 0) { 50 } else { 0 };
        (f.info.italic != italic) as i32 * 10_000 + w.abs() + side
    })
}

/// A face read from its file (kept for the next titles).
pub fn load(file: &FontFile) -> Option<Arc<Face>> {
    type Faces = Mutex<HashMap<(PathBuf, u32), Option<Arc<Face>>>>;
    static FACES: OnceLock<Faces> = OnceLock::new();
    static FILES: OnceLock<Mutex<HashMap<PathBuf, Arc<Vec<u8>>>>> = OnceLock::new();
    let key = (file.path.clone(), file.index);
    let faces = FACES.get_or_init(Default::default);
    if let Some(f) = faces.lock().ok()?.get(&key) {
        return f.clone();
    }
    let data = {
        let mut files = FILES.get_or_init(Default::default).lock().ok()?;
        match files.get(&file.path) {
            Some(d) => d.clone(),
            None => {
                let d = Arc::new(std::fs::read(&file.path).ok()?);
                files.insert(file.path.clone(), d.clone());
                d
            }
        }
    };
    let face = Face::parse(data, file.index).map(Arc::new);
    faces.lock().ok()?.insert(key, face.clone());
    face
}

/// The face of family `name` nearest to `weight` and `italic` (the default family's when `name`
/// is not installed).
pub fn face(name: &str, weight: u16, italic: bool) -> Option<Arc<Face>> {
    let fam = family(name).or_else(default_family)?;
    load(nearest(fam, weight, italic)?)
}

/// The faces that draw what the chosen one lacks, in the order the interface language prefers
/// for the characters shared by Chinese, Japanese and Korean.
pub fn fallbacks() -> &'static [Arc<Face>] {
    static FALLBACKS: OnceLock<Vec<Arc<Face>>> = OnceLock::new();
    FALLBACKS.get_or_init(|| {
        use rveg_core::i18n::{Lang, language};
        let cjk: &[&str] = match language() {
            Lang::Ja => &["Yu Gothic", "Meiryo", "MS Gothic", "Noto Sans CJK JP", "Microsoft YaHei", "Malgun Gothic"],
            Lang::Ko => &["Malgun Gothic", "Noto Sans CJK KR", "Microsoft YaHei", "Yu Gothic"],
            _ => &["Microsoft YaHei", "SimSun", "Noto Sans CJK SC", "Yu Gothic", "Meiryo", "Malgun Gothic"],
        };
        let names = ["Segoe UI", "Arial", "Segoe UI Symbol", "Segoe UI Historic", "Nirmala UI", "Ebrima", "Gadugi", "Leelawadee UI", "Javanese Text", "Myanmar Text", "Mongolian Baiti", "Microsoft Himalaya", "Microsoft Yi Baiti", "Sylfaen"]
            .iter()
            .chain(cjk)
            .chain(&["Segoe UI Emoji", "DejaVu Sans", "Noto Sans", "Noto Sans Symbols", "Noto Sans Symbols2", "Arial Unicode MS"]);
        let mut out: Vec<Arc<Face>> = Vec::new();
        for n in names {
            if let Some(f) = family(n).and_then(|fam| nearest(fam, 400, false)).and_then(load) {
                if !out.iter().any(|o| Arc::ptr_eq(o, &f)) {
                    out.push(f);
                }
            }
        }
        out
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn system_face(name: &str, weight: u16, italic: bool) -> Option<Arc<Face>> {
        let fam = family(name)?;
        load(nearest(fam, weight, italic)?)
    }

    /// Its points, the curves' control points included.
    fn points(segs: &[Seg]) -> Vec<[f32; 2]> {
        segs.iter()
            .flat_map(|s| match *s {
                Seg::Move(p) | Seg::Line(p) => vec![p],
                Seg::Quad(a, b) => vec![a, b],
                Seg::Cubic(a, b, c) => vec![a, b, c],
                Seg::Close => vec![],
            })
            .collect()
    }

    #[test]
    fn a_truetype_face_gives_its_glyphs_advances_and_kerning() {
        let Some(arial) = system_face("Arial", 400, false) else { return };
        assert_eq!(arial.info.family, "Arial");
        assert_eq!(arial.units_per_em, 2048.0);
        let (a, v, o) = (arial.glyph('A').unwrap(), arial.glyph('V').unwrap(), arial.glyph('o').unwrap());
        assert!(arial.glyph('\u{10FFFF}').is_none());
        // "A" is as wide as two thirds of an em, more or less; "AV" closer than "Ao".
        assert!((1200.0..1500.0).contains(&arial.advance(a)));
        assert!(arial.kerning(a, v) < 0.0, "A and V move closer");
        assert!(arial.kerning(a, v) < arial.kerning(a, o));
        // Its outline: closed contours within the em, a hole in the "A".
        let segs = arial.outline(a);
        assert_eq!(segs.iter().filter(|s| matches!(s, Seg::Move(_))).count(), 2);
        assert_eq!(segs.iter().filter(|s| matches!(s, Seg::Close)).count(), 2);
        assert!(points(&segs).iter().all(|p| (-10.0..1500.0).contains(&p[0]) && (-10.0..1500.0).contains(&p[1])));
        // An accented letter is a composite: the letter and its accent.
        let e = arial.outline(arial.glyph('é').unwrap());
        assert!(e.iter().filter(|s| matches!(s, Seg::Move(_))).count() >= 3);
        assert!(points(&e).iter().any(|p| p[1] > 1100.0), "the accent above the letter");
    }

    #[test]
    fn bold_and_italic_faces_of_a_family_are_found() {
        let Some(fam) = family("Arial") else { return };
        let bold = nearest(fam, 700, false).unwrap();
        assert_eq!((bold.info.weight, bold.info.italic), (700, false));
        let italic = nearest(fam, 400, true).unwrap();
        assert!(italic.info.italic && italic.info.weight == 400);
        // A weight it does not have: the nearest one.
        assert_eq!(nearest(fam, 900, false).unwrap().info.weight, 900.min(fam.faces.iter().filter(|f| !f.info.italic).map(|f| f.info.weight).max().unwrap()));
        // An unknown family: the default one.
        assert!(face("No such family", 400, false).is_some());
        assert!(families().windows(2).all(|w| w[0].name.to_lowercase() <= w[1].name.to_lowercase()));
    }

    #[test]
    fn an_opentype_cff_face_and_a_collection_are_read() {
        // A CFF face, if the computer has one.
        let cff = families().iter().flat_map(|f| &f.faces).find(|f| {
            let Ok(mut file) = std::fs::File::open(&f.path) else { return false };
            read_at(&mut file, 0, 4).is_some_and(|t| t == b"OTTO")
        });
        if let Some(file) = cff {
            let face = load(file).expect("the CFF face");
            let g = face.glyph('a').or_else(|| face.glyph('A')).expect("a letter");
            let segs = face.outline(g);
            assert!(segs.iter().any(|s| matches!(s, Seg::Cubic(..))), "{}: cubic curves", file.info.family);
            assert!(segs.iter().filter(|s| matches!(s, Seg::Move(_))).count() == segs.iter().filter(|s| matches!(s, Seg::Close)).count());
        }
        // A face of a collection.
        if let Some(file) = families().iter().flat_map(|f| &f.faces).find(|f| f.index > 0) {
            let face = load(file).expect("a face of a collection");
            assert!(face.num_glyphs > 0);
        }
    }

    #[test]
    fn a_font_can_come_with_a_project() {
        // One of the computer, under another name: "Arial" becomes "Arjal" in its tables.
        let Some(file) = family("Arial").and_then(|f| nearest(f, 400, false)) else { return };
        let mut data = std::fs::read(&file.path).unwrap();
        for (old, new) in [(b"Arial".to_vec(), b"Arjal".to_vec()), ("Arial".encode_utf16().flat_map(u16::to_be_bytes).collect(), "Arjal".encode_utf16().flat_map(u16::to_be_bytes).collect())] {
            let at: Vec<usize> = data.windows(old.len()).enumerate().filter(|(_, w)| *w == old).map(|(i, _)| i).collect();
            at.into_iter().for_each(|i| data[i..i + new.len()].copy_from_slice(&new));
        }
        let dir = std::env::temp_dir().join(format!("rustyveg-fonts-{}", std::process::id()));
        std::fs::create_dir_all(dir.join(FOLDER)).unwrap();
        std::fs::write(dir.join(FOLDER).join("arjal.ttf"), data).unwrap();
        let (before, count) = (edition(), families().len());
        assert!(family("Arjal").is_none());
        come_with(&dir.join("nowhere"));
        assert_eq!(edition(), before);
        come_with(&dir);
        assert!(family("Arjal").is_some_and(|f| f.faces.len() == 1) && face("arjal", 400, false).is_some());
        assert_eq!((families().len(), edition()), (count + 1, before + 1));
        // Read once; what was there is still there.
        come_with(&dir);
        assert_eq!((families().len(), edition(), family("Arial").is_some()), (count + 1, before + 1, true));
        assert!(families().windows(2).all(|w| w[0].name.to_lowercase() <= w[1].name.to_lowercase()));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn missing_characters_come_from_other_fonts() {
        if families().is_empty() {
            return;
        }
        let all = fallbacks();
        for c in ['A', 'Ж'] {
            assert!(all.iter().any(|f| f.glyph(c).is_some()), "{c}");
        }
        if ["Microsoft YaHei", "Yu Gothic", "Malgun Gothic", "SimSun"].iter().any(|n| family(n).is_some()) {
            assert!(all.iter().any(|f| f.glyph('漢').is_some()), "a Chinese character");
        }
    }
}
