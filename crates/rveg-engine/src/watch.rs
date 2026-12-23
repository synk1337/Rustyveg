//! What a video shows, for a frame that goes after its subject ([`crate::vertical`]): the faces, where
//! it moves, where one shot ends and the next one starts, and the edges that never move, which give
//! away the camera of a player laid over a game.
//!
//! The pictures are read once, in order, small; the cores share the work.

use std::sync::Mutex;
use std::sync::mpsc::{Receiver, sync_channel};

use rveg_media::shots;
use rveg_video::faces::{Face, WORK, faces};
use rveg_video::matching::reduce;
use rveg_video::{Frame, VideoSource};

use crate::lost::{KEPT, Mini, carry};
use crate::render_video::size_within;

/// Pictures per second in which the faces are looked for.
const PACE: f64 = 6.0;
/// Pictures in the shortest shot.
const SHORTEST: usize = 6;
/// Cells of the small picture in which the shots and the movement are looked for: twice those of
/// [`shots`] each way.
const COLS: usize = 2 * shots::W;
const ROWS: usize = 2 * shots::H;

/// What is seen in one picture.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Look {
    /// Its number in the video.
    pub frame: i64,
    pub faces: Vec<Face>,
    /// Where it moves, from the left and the top (0..1), and how clearly in one place (0..1).
    pub action: [f32; 3],
}

/// What a part of a video shows.
#[derive(Clone, Debug, Default)]
pub struct Seen {
    pub first: i64,
    pub last: i64,
    /// Pictures between two looks.
    pub step: i64,
    pub looks: Vec<Look>,
    /// The first pictures of the shots, but the very first.
    pub cuts: Vec<i64>,
    /// Edges of the pictures with a face.
    pub edges: Edges,
}

/// How strong the edges are on average, and how much the picture changes, over a video.
#[derive(Clone, Debug, Default)]
pub struct Edges {
    pub w: usize,
    pub h: usize,
    /// Pictures counted.
    pub n: f32,
    /// Between a pixel and the one to its left, or above it.
    pub across: Vec<f32>,
    pub down: Vec<f32>,
}

impl Edges {
    fn add(&mut self, f: &Frame) {
        let (w, h) = (f.size().0 as usize, f.size().1 as usize);
        if self.n == 0.0 {
            (self.w, self.h) = (w, h);
            (self.across, self.down) = (vec![0.0; w * h], vec![0.0; w * h]);
        }
        if (self.w, self.h) != (w, h) {
            return;
        }
        self.n += 1.0;
        let luma: Vec<f32> = f.pixels().iter().map(|p| p.luma().clamp(0.0, 1.0)).collect();
        for y in 0..h {
            for x in 0..w {
                let i = y * w + x;
                // A strong edge counts as a clear one: what matters is that it is always there.
                if x > 0 {
                    self.across[i] += (luma[i] - luma[i - 1]).abs().min(0.15);
                }
                if y > 0 {
                    self.down[i] += (luma[i] - luma[i - w]).abs().min(0.15);
                }
            }
        }
    }

    fn merge(&mut self, o: Edges) {
        if self.n == 0.0 {
            *self = o;
        } else if (self.w, self.h) == (o.w, o.h) {
            self.n += o.n;
            self.across.iter_mut().zip(o.across).for_each(|(a, b)| *a += b);
            self.down.iter_mut().zip(o.down).for_each(|(a, b)| *a += b);
        }
    }
}

/// A picture, made tiny.
type Tiny = Vec<[f32; 3]>;
/// What a worker says of a picture: its place, and what is there when it was looked at.
type Said = (usize, Tiny, Option<(Vec<Face>, Mini)>);

fn tiny(f: &Frame) -> Tiny {
    let (w, h) = (f.size().0 as usize, f.size().1 as usize);
    let mut out = vec![[0.0f32; 3]; COLS * ROWS];
    let mut n = vec![0.0f32; COLS * ROWS];
    // One pixel out of two each way is plenty.
    for y in (0..h).step_by(2) {
        for x in (0..w).step_by(2) {
            let i = y * ROWS / h * COLS + x * COLS / w;
            let p = f.pixels()[y * w + x];
            for (o, v) in out[i].iter_mut().zip([p.r, p.g, p.b]) {
                *o += v.clamp(0.0, 1.0);
            }
            n[i] += 1.0;
        }
    }
    out.iter_mut().zip(n).for_each(|(o, n)| o.iter_mut().for_each(|v| *v /= n.max(1.0)));
    out
}

/// The same, as the shots are looked for.
fn small(t: &Tiny) -> shots::Small {
    let mut out = Vec::with_capacity(3 * shots::W * shots::H);
    for i in 0..shots::W * shots::H {
        let at = 2 * (i / shots::W) * COLS + 2 * (i % shots::W);
        let four = [t[at], t[at + 1], t[at + COLS], t[at + COLS + 1]];
        out.extend([0, 1, 2].map(|c| (four.iter().map(|p| p[c]).sum::<f32>() / 4.0 * 255.0).round() as u8));
    }
    out
}

/// Where the picture changes from `a` to `b`, and how clearly in one place.
fn action(a: &Tiny, b: &Tiny) -> [f32; 3] {
    let moved: Vec<f32> = a.iter().zip(b).map(|(a, b)| (0..3).map(|c| (a[c] - b[c]).abs()).sum::<f32>() / 3.0).collect();
    // What changes everywhere is the camera, or the light.
    let mut sorted = moved.clone();
    sorted.sort_by(f32::total_cmp);
    let everywhere = sorted[sorted.len() * 7 / 10];
    let (mut sum, mut x, mut y) = (0.0, 0.0, 0.0);
    let part = |i: usize| (((i % COLS) as f32 + 0.5) / COLS as f32, ((i / COLS) as f32 + 0.5) / ROWS as f32);
    let kept: Vec<f32> = moved.iter().map(|m| (m - everywhere - 0.004).max(0.0)).collect();
    for (i, m) in kept.iter().enumerate() {
        let (px, py) = part(i);
        (sum, x, y) = (sum + m, x + m * px, y + m * py);
    }
    if sum <= 1e-6 {
        return [0.5, 0.5, 0.0];
    }
    (x, y) = (x / sum, y / sum);
    let spread = (kept.iter().enumerate().map(|(i, m)| m * (part(i).0 - x).powi(2)).sum::<f32>() / sum).sqrt();
    // All in one place: 0; all over the width: 0.29.
    let clear = (1.0 - spread / 0.22).clamp(0.0, 1.0) * (sum / 1.5).min(1.0);
    [x, y, clear]
}

/// Watches the pictures `first` to `last` of a video. `each` follows how far it is (0..1), and stops
/// it with `false` (`None`).
pub fn watch(src: &dyn VideoSource, first: i64, last: i64, each: &(dyn Fn(f32) -> bool + Sync)) -> Option<Seen> {
    let step = ((src.frame_rate().fps() / PACE).round() as i64).max(1);
    let size = size_within(src.size(), WORK);
    let count = (last - first + 1).max(0) as usize;
    let workers = std::thread::available_parallelism().map_or(2, |n| n.get() / 2).clamp(1, 8);
    let (to_all, work) = sync_channel::<(usize, Frame)>(2 * workers);
    let (say, heard) = sync_channel::<Said>(4 * workers);
    let work = Mutex::new(work);
    let edges = Mutex::new(Edges::default());
    let mut seen = Seen { first, last, step, ..Seen::default() };
    let whole = std::thread::scope(|s| {
        for _ in 0..workers {
            let (work, edges, say) = (&work, &edges, say.clone());
            s.spawn(move || {
                let mut own = Edges::default();
                let next = |work: &Mutex<Receiver<(usize, Frame)>>| work.lock().ok().and_then(|w| w.recv().ok());
                while let Some((k, f)) = next(work) {
                    let found = (k as i64 % step == 0).then(|| (faces(&f), Mini::new(&f)));
                    if found.as_ref().is_some_and(|(faces, _)| !faces.is_empty()) {
                        own.add(&f);
                    }
                    if say.send((k, tiny(&f), found)).is_err() {
                        break;
                    }
                }
                if let Ok(mut all) = edges.lock() {
                    all.merge(own);
                }
            });
        }
        drop(say);
        let follow = s.spawn(move || digest(heard, first));
        for (k, i) in (first..=last).enumerate() {
            let f = reduce(&src.frame_for(i, size, false), WORK);
            if to_all.send((k, f)).is_err() || !each((k + 1) as f32 / count as f32) {
                return None;
            }
        }
        drop(to_all);
        follow.join().ok()
    });
    let (looks, minis, small) = whole?;
    seen.looks = looks;
    seen.cuts = shots::cuts(&small, src.frame_rate().fps(), SHORTEST).into_iter().map(|k| first + k).collect();
    carry(&mut seen.looks, &minis, &seen.cuts);
    seen.edges = edges.into_inner().unwrap_or_default();
    Some(seen)
}

/// Puts what the workers say back in order: the looks and what they saw, and all the pictures, tiny.
fn digest(heard: Receiver<Said>, first: i64) -> (Vec<Look>, Vec<Mini>, Vec<shots::Small>) {
    let mut early = std::collections::BTreeMap::new();
    let (mut looks, mut minis, mut all, mut before) = (Vec::new(), Vec::new(), Vec::new(), None::<Tiny>);
    for (k, t, f) in heard {
        early.insert(k, (t, f));
        while let Some((t, f)) = early.remove(&all.len()) {
            if let Some((faces, mini)) = f {
                if minis.len() < KEPT {
                    minis.push(mini);
                }
                looks.push(Look { frame: first + all.len() as i64, faces, action: before.map_or([0.5, 0.5, 0.0], |b| action(&b, &t)) });
            }
            all.push(small(&t));
            before = Some(t);
        }
    }
    (looks, minis, all)
}

#[cfg(test)]
mod tests {
    use super::*;
    use rveg_core::{FrameRate, Time};
    use rveg_video::Rgba;

    /// Three shots of 20 pictures, a flash in the second one, where a square also moves to the right.
    #[derive(Debug)]
    struct Shots;

    impl VideoSource for Shots {
        fn size(&self) -> (u32, u32) {
            (320, 180)
        }
        fn frame_rate(&self) -> FrameRate {
            FrameRate::FPS_30
        }
        fn duration(&self) -> Option<Time> {
            Some(Time::from_seconds(2.0))
        }
        fn frame(&self, i: i64) -> Frame {
            let shot = i / 20;
            Frame::from_fn(320, 180, |x, y| {
                let v = 0.5 + 0.3 * ((x as f32 * [0.02, 0.05, 0.03][shot as usize]) + y as f32 * 0.04 + shot as f32 * 2.0).sin();
                let square = shot == 1 && (x as i64 - (180 + 3 * (i - 20))).abs() < 20 && (y as i64 - 120).abs() < 20;
                let flash = if i == 27 { 0.4 } else { 0.0 };
                if square { Rgba::rgb(1.0, 0.1, 0.1) } else { Rgba::rgb(v + flash, v * 0.8 + flash, 0.3 + flash) }
            })
        }
    }

    #[test]
    fn shots_and_movement_are_told_from_flashes() {
        let seen = watch(&Shots, 0, 59, &|_| true).unwrap();
        assert_eq!(seen.cuts, [20, 40]);
        assert_eq!(seen.looks.iter().map(|l| l.frame).collect::<Vec<_>>(), (0..12).map(|k| k * 5).collect::<Vec<_>>());
        let [x, y, clear] = seen.looks[7].action;
        assert!((x - (180.0 + 45.0) / 320.0).abs() < 0.05 && (y - 120.0 / 180.0).abs() < 0.06 && clear > 0.3, "{x} {y} {clear}");
        assert!(watch(&Shots, 0, 59, &|share| share < 0.5).is_none(), "stopped");
        assert_eq!(watch(&Shots, 30, 59, &|_| true).unwrap().cuts, [40]);
    }

    /// `RUSTYVEG_VIDEO`: what is seen in it, printed.
    #[test]
    #[ignore = "needs a video"]
    fn a_real_video() {
        let Some(path) = std::env::var_os("RUSTYVEG_VIDEO") else { return };
        let src = rveg_media::open(std::path::Path::new(&path), 48_000, 2, FrameRate::FPS_30).expect("a file").video.expect("a video");
        let last = src.frame_rate().frame_at(src.duration().unwrap()) - 1;
        let start = std::time::Instant::now();
        let seen = watch(src.as_ref(), 0, last, &|_| true).unwrap();
        println!("{} pictures in {:.1} s, a look every {}, {} shots", last + 1, start.elapsed().as_secs_f64(), seen.step, seen.cuts.len() + 1);
        println!("C\t{:?}", seen.cuts);
        for l in &seen.looks {
            let faces: Vec<_> = l.faces.iter().map(|f| format!("{:.4},{:.4},{:.4},{:.4},{:.2}", f.x, f.y, f.w, f.h, f.score)).collect();
            println!("L\t{}\t{:.2},{:.2},{:.2}\t{}", l.frame, l.action[0], l.action[1], l.action[2], faces.join(" "));
        }
    }
}
