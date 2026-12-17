//! Suivi de mouvement des fenêtres de correction (étape 5, § 4.6 point 4).
//!
//! Une fenêtre posée sur un visage ou un objet le suit d'image en image :
//! - des coins (Shi-Tomasi) sont choisis à l'intérieur de la fenêtre ;
//! - chacun est retrouvé dans l'image suivante par Lucas-Kanade pyramidal, puis vérifié en
//!   repartant en arrière : un point qui ne revient pas à sa place est écarté ;
//! - le mouvement d'ensemble (la position, et au choix la taille et la rotation) est estimé par
//!   RANSAC, puis affiné par moindres carrés sur les points qui s'accordent ;
//! - les mouvements d'une image à l'autre s'enchaînent.
//!
//! Le suivi lit la luminance de la source réduite à [`WORK`] pixels de côté. Une image coûte
//! quelques millisecondes en plus de son décodage.

use rveg_core::Lerp;
use serde::{Deserialize, Serialize};

use crate::Frame;
use crate::secondary::{Window, WindowKind, WindowShape};

/// Côté maximal de l'image analysée.
pub const WORK: u32 = 960;
/// Demi-largeur de la fenêtre de Lucas-Kanade (15 × 15 pixels).
const HALF: i32 = 7;
/// Niveaux de la pyramide au-dessus de l'image (chacun deux fois plus petit).
const LEVELS: usize = 3;
/// Nombre maximal de points suivis.
const MAX_POINTS: usize = 160;
/// Écart maximal (pixels) d'un point avec le mouvement d'ensemble.
const INLIER: f32 = 1.5;
/// Écart maximal (pixels) d'un aller-retour.
const ROUND_TRIP: f32 = 1.0;
/// En dessous de ce nombre de points qui s'accordent, le suivi est perdu.
const MIN_INLIERS: usize = 5;

// ---------------------------------------------------------------------------------------------
// Mouvement

/// Mouvement d'une fenêtre : une similitude `p' = échelle · rotation · p + (x, y)`, dans le
/// repère des fenêtres (hauteurs d'image, depuis le centre, y vers le bas).
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(from = "[f32; 4]", into = "[f32; 4]")]
pub struct Motion {
    pub x: f32,
    pub y: f32,
    pub scale: f32,
    /// Degrés, sens horaire, comme l'angle des fenêtres.
    pub angle: f32,
}

impl From<[f32; 4]> for Motion {
    fn from(a: [f32; 4]) -> Motion {
        Motion { x: a[0], y: a[1], scale: a[2], angle: a[3] }
    }
}

impl From<Motion> for [f32; 4] {
    fn from(m: Motion) -> [f32; 4] {
        [m.x, m.y, m.scale, m.angle]
    }
}

impl Default for Motion {
    fn default() -> Motion {
        Motion::IDENTITY
    }
}

impl Lerp for Motion {
    fn lerp(a: Motion, b: Motion, t: f64) -> Motion {
        let t = t as f32;
        let l = |x: f32, y: f32| x + (y - x) * t;
        Motion { x: l(a.x, b.x), y: l(a.y, b.y), scale: l(a.scale, b.scale), angle: l(a.angle, b.angle) }
    }
}

impl Motion {
    pub const IDENTITY: Motion = Motion { x: 0.0, y: 0.0, scale: 1.0, angle: 0.0 };

    fn linear(&self) -> (f32, f32) {
        let (sin, cos) = self.angle.to_radians().sin_cos();
        (self.scale * cos, self.scale * sin)
    }

    pub fn apply(&self, p: [f32; 2]) -> [f32; 2] {
        let (a, b) = self.linear();
        [a * p[0] - b * p[1] + self.x, b * p[0] + a * p[1] + self.y]
    }

    /// Ce mouvement, puis `next`.
    pub fn then(&self, next: &Motion) -> Motion {
        let t = next.apply([self.x, self.y]);
        Motion { x: t[0], y: t[1], scale: self.scale * next.scale, angle: self.angle + next.angle }
    }

    pub fn inverse(&self) -> Motion {
        let linear = Motion { x: 0.0, y: 0.0, scale: 1.0 / self.scale.max(1e-6), angle: -self.angle };
        let t = linear.apply([self.x, self.y]);
        Motion { x: -t[0], y: -t[1], ..linear }
    }

    /// Place d'une fenêtre emportée par ce mouvement (sa douceur suit sa taille).
    pub fn shape(&self, s: &WindowShape) -> WindowShape {
        let c = self.apply([s.x, s.y]);
        WindowShape { x: c[0], y: c[1], width: s.width * self.scale, height: s.height * self.scale, angle: s.angle + self.angle, soft: s.soft * self.scale }
    }

    /// Le même mouvement exprimé en pixels d'une image `w` × `h` (centre du pixel `i` en `i`).
    #[cfg(test)]
    fn window_to_pixels(self, w: usize, h: usize) -> Motion {
        let (c, k) = (center(w, h), h as f32);
        let linear = Motion { x: 0.0, y: 0.0, ..self };
        let r = linear.apply(c);
        Motion { x: self.x * k + c[0] - r[0], y: self.y * k + c[1] - r[1], ..self }
    }

    /// Mouvement en pixels → repère des fenêtres.
    fn pixels_to_window(self, w: usize, h: usize) -> Motion {
        let (c, k) = (center(w, h), h as f32);
        let p = self.apply(c);
        Motion { x: (p[0] - c[0]) / k, y: (p[1] - c[1]) / k, ..self }
    }
}

/// Centre de l'image en coordonnées de pixels.
fn center(w: usize, h: usize) -> [f32; 2] {
    [w as f32 * 0.5 - 0.5, h as f32 * 0.5 - 0.5]
}

// ---------------------------------------------------------------------------------------------
// Images

/// Image en niveaux de gris (luminance).
#[derive(Clone, Debug)]
pub struct Gray {
    pub width: usize,
    pub height: usize,
    pub data: Vec<f32>,
}

impl Gray {
    pub fn from_frame(f: &Frame) -> Gray {
        let (w, h) = f.size();
        Gray { width: w as usize, height: h as usize, data: f.pixels().iter().map(|p| p.luma()).collect() }
    }

    /// Réduite de moitié (moyenne de 2 × 2).
    fn half(&self) -> Gray {
        let (w, h) = (self.width / 2, self.height / 2);
        let mut data = Vec::with_capacity(w * h);
        for y in 0..h {
            let row = 2 * y * self.width;
            for x in 0..w {
                let i = row + 2 * x;
                data.push(0.25 * (self.data[i] + self.data[i + 1] + self.data[i + self.width] + self.data[i + self.width + 1]));
            }
        }
        Gray { width: w, height: h, data }
    }

    fn at(&self, x: i32, y: i32) -> f32 {
        let x = x.clamp(0, self.width as i32 - 1) as usize;
        let y = y.clamp(0, self.height as i32 - 1) as usize;
        self.data[y * self.width + x]
    }
}

/// Valeur interpolée (bilinéaire, bords prolongés) d'une carte `w` × `h`.
fn sample(map: &[f32], w: usize, h: usize, x: f32, y: f32) -> f32 {
    let x = x.clamp(0.0, (w - 1) as f32);
    let y = y.clamp(0.0, (h - 1) as f32);
    let (x0, y0) = (x.floor() as usize, y.floor() as usize);
    let (x1, y1) = ((x0 + 1).min(w - 1), (y0 + 1).min(h - 1));
    let (fx, fy) = (x - x0 as f32, y - y0 as f32);
    let top = map[y0 * w + x0] * (1.0 - fx) + map[y0 * w + x1] * fx;
    let bottom = map[y1 * w + x0] * (1.0 - fx) + map[y1 * w + x1] * fx;
    top * (1.0 - fy) + bottom * fy
}

/// Un niveau de la pyramide et ses dérivées (Scharr).
struct Level {
    img: Gray,
    gx: Vec<f32>,
    gy: Vec<f32>,
}

impl Level {
    fn new(img: Gray) -> Level {
        let (w, h) = (img.width, img.height);
        let mut gx = vec![0.0; w * h];
        let mut gy = vec![0.0; w * h];
        for y in 0..h as i32 {
            for x in 0..w as i32 {
                let p = |dx: i32, dy: i32| img.at(x + dx, y + dy);
                let i = y as usize * w + x as usize;
                gx[i] = (3.0 * (p(1, -1) - p(-1, -1)) + 10.0 * (p(1, 0) - p(-1, 0)) + 3.0 * (p(1, 1) - p(-1, 1))) / 32.0;
                gy[i] = (3.0 * (p(-1, 1) - p(-1, -1)) + 10.0 * (p(0, 1) - p(0, -1)) + 3.0 * (p(1, 1) - p(1, -1))) / 32.0;
            }
        }
        Level { img, gx, gy }
    }
}

/// Pyramide d'une image : l'image, puis des réductions de moitié.
pub struct Pyramid {
    levels: Vec<Level>,
}

impl Pyramid {
    pub fn new(base: Gray) -> Pyramid {
        let mut levels = Vec::new();
        let mut img = base;
        loop {
            let next = (levels.len() < LEVELS && img.width.min(img.height) >= 64).then(|| img.half());
            levels.push(Level::new(img));
            match next {
                Some(n) => img = n,
                None => break,
            }
        }
        Pyramid { levels }
    }

    pub fn size(&self) -> (usize, usize) {
        (self.levels[0].img.width, self.levels[0].img.height)
    }
}

// ---------------------------------------------------------------------------------------------
// Points

/// Coins de Shi-Tomasi du rectangle `bbox` (x0, y0, x1, y1 compris) où `inside` est vrai, les
/// plus marqués d'abord, espacés d'au moins `spacing` pixels.
fn corners(lv: &Level, inside: &dyn Fn(f32, f32) -> bool, bbox: [i32; 4], max: usize, spacing: f32) -> Vec<[f32; 2]> {
    let (w, h) = (lv.img.width as i32, lv.img.height as i32);
    const R: i32 = 2;
    let m = HALF + 2;
    let (x0, y0) = (bbox[0].max(m), bbox[1].max(m));
    let (x1, y1) = (bbox[2].min(w - 1 - m), bbox[3].min(h - 1 - m));
    if x1 - x0 < 4 || y1 - y0 < 4 {
        return Vec::new();
    }
    // Tenseur de structure sommé sur 5 × 5, par sommes séparables.
    let (bw, bh) = ((x1 - x0 + 1 + 2 * R) as usize, (y1 - y0 + 1 + 2 * R) as usize);
    let mut prod = vec![[0.0f32; 3]; bw * bh];
    for j in 0..bh {
        for i in 0..bw {
            let (x, y) = (x0 - R + i as i32, y0 - R + j as i32);
            let k = y as usize * w as usize + x as usize;
            let (a, b) = (lv.gx[k], lv.gy[k]);
            prod[j * bw + i] = [a * a, a * b, b * b];
        }
    }
    let n = (2 * R + 1) as usize;
    let mut rows = vec![[0.0f32; 3]; (bw - n + 1) * bh];
    let rw = bw - n + 1;
    for j in 0..bh {
        for i in 0..rw {
            let mut s = [0.0f32; 3];
            for d in 0..n {
                let p = prod[j * bw + i + d];
                (s[0], s[1], s[2]) = (s[0] + p[0], s[1] + p[1], s[2] + p[2]);
            }
            rows[j * rw + i] = s;
        }
    }
    let rh = bh - n + 1;
    let mut score = vec![0.0f32; rw * rh];
    let mut best = 0.0f32;
    for j in 0..rh {
        for i in 0..rw {
            let mut s = [0.0f32; 3];
            for d in 0..n {
                let p = rows[(j + d) * rw + i];
                (s[0], s[1], s[2]) = (s[0] + p[0], s[1] + p[1], s[2] + p[2]);
            }
            let (x, y) = ((x0 + i as i32) as f32, (y0 + j as i32) as f32);
            if !inside(x, y) {
                continue;
            }
            // Plus petite valeur propre.
            let l = 0.5 * (s[0] + s[2]) - (0.25 * (s[0] - s[2]).powi(2) + s[1] * s[1]).sqrt();
            score[j * rw + i] = l;
            best = best.max(l);
        }
    }
    let threshold = (best * 0.03).max(2e-5);
    let mut cand = Vec::new();
    for j in 1..rh.saturating_sub(1) {
        for i in 1..rw - 1 {
            let v = score[j * rw + i];
            if v < threshold {
                continue;
            }
            let local_max = [(-1i32, -1i32), (0, -1), (1, -1), (-1, 0), (1, 0), (-1, 1), (0, 1), (1, 1)]
                .iter()
                .all(|(dx, dy)| score[(j as i32 + dy) as usize * rw + (i as i32 + dx) as usize] <= v);
            if local_max {
                cand.push((v, [(x0 + i as i32) as f32, (y0 + j as i32) as f32]));
            }
        }
    }
    cand.sort_by(|a, b| b.0.total_cmp(&a.0));
    // Espacement : une grille de cases de `spacing` pixels.
    let cell = spacing.max(1.0);
    let (gw, gh) = (((x1 - x0) as f32 / cell) as usize + 1, ((y1 - y0) as f32 / cell) as usize + 1);
    let mut grid: Vec<Vec<[f32; 2]>> = vec![Vec::new(); gw * gh];
    let mut out = Vec::new();
    for (_, p) in cand {
        let (cx, cy) = (((p[0] - x0 as f32) / cell) as usize, ((p[1] - y0 as f32) / cell) as usize);
        let near = (cy.saturating_sub(1)..=(cy + 1).min(gh - 1)).any(|yy| {
            (cx.saturating_sub(1)..=(cx + 1).min(gw - 1)).any(|xx| grid[yy * gw + xx].iter().any(|q| (q[0] - p[0]).powi(2) + (q[1] - p[1]).powi(2) < spacing * spacing))
        });
        if near {
            continue;
        }
        grid[cy * gw + cx].push(p);
        out.push(p);
        if out.len() >= max {
            break;
        }
    }
    out
}

/// Position dans l'image suivante du point `p` de l'image précédente (Lucas-Kanade pyramidal),
/// en partant du déplacement supposé `guess`.
fn lucas_kanade(prev: &Pyramid, next: &Pyramid, p: [f32; 2], guess: [f32; 2]) -> Option<[f32; 2]> {
    let top = prev.levels.len().min(next.levels.len()) - 1;
    let side = (2 * HALF + 1) as usize;
    let mut tpl = vec![[0.0f32; 3]; side * side];
    let mut g = [guess[0] / (1 << top) as f32, guess[1] / (1 << top) as f32];
    let mut d = [0.0f32; 2];
    for l in (0..=top).rev() {
        let k = (1 << l) as f32;
        let (a, b) = (&prev.levels[l], &next.levels[l]);
        let (w, h) = (a.img.width, a.img.height);
        let c = [(p[0] + 0.5) / k - 0.5, (p[1] + 0.5) / k - 0.5];
        let (mut gxx, mut gxy, mut gyy) = (0.0f32, 0.0f32, 0.0f32);
        for (n, t) in tpl.iter_mut().enumerate() {
            let (dx, dy) = ((n % side) as i32 - HALF, (n / side) as i32 - HALF);
            let (x, y) = (c[0] + dx as f32, c[1] + dy as f32);
            let (ix, iy) = (sample(&a.gx, w, h, x, y), sample(&a.gy, w, h, x, y));
            *t = [sample(&a.img.data, w, h, x, y), ix, iy];
            gxx += ix * ix;
            gxy += ix * iy;
            gyy += iy * iy;
        }
        let det = gxx * gyy - gxy * gxy;
        if det < 1e-10 {
            return None;
        }
        let (bw, bh) = (b.img.width, b.img.height);
        let mut v = [0.0f32; 2];
        for _ in 0..24 {
            let (mut ex, mut ey) = (0.0f32, 0.0f32);
            for (n, t) in tpl.iter().enumerate() {
                let (dx, dy) = ((n % side) as i32 - HALF, (n / side) as i32 - HALF);
                let j = sample(&b.img.data, bw, bh, c[0] + dx as f32 + g[0] + v[0], c[1] + dy as f32 + g[1] + v[1]);
                let e = t[0] - j;
                ex += e * t[1];
                ey += e * t[2];
            }
            let eta = [(gyy * ex - gxy * ey) / det, (gxx * ey - gxy * ex) / det];
            v = [v[0] + eta[0], v[1] + eta[1]];
            if eta[0] * eta[0] + eta[1] * eta[1] < 1e-4 {
                break;
            }
            if v[0].abs() > 4.0 * HALF as f32 || v[1].abs() > 4.0 * HALF as f32 {
                return None;
            }
        }
        if l > 0 {
            g = [2.0 * (g[0] + v[0]), 2.0 * (g[1] + v[1])];
        } else {
            d = [g[0] + v[0], g[1] + v[1]];
        }
    }
    let (w, h) = prev.size();
    let q = [p[0] + d[0], p[1] + d[1]];
    let ok = q[0].is_finite() && q[1].is_finite() && q[0] >= 0.0 && q[1] >= 0.0 && q[0] <= (w - 1) as f32 && q[1] <= (h - 1) as f32;
    ok.then_some(q)
}

// ---------------------------------------------------------------------------------------------
// Mouvement d'ensemble

/// Ce que le suivi peut changer en plus de la position.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Allow {
    pub scale: bool,
    pub rotation: bool,
}

impl Default for Allow {
    fn default() -> Allow {
        Allow { scale: true, rotation: true }
    }
}

type Pair = ([f32; 2], [f32; 2]);

/// Similitude des moindres carrés qui envoie les premiers points des paires sur les seconds.
fn fit(pairs: &[Pair], allow: Allow) -> Option<Motion> {
    if pairs.is_empty() {
        return None;
    }
    let n = pairs.len() as f32;
    let (mut pc, mut qc) = ([0.0f32; 2], [0.0f32; 2]);
    for (p, q) in pairs {
        pc = [pc[0] + p[0] / n, pc[1] + p[1] / n];
        qc = [qc[0] + q[0] / n, qc[1] + q[1] / n];
    }
    let (mut dot, mut cross, mut norm) = (0.0f32, 0.0f32, 0.0f32);
    for (p, q) in pairs {
        let (a, b) = ([p[0] - pc[0], p[1] - pc[1]], [q[0] - qc[0], q[1] - qc[1]]);
        dot += a[0] * b[0] + a[1] * b[1];
        cross += a[0] * b[1] - a[1] * b[0];
        norm += a[0] * a[0] + a[1] * a[1];
    }
    let (scale, angle) = if norm < 1e-6 {
        (1.0, 0.0)
    } else {
        match (allow.scale, allow.rotation) {
            (true, true) => (dot.hypot(cross) / norm, cross.atan2(dot)),
            (false, true) => (1.0, cross.atan2(dot)),
            (true, false) => ((dot / norm).max(0.05), 0.0),
            (false, false) => (1.0, 0.0),
        }
    };
    let m = Motion { x: 0.0, y: 0.0, scale, angle: angle.to_degrees() };
    let r = m.apply(pc);
    Some(Motion { x: qc[0] - r[0], y: qc[1] - r[1], ..m })
}

fn residual(m: &Motion, (p, q): &Pair) -> f32 {
    let r = m.apply(*p);
    (r[0] - q[0]).hypot(r[1] - q[1])
}

/// Mouvement d'ensemble robuste (RANSAC puis moindres carrés) et nombre de points qui s'y
/// accordent.
fn robust_fit(pairs: &[Pair], allow: Allow) -> Option<(Motion, usize)> {
    let n = pairs.len();
    if n < 2 {
        return None;
    }
    let minimal = if allow.scale || allow.rotation { 2 } else { 1 };
    let inliers = |m: &Motion| pairs.iter().filter(|pq| residual(m, pq) < INLIER).count();
    // Tirages déterministes (xorshift) : le même suivi donne le même résultat.
    let mut seed = 0x9E37_79B9_7F4A_7C15u64 ^ n as u64;
    let mut rand = |k: usize| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        (seed % k as u64) as usize
    };
    let mut best: Option<(Motion, usize)> = None;
    for _ in 0..120 {
        let i = rand(n);
        let sample: Vec<Pair> = if minimal == 1 {
            vec![pairs[i]]
        } else {
            let j = rand(n);
            let (a, b) = (pairs[i].0, pairs[j].0);
            if i == j || (a[0] - b[0]).hypot(a[1] - b[1]) < 4.0 {
                continue;
            }
            vec![pairs[i], pairs[j]]
        };
        let Some(m) = fit(&sample, allow) else { continue };
        let k = inliers(&m);
        if best.is_none_or(|(_, b)| k > b) {
            best = Some((m, k));
        }
    }
    let (mut m, _) = best?;
    for _ in 0..3 {
        let kept: Vec<Pair> = pairs.iter().copied().filter(|pq| residual(&m, pq) < INLIER).collect();
        m = fit(&kept, allow)?;
    }
    Some((m, inliers(&m)))
}

// ---------------------------------------------------------------------------------------------
// Suivi

/// Zone où choisir les points : la fenêtre (en pixels de l'image analysée).
struct Region<'a> {
    window: &'a Window,
    shape: WindowShape,
    w: usize,
    h: usize,
}

impl Region<'_> {
    fn unit(&self, x: f32, y: f32) -> (f32, f32) {
        let c = center(self.w, self.h);
        ((x - c[0]) / self.h as f32, (y - c[1]) / self.h as f32)
    }

    fn inside(&self, x: f32, y: f32) -> bool {
        if self.window.kind == WindowKind::Gradient {
            return true;
        }
        let (u, v) = self.unit(x, y);
        self.window.distance(&self.shape, u, v) <= self.shape.soft * 0.25
    }

    fn bbox(&self) -> [i32; 4] {
        let (w, h) = (self.w as i32, self.h as i32);
        if self.window.kind == WindowKind::Gradient {
            return [0, 0, w - 1, h - 1];
        }
        let s = &self.shape;
        let reach = self.window.points.iter().map(|p| (p[0] * s.width).hypot(p[1] * s.height)).fold(0.5 * s.width.hypot(s.height), f32::max) + s.soft * 0.25;
        let c = center(self.w, self.h);
        let k = self.h as f32;
        let (cx, cy, r) = (c[0] + s.x * k, c[1] + s.y * k, reach * k + 1.0);
        [(cx - r).floor() as i32, (cy - r).floor() as i32, (cx + r).ceil() as i32, (cy + r).ceil() as i32]
    }
}

/// Mouvement d'une image à la suivante (pixels), dans la fenêtre placée en `shape` ; `predict` :
/// le mouvement attendu (celui de l'image d'avant). Renvoie aussi le nombre de points qui
/// s'accordent.
fn step(prev: &Pyramid, next: &Pyramid, window: &Window, shape: WindowShape, predict: Motion, allow: Allow) -> Option<(Motion, usize)> {
    let (w, h) = prev.size();
    if next.size() != (w, h) {
        return None;
    }
    let region = Region { window, shape, w, h };
    let b = region.bbox();
    let area = ((b[2] - b[0]).clamp(1, w as i32) * (b[3] - b[1]).clamp(1, h as i32)) as f32;
    let spacing = (area / (MAX_POINTS as f32 * 2.0)).sqrt().clamp(4.0, 24.0);
    let points = corners(&prev.levels[0], &|x, y| region.inside(x, y), b, MAX_POINTS, spacing);
    if points.len() < MIN_INLIERS {
        return None;
    }
    let follow = |p: [f32; 2]| -> Option<Pair> {
        let e = predict.apply(p);
        let q = lucas_kanade(prev, next, p, [e[0] - p[0], e[1] - p[1]])?;
        let back = lucas_kanade(next, prev, q, [p[0] - q[0], p[1] - q[1]])?;
        ((back[0] - p[0]).hypot(back[1] - p[1]) < ROUND_TRIP).then_some((p, q))
    };
    // Les points sont suivis en parallèle.
    let threads = std::thread::available_parallelism().map_or(1, |n| n.get()).clamp(1, 8);
    let chunk = points.len().div_ceil(threads);
    let pairs: Vec<Pair> = std::thread::scope(|s| {
        let jobs: Vec<_> = points.chunks(chunk).map(|c| s.spawn(move || c.iter().filter_map(|p| follow(*p)).collect::<Vec<_>>())).collect();
        jobs.into_iter().flat_map(|j| j.join().unwrap_or_default()).collect()
    });
    let (m, inliers) = robust_fit(&pairs, allow)?;
    // Un saut de taille ou de rotation énorme d'une image à l'autre est une erreur.
    let sane = (0.8..1.25).contains(&m.scale) && m.angle.abs() < 15.0;
    (sane && inliers >= MIN_INLIERS.max(pairs.len() / 4)).then_some((m, inliers))
}

/// Suit une fenêtre image après image. On lui donne les images dans l'ordre du suivi (en avant
/// ou en arrière) ; la première est la référence.
pub struct Tracker {
    window: Window,
    allow: Allow,
    motion: Motion,
    prev: Option<(Pyramid, WindowShape)>,
    /// Mouvement en pixels de la dernière image (prédiction de la suivante).
    velocity: Motion,
}

impl Tracker {
    /// `start` : le mouvement de la fenêtre à la première image (l'identité, ou le suivi déjà
    /// fait à cet instant).
    pub fn new(window: &Window, start: Motion, allow: Allow) -> Tracker {
        Tracker { window: Window { track: None, ..window.clone() }, allow, motion: start, prev: None, velocity: Motion::IDENTITY }
    }

    /// Image suivante, avec la place de la fenêtre (hors suivi) à cette image. Renvoie le
    /// mouvement de la fenêtre à cette image, ou `None` si le suivi est perdu : l'objet est sorti,
    /// caché, ou l'image a trop changé.
    pub fn push(&mut self, image: Gray, base: WindowShape) -> Option<Motion> {
        let pyramid = Pyramid::new(image);
        if let Some((prev, prev_base)) = &self.prev {
            let (w, h) = prev.size();
            let shape = self.motion.shape(prev_base);
            let (m, _) = step(prev, &pyramid, &self.window, shape, self.velocity, self.allow)?;
            self.velocity = m;
            self.motion = self.motion.then(&m.pixels_to_window(w, h));
        }
        self.prev = Some((pyramid, base));
        Some(self.motion)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Rgba;
    use rveg_core::{Envelope, Time};

    const W: usize = 480;
    const H: usize = 270;

    /// Texture lisse et riche en coins.
    fn texture(x: f32, y: f32) -> f32 {
        0.5 + 0.18 * (0.11 * x + 0.3).sin() * (0.13 * y).sin()
            + 0.12 * (0.037 * x + 0.05 * y).sin() * (0.07 * y - 0.021 * x).cos()
            + 0.1 * (0.23 * x).sin() * (0.19 * y + 1.0).cos()
            + 0.06 * (0.31 * x - 0.17 * y + 2.0).sin()
    }

    /// Image de la scène emportée par le mouvement `m` (en pixels).
    fn image(m: &Motion) -> Gray {
        let inv = m.inverse();
        let mut data = Vec::with_capacity(W * H);
        for y in 0..H {
            for x in 0..W {
                let p = inv.apply([x as f32, y as f32]);
                data.push(texture(p[0], p[1]));
            }
        }
        Gray { width: W, height: H, data }
    }

    fn ellipse() -> Window {
        Window { shape: Envelope::constant(WindowShape { x: 0.1, y: -0.05, width: 0.6, height: 0.5, angle: 20.0, soft: 0.1 }), ..Window::new(WindowKind::Ellipse) }
    }

    /// Suit `n` images où la scène bouge de `per_frame` (pixels, autour du centre) à chaque
    /// image ; renvoie le mouvement trouvé et le vrai, en pixels.
    fn run(window: &Window, per_frame: Motion, n: usize, allow: Allow) -> (Motion, Motion) {
        let base = window.shape.value_at(Time::ZERO);
        let mut tracker = Tracker::new(window, Motion::IDENTITY, allow);
        let mut truth = Motion::IDENTITY;
        let mut found = tracker.push(image(&truth), base).unwrap();
        for _ in 0..n {
            truth = truth.then(&per_frame);
            found = tracker.push(image(&truth), base).expect("suivi perdu");
        }
        (found.window_to_pixels(W, H), truth)
    }

    fn about_center(dx: f32, dy: f32, scale: f32, angle: f32) -> Motion {
        let c = center(W, H);
        let to = Motion { x: -c[0], y: -c[1], ..Motion::IDENTITY };
        let back = Motion { x: c[0], y: c[1], ..Motion::IDENTITY };
        to.then(&Motion { x: dx, y: dy, scale, angle }).then(&back)
    }

    fn worst_gap(a: &Motion, b: &Motion, points: &[[f32; 2]]) -> f32 {
        points.iter().map(|p| residual(a, &(*p, b.apply(*p)))).fold(0.0, f32::max)
    }

    #[test]
    fn motion_algebra_is_consistent() {
        let a = Motion { x: 0.1, y: -0.2, scale: 1.3, angle: 25.0 };
        let b = Motion { x: -0.05, y: 0.3, scale: 0.8, angle: -40.0 };
        let p = [0.4, -0.7];
        let both = a.then(&b).apply(p);
        let step = b.apply(a.apply(p));
        assert!((both[0] - step[0]).abs() < 1e-5 && (both[1] - step[1]).abs() < 1e-5);
        let back = a.inverse().apply(a.apply(p));
        assert!((back[0] - p[0]).abs() < 1e-5 && (back[1] - p[1]).abs() < 1e-5);
        // Une fenêtre emportée : son centre suit le point, sa taille et son angle suivent.
        let s = WindowShape { x: 0.4, y: -0.7, width: 0.2, height: 0.3, angle: 10.0, soft: 0.1 };
        let t = a.shape(&s);
        assert!((t.x - a.apply(p)[0]).abs() < 1e-6 && (t.width - 0.26).abs() < 1e-6 && (t.angle - 35.0).abs() < 1e-6 && (t.soft - 0.13).abs() < 1e-6);
        // Pixels ↔ repère des fenêtres.
        let px = a.window_to_pixels(W, H);
        let q = [0.2, 0.1];
        let (c, k) = (center(W, H), H as f32);
        let via_px = px.apply([c[0] + q[0] * k, c[1] + q[1] * k]);
        let direct = a.apply(q);
        assert!((via_px[0] - (c[0] + direct[0] * k)).abs() < 1e-3 && (via_px[1] - (c[1] + direct[1] * k)).abs() < 1e-3);
        let round = px.pixels_to_window(W, H);
        assert!((round.x - a.x).abs() < 1e-5 && (round.y - a.y).abs() < 1e-5);
    }

    #[test]
    fn a_window_follows_a_moving_zooming_turning_scene() {
        let per_frame = about_center(2.5, -1.2, 1.008, 0.6);
        let (found, truth) = run(&ellipse(), per_frame, 15, Allow::default());
        // Comparé là où se trouve la fenêtre (au centre et sur son pourtour).
        let c = center(W, H);
        let pts = [[c[0] + 27.0, c[1] - 13.5], [c[0] - 60.0, c[1] - 50.0], [c[0] + 110.0, c[1] + 40.0]];
        let gap = worst_gap(&found, &truth, &pts);
        assert!(gap < 0.8, "écart {gap} px : trouvé {found:?}, vrai {truth:?}");
        assert!((found.scale - truth.scale).abs() < 0.01, "{found:?} / {truth:?}");
        assert!((found.angle - truth.angle).abs() < 0.4, "{found:?} / {truth:?}");
    }

    #[test]
    fn position_only_tracking_keeps_size_and_angle() {
        let per_frame = about_center(-3.0, 2.0, 1.0, 0.0);
        let (found, truth) = run(&ellipse(), per_frame, 10, Allow { scale: false, rotation: false });
        assert_eq!((found.scale, found.angle), (1.0, 0.0));
        assert!((found.x - truth.x).abs() < 0.3 && (found.y - truth.y).abs() < 0.3, "{found:?} / {truth:?}");
    }

    #[test]
    fn a_gradient_follows_the_whole_image_and_a_polygon_its_inside() {
        let per_frame = about_center(1.5, 1.0, 1.0, -0.4);
        for window in [Window::new(WindowKind::Gradient), Window::new(WindowKind::Polygon), Window::new(WindowKind::Rectangle)] {
            let (found, truth) = run(&window, per_frame, 8, Allow::default());
            let c = center(W, H);
            let gap = worst_gap(&found, &truth, &[c, [c[0] + 50.0, c[1] + 30.0]]);
            assert!(gap < 0.8, "{:?} : écart {gap}", window.kind);
        }
    }

    #[test]
    fn the_track_is_lost_when_the_picture_changes_completely() {
        let w = ellipse();
        let base = w.shape.value_at(Time::ZERO);
        let mut tracker = Tracker::new(&w, Motion::IDENTITY, Allow::default());
        assert!(tracker.push(image(&Motion::IDENTITY), base).is_some());
        // Un aplat : aucun point à retrouver.
        assert!(tracker.push(Gray { width: W, height: H, data: vec![0.4; W * H] }, base).is_none());
        // Une autre scène.
        let mut tracker = Tracker::new(&w, Motion::IDENTITY, Allow::default());
        tracker.push(image(&Motion::IDENTITY), base);
        let other = Gray { width: W, height: H, data: (0..W * H).map(|i| texture((i % W) as f32 * 1.7 + 300.0, (i / W) as f32 * 0.6 - 80.0)).collect() };
        assert!(tracker.push(other, base).is_none());
    }

    #[test]
    fn a_tracked_window_is_drawn_where_its_track_puts_it_and_kept_in_the_file() {
        let mut w = ellipse();
        let m = Motion { x: 0.2, y: 0.0, scale: 1.5, angle: 10.0 };
        w.track = Some(Envelope::constant(Motion::IDENTITY).key(Time::from_seconds(1.0), m, rveg_core::Curve::Linear));
        let s = w.shape_at(Time::from_seconds(1.0));
        assert_eq!(s, m.shape(&w.shape.value_at(Time::ZERO)));
        // À mi-chemin, le mouvement est interpolé.
        assert!((w.shape_at(Time::from_seconds(0.5)).width - 0.6 * 1.25).abs() < 1e-5);
        // Le mouvement s'écrit en quatre nombres.
        let json = serde_json::to_string(&w).unwrap();
        assert!(json.contains("\"value\":[0.2,0.0,1.5,10.0]"), "{json}");
        let back: Window = serde_json::from_str(&json).unwrap();
        assert_eq!(back, w);
        // Une fenêtre sans suivi s'écrit comme avant.
        assert!(!serde_json::to_string(&ellipse()).unwrap().contains("track"));
        // Le masque suit la fenêtre : au centre déplacé, la couche agit pleinement.
        let layer = crate::secondary::Layer { windows: vec![w.clone()], correction: crate::color::Grade { saturation: Envelope::constant(0.0), ..Default::default() }, ..Default::default() };
        let g = crate::color::Grade { layers: vec![layer.clone()], ..Default::default() };
        let mut f = Frame::filled(160, 90, Rgba::rgb(0.8, 0.2, 0.1));
        crate::color::GradeOp::new(&g, Time::from_seconds(1.0), crate::color::ColorSpace::Rec709, None).apply(&mut f);
        let c = m.shape(&w.shape.value_at(Time::ZERO));
        let (px, py) = ((80.0 + c.x * 90.0) as u32, (45.0 + c.y * 90.0) as u32);
        let v = f.get(px, py);
        assert!((v.r - v.g).abs() < 0.02, "pas désaturé au centre suivi : {v:?}");
        // Coupe et décalage emportent le suivi.
        let (a, b) = layer.split_at(Time::from_seconds(0.5));
        assert_eq!(b.windows[0].shape_at(Time::from_seconds(0.5)), w.shape_at(Time::from_seconds(1.0)));
        assert_eq!(a.windows[0].shape_at(Time::ZERO), w.shape_at(Time::ZERO));
        assert!(layer.is_animated());
        let shifted = layer.shifted(Time::from_seconds(2.0));
        assert_eq!(shifted.windows[0].shape_at(Time::from_seconds(3.0)), w.shape_at(Time::from_seconds(1.0)));
    }
}
