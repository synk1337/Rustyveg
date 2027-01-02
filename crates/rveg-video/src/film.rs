//! What is laid on a surface ([`crate::laid`]), in the picture that surface was filmed in: behind what passes in
//! front of it, and in its light.
//!
//! What is seen of the surface is known to a few pixels only ([`rveg_core::outline::Figure`]). Near its edges, each
//! pixel is a share of the surface and a share of what is in front: both have about one color around there, and the
//! color of the pixel says how much of each there is. That share is how much of the laid picture shows, and what the
//! surface left in the pixel goes away with it: no fringe of a white sign around a dark sleeve. Where both look
//! alike, the outline decides.
//!
//! Its own edges are never as sharp in its picture as those of what is laid: they moved, they were a little out of focus,
//! and a film keeps a color for four pixels. What the surface left past them goes away in the same way, on the few
//! pixels around them: no green line around the screen of a phone.

use std::sync::Arc;

use rveg_core::outline::{Figure, SIDE};
use rveg_core::plane::{Quad, Warp, area};

use crate::color::luma709;
use crate::enhance::guided_size;
use crate::fx::gaussian_blur;
use crate::transition::par_frame;
use crate::{Frame, Rgba};

/// How far from its outline what is seen may really end, in points of its grid.
const REACH: f32 = 2.85;
/// What is further than that by so much counts for the colors of both sides.
const AROUND: f32 = 1.2;
/// Added to the distance of what is not on the surface.
const OFF: f32 = 4096.0;
/// The darkest the lit parts of a surface are taken for: a screen that is off says nothing of the light.
const DARKEST: f32 = 0.06;
/// How far past its edges the surface may have left something, and how far on both sides of them its color and that of
/// what is around it are read, in pixels of its picture.
const HEM: f32 = 3.0;
const BESIDE: f32 = 4.0;

fn smoothstep(a: f32, b: f32, x: f32) -> f32 {
    let t = ((x - a) / (b - a)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// How much of the surface the pixel `c` is by its color alone, where the surface is plain and of a strong color, which
/// what is in front is not: a green screen between two fingers, too narrow for an outline. `s` and `f`: the colors of both
/// around there; `spread`: how far from `s` the surface goes (`film_keyed` in WGSL).
fn keyed(c: [f32; 3], s: [f32; 3], f: [f32; 3], spread: f32) -> f32 {
    let dot = |a: [f32; 3], b: [f32; 3]| a[0] * b[0] + a[1] * b[1] + a[2] * b[2];
    let color = |v: [f32; 3]| { let l = luma709(v); v.map(|x| x - l) };
    let (c, s, f) = (color(c), color(s), color(f));
    let strong = dot(s, s);
    let (along, front) = (dot(c, s) / strong.max(1e-6), dot(f, s) / strong.max(1e-6));
    let rest: [f32; 3] = std::array::from_fn(|i| c[i] - along * s[i]);
    let across = (dot(rest, rest) / strong.max(1e-6)).sqrt();
    let sure = smoothstep(0.15, 0.25, strong.sqrt()) * (1.0 - smoothstep(0.002, 0.008, spread)) * (1.0 - smoothstep(0.2, 0.4, across)) * (1.0 - smoothstep(0.3, 0.6, front));
    sure * (((along - front) / (1.0 - front).max(0.1) - 0.15) / 0.7).clamp(0.0, 1.0)
}

/// The picture a surface is in, for what is laid on it.
#[derive(Clone, Debug, PartialEq)]
pub struct Film {
    /// From the pixels of the result to the surface (0 to 1 across it and down it).
    surface: [f32; 9],
    /// From the surface to its picture, in heights of it from its center.
    picture: [f32; 9],
    /// What is seen of the surface. Without it, all of it is.
    figure: Option<Arc<Figure>>,
    /// Pixels of the result for a height of its picture.
    scale: f32,
    /// The radius of its corners, and how far from its edges what is seen of it is read, across and down, in parts of it.
    round: [f32; 2],
    inside: [f32; 2],
    /// How many times wider than high it is.
    wide: f32,
    /// A pixel of its picture, in pixels of the result: what it left past its edges goes away. 0: it stays.
    pub hem: f32,
    /// How much of its light and of what shines on it is on the laid picture.
    pub light: f32,
    pub shine: f32,
    /// Its colors where it is lit and where it is not.
    pub tones: [[f32; 3]; 2],
    /// What the surface left in the pixels it shares with what is in front goes away.
    pub mends: bool,
}

/// What a pixel shows once the surface is told from what is in front.
#[derive(Clone, Copy)]
struct Sides {
    surface: [f32; 3],
    share: f32,
}

impl Film {
    /// The surface with its corners at `corners` in the result (pixels) and at `seen` in its picture (heights of it, from
    /// its center), `wide` times wider than high, its corners of a radius of `radius` heights. `None`: seen edge on.
    pub fn new(corners: &Quad, seen: &Quad, (wide, radius): (f64, f64), figure: Option<Arc<Figure>>) -> Option<Film> {
        let (surface, picture) = (Warp::onto(corners)?.inverse()?, Warp::onto(seen)?);
        let scale = (area(corners).abs() / area(seen).abs().max(1e-12)).sqrt() as f32;
        let reach = REACH / SIDE as f32 * scale;
        let long = |a: usize, b: usize| (corners[a][0] - corners[b][0]).hypot(corners[a][1] - corners[b][1]);
        let inside = [long(0, 1).min(long(3, 2)), long(0, 3).min(long(1, 2))].map(|l| (reach / (l as f32).max(1e-3)).min(0.45));
        let round = [(radius / wide.max(1e-6)) as f32, radius as f32].map(|r| r.clamp(0.0, 0.5));
        let fine = surface.0.iter().chain(&picture.0).all(|v| v.is_finite()) && scale.is_finite();
        fine.then(|| Film { surface: surface.0.map(|v| v as f32), picture: picture.0.map(|v| v as f32), figure, scale, round, inside, wide: wide as f32, hem: 0.0, light: 0.0, shine: 0.0, tones: [[1.0; 3], [0.0; 3]], mends: true })
    }

    /// Whether what passes in front is looked for.
    pub fn is_cut(&self) -> bool {
        self.figure.is_some()
    }

    /// Pixels of the result for a height of the picture the surface is in.
    pub fn scale(&self) -> f32 {
        self.scale
    }

    fn reach(&self) -> f32 {
        (REACH / SIDE as f32 * self.scale).max(1.0)
    }

    /// The blur of what is on both sides, in pixels of the result.
    pub fn sigma(&self) -> f32 {
        AROUND * self.reach()
    }

    /// The settings of the pass `film_start`, and its table.
    pub fn start(&self) -> ([f32; 5], Vec<f32>) {
        let grid = self.figure.iter().flat_map(|f| f.grid().iter().copied());
        let aspect = self.figure.as_ref().map_or(1.0, |f| f.aspect());
        ([self.round[0], self.round[1], self.inside[0], self.inside[1], self.scale], self.surface.iter().chain(&self.picture).copied().chain([aspect]).chain(grid).collect())
    }

    /// The settings of the passes `film_side` (for the side `sign`) and `film_spread`.
    pub fn side(&self, sign: f32) -> [f32; 2] {
        [self.reach(), sign]
    }

    /// The color of the surface on the whole, and how far from it it goes.
    fn tone(&self) -> ([f32; 3], f32) {
        let [b, d] = self.tones;
        (std::array::from_fn(|i| 0.5 * (b[i] + d[i])), (0..3).map(|i| (0.5 * (b[i] - d[i])).powi(2)).sum())
    }

    /// The settings of the pass `film_matte`.
    pub fn matte(&self) -> [f32; 5] {
        let ([r, g, b], spread) = self.tone();
        [self.reach(), r, g, b, spread]
    }

    /// The settings of the pass `film_dress`.
    pub fn dress(&self) -> [f32; 13] {
        let ([b, d], yes) = (self.tones, |v: bool| if v { 1.0 } else { 0.0 });
        [yes(self.is_cut()), self.light, self.shine, b[0], b[1], b[2], d[0], d[1], d[2], yes(self.mends), self.hem, self.wide, self.round[1]]
    }

    /// Its table.
    pub fn table(&self) -> &[f32] {
        &self.surface
    }

    /// How far inside the surface the pixel centered at (`x`, `y`) is, in pixels, and the way to its closest edge, inwards
    /// (`film_beside` in WGSL).
    fn beside(&self, x: f32, y: f32) -> (f32, [f32; 2]) {
        let (h, wide, round) = (&self.surface, self.wide, self.round[1]);
        let w = h[6] * x + h[7] * y + h[8];
        if w <= 1e-8 {
            return (-1e6, [0.0; 2]);
        }
        let (u, v) = ((h[0] * x + h[1] * y + h[2]) / w, (h[3] * x + h[4] * y + h[5]) / w);
        let gu = [0, 1].map(|i| (h[i] - h[6 + i] * u) / w);
        let gv = [0, 1].map(|i| (h[3 + i] - h[6 + i] * v) / w);
        let (cu, cv) = ((u - 0.5).abs() * wide - 0.5 * wide + round, (v - 0.5).abs() - 0.5 + round);
        let way = |d: f32, g: [f32; 2]| {
            let long = (g[0] * g[0] + g[1] * g[1]).sqrt().max(1e-12);
            (d / long, g.map(|v| v / long))
        };
        let (su, sv) = (if u >= 0.5 { -1.0 } else { 1.0 }, if v >= 0.5 { -1.0 } else { 1.0 });
        if cu > 0.0 && cv > 0.0 && round > 0.0 {
            let long = (cu * cu + cv * cv).sqrt();
            let (nu, nv) = (cu / long * wide * su, cv / long * sv);
            return way(round - long, [0, 1].map(|i| nu * gu[i] + nv * gv[i]));
        }
        let (across, down) = (way(u.min(1.0 - u), gu.map(|g| g * su)), way(v.min(1.0 - v), gv.map(|g| g * sv)));
        if across.0 < down.0 { across } else { down }
    }

    /// The pixel (`x`, `y`) past the edges of what is laid, without what the surface left there of its color, and how much
    /// that one is to be seen in its place (`film_hem` in WGSL).
    fn hemmed(&self, laid: &Frame, film: &Frame, x: u32, y: u32) -> ([f32; 3], f32) {
        let (cx, cy) = (x as f32 + 0.5, y as f32 + 0.5);
        let (inside, n) = self.beside(cx, cy);
        let far = inside.abs() / self.hem;
        if far >= HEM {
            return ([0.0; 3], 0.0);
        }
        let covered = { let by = 2.0 * self.hem - inside; laid.sample_mirror(cx + n[0] * by, cy + n[1] * by).a };
        // Around there, along the edge.
        let read = |by: f32| {
            let c = [-2.0, 0.0, 2.0].map(|k| film.sample_mirror(cx + n[0] * by - n[1] * k * self.hem, cy + n[1] * by + n[0] * k * self.hem));
            [c[0].r + c[1].r + c[2].r, c[0].g + c[1].g + c[2].g, c[0].b + c[1].b + c[2].b].map(|v| v / 3.0)
        };
        let (s, o, p) = (read(BESIDE * self.hem - inside), read(-BESIDE * self.hem - inside), film.get(x, y));
        let d: [f32; 3] = std::array::from_fn(|i| s[i] - o[i]);
        let c: [f32; 3] = std::array::from_fn(|i| [p.r, p.g, p.b][i] - o[i]);
        // How light it is, then its color: a film keeps four times less of the second, which goes further past the edges.
        let dot = |a: [f32; 3], b: [f32; 3]| a[0] * b[0] + a[1] * b[1] + a[2] * b[2];
        let (dl, cl) = (luma709(d), luma709(c));
        let (dc, cc) = (d.map(|v| v - dl), c.map(|v| v - cl));
        let (by, color) = ((cl * dl / (dl * dl).max(1e-7)).clamp(0.0, 1.0), (dot(cc, dc) / dot(dc, dc).max(1e-7)).clamp(0.0, 1.0));
        let left = dc.map(|v| dl * by + v * color);
        // Neither one nor the other: something else is there.
        let long = dot(d, d).max(1e-9).sqrt();
        let rest: [f32; 3] = std::array::from_fn(|i| c[i] - left[i]);
        let sure = smoothstep(0.04, 0.12, long) * (1.0 - smoothstep(0.15, 0.4, dot(rest, rest).sqrt() / long)) * (1.0 - smoothstep(0.6 * HEM, HEM, far));
        ([p.r - left[0], p.g - left[1], p.b - left[2]], sure * covered)
    }

    /// How far inside what is seen of the surface the pixel centered at (`x`, `y`) is, in pixels; [`OFF`] more when it
    /// is not on the surface (`film_far` in WGSL).
    fn far(&self, figure: &Figure, x: f32, y: f32) -> f32 {
        let h = &self.surface;
        let w = h[6] * x + h[7] * y + h[8];
        if w <= 1e-8 {
            return OFF + 1000.0;
        }
        let from = [(h[0] * x + h[1] * y + h[2]) / w - 0.5, (h[3] * x + h[4] * y + h[5]) / w - 0.5];
        // In the corners, past the circle.
        let past = |i: usize| ((from[i].abs() - 0.5 + self.round[i]) / self.round[i].max(1e-6)).max(0.0);
        let (px, py) = (past(0), past(1));
        let on = from[0].abs() < 0.5 && from[1].abs() < 0.5 && !(px > 0.0 && py > 0.0 && px * px + py * py >= 1.0);
        // Its edges are those of what is seen of it too: it is read a little further in.
        let core = [0, 1].map(|i| 0.5 - self.round[i].max(self.inside[i]));
        let near = [0, 1].map(|i| from[i].clamp(-core[i], core[i]));
        let wide = [0, 1].map(|i| (self.round[i] - self.inside[i]).max(0.0));
        let mut by = [0, 1].map(|i| if wide[0] > 0.0 && wide[1] > 0.0 { (from[i] - near[i]) / wide[i].max(1e-6) } else { 0.0 });
        let long = (by[0] * by[0] + by[1] * by[1]).sqrt();
        if long > 1.0 {
            by = by.map(|v| v / long);
        }
        let (u, v) = (near[0] + by[0] * wide[0] + 0.5, near[1] + by[1] * wide[1] + 0.5);
        let p = &self.picture;
        let w = (p[6] * u + p[7] * v + p[8]).max(1e-8);
        let d = -figure.distance((p[0] * u + p[1] * v + p[2]) / w, (p[3] * u + p[4] * v + p[5]) / w) * self.scale;
        d.clamp(-1000.0, 1000.0) + if on { 0.0 } else { OFF }
    }

    /// The weight of a pixel for the side `sign` of the edge (1: the surface).
    fn weight(far: f32, sign: f32, reach: f32) -> f32 {
        let d = far * sign;
        if far > 0.5 * OFF { 0.0 } else { smoothstep(0.0, reach, d) + if d > 0.0 { 1e-3 } else { 0.0 } }
    }

    /// What is seen of the surface in `film`, and its color around each pixel.
    fn sides(&self, figure: &Figure, film: &Frame) -> Frame {
        let (w, h) = film.size();
        let (reach, sigma) = (self.reach(), self.sigma());
        let start = par_frame(w, h, |x, y| Rgba { a: self.far(figure, x as f32 + 0.5, y as f32 + 0.5), ..film.get(x, y) });
        let (lw, lh) = guided_size(w, h, sigma);
        let low = |f: Frame| gaussian_blur(&if (lw, lh) == (w, h) { f } else { f.downscale(lw, lh) }, sigma * lw as f32 / w as f32);
        let side = |sign: f32| {
            low(par_frame(w, h, |x, y| {
                let p = start.get(x, y);
                let m = Film::weight(p.a, sign, reach);
                Rgba { r: p.r * m, g: p.g * m, b: p.b * m, a: m }
            }))
        };
        let (surface, front) = (side(1.0), side(-1.0));
        let (sx, sy) = (lw as f32 / w as f32, lh as f32 / h as f32);
        let at = |x: u32, y: u32| ((x as f32 + 0.5) * sx, (y as f32 + 0.5) * sy);
        let color = |f: &Frame, (u, v): (f32, f32)| {
            let c = f.sample_mirror(u, v);
            ([c.r, c.g, c.b].map(|v| v / c.a.max(1e-9)), c.a)
        };
        let gap = |a: [f32; 3], b: [f32; 3]| [a[0] - b[0], a[1] - b[1], a[2] - b[2]];
        let dot = |a: [f32; 3], b: [f32; 3]| a[0] * b[0] + a[1] * b[1] + a[2] * b[2];
        let spread = low(par_frame(w, h, |x, y| {
            let p = start.get(x, y);
            let c = [p.r, p.g, p.b];
            let of = |f: &Frame, sign: f32| {
                let m = Film::weight(p.a, sign, reach);
                let d = gap(c, color(f, at(x, y)).0);
                if m > 0.0 { (dot(d, d) * m, m) } else { (0.0, 0.0) }
            };
            let (s, f) = (of(&surface, 1.0), of(&front, -1.0));
            Rgba { r: s.0, g: s.1, b: f.0, a: f.1 }
        }));
        let (tone, spread_of_tones) = self.tone();
        par_frame(w, h, |x, y| {
            let p = start.get(x, y);
            let c = [p.r, p.g, p.b];
            let far = if p.a > 0.5 * OFF { p.a - OFF } else { p.a };
            let plain = (0.5 + far / 1.5).clamp(0.0, 1.0);
            let place = at(x, y);
            let ((s, ns), (f, nf)) = (color(&surface, place), color(&front, place));
            let there = ns > 1e-7;
            // Too far from what is seen of it to have its color from there: the one it has on the whole.
            let (mut share, mut s, mut off) = (plain, if there { s } else { tone }, spread_of_tones);
            if there && nf > 1e-7 && p.a < 0.5 * OFF {
                let v = spread.sample_mirror(place.0, place.1);
                let noise = (v.r / v.g.max(1e-9) + v.b / v.a.max(1e-9)) / 3.0;
                let d = gap(s, f);
                let d2 = dot(d, d);
                let sure = smoothstep(1.0, 2.5, (d2 / noise.max(2e-5)).sqrt()) * smoothstep(0.02, 0.06, d2.sqrt());
                let by = ((dot(gap(c, f), d) / d2.max(1e-9) - 0.06) / 0.88).clamp(0.0, 1.0);
                let by = (by + smoothstep(0.5 * reach, reach, far) - smoothstep(0.5 * reach, reach, -far)).clamp(0.0, 1.0);
                share = plain + (by - plain) * sure;
                off = v.r / v.g.max(1e-9);
            }
            let key = if nf > 1e-7 && p.a < 0.5 * OFF { keyed(c, s, f, off) } else { 0.0 };
            share = share.max(key);
            if !there && key <= 0.0 {
                s = c;
            }
            Rgba { r: s[0], g: s[1], b: s[2], a: share }
        })
    }

    /// `laid`, a picture on the surface, as it is in `film`: both of the same size.
    pub fn apply(&self, laid: &Frame, film: &Frame) -> Frame {
        let (w, h) = laid.size();
        let sides = self.figure.as_ref().map(|f| self.sides(f, film));
        par_frame(w, h, |x, y| {
            let (l, p) = (laid.get(x, y), film.get(x, y));
            let side = sides.as_ref().map(|s| s.get(x, y)).map_or(Sides { surface: [p.r, p.g, p.b], share: 1.0 }, |s| Sides { surface: [s.r, s.g, s.b], share: s.a });
            let share = side.share;
            let out = self.dressed(l, [p.r, p.g, p.b], side);
            if self.hem <= 0.0 || out.a >= 1.0 {
                return out;
            }
            let (c, by) = self.hemmed(laid, film, x, y);
            let by = by * share * (1.0 - out.a);
            Rgba { r: out.r + c[0] * by, g: out.g + c[1] * by, b: out.b + c[2] * by, a: out.a + by }
        })
    }

    /// The laid pixel `l` where the picture is `p` (`film_dress` in WGSL).
    fn dressed(&self, l: Rgba, p: [f32; 3], Sides { surface: s, share: m }: Sides) -> Rgba {
        let whole = ((m - 0.9) * 10.0).clamp(0.0, 1.0);
        // What the surface left there, where something is in front.
        let left = if self.mends { l.a * m * (4.0 * (1.0 - m)).clamp(0.0, 1.0) } else { 0.0 };
        let c: [f32; 3] = std::array::from_fn(|i| {
            let seen = s[i] + (p[i] - s[i]) * whole;
            let lit = 1.0 + ((seen / self.tones[0][i].max(DARKEST)).clamp(0.0, 3.0) - 1.0) * self.light;
            let c = [l.r, l.g, l.b][i] * lit;
            let shine = (seen - self.tones[1][i]).clamp(0.0, 1.0) * self.shine;
            (c + shine * (l.a - c).max(0.0)) * m + left * (p[i] - s[i])
        });
        Rgba { r: c[0], g: c[1], b: c[2], a: l.a * m }
    }
}

#[cfg(test)]
mod tests {
    use rveg_core::outline::Outline;

    use super::*;

    const W: u32 = 640;
    const H: u32 = 360;
    /// A sign as seen in the picture, in pixels.
    const SIGN: Quad = [[120.0, 60.0], [520.0, 90.0], [500.0, 300.0], [140.0, 320.0]];

    fn heights(q: &Quad) -> Quad {
        q.map(|[x, y]| [(x - f64::from(W) / 2.0) / f64::from(H), (y - f64::from(H) / 2.0) / f64::from(H)])
    }

    /// How much of the pixel at (`x`, `y`) an arm in front of the sign hides, its edges `soft` pixels wide.
    fn arm(x: f32, y: f32, soft: f32) -> f32 {
        let off = (x - 320.0 - 0.3 * (y - 180.0) - 9.0 * (y * 0.05).sin()).abs() / 1.05;
        ((45.0 - off) / soft + 0.5).clamp(0.0, 1.0)
    }

    /// The sign and the arm, in two colors, each with its grain.
    fn film(sign: [f32; 3], sleeve: [f32; 3], soft: f32) -> Frame {
        let on = Warp::onto(&SIGN).unwrap().inverse().unwrap();
        Frame::from_fn(W, H, |x, y| {
            let p = [f64::from(x) + 0.5, f64::from(y) + 0.5];
            let board = on.apply(p).is_some_and(|q| q.iter().all(|v| (0.0..=1.0).contains(v)));
            let back = if board { sign } else { [0.3, 0.35, 0.3] };
            let (m, grain) = (arm(p[0] as f32, p[1] as f32, soft), 0.02 * ((x * 37 + y * 91) % 17) as f32 / 17.0 - 0.01);
            let [r, g, b] = std::array::from_fn(|i| back[i] + (sleeve[i] - back[i]) * m + grain);
            Rgba::rgb(r, g, b)
        })
    }

    /// What is seen of the sign, as roughly as an eye tells: on the points of its grid.
    fn seen(off: f32) -> Arc<Figure> {
        let on = Warp::onto(&SIGN).unwrap().inverse().unwrap();
        let sign = |i: usize| {
            let p = [((i % SIDE) as f64 + 0.5) / SIDE as f64 * f64::from(W), ((i / SIDE) as f64 + 0.5) / SIDE as f64 * f64::from(H)];
            let board = on.apply(p).is_some_and(|q| q.iter().all(|v| (0.0..=1.0).contains(v)));
            if board && arm(p[0] as f32 + off, p[1] as f32, 1.0) < 0.5 { 1.0 } else { -1.0 }
        };
        Arc::new(Figure::of(&Outline::of(&(0..SIDE * SIDE).map(sign).collect::<Vec<_>>()), W as f32 / H as f32))
    }

    fn red() -> Frame {
        let (on, place) = (Warp::onto(&SIGN).unwrap(), Warp::placed([64.0, 36.0], [0.0; 2]));
        crate::laid::Laid::plain(vec![crate::laid::Place::new(&on, &place).unwrap()], true).apply(&Frame::filled(64, 36, Rgba::rgb(0.9, 0.1, 0.1)), W, H)
    }

    /// How far from what it should be the picture is on the sign, near the edges of the arm, and on the whole sign.
    fn off(out: &Frame, film: &Frame, sleeve: [f32; 3], soft: f32) -> (f32, f32) {
        let inside = Warp::onto(&SIGN).unwrap().inverse().unwrap();
        let (mut near, mut all) = ((0.0, 0.0), (0.0, 0.0));
        for y in 0..H {
            for x in 0..W {
                let p = [f64::from(x) + 0.5, f64::from(y) + 0.5];
                if !inside.apply(p).is_some_and(|q| q.iter().all(|v| (0.02..=0.98).contains(v))) {
                    continue;
                }
                let m = arm(p[0] as f32, p[1] as f32, soft);
                let (o, f) = (out.get(x, y), film.get(x, y));
                let got = [o.r + f.r * (1.0 - o.a), o.g + f.g * (1.0 - o.a), o.b + f.b * (1.0 - o.a)];
                let want: [f32; 3] = std::array::from_fn(|i| [0.9, 0.1, 0.1][i] * (1.0 - m) + sleeve[i] * m);
                let e = (0..3).map(|i| (got[i] - want[i]).abs()).sum::<f32>() / 3.0;
                all = (all.0 + e, all.1 + 1.0);
                if arm(p[0] as f32, p[1] as f32, 16.0) % 1.0 > 0.0 {
                    near = (near.0 + e, near.1 + 1.0);
                }
            }
        }
        (near.0 / near.1, all.0 / all.1)
    }

    #[test]
    fn what_is_in_front_stays_in_front_to_the_pixel() {
        // A dark sleeve on a white sign, and the other way round; a sharp edge, and one that moves.
        for (sign, sleeve) in [([0.9, 0.9, 0.85], [0.12, 0.1, 0.15]), ([0.1, 0.12, 0.1], [0.75, 0.55, 0.45])] {
            for (soft, most) in [(1.0, 0.03), (7.0, 0.03)] {
                let under = film(sign, sleeve, soft);
                let on = |figure: Arc<Figure>| Film::new(&SIGN, &heights(&SIGN), (1.8, 0.0), Some(figure)).unwrap().apply(&red(), &under);
                // The outline is a pixel or two off.
                let (near, all) = off(&on(seen(2.0)), &under, sleeve, soft);
                assert!(near < most && all < 0.012, "{sleeve:?} over {soft} pixels: {near} near its edges, {all} on the whole");
            }
        }
        // Both of the same color: the outline says where the edge is.
        let under = film([0.5; 3], [0.5; 3], 1.0);
        let out = Film::new(&SIGN, &heights(&SIGN), (1.8, 0.0), Some(seen(0.0))).unwrap().apply(&red(), &under);
        assert!(out.get(200, 180).a > 0.99 && out.get(320, 180).a < 0.01 && out.get(470, 180).a > 0.99);
    }

    #[test]
    fn a_green_screen_is_seen_between_two_fingers_too() {
        // A gap of 4 pixels in the arm, which the eye did not see.
        let (green, skin) = ([0.29, 0.69, 0.48], [0.8, 0.62, 0.52]);
        let mut under = film(green, skin, 1.0);
        let gap = |x: u32, y: u32| (318..322).contains(&x) && (170..190).contains(&y);
        (170..190).for_each(|y| (318..322).for_each(|x| under.set(x, y, Rgba::rgb(green[0], green[1], green[2]))));
        let on = Film { tones: [[0.3, 0.7, 0.49], [0.28, 0.68, 0.47]], ..Film::new(&SIGN, &heights(&SIGN), (1.8, 0.0), Some(seen(0.0))).unwrap() };
        let out = on.apply(&red(), &under);
        let least = (0..W * H).map(|i| (i % W, i / W)).filter(|p| gap(p.0, p.1)).map(|(x, y)| out.get(x, y).a).fold(1.0, f32::min);
        assert!(least > 0.9 && out.get(310, 180).a < 0.02 && out.get(330, 180).a < 0.02, "{least}");
        // An orange sleeve on an orange sign: its color says nothing.
        let under = film([0.9, 0.5, 0.1], [0.85, 0.45, 0.1], 1.0);
        assert!(on.apply(&red(), &under).get(320, 180).a < 0.05);
    }

    #[test]
    fn the_edges_of_the_surface_are_no_edge_of_what_is_seen_of_it() {
        // Nothing in front: the picture is whole, to its corners.
        let on = Warp::onto(&SIGN).unwrap().inverse().unwrap();
        let whole = |i: usize| {
            let p = [((i % SIDE) as f64 + 0.5) / SIDE as f64 * f64::from(W), ((i / SIDE) as f64 + 0.5) / SIDE as f64 * f64::from(H)];
            on.apply(p).map_or(-1.0, |q| if q.iter().all(|v| (0.0..=1.0).contains(v)) { 1.0 } else { -1.0 })
        };
        let figure = Arc::new(Figure::of(&Outline::of(&(0..SIDE * SIDE).map(whole).collect::<Vec<_>>()), W as f32 / H as f32));
        let under = film([0.9; 3], [0.9; 3], 1.0);
        let (laid, out) = (red(), Film::new(&SIGN, &heights(&SIGN), (1.8, 0.0), Some(figure)).unwrap().apply(&red(), &under));
        let gone = laid.pixels().iter().zip(out.pixels()).map(|(a, b)| a.a - b.a).fold(0.0, f32::max);
        assert!(gone < 0.02, "{gone}");
    }

    #[test]
    fn no_line_of_the_color_of_the_surface_is_left_around_it() {
        // A green screen in a dark frame, filmed a little out of focus: it goes two pixels past its edges.
        let on = Warp::onto(&SIGN).unwrap().inverse().unwrap();
        let round = [0.1 / 1.8, 0.1];
        let board = |x: f64, y: f64| on.apply([x, y]).is_some_and(|q| {
            let past = [0, 1].map(|i| (((q[i] - 0.5).abs() - 0.5 + round[i]) / round[i]).max(0.0));
            q.iter().all(|v| (0.0..=1.0).contains(v)) && past[0].hypot(past[1]) < 1.0
        });
        let (green, frame, hand) = ([0.1, 0.8, 0.2], [0.07, 0.07, 0.08], [0.8, 0.6, 0.5]);
        let under = gaussian_blur(
            &Frame::from_fn(W, H, |x, y| {
                let [r, g, b] = if x > 470 && y > 200 { hand } else if board(f64::from(x) + 0.5, f64::from(y) + 0.5) { green } else { frame };
                Rgba::rgb(r, g, b)
            }),
            1.0,
        );
        let plain = Film { hem: 1.0, ..Film::new(&SIGN, &heights(&SIGN), (1.8, 0.1), None).unwrap() };
        let place = Warp::placed([64.0, 36.0], [0.0; 2]);
        let laid = crate::laid::Laid { wide: 1.8, round: 0.1, ..crate::laid::Laid::plain(vec![crate::laid::Place::new(&Warp::onto(&SIGN).unwrap(), &place).unwrap()], true) };
        let laid = laid.apply(&Frame::filled(64, 36, Rgba::rgb(0.9, 0.1, 0.1)), W, H);
        // How much greener than it is red or blue the picture is.
        let most = |film: Option<&Film>| {
            let out = film.map_or_else(|| laid.clone(), |f| f.apply(&laid, &under));
            let greens = (0..W * H).filter(|i| !(i % W > 460 && i / W > 190)).map(|i| {
                let (o, f) = (out.get(i % W, i / W), under.get(i % W, i / W));
                let c = [o.r + f.r * (1.0 - o.a), o.g + f.g * (1.0 - o.a), o.b + f.b * (1.0 - o.a)];
                c[1] - c[0].max(c[2])
            });
            greens.fold(0.0, f32::max)
        };
        assert!(most(None) > 0.15 && most(Some(&plain)) < 0.03, "{} then {}", most(None), most(Some(&plain)));
        // A hand that holds it stays as it is, and a picture that lets the surface be seen too.
        let out = plain.apply(&laid, &under);
        assert!(out.pixels().iter().all(|p| p.r.min(p.g).min(p.b) > -0.02 && p.a <= 1.0));
        let hand = (210..280).flat_map(|y| (505..530).map(move |x| (x, y))).map(|(x, y)| { let (o, l, f) = (out.get(x, y), laid.get(x, y), under.get(x, y)); let by = o.a - l.a; (o.r - l.r - by * f.r).abs().max((o.g - l.g - by * f.g).abs()).max((o.b - l.b - by * f.b).abs()) }).fold(0.0, f32::max);
        assert!(hand < 0.05, "{hand}");
        let none = plain.apply(&Frame::filled(W, H, Rgba::TRANSPARENT), &under);
        assert!(none.pixels().iter().all(|p| p.r.abs().max(p.g.abs()).max(p.b.abs()) < 1e-6 && p.a == 0.0));
    }

    #[test]
    fn it_is_in_the_light_of_the_surface() {
        // The right half of the sign is in the shade; a lamp shines on a place of it.
        let under = Frame::from_fn(W, H, |x, y| match (x, y) {
            (190..=210, 170..=190) => Rgba::rgb(1.0, 1.0, 1.0),
            _ if x < 320 => Rgba::rgb(0.6, 0.6, 0.6),
            _ => Rgba::rgb(0.3, 0.3, 0.3),
        });
        let film = |light: f32, shine: f32| Film { light, shine, tones: [[0.6; 3], [0.6; 3]], ..Film::new(&SIGN, &heights(&SIGN), (1.8, 0.0), None).unwrap() };
        let out = film(1.0, 0.0).apply(&red(), &under);
        assert!((out.get(250, 180).r - 0.9).abs() < 0.01 && (out.get(400, 180).r - 0.45).abs() < 0.01);
        let out = film(0.5, 0.0).apply(&red(), &under);
        assert!((out.get(400, 180).r - 0.675).abs() < 0.01 && (out.get(400, 180).a - 1.0).abs() < 1e-3);
        let out = film(0.0, 1.0).apply(&red(), &under);
        assert!((out.get(200, 180).g - (0.1 + 0.4 * 0.9)).abs() < 0.01 && (out.get(400, 180).g - 0.1).abs() < 0.01);
    }
}
