//! Stabilization of a shaky camera.
//!
//! The clip is analyzed once ([`crate::tracking::CameraTracker`]): the camera's motion is measured
//! at each source frame, as the overall motion of the frame (position, size, rotation), objects
//! that move on their own being left out. At render time, that path is smoothed (or held still:
//! the tripod mode) and the frame is moved back onto it, with a zoom that keeps the edges brought
//! into the frame out of sight.
//!
//! The analysis follows the source frames, not the clip's timing: trimming, splitting or
//! changing the clip's speed keeps it valid. Everything is measured in frame heights from the
//! center, like the windows, so the reduced preview gives the same picture as the export.

use rveg_core::i18n::{n_, tr};
use rveg_core::window::Motion;
use serde::{Deserialize, Serialize};

use crate::Frame;

/// How the camera's path is corrected.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StabilizeMode {
    /// The shakes go, the intended moves (pans, travelling) stay, smoothed.
    #[default]
    Smooth,
    /// The camera seems fixed on a tripod: no motion at all.
    Tripod,
}

impl StabilizeMode {
    pub const ALL: [StabilizeMode; 2] = [StabilizeMode::Smooth, StabilizeMode::Tripod];

    pub fn label(self) -> &'static str {
        tr(match self {
            StabilizeMode::Smooth => n_("Smooth motion"),
            StabilizeMode::Tripod => n_("Tripod"),
        })
    }
}

/// Zoom beyond which the stabilized picture loses too much: the edges are left visible.
pub const MAX_FILL: f32 = 1.6;

/// Margin kept inside the source (frame heights), so no transparent edge pixel shows.
const MARGIN: f32 = 0.002;

/// Stabilization of a clip: its settings and the analysis of its source.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Stabilize {
    pub enabled: bool,
    pub mode: StabilizeMode,
    /// Smoothing of the camera's path, in seconds (smooth mode): the longer, the steadier.
    pub smoothing: f32,
    /// Also corrected besides the position: the rotation and the size (zoom) of the frame.
    pub rotation: bool,
    pub scale: bool,
    /// Zooms in to keep the edges out of the frame (otherwise they show, transparent).
    pub crop: bool,
    /// Analysis: the first analyzed source frame, the source's frame rate and aspect ratio.
    pub first: i64,
    pub fps: f64,
    pub aspect: f32,
    /// The camera's motion at each source frame from `first`: the motion of the scene since that
    /// frame.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub path: Vec<Motion>,
    /// The zoom that hides the edges over the whole clip ([`Stabilize::refresh`]).
    pub fill: f32,
}

impl Default for Stabilize {
    fn default() -> Stabilize {
        Stabilize { enabled: true, mode: StabilizeMode::Smooth, smoothing: 1.0, rotation: true, scale: true, crop: true, first: 0, fps: 30.0, aspect: 16.0 / 9.0, path: Vec::new(), fill: 1.0 }
    }
}

/// Components that are averaged: position, logarithm of the size, angle.
fn parts(m: &Motion) -> [f64; 4] {
    [m.x as f64, m.y as f64, (m.scale.max(1e-6) as f64).ln(), m.angle as f64]
}

fn from_parts(p: [f64; 4]) -> Motion {
    Motion { x: p[0] as f32, y: p[1] as f32, scale: p[2].exp() as f32, angle: p[3] as f32 }
}

impl Stabilize {
    pub fn analyzed(&self) -> bool {
        !self.path.is_empty()
    }

    /// Changes the picture.
    pub fn active(&self) -> bool {
        self.enabled && self.analyzed()
    }

    /// Position `pos` (in source frames) as an index of the path.
    fn index(&self, pos: f64) -> f64 {
        (pos - self.first as f64).clamp(0.0, (self.path.len().max(1) - 1) as f64)
    }

    /// The camera's motion at source position `pos` (in frames, fractional).
    pub fn camera(&self, pos: f64) -> Motion {
        let i = self.index(pos);
        let i0 = i.floor() as usize;
        let i1 = (i0 + 1).min(self.path.len() - 1);
        let t = (i - i0 as f64) as f32;
        let (a, b) = (&self.path[i0], &self.path[i1]);
        let l = |x: f32, y: f32| x + (y - x) * t;
        Motion { x: l(a.x, b.x), y: l(a.y, b.y), scale: l(a.scale, b.scale), angle: l(a.angle, b.angle) }
    }

    /// The camera's path once corrected, at source position `pos`: smoothed over `smoothing`
    /// seconds, or still at its average (tripod).
    ///
    /// The smoothing fits a line to the nearby path, weighted by a Gaussian: inside the clip it
    /// is a plain Gaussian average, and at its ends a pan keeps its pace instead of bending.
    pub fn steady(&self, pos: f64) -> Motion {
        let n = self.path.len();
        let i = self.index(pos);
        let (lo, hi, sigma) = match self.mode {
            StabilizeMode::Tripod => (0, n - 1, None),
            StabilizeMode::Smooth => {
                let sigma = (self.smoothing.max(0.0) as f64 * self.fps).max(0.5);
                let reach = (3.0 * sigma).ceil();
                ((i - reach).floor().max(0.0) as usize, ((i + reach).ceil() as usize).min(n - 1), Some(sigma))
            }
        };
        // Weighted sums: of the weights, of the offsets and their squares, of the values and the
        // values times the offsets.
        let (mut s0, mut s1, mut s2) = (0.0f64, 0.0f64, 0.0f64);
        let (mut t0, mut t1) = ([0.0f64; 4], [0.0f64; 4]);
        for k in lo..=hi {
            let x = k as f64 - i;
            let w = sigma.map_or(1.0, |s| (-x * x / (2.0 * s * s)).exp());
            let p = parts(&self.path[k]);
            (s0, s1, s2) = (s0 + w, s1 + w * x, s2 + w * x * x);
            for c in 0..4 {
                t0[c] += w * p[c];
                t1[c] += w * x * p[c];
            }
        }
        let det = s0 * s2 - s1 * s1;
        let line = sigma.is_some() && det > 1e-9 * s0 * s0;
        from_parts(std::array::from_fn(|c| if line { (s2 * t0[c] - s1 * t1[c]) / det } else { t0[c] / s0.max(1e-12) }))
    }

    /// Correction at source position `pos`: where each point of the frame goes so that the
    /// camera follows its steady path (without the zoom that hides the edges).
    pub fn correction(&self, pos: f64) -> Motion {
        let camera = self.camera(pos);
        let mut steady = self.steady(pos);
        if !self.rotation {
            steady.angle = camera.angle;
        }
        if !self.scale {
            steady.scale = camera.scale;
        }
        camera.inverse().then(&steady)
    }

    /// The zoom applied on top of the correction.
    pub fn zoom(&self) -> f32 {
        if self.crop { self.fill.clamp(1.0, MAX_FILL) } else { 1.0 }
    }

    /// For each point of the stabilized frame, the point of the source frame to read, at source
    /// position `pos`; `None` when the picture doesn't change.
    pub fn inverse_at(&self, pos: f64) -> Option<Motion> {
        if !self.active() {
            return None;
        }
        let z = Motion { scale: self.zoom(), ..Motion::IDENTITY };
        Some(self.correction(pos).then(&z).inverse())
    }

    /// Computes [`Stabilize::fill`] again, after the analysis or a change of settings.
    pub fn refresh(&mut self) {
        if !self.analyzed() {
            self.fill = 1.0;
            return;
        }
        let (n, first) = (self.path.len(), self.first);
        self.fill = (0..n).map(|k| needed_zoom(&self.correction((first + k as i64) as f64), self.aspect)).fold(1.0f32, f32::max);
    }

    /// The edges stay visible: the zoom needed exceeds [`MAX_FILL`].
    pub fn too_shaky(&self) -> bool {
        self.crop && self.fill > MAX_FILL
    }
}

/// Smallest zoom (1 to [`MAX_FILL`], a little more when it isn't enough) for which the corrected
/// frame `k` covers the whole frame of aspect ratio `aspect`.
fn needed_zoom(k: &Motion, aspect: f32) -> f32 {
    let inv = k.inverse();
    // The outermost samples, a little inside the edges, must read inside the source.
    let (a, b) = (aspect * 0.5 - MARGIN, 0.5 - MARGIN);
    let corners = [[-a, -b], [a, -b], [a, b], [-a, b]];
    let covers = |z: f32| {
        corners.iter().all(|c| {
            let p = inv.apply([c[0] / z, c[1] / z]);
            p[0].abs() <= a + 1e-6 && p[1].abs() <= b + 1e-6
        })
    };
    if covers(1.0) {
        return 1.0;
    }
    let cap = MAX_FILL * 1.25;
    if !covers(cap) {
        return cap;
    }
    let (mut lo, mut hi) = (1.0f32, cap);
    for _ in 0..24 {
        let mid = 0.5 * (lo + hi);
        if covers(mid) {
            hi = mid;
        } else {
            lo = mid;
        }
    }
    hi
}

/// The stabilized frame: each pixel reads the source at `inverse` of its position (frame heights
/// from the center), transparent outside.
pub fn warp(frame: &Frame, inverse: &Motion) -> Frame {
    let (w, h) = frame.size();
    let (wf, hf) = (w as f32, h as f32);
    Frame::from_fn(w, h, |x, y| {
        let u = (x as f32 + 0.5 - wf * 0.5) / hf;
        let v = (y as f32 + 0.5 - hf * 0.5) / hf;
        let p = inverse.apply([u, v]);
        frame.sample(p[0] * hf + wf * 0.5, p[1] * hf + hf * 0.5)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Rgba;

    fn shaky(n: usize) -> Stabilize {
        // A slow pan to the right, with shakes and a little rotation.
        let path = (0..n)
            .map(|k| {
                let t = k as f32;
                Motion { x: 0.004 * t + 0.02 * (t * 1.7).sin(), y: 0.015 * (t * 2.3).cos(), scale: 1.0 + 0.01 * (t * 0.9).sin(), angle: 1.5 * (t * 1.3).sin() }
            })
            .collect();
        let mut s = Stabilize { path, first: 10, fps: 25.0, ..Stabilize::default() };
        s.refresh();
        s
    }

    #[test]
    fn smoothing_keeps_the_pan_and_removes_the_shakes() {
        let s = shaky(100);
        let jitter = |f: &dyn Fn(f64) -> Motion| (11..109).map(|i| {
            let (a, b, c) = (f(i as f64 - 1.0), f(i as f64), f(i as f64 + 1.0));
            (a.x + c.x - 2.0 * b.x).abs()
        }).fold(0.0f32, f32::max);
        let camera = jitter(&|p| s.camera(p));
        let steady = jitter(&|p| s.steady(p));
        assert!(steady < camera * 0.05, "{steady} vs {camera}");
        // The pan stays: the steady path still travels with the camera.
        let travel = s.steady(100.0).x - s.steady(20.0).x;
        assert!((travel - 0.004 * 80.0).abs() < 0.02, "{travel}");
        // Tripod: the same place all along.
        let tripod = Stabilize { mode: StabilizeMode::Tripod, ..s.clone() };
        assert_eq!(tripod.steady(15.0), tripod.steady(90.0));
    }

    #[test]
    fn the_corrected_frame_follows_the_steady_path_and_the_zoom_hides_the_edges() {
        let s = shaky(100);
        for pos in [10.0, 37.5, 109.0] {
            // A point of the scene, seen where the camera put it, goes where the steady camera
            // would have put it.
            let scene = [0.1, -0.2];
            let seen = s.camera(pos).apply(scene);
            let fixed = s.correction(pos).apply(seen);
            let wanted = s.steady(pos).apply(scene);
            assert!((fixed[0] - wanted[0]).abs() < 1e-4 && (fixed[1] - wanted[1]).abs() < 1e-4);
        }
        assert!(s.fill > 1.0 && s.fill < MAX_FILL, "{}", s.fill);
        // With that zoom, every frame is covered: no transparent pixel.
        let src = Frame::filled(640, 360, Rgba::rgb(0.5, 0.5, 0.5));
        for k in (0..100).step_by(3) {
            let out = warp(&src, &s.inverse_at((s.first + k) as f64).unwrap());
            assert!(out.pixels().iter().all(|p| p.a > 0.999), "frame {k}");
        }
        // Without it, the edges show.
        let open = Stabilize { crop: false, ..s.clone() };
        let out = warp(&src, &open.inverse_at(60.0).unwrap());
        assert!(out.pixels().iter().any(|p| p.a < 0.5));
        // Disabled or not analyzed: nothing changes.
        assert!(Stabilize { enabled: false, ..s.clone() }.inverse_at(60.0).is_none());
        assert!(Stabilize::default().inverse_at(60.0).is_none());
    }

    #[test]
    fn a_still_camera_needs_no_zoom_and_changes_nothing() {
        let mut s = Stabilize { path: vec![Motion::IDENTITY; 20], ..Stabilize::default() };
        s.refresh();
        assert_eq!(s.fill, 1.0);
        let src = Frame::from_fn(32, 18, |x, y| Rgba::rgb(x as f32 / 31.0, y as f32 / 17.0, 0.3));
        let out = warp(&src, &s.inverse_at(5.0).unwrap());
        let err = out.pixels().iter().zip(src.pixels()).fold(0.0f32, |m, (a, b)| m.max((a.r - b.r).abs()).max((a.a - b.a).abs()));
        assert!(err < 1e-5, "{err}");
    }
}
