//! A picture laid flat on a surface seen in perspective: a screen, a sign, a door, the side of a car.
//!
//! Where the surface is comes from its four corners ([`rveg_core::plane::Warp`]). The picture is averaged over
//! each pixel of the result, as much as it is shrunk there: more on the far side of the surface than on the
//! near one. Its edges and those of the surface are as soft as a pixel, whatever their angle.

use rveg_core::plane::Warp;

use crate::optics::{to_display, to_linear};
use crate::transition::par_frame;
use crate::{Frame, Rgba};

/// Most samples across a pixel: what is shrunk more than twice as much would sparkle.
const MOST: f32 = 8.0;
/// The same along the way the surface goes while the shutter is open: its places already average them.
const MOST_ALONG: f32 = 3.0;
/// Most places averaged while the shutter is open.
pub const MOST_PLACES: u32 = 64;

/// Where a picture is at an instant.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Place {
    /// From the pixels of the result to the surface (0 to 1 across it and down it).
    surface: [f32; 9],
    /// From the surface to the pixels of the picture: x = a·u + b·v + c, then y.
    picture: [f32; 6],
}

impl Place {
    /// `surface` brings the surface to the result, `picture` brings it to the picture, which it does not put
    /// in perspective. `None`: the surface is seen edge on.
    pub fn new(surface: &Warp, picture: &Warp) -> Option<Place> {
        let (back, p) = (surface.inverse()?.0, picture.0);
        let fine = back.iter().chain(&p).all(|v| v.is_finite());
        fine.then(|| Place { surface: back.map(|v| v as f32), picture: [p[0], p[1], p[2], p[3], p[4], p[5]].map(|v| v as f32) })
    }

    fn numbers(&self) -> impl Iterator<Item = f32> + '_ {
        self.surface.iter().chain(&self.picture).copied()
    }
}

/// A picture on a surface.
#[derive(Clone, Debug, PartialEq)]
pub struct Laid {
    /// One after the other while the shutter is open.
    pub places: Vec<Place>,
    /// What goes beyond the edges of the surface is cut.
    pub cut: bool,
    /// How many times wider than high the surface is.
    pub wide: f32,
    /// The radius of its corners, for a height of 1.
    pub round: f32,
    /// How wide its edges fade, and those of the picture, for a height of 1.
    pub soft: f32,
}

impl Laid {
    /// Numbers in [`table`](Self::table) for each place.
    pub const NUMBERS: usize = 15;

    /// On a surface as high as wide, its edges sharp.
    pub fn plain(places: Vec<Place>, cut: bool) -> Laid {
        Laid { places, cut, wide: 1.0, round: 0.0, soft: 0.0 }
    }

    fn edges(&self) -> Edges {
        // Edges that fade are round all along the way.
        let most = 0.5 * self.wide.min(1.0);
        Edges { cut: self.cut, wide: self.wide, round: self.round.max(self.soft).clamp(0.0, most), soft: self.soft.max(0.0) }
    }

    fn most(&self) -> f32 {
        if self.places.len() > 1 { MOST_ALONG } else { MOST }
    }

    /// The settings of the pass `lay`, and its table.
    pub fn params(&self) -> [f32; 6] {
        let e = self.edges();
        [self.places.len() as f32, self.most(), if e.cut { 1.0 } else { 0.0 }, e.wide, e.round, e.soft]
    }

    pub fn table(&self) -> Vec<f32> {
        self.places.iter().flat_map(Place::numbers).collect()
    }

    /// `src` on the surface, in a result of `width` × `height` pixels, clear around it.
    pub fn apply(&self, src: &Frame, width: u32, height: u32) -> Frame {
        let along = self.places.len() > 1;
        // A trail averages light, as on a sensor.
        let light = along.then(|| {
            let mut light = src.clone();
            to_linear(&mut light);
            light
        });
        let src = light.as_ref().unwrap_or(src);
        let share = 1.0 / self.places.len().max(1) as f32;
        let (most, edges) = (self.most(), self.edges());
        let mut out = par_frame(width, height, |x, y| {
            let (x, y) = (x as f32 + 0.5, y as f32 + 0.5);
            self.places.iter().fold(Rgba::TRANSPARENT, |sum, p| sum + pixel(src, p, [x, y], most, &edges)).scale(share)
        });
        if along {
            to_display(&mut out);
        }
        out
    }
}

/// The edges of a surface ([`Laid`]).
struct Edges {
    cut: bool,
    wide: f32,
    round: f32,
    soft: f32,
}

/// How much is seen of a pixel `inside` pixels from an edge that fades over `soft` of them (`laid_fade` in WGSL).
fn fade(inside: f32, soft: f32) -> f32 {
    let t = ((inside + 0.5) / (1.0 + soft)).clamp(0.0, 1.0);
    t + (t * t * (3.0 - 2.0 * t) - t) * (soft / (1.0 + soft))
}

/// The pixel centered at (`x`, `y`) (`laid_pixel` in WGSL).
fn pixel(src: &Frame, p: &Place, [x, y]: [f32; 2], most: f32, e: &Edges) -> Rgba {
    let (h, a) = (&p.surface, &p.picture);
    let w = h[6] * x + h[7] * y + h[8];
    if w <= 1e-8 {
        return Rgba::TRANSPARENT;
    }
    let (u, v) = ((h[0] * x + h[1] * y + h[2]) / w, (h[3] * x + h[4] * y + h[5]) / w);
    // How fast they change from a pixel of the result to the next: across, and down.
    let (ux, uy) = ((h[0] - h[6] * u) / w, (h[1] - h[7] * u) / w);
    let (vx, vy) = ((h[3] - h[6] * v) / w, (h[4] - h[7] * v) / w);
    let (sx, sy) = (a[0] * u + a[1] * v + a[2], a[3] * u + a[4] * v + a[5]);
    let (xx, xy) = (a[0] * ux + a[1] * vx, a[0] * uy + a[1] * vy);
    let (yx, yy) = (a[3] * ux + a[4] * vx, a[3] * uy + a[4] * vy);
    let (sw, sh) = (src.width() as f32, src.height() as f32);
    // How far the edges are, in pixels of the result.
    let far = |d: f32, gx: f32, gy: f32| d / (gx * gx + gy * gy).sqrt().max(1e-12);
    let (soft_u, soft_v) = (far(e.soft / e.wide, ux, uy), far(e.soft, vx, vy));
    let mut cover = fade(far(sx.min(sw - sx), xx, xy), soft_u).min(fade(far(sy.min(sh - sy), yx, yy), soft_v));
    if e.cut {
        // How far into the square around the circle of a corner.
        let (cu, cv) = ((u - 0.5).abs() * e.wide - 0.5 * e.wide + e.round, (v - 0.5).abs() - 0.5 + e.round);
        if cu > 0.0 && cv > 0.0 {
            let long = (cu * cu + cv * cv).sqrt();
            let (nu, nv) = (cu / long * e.wide * (u - 0.5).signum(), cv / long * (v - 0.5).signum());
            let (gx, gy) = (nu * ux + nv * vx, nu * uy + nv * vy);
            cover = cover.min(fade(far(e.round - long, gx, gy), far(e.soft, gx, gy)));
        } else {
            cover = cover.min(fade(far(u.min(1.0 - u), ux, uy), soft_u)).min(fade(far(v.min(1.0 - v), vx, vy), soft_v));
        }
    }
    if cover <= 0.0 {
        return Rgba::TRANSPARENT;
    }
    let steep = (xx * xx + xy * xy).max(yx * yx + yy * yy).max((xx * xx + yx * yx).max(xy * xy + yy * yy)).sqrt();
    let n = (steep - 0.01).ceil().clamp(1.0, most);
    let mut sum = Rgba::TRANSPARENT;
    for j in 0..n as u32 {
        let dy = (j as f32 + 0.5) / n - 0.5;
        for i in 0..n as u32 {
            let dx = (i as f32 + 0.5) / n - 0.5;
            // Its edges are drawn above: here it goes on as it is there.
            let (px, py) = ((sx + dx * xx + dy * xy).clamp(0.5, (sw - 0.5).max(0.5)), (sy + dx * yx + dy * yy).clamp(0.5, (sh - 0.5).max(0.5)));
            sum = sum + src.sample(px, py);
        }
    }
    sum.scale(cover / (n * n))
}

#[cfg(test)]
mod tests {
    use rveg_core::plane::Quad;

    use super::*;

    const SEEN: Quad = [[40.0, 20.0], [150.0, 32.0], [140.0, 96.0], [52.0, 88.0]];

    fn place(corners: &Quad, w: u32, h: u32) -> Place {
        Place::new(&Warp::onto(corners).unwrap(), &Warp::placed([f64::from(w), f64::from(h)], [0.0; 2])).unwrap()
    }

    /// Red, green, white, blue: clockwise from the top left.
    fn quarters(w: u32, h: u32) -> Frame {
        Frame::from_fn(w, h, |x, y| match (x < w / 2, y < h / 2) {
            (true, true) => Rgba::rgb(1.0, 0.0, 0.0),
            (false, true) => Rgba::rgb(0.0, 1.0, 0.0),
            (false, false) => Rgba::WHITE,
            (true, false) => Rgba::rgb(0.0, 0.0, 1.0),
        })
    }

    #[test]
    fn each_corner_of_the_picture_is_on_its_corner_and_nothing_goes_past_the_edges() {
        let laid = Laid::plain(vec![place(&SEEN, 64, 36)], true);
        let out = laid.apply(&quarters(64, 36), 192, 108);
        let inwards = |k: usize| [0, 1].map(|i| (SEEN[k][i] + 0.12 * (SEEN[(k + 2) % 4][i] - SEEN[k][i])) as u32);
        for (k, color) in [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [1.0, 1.0, 1.0], [0.0, 0.0, 1.0]].into_iter().enumerate() {
            let [x, y] = inwards(k);
            let p = out.get(x, y);
            assert!([p.r, p.g, p.b].iter().zip(color).all(|(a, b)| (a - b).abs() < 1e-3) && p.a > 0.999, "{k}: {p:?}");
        }
        // As much of the result as the surface takes, its edges as soft as a pixel.
        let covered: f32 = out.pixels().iter().map(|p| p.a).sum();
        let wanted = 0.5 * rveg_core::plane::area(&SEEN) as f32;
        assert!((covered / wanted - 1.0).abs() < 0.004, "{covered} {wanted}");
        assert_eq!(out.get(10, 10), Rgba::TRANSPARENT);
    }

    #[test]
    fn a_picture_larger_than_the_surface_is_cut_or_goes_past_it() {
        // Twice as wide as the surface, in its middle.
        let wide = Warp::placed([32.0, 36.0], [16.0, 0.0]);
        let surface = Warp::onto(&SEEN).unwrap();
        let covered = |cut: bool| {
            let out = Laid::plain(vec![Place::new(&surface, &wide).unwrap()], cut).apply(&Frame::filled(64, 36, Rgba::WHITE), 192, 108);
            out.pixels().iter().map(|p| p.a).sum::<f32>()
        };
        let (cut, whole) = (covered(true), covered(false));
        assert!((cut / (0.5 * rveg_core::plane::area(&SEEN) as f32) - 1.0).abs() < 0.004 && whole > 1.7 * cut, "{cut} {whole}");
    }

    #[test]
    fn a_picture_shrunk_a_lot_does_not_sparkle() {
        // Lines of a pixel, ten times smaller: gray everywhere.
        let lines = Frame::from_fn(900, 600, |x, _| if x % 2 == 0 { Rgba::WHITE } else { Rgba::rgb(0.0, 0.0, 0.0) });
        let out = Laid::plain(vec![place(&SEEN, 900, 600)], true).apply(&lines, 192, 108);
        for p in out.pixels().iter().filter(|p| p.a > 0.999) {
            assert!((p.r - 0.5).abs() < 0.13, "{p:?}");
        }
    }

    #[test]
    fn it_leaves_a_trail_while_the_shutter_is_open() {
        let to = SEEN.map(|[x, y]| [x + 20.0, y]);
        let places = (0..20).map(|k| f64::from(k) / 19.0).map(|t| place(&std::array::from_fn(|k| [SEEN[k][0] + t * (to[k][0] - SEEN[k][0]), SEEN[k][1]]), 64, 36)).collect();
        let out = Laid::plain(places, true).apply(&Frame::filled(64, 36, Rgba::WHITE), 192, 108);
        // Half way through the trail, on its left edge.
        let left = out.get(56, 55).a;
        assert!((0.3..0.7).contains(&left), "{left}");
        assert!(out.get(100, 55).a > 0.999);
    }

    #[test]
    fn a_surface_seen_edge_on_shows_nothing() {
        assert_eq!(Warp::onto(&[[0.0, 0.0], [10.0, 0.0], [20.0, 0.0], [30.0, 0.0]]), None);
        // The eye goes past a part of it: only what is in front shows.
        let near: Quad = [[20.0, 40.0], [120.0, 50.0], [121.0, 52.0], [20.0, 90.0]];
        let out = Laid::plain(vec![place(&near, 64, 36)], false).apply(&Frame::filled(64, 36, Rgba::WHITE), 192, 108);
        assert!(out.pixels().iter().all(|p| p.a.is_finite()) && out.get(185, 20).a == 0.0);
    }

    #[test]
    fn its_corners_are_round_and_its_edges_fade() {
        let (corners, wide): (Quad, f32) = ([[20.0, 10.0], [180.0, 10.0], [180.0, 90.0], [20.0, 90.0]], 2.0);
        let on = |round: f32, soft: f32| Laid { wide, round, soft, ..Laid::plain(vec![place(&corners, 64, 32)], true) }.apply(&Frame::filled(64, 32, Rgba::WHITE), 200, 100);
        let covered = |f: &Frame| f.pixels().iter().map(|p| p.a).sum::<f32>();
        // A quarter of a circle in each corner, whatever its proportions: 20 pixels of radius.
        let round = on(0.25, 0.0);
        let missing = 160.0 * 80.0 - covered(&round);
        assert!((missing / ((4.0 - std::f32::consts::PI) * 400.0) - 1.0).abs() < 0.02, "{missing}");
        assert!(round.get(21, 11).a == 0.0 && round.get(40, 11).a > 0.999 && round.get(21, 30).a > 0.999 && round.get(26, 16).a > 0.999);
        // They fade inwards over 16 pixels.
        let soft = on(0.0, 0.2);
        let across: Vec<f32> = (18..40).map(|x| soft.get(x, 50).a).collect();
        assert!(across.is_sorted() && across[0] == 0.0 && across[20] > 0.999 && (0.35..0.65).contains(&across[10]), "{across:?}");
        assert!(soft.get(22, 12).a < 0.02 && soft.get(100, 50).a > 0.999);
    }
}
