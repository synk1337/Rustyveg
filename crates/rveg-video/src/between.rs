//! A picture made between two others of a video, once something else has said where each of its points
//! comes from in both ([`Ways`]): the AI engine of the editor, for slow motion. The points themselves are
//! those of the two pictures, with all their depth, their light beyond white and their transparency.
//!
//! On the GPU: the `between` kernel.

use crate::frame::{Frame, Rgba};
use crate::transition::par_frame;

/// Where each point of a picture comes from in the two around it, on a grid that covers it.
#[derive(Clone, Debug, PartialEq)]
pub struct Ways {
    pub width: usize,
    pub height: usize,
    /// How many places the picture covers: the last ones may go beyond its edges.
    pub covered: [f32; 2],
    /// For each place of the grid, in lines: how far across and down it is read in the first picture, the
    /// same in the second one (in places of the grid), then how much of the first one there is (0 to 1).
    pub places: Vec<f32>,
}

/// Numbers for each place.
pub const EACH: usize = 5;

impl Ways {
    /// `None` if there are not as many numbers as it takes.
    pub fn new(width: usize, height: usize, covered: [f32; 2], places: Vec<f32>) -> Option<Ways> {
        (width > 0 && height > 0 && places.len() == width * height * EACH && covered.iter().all(|c| *c > 0.0)).then_some(Ways { width, height, covered, places })
    }

    /// Settings of the `between` kernel; its table is `places`.
    pub fn params(&self) -> Vec<f32> {
        vec![self.width as f32, self.height as f32, self.covered[0], self.covered[1]]
    }

    /// Memory it takes (bytes).
    pub fn bytes(&self) -> usize {
        std::mem::size_of_val(&self.places[..])
    }

    /// The numbers at a point, in places of the grid from the center of the first one.
    fn at(&self, x: f32, y: f32) -> [f32; EACH] {
        let (x, y) = (x.clamp(0.0, (self.width - 1) as f32), y.clamp(0.0, (self.height - 1) as f32));
        let (x0, y0) = (x.floor(), y.floor());
        let (tx, ty) = (x - x0, y - y0);
        let (x0, y0) = (x0 as usize, y0 as usize);
        let (x1, y1) = ((x0 + 1).min(self.width - 1), (y0 + 1).min(self.height - 1));
        let place = |x: usize, y: usize| &self.places[(y * self.width + x) * EACH..][..EACH];
        let (a, b, c, d) = (place(x0, y0), place(x1, y0), place(x0, y1), place(x1, y1));
        std::array::from_fn(|k| (a[k] * (1.0 - tx) + b[k] * tx) * (1.0 - ty) + (c[k] * (1.0 - tx) + d[k] * tx) * ty)
    }

    /// The picture (`between` in WGSL): the points of `a` and `b` (same size) brought where they are seen.
    pub fn picture(&self, a: &Frame, b: &Frame) -> Frame {
        let (w, h) = a.size();
        let (sx, sy) = (w as f32 / self.covered[0], h as f32 / self.covered[1]);
        par_frame(w, h, |x, y| {
            let (px, py) = (x as f32 + 0.5, y as f32 + 0.5);
            let [ax, ay, bx, by, first] = self.at(px / sx - 0.5, py / sy - 0.5);
            sample_edge(b, px + bx * sx, py + by * sy).lerp(sample_edge(a, px + ax * sx, py + ay * sy), first)
        })
    }
}

/// Bilinear sampling where the edges of the picture go on beyond it (`sample_a_edge` in WGSL).
fn sample_edge(f: &Frame, x: f32, y: f32) -> Rgba {
    let (fx, fy) = ((x - 0.5).clamp(-1.0, f.width() as f32), (y - 0.5).clamp(-1.0, f.height() as f32));
    let (x0, y0) = (fx.floor(), fy.floor());
    let (tx, ty) = (fx - x0, fy - y0);
    let (x0, y0) = (x0 as i64, y0 as i64);
    let top = f.get_clamped(x0, y0).lerp(f.get_clamped(x0 + 1, y0), tx);
    let bottom = f.get_clamped(x0, y0 + 1).lerp(f.get_clamped(x0 + 1, y0 + 1), tx);
    top.lerp(bottom, ty)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A column of light at `x`, as wide as a pixel, half transparent and beyond white.
    fn column(x: u32) -> Frame {
        Frame::from_fn(16, 8, |i, _| if i == x { Rgba { r: 1.5, g: 0.5, b: 0.0, a: 0.5 } } else { Rgba::TRANSPARENT })
    }

    #[test]
    fn points_come_from_where_they_are_said_to() {
        // On its way from 4 to 8: a quarter of it done, the column is at 5. Places of two points: half as far.
        let places = |first: f32| [-0.5, 0.0, 1.5, 0.0, first].repeat(8 * 4);
        let ways = |first: f32| Ways::new(8, 4, [8.0, 4.0], places(first)).unwrap();
        for first in [1.0, 0.0, 0.3] {
            let seen = ways(first).picture(&column(4), &column(8));
            for x in 1..12 {
                let (got, want) = (seen.get(x, 3), column(5).get(x, 3));
                assert!((got.r - want.r).abs() < 1e-5 && (got.a - want.a).abs() < 1e-5, "{first}: {got:?} for {want:?} at {x}");
            }
        }
        // Only one of them is believed.
        assert_eq!(ways(1.0).picture(&column(4), &column(0)).get(5, 3), column(5).get(5, 3));
    }

    #[test]
    fn beyond_the_edges_they_go_on() {
        let ways = Ways::new(1, 1, [1.0, 1.0], vec![-3.0, 0.0, 0.0, 0.0, 1.0]).unwrap();
        let a = Frame::from_fn(4, 2, |x, _| Rgba::rgb(x as f32, 0.0, 0.0));
        assert!((0..4).all(|x| ways.picture(&a, &a).get(x, 1).r == 0.0), "the first column, as far as one looks");
        assert_eq!(Ways::new(2, 1, [2.0, 1.0], vec![0.0; 9]), None);
    }
}
