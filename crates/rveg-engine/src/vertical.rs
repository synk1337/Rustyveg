//! A wide project made upright (TikTok, Shorts, Reels), square, or any other shape.
//!
//! Each clip gets a frame of the new shape that goes after its subject, as an operator would
//! ([`crate::operator`]): a person ([`Seen`]), the one that was pointed at ([`Chosen`]), or the
//! middle, where a game happens. The camera of a player laid over a game ([`crate::facecam`]) becomes
//! a clip of its own, above, below or over the game; two people too far apart to fit in the frame can
//! be shown one above the other.
//!
//! What it leaves are ordinary clips, with ordinary Pan/Crop keyframes: everything can be changed
//! afterwards. What the clips did stays: a zoom is still there, on its beat; a picture in a corner
//! keeps its place; titles are made to fit.

use std::collections::HashMap;

use rveg_core::{Curve, Envelope, Keyframe, Param, ParamValue, Params, PluginRef, Time};
use rveg_video::VideoSource;
use rveg_video::faces::Face;
use rveg_video::pancrop::{Bars, CropRect, PanCrop};
use rveg_video::title;

use crate::attached::Scene;
use crate::edit::part_of_video;
use crate::facecam::{self, Part};
use crate::model::{Id, MediaSource, Project, VideoEvent, VideoTrack};
use crate::operator::{Aim, Hand, path, strokes};
use crate::render_video::{clamp_index, source_position};
use crate::runtime::Runtime;
use crate::subtitles::TITLE;
use crate::watch::{Look, Seen};

/// How the picture is laid out in its new shape.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum Layout {
    /// The frame follows the subject.
    #[default]
    Follow,
    /// The same, but two people too far apart are shown one above the other.
    Two,
    /// The player's camera above the game, below it, or over it.
    CamAbove,
    CamBelow,
    CamOver,
    /// The whole picture, over itself enlarged and blurred.
    Whole,
}

impl Layout {
    pub const ALL: [Layout; 6] = [Layout::Follow, Layout::Two, Layout::CamAbove, Layout::CamBelow, Layout::CamOver, Layout::Whole];

    /// It needs to know where the player's camera is.
    pub fn has_camera(self) -> bool {
        matches!(self, Layout::CamAbove | Layout::CamBelow | Layout::CamOver)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Wish {
    /// Width over height.
    pub shape: f64,
    pub layout: Layout,
    /// How much closer than the largest frame that fits in the picture.
    pub zoom: f64,
    /// From lively (0) to calm (1).
    pub calm: f64,
    /// The part of the height the player's camera takes; `None`: as its own proportions ask.
    pub share: Option<f64>,
}

impl Default for Wish {
    fn default() -> Wish {
        Wish { shape: 9.0 / 16.0, layout: Layout::Follow, zoom: 1.0, calm: 0.5, share: None }
    }
}

impl Wish {
    /// The size of a project made from one of `old` pixels: as sharp, on its shorter side.
    pub fn size(&self, old: (u32, u32)) -> (u32, u32) {
        let short = f64::from(old.0.min(old.1));
        let even = |v: f64| ((v / 2.0).round() as u32 * 2).clamp(16, 7680);
        if self.shape < 1.0 { (even(short), even(short / self.shape)) } else { (even(short * self.shape), even(short)) }
    }
}

/// In the shot of a media where the picture `frame` is, the frame goes after what is `at` (0..1 from
/// the left and the top): the person who is there, or the place.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Chosen {
    pub media: Id,
    pub frame: i64,
    pub at: [f32; 2],
}

/// Everything known of the pictures of a project.
#[derive(Clone, Debug, Default)]
pub struct Eyes {
    pub seen: HashMap<Id, Vec<Seen>>,
    /// The cameras of the players, and whether they are sure (found by their edges, or drawn).
    pub cams: HashMap<Id, (Part, bool)>,
    /// Those drawn by hand, or said not to be there.
    pub drawn: HashMap<Id, Option<Part>>,
    pub chosen: Vec<Chosen>,
}

/// The shot of a media: which part that was watched, and which one of its shots.
type Shot = (usize, usize);

impl Eyes {
    /// The pictures still to be watched for the clips of `ids` (all without it): media, first, last.
    /// Those that cannot be read, or not yet, are left out.
    pub fn missing(&self, p: &Project, rt: &Runtime, ids: Option<&[Id]>) -> Vec<(Id, i64, i64)> {
        let mut out: Vec<(Id, i64, i64)> = Vec::new();
        for e in events(p, ids) {
            if !filmed(p, e.media) {
                continue;
            }
            let src = rt.shown(e);
            if !rt.has_video(e.media) {
                continue;
            }
            let span = if src.is_still() { Some((0, 0)) } else { crate::render_video::source_span(src.as_ref(), e, p.settings.frame_rate) };
            let Some((a, b)) = span else { continue };
            if self.seen.get(&e.media).is_some_and(|all| all.iter().any(|s| s.first <= a && b <= s.last)) {
                continue;
            }
            // Pieces of the same recording close to each other are read at once.
            let gap = (3.0 * src.frame_rate().fps()) as i64;
            let (mut a, mut b) = (a, b);
            out.retain(|(m, c, d)| {
                let apart = *m != e.media || *c > b + gap || *d + gap < a;
                if !apart {
                    (a, b) = (a.min(*c), b.max(*d));
                }
                apart
            });
            out.push((e.media, a, b));
        }
        out
    }

    /// The timelines inside `p` may have changed since they were watched.
    pub fn forget_timelines(&mut self, p: &Project) {
        self.seen.retain(|id, _| !p.is_timeline(*id));
        self.cams.retain(|id, _| !p.is_timeline(*id));
    }

    pub fn learn(&mut self, media: Id, seen: Seen) {
        let all = self.seen.entry(media).or_default();
        all.retain(|s| !(seen.first <= s.first && s.last <= seen.last));
        all.push(seen);
        self.cams.remove(&media);
        if let Some(cam) = facecam::find(all) {
            self.cams.insert(media, cam);
        }
    }

    /// The player's camera in a media.
    pub fn cam(&self, media: Id) -> Option<Part> {
        match self.drawn.get(&media) {
            Some(drawn) => *drawn,
            None => self.cams.get(&media).map(|c| c.0),
        }
    }

    /// The player's camera, if there is no doubt.
    pub fn sure_cam(&self, media: Id) -> Option<Part> {
        match self.drawn.get(&media) {
            Some(drawn) => *drawn,
            None => self.cams.get(&media).filter(|c| c.1).map(|c| c.0),
        }
    }

    /// The layout that suits the clips of `ids`.
    pub fn suggest(&self, p: &Project, ids: Option<&[Id]>) -> Layout {
        let (mut with, mut all) = (Time::ZERO, Time::ZERO);
        for e in events(p, ids).filter(|e| filmed(p, e.media)) {
            all += e.length;
            if self.sure_cam(e.media).is_some() {
                with += e.length;
            }
        }
        if with > Time::ZERO && with.seconds() > 0.3 * all.seconds() { Layout::CamAbove } else { Layout::Follow }
    }

    fn shot(&self, media: Id, frame: i64) -> Option<Shot> {
        let all = self.seen.get(&media)?;
        let k = all.iter().position(|s| s.first <= frame && frame <= s.last)?;
        Some((k, all[k].cuts.partition_point(|c| *c <= frame)))
    }

    /// The looks at a shot.
    fn looks(&self, media: Id, (k, shot): Shot) -> &[Look] {
        let s = &self.seen[&media][k];
        let from = if shot == 0 { s.first } else { s.cuts[shot - 1] };
        let to = s.cuts.get(shot).copied().unwrap_or(s.last + 1);
        let at = |f: i64| s.looks.partition_point(|l| l.frame < f);
        &s.looks[at(from)..at(to)]
    }

    /// What was pointed at in a shot.
    fn pointed(&self, media: Id, shot: Shot) -> Option<&Chosen> {
        self.chosen.iter().rev().find(|c| c.media == media && self.shot(media, c.frame) == Some(shot))
    }

    /// The faces that were seen in a picture, or at the closest look.
    pub fn faces(&self, media: Id, frame: i64) -> impl Iterator<Item = &Face> {
        let near = |s: &(usize, usize)| self.looks(media, *s).iter().min_by_key(|l| (l.frame - frame).abs());
        self.shot(media, frame).as_ref().and_then(near).into_iter().flat_map(|l| &l.faces).filter(|f| f.score > crate::lost::GUESS)
    }

    /// What was pointed at in the shot of a picture.
    pub fn chosen_at(&self, media: Id, frame: i64) -> Option<Chosen> {
        self.pointed(media, self.shot(media, frame)?).copied()
    }

    /// The frame goes after what is `at` in the shot of the picture `frame`.
    pub fn choose(&mut self, media: Id, frame: i64, at: [f32; 2]) {
        self.forget(media, frame);
        self.chosen.push(Chosen { media, frame, at });
    }

    /// Nothing was pointed at in this shot any more. Whether something was.
    pub fn forget(&mut self, media: Id, frame: i64) -> bool {
        let shot = self.shot(media, frame);
        let before = self.chosen.len();
        let kept: Vec<Chosen> = self.chosen.iter().filter(|c| c.media != media || self.shot(media, c.frame) != shot).copied().collect();
        self.chosen = kept;
        self.chosen.len() < before
    }
}

fn events<'a>(p: &'a Project, ids: Option<&'a [Id]>) -> impl Iterator<Item = &'a VideoEvent> {
    p.video_tracks.iter().flat_map(|t| &t.events).filter(move |e| ids.is_none_or(|ids| ids.contains(&e.id)))
}

/// It shows something that was filmed, recorded or photographed; or a timeline, which may well.
pub fn filmed(p: &Project, media: Id) -> bool {
    p.media_item(media).is_some_and(|m| matches!(m.source, MediaSource::File { .. } | MediaSource::Timeline))
}

// ---------------------------------------------------------------------------------------------
// The subject of a shot

/// Someone, from look to look.
#[derive(Clone, Debug)]
struct Person {
    faces: Vec<Option<Face>>,
    /// How much there is of them.
    weight: f32,
}

/// Looks during which someone can turn away without becoming someone else.
const AWAY: usize = 9;
/// How much smaller than the first person one can be and still count.
const COUNTS: f32 = 0.4;
/// The part of the frame people must fit in.
const FITS: f64 = 0.86;
/// How much changing from a person to another costs, in looks.
const SWITCH: f32 = 9.0;

/// The people of a shot, the most important first, but the player's camera `cam`.
fn people(looks: &[Look], cam: Option<Part>) -> Vec<Person> {
    let in_cam = |f: &Face| cam.is_some_and(|[l, t, r, b]| (l..r).contains(&f.x) && (t..b).contains(&f.y));
    let mut all: Vec<(Person, usize, Face)> = Vec::new();
    for (i, l) in looks.iter().enumerate() {
        let mut taken = vec![false; all.len()];
        for f in l.faces.iter().filter(|f| !in_cam(f)) {
            let near = |(_, last, g): &(Person, usize, Face)| {
                let away = (f.x - g.x).abs() / f.w.max(g.w) + (f.y - g.y).abs() / f.h.max(g.h);
                (i - last <= AWAY && away < 0.9 + 0.1 * (i - last) as f32 && (0.5..2.0).contains(&(f.h / g.h))).then_some(away)
            };
            let who = (0..taken.len()).filter(|k| !taken[*k]).filter_map(|k| Some((near(&all[k])?, k))).min_by(|a, b| a.0.total_cmp(&b.0));
            let k = who.map_or_else(
                || {
                    all.push((Person { faces: vec![None; looks.len()], weight: 0.0 }, i, *f));
                    taken.push(false);
                    all.len() - 1
                },
                |(_, k)| k,
            );
            taken[k] = true;
            let person = &mut all[k];
            person.0.faces[i] = Some(*f);
            // Larger, surer and closer to the middle.
            person.0.weight += f.h.sqrt() * f.score * (1.2 - 0.6 * (f.x - 0.5).abs());
            (person.1, person.2) = (i, *f);
        }
    }
    let there = |p: &Person| p.faces.iter().flatten().count();
    let mut people: Vec<Person> = all.into_iter().map(|a| a.0).filter(|p| there(p) >= 3.min(looks.len()) && 8 * there(p) >= looks.len()).collect();
    people.sort_by(|a, b| b.weight.total_cmp(&a.weight));
    people.truncate(8);
    people
}

/// Where the subject is at a look (0..1 from the left and the top), and how much it counts.
type Target = ([f64; 2], f64);

/// Whom to follow at each look of a shot, and with whom: those who fit with them in a frame `reach`
/// wide (of the width of the picture).
fn followed(people: &[Person], reach: f64, looks: usize) -> Vec<Target> {
    let score = |p: &Person, i: usize| p.faces[i].map_or(0.0, |f| f.h.sqrt() * f.score * (1.2 - 0.6 * (f.x - 0.5).abs()));
    // The best way through the people: staying with someone, unless another one is worth it.
    let usual = people.first().map_or(0.0, |p| p.weight / p.faces.iter().flatten().count().max(1) as f32);
    let mut best: Vec<f32> = vec![0.0; people.len()];
    let mut from: Vec<Vec<usize>> = Vec::with_capacity(looks);
    for i in 0..looks {
        let (top, top_at) = best.iter().enumerate().fold((f32::MIN, 0), |(m, a), (k, v)| if *v > m { (*v, k) } else { (m, a) });
        let (mut next, mut back) = (best.clone(), (0..people.len()).collect::<Vec<_>>());
        for (k, p) in people.iter().enumerate() {
            if top - SWITCH * usual > best[k] {
                (next[k], back[k]) = (top - SWITCH * usual, top_at);
            }
            next[k] += score(p, i);
        }
        best = next;
        from.push(back);
    }
    let mut who = best.iter().enumerate().max_by(|a, b| a.1.total_cmp(b.1)).map_or(0, |(k, _)| k);
    let mut out = vec![([0.5, 0.5], 0.0); looks];
    for i in (0..looks).rev() {
        if let Some(f) = people.get(who).and_then(|p| p.faces[i]) {
            let (mut l, mut r) = (f64::from(f.x - f.w / 2.0), f64::from(f.x + f.w / 2.0));
            let y = f64::from(f.y);
            for p in people.iter().filter(|p| p.weight > COUNTS * people[0].weight) {
                if let Some(g) = p.faces[i] {
                    let (a, b) = (l.min(f64::from(g.x - g.w / 2.0)), r.max(f64::from(g.x + g.w / 2.0)));
                    if b - a <= FITS * reach {
                        (l, r) = (a, b);
                    }
                }
            }
            out[i] = ([(l + r) / 2.0, y], 1.0);
        }
        if let Some(back) = from[i].get(who) {
            who = *back;
        }
    }
    out
}

/// One person, all along.
fn alone(p: &Person) -> Vec<Target> {
    p.faces.iter().map(|f| f.map_or(([0.5, 0.5], 0.0), |f| ([f64::from(f.x), f64::from(f.y)], 1.0))).collect()
}

/// Where it moves, when that is clear all along the shot; otherwise nowhere in particular.
fn moving(looks: &[Look]) -> Vec<Target> {
    let mut clear: Vec<f32> = looks.iter().map(|l| l.action[2]).collect();
    clear.sort_by(f32::total_cmp);
    let sure = clear.get(clear.len() / 2).is_some_and(|c| *c > 0.45);
    looks.iter().map(|l| if sure { ([f64::from(l.action[0]), f64::from(l.action[1])], 0.3 * f64::from(l.action[2])) } else { ([0.5, 0.5], 0.2) }).collect()
}

/// What a frame goes after in a shot.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum After {
    Subject,
    /// The place where a game happens.
    Game,
    /// One of the two people, from the left.
    Left,
    Right,
}

impl Eyes {
    /// The two people of a shot who do not fit together in a frame `reach` wide, from the left.
    fn pair(&self, media: Id, shot: Shot, reach: f64) -> Option<[Person; 2]> {
        if self.pointed(media, shot).is_some() {
            return None;
        }
        let looks = self.looks(media, shot);
        let mut people = people(looks, self.sure_cam(media)).into_iter();
        let (a, b) = (people.next()?, people.next()?);
        let both: Vec<(Face, Face)> = a.faces.iter().zip(&b.faces).filter_map(|(a, b)| Some(((*a)?, (*b)?))).collect();
        if b.weight < COUNTS * a.weight || 2 * both.len() < looks.len() {
            return None;
        }
        let mut wide: Vec<f32> = both.iter().map(|(a, b)| (a.x + a.w / 2.0).max(b.x + b.w / 2.0) - (a.x - a.w / 2.0).min(b.x - b.w / 2.0)).collect();
        wide.sort_by(f32::total_cmp);
        if f64::from(wide[wide.len() / 2]) <= FITS * reach {
            return None;
        }
        let left = both.iter().filter(|(a, b)| a.x < b.x).count() * 2 >= both.len();
        Some(if left { [a, b] } else { [b, a] })
    }

    /// How far from the middle a frame `reach` wide goes so as not to show an edge of the player's
    /// camera, when that is little.
    fn aside(&self, media: Id, reach: f64) -> f64 {
        let Some([l, _, r, _]) = self.cam(media).map(|c| c.map(f64::from)) else { return 0.0 };
        let (from, to) = (0.5 - reach / 2.0, 0.5 + reach / 2.0);
        match (r - from, to - l) {
            (over, _) if over > 0.0 && over < 0.12 * reach => over,
            (_, over) if over > 0.0 && over < 0.12 * reach => -over,
            _ => 0.0,
        }
    }

    fn targets(&self, media: Id, shot: Shot, after: After, reach: f64) -> Vec<Target> {
        let looks = self.looks(media, shot);
        if let After::Left | After::Right = after
            && let Some([l, r]) = self.pair(media, shot, reach)
        {
            return alone(if after == After::Left { &l } else { &r });
        }
        if let Some(c) = self.pointed(media, shot) {
            // The person who is there, or the place itself.
            let i = looks.iter().enumerate().min_by_key(|(_, l)| (l.frame - c.frame).abs()).map_or(0, |(i, _)| i);
            let on = |f: &Face| (f.x - c.at[0]).abs() < 0.9 * f.w && (f.y - c.at[1]).abs() < 0.8 * f.h;
            let near = i.saturating_sub(3)..(i + 4).min(looks.len());
            let person = people(looks, None).into_iter().find(|p| p.faces[near.clone()].iter().flatten().any(on));
            return person.map_or_else(|| vec![(c.at.map(f64::from), 1.0); looks.len()], |p| alone(&p));
        }
        if after == After::Game {
            return vec![([0.5 + self.aside(media, reach), 0.5], 1.0); looks.len()];
        }
        let people = people(looks, self.sure_cam(media));
        if people.is_empty() { moving(looks) } else { followed(&people, reach, looks.len()) }
    }
}

// ---------------------------------------------------------------------------------------------
// The frames

/// A part of the output: left, top, right, bottom (0..1).
type Place = [f64; 4];
const ALL: Place = [0.0, 0.0, 1.0, 1.0];

/// Seconds between two instants of the path of a frame.
const DT: f64 = 0.125;
/// How far from the path the keyframes may take the frame, in widths of the frame.
const NEAR: f64 = 0.008;
/// How high a face is in the frame: this much above the middle.
const ABOVE: f64 = 0.1;

/// A part of a clip that is one shot: its project frames, from `first` to `last` included.
#[derive(Clone, Copy, Debug)]
struct Run {
    first: i64,
    last: i64,
    shot: Option<Shot>,
}

/// How a clip sits in the old frame.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Sits {
    /// It fills it, or shows whole in it.
    Whole,
    /// Turned.
    Turned,
    /// Smaller, somewhere: a picture in the picture.
    Card,
}

struct Making<'a> {
    rt: &'a Runtime,
    eyes: &'a Eyes,
    wish: &'a Wish,
    old: (u32, u32),
    new: (u32, u32),
    rate: rveg_core::FrameRate,
}

/// Where the frame is, in pixels of the source: center and width.
type Framed = [f64; 3];

impl Making<'_> {
    fn old_aspect(&self) -> f64 {
        f64::from(self.old.0) / f64::from(self.old.1)
    }

    fn aspect(&self) -> f64 {
        f64::from(self.new.0) / f64::from(self.new.1)
    }

    fn sits(&self, e: &VideoEvent, src: (u32, u32)) -> Sits {
        let Some(pc) = &e.pan_crop else { return Sits::Whole };
        let (sw, sh) = (f64::from(src.0), f64::from(src.1));
        let r = pc.rect_at(e.length.scale(0.5), src, self.old).seen(pc.fit(), self.old_aspect());
        let turn = r.rotation.rem_euclid(360.0);
        if turn > 0.5 && turn < 359.5 {
            return Sits::Turned;
        }
        let inside = r.center_x - r.width / 2.0 > -0.02 * sw && r.center_x + r.width / 2.0 < 1.02 * sw && r.center_y - r.height / 2.0 > -0.02 * sh && r.center_y + r.height / 2.0 < 1.02 * sh;
        let whole = (r.center_x - sw / 2.0).abs() < 0.03 * r.width && (r.center_y - sh / 2.0).abs() < 0.03 * r.height && (r.width < 1.03 * sw || r.height < 1.03 * sh);
        if inside || whole { Sits::Whole } else { Sits::Card }
    }

    /// The part of the source the old frame shows at local time `t` (pixels).
    fn area(&self, e: &VideoEvent, src: (u32, u32), t: Time) -> [f64; 4] {
        let (sw, sh) = (f64::from(src.0), f64::from(src.1));
        let Some(pc) = &e.pan_crop else { return [0.0, 0.0, sw, sh] };
        let r = pc.rect_at(t, src, self.old).seen(pc.fit(), self.old_aspect());
        let a = [(r.center_x - r.width / 2.0).max(0.0), (r.center_y - r.height / 2.0).max(0.0), (r.center_x + r.width / 2.0).min(sw), (r.center_y + r.height / 2.0).min(sh)];
        if a[2] - a[0] < 1.0 || a[3] - a[1] < 1.0 { [0.0, 0.0, sw, sh] } else { a }
    }

    /// The largest frame that fits in `area` to fill `place`, brought closer.
    fn slice(&self, area: [f64; 4], place: Place, zoom: f64) -> (f64, f64) {
        let shape = self.aspect() * (place[2] - place[0]) / (place[3] - place[1]);
        let (w, h) = (area[2] - area[0], area[3] - area[1]);
        let (w, h) = if w / h > shape { (h * shape, h) } else { (w, w / shape) };
        (w / zoom, h / zoom)
    }

    /// The shots of a clip, by project frame.
    fn runs(&self, e: &VideoEvent) -> Vec<Run> {
        let Some((first, last)) = crate::track::event_frames(e, self.rate) else { return Vec::new() };
        if !self.eyes.seen.contains_key(&e.media) {
            return vec![Run { first, last, shot: None }];
        }
        let mut out: Vec<Run> = Vec::new();
        for f in first..=last {
            let shot = self.eyes.shot(e.media, picture_of(self.rt, e, self.rate.time_of_frame(f)));
            match out.last_mut() {
                // What was not watched goes with what comes before.
                Some(r) if r.shot == shot || shot.is_none() => r.last = f,
                Some(r) if r.shot.is_none() => (r.last, r.shot) = (f, shot),
                _ => out.push(Run { first: f, last: f, shot }),
            }
        }
        out
    }

    fn position(&self, src: &dyn VideoSource, e: &VideoEvent, t: Time) -> f64 {
        if src.is_still() {
            return 0.0;
        }
        source_position(src, e, (t - e.start).max(Time::ZERO).min((e.length - Time(1)).max(Time::ZERO)))
    }

    /// From the frame that shows `[center x, center y, width]` in `place` to the frame of the whole
    /// output.
    fn spread(&self, [cx, cy, w]: Framed, place: Place) -> CropRect {
        let width = w / (place[2] - place[0]);
        let height = width / self.aspect();
        CropRect { center_x: cx + width * (0.5 - (place[0] + place[2]) / 2.0), center_y: cy + height * (0.5 - (place[1] + place[3]) / 2.0), width, height, rotation: 0.0 }
    }
}

/// A shot played by one or more clips in a row: the frame goes on from one to the next (the
/// silences cut out of a speech leave it still).
struct Take<'a> {
    parts: Vec<(&'a VideoEvent, Run)>,
}

/// The takes of the clips of a track.
fn takes<'a>(m: &Making, events: impl Iterator<Item = &'a VideoEvent>) -> Vec<Take<'a>> {
    let mut out: Vec<Take> = Vec::new();
    for e in events {
        for run in m.runs(e) {
            let goes_on = out.last().and_then(|t| t.parts.last()).is_some_and(|(b, r)| b.id != e.id && b.end() == e.start && b.media == e.media && r.shot == run.shot && r.shot.is_some());
            match out.last_mut() {
                Some(t) if goes_on => t.parts.push((e, run)),
                _ => out.push(Take { parts: vec![(e, run)] }),
            }
        }
    }
    out
}

impl Take<'_> {
    /// Its start and its end, in the project.
    fn span(&self, m: &Making) -> (Time, Time) {
        let ((a, ra), (b, rb)) = (&self.parts[0], &self.parts[self.parts.len() - 1]);
        (m.rate.time_of_frame(ra.first).max(a.start), m.rate.time_of_frame(rb.last + 1).min(b.end()))
    }

    /// The clip that plays at `t`.
    fn at(&self, m: &Making, t: Time) -> &VideoEvent {
        self.parts.iter().rev().find(|(e, r)| t >= m.rate.time_of_frame(r.first).max(e.start)).unwrap_or(&self.parts[0]).0
    }

    /// The path of a frame that goes after `after` and fills `place`: the frame of the source at any
    /// instant.
    fn path(&self, m: &Making, after: After, place: Place, zoom: f64) -> impl Fn(&VideoEvent, Time) -> Framed {
        let (start, end) = self.span(m);
        let n = (((end - start).seconds() / DT).round() as usize).max(1) + 1;
        let step = (end - start).seconds() / (n - 1) as f64;
        let time = |i: usize| start + Time::from_seconds(step * i as f64);
        let media = self.parts[0].0.media;
        let src = m.rt.video(media);
        let size = src.size();
        let (sw, sh) = (f64::from(size.0), f64::from(size.1));
        // Room to move, in widths and heights of the frame.
        let area = m.area(self.parts[0].0, size, Time::ZERO);
        let (w, h) = m.slice(area, place, zoom);
        let room = [(area[2] - area[0]) / w, (area[3] - area[1]) / h];
        let (looks, targets) = match self.parts[0].1.shot {
            Some(shot) => (m.eyes.looks(media, shot), m.eyes.targets(media, shot, after, w / sw)),
            None => (&[][..], Vec::new()),
        };
        let mut aims = [Vec::with_capacity(n), Vec::with_capacity(n)];
        for i in 0..n {
            let t = time(i).min(end - Time(1));
            let e = self.at(m, t);
            let (at, weight) = target(looks, &targets, m.position(src.as_ref(), e, t));
            let area = m.area(e, size, t - e.start);
            let part = [(at[0] * sw - area[0]) / (area[2] - area[0]), (at[1] * sh - area[1]) / (area[3] - area[1])];
            // A face is above the middle; a place that was pointed at, or a game, is in the middle.
            let above = if after == After::Game { 0.0 } else { ABOVE };
            for (k, a) in aims.iter_mut().enumerate() {
                let at = part[k] * room[k] + if k == 1 { above } else { 0.0 };
                a.push(Aim { at: at.clamp(0.5, (room[k] - 0.5).max(0.5)), weight });
            }
        }
        let hand = Hand::new(m.wish.calm);
        let ways = aims.map(|a| path(&a, step, hand));
        move |e: &VideoEvent, t: Time| {
            let u = ((t - start).seconds() / step.max(1e-9)).clamp(0.0, (n - 1) as f64);
            let i = (u.floor() as usize).min(n - 2);
            let along = |k: usize| (ways[k][i] + (ways[k][i + 1] - ways[k][i]) * (u - i as f64)) / room[k];
            let area = m.area(e, size, t - e.start);
            let (w, h) = m.slice(area, place, zoom);
            let mid = |lo: f64, hi: f64, part: f64, side: f64| (lo + part * (hi - lo)).clamp(lo + side / 2.0, (hi - side / 2.0).max(lo + side / 2.0));
            [mid(area[0], area[2], along(0), w), mid(area[1], area[3], along(1), h), w]
        }
    }
}

/// Where the subject is when the video is at the picture `at`.
fn target(looks: &[Look], targets: &[Target], at: f64) -> Target {
    let k = looks.partition_point(|l| l.frame as f64 <= at);
    match (k.checked_sub(1), (k < looks.len()).then_some(k)) {
        (Some(a), Some(b)) => {
            let ((p, wp), (q, wq)) = (targets[a], targets[b]);
            let u = (at - looks[a].frame as f64) / (looks[b].frame - looks[a].frame).max(1) as f64;
            match (wp > 0.0, wq > 0.0) {
                (true, true) => ([p[0] + (q[0] - p[0]) * u, p[1] + (q[1] - p[1]) * u], wp + (wq - wp) * u),
                (true, false) => (p, wp * (1.0 - u)),
                (false, true) => (q, wq * u),
                (false, false) => (p, 0.0),
            }
        }
        (Some(a), None) | (None, Some(a)) => targets[a],
        (None, None) => ([0.5, 0.5], 0.0),
    }
}

/// A part of the picture a clip fills, for a while.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Shown {
    pub clip: Id,
    pub from: Time,
    pub to: Time,
    /// Left, top, right, bottom of the output (0..1).
    pub place: [f64; 4],
}

impl Shown {
    /// The part of the source it shows at `t` (left, top, right, bottom, 0..1), once framed for an
    /// output of `out` pixels.
    pub fn part(&self, e: &VideoEvent, src: (u32, u32), out: (u32, u32), t: Time) -> Option<[f64; 4]> {
        let r = e.pan_crop.as_ref()?.rect_at((t - e.start).max(Time::ZERO), src, out);
        let (sw, sh, [l, t, right, b]) = (f64::from(src.0), f64::from(src.1), self.place);
        let (x, y) = (|u: f64| ((r.center_x + (u - 0.5) * r.width) / sw).clamp(0.0, 1.0), |v: f64| ((r.center_y + (v - 0.5) * r.height) / sh).clamp(0.0, 1.0));
        Some([x(l), y(t), x(right), y(b)])
    }
}

/// The keyframes of a clip, shot after shot.
#[derive(Default)]
struct Keys {
    places: Vec<Shown>,
    all: Vec<Keyframe<CropRect>>,
    /// What each shot shows of the source: left, top, right, bottom (0..1), from its start.
    shown: Vec<(Time, [f64; 4])>,
}

impl Keys {
    /// Adds the shot `run` of `e`, whose frame is given by `at`.
    fn add(&mut self, m: &Making, e: &VideoEvent, run: Run, size: (u32, u32), place: Place, at: &dyn Fn(&VideoEvent, Time) -> Framed) {
        let moves = e.pan_crop.as_ref().is_some_and(|pc| pc.follow.is_some() || !pc.frame.is_constant());
        let start = m.rate.time_of_frame(run.first).max(e.start);
        let next = m.rate.time_of_frame(run.last + 1);
        self.places.push(Shown { clip: e.id, from: start, to: next.min(e.end()), place });
        // The instant when the next shot starts is its own.
        let end = if next < e.end() { m.rate.time_of_frame(run.last).max(start) } else { e.end() };
        let step = if moves { m.rate.frame_duration() } else { Time::from_seconds(DT) };
        let n = (((end - start).seconds() / step.seconds()).round() as usize).max(1);
        let mut times: Vec<Time> = (0..=n).map(|i| start + (end - start).scale(i as f64 / n as f64)).collect();
        times.dedup();
        let frames: Vec<Framed> = times.iter().map(|t| at(e, *t)).collect();
        let rects: Vec<CropRect> = frames.iter().map(|f| m.spread(*f, place)).collect();
        // How far apart, 1 being the furthest allowed.
        let apart = |a: &CropRect, b: &CropRect| [a.center_x - b.center_x, a.center_y - b.center_y, a.width - b.width].iter().fold(0.0, |m, d| d.abs().max(m)) / (NEAR * rects[0].width);
        if let Some(k) = self.all.last_mut() {
            k.curve = Curve::Hold;
        }
        if rects.iter().all(|r| apart(r, &rects[0]) <= 1.0) {
            self.all.push(Keyframe::new(times[0] - e.start, rects[0], Curve::Linear));
        } else {
            let away = |a: usize, b: usize, c: Curve| {
                // A little beside the way is not seen in a large move.
                let loose = 1.0 + 0.012 / NEAR * (rects[b].center_x - rects[a].center_x).hypot(rects[b].center_y - rects[a].center_y) / rects[0].width;
                let part = |i: usize| (times[i] - times[a]).seconds() / (times[b] - times[a]).seconds();
                (a + 1..b).try_fold(0.0, |most: f64, i| {
                    let d = apart(&CropRect::between(rects[a], rects[b], c.shape(part(i))), &rects[i]) / loose;
                    (d <= 1.0).then_some(most.max(d))
                })
            };
            self.all.extend(strokes(times.len(), away).into_iter().map(|(i, c)| Keyframe::new(times[i] - e.start, rects[i], c)));
        }
        let (sw, sh) = (f64::from(size.0), f64::from(size.1));
        let [cx, cy, w] = frames[0];
        let h = w / m.aspect() * (place[3] - place[1]) / (place[2] - place[0]);
        self.shown.push((start - e.start, [(cx - w / 2.0) / sw, (cy - h / 2.0) / sh, (cx + w / 2.0) / sw, (cy + h / 2.0) / sh]));
    }

    /// The clip with these frames.
    fn give(self, e: &mut VideoEvent) {
        let mut pc = e.pan_crop.clone().unwrap_or_else(|| PanCrop::new(Envelope::constant(self.all[0].value)));
        let mut keys = self.all;
        if let [only] = &mut keys[..] {
            only.time = Time::ZERO;
        }
        (pc.follow, pc.bars, pc.stretch_to_fill, pc.still, pc.even) = (None, Bars::Empty, false, false, true);
        pc.on_pictures = keys.len() > 1;
        pc.frame = Envelope::from_keys(keys);
        e.pan_crop = Some(pc);
    }
}

/// The effect that keeps the part `[left, top, right, bottom]` of a picture, which may change from
/// shot to shot.
fn cropped(parts: &[(Time, [f64; 4])], radius: f32) -> PluginRef {
    let side = |k: usize| -> Param {
        let of = |r: &[f64; 4]| ((1e5 * if k < 2 { r[k] } else { 1.0 - r[k] }).round() / 1e3).clamp(0.0, 100.0) as f32;
        let mut keys: Vec<Keyframe<f32>> = Vec::new();
        for (t, r) in parts {
            if keys.last().is_none_or(|k| k.value != of(r)) {
                keys.push(Keyframe::new(*t, of(r), Curve::Hold));
            }
        }
        if let [only] = &mut keys[..] {
            *only = Keyframe::new(Time::ZERO, only.value, Curve::Linear);
        }
        Envelope::from_keys(keys)
    };
    let mut fx = PluginRef::new("rveg.crop", Default::default());
    for (id, k) in [("left", 0), ("top", 1), ("right", 2), ("bottom", 3)] {
        fx.params.insert(id.to_owned(), ParamValue::Float(side(k)));
    }
    fx.params.insert("radius".to_owned(), ParamValue::from(radius));
    fx
}

// ---------------------------------------------------------------------------------------------
// The project

/// How wide a camera laid over the game is, of the width of the picture, and how far from its top.
const OVER: (f64, f64) = (0.52, 0.06);

/// The share a player's camera of `shape` (its width over its height) takes by itself of an output
/// of `aspect`: of the width over the game, of the height beside it.
pub fn usual_share(layout: Layout, aspect: f64, shape: f64) -> f64 {
    if layout == Layout::CamOver { OVER.0 } else { (aspect / shape).clamp(0.2, 0.45) }
}

/// Where the player's camera and the game go, for a camera of `shape` (its width over its height).
fn places(m: &Making, shape: f64) -> (Place, Place) {
    let own = m.aspect() / shape;
    let share = m.wish.share.unwrap_or_else(|| usual_share(m.wish.layout, m.aspect(), shape)).clamp(0.1, 1.0);
    match m.wish.layout {
        Layout::CamBelow => ([0.0, 1.0 - share.min(0.8), 1.0, 1.0], [0.0, 0.0, 1.0, 1.0 - share.min(0.8)]),
        Layout::CamOver => {
            let wide = share;
            ([0.5 - wide / 2.0, OVER.1, 0.5 + wide / 2.0, OVER.1 + wide * own], ALL)
        }
        _ => ([0.0, 0.0, 1.0, share.min(0.8)], [0.0, share.min(0.8), 1.0, 1.0]),
    }
}

/// The part of a player's camera that fills `place`: as much as there is, cut on its sides, or at
/// its top and even more at its bottom.
fn filling(m: &Making, cam: Part, size: (u32, u32), place: Place) -> Framed {
    let (sw, sh) = (f64::from(size.0), f64::from(size.1));
    let [l, t, r, b] = cam.map(f64::from);
    let area = [l * sw, t * sh, r * sw, b * sh];
    let (w, h) = m.slice(area, place, 1.0);
    [(area[0] + area[2]) / 2.0, area[1] + h / 2.0 + 0.3 * (area[3] - area[1] - h), w]
}

/// Gives the clips of `ids` (all of them without it) frames of the shape wished for, and the project
/// its size. `above` names the track of the players' cameras, or of the second person.
///
/// A project that already has this shape keeps its size, and its clips are framed again from their
/// whole picture. Returns what the clips show, but for the cameras.
pub fn apply(p: &mut Project, rt: &Runtime, eyes: &Eyes, wish: &Wish, ids: Option<&[Id]>, above: &str) -> Vec<Shown> {
    let mut shown_by = Vec::new();
    let old = (p.settings.width, p.settings.height);
    // What goes with a tracked detail is put back beside it at the end.
    let before = (!crate::attaching::all(p).is_empty()).then(|| p.clone());
    let reshaped = (f64::from(old.0) / f64::from(old.1) / wish.shape - 1.0).abs() > 0.01;
    let new = if reshaped { wish.size(old) } else { old };
    let m = Making { rt, eyes, wish, old, new, rate: p.settings.frame_rate };
    let wanted = |e: &VideoEvent| reshaped || ids.is_none_or(|ids| ids.contains(&e.id));
    if reshaped {
        resize_drawn(p, old, new);
    }
    let mut k = 0;
    while k < p.video_tracks.len() {
        let mut lifted: Vec<VideoEvent> = Vec::new();
        let mut done: HashMap<Id, VideoEvent> = HashMap::new();
        let mut keys: HashMap<Id, Keys> = HashMap::new();
        let (mut whole, mut others) = (Vec::new(), Vec::new());
        for e in p.video_tracks[k].events.iter().filter(|e| wanted(e) && filmed(p, e.media)) {
            let mut e = e.clone();
            let goes_with = e.pan_crop.as_ref().and_then(|pc| pc.follow.as_ref()?.window.attach.clone());
            // Framed again from the start, or from where the object it goes with has it.
            e.pan_crop = e.pan_crop.as_ref().filter(|_| reshaped).map(|pc| Scene::new(p, rt).solved_whole(&e, pc).into_owned());
            match m.sits(&e, rt.shown(&e).size()) {
                Sits::Whole => whole.push(e),
                other => others.push((e, other, goes_with)),
            }
        }
        for (mut e, sits, goes_with) in others {
            reseat(&m, &mut e, sits);
            if let (Some(a), Some(f)) = (goes_with, e.pan_crop.as_mut().and_then(|pc| pc.follow.as_mut())) {
                (f.window.track, f.window.attach) = (None, Some(a));
            }
            done.insert(e.id, e);
        }
        // The shape of the camera decides of its share: that of the first one, for all of them.
        let shape = whole.iter().find_map(|e| {
            let ([l, t, r, b], size) = (eyes.cam(e.media)?, rt.shown(e).size());
            Some(f64::from((r - l) * size.0 as f32) / f64::from((b - t) * size.1 as f32).max(1.0))
        });
        let (cam_place, game) = places(&m, shape.unwrap_or(16.0 / 9.0));
        let halves: [Place; 2] = [[0.0, 0.0, 1.0, 0.5], [0.0, 0.5, 1.0, 1.0]];
        let mut second: Vec<(Id, Run, Keys)> = Vec::new();
        for take in takes(&m, whole.iter()) {
            let e = take.parts[0].0;
            let size = rt.shown(e).size();
            let cam = wish.layout.has_camera() && eyes.cam(e.media).is_some();
            if wish.layout == Layout::Whole {
                for (e, run) in &take.parts {
                    let entire = |e: &VideoEvent, t: Time| {
                        let a = m.area(e, size, t - e.start);
                        [(a[0] + a[2]) / 2.0, (a[1] + a[3]) / 2.0, (a[2] - a[0]).max((a[3] - a[1]) * m.aspect())]
                    };
                    keys.entry(e.id).or_default().add(&m, e, *run, size, ALL, &entire);
                }
                continue;
            }
            // Two people, one above the other.
            let area = m.area(e, size, Time::ZERO);
            let reach = m.slice(area, ALL, wish.zoom).0 / f64::from(size.0);
            let pair = take.parts[0].1.shot.filter(|_| wish.layout == Layout::Two).and_then(|s| eyes.pair(e.media, s, reach));
            if let Some(pair) = pair {
                let zoom = closeness(&m, &pair, area, size, halves[0]).max(wish.zoom);
                let [up, down] = [(After::Left, halves[0]), (After::Right, halves[1])].map(|(who, place)| (take.path(&m, who, place, zoom), place));
                for (e, run) in &take.parts {
                    let mut own = Keys::default();
                    own.add(&m, e, *run, size, up.1, &up.0);
                    second.push((e.id, *run, own));
                    keys.entry(e.id).or_default().add(&m, e, *run, size, down.1, &down.0);
                }
                continue;
            }
            let (after, place) = if cam { (After::Game, game) } else { (After::Subject, ALL) };
            let way = take.path(&m, after, place, wish.zoom);
            for (e, run) in &take.parts {
                keys.entry(e.id).or_default().add(&m, e, *run, size, place, &way);
            }
        }
        for e in &whole {
            let Some(own) = keys.remove(&e.id) else { continue };
            let size = rt.shown(e).size();
            let mut framed = e.clone();
            let cam = eyes.cam(e.media).filter(|_| wish.layout.has_camera());
            let (its, others): (Vec<_>, Vec<_>) = second.drain(..).partition(|s| s.0 == e.id);
            second = others;
            let split: Vec<(Run, Keys)> = its.into_iter().map(|(_, r, k)| (r, k)).collect();
            if (cam.is_some() || !split.is_empty()) && framed.group.is_none() {
                framed.group = Some(p.new_id());
            }
            if let Some(cam) = cam {
                let mut c = VideoEvent { id: p.new_id(), pan_crop: None, ..framed.clone() };
                let mut frame = Keys::default();
                let run = Run { first: 0, last: -1, shot: None };
                let seen = filling(&m, cam, size, cam_place);
                frame.add(&m, &VideoEvent { velocity: None, pan_crop: None, ..c.clone() }, Run { first: m.rate.frame_at(e.start), last: m.rate.frame_at(e.end()), ..run }, size, cam_place, &|_, _| seen);
                let (over, mut shown) = (wish.layout == Layout::CamOver, frame.shown[0].1);
                if !over {
                    // Only the side it shares with the game is cut: the others are out of the frame.
                    let cut = if wish.layout == Layout::CamAbove { 3 } else { 1 };
                    let edge = [0.0, 0.0, 1.0, 1.0];
                    shown = std::array::from_fn(|k| if k == cut { shown[k] } else { edge[k] });
                }
                if let Some(pc) = &e.pan_crop {
                    c.pan_crop = Some(PanCrop { flip_h: pc.flip_h, flip_v: pc.flip_v, ..PanCrop::new(Envelope::constant(frame.all[0].value)) });
                }
                frame.give(&mut c);
                c.fx.push(cropped(&[(Time::ZERO, shown)], if over { 6.0 } else { 0.0 }));
                lifted.push(c);
            }
            for (run, own) in split {
                let (a, b) = (m.rate.time_of_frame(run.first).max(e.start), m.rate.time_of_frame(run.last + 1).min(e.end()));
                let mut c = framed.clone();
                let shown: Vec<(Time, [f64; 4])> = own.shown.iter().map(|(t, r)| (*t, [0.0, 0.0, 1.0, r[3]])).collect();
                let id = p.new_id();
                shown_by.extend(own.places.iter().map(|s| Shown { clip: id, ..*s }));
                own.give(&mut c);
                c.fx.push(cropped(&shown, 0.0));
                lifted.push(part_of_video(&mut c, a, b, id));
            }
            shown_by.extend(own.places.iter().copied());
            own.give(&mut framed);
            if wish.layout == Layout::Whole
                && let Some(pc) = &mut framed.pan_crop
            {
                pc.bars = Bars::BLUR;
            }
            done.insert(framed.id, framed);
        }
        for e in &mut p.video_tracks[k].events {
            if let Some(d) = done.remove(&e.id) {
                *e = d;
            }
        }
        if !lifted.is_empty() {
            let below = &p.video_tracks[k];
            let mut t = VideoTrack { events: lifted, name: above.to_owned(), ..below.clone() };
            t.id = p.new_id();
            t.sort();
            p.video_tracks.insert(k, t);
            k += 1;
        }
        k += 1;
    }
    (p.settings.width, p.settings.height) = new;
    if let Some(before) = before {
        crate::attaching::resettle(&before, p, rt);
    }
    shown_by
}

/// The number of the picture of its media that a clip shows at `t`.
pub fn picture_of(rt: &Runtime, e: &VideoEvent, t: Time) -> i64 {
    let src = rt.shown(e);
    if src.is_still() {
        return 0;
    }
    let local = (t - e.start).max(Time::ZERO).min((e.length - Time(1)).max(Time::ZERO));
    clamp_index(src.as_ref(), e, (source_position(src.as_ref(), e, local) + 1e-6).floor() as i64)
}

/// The clip that fills the frame at `t`, among those that were filmed: the one on top.
pub fn main_clip<'a>(p: &'a Project, rt: &Runtime, t: Time) -> Option<&'a VideoEvent> {
    let old = (p.settings.width, p.settings.height);
    let (eyes, wish) = (Eyes::default(), Wish::default());
    let m = Making { rt, eyes: &eyes, wish: &wish, old, new: old, rate: p.settings.frame_rate };
    let solo = p.video_tracks.iter().any(|t| t.solo);
    let there = || p.video_tracks.iter().filter(|t| t.plays(solo)).flat_map(|t| t.on()).filter(|e| e.start <= t && t < e.end() && filmed(p, e.media));
    there().find(|e| m.sits(e, rt.shown(e).size()) != Sits::Card).or_else(|| there().next())
}

/// How much closer to go to show each of two people alone in `place`.
fn closeness(m: &Making, pair: &[Person; 2], area: [f64; 4], size: (u32, u32), place: Place) -> f64 {
    let (w, _) = m.slice(area, place, 1.0);
    let mut apart: Vec<f32> = pair[0].faces.iter().zip(&pair[1].faces).filter_map(|(a, b)| Some(((*b)?.x - (*a)?.x).abs())).collect();
    apart.sort_by(f32::total_cmp);
    let apart = apart.get(apart.len() / 2).map_or(0.5, |v| f64::from(*v)) * f64::from(size.0);
    // The other one starts where the frame ends.
    (w / (1.15 * apart).max(1.0)).clamp(1.0, 2.2)
}

/// A clip that is turned, or that does not fill the frame, in the new one.
fn reseat(m: &Making, e: &mut VideoEvent, sits: Sits) {
    let size = m.rt.shown(e).size();
    let (old, new) = (m.old_aspect(), m.aspect());
    let Some(pc) = &mut e.pan_crop else { return };
    let fit = pc.fit();
    pc.frame.each_value(|r| {
        let seen = r.seen(fit, old);
        *r = if sits == Sits::Turned {
            let quarter = (seen.rotation.rem_euclid(180.0) - 90.0).abs() < 45.0;
            if quarter {
                CropRect::fill_turned(size.0, size.1, new, seen.rotation)
            } else {
                let width = seen.width.min(seen.height * new);
                CropRect { width, height: width / new, ..seen }
            }
        } else {
            // As wide as before, or a little more in a narrower frame, at the same place in it.
            let part = f64::from(size.0) / seen.width;
            let grown = (part * (old / new).max(1.0).sqrt()).min(part.max(0.92));
            let width = f64::from(size.0) / grown;
            let height = width / new;
            let (cx, cy) = (f64::from(size.0) / 2.0, f64::from(size.1) / 2.0);
            CropRect { center_x: cx - (cx - seen.center_x) / seen.width * width, center_y: cy - (cy - seen.center_y) / seen.height * height, width, height, ..seen }
        };
    });
}

// ---------------------------------------------------------------------------------------------
// What is drawn

/// The pictures drawn at the size of the project (titles, colors) take its new one.
fn resize_drawn(p: &mut Project, old: (u32, u32), new: (u32, u32)) {
    let mut drawn = Vec::new();
    crate::timelines::own_media(p, |m| matches!(m.source, MediaSource::VideoGenerator { width, height, .. } if (width, height) == old));
    for item in &mut p.media {
        if let MediaSource::VideoGenerator { width, height, .. } = &mut item.source
            && (*width, *height) == old
        {
            (*width, *height) = new;
            drawn.push(item.id);
        }
    }
    let (kx, ky) = (f64::from(new.0) / f64::from(old.0), f64::from(new.1) / f64::from(old.1));
    for e in p.video_tracks.iter_mut().flat_map(|t| &mut t.events).filter(|e| drawn.contains(&e.media)) {
        if let Some(pc) = &mut e.pan_crop {
            pc.frame.each_value(|r| *r = CropRect { center_x: r.center_x * kx, center_y: r.center_y * ky, width: r.width * kx, height: r.height * ky, ..*r });
        }
        for fx in e.fx.iter_mut().filter(|f| f.plugin == TITLE) {
            fit_title(fx, old, new);
        }
    }
}

/// The part of the width a title may take.
const TITLE_WIDTH: f32 = 0.9;
/// Below this, a title is not made smaller: its lines are cut.
const TITLE_LEAST: f32 = 0.72;

/// A title as large as before, on more lines if it has to be, whole in the frame.
fn fit_title(fx: &mut PluginRef, old: (u32, u32), new: (u32, u32)) {
    fn scaled(fx: &mut PluginRef, k: f32) {
        if let Some(ParamValue::Float(size)) = fx.params.get_mut("size") {
            size.each_scaled(k.into(), |v| *v = (*v * k).clamp(1.0, 60.0));
        }
    }
    let specs = title::Title::INFO.params;
    if !fx.params.contains_key("size") {
        let size = Params::new(specs, &fx.params).float("size", Time::ZERO);
        fx.params.insert("size".to_owned(), ParamValue::from(size));
    }
    let measure = |fx: &PluginRef| title::placement(&Params::new(specs, &fx.params), Time::ZERO, None, new.0, new.1);
    // A crawl crosses the frame, however long it is.
    let rolls = Params::new(specs, &fx.params).choice("roll") == 2;
    scaled(fx, old.1 as f32 / new.1 as f32);
    let room = TITLE_WIDTH * new.0 as f32 / 2.0;
    let fits = |fx: &PluginRef| room / measure(fx).half[0].max(1.0);
    let mut k = fits(fx);
    if rolls || k >= 1.0 {
        return;
    }
    let text = Params::new(specs, &fx.params).text("text").to_owned();
    let longest = text.lines().map(|l| l.chars().count()).max().unwrap_or(0);
    let mut parts = 1;
    while k < TITLE_LEAST && parts < 6 {
        parts += 1;
        // Only spaces change, so that a highlight keeps its place.
        fx.params.insert("text".to_owned(), ParamValue::Text(broken(&text, longest.div_ceil(parts))));
        k = fits(fx);
    }
    scaled(fx, k.min(1.0));
    // Whole in the frame, wherever it stands.
    let at = measure(fx);
    let margin = (1.0 - TITLE_WIDTH) / 2.0 * new.0 as f32;
    let x = at.center[0].clamp(margin + at.half[0], (new.0 as f32 - margin - at.half[0]).max(margin + at.half[0]));
    if (x - at.center[0]).abs() > 1.0
        && let Some(ParamValue::Float(cx)) = fx.params.get_mut("center_x")
    {
        let by = 100.0 * (x - at.center[0]) / new.0 as f32;
        cx.each_value(|v| *v += by);
    }
}

/// `text` with its lines cut at spaces, evenly, in parts of about `most` characters or less.
fn broken(text: &str, most: usize) -> String {
    let mut out: Vec<String> = Vec::new();
    for line in text.split('\n') {
        let words: Vec<&str> = line.split(' ').collect();
        let long: Vec<usize> = words.iter().map(|w| w.chars().count()).collect();
        let count = line.chars().count();
        let goal = count as f32 / count.div_ceil(most.max(1)).max(1) as f32;
        // The best rows up to each word: how far from even they are, and where the last one starts.
        let mut best = vec![(0.0f32, 0usize)];
        for end in 1..=words.len() {
            let row = |start: usize| (long[start..end].iter().sum::<usize>() + end - start - 1) as f32;
            let cost = |start: usize| best[start].0 + (row(start) - goal).powi(2);
            let start = (0..end).min_by(|a, b| cost(*a).total_cmp(&cost(*b))).unwrap_or(0);
            best.push((cost(start), start));
        }
        let mut rows = Vec::new();
        let mut end = words.len();
        while end > 0 {
            rows.push(words[best[end].1..end].join(" "));
            end = best[end].1;
        }
        out.extend(rows.into_iter().rev());
    }
    out.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::ProjectSettings;
    use crate::render_video::{Quality, render_frames};
    use rveg_core::{FrameRate, Lerp};
    use rveg_video::Frame;

    /// Twenty seconds of nothing much, at 30 pictures per second.
    #[derive(Debug)]
    struct Film;

    impl VideoSource for Film {
        fn size(&self) -> (u32, u32) {
            (1920, 1080)
        }
        fn frame_rate(&self) -> FrameRate {
            FrameRate::FPS_30
        }
        fn duration(&self) -> Option<Time> {
            Some(Time::from_seconds(20.0))
        }
        fn frame(&self, _: i64) -> Frame {
            Frame::new(1920, 1080)
        }
    }

    const FILM: Id = Id(1);

    /// A project with one clip of the film, of 20 s.
    fn project() -> (Project, Runtime) {
        let mut p = Project::new(ProjectSettings::default());
        assert_eq!(p.add_media("film", MediaSource::File { path: "nowhere.mp4".into() }), FILM);
        let id = p.new_id();
        p.add_video_track("V").add(VideoEvent::new(id, FILM, Time::ZERO, Time::from_seconds(20.0)));
        let rt = runtime(&p);
        (p, rt)
    }

    fn runtime(p: &Project) -> Runtime {
        let mut rt = Runtime::for_project(p);
        rt.set_video(FILM, std::sync::Arc::new(Film));
        rt
    }

    fn face(x: f64, y: f64) -> Face {
        Face::upright(x as f32, y as f32, 0.06, 0.16, 0.9)
    }

    /// The film was watched: who is there at each instant, and its cuts.
    fn eyes(faces: impl Fn(f64) -> Vec<Face>, cuts: Vec<i64>) -> Eyes {
        let looks = (0..120).map(|k| Look { frame: 5 * k, faces: faces(k as f64 / 6.0), action: [0.5, 0.5, 0.0] }).collect();
        let mut e = Eyes::default();
        e.learn(FILM, Seen { first: 0, last: 599, step: 5, looks, cuts, ..Seen::default() });
        e
    }

    fn wish(layout: Layout) -> Wish {
        Wish { layout, ..Wish::default() }
    }

    /// Where a point of the film (0..1) is in the output, at an instant of a clip.
    fn seen_at(p: &Project, e: &VideoEvent, t: f64, [x, y]: [f64; 2]) -> [f64; 2] {
        let r = e.pan_crop.as_ref().unwrap().rect_at(Time::from_seconds(t), (1920, 1080), (p.settings.width, p.settings.height));
        [(1920.0 * x - r.center_x) / r.width + 0.5, (1080.0 * y - r.center_y) / r.height + 0.5]
    }

    #[test]
    fn the_frame_goes_with_someone_and_jumps_with_the_shots() {
        let (mut p, rt) = project();
        // They walk for 8 s, then someone else is on the right.
        let at = |t: f64| if t < 10.0 { 0.25 + 0.05 * t.min(8.0) } else { 0.85 };
        let eyes = eyes(|t| vec![face(at(t), 0.4)], vec![300]);
        assert!(eyes.missing(&p, &rt, None).is_empty());
        apply(&mut p, &rt, &eyes, &wish(Layout::Follow), None, "Above");
        assert_eq!((p.settings.width, p.settings.height, p.video_tracks.len()), (1080, 1920, 1));
        let e = &p.video_tracks[0].events[0];
        for k in 0..199 {
            let t = k as f64 / 10.0;
            let [x, y] = seen_at(&p, e, t, [at(t), 0.4]);
            assert!((0.25..0.8).contains(&x) && (y - 0.4).abs() < 1e-6, "{t}: {x} {y}");
        }
        let keys = e.pan_crop.as_ref().unwrap().frame.keys();
        assert!(e.pan_crop.as_ref().unwrap().on_pictures, "trimmed, it still goes with them");
        assert!((4..12).contains(&keys.len()), "{keys:?}");
        assert!(keys.iter().any(|k| k.time == Time::from_seconds(10.0)) && keys.iter().any(|k| k.curve == Curve::Hold));
        // The whole height, and never beyond the picture.
        for k in keys {
            let r = k.value;
            assert!((r.height - 1080.0).abs() < 0.01 && r.center_x - r.width / 2.0 > -0.01 && r.center_x + r.width / 2.0 < 1920.01, "{r:?}");
        }
        // Not watched: the middle.
        let (mut q, _) = project();
        apply(&mut q, &rt, &Eyes::default(), &wish(Layout::Follow), None, "Above");
        assert!((q.video_tracks[0].events[0].pan_crop.as_ref().unwrap().frame.keys()[0].value.center_x - 960.0).abs() < 0.01);
        // Again, closer: the same size, from the whole picture.
        apply(&mut p, &rt, &eyes, &Wish { zoom: 1.5, ..Wish::default() }, None, "Above");
        let r = p.video_tracks[0].events[0].pan_crop.as_ref().unwrap().frame.keys()[0].value;
        assert!((r.height - 720.0).abs() < 0.01 && (p.settings.width, p.settings.height) == (1080, 1920));
    }

    #[test]
    fn one_can_say_whom_to_follow() {
        let (p, rt) = project();
        let mut eyes = eyes(|_| vec![face(0.2, 0.4), Face { w: 0.05, h: 0.13, ..face(0.8, 0.4) }], vec![300]);
        let shown = |eyes: &Eyes, layout: Layout| {
            let mut p = p.clone();
            apply(&mut p, &rt, eyes, &wish(layout), None, "Above");
            let e = &p.video_tracks.last().unwrap().events[0];
            [5.0, 15.0].map(|t| [0.2, 0.8].map(|x| (0.0..1.0).contains(&seen_at(&p, e, t, [x, 0.4])[0])))
        };
        assert_eq!(shown(&eyes, Layout::Follow), [[true, false]; 2], "the largest");
        eyes.choose(FILM, 400, [0.81, 0.42]);
        assert_eq!(shown(&eyes, Layout::Follow), [[true, false], [false, true]], "in this shot only");
        eyes.choose(FILM, 410, [0.5, 0.5]);
        assert_eq!(shown(&eyes, Layout::Follow), [[true, false], [false, false]], "a place");
        assert!(eyes.forget(FILM, 599) && !eyes.forget(FILM, 599) && eyes.chosen.is_empty());

        // Both, one above the other.
        let mut q = p.clone();
        apply(&mut q, &rt, &eyes, &wish(Layout::Two), None, "Above");
        assert_eq!(q.video_tracks.len(), 2);
        let (up, down) = (&q.video_tracks[0].events, &q.video_tracks[1].events[0]);
        assert_eq!((up.len(), up[0].start, up[0].end()), (2, Time::ZERO, Time::from_seconds(10.0)), "a clip for each shot");
        assert!(up[0].group.is_some() && up[0].group == down.group);
        let [x, y] = seen_at(&q, &up[1], 3.0, [0.2, 0.4]);
        assert!((x - 0.5).abs() < 0.2 && (0.05..0.4).contains(&y), "{x} {y}");
        let [x, y] = seen_at(&q, down, 13.0, [0.8, 0.4]);
        assert!((x - 0.5).abs() < 0.2 && (0.55..0.9).contains(&y), "{x} {y}");
    }

    #[test]
    fn the_players_camera_goes_above_the_game() {
        let (mut p, rt) = project();
        let mut eyes = eyes(|_| vec![], vec![]);
        assert_eq!(eyes.suggest(&p, None), Layout::Follow);
        eyes.drawn.insert(FILM, Some([0.0, 0.7, 0.25, 1.0]));
        assert_eq!(eyes.suggest(&p, None), Layout::CamAbove);
        let before = p.clone();
        let shown = apply(&mut p, &rt, &eyes, &wish(Layout::CamAbove), None, "Camera");
        let [cam, game] = &p.video_tracks[..] else { panic!("two tracks") };
        assert_eq!((cam.name.as_str(), cam.events.len(), game.events.len()), ("Camera", 1, 1));
        let (c, g) = (&cam.events[0], &game.events[0]);
        assert!(c.group.is_some() && c.group == g.group && c.id != g.id && (c.start, c.length) == (g.start, g.length));
        // 480 × 324 pixels: a third of the height, or so, on the whole width.
        let share = 1080.0 * 324.0 / 480.0 / 1920.0;
        let ([l, t], [r, b]) = (seen_at(&p, c, 1.0, [0.0, 0.7]), seen_at(&p, c, 1.0, [0.25, 1.0]));
        assert!(l.abs() < 1e-3 && t.abs() < 1e-3 && (r - 1.0).abs() < 1e-3 && (b - share).abs() < 1e-3, "{l} {t} {r} {b}");
        let crop = c.fx.last().unwrap();
        assert_eq!(crop.plugin, "rveg.crop");
        assert_eq!(crop.params.get("bottom"), Some(&ParamValue::from(0.0)));
        // The game fills the rest, from its middle, whole in height.
        let ([x, top], [_, bottom]) = (seen_at(&p, g, 1.0, [0.5, 0.0]), seen_at(&p, g, 1.0, [0.5, 1.0]));
        assert!((x - 0.5).abs() < 0.1 && (top - share).abs() < 1e-3 && (bottom - 1.0).abs() < 1e-3, "{x} {top} {bottom}");
        let [only] = &shown[..] else { panic!("{shown:?}") };
        assert_eq!((only.clip, only.from, only.to), (g.id, g.start, g.end()));
        let part = only.part(g, (1920, 1080), (1080, 1920), Time::from_seconds(1.0)).unwrap();
        assert!(part[1] < 1e-6 && part[3] > 1.0 - 1e-6 && ((part[2] - part[0]) * 1920.0 - 1080.0 / (1920.0 * (1.0 - share)) * 1080.0).abs() < 1.0, "{part:?}");
        assert_eq!(main_clip(&before, &rt, Time::from_seconds(1.0)).map(|e| e.id), Some(g.id));
        // The sounds and the rest did not move.
        assert_eq!(p.audio_tracks, before.audio_tracks);

        // Below: only its top is cut. Without a camera: the subject.
        let mut q = before.clone();
        apply(&mut q, &rt, &eyes, &wish(Layout::CamBelow), None, "Camera");
        let b = seen_at(&q, &q.video_tracks[0].events[0], 1.0, [0.0, 1.0])[1];
        assert!((b - 1.0).abs() < 1e-3, "{b}");
        eyes.drawn.insert(FILM, None);
        let mut q = before;
        apply(&mut q, &rt, &eyes, &wish(Layout::CamAbove), None, "Camera");
        assert_eq!(q.video_tracks.len(), 1);
    }

    #[test]
    fn what_the_clips_did_stays() {
        let (mut p, _) = project();
        // A zoom of two, a second long; and the same film in the corner, on a track above.
        let whole = CropRect::fit(1920, 1080, 16.0 / 9.0);
        let near = CropRect { width: 960.0, height: 540.0, ..whole };
        let keys = vec![Keyframe::new(Time::from_seconds(2.0), whole, Curve::Smooth), Keyframe::new(Time::from_seconds(3.0), near, Curve::Linear)];
        p.video_tracks[0].events[0].pan_crop = Some(PanCrop::new(Envelope::from_keys(keys)));
        let id = p.new_id();
        let mut card = VideoEvent::new(id, FILM, Time::ZERO, Time::from_seconds(5.0));
        // A quarter of the width, at the top right.
        card.pan_crop = Some(PanCrop::new(Envelope::constant(CropRect { center_x: 960.0 - 7680.0 * 0.35, center_y: 540.0 + 4320.0 * 0.35, width: 7680.0, height: 4320.0, rotation: 0.0 })));
        p.add_video_track("Card").add(card);
        // A title as large as the frame.
        let title = crate::subtitles::title_picture(&mut p, "Titles");
        let id = p.new_id();
        let mut t = VideoEvent::new(id, title, Time::ZERO, Time::from_seconds(5.0));
        t.fx.push(PluginRef::new(TITLE, rveg_core::params::values([("text", ParamValue::Text("This is the title of a rather long video".into())), ("size", 12.0.into())])));
        p.add_video_track("T").add(t);
        let rt = runtime(&p);
        apply(&mut p, &rt, &eyes(|_| vec![face(0.5, 0.4)], vec![]), &wish(Layout::Follow), None, "Above");

        let zoomed = &p.video_tracks[0].events[0];
        let wide = |t: f64| zoomed.pan_crop.as_ref().unwrap().rect_at(Time::from_seconds(t), (1920, 1080), (1080, 1920)).height;
        assert!((wide(1.0) - 1080.0).abs() < 1.0 && (wide(3.5) - 540.0).abs() < 1.0 && (wide(2.5) - 1080.0f64.lerp_to(540.0)).abs() < 25.0, "{} {} {}", wide(1.0), wide(2.5), wide(3.5));
        assert!(zoomed.pan_crop.as_ref().unwrap().frame.keys().len() < 8);

        let card = &p.video_tracks[1].events[0];
        let ([l, t], [r, b]) = (seen_at(&p, card, 1.0, [0.0, 0.0]), seen_at(&p, card, 1.0, [1.0, 1.0]));
        assert!((r - l) > 0.25 && (r - l) < 0.5 && ((l + r) / 2.0 - 0.85).abs() < 0.01 && ((t + b) / 2.0 - 0.15).abs() < 0.01, "{l} {t} {r} {b}");

        let item = p.media_item(title).unwrap();
        assert!(matches!(item.source, MediaSource::VideoGenerator { width: 1080, height: 1920, .. }));
        let fx = &p.video_tracks[2].events[0].fx[0];
        let values = Params::new(title::Title::INFO.params, &fx.params);
        let at = title::placement(&values, Time::ZERO, None, 1080, 1920);
        assert!(at.half[0] <= 0.46 * 1080.0 && values.text("text").replace('\n', " ") == "This is the title of a rather long video" && values.text("text").contains('\n'), "{at:?} {}", values.text("text"));
        assert!(values.float("size", Time::ZERO) > 0.7 * 12.0 * 1080.0 / 1920.0);
    }

    trait Halfway {
        fn lerp_to(self, o: f64) -> f64;
    }
    impl Halfway for f64 {
        /// Halfway of a zoom at an even pace.
        fn lerp_to(self, o: f64) -> f64 {
            f64::lerp(self.ln(), o.ln(), 0.5).exp()
        }
    }

    #[test]
    fn long_lines_are_cut_evenly() {
        assert_eq!(broken("one two three four", 9), "one two\nthree four");
        assert_eq!(broken("short", 9), "short");
        assert_eq!(broken("a b\nc", 9), "a b\nc");
        let text = "The quick brown fox jumps over the lazy dog and runs away";
        for most in [6, 10, 20, 40] {
            let cut = broken(text, most);
            assert_eq!(cut.replace('\n', " "), text);
            let longest = cut.lines().map(|l| l.chars().count()).max().unwrap();
            assert!(longest <= most + 7, "{most}: {cut}");
        }
    }

    /// `RUSTYVEG_VIDEO`: made upright; what it looks like is written in the picture
    /// `RUSTYVEG_SHEET`, with the layout `RUSTYVEG_LAYOUT` (its number).
    #[test]
    #[ignore = "needs a video"]
    fn a_real_video() {
        let var = |n: &str| std::env::var(n).ok();
        let Some(path) = var("RUSTYVEG_VIDEO") else { return };
        let mut p = Project::new(ProjectSettings { frame_rate: FrameRate::FPS_24, ..Default::default() });
        let media = p.add_media("video", MediaSource::File { path: path.into() });
        let mut rt = Runtime::for_project(&p);
        let long = rt.video(media).duration().unwrap();
        let id = p.new_id();
        p.add_video_track("V").add(VideoEvent::new(id, media, Time::ZERO, long));
        let mut eyes = Eyes::default();
        for (m, a, b) in eyes.missing(&p, &rt, None) {
            eyes.learn(m, crate::watch::watch(rt.video(m).as_ref(), a, b, &|_| true).unwrap());
        }
        println!("camera {:?}, layout {:?}", eyes.cams.get(&media), eyes.suggest(&p, None));
        let layout = var("RUSTYVEG_LAYOUT").and_then(|v| Some(Layout::ALL[v.parse::<usize>().ok()?])).unwrap_or(eyes.suggest(&p, None));
        let start = std::time::Instant::now();
        apply(&mut p, &rt, &eyes, &Wish { layout, ..Wish::default() }, None, "Above");
        println!("{:.0} ms, {} tracks", start.elapsed().as_secs_f64() * 1000.0, p.video_tracks.len());
        rt.sync(&p);
        for e in p.video_tracks.iter().flat_map(|t| &t.events) {
            let keys = e.pan_crop.as_ref().unwrap().frame.keys();
            println!("{:?} {:.2}..{:.2}: {} keys", e.id, e.start.seconds(), e.end().seconds(), keys.len());
            for k in keys {
                println!("K\t{:.3}\t{:.0}\t{:.0}\t{:.0}\t{:?}", k.time.seconds(), k.value.center_x, k.value.center_y, k.value.width, k.curve);
            }
        }
        let (cols, rows) = (16, 6);
        let count = i64::from(cols * rows);
        let last = p.settings.frame_rate.frame_at(p.duration()) - 1;
        let at: Vec<i64> = (0..count).map(|i| i * last / (count - 1)).collect();
        let frames = render_frames(&p, &rt, &at, Quality::preview(0.125));
        let (w, h) = frames[0].size();
        let mut sheet = Frame::filled(cols * (w + 4), rows * (h + 4), rveg_video::Rgba::hex(0x404040));
        for (i, f) in frames.iter().enumerate() {
            let i = i as u32;
            sheet.blit(f, i64::from(i % cols * (w + 4)), i64::from(i / cols * (h + 4)));
        }
        std::fs::write(var("RUSTYVEG_SHEET").unwrap(), rveg_video::png::png(&sheet)).unwrap();
    }
}
