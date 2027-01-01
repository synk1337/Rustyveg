//! The editor filmed while a script uses it, for the short videos that show how something is done.
//!
//! `RUSTYVEG_FILM=PATH,FPS`, along with an automated capture ([`crate::robot::unseen`]). The steps `roll` and
//! `wrap` of the script start and end the film; a step is then a picture of it.
//!
//! While it rolls, time goes from one picture to the next, for the interface as for the playback
//! ([`now`]): a picture that takes long to draw or to write does not make the film jerk. There is no
//! sound card then, whose pace could not be changed.
//!
//! The mouse of the script is drawn too: a picture of a window never has it.

use std::io::Write;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{SyncSender, sync_channel};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use eframe::egui::{self, Color32, ColorImage, CursorIcon, Pos2, Shape, Stroke, pos2, vec2};

use crate::theme;

/// The instant of the picture being drawn, in nanoseconds; `OFF`: time goes by itself.
static NOW: AtomicU64 = AtomicU64::new(OFF);
const OFF: u64 = u64::MAX;

/// Pictures on their way to the file, at most: large ones fill the memory.
const WAITING: usize = 4;
/// How long the preview is waited for, for one picture.
const PATIENCE: Duration = Duration::from_millis(400);
/// How long a click shows, in seconds.
const CLICK: f64 = 0.35;
/// The mouse is drawn larger than it is: films are watched small.
const POINTER: f32 = 1.35;

/// A film is wanted: nothing is to be heard.
pub fn is_wanted() -> bool {
    std::env::var_os("RUSTYVEG_FILM").is_some() && std::env::var_os("RUSTYVEG_CAPTURE").is_some()
}

/// What the clock of the playback says while a film rolls.
pub fn now() -> Option<u64> {
    let now = NOW.load(Ordering::Relaxed);
    (now != OFF).then_some(now)
}

pub struct Film {
    path: PathBuf,
    fps: u32,
    /// The film under way: when it started, for the interface and for the playback, and its pictures so far.
    start: Option<(f64, u64)>,
    pictures: u64,
    written: Arc<AtomicU64>,
    /// The picture is the same as before: its preview was not ready.
    again: bool,
    since: Instant,
    to: Option<SyncSender<Arc<ColorImage>>>,
    writer: Option<JoinHandle<()>>,
    mouse: Pos2,
    down: bool,
    clicked: Option<(Pos2, f64)>,
}

impl Film {
    pub fn asked() -> Option<Film> {
        Film::of(&std::env::var("RUSTYVEG_FILM").ok()?)
    }

    fn of(asked: &str) -> Option<Film> {
        let (path, fps) = asked.rsplit_once(',')?;
        Some(Film { path: path.into(), fps: fps.trim().parse().ok().filter(|f| *f > 0)?, start: None, pictures: 0, written: Arc::default(), again: false, since: Instant::now(), to: None, writer: None, mouse: pos2(-100.0, -100.0), down: false, clicked: None })
    }

    /// Seconds since it started.
    fn time(&self) -> f64 {
        self.pictures as f64 / f64::from(self.fps)
    }

    pub fn roll(&mut self, raw: &mut egui::RawInput) {
        self.start = Some((raw.time.unwrap_or(0.0), crate::playback::clock()));
        self.pictures = 0;
        self.tell(raw);
        let (to, from) = sync_channel::<Arc<ColorImage>>(WAITING);
        let (path, fps, written) = (self.path.clone(), self.fps, self.written.clone());
        self.to = Some(to);
        self.writer = Some(std::thread::spawn(move || {
            let mut file = None;
            for picture in from {
                let [w, h] = picture.resolution();
                let bytes: Vec<u8> = picture.pixels().iter().flat_map(|p| p.to_array()).collect();
                let input = file.get_or_insert_with(|| encoder(&path, fps, w, h)).as_mut().and_then(|e| e.stdin.as_mut());
                if input.is_none_or(|i| i.write_all(&bytes).is_err()) {
                    eprintln!("film: {} cannot be written", path.display());
                    std::process::exit(3);
                }
                written.fetch_add(1, Ordering::Release);
            }
            if let Some(mut e) = file.flatten() {
                drop(e.stdin.take());
                let _ = e.wait();
            }
        }));
    }

    /// The time of the picture about to be drawn. `false`: it is the one before, drawn once more, and the
    /// script waits.
    pub fn next(&mut self, raw: &mut egui::RawInput) -> bool {
        if self.start.is_some() {
            self.tell(raw);
        }
        !self.again
    }

    fn tell(&self, raw: &mut egui::RawInput) {
        if let Some((interface, playback)) = self.instant() {
            raw.time = Some(interface);
            raw.predicted_dt = 1.0 / self.fps as f32;
            NOW.store(playback, Ordering::Relaxed);
        }
    }

    /// The instant of the picture under way, for the interface (seconds) and for the playback (nanoseconds).
    fn instant(&self) -> Option<(f64, u64)> {
        self.start.map(|(interface, playback)| (interface + self.time(), playback + (self.time() * 1e9).round() as u64))
    }

    /// What the script just did with the mouse.
    pub fn follow(&mut self, events: &[egui::Event]) {
        for e in events {
            match e {
                egui::Event::PointerMoved(p) => self.mouse = *p,
                egui::Event::PointerButton { pos, pressed, .. } => {
                    self.down = *pressed;
                    if *pressed {
                        self.clicked = Some((*pos, self.time()));
                    }
                }
                _ => {}
            }
        }
    }

    /// At the end of a frame of the interface: it is a picture of the film, unless the preview is not `ready`.
    pub fn take(&mut self, ctx: &egui::Context, ready: bool) {
        let Some(to) = self.to.clone().filter(|_| self.start.is_some()) else { return };
        self.again = !ready && self.since.elapsed() < PATIENCE;
        if self.again {
            return;
        }
        self.draw_mouse(ctx);
        ctx.send_viewport_cmd(egui::ViewportCommand::Screenshot(egui::ScreenshotCallback::new(move |picture| {
            let _ = to.send(picture);
        })));
        self.pictures += 1;
        self.since = Instant::now();
    }

    /// The end of the film; `false`: its last pictures are still on their way.
    pub fn wrap(&mut self) -> bool {
        self.start = None;
        self.again = false;
        if self.written.load(Ordering::Acquire) < self.pictures {
            return false;
        }
        self.to = None;
        if let Some(w) = self.writer.take() {
            let _ = w.join();
        }
        NOW.store(OFF, Ordering::Relaxed);
        true
    }

    fn draw_mouse(&self, ctx: &egui::Context) {
        let painter = ctx.layer_painter(egui::LayerId::new(egui::Order::Debug, egui::Id::unique("film mouse")));
        if let Some((at, when)) = self.clicked {
            let t = ((self.time() - when) / CLICK) as f32;
            if (0.0..1.0).contains(&t) {
                painter.circle_stroke(at, 7.0 + 15.0 * t, Stroke::new(2.5 * (1.0 - t), Color32::WHITE.gamma_multiply(1.0 - t)));
            }
        }
        if self.down {
            painter.circle_filled(self.mouse, 8.0, theme::ACCENT.gamma_multiply(0.45));
        }
        painter.extend(pointer(self.mouse, ctx.output(|o| o.cursor_icon)));
    }
}

/// The encoder of the film: every detail of the interface is kept, for it will be cut and looked at closely.
fn encoder(path: &std::path::Path, fps: u32, w: usize, h: usize) -> Option<std::process::Child> {
    let color = "scale=out_color_matrix=bt709:out_range=tv,format=yuv444p,setparams=colorspace=bt709:color_primaries=bt709:color_trc=bt709:range=tv";
    rveg_media::command(&rveg_media::tools()?.ffmpeg)
        .args(["-v", "error", "-y", "-f", "rawvideo", "-pix_fmt", "rgba", "-s", &format!("{w}x{h}"), "-r", &fps.to_string(), "-i", "-"])
        .args(["-vf", color, "-c:v", "libx264", "-preset", "veryfast", "-crf", "8", "-g", "30"])
        .arg(path)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::null())
        .spawn()
        .ok()
}

/// The mouse, white with a dark edge: an arrow, or two that point at where an edge can go.
fn pointer(at: Pos2, icon: CursorIcon) -> Vec<Shape> {
    let across = matches!(icon, CursorIcon::ResizeHorizontal | CursorIcon::ResizeColumn | CursorIcon::ResizeEast | CursorIcon::ResizeWest);
    let along = matches!(icon, CursorIcon::ResizeVertical | CursorIcon::ResizeRow | CursorIcon::ResizeNorth | CursorIcon::ResizeSouth);
    // Its outline, and the shapes without a hollow that fill it.
    let (outline, parts): (&[(f32, f32)], &[&[usize]]) = if across || along {
        (&[(-10.0, 0.0), (-4.5, -5.5), (-4.5, -1.5), (4.5, -1.5), (4.5, -5.5), (10.0, 0.0), (4.5, 5.5), (4.5, 1.5), (-4.5, 1.5), (-4.5, 5.5)], &[&[0, 1, 9], &[2, 3, 7, 8], &[4, 5, 6]])
    } else {
        (&[(0.0, 0.0), (0.0, 16.6), (3.9, 12.9), (6.6, 19.2), (9.2, 18.1), (6.5, 11.9), (11.8, 11.9)], &[&[0, 1, 2], &[0, 2, 5], &[0, 5, 6], &[2, 3, 4, 5]])
    };
    let place = |&(x, y): &(f32, f32)| at + if along { vec2(y, x) } else { vec2(x, y) } * POINTER;
    let points: Vec<Pos2> = outline.iter().map(place).collect();
    let mut shapes = vec![Shape::closed_line(points.clone(), Stroke::new(3.2 * POINTER, Color32::from_black_alpha(215)))];
    // Their thin edge hides the seams.
    shapes.extend(parts.iter().map(|part| Shape::convex_polygon(part.iter().map(|k| points[*k]).collect(), Color32::WHITE, Stroke::new(0.8, Color32::WHITE))));
    shapes
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_film_goes_from_a_picture_to_the_next_however_long_they_take() {
        let mut film = Film::of("C:/films/one, two.mkv,60").unwrap();
        assert_eq!((film.path.to_str(), film.fps), (Some("C:/films/one, two.mkv"), 60));
        assert_eq!(film.instant(), None);
        film.start = Some((12.0, 5_000_000_000));
        film.pictures = 90;
        film.since = Instant::now() - Duration::from_millis(50);
        assert_eq!(film.instant(), Some((13.5, 6_500_000_000)));
        assert!(Film::of("film.mkv").is_none() && Film::of("film.mkv,0").is_none());
    }

    #[test]
    fn the_mouse_is_filled_with_shapes_without_a_hollow() {
        for icon in [CursorIcon::Default, CursorIcon::ResizeHorizontal, CursorIcon::ResizeVertical] {
            let shapes = pointer(pos2(100.0, 50.0), icon);
            let mut filled = 0.0;
            for s in &shapes[1..] {
                let Shape::Path(p) = s else { panic!("a polygon") };
                let turn = |k: usize| {
                    let at = |k: usize| p.points[k % p.points.len()];
                    let (a, b) = (at(k + 1) - at(k), at(k + 2) - at(k + 1));
                    a.x * b.y - a.y * b.x
                };
                let turns: Vec<f32> = (0..p.points.len()).map(turn).collect();
                assert!(turns.iter().all(|t| *t > -0.01) || turns.iter().all(|t| *t < 0.01), "{icon:?}: {turns:?}");
                filled += area(&p.points);
            }
            let Shape::Path(outline) = &shapes[0] else { panic!("its edge") };
            assert!((area(&outline.points) - filled).abs() < 0.05 * filled, "{icon:?}: {} for {filled}", area(&outline.points));
        }
    }

    fn area(points: &[Pos2]) -> f32 {
        let next = points.iter().cycle().skip(1);
        (points.iter().zip(next).map(|(a, b)| a.x * b.y - b.x * a.y).sum::<f32>() / 2.0).abs()
    }
}
