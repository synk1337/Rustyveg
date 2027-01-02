//! Things put in the place a clip was filmed in: a text on the ground, a picture on a wall, that stay there while the camera
//! goes by.
//!
//! How the camera went is worked out once from the pictures of a shot ([`film`]) and kept with its media, as the
//! details followed in it are ([`Filming`]). What is put in the place is on a flat rectangle of it ([`Place`]), which a
//! cross holds ([`crate::cross::Cross::place`]): seen by that camera, it is a surface like those that are followed
//! ([`crate::surface`]), whose corners are known in each picture rather than looked for. All that goes with a surface
//! goes with it: clips, masks, the points of effects.

use std::collections::HashSet;
use std::sync::Arc;

use serde::{Deserialize, Serialize};

use rveg_core::plane::{self, Quad, Warp};
use rveg_core::attach::Lay;
use rveg_core::{Attach, Time};
use rveg_core::space::{Bent, Eye, Lens, Turn, V3, add, cross, long, sub, times, unit};
use rveg_video::VideoSource;
use rveg_video::camera::{self, Camera, Kind, Spot};
use rveg_video::ground::{self, On, Under};
use rveg_video::tracking::{Gray, Motion};
use rveg_video::trails::Trails;

use crate::attached::Scene;
use crate::cross::Cross;
use crate::model::{Id, MediaItem, Project, VideoEvent};
use crate::render_video::{self, Quality};
use crate::runtime::Runtime;
use crate::surface::Surface;
use crate::edit;

/// A camera in each picture of a shot, where it is known.
pub type Eyes = Arc<Vec<Option<(Eye, Lens)>>>;

/// How the camera went in a shot of a media.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Filming {
    pub id: Id,
    /// The picture of the media it starts at.
    pub first: i64,
    pub kind: Kind,
    /// The ground was seen: it is at 0. Otherwise it is only thought to be there.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub ground: bool,
    /// Its lens gets longer or shorter on the way.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub zooms: bool,
    /// Where the camera is in each picture from there, and its lens; `None` where that is not known.
    #[serde(with = "eyes_text")]
    pub eyes: Eyes,
    /// The details that were placed: what tells where surfaces are.
    #[serde(with = "spots_text")]
    pub spots: Arc<Vec<Spot>>,
}

impl Filming {
    /// From picture `first` of a media. `camera`, as it was worked out, is put upright.
    pub fn new(id: Id, first: i64, mut camera: Camera) -> Filming {
        let ground = ground::set_upright(&mut camera);
        // As it will be read back: a project opened again is the same.
        let eyes = camera.eyes.iter().map(|e| e.map(|e| eyes_text::as_read(&e))).collect();
        let spots = camera.spots.iter().map(spots_text::as_read).collect();
        Filming { id, first, kind: camera.kind, ground, zooms: camera.zooms, eyes: Arc::new(eyes), spots: Arc::new(spots) }
    }

    /// The last picture of its shot.
    pub fn last(&self) -> i64 {
        self.first + self.eyes.len() as i64 - 1
    }

    pub fn covers(&self, picture: i64) -> bool {
        self.first <= picture && picture <= self.last()
    }

    /// The camera in a picture of the media.
    pub fn eye(&self, picture: i64) -> Option<(Eye, Lens)> {
        *self.eyes.get(usize::try_from(picture - self.first).ok()?)?
    }

    /// What is at the place `q` of a picture (heights of it, from its center), filmed at `fps` pictures a second.
    pub fn under(&self, picture: i64, q: [f64; 2], fps: f64) -> Option<Under> {
        let eye = self.eye(picture)?;
        let place = ground::Place { kind: self.kind, eyes: &self.eyes, spots: &self.spots, ground: self.ground, around: (fps * 0.5).ceil().max(1.0) as usize };
        Some(ground::under(&place, &eye, (picture - self.first) as usize, q))
    }

    /// A number of its own: another camera has another one.
    pub(crate) fn print(&self) -> u64 {
        let mut h = std::hash::DefaultHasher::new();
        let mut put = |v: &[f64]| v.iter().for_each(|v| std::hash::Hash::hash(&v.to_bits(), &mut h));
        for e in self.eyes.iter() {
            put(&e.map_or([f64::NAN; 8], |(e, l)| { let [a, b, c] = e.turn.axis(); [a, b, c, e.at[0], e.at[1], e.at[2], l.focal, l.bend] }));
        }
        std::hash::Hash::hash(&self.first, &mut h);
        std::hash::Hasher::finish(&h)
    }

    /// The details seen in a picture: where they are in it.
    pub fn seen(&self, picture: i64) -> Vec<[f64; 2]> {
        let Some((eye, lens)) = self.eye(picture) else { return Vec::new() };
        let k = (picture - self.first) as usize;
        self.spots.iter().filter(|s| s.first <= k && k < s.end).filter_map(|s| lens.seen(eye.from_here(s.at))).collect()
    }

    /// The same shot worked out again (`self`) is another place, turned and larger or smaller: what brings what was put in `was`
    /// at `at`, in picture `picture`, to it. In that picture, it is seen just as it was. `None`: they have none in common.
    fn from(&self, was: &Filming, picture: i64, at: V3) -> Option<Moved> {
        let both = (self.first.max(was.first)..=self.last().min(was.last())).filter_map(|i| Some((i, was.eye(i)?, self.eye(i)?)));
        let both: Vec<Both> = both.collect();
        let (i, (a, lens), b) = *both.iter().min_by_key(|e| (e.0 - picture).abs())?;
        let turn = a.turn.then(&b.0.turn.back()).even();
        let spread = |of: &dyn Fn(&Both) -> V3, from: V3| both.iter().map(|e| long(sub(of(e), from)).powi(2)).sum::<f64>().sqrt();
        let (x, y) = (spread(&|e| e.1.0.at, a.at), spread(&|e| e.2.0.at, b.0.at));
        let far = long(sub(at, a.at));
        let size = if x > 1e-3 && y > 1e-3 && self.kind == Kind::Moves && was.kind == Kind::Moves {
            y / x
        } else {
            // How far it is was not known in one of them: it goes on what is seen behind it.
            let under = lens.seen(a.from_here(at)).and_then(|q| self.under(i, q, 25.0));
            under.map_or(1.0, |u| long(sub(u.at, b.0.at)) / far.max(1e-6))
        };
        Some(Moved { turn, size, from: a.at, to: b.0.at })
    }
}

/// A picture, and the camera there as it was worked out twice.
type Both = (i64, (Eye, Lens), (Eye, Lens));

/// From a place to the same one worked out again.
struct Moved {
    turn: Turn,
    size: f64,
    from: V3,
    to: V3,
}

/// How what is put in a place stands on what it is put on.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Stance {
    /// On the ground or on a wall, like paint.
    Flat,
    /// Upright: on a wall, it is already.
    #[default]
    Standing,
    /// Standing, and always turned to the camera.
    Facing,
}

/// A rectangle put in the place a shot was filmed in.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Place {
    /// The camera it is seen by, among those of the same media.
    pub filming: Id,
    /// Where it was put, and how it would lie flat there: what it turns around to do so, as long as the angle (radians).
    pub at: [f32; 3],
    pub flat: [f32; 3],
    /// What it was put on.
    #[serde(default, skip_serializing_if = "is_level")]
    pub on: Ground,
    /// How high it is, and how many times wider than high.
    pub high: f32,
    pub wide: f32,
    /// How high it was when it was put there: what its size is told from.
    pub usual: f32,
    /// How far it is turned on what it is on, clockwise (degrees), then how far it is raised from it, its bottom staying
    /// there: 0 is flat, 90 stands.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub turned: f32,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub raised: f32,
    /// How far above it is: its bottom, or its middle where it is on nothing.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub above: f32,
    /// How many times further from the camera it is than where it was put, looking the same from there.
    #[serde(default = "one", skip_serializing_if = "is_one")]
    pub far: f32,
    /// It always turns to the camera, around what goes up.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub faces: bool,
    /// What brings it to each picture of its shot, from its own corners (0 to 1): worked out from the above.
    #[serde(skip)]
    seen: Arc<Vec<Option<Bent>>>,
}

/// What something is put on ([`On`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Ground {
    /// The ground, a table.
    #[default]
    Level,
    Wall,
    Slope,
    /// Nothing: it floats.
    Air,
}

impl Ground {
    pub fn of(on: On) -> Ground {
        match on {
            On::Level => Ground::Level,
            On::Wall => Ground::Wall,
            On::Slope => Ground::Slope,
            On::Air => Ground::Air,
        }
    }
}

fn is_zero(v: &f32) -> bool {
    *v == 0.0
}

fn one() -> f32 {
    1.0
}

fn is_one(v: &f32) -> bool {
    *v == 1.0
}

fn is_level(on: &Ground) -> bool {
    *on == Ground::Level
}

fn fine(v: [f32; 3]) -> V3 {
    v.map(f64::from)
}

impl Place {
    /// The least and the most high it may be, in heights of someone.
    pub const SIZES: (f32, f32) = (0.002, 2_000.0);
    /// How many times nearer or further it may be taken.
    pub const AWAY: (f32, f32) = (0.1, 50.0);

    /// Put on what is under the mouse, seen by `eye`: flat there, or upright where it is on nothing.
    pub fn on(filming: Id, under: &Under, eye: &Eye, high: f32, wide: f32) -> Place {
        let on = Ground::of(under.on);
        // On nothing, as if on a ground right beneath it.
        let flat = if on == Ground::Air { Under { on: On::Level, out: times(ground::DOWN, -1.0), ..*under } } else { *under };
        let mut p = Place { filming, at: under.at.map(|v| v as f32), flat: flat.flat(eye).axis().map(|v| v as f32), on, high, wide, usual: high, turned: 0.0, raised: 0.0, above: 0.0, far: 1.0, faces: false, seen: Arc::default() };
        if on == Ground::Air {
            p.raised = 90.0;
        }
        p
    }

    /// The same, standing as is wanted: whatever it is put on, upright is upright.
    pub fn standing(filming: Id, under: &Under, eye: &Eye, (high, wide): (f32, f32), stance: Stance) -> Place {
        let up = Under { on: On::Level, out: times(ground::DOWN, -1.0), ..*under };
        let under = match (stance, under.on) {
            (Stance::Standing, On::Slope) | (Stance::Facing, On::Slope | On::Wall) => &up,
            _ => under,
        };
        let mut p = Place::on(filming, under, eye, high, wide);
        // On a wall, it is upright already; on nothing, it does not lie.
        match stance {
            Stance::Standing if p.on != Ground::Wall => p.stand(stance),
            Stance::Facing => p.stand(stance),
            _ => {}
        }
        p
    }

    /// Puts it on what is there, standing as it does, as large as it is.
    pub fn onto(&mut self, under: &Under, eye: &Eye) {
        let stance = self.stance().filter(|s| self.on != Ground::Wall || *s != Stance::Flat).unwrap_or_default();
        let new = Place::standing(self.filming, under, eye, (self.high, self.wide), stance);
        let level = |on: Ground| matches!(on, Ground::Level | Ground::Air);
        // From a place on the ground to another, it is turned as it was.
        let (flat, turned) = if level(self.on) && level(new.on) { (self.flat, self.turned) } else { (new.flat, new.turned) };
        *self = Place { usual: self.usual, flat, turned, ..new };
    }

    /// Lays it flat, or has it stand.
    pub fn stand(&mut self, stance: Stance) {
        (self.raised, self.faces) = (if stance == Stance::Flat { 0.0 } else { 90.0 }, stance == Stance::Facing);
    }

    /// How it stands; `None`: halfway.
    pub fn stance(&self) -> Option<Stance> {
        match (self.raised, self.faces) {
            (90.0, true) => Some(Stance::Facing),
            (90.0, false) => Some(Stance::Standing),
            (0.0, false) => Some(Stance::Flat),
            _ => None,
        }
    }

    /// How what it is put on lies (by rows: across, down, into it), turned as it is: what it stands on or is laid on.
    pub fn ground(&self, eye: &Eye) -> Turn {
        let mut flat = Turn::around(fine(self.flat));
        if self.faces {
            let to = sub(eye.at, fine(self.at));
            let back = [to[0], 0.0, to[2]];
            if long(back) > 1e-6 {
                // Its bottom toward the camera, on a ground beneath it.
                let low = unit(back);
                flat = Turn([cross(low, ground::DOWN), low, ground::DOWN]);
            }
        }
        let [across, down, into] = flat.0;
        let (s, c) = f64::from(self.turned).to_radians().sin_cos();
        Turn([add(times(across, c), times(down, s)), add(times(across, -s), times(down, c)), into])
    }

    /// Where it was put.
    pub fn spot(&self) -> V3 {
        fine(self.at)
    }

    /// Put `by` further.
    pub fn go(&mut self, by: V3) {
        self.at = add(fine(self.at), by).map(|v| v as f32);
    }

    /// Takes it `far` times as far from `eye` as where it was put, and as much larger: it looks the same from there.
    pub fn away(&mut self, far: f32, eye: &Eye) {
        let far = far.clamp(Self::AWAY.0, Self::AWAY.1);
        let k = far / self.far;
        self.at = add(eye.at, times(sub(fine(self.at), eye.at), f64::from(k))).map(|v| v as f32);
        for v in [&mut self.high, &mut self.usual, &mut self.above] {
            *v *= k;
        }
        self.far = far;
    }

    /// How it is turned (by rows: across it, down it, and into it) and where its middle is, seen by `eye`.
    pub fn lies(&self, eye: &Eye) -> (Turn, V3) {
        let at = fine(self.at);
        let [across, down, into] = self.ground(eye).0;
        let (s, c) = f64::from(self.raised).to_radians().sin_cos();
        let turn = Turn([across, add(times(down, c), times(into, s)), add(times(down, -s), times(into, c))]);
        // Raised, its bottom does not go into what it is on.
        let rests = if self.on == Ground::Air { 0.0 } else { 0.5 * f64::from(self.high) * s.abs() };
        let up = f64::from(self.above) + rests;
        (turn.even(), add(at, times(into, -up)))
    }

    /// Its corners, clockwise from its top left.
    pub fn corners(&self, eye: &Eye) -> [V3; 4] {
        let (turn, middle) = self.lies(eye);
        let (w, h) = (0.5 * f64::from(self.high) * f64::from(self.wide), 0.5 * f64::from(self.high));
        [(-1.0, -1.0), (1.0, -1.0), (1.0, 1.0), (-1.0, 1.0)].map(|(x, y)| add(middle, add(times(turn.0[0], x * w), times(turn.0[1], y * h))))
    }

    /// What brings it, by its corners (0 to 1), to the picture of this camera.
    pub fn seen_by(&self, (eye, lens): &(Eye, Lens)) -> Bent {
        let [a, b, _, d] = self.corners(eye);
        Bent { flat: eye.onto(lens, a, sub(b, a), sub(d, a)), bend: lens.bend }
    }

    /// The same at the fractional picture `k` of its shot: `None` where the camera is not known.
    fn seen_at(&self, k: f64) -> Option<Bent> {
        let (i, part) = ((k + 1e-6).floor(), k.fract());
        if i < 0.0 {
            return None;
        }
        let a = (*self.seen.get(i as usize)?)?;
        let Some(b) = self.seen.get(i as usize + 1).copied().flatten().filter(|_| part > 1e-6) else { return Some(a) };
        let flat = Warp(std::array::from_fn(|i| a.flat.0[i] + part * (b.flat.0[i] - a.flat.0[i])));
        Some(Bent { flat, bend: a.bend + part * (b.bend - a.bend) })
    }

    /// Its corners in a picture, when all of them are well before the camera.
    fn quad(on: &Bent) -> Option<Quad> {
        let [a, b, c, d] = plane::SQUARE.map(|p| on.apply(p));
        Some([a?, b?, c?, d?]).filter(|q: &Quad| q.iter().flatten().all(|v| v.abs() < 40.0) && plane::is_flat(q))
    }

    /// Each of its numbers, with the least and the most it may be, and what it is when it is none.
    pub(crate) fn tidy(&mut self, put: &mut dyn FnMut(&mut f32, f32, f32, f32)) {
        const FAR: f32 = 1e7;
        self.at.iter_mut().for_each(|v| put(v, -FAR, FAR, 0.0));
        self.flat.iter_mut().for_each(|v| put(v, -7.0, 7.0, 0.0));
        put(&mut self.high, Self::SIZES.0, Self::SIZES.1, 1.0);
        put(&mut self.usual, Self::SIZES.0, Self::SIZES.1, self.high);
        put(&mut self.wide, 0.01, 100.0, 1.0);
        put(&mut self.turned, -36_000.0, 36_000.0, 0.0);
        put(&mut self.raised, -180.0, 180.0, 0.0);
        put(&mut self.above, -FAR, FAR, 0.0);
        put(&mut self.far, Self::AWAY.0, Self::AWAY.1, 1.0);
    }

    /// The camera was worked out again: it stays where it is seen.
    fn carried(&mut self, by: &Moved) {
        // The turn of a surface is by rows: what each side becomes.
        let flat = Turn::around(fine(self.flat));
        self.flat = Turn(flat.0.map(|r| by.turn.of(r))).even().axis().map(|v| v as f32);
        self.at = add(by.to, times(by.turn.of(sub(fine(self.at), by.from)), by.size)).map(|v| v as f32);
        self.high *= by.size as f32;
        self.usual *= by.size as f32;
        self.above *= by.size as f32;
    }
}

impl Cross {
    /// On a rectangle put in the place a shot was filmed in, in picture `picture` of the media.
    pub fn in_place(id: Id, place: Place, filming: &Filming, picture: i64) -> Cross {
        let mut c = Cross::new(id, [0.0; 2], picture);
        c.surface = Some(Surface::known(Vec::new(), place.wide));
        c.place = Some(place);
        c.cast(filming);
        c
    }

    /// Where its rectangle is seen in each picture of `filming`, its camera.
    pub fn cast(&mut self, filming: &Filming) {
        let Some(p) = &mut self.place else { return };
        p.filming = filming.id;
        p.seen = Arc::new(filming.eyes.iter().map(|e| e.as_ref().map(|e| p.seen_by(e))).collect());
        let quads: Vec<Option<Quad>> = p.seen.iter().map(|w| w.as_ref().and_then(Place::quad)).collect();
        let wide = p.wide;
        // Where it is not seen whole, it stays where it was last.
        let (mut last, mut hidden): (Option<Quad>, Vec<(i64, i64)>) = (quads.iter().flatten().next().copied(), Vec::new());
        let region: Vec<Quad> = quads.iter().zip(filming.first..).map(|(q, i)| {
            match (q, hidden.last_mut()) {
                (Some(_), _) => last = *q,
                (None, Some((_, end))) if *end == i - 1 => *end = i,
                (None, _) => hidden.push((i, i)),
            }
            last.unwrap_or(plane::SQUARE)
        }).collect();
        if let Some(s) = &mut self.surface {
            s.retrace(region.iter().map(|q| q.map(|c| c.map(|v| v as f32))), wide);
        }
        let put = self.fixes.first().copied().unwrap_or(filming.first);
        self.retraced(filming.first, put, hidden);
    }

    /// Whether the camera that sees its place is known in the fractional picture `pos`.
    pub(crate) fn is_filmed(&self, pos: f64) -> bool {
        self.place.as_ref().is_none_or(|p| p.seen_at(pos - self.first as f64).is_some())
    }

    /// What brings the rectangle it is on, by its corners (0 to 1), to the fractional picture `pos`, even when the camera is
    /// so near that it is not seen whole. `None`: it is on none, or the camera is not known there.
    pub fn placed_at(&self, pos: f64) -> Option<Bent> {
        self.place.as_ref()?.seen_at(pos - self.first as f64)
    }

    /// Its corners there, when it is seen whole.
    pub(crate) fn placed_corners(&self, pos: f64) -> Option<Quad> {
        Place::quad(&self.placed_at(pos)?)
    }
}

/// After a change: what is in a place is where its camera sees it, and without a camera it is a surface as it was.
pub(crate) fn link(p: &mut Project) {
    for m in &mut p.media {
        let filmings = &m.filmings;
        for c in &mut m.crosses {
            let Some(place) = &c.place else { continue };
            match filmings.iter().find(|f| f.id == place.filming) {
                Some(f) => if place.seen.len() != f.eyes.len() { c.cast(f) },
                None => c.place = None,
            }
        }
    }
}

/// What was put in a place for something that is no more goes: it is nowhere to be seen. Not while a project is open: what
/// was cut may come back.
pub fn sweep(p: &mut Project) {
    if p.media.iter().all(|m| m.crosses.iter().all(|c| c.place.is_none())) {
        return;
    }
    let mut held: HashSet<(Id, Id)> = HashSet::new();
    p.each_timeline_mut(|p| held.extend(crate::attaching::all(p).iter().filter_map(|x| x.attach(p)).flat_map(|a| [Some(a.cross), a.second].into_iter().flatten().map(|c| (a.media, c)))));
    for m in &mut p.media {
        m.crosses.retain(|c| c.place.is_none() || held.contains(&(m.id, c.id)));
    }
}

/// Puts `new` among the cameras of a media, in the place of those whose shot it covers: what was put in them stays where it
/// is seen.
pub fn learn(m: &mut MediaItem, new: Filming) {
    let inside = |f: &Filming| f.id == new.id || (new.first <= f.first && f.last() <= new.last());
    for old in m.filmings.iter().filter(|f| inside(f)) {
        for c in &mut m.crosses {
            let put = c.fixes.first().copied().unwrap_or(c.first);
            let Some(p) = c.place.as_mut().filter(|p| p.filming == old.id) else { continue };
            new.from(old, put, fine(p.at)).iter().for_each(|by| p.carried(by));
            c.cast(&new);
        }
    }
    m.filmings.retain(|f| !inside(f));
    m.filmings.push(new);
    m.filmings.sort_by_key(|f| f.first);
}

/// The camera that films picture `picture` of a media.
pub fn of(m: &MediaItem, picture: i64) -> Option<&Filming> {
    m.filmings.iter().filter(|f| f.eye(picture).is_some()).max_by_key(|f| f.eyes.len())
}

/// How wide what is put in a place first looks, for a picture 1 wide.
const LOOKS: f64 = 0.34;

/// How high something `wide` times wider than high is made at `at`, to look about a third as wide as the picture of this
/// camera, `picture` times wider than high: never as high as it.
pub fn usual_height((eye, lens): &(Eye, Lens), at: V3, wide: f64, picture: f64) -> f32 {
    let far = long(sub(at, eye.at)).max(1e-6);
    (LOOKS * far / lens.focal * (picture / wide.max(1e-6)).min(1.6)) as f32
}

/// What clip `e` shows of its own frame, from its left, its top, its right and its bottom (heights of it, from its center):
/// the letters of a title, a picture without what is clear around it. A moment of it is not enough, for what is written
/// little by little.
pub fn shown_of(p: &Project, rt: &Runtime, e: &VideoEvent, t: Time) -> Option<[f32; 4]> {
    let alone = VideoEvent { attach: None, ..e.clone() };
    let h = p.settings.height;
    if !rt.shown(e).is_still() {
        // A film is all of its picture: nothing to look for in it.
        return framed(p, rt, &alone, t);
    }
    let q = Quality { clear: true, ..Quality::preview((360.0 / h.max(1) as f32).min(1.0)) };
    let times = [t].into_iter().chain([0.5, 0.25, 0.8].map(|k| e.start + e.length.scale(k))).filter(|t| e.start <= *t && *t < e.end());
    let mut all: Option<[f32; 4]> = None;
    for t in times {
        let f = render_video::render_event(p, rt, &alone, t, q);
        let (fw, fh) = f.size();
        let seen = |i: usize| f.pixels()[i].a > 0.06;
        let mut edges: Option<[u32; 4]> = None;
        for i in (0..f.pixels().len()).filter(|i| seen(*i)) {
            let (x, y) = (i as u32 % fw, i as u32 / fw);
            let [x0, y0, x1, y1] = edges.unwrap_or([x, y, x, y]);
            edges = Some([x0.min(x), y0.min(y), x1.max(x), y1.max(y)]);
        }
        let Some([x0, y0, x1, y1]) = edges else { continue };
        let at = |v: u32, n: u32| (v as f32 - 0.5 * n as f32) / fh as f32;
        let now = [at(x0, fw), at(y0, fh), at(x1 + 1, fw), at(y1 + 1, fh)];
        all = Some(all.map_or(now, |a| [a[0].min(now[0]), a[1].min(now[1]), a[2].max(now[2]), a[3].max(now[3])]));
    }
    all
}

/// The part of the frame that the picture of a clip takes.
fn framed(p: &Project, rt: &Runtime, e: &VideoEvent, t: Time) -> Option<[f32; 4]> {
    let (rect, fit) = Scene::new(p, rt).framed(e, t)?;
    let (w, h) = (f64::from(p.settings.width), f64::from(p.settings.height));
    let (sw, sh) = rt.shown(e).size();
    let place = rveg_video::Placing::new(&rect, fit, w, h);
    let corners = [(0.0, 0.0), (1.0, 0.0), (1.0, 1.0), (0.0, 1.0)].map(|(x, y)| place.output(x * f64::from(sw), y * f64::from(sh)));
    let edge = |of: &dyn Fn(&(f64, f64)) -> f64, size: f64| {
        let (least, most) = corners.iter().map(of).fold((f64::MAX, f64::MIN), |(a, b), v| (a.min(v), b.max(v)));
        // What goes past the frame is not drawn.
        [least, most].map(|v| ((v.clamp(0.0, size) - 0.5 * size) / h) as f32)
    };
    let ([x0, x1], [y0, y1]) = (edge(&|c| c.0, w), edge(&|c| c.1, h));
    (x1 > x0 && y1 > y0).then_some([x0, y0, x1, y1])
}

/// Where something is put: on what is under the mouse in a picture of a media, as one of its cameras sees it.
#[derive(Clone, Copy, Debug)]
pub struct Spotted {
    pub media: Id,
    pub filming: Id,
    pub picture: i64,
    pub under: Under,
    pub stance: Stance,
    /// How many times larger than usual.
    pub size: f32,
}

impl Spotted {
    /// The rectangle that something `wide` times wider than high takes there. `picture`: the same of the picture.
    pub fn place(&self, eye: &(Eye, Lens), wide: f32, picture: f64) -> Place {
        let high = usual_height(eye, self.under.at, f64::from(wide), picture) * self.size;
        Place::standing(self.filming, &self.under, &eye.0, (high.clamp(Place::SIZES.0, Place::SIZES.1), wide), self.stance)
    }
}

/// How many times wider than high what a clip shows is, by its part of the frame ([`shown_of`]).
pub fn sides(part: &[f32; 4]) -> f32 {
    ((part[2] - part[0]) / (part[3] - part[1]).max(1e-3)).clamp(0.01, 100.0)
}

/// Puts clip `clip` in the place a media was filmed in, as at time `t`: on a rectangle of its own, which takes what it shows.
/// The cross that holds it.
pub fn put(p: &mut Project, rt: &Runtime, clip: Id, there: &Spotted, t: Time) -> Option<Id> {
    let filming = p.media_item(there.media)?.filmings.iter().find(|f| f.id == there.filming)?.clone();
    let (eye, e) = (filming.eye(there.picture)?, edit::video_event(p, clip)?.clone());
    let (fw, fh) = (p.settings.width as f32, p.settings.height.max(1) as f32);
    let part = shown_of(p, rt, &e, t).unwrap_or([-0.5 * fw / fh, -0.5, 0.5 * fw / fh, 0.5]);
    let (w, h) = rt.video(there.media).size();
    let place = there.place(&eye, sides(&part), f64::from(w) / f64::from(h.max(1)));
    let id = p.new_id();
    let cross = Cross::in_place(id, place, &filming, there.picture);
    // Put there again, it leaves where it was.
    let was = place_of(p, clip).map(|(media, cross, _)| (media, cross));
    p.media.iter_mut().find(|m| m.id == there.media)?.crosses.push(cross);
    let e = edit::video_event_mut(p, clip)?;
    let lay = Lay { cut: false, part: Some(part), ..Lay::default() };
    e.attach = Some(Attach { size: true, rotation: true, hides: true, lay: Some(lay), ..Attach::new(there.media, id, Motion::IDENTITY) });
    if let Some((media, cross)) = was {
        let_go(p, media, cross);
    }
    Some(id)
}

/// A rectangle that holds nothing any more goes.
fn let_go(p: &mut Project, media: Id, cross: Id) {
    if crate::attaching::held(p, media, cross).is_empty()
        && p.timelines.is_empty()
        && let Some(m) = p.media.iter_mut().find(|m| m.id == media)
    {
        m.crosses.retain(|c| c.id != cross);
    }
}

/// Clip `clip` is back in its own frame, as it is there.
pub fn leave(p: &mut Project, rt: &Runtime, clip: Id, t: Time) {
    let was = place_of(p, clip).map(|(media, cross, _)| (media, cross));
    crate::attaching::Thing::Clip(clip).leave(p, rt, t);
    if let Some((media, cross)) = was {
        let_go(p, media, cross);
    }
}

/// The rectangle clip `clip` is on, if it is in a place: its media, its cross and itself.
pub fn place_of(p: &Project, clip: Id) -> Option<(Id, Id, &Place)> {
    let a = edit::video_event(p, clip)?.attach.as_ref().filter(|a| a.lay.is_some())?;
    let c = p.media_item(a.media)?.crosses.iter().find(|c| c.id == a.cross)?;
    Some((a.media, a.cross, c.place.as_ref()?))
}

/// Changes the rectangle clip `clip` is on. When others are on it, it gets one of its own first: a copy of a title is
/// moved without the first one. Whether it is in a place.
pub fn change(p: &mut Project, clip: Id, by: impl FnOnce(&mut Place)) -> bool {
    let Some((media, cross, _)) = place_of(p, clip) else { return false };
    let on = |e: &VideoEvent| e.id != clip && e.attach.as_ref().is_some_and(|a| a.holds(media, cross));
    let shared = p.each_timeline().flat_map(|t| t.video).flat_map(|t| &t.events).any(on);
    let id = if shared { p.new_id() } else { cross };
    let Some(m) = p.media.iter_mut().find(|m| m.id == media) else { return false };
    if shared {
        let Some(own) = m.crosses.iter().find(|c| c.id == cross).map(|c| Cross { id, ..c.clone() }) else { return false };
        m.crosses.push(own);
    }
    let Some(c) = m.crosses.iter_mut().find(|c| c.id == id) else { return false };
    let Some(place) = &mut c.place else { return false };
    by(place);
    place.tidy(&mut |v, least, most, usual| *v = if v.is_finite() { v.clamp(least, most) } else { usual });
    if let Some(f) = m.filmings.iter().find(|f| f.id == place.filming) {
        c.cast(f);
    }
    if shared && let Some(a) = edit::video_event_mut(p, clip).and_then(|e| e.attach.as_mut()) {
        a.cross = id;
    }
    true
}

/// The clips in a place that a part of what they show was made for, with a number that changes when what they show of
/// their own does.
pub fn fitted(p: &Project) -> Vec<(Id, u64)> {
    let on = p.video_tracks.iter().flat_map(|t| &t.events).filter(|e| e.attach.as_ref().is_some_and(|a| a.lay.is_some_and(|l| l.part.is_some())));
    let print = |e: &VideoEvent| {
        let own = (e.media, &e.fx, &e.pan_crop, e.length, p.settings.width, p.settings.height);
        let media = p.media_item(e.media).map(|m| &m.source);
        let mut h = std::hash::DefaultHasher::new();
        std::hash::Hash::hash(&serde_json::to_vec(&(own, media)).unwrap_or_default(), &mut h);
        std::hash::Hasher::finish(&h)
    };
    on.filter(|e| place_of(p, e.id).is_some()).map(|e| (e.id, print(e))).collect()
}

/// The words of a title in a place changed, or their size: its rectangle goes around them again, and the letters that
/// stay are as large, where they were. `part`: what it shows now ([`shown_of`]). Whether something changed.
pub fn refit(p: &mut Project, clip: Id, part: [f32; 4]) -> bool {
    let Some(was) = edit::video_event(p, clip).and_then(|e| e.attach.as_ref()?.lay?.part) else { return false };
    let size = |p: &[f32; 4]| [p[2] - p[0], p[3] - p[1]];
    let ([w, h], [_, high]) = (size(&part), size(&was));
    if w < 1e-3 || h < 1e-3 || high < 1e-3 || part.iter().zip(&was).all(|(a, b)| (a - b).abs() < 2e-3) {
        return false;
    }
    let by = [0, 1].map(|i| 0.5 * (part[i] + part[i + 2] - was[i] - was[i + 2]));
    let changed = change(p, clip, |p| {
        let k = p.high / high;
        if !p.faces {
            let (turn, _) = p.lies(&Eye::HOME);
            // Raised, it stands on its bottom: what is added goes up.
            let down = if p.raised == 0.0 || p.on == Ground::Air { by[1] } else { 0.0 };
            let by = add(times(turn.0[0], f64::from(by[0] * k)), times(turn.0[1], f64::from(down * k)));
            p.at = add(fine(p.at), by).map(|v| v as f32);
        }
        (p.high, p.usual, p.wide) = (h * k, p.usual * h / high, w / h);
    });
    if let Some(l) = edit::video_event_mut(p, clip).and_then(|e| e.attach.as_mut()?.lay.as_mut()).filter(|_| changed) {
        l.part = Some(part);
    }
    changed
}

/// Takes a camera away, and what was put in its place: the clips that were there are in their own frame again.
pub fn remove(p: &mut Project, rt: &Runtime, media: Id, filming: Id, t: Time) {
    let on = |m: &MediaItem| m.crosses.iter().filter(|c| c.place.as_ref().is_some_and(|p| p.filming == filming)).map(|c| c.id).collect::<Vec<_>>();
    for cross in p.media_item(media).map(on).unwrap_or_default() {
        crate::attaching::remove(p, rt, media, cross, t);
    }
    if let Some(m) = p.media.iter_mut().find(|m| m.id == media) {
        m.filmings.retain(|f| f.id != filming);
    }
}

/// What is told while a camera is worked out.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Step {
    /// The picture last read, and the part of them that were (0 to 1).
    Read(i64, f32),
    /// The part of the work that is done once all are read.
    Solve(f32),
}

/// Works out how the camera went in the shot that picture `at` of `src` is in, among the pictures `from` to `to`, looking at
/// one in `step` of them: between those, it goes straight. `tell` says whether to go on. `None`: stopped, or nothing can be
/// told.
pub fn film(src: &dyn VideoSource, id: Id, at: i64, (from, to): (i64, i64), step: i64, tell: &(dyn Fn(Step) -> bool + Sync)) -> Option<Filming> {
    if src.is_still() {
        // A photo: the camera is where it is.
        return camera::solve(&[], 1, 25.0, &|_| true).map(|c| Filming::new(id, 0, c));
    }
    let step = step.max(1);
    // The one it was asked from is looked at.
    let (from, to) = (at - (at - from).max(0) / step * step, at + (to - at).max(0) / step * step);
    let total = (to - from + 1) as f32;
    let (mut trails, mut start, mut end) = (Trails::new(), from, to);
    let mut stopped = false;
    std::thread::scope(|s| {
        let (tx, rx) = std::sync::mpsc::sync_channel::<Gray>(8);
        s.spawn(move || {
            for i in (from..=to).step_by(step as usize) {
                if tx.send(Gray::from_frame(&crate::cross::read(src, i))).is_err() {
                    break;
                }
            }
        });
        for i in (from..=to).step_by(step as usize) {
            let Ok(picture) = rx.recv() else { break };
            if trails.push(picture).cut {
                if i > at {
                    // The shot is over.
                    end = i - step;
                    break;
                }
                start = i;
            }
            if !tell(Step::Read(i, (i - from + 1) as f32 / total)) {
                stopped = true;
                break;
            }
        }
    });
    if stopped {
        return None;
    }
    let (skip, count) = (((start - from) / step) as usize, ((end - start) / step + 1) as usize);
    let trails: Vec<_> = trails.finish().into_iter().filter(|t| t.first >= skip).map(|t| rveg_video::trails::Trail { first: t.first - skip, places: t.places }).collect();
    let camera = camera::solve(&trails, count, src.frame_rate().fps() / step as f64, &|done| tell(Step::Solve(done as f32)))?;
    tell(Step::Solve(1.0)).then(|| Filming::new(id, start, filled(camera, step as usize)))
}

/// A camera known in one picture of `step`, in all of them.
fn filled(camera: Camera, step: usize) -> Camera {
    if step == 1 {
        return camera;
    }
    let between = |(a, la): (Eye, Lens), (b, lb): (Eye, Lens), part: f64| (a.toward(&b, part), Lens { focal: la.focal + part * (lb.focal - la.focal), bend: la.bend + part * (lb.bend - la.bend) });
    let eyes = (0..(camera.eyes.len() - 1) * step + 1).map(|i| {
        let (k, part) = (i / step, (i % step) as f64 / step as f64);
        if part == 0.0 { camera.eyes[k] } else { Some(between(camera.eyes[k]?, camera.eyes[k + 1]?, part)) }
    });
    let spots = camera.spots.iter().map(|s| Spot { first: s.first * step, end: s.end.saturating_sub(1) * step + 1, ..*s });
    Camera { eyes: eyes.collect(), spots: spots.collect(), ..camera }
}

/// The camera in each picture as a short text: differences from a picture to the next, in whole numbers.
mod eyes_text {
    use serde::{Deserializer, Serializer};

    use super::*;

    /// A millionth of a radian and of a meter, more or less: a thousandth of a pixel; a hundred-thousandth for the lens.
    const STEPS: [f64; 8] = [1e6, 1e6, 1e6, 1e5, 1e5, 1e5, 1e5, 1e5];
    /// Far enough for a plane.
    const MOST: i64 = 1_000_000_000_000;

    fn steps((eye, lens): &(Eye, Lens)) -> [i64; 8] {
        let (w, c) = (eye.turn.axis(), eye.at);
        let all = [w[0], w[1], w[2], c[0], c[1], c[2], lens.focal, lens.bend];
        std::array::from_fn(|k| ((all[k] * STEPS[k]).round() as i64).clamp(-MOST, MOST))
    }

    fn eye(steps: &[i64; 8]) -> (Eye, Lens) {
        let v: [f64; 8] = std::array::from_fn(|k| steps[k] as f64 / STEPS[k]);
        (Eye { turn: Turn::around([v[0], v[1], v[2]]), at: [v[3], v[4], v[5]] }, Lens { focal: v[6].clamp(0.05, 100.0), bend: v[7].clamp(-5.0, 5.0) })
    }

    /// What is read of `e` once written.
    pub fn as_read(e: &(Eye, Lens)) -> (Eye, Lens) {
        eye(&steps(e))
    }

    pub fn serialize<S: Serializer>(eyes: &Arc<Vec<Option<(Eye, Lens)>>>, s: S) -> Result<S::Ok, S::Error> {
        let mut text = String::with_capacity(eyes.len() * 32);
        let mut was = [0; 8];
        for e in eyes.iter() {
            if !text.is_empty() {
                text.push(' ');
            }
            let Some(e) = e else { text.push('-'); continue };
            let now = steps(e);
            // What stays at the end of the eight is left out.
            let kept = (0..8).rev().find(|k| now[*k] != was[*k]).map_or(1, |k| k + 1);
            for k in 0..kept {
                if k > 0 {
                    text.push(',');
                }
                text.push_str(&(now[k] - was[k]).to_string());
            }
            was = now;
        }
        s.serialize_str(&text)
    }

    pub fn deserialize<'d, D: Deserializer<'d>>(d: D) -> Result<Eyes, D::Error> {
        let text = String::deserialize(d)?;
        let mut was = [0i64; 8];
        let read = |part: &str| {
            if part == "-" {
                return None;
            }
            for (k, n) in part.split(',').take(8).enumerate() {
                // Damaged, it does not move.
                was[k] = was[k].saturating_add(n.parse::<i64>().unwrap_or(0)).clamp(-MOST, MOST);
            }
            Some(eye(&was))
        };
        Ok(Arc::new(text.split_ascii_whitespace().map(read).collect()))
    }
}

/// The details as a short text: where each is, in thousandths, the picture it is first seen in, and in how many it is.
mod spots_text {
    use serde::{Deserializer, Serializer};

    use super::*;

    const STEPS: f64 = 1000.0;
    /// The sky is no further.
    const MOST: f64 = 1e8;

    fn steps(s: &Spot) -> [i64; 3] {
        // As far as it can be, it stays the same way.
        let k = (MOST / s.at.iter().fold(1e-9, |m: f64, v| m.max(v.abs() * STEPS))).min(1.0);
        s.at.map(|v| (v * STEPS * k).round() as i64)
    }

    pub fn as_read(s: &Spot) -> Spot {
        Spot { at: steps(s).map(|v| v as f64 / STEPS), ..*s }
    }

    pub fn serialize<S: Serializer>(spots: &Arc<Vec<Spot>>, s: S) -> Result<S::Ok, S::Error> {
        let all: Vec<String> = spots.iter().map(|s| { let [x, y, z] = steps(s); format!("{x},{y},{z},{},{}", s.first, s.end.saturating_sub(s.first)) }).collect();
        s.serialize_str(&all.join(" "))
    }

    pub fn deserialize<'d, D: Deserializer<'d>>(d: D) -> Result<Arc<Vec<Spot>>, D::Error> {
        let text = String::deserialize(d)?;
        let read = |part: &str| {
            let mut n = part.split(',').map(|n| n.parse::<i64>().ok());
            let at = [n.next()??, n.next()??, n.next()??].map(|v| v as f64 / STEPS);
            let (first, count) = (usize::try_from(n.next()??).ok()?, usize::try_from(n.next()??).ok()?);
            Some(Spot { at, first, end: first.saturating_add(count) })
        };
        Ok(Arc::new(text.split_ascii_whitespace().filter_map(read).collect()))
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use rveg_core::{FrameRate, Params, PluginInfo, PluginRef, params::values};
    use rveg_video::{Frame, Rgba};

    use crate::model::{MediaSource, ProjectSettings, VideoTrack};
    use crate::render_video::render_at;

    use super::*;

    const W: u32 = 640;
    const H: u32 = 360;
    /// Pictures of the film, at 25 a second.
    pub const COUNT: i64 = 50;

    /// A street filmed on foot: its ground at 0, its walls, and the sky.
    #[derive(Debug)]
    pub struct Street;

    pub fn truth(i: f64) -> (Eye, Lens) {
        let turn = Turn::around([0.0, (5.0 * (0.06 * i).sin()).to_radians(), 0.0]).then(&Turn::around([(12.0 + (0.3 * i).sin()).to_radians(), 0.0, 0.0]));
        (Eye { turn, at: [0.02 * i - 0.5, -1.6 + 0.02 * (0.4 * i).sin(), 0.09 * i] }, Lens { focal: 0.9, bend: 0.0 })
    }

    /// The way the pixel at (`x`, `y`) looks, and from where.
    fn ray(i: f64, x: f64, y: f64) -> (V3, V3) {
        let (eye, lens) = truth(i);
        (eye.at, eye.out(lens.way([(x - 0.5 * f64::from(W)) / f64::from(H), (y - 0.5 * f64::from(H)) / f64::from(H)])))
    }

    impl VideoSource for Street {
        fn size(&self) -> (u32, u32) {
            (W, H)
        }
        fn frame_rate(&self) -> FrameRate {
            FrameRate::FPS_25
        }
        fn duration(&self) -> Option<Time> {
            Some(FrameRate::FPS_25.time_of_frame(COUNT))
        }
        fn frame(&self, i: i64) -> Frame {
            let cell = |a: f64, b: f64, k: f64| {
                let n = ((a * k).floor() * 12.9898 + (b * k).floor() * 78.233 + k).sin() * 43758.5453;
                n - n.floor()
            };
            Frame::from_fn(W, H, |x, y| {
                let (from, way) = ray(i as f64, f64::from(x) + 0.5, f64::from(y) + 0.5);
                let to = |k: usize, at: f64| Some((at - from[k]) / way[k]).filter(|t| *t > 1e-6).unwrap_or(f64::MAX);
                let hits = [(to(1, 0.0), 0), (to(0, -3.0), 1), (to(0, 3.0), 2), (to(2, 40.0), 3)];
                let (t, side) = hits.into_iter().min_by(|a, b| a.0.total_cmp(&b.0)).unwrap();
                let p = add(from, times(way, t));
                let (u, v) = match side { 0 => (p[0], p[2]), 1 | 2 => (p[2], p[1]), _ => (p[0], p[1]) };
                if side > 0 && p[1] < -5.0 {
                    return Rgba::rgb(0.6, 0.75, 0.95);
                }
                let l = 0.25 + 0.3 * cell(u, v, 3.0) + 0.2 * cell(u + 9.0, v, 9.0) * (8.0 / t).min(1.0) + 0.05 * side as f64;
                Rgba::rgb(l as f32, l as f32, l as f32)
            })
        }
    }

    static STREET: PluginInfo = PluginInfo { id: "test.street", name: "Street", category: "Test", params: &[] };

    #[derive(Debug)]
    pub struct StreetGenerator;

    impl rveg_video::VideoGenerator for StreetGenerator {
        fn info(&self) -> &'static PluginInfo {
            &STREET
        }
        fn create(&self, _: &Params, _: u32, _: u32, _: FrameRate) -> Arc<dyn VideoSource> {
            Arc::new(Street)
        }
    }

    /// The camera of the street, as it really went.
    pub fn known(id: Id) -> Filming {
        let eyes = (0..COUNT).map(|i| Some(truth(i as f64))).collect();
        let camera = Camera { kind: Kind::Moves, eyes, zooms: false, spots: Vec::new(), off: 0.0 };
        let eyes = camera.eyes.iter().map(|e| e.map(|e| eyes_text::as_read(&e))).collect();
        Filming { id, first: 0, kind: Kind::Moves, ground: true, zooms: false, eyes: Arc::new(eyes), spots: Arc::new(vec![Spot { at: [1.5, 0.0, 6.0], first: 0, end: 50 }]) }
    }

    /// The street on the second track for two seconds; above it, a red picture half as high as wide.
    pub fn project() -> (Project, Runtime, Id, Id) {
        let mut p = Project::new(ProjectSettings { width: W, height: H, frame_rate: FrameRate::FPS_25, ..Default::default() });
        let generator = |id: &str, values, width, height| MediaSource::VideoGenerator { generator: PluginRef::new(id, values), width, height };
        let media = p.add_media("Street", generator("test.street", Default::default(), W, H));
        let color = p.add_media("Red", generator("rveg.gen.solid", values([("color", [1.0, 0.0, 0.0, 1.0].into())]), 400, 200));
        let (red, film) = (p.new_id(), p.new_id());
        for e in [VideoEvent::new(red, color, Time::ZERO, Time::from_seconds(2.0)), VideoEvent::new(film, media, Time::ZERO, Time::from_seconds(2.0))] {
            let id = p.new_id();
            let mut track = VideoTrack::new(id, "V");
            track.add(e);
            p.video_tracks.push(track);
        }
        let mut registry = crate::Registry::builtin();
        registry.video_generators.push(Arc::new(StreetGenerator));
        let mut rt = Runtime::new(Arc::new(registry));
        rt.sync(&p);
        (p, rt, media, red)
    }

    /// How many pixels of picture `i` are red, and how many of them should not be, or miss: `on` tells what is really on the
    /// rectangle whose corners are these places of the ground.
    fn amiss(p: &Project, rt: &Runtime, i: i64, corners: &[V3; 4]) -> (f32, f32) {
        let f = render_at(p, rt, FrameRate::FPS_25.time_of_frame(i), Quality::FULL);
        let back = Warp::onto(&corners.map(|c| [c[0], c[2]])).unwrap().inverse().unwrap();
        let (mut red, mut wrong) = (0.0, 0.0);
        for (k, px) in f.pixels().iter().enumerate() {
            let (from, way) = ray(i as f64, f64::from(k as u32 % W) + 0.5, f64::from(k as u32 / W) + 0.5);
            let t = -from[1] / way[1];
            let at = add(from, times(way, t));
            let wanted = t > 0.0 && back.apply([at[0], at[2]]).is_some_and(|q| q.iter().all(|v| (0.0..=1.0).contains(v)));
            let there = (px.r - px.g).clamp(0.0, 1.0);
            red += there;
            wrong += (there - if wanted { 1.0 } else { 0.0 }).abs();
        }
        (red, wrong)
    }

    /// Where a place of picture `i` is on the ground of the street.
    fn ground_at(i: f64, q: [f64; 2]) -> V3 {
        let (from, way) = ray(i, q[0] * f64::from(H) + 0.5 * f64::from(W), q[1] * f64::from(H) + 0.5 * f64::from(H));
        add(from, times(way, -from[1] / way[1]))
    }

    #[test]
    fn what_is_put_on_the_ground_stays_there_even_when_the_camera_walks_over_it() {
        let (mut p, rt, media, red) = project();
        let told = std::sync::Mutex::new(Vec::new());
        let id = p.new_id();
        let filming = film(&Street, id, 10, (0, COUNT - 1), 1, &|s| { told.lock().unwrap().push(s); true }).unwrap();
        let told = told.into_inner().unwrap();
        assert!(matches!(told[0], Step::Read(0, _)) && *told.last().unwrap() == Step::Solve(1.0), "{told:?}");
        assert_eq!((filming.first, filming.last(), filming.kind, filming.ground), (0, COUNT - 1, Kind::Moves, true));
        let under = filming.under(10, [0.05, 0.2], 25.0).unwrap();
        assert_eq!(under.on, On::Level);
        p.media[0].filmings.push(filming);
        let there = Spotted { media, filming: id, picture: 10, under, stance: Stance::Flat, size: 1.0 };
        let t = FrameRate::FPS_25.time_of_frame(10);
        let cross = put(&mut p, &rt, red, &there, t).unwrap();
        let c = p.media[0].crosses[0].clone();
        assert_eq!(c.id, cross);
        assert!((c.surface.as_ref().unwrap().proportions() - 2.0).abs() < 0.02, "{:?}", c.surface.as_ref().unwrap().wide);
        // About a third of the picture, right where the mouse was.
        let q = c.surface_at(10.0, 0.0).unwrap();
        assert!((0.4..0.75).contains(&(q[2][0] - q[3][0])) && (c.at(10.0).x - 0.05).abs() < 0.01 && (c.at(10.0).y - 0.2).abs() < 0.01, "{q:?}");
        let corners = q.map(|q| ground_at(10.0, q));
        for i in [0, 10, 20, 30] {
            let (red, wrong) = amiss(&p, &rt, i, &corners);
            assert!(red > 2000.0 && wrong < 0.012 * red + 260.0, "{i}: {wrong} of {red}");
        }
        // Looked at in one picture of two, it is where it was.
        let half = film(&Street, id, 10, (0, COUNT - 1), 2, &|_| true).unwrap();
        assert_eq!((half.first, half.last()), (0, COUNT - 2));
        let mut other = p.clone();
        learn(&mut other.media[0], half);
        for i in [9.0, 10.0, 17.0, 24.5] {
            let (a, b) = (c.surface_at(i, 0.0).unwrap(), other.media[0].crosses[0].surface_at(i, 0.0).unwrap());
            assert!(a.iter().zip(&b).all(|(a, b)| (a[0] - b[0]).hypot(a[1] - b[1]) < 0.006), "{i}: {a:?} {b:?}");
        }
        // Much larger, a part of it is behind the camera at the end: what is before it is still there.
        let mut large = p.clone();
        large.media[0].crosses.clear();
        assert!(put(&mut large, &rt, red, &Spotted { size: 3.0, ..there }, t).is_some());
        let c3 = &large.media[0].crosses[0];
        let corners = c3.surface_at(10.0, 0.0).unwrap().map(|q| ground_at(10.0, q));
        for (i, whole) in [(10, true), (35, false), (42, false)] {
            assert_eq!(c3.surface_at(i as f64, 0.0).is_some(), whole, "{i}");
            let (red, wrong) = amiss(&large, &rt, i, &corners);
            assert!(red > 9000.0 && wrong < 0.02 * red + 400.0, "{i}: {wrong} of {red}");
        }
        // The same once the clip that shows it is cropped.
        let shown = &mut p.video_tracks[1].events[0];
        shown.pan_crop = Some(rveg_video::PanCrop::new(rveg_core::Envelope::constant(rveg_video::CropRect { center_x: 320.0, center_y: 240.0, width: 320.0, height: 180.0, rotation: 0.0 })));
        let scene = crate::attached::Scene::new(&p, &rt);
        let e = &p.video_tracks[0].events[0];
        let laid = scene.laid(e, t).unwrap();
        let want = q.map(|[x, y]| [2.0 * x, 2.0 * (y - 60.0 / 360.0)]);
        assert!(laid.corners.unwrap().iter().zip(&want).all(|(a, b)| (a[0] - b[0]).hypot(a[1] - b[1]) < 1e-3), "{laid:?} {want:?}");
        // A copy of it is moved without it, and it alone when there is no other.
        let copy = VideoEvent { id: p.new_id(), ..p.video_tracks[0].events[0].clone() };
        let (id, was) = (copy.id, p.media[0].crosses[0].clone());
        p.video_tracks[0].events.push(copy);
        for _ in 0..2 {
            assert!(change(&mut p, id, |place| place.at[0] += 0.5));
        }
        assert_eq!((p.media[0].crosses.len(), &p.media[0].crosses[0]), (2, &was));
        assert!((p.media[0].crosses[1].place.as_ref().unwrap().at[0] - was.place.as_ref().unwrap().at[0] - 1.0).abs() < 1e-5);
        assert_ne!(p.media[0].crosses[1].surface, was.surface);
        p.video_tracks[0].events.pop();
        // It goes with what shows it.
        p.video_tracks[1].events[0].length = Time::from_seconds(1.0);
        let scene = crate::attached::Scene::new(&p, &rt);
        let (e, a) = (&p.video_tracks[0].events[0], p.video_tracks[0].events[0].attach.as_ref().unwrap());
        assert_eq!([0.5, 1.5].map(|t| scene.presence(a, crate::attached::Space::Whole(e), Time::from_seconds(t))), [1.0, 0.0]);
    }

    #[test]
    fn it_stands_leans_turns_and_faces_the_camera() {
        let (eye, _) = truth(0.0);
        let under = Under { at: [0.0, 0.0, 5.0], out: [0.0, -1.0, 0.0], on: On::Level };
        let mut p = Place::on(Id(1), &under, &eye, 1.0, 3.0);
        let near = |a: V3, b: V3| assert!(long(sub(a, b)) < 1e-3, "{a:?} {b:?}");
        // Flat: its bottom toward the camera.
        let flat = p.corners(&eye);
        near(times(add(flat[0], flat[2]), 0.5), [0.0, 0.0, 5.0]);
        assert!(flat.iter().all(|c| c[1].abs() < 1e-6) && flat[2][2] < flat[1][2] - 0.99);
        // Standing: its bottom where its middle was.
        p.raised = 90.0;
        let up = p.corners(&eye);
        near(times(add(up[2], up[3]), 0.5), [0.0, 0.0, 5.0]);
        assert!((up[0][1] + 1.0).abs() < 1e-6 && up[1][0] > up[0][0] + 2.9);
        // Turned a quarter, then toward a camera that is on its right.
        p.turned = 90.0;
        let side = p.corners(&eye);
        assert!((side[0][0] - side[1][0]).abs() < 0.3 && (side[0][2] - side[1][2]).abs() > 2.9, "{side:?}");
        (p.turned, p.faces) = (0.0, true);
        let seen = p.corners(&Eye { at: [5.0, -1.6, 5.0], ..eye });
        assert!((seen[0][0] - seen[1][0]).abs() < 1e-6 && seen[1][2] > seen[0][2] + 2.9, "{seen:?}");
        // However it is put on a slope or a wall, standing is upright.
        for (on, out) in [(On::Slope, unit([0.3, -1.0, -0.2])), (On::Wall, [0.0, 0.0, -1.0])] {
            let p = Place::standing(Id(1), &Under { at: [0.0, -1.0, 5.0], out, on }, &eye, (1.0, 2.0), Stance::Facing);
            let c = p.corners(&eye);
            assert!((c[3][1] + 1.0).abs() < 1e-5 && (c[0][1] + 2.0).abs() < 1e-5 && p.stance() == Some(Stance::Facing), "{c:?}");
        }
        // In the air, its middle is where it was put.
        let air = Place::on(Id(1), &Under { at: [0.5, -2.0, 6.0], out: [0.0, 0.0, -1.0], on: On::Air }, &eye, 1.0, 1.0);
        let c = air.corners(&eye);
        near(times(add(c[0], c[2]), 0.5), [0.5, -2.0, 6.0]);
        assert!(c[0][1] < c[3][1] - 0.99);
    }

    #[test]
    fn taken_further_it_looks_the_same_from_there() {
        let eye = (Eye { turn: Turn::around([0.1, 0.3, 0.0]), at: [0.4, -1.6, 1.0] }, Lens { focal: 1.1, bend: -0.1 });
        let under = Under { at: [0.5, -3.0, 9.0], out: [0.0, 0.0, -1.0], on: On::Air };
        let mut p = Place::standing(Id(4), &under, &eye.0, (1.0, 3.0), Stance::Standing);
        let corner = |p: &Place, eye: &(Eye, Lens)| p.seen_by(eye).apply([0.0, 0.0]).unwrap();
        let (was, at) = (corner(&p, &eye), p.at);
        p.away(8.0, &eye.0);
        assert!((0..2).all(|i| (corner(&p, &eye)[i] - was[i]).abs() < 1e-5) && p.high == 8.0 && p.usual == 8.0 && p.far == 8.0, "{p:?}");
        // When the camera goes aside, it moves 8 times less.
        let aside = (Eye { at: add(eye.0.at, times(eye.0.out([1.0, 0.0, 0.0]), 0.2)), ..eye.0 }, Lens { bend: 0.0, ..eye.1 });
        let eye = (eye.0, Lens { bend: 0.0, ..eye.1 });
        let (far, mut near) = (corner(&p, &aside)[0] - corner(&p, &eye)[0], p.clone());
        near.away(1.0, &eye.0);
        let by = corner(&near, &aside)[0] - corner(&near, &eye)[0];
        assert!((by / far - 8.0).abs() < 0.01 && (0..3).all(|i| (near.at[i] - at[i]).abs() < 1e-4) && near.high == 1.0, "{by} {far} {near:?}");
    }

    #[test]
    fn a_camera_is_written_and_read_again_and_what_is_in_its_place_is_where_it_was() {
        let (mut p, rt, media, red) = project();
        let id = p.new_id();
        let mut filming = known(id);
        Arc::make_mut(&mut filming.eyes)[45] = None;
        p.media[0].filmings.push(filming.clone());
        let under = filming.under(5, [0.1, 0.25], 25.0).unwrap();
        let cross = put(&mut p, &rt, red, &Spotted { media, filming: id, picture: 5, under, stance: Stance::Standing, size: 1.3 }, Time::from_seconds(0.2)).unwrap();
        let text = serde_json::to_string(&p).unwrap();
        let mut q: Project = serde_json::from_str(&text).unwrap();
        crate::settle(&mut q);
        assert_eq!(q, p);
        assert_eq!(q.media[0].filmings[0].eye(45), None);
        let c = &q.media[0].crosses[0];
        assert_eq!((c.id, c.presence(44.0, 2.0), c.presence(45.0, 2.0), c.presence(46.0, 2.0), c.presence(51.0, 2.0)), (cross, 1.0, 0.0, 1.0, 0.0));
        // Damaged, it is read as well as can be.
        let odd: Filming = serde_json::from_str(r#"{"id":4,"first":2,"kind":"moves","eyes":"1,2,x - 99999999999999999999 ,,,","spots":"1,2 1,2,3,4,5 a"}"#).unwrap();
        assert_eq!((odd.eyes.len(), odd.spots.len(), odd.eyes[1]), (4, 1, None));
        // Without its camera, it is a surface like the others.
        q.media[0].filmings.clear();
        crate::settle(&mut q);
        let c = &q.media[0].crosses[0];
        assert!(c.place.is_none() && c.surface_at(5.0, 0.0).is_some());
        assert_eq!(q.repair(), 0);
    }

    #[test]
    fn a_project_that_is_opened_shows_what_is_in_its_places_and_has_its_history() {
        let (mut p, rt, media, red) = project();
        let id = p.new_id();
        p.media[0].filmings.push(known(id));
        let under = p.media[0].filmings[0].under(5, [0.1, 0.25], 25.0).unwrap();
        let there = Spotted { media, filming: id, picture: 5, under, stance: Stance::Standing, size: 1.0 };
        let mut d = crate::Document::new(p);
        assert!(d.edit("Place", |p| { put(p, &rt, red, &there, Time::from_seconds(0.2)); }) && d.edit("Turn", |p| { change(p, red, |p| p.turned = 20.0); }));
        // Read as an export does, without any change after: it is seen.
        let q = crate::document::from_json(&crate::document::to_json(&d.project)).unwrap();
        assert!(q == d.project && q.media[0].crosses[0].placed_at(7.0).is_some());
        let folder = std::env::temp_dir().join(format!("rustyveg-place-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let path = folder.join("place.rveg");
        d.save_as(&path).unwrap();
        let mut again = crate::Document::open(&path).unwrap();
        assert!(again.project == d.project && again.history.len() == 2);
        again.undo();
        assert!(again.project.media[0].crosses[0].placed_at(7.0).is_some() && place_of(&again.project, red).unwrap().2.turned == 0.0);
        std::fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn a_shot_worked_out_again_keeps_what_is_in_its_place_where_it_is_seen() {
        let (mut p, rt, media, red) = project();
        let id = p.new_id();
        let whole = known(id);
        let part = Filming { first: 5, eyes: Arc::new(whole.eyes[5..30].to_vec()), ..whole.clone() };
        p.media[0].filmings.push(part.clone());
        let under = part.under(12, [-0.1, 0.2], 25.0).unwrap();
        put(&mut p, &rt, red, &Spotted { media, filming: id, picture: 12, under, stance: Stance::Standing, size: 1.0 }, Time::from_seconds(0.5)).unwrap();
        let was = p.media[0].crosses[0].clone();
        // The same street, as seen from elsewhere and three times larger.
        let (turn, size) = (Turn::around([0.02, 0.7, -0.01]), 3.0);
        let eyes = whole.eyes.iter().map(|e| e.map(|(e, l)| (Eye { turn: turn.back().then(&e.turn), at: add(times(turn.of(e.at), size), [4.0, 0.0, -2.0]) }, l))).collect();
        let new = Filming { id: Id(900), eyes: Arc::new(eyes), ..whole };
        learn(&mut p.media[0], new);
        assert_eq!(p.media[0].filmings.iter().map(|f| f.id).collect::<Vec<_>>(), [Id(900)]);
        let now = &p.media[0].crosses[0];
        for i in [5, 12, 20, 29] {
            let (a, b) = (was.surface_at(f64::from(i), 0.0), now.surface_at(f64::from(i), 0.0));
            let (Some(a), Some(b)) = (a, b) else { assert_eq!(a, b); continue };
            assert!(a.iter().zip(&b).all(|(a, b)| (a[0] - b[0]).hypot(a[1] - b[1]) < 2e-4), "{i}: {a:?} {b:?}");
        }
        assert!(now.surface_at(2.0, 0.0).is_some() && !was.is_filmed(2.0));
    }

    #[test]
    fn a_shot_that_was_only_seen_to_turn_then_goes_keeps_what_is_in_it() {
        // On a tripod at first, as far as was known.
        let (mut p, rt, media, red) = project();
        let id = p.new_id();
        let (eye, lens) = truth(0.0);
        let turns = Filming { kind: Kind::Turns, first: 0, eyes: Arc::new(vec![Some((Eye { at: [0.0, -1.6, 0.0], ..eye }, lens)); 3]), spots: Arc::default(), ..known(id) };
        p.media[0].filmings.push(turns.clone());
        let under = turns.under(1, [0.1, 0.1], 25.0).unwrap();
        put(&mut p, &rt, red, &Spotted { media, filming: id, picture: 1, under, stance: Stance::Flat, size: 1.0 }, Time::ZERO).unwrap();
        let was = p.media[0].crosses[0].surface_at(1.0, 0.0).unwrap();
        let solved = film(&Street, Id(77), 1, (0, 40), 1, &|_| true).unwrap();
        learn(&mut p.media[0], solved);
        let now = p.media[0].crosses[0].surface_at(1.0, 0.0).unwrap();
        assert!(was.iter().zip(&now).all(|(a, b)| (a[0] - b[0]).hypot(a[1] - b[1]) < 1e-3), "{was:?} {now:?}");
        // It is now on the ground, and stays there.
        let (a, b) = (p.media[0].crosses[0].at(1.0), p.media[0].crosses[0].at(20.0));
        let there = |i: f64, m: Motion| ground_at(i, [f64::from(m.x), f64::from(m.y)]);
        assert!(long(sub(there(1.0, a), there(20.0, b))) < 0.15, "{a:?} {b:?}");
    }

    #[test]
    fn the_letters_of_a_title_are_what_is_put_in_the_place() {
        let (mut p, mut rt, _, red) = project();
        let blank = crate::subtitles::title_picture(&mut p, "Titles");
        rt.sync(&p);
        let mut title = VideoEvent::new(p.new_id(), blank, Time::ZERO, Time::from_seconds(2.0));
        title.fx.push(PluginRef::new(crate::subtitles::TITLE, values([("text", rveg_core::ParamValue::Text("HELLO".into()))])));
        assert!(crate::subtitles::is_title_clip(&p, &title));
        let [x0, y0, x1, y1] = shown_of(&p, &rt, &title, Time::from_seconds(1.0)).unwrap();
        assert!(x1 - x0 < 1.2 && y1 - y0 < 0.3 && x1 - x0 > 2.0 * (y1 - y0) && (x0 + x1).abs() < 0.05, "{x0} {y0} {x1} {y1}");
        // More words: the letters are where they were, as large.
        let (filming, media) = (known(p.new_id()), p.media[0].id);
        let there = Spotted { media, filming: filming.id, picture: 0, under: filming.under(0, [0.0, 0.2], 25.0).unwrap(), stance: Stance::Flat, size: 1.0 };
        p.media[0].filmings.push(filming);
        let id = title.id;
        p.video_tracks[0].events.insert(0, title);
        put(&mut p, &rt, id, &there, Time::ZERO).unwrap();
        let first = place_of(&p, id).unwrap().2.clone();
        let (_, before) = fitted(&p)[0];
        let e = edit::video_event_mut(&mut p, id).unwrap();
        e.fx[0].params.insert("text".into(), rveg_core::ParamValue::Text("HELLO HELLO\nHELLO".into()));
        assert_ne!(fitted(&p)[0], (id, before));
        let part = shown_of(&p, &rt, edit::video_event(&p, id).unwrap(), Time::ZERO).unwrap();
        assert!(refit(&mut p, id, part) && !refit(&mut p, id, part));
        let now = place_of(&p, id).unwrap().2;
        assert!((1.9..2.6).contains(&(now.high * now.wide / first.high / first.wide)) && (1.8..3.3).contains(&(now.high / first.high)), "{} x {} then {} x {}", first.wide, first.high, now.wide, now.high);
        let c = &p.media[0].crosses[0];
        assert!((c.at(0.0).x).abs() < 0.02, "{:?}", c.at(0.0));
        // Without its camera, it is in its own frame again.
        let filming = now.filming;
        remove(&mut p, &rt, media, filming, Time::ZERO);
        assert!(p.media[0].crosses.is_empty() && p.media[0].filmings.is_empty() && edit::video_event(&p, id).unwrap().attach.is_none());
        // A picture is all of it, as it is in the frame.
        let red = p.video_tracks.iter().flat_map(|t| &t.events).find(|e| e.id == red).unwrap();
        let [x0, y0, x1, y1] = shown_of(&p, &rt, red, Time::ZERO).unwrap();
        assert!((x1 - x0 - 16.0 / 9.0).abs() < 0.01 && (y1 - y0 - 8.0 / 9.0).abs() < 0.01, "{x0} {y0} {x1} {y1}");
    }
}
