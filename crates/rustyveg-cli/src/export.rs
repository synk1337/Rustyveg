//! Exports sans dépendance : PNG (voir `rveg_video::png`) et vidéo brute Y4M.
//!
//! Le vrai produit passera par FFmpeg pour l'encodage (H.264/HEVC/ProRes…) ; ces formats simples
//! suffisent à vérifier le moteur et se lisent partout (VLC et mpv lisent le Y4M).

use std::io::{self, Write};

use rveg_core::FrameRate;
use rveg_video::{Frame, Rgba};

pub use rveg_video::png::png;

// ---------------------------------------------------------------------------------------------
// Y4M

/// Écrit l'en-tête d'un flux YUV4MPEG2 (4:2:0, BT.601 plage limitée).
pub fn y4m_header(out: &mut impl Write, width: u32, height: u32, rate: FrameRate) -> io::Result<()> {
    writeln!(out, "YUV4MPEG2 W{width} H{height} F{}:{} Ip A1:1 C420jpeg XCOLORRANGE=LIMITED", rate.num, rate.den)
}

pub fn y4m_frame(out: &mut impl Write, frame: &Frame) -> io::Result<()> {
    let (w, h) = (frame.width() as usize, frame.height() as usize);
    let rgb = frame.to_rgb8(Rgba::BLACK);
    let px = |x: usize, y: usize| {
        let i = (y * w + x) * 3;
        (rgb[i] as f32 / 255.0, rgb[i + 1] as f32 / 255.0, rgb[i + 2] as f32 / 255.0)
    };
    let mut y_plane = Vec::with_capacity(w * h);
    for y in 0..h {
        for x in 0..w {
            let (r, g, b) = px(x, y);
            y_plane.push((16.0 + 65.481 * r + 128.553 * g + 24.966 * b).round() as u8);
        }
    }
    let (mut u_plane, mut v_plane) = (Vec::with_capacity(w * h / 4), Vec::with_capacity(w * h / 4));
    for y in (0..h).step_by(2) {
        for x in (0..w).step_by(2) {
            let (mut r, mut g, mut b) = (0.0, 0.0, 0.0);
            for (dx, dy) in [(0, 0), (1, 0), (0, 1), (1, 1)] {
                let c = px((x + dx).min(w - 1), (y + dy).min(h - 1));
                (r, g, b) = (r + c.0 / 4.0, g + c.1 / 4.0, b + c.2 / 4.0);
            }
            u_plane.push((128.0 - 37.797 * r - 74.203 * g + 112.0 * b).round() as u8);
            v_plane.push((128.0 + 112.0 * r - 93.786 * g - 18.214 * b).round() as u8);
        }
    }
    out.write_all(b"FRAME\n")?;
    out.write_all(&y_plane)?;
    out.write_all(&u_plane)?;
    out.write_all(&v_plane)
}

