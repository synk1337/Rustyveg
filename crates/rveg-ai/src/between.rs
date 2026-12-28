//! The picture between two others of a video, when it has too few of its own: where each of its points
//! comes from in both (`rife`). The editor then moves the points of the two pictures.

use std::path::Path;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use crate::client::{Engine, Feed, Got, Job, Trouble, Want};
use crate::rife::{CELL, STEP};
use crate::tensor::{Kind, Tensor};

/// The file of the model, beside the engine, and its name in it.
pub const MODELS: &str = "between.models";
pub(crate) const MODEL: &str = "between";

/// The size at which pictures of `width × height` are to be looked at: theirs, up to this many points.
/// Looked at in small, thin things that move fast are missed.
pub fn looked_at(width: u32, height: u32) -> (u32, u32) {
    const MOST: f64 = 2560.0 * 1440.0;
    let k = (MOST / (f64::from(width) * f64::from(height)).max(1.0)).sqrt().min(1.0);
    let side = |n: u32| ((f64::from(n) * k).round() as u32).max(1);
    (side(width), side(height))
}

/// Where the points of a picture come from, for each place of 2 × 2 of them.
#[derive(Clone, Debug, PartialEq)]
pub struct Found {
    pub width: usize,
    pub height: usize,
    /// How many places the picture covers: the last ones may go beyond its edges.
    pub covered: [f32; 2],
    /// In lines, five numbers for each place: how far across and down, in places, it is read in the first
    /// picture, the same in the second one, then how much of the first one there is in it (0 to 1).
    pub places: Vec<f32>,
}

/// A picture as the model takes it: a little larger, its edges drawn out.
fn drawn_out(width: usize, height: usize, picture: &[u8]) -> Tensor {
    let (w, h) = (width.next_multiple_of(STEP), height.next_multiple_of(STEP));
    let mut t = Tensor::zeros(Kind::U8, &[1, h, w, 3]);
    for (y, line) in t.bytes_mut().chunks_exact_mut(w * 3).enumerate() {
        let from = &picture[y.min(height - 1) * width * 3..][..width * 3];
        let (inside, beyond) = line.split_at_mut(width * 3);
        inside.copy_from_slice(from);
        beyond.chunks_exact_mut(3).for_each(|p| p.copy_from_slice(&from[width * 3 - 3..]));
    }
    t
}

/// The picture at `t` (0: the first of `pictures`, 1: the second one), both of `width × height`: red, green
/// and blue of each point (bytes), in lines.
pub fn find(job: &mut Job, models: &Path, (width, height): (usize, usize), pictures: [&[u8]; 2], t: f32) -> Result<Found, Trouble> {
    let refused = |why: &str| Trouble::Refused(why.to_owned());
    if width == 0 || height == 0 || pictures.iter().any(|p| p.len() != width * height * 3) {
        return Err(refused("not two pictures of the same size"));
    }
    let model = job.load_part(models, MODEL)?;
    let [a, b] = pictures.map(|p| drawn_out(width, height, p));
    let (w, h) = (width.next_multiple_of(STEP), height.next_multiple_of(STEP));
    let along = |n: usize| (0..n).map(|i| 2.0 * i as f32 / (n - 1) as f32 - 1.0).collect::<Vec<_>>();
    let one = |v: f32| Tensor::f32(&[1, 1, 1, 1], &[v]);
    let given = [
        ("a", a),
        ("b", b),
        ("t", one(t)),
        ("across", Tensor::f32(&[1, 1, 1, w], &along(w))),
        ("down", Tensor::f32(&[1, 1, h, 1], &along(h))),
        ("across pixel", one(2.0 / (w - 1) as f32)),
        ("down pixel", one(2.0 / (h - 1) as f32)),
    ];
    let feeds: Vec<(&str, Feed)> = given.iter().map(|(n, t)| (*n, Feed::Data(t))).collect();
    let got = job.run(&model, &feeds, &[("ways", Want::Back)])?.pop().and_then(Got::data);
    let cell = CELL as usize;
    let (gw, gh) = (w / cell, h / cell);
    let all = got.map(|t| t.floats()).filter(|v| v.len() == 5 * gw * gh).ok_or_else(|| refused("not one way for each place"))?;
    let covered = [width, height].map(|n| n as f32 / cell as f32);
    let (width, height) = (width.div_ceil(cell), height.div_ceil(cell));
    let mut places = Vec::with_capacity(5 * width * height);
    for y in 0..height {
        let lines: [&[f32]; 5] = std::array::from_fn(|k| &all[(k * gh + y) * gw..][..width]);
        let [ax, ay, bx, by, first] = lines;
        for ((((ax, ay), bx), by), first) in ax.iter().zip(ay).zip(bx).zip(by).zip(first) {
            places.extend([ax, ay, bx, by].map(|v| v / cell as f32));
            places.push(first.clamp(0.0, 1.0));
        }
    }
    // A graphics card that goes wrong gives numbers that are none.
    if places.iter().all(|v| v.is_finite()) { Ok(Found { width, height, covered, places }) } else { Err(refused("numbers that are none")) }
}

/// An engine kept for these pictures: they do not wait for the other tools, whose works are long. It is a
/// program of its own, that rests once it is no longer asked for anything.
pub struct Finder {
    engine: Engine,
    state: Mutex<State>,
}

#[derive(Default)]
struct State {
    /// When it was last asked for something.
    asked: Option<Instant>,
    /// It fell: when, and why.
    fell: Option<(Instant, String)>,
    /// Someone looks after its rest.
    watched: bool,
}

impl Finder {
    /// Without being asked for anything for so long, it leaves its memory to others.
    const REST: Duration = Duration::from_secs(45);
    /// Before it is tried again after a fall: a frame must not wait for it every time.
    const SULK: Duration = Duration::from_secs(60);

    pub fn new(engine: Engine) -> Arc<Finder> {
        Arc::new(Finder { engine, state: Mutex::default() })
    }

    pub fn engine(&self) -> &Engine {
        &self.engine
    }

    /// Are its libraries and its model there?
    pub fn is_ready(&self) -> bool {
        self.engine.ready() && self.engine.file(MODELS).is_file()
    }

    /// Why it does nothing at the moment, if it fell.
    pub fn trouble(&self) -> Option<String> {
        self.state().fell.as_ref().map(|f| f.1.clone())
    }

    /// Another chance, on another device for instance.
    pub fn forgive(&self) {
        self.state().fell = None;
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// [`find`]. `None`: it is not there, or it cannot; the picture is then to be made otherwise.
    pub fn find(self: &Arc<Finder>, size: (usize, usize), pictures: [&[u8]; 2], t: f32) -> Option<Found> {
        if !self.is_ready() {
            return None;
        }
        {
            let mut state = self.state();
            if state.fell.as_ref().is_some_and(|(when, _)| when.elapsed() < Finder::SULK) {
                return None;
            }
            state.asked = Some(Instant::now());
            if !std::mem::replace(&mut state.watched, true) {
                self.watch();
            }
        }
        let models = self.engine.file(MODELS);
        let done = self.engine.work(&AtomicBool::new(false), |job| find(job, &models, size, pictures, t));
        let mut state = self.state();
        state.asked = Some(Instant::now());
        state.fell = done.as_ref().err().map(|e| (Instant::now(), e.to_string()));
        done.ok()
    }

    /// Lets it rest once nothing is asked of it any more.
    fn watch(self: &Arc<Finder>) {
        let me = Arc::downgrade(self);
        std::thread::spawn(move || {
            loop {
                std::thread::sleep(Finder::REST / 4);
                let Some(me) = me.upgrade() else { return };
                let mut state = me.state();
                if state.asked.is_none_or(|t| t.elapsed() >= Finder::REST) {
                    state.watched = false;
                    drop(state);
                    me.engine.rest();
                    return;
                }
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn large_pictures_are_looked_at_in_small() {
        assert_eq!(looked_at(1920, 1080), (1920, 1080));
        assert_eq!(looked_at(2560, 1440), (2560, 1440));
        assert_eq!(looked_at(3840, 2160), (2560, 1440));
        assert_eq!(looked_at(1080, 1920), (1080, 1920));
        assert_eq!(looked_at(1, 1), (1, 1));
    }

    #[test]
    fn a_picture_is_drawn_out_to_a_round_size() {
        let picture: Vec<u8> = (0..70 * 65).flat_map(|i| [(i % 70) as u8, (i / 70) as u8, 9]).collect();
        let t = drawn_out(70, 65, &picture);
        assert_eq!(t.shape(), [1, 128, 128, 3]);
        let at = |x: usize, y: usize| t.bytes()[(y * 128 + x) * 3..][..3].to_vec();
        assert_eq!((at(0, 0), at(69, 64), at(127, 3), at(5, 127), at(127, 127)), (vec![0, 0, 9], vec![69, 64, 9], vec![69, 3, 9], vec![5, 64, 9], vec![69, 64, 9]));
    }

    #[test]
    fn without_its_files_it_finds_nothing() {
        let finder = Finder::new(Engine::new("nothing.exe".into(), "nowhere".into()));
        assert!(!finder.is_ready());
        assert_eq!(finder.find((2, 1), [&[0; 6], &[0; 6]], 0.5), None);
        assert_eq!(finder.trouble(), None, "nothing fell: it is not there");
    }
}
