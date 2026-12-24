//! The kills of a player of Counter-Strike, read in the list the game writes at the top right.
//!
//! Each kill stays there about seven seconds, and the line of those the player made has a bright red
//! frame: two pixels thick, a hundred to four hundred wide, thirty high in 1080p. (A line filled with
//! dark red is their own death.) Nothing is read, neither the names nor the weapons: the frame is
//! enough, whatever the language, the resolution and the size of the interface.

use std::io::Read;
use std::path::Path;
use std::process::Stdio;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use rveg_core::i18n::tr;

use crate::probe::VideoInfo;
use crate::tools::{NO_FFMPEG, background, tools};

/// Pictures looked at per second.
const PACE: u32 = 4;
/// Seconds a line stays.
const STAYS: f64 = 7.0;
/// Seconds read in one go: a damaged part of a file does not hide what follows.
const PART: f64 = 10.0;
/// Of the picture, the share of the width and of the height where the list is.
const WIDE: f64 = 0.5;
const HIGH: f64 = 0.4;

/// A red frame, in pixels: its left and right sides, its top.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Line {
    left: usize,
    right: usize,
    top: usize,
}

/// The instants (seconds) of the kills made by the player of the video. `each` is told how far it is
/// (0..1), from several threads, and stops everything by returning `false` (`Ok(None)`).
///
/// A line stays long enough to be there in one of the pictures that a video holds whole, every few
/// seconds. Those are read first, which is fast; then all the pictures around those that show one.
pub fn kills(path: &Path, info: &VideoInfo, length: f64, each: &(dyn Fn(f32) -> bool + Sync)) -> Result<Option<Vec<f64>>, String> {
    let ffmpeg = &tools().ok_or_else(|| tr(NO_FFMPEG))?.ffmpeg;
    let video = Video { ffmpeg, path, info };
    let Some(quick) = shared(&cut(&[(0.0, length)], 3.0 * PART), &|part, go| video.quick(part, go), &|x| each(x * 0.5)) else {
        return Ok(None);
    };
    let mut spans: Vec<(f64, f64)> = Vec::new();
    // Reading starts again where a line shows up: a damaged picture spoils those that follow it.
    let mut again: Vec<f64> = Vec::new();
    for part in quick {
        let mut before = false;
        // The pictures held whole, each repeated until the next one.
        for same in part.chunk_by(|a, b| a.key == b.key) {
            let (first, last) = (same[0].at, same[same.len() - 1].at);
            let shown = !same[0].lines.is_empty();
            if shown && !before {
                again.push(first - 1.0);
            }
            before = shown;
            if shown {
                spans.push((first - STAYS - 1.0, last + 1.0));
            } else if last - first > STAYS - 1.0 {
                // They are too far apart: a line may come and go between two.
                spans.push((first - 1.0, last + 1.0));
            }
        }
    }
    spans.sort_by(|a, b| a.0.total_cmp(&b.0));
    let mut wanted: Vec<(f64, f64)> = Vec::new();
    for (from, to) in spans {
        let (from, to) = (from.max(0.0), to.min(length));
        match wanted.last_mut().filter(|w| from - w.1 < 2.0) {
            Some(w) => w.1 = w.1.max(to),
            None => wanted.push((from, to)),
        }
    }
    for at in again {
        if let Some(i) = wanted.iter().position(|w| w.0 + 1.0 < at && at < w.1) {
            wanted.insert(i + 1, (at, wanted[i].1));
            wanted[i].1 = at;
        }
    }
    let Some(seen) = shared(&cut(&wanted, PART), &|(from, length), go| video.read(from, length, false, go), &|x| each(0.5 + x * 0.5)) else {
        return Ok(None);
    };
    let mut seen: Vec<(f64, Vec<Line>)> = seen.into_iter().flatten().map(|s| (s.at, s.lines)).collect();
    seen.sort_by(|a, b| a.0.total_cmp(&b.0));
    Ok(Some(starts(&seen)))
}

/// Parts of `spans` no longer than `most`: where each starts, and its length.
fn cut(spans: &[(f64, f64)], most: f64) -> Vec<(f64, f64)> {
    let parts = |(from, to): &(f64, f64)| {
        let (from, length) = (*from, to - from);
        (0..(length / most).ceil().max(0.0) as usize).map(move |k| (from + k as f64 * most, most.min(length - k as f64 * most)))
    };
    spans.iter().flat_map(parts).collect()
}

/// Does `work` for each part, several at the same time. `None`: stopped by `each`.
fn shared<P: Copy + Sync, T: Send>(parts: &[P], work: &(dyn Fn(P, &dyn Fn() -> bool) -> T + Sync), each: &(dyn Fn(f32) -> bool + Sync)) -> Option<Vec<T>> {
    let (next, done, stopped) = (AtomicUsize::new(0), AtomicUsize::new(0), AtomicBool::new(false));
    let all: Mutex<Vec<T>> = Mutex::new(Vec::new());
    std::thread::scope(|s| {
        for _ in 0..std::thread::available_parallelism().map_or(2, |n| n.get() / 4).clamp(1, 6).min(parts.len()) {
            s.spawn(|| {
                let go = || !stopped.load(Ordering::Relaxed);
                while let Some(part) = parts.get(next.fetch_add(1, Ordering::Relaxed)).filter(|_| go()) {
                    let one = work(*part, &go);
                    all.lock().unwrap_or_else(|e| e.into_inner()).push(one);
                    if !each((done.fetch_add(1, Ordering::Relaxed) + 1) as f32 / parts.len() as f32) {
                        stopped.store(true, Ordering::Relaxed);
                    }
                }
            });
        }
    });
    (!stopped.into_inner()).then(|| all.into_inner().unwrap_or_else(|e| e.into_inner()))
}

/// A picture looked at.
struct Seen {
    at: f64,
    lines: Vec<Line>,
    /// Two pictures in a row with the same number are the same.
    key: usize,
}

struct Video<'a> {
    ffmpeg: &'a Path,
    path: &'a Path,
    info: &'a VideoInfo,
}

impl Video<'_> {
    /// Reads the pictures held whole in a part of the video, again from where a damage stopped it.
    fn quick(&self, (from, length): (f64, f64), go: &dyn Fn() -> bool) -> Vec<Seen> {
        let mut seen: Vec<Seen> = Vec::new();
        let mut at = 0.0;
        while length - at > 0.5 && go() {
            let part = self.read(from + at, length - at, true, go);
            at += part.len().max(1) as f64;
            let before = seen.len();
            seen.extend(part.into_iter().map(|s| Seen { key: s.key + before, ..s }));
        }
        seen
    }

    /// Looks at a part of the video: [`PACE`] pictures per second or, `quick`, the last picture held
    /// whole at each second. A part that cannot be read shows nothing.
    fn read(&self, from: f64, length: f64, quick: bool, go: &dyn Fn() -> bool) -> Vec<Seen> {
        let mut seen: Vec<Seen> = Vec::new();
        let (w, h) = ((f64::from(self.info.width) * WIDE) as usize & !1, (f64::from(self.info.height) * HIGH) as usize & !1);
        if w < 64 || h < 64 {
            return seen;
        }
        let pace = if quick { 1 } else { PACE };
        let child = background(self.ffmpeg)
            .args(["-v", "quiet", "-nostdin", "-skip_frame", if quick { "nokey" } else { "default" }])
            .args(["-ss", &format!("{from:.3}"), "-i"])
            .arg(self.path)
            .args(["-t", &format!("{length:.3}"), "-map", "0:v:0", "-an", "-sn", "-dn"])
            .args(["-vf", &format!("fps={pace}:round=down:start_time=0,crop={w}:{h}:iw-{w}:0")])
            .args(["-pix_fmt", "rgb24", "-f", "rawvideo", "-"])
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn();
        let Ok(mut child) = child else { return seen };
        if let Some(mut out) = child.stdout.take() {
            let (mut picture, mut last) = (vec![0u8; w * h * 3], Vec::new());
            while go() && out.read_exact(&mut picture).is_ok() {
                let at = from + seen.len() as f64 / f64::from(pace);
                let next = match seen.last() {
                    Some(s) if picture == last => Seen { at, lines: s.lines.clone(), key: s.key },
                    _ => Seen { at, lines: lines(&picture, w, self.info.height as usize), key: seen.len() },
                };
                seen.push(next);
                last.clone_from(&picture);
            }
        }
        let _ = child.kill();
        let _ = child.wait();
        seen
    }
}

/// The red frames of a picture `w` pixels wide, cut from one `height` pixels high.
fn lines(picture: &[u8], w: usize, height: usize) -> Vec<Line> {
    let red = |p: &[u8]| {
        let (r, g, b) = (u32::from(p[0]), u32::from(p[1]), u32::from(p[2]));
        r > 120 && r > 2 * g + 20 && r > 2 * b + 20
    };
    let at = |x: usize, y: usize| red(&picture[(y * w + x) * 3..][..3]);
    let h = height as f64;
    let (shortest, low, high) = ((h * 0.07) as usize, (h * 0.011).max(6.0) as usize, (h * 0.034) as usize);
    // Horizontal red strokes, small holes allowed, close to the right edge of the picture.
    let mut strokes: Vec<Line> = Vec::new();
    let mut found: Vec<Line> = Vec::new();
    for y in 0..picture.len() / 3 / w {
        let mut stroke: Option<(usize, usize)> = None;
        let mut here = Vec::new();
        for x in 0..=w {
            if x < w && at(x, y) {
                stroke = Some(stroke.map_or((x, x + 1), |s| (s.0, x + 1)));
            } else if let Some((a, b)) = stroke.filter(|s| x == w || x > s.1 + 3) {
                if b - a >= shortest && b * 100 > w * 85 {
                    here.push(Line { left: a, right: b, top: y });
                }
                stroke = None;
            }
        }
        for s in here {
            let same = |t: &&Line| t.left.abs_diff(s.left) <= 4 && t.right.abs_diff(s.right) <= 4 && y - t.top <= high;
            // Its top and its bottom have nothing between them: the bottom of a line and that of the next
            // one do not make a frame.
            let like: Vec<usize> = strokes.iter().filter(same).map(|t| t.top).chain([y]).collect();
            let empty = |top: usize| like.iter().skip_while(|r| **r < top).collect::<Vec<_>>().windows(2).filter(|w| w[1] - w[0] > 1).count() == 1;
            for t in strokes.iter().filter(same).filter(|t| y - t.top >= low && empty(t.top)) {
                let rows = t.top..=y;
                let side = |from: usize, to: usize| rows.clone().filter(|y| (from..to.min(w)).any(|x| at(x, *y))).count() * 5 > (y + 1 - t.top) * 4;
                // Its inside is not red: it is a frame.
                let inside = (t.top + (y - t.top) / 4..y - (y - t.top) / 4).flat_map(|y| (s.left + 8..s.right - 8).map(move |x| (x, y)));
                let (all, reds) = inside.fold((0, 0), |(n, r), (x, y)| (n + 1, r + usize::from(at(x, y))));
                if side(s.left.saturating_sub(3), s.left + 5) && side(s.right.saturating_sub(5), s.right + 3) && reds * 100 < all * 15 && found.iter().all(|f| t.top.abs_diff(f.top) > low / 2) {
                    found.push(*t);
                }
            }
            strokes.push(s);
        }
    }
    found
}

/// When each frame first appears: it stays, and goes up when those above it leave.
fn starts(seen: &[(f64, Vec<Line>)]) -> Vec<f64> {
    /// A frame not seen for this long (seconds) is gone.
    const GONE: f64 = 1.1;
    // Since when, last seen when, how many times.
    let mut known: Vec<(Line, f64, f64, usize)> = Vec::new();
    for (t, lines) in seen {
        let mut taken = Vec::new();
        for l in lines {
            let same = |k: &(Line, f64, f64, usize)| t - k.2 <= GONE && k.0.left.abs_diff(l.left) <= 4 && k.0.right.abs_diff(l.right) <= 4 && l.top <= k.0.top + 4;
            match known.iter().enumerate().position(|(i, k)| !taken.contains(&i) && same(k)) {
                Some(i) => {
                    let k = &mut known[i];
                    (k.0, k.2, k.3) = (*l, *t, k.3 + 1);
                    taken.push(i);
                }
                None => {
                    taken.push(known.len());
                    known.push((*l, *t, *t, 1));
                }
            }
        }
    }
    known.retain(|k| k.3 > 1);
    known.iter().map(|k| k.1).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const W: usize = 960;
    const H: usize = 432;

    fn scene() -> Vec<u8> {
        (0..W * H).flat_map(|i| [(i % W / 5) as u8, (i / W / 3) as u8, 90]).collect()
    }

    fn fill(p: &mut [u8], (x, y, w, h): (usize, usize, usize, usize), color: [u8; 3]) {
        for y in y..y + h {
            for x in x..x + w {
                p[(y * W + x) * 3..][..3].copy_from_slice(&color);
            }
        }
    }

    /// A line of the list: dark, with its red frame or not.
    fn line(p: &mut [u8], left: usize, top: usize, frame: bool) {
        fill(p, (left, top, 950 - left, 30), if frame { [225, 20, 10] } else { [40, 35, 30] });
        fill(p, (left + 2, top + 2, 946 - left, 26), [40, 35, 30]);
        fill(p, (left + 30, top + 10, 60, 10), [240, 240, 240]);
    }

    #[test]
    fn only_the_red_frames_of_the_list_are_kills() {
        let mut p = scene();
        line(&mut p, 700, 75, false);
        line(&mut p, 780, 109, true);
        // A death: filled with red. A red button in the middle. A red bar at the right.
        fill(&mut p, (760, 143, 190, 30), [120, 30, 20]);
        fill(&mut p, (300, 200, 200, 30), [225, 20, 10]);
        fill(&mut p, (302, 202, 196, 26), [40, 35, 30]);
        fill(&mut p, (700, 300, 250, 30), [225, 20, 10]);
        assert_eq!(lines(&p, W, 1080), [Line { left: 780, right: 950, top: 109 }]);
        line(&mut p, 700, 75, true);
        assert_eq!(lines(&p, W, 1080).len(), 2);
        // Two alike, one just under the other, in a smaller picture.
        let mut p = scene();
        for top in [50, 74] {
            fill(&mut p, (780, top, 170, 20), [225, 20, 10]);
            fill(&mut p, (782, top + 2, 166, 16), [40, 35, 30]);
        }
        assert_eq!(lines(&p, W, 720).iter().map(|l| l.top).collect::<Vec<_>>(), [50, 74]);
        assert!(lines(&scene(), W, 1080).is_empty());
    }

    #[test]
    fn a_kill_counts_once_even_when_its_line_goes_up() {
        let l = |left: usize, top: usize| Line { left, right: 950, top };
        let mut seen: Vec<(f64, Vec<Line>)> = (0..60).map(|i| (f64::from(i) / 4.0, Vec::new())).collect();
        for (i, (_, lines)) in seen.iter_mut().enumerate() {
            // The first, from 1 s to 8 s; the second from 3 s, under it, then in its place.
            if (4..32).contains(&i) && i != 20 {
                lines.push(l(700, 75));
            }
            if (12..40).contains(&i) {
                lines.push(l(780, if i < 32 { 109 } else { 75 }));
            }
        }
        // A red thing seen once.
        seen[50].1.push(l(600, 200));
        assert_eq!(starts(&seen), [1.0, 3.0]);
    }
}
