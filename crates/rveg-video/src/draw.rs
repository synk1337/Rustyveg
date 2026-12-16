//! Primitives de dessin anti-crénelées (générateurs, titres, graphiques de la démo).

use crate::{Frame, Rgba};

/// Rectangle plein `[x0, x1) × [y0, y1)` en pixels entiers.
pub fn fill_rect(frame: &mut Frame, x0: i64, y0: i64, x1: i64, y1: i64, color: Rgba) {
    let (w, h) = (frame.width() as i64, frame.height() as i64);
    for y in y0.max(0)..y1.min(h) {
        for x in x0.max(0)..x1.min(w) {
            let below = frame.get(x as u32, y as u32);
            frame.set(x as u32, y as u32, color.over(below));
        }
    }
}

/// Disque plein, bord anti-crénelé.
pub fn fill_circle(frame: &mut Frame, cx: f32, cy: f32, radius: f32, color: Rgba) {
    cover(frame, cx - radius, cy - radius, cx + radius, cy + radius, color, |px, py| {
        radius - ((px - cx).powi(2) + (py - cy).powi(2)).sqrt()
    });
}

/// Cercle (anneau) d'épaisseur `width`.
pub fn stroke_circle(frame: &mut Frame, cx: f32, cy: f32, radius: f32, width: f32, color: Rgba) {
    let r = radius + width;
    cover(frame, cx - r, cy - r, cx + r, cy + r, color, |px, py| {
        width / 2.0 - (((px - cx).powi(2) + (py - cy).powi(2)).sqrt() - radius).abs()
    });
}

/// Segment épais aux extrémités arrondies.
pub fn stroke_line(frame: &mut Frame, a: (f32, f32), b: (f32, f32), width: f32, color: Rgba) {
    let half = width / 2.0;
    let (dx, dy) = (b.0 - a.0, b.1 - a.1);
    let len2 = (dx * dx + dy * dy).max(1e-12);
    cover(
        frame,
        a.0.min(b.0) - half,
        a.1.min(b.1) - half,
        a.0.max(b.0) + half,
        a.1.max(b.1) + half,
        color,
        |px, py| {
            let t = (((px - a.0) * dx + (py - a.1) * dy) / len2).clamp(0.0, 1.0);
            let (qx, qy) = (a.0 + t * dx, a.1 + t * dy);
            half - ((px - qx).powi(2) + (py - qy).powi(2)).sqrt()
        },
    );
}

/// Ligne brisée (courbes de la démo).
pub fn polyline(frame: &mut Frame, points: &[(f32, f32)], width: f32, color: Rgba) {
    for pair in points.windows(2) {
        stroke_line(frame, pair[0], pair[1], width, color);
    }
}

/// Remplit les pixels de la boîte selon une distance signée (positive à l'intérieur) :
/// la couverture d'un pixel vaut `clamp(distance + 0.5, 0, 1)`.
fn cover(
    frame: &mut Frame,
    x0: f32,
    y0: f32,
    x1: f32,
    y1: f32,
    color: Rgba,
    signed_distance: impl Fn(f32, f32) -> f32,
) {
    let (w, h) = (frame.width() as i64, frame.height() as i64);
    let (xa, xb) = ((x0.floor() as i64 - 1).max(0), (x1.ceil() as i64 + 1).min(w));
    let (ya, yb) = ((y0.floor() as i64 - 1).max(0), (y1.ceil() as i64 + 1).min(h));
    for y in ya..yb {
        for x in xa..xb {
            let coverage = (signed_distance(x as f32 + 0.5, y as f32 + 0.5) + 0.5).clamp(0.0, 1.0);
            if coverage > 0.0 {
                let below = frame.get(x as u32, y as u32);
                frame.set(x as u32, y as u32, color.scale(coverage).over(below));
            }
        }
    }
}
