//! Where a video changes shot: its cuts, found by comparing each frame with the one before.
//!
//! The file is read once from beginning to end by FFmpeg, shrunk to a few pixels: a minute of
//! video takes a second or two. A cut is a change much stronger than those around it: fast
//! camera moves change every frame, a cut only one. A flash of light (an explosion, a camera)
//! changes everything too, but the picture comes back right after: it is not a cut.

use std::io::Read;
use std::path::Path;
use std::process::Stdio;

use rveg_core::i18n::tr;

use crate::input::Input;
use crate::probe::VideoInfo;
use crate::tools::{NO_FFMPEG, command, tools};

/// Size of the frames compared.
pub const W: usize = 16;
pub const H: usize = 9;
const SIZE: usize = W * H * 3;
/// Frames on each side that a cut must stand out from.
const AROUND: usize = 12;
/// Smallest change of a cut, and how many times the changes around it (0..255).
const LEAST: f32 = 14.0;
const TIMES: f32 = 3.5;
/// A flash is over within this time (s).
const FLASH: f64 = 0.2;

/// Red, green and blue of each of its pixels.
pub type Small = Vec<u8>;

/// Average difference between two small frames, 0..255.
fn difference(a: &[u8], b: &[u8]) -> f32 {
    let sum: u32 = a.iter().zip(b).map(|(a, b)| u32::from(a.abs_diff(*b))).sum();
    sum as f32 / a.len().max(1) as f32
}

/// First frame of each shot but the first, among `frames` (`fps` frames per second); no shot is
/// shorter than `shortest` frames.
pub fn cuts(frames: &[Small], fps: f64, shortest: usize) -> Vec<i64> {
    // changes[i]: from frame i to frame i + 1.
    let changes: Vec<f32> = frames.windows(2).map(|w| difference(&w[0], &w[1])).collect();
    let flash = ((FLASH * fps).round() as usize).max(2);
    let mut out: Vec<i64> = Vec::new();
    for (i, &c) in changes.iter().enumerate() {
        let (from, to) = (i.saturating_sub(AROUND), (i + AROUND + 1).min(changes.len()));
        let mut around: Vec<f32> = (from..to).filter(|k| *k != i).map(|k| changes[k]).collect();
        around.sort_by(f32::total_cmp);
        let usual = around.get(around.len() / 2).copied().unwrap_or(0.0);
        let strongest = changes[i.saturating_sub(2)..(i + 3).min(changes.len())].iter().all(|k| *k <= c);
        if c < LEAST || c < usual * TIMES || !strongest {
            continue;
        }
        // The picture before the change comes back: a flash.
        let back = (i + 2..=i + 1 + flash).filter_map(|k| frames.get(k)).any(|f| difference(&frames[i], f) < c * 0.35);
        // The end of a flash: the picture after the change was already there before it.
        let end = (i.saturating_sub(flash)..i).any(|k| difference(&frames[i + 1], &frames[k]) < c * 0.35);
        let cut = i as i64 + 1;
        if back || end || cut - out.last().copied().unwrap_or(0) < shortest as i64 || (frames.len() as i64 - cut) < shortest as i64 {
            continue;
        }
        out.push(cut);
    }
    out
}

/// Finds the first frame of each shot of a video but the first. `progress` is told how far it is
/// (0..1) and stops everything by returning `false` (`Ok(None)`).
pub fn find_shots(path: &Path, info: &VideoInfo, mut progress: impl FnMut(f32) -> bool) -> Result<Option<Vec<i64>>, String> {
    let tools = tools().ok_or_else(|| tr(NO_FFMPEG))?;
    let rate = info.frame_rate;
    let mut cmd = command(&tools.ffmpeg);
    cmd.args(["-v", "error", "-nostdin"]);
    let input = Input::of(&mut cmd, path, info, 0);
    cmd.args(["-map", "0:v:0", "-an", "-sn", "-dn"])
        .args(["-vf", &format!("{}{},scale={W}:{H}:flags=area", input.filter, info.as_seen())])
        .args(["-pix_fmt", "rgb24", "-f", "rawvideo", "-"])
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    let mut child = input.start(&mut cmd).map_err(|e| format!("ffmpeg: {e}"))?;
    let mut out = child.stdout.take().ok_or_else(|| rveg_core::tr!("ffmpeg: no output"))?;
    let total = info.frame_count().max(1) as f32;
    let mut frames: Vec<Small> = Vec::new();
    loop {
        let mut small = vec![0u8; SIZE];
        if out.read_exact(&mut small).is_err() {
            break;
        }
        frames.push(small);
        if frames.len() % 32 == 0 && !progress((frames.len() as f32 / total).min(1.0)) {
            let _ = child.kill();
            let _ = child.wait();
            return Ok(None);
        }
    }
    let _ = child.wait();
    if frames.is_empty() {
        return Err(tr("decoding failed").into());
    }
    let shortest = (rate.fps() * 0.25).round().max(2.0) as usize;
    Ok(Some(cuts(&frames, rate.fps(), shortest)))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A frame of a scene: a slanted pattern moved by `shift`.
    fn scene(kind: usize, shift: usize) -> Small {
        (0..SIZE)
            .map(|i| {
                let (x, y, c) = ((i / 3) % W, (i / 3) / W, i % 3);
                match kind {
                    0 => (((x + shift) * 7 + y * 3) % 200) as u8,
                    1 => (220 - ((x * 2 + (y + shift) * 5) % 90) - c * 20) as u8,
                    _ => ((x * y + shift * 3 + c * 60) % 150) as u8,
                }
            })
            .collect()
    }

    #[test]
    fn cuts_are_found_but_not_flashes_nor_moves() {
        // Three shots of 40, 30 and 30 frames, the first with a fast move.
        let mut frames: Vec<Small> = (0..40).map(|k| scene(0, k)).collect();
        frames.extend((0..30).map(|k| scene(1, k / 4)));
        frames.extend((0..30).map(|k| scene(2, k / 6)));
        assert_eq!(cuts(&frames, 30.0, 8), [40, 70]);
        // Two white frames in the second shot: the shot goes on.
        for f in &mut frames[52..54] {
            f.fill(255);
        }
        assert_eq!(cuts(&frames, 30.0, 8), [40, 70]);
        // Nothing moves, nothing changes.
        assert!(cuts(&vec![scene(1, 0); 50], 30.0, 8).is_empty() && cuts(&[], 30.0, 8).is_empty());
        // A shot shorter than asked is not one.
        assert_eq!(cuts(&frames, 30.0, 35), [40]);
    }
}
