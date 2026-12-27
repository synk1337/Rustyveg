//! Camera moves ready to use: keyframes of a clip's Pan/Crop frame, over the whole clip or on the
//! beat of the music.
//!
//! A move is written relative to the frame the clip already has: it zooms from it and moves within
//! the room there is, so the same move suits a video, a photo of other proportions (cropped to
//! fill the frame) and a panorama (crossed from one end to the other), without ever showing bars.
//! What it leaves are ordinary keyframes, to adjust by hand.

use rveg_core::i18n::n_;
use rveg_core::{Curve, Envelope, Keyframe, Time};
use rveg_video::{CropRect, Fit, PanCrop};

use crate::beats::{self, Every};
use crate::edit;
use crate::model::{Id, MotionBlur, Project};
use crate::runtime::Runtime;

use Curve::{Fast, Hold, Linear, Slow, Smooth};

/// A ready-made camera move.
#[derive(Debug)]
pub struct CameraMove {
    pub id: &'static str,
    pub name: &'static str,
    /// What it does, in one sentence.
    pub about: &'static str,
    /// Repeated on the beat, over this many intervals; `None`: once over the clip.
    pub beats: Option<u32>,
    shape: Shape,
}

#[derive(Debug)]
enum Shape {
    /// Poses the frame goes through. `across`: it moves over the whole picture (a panorama);
    /// otherwise within the frame the clip has.
    Poses { across: bool, poses: &'static [Pose] },
    /// A camera held by hand: small wandering moves, all along.
    Handheld,
}

/// Where the frame is at `x` (0..1 of the clip, or in intervals): how close (1: as the clip is),
/// how far across and down (−1..1 of the room there is), turned by `turn` degrees; then the curve
/// to the next pose.
#[derive(Copy, Clone, Debug)]
struct Pose(f64, f64, f64, f64, f64, Curve);

const fn poses(poses: &'static [Pose]) -> Shape {
    Shape::Poses { across: false, poses }
}

const fn across(poses: &'static [Pose]) -> Shape {
    Shape::Poses { across: true, poses }
}

pub const CAMERA_MOVES: &[CameraMove] = &[
    CameraMove { id: "move.push_in", name: n_("Push in"), about: n_("Gets closer, slowly, from the start of the clip to its end"), beats: None, shape: poses(&[Pose(0.0, 1.0, 0.0, 0.0, 0.0, Linear), Pose(1.0, 1.25, 0.0, 0.0, 0.0, Linear)]) },
    CameraMove { id: "move.pull_out", name: n_("Pull out"), about: n_("Starts close and moves back to show everything"), beats: None, shape: poses(&[Pose(0.0, 1.25, 0.0, 0.0, 0.0, Linear), Pose(1.0, 1.0, 0.0, 0.0, 0.0, Linear)]) },
    CameraMove { id: "move.pan_right", name: n_("Pan right"), about: n_("From left to right; a panorama is crossed from one end to the other"), beats: None, shape: across(&[Pose(0.0, 1.18, -1.0, 0.0, 0.0, Linear), Pose(1.0, 1.18, 1.0, 0.0, 0.0, Linear)]) },
    CameraMove { id: "move.pan_left", name: n_("Pan left"), about: n_("From right to left; a panorama is crossed from one end to the other"), beats: None, shape: across(&[Pose(0.0, 1.18, 1.0, 0.0, 0.0, Linear), Pose(1.0, 1.18, -1.0, 0.0, 0.0, Linear)]) },
    CameraMove { id: "move.tilt_up", name: n_("Tilt up"), about: n_("From bottom to top; a tall picture is climbed whole"), beats: None, shape: across(&[Pose(0.0, 1.18, 0.0, 1.0, 0.0, Linear), Pose(1.0, 1.18, 0.0, -1.0, 0.0, Linear)]) },
    CameraMove { id: "move.tilt_down", name: n_("Tilt down"), about: n_("From top to bottom; a tall picture is gone down whole"), beats: None, shape: across(&[Pose(0.0, 1.18, 0.0, -1.0, 0.0, Linear), Pose(1.0, 1.18, 0.0, 1.0, 0.0, Linear)]) },
    CameraMove { id: "move.ken_burns", name: n_("Drift"), about: n_("Gets closer while going from one corner to the other: for photos"), beats: None, shape: poses(&[Pose(0.0, 1.08, -0.9, 0.9, 0.0, Linear), Pose(1.0, 1.35, 0.8, -0.8, 0.0, Linear)]) },
    CameraMove { id: "move.roll", name: n_("Slow roll"), about: n_("The picture turns slowly from one side to the other"), beats: None, shape: poses(&[Pose(0.0, 1.2, 0.0, 0.0, -5.0, Linear), Pose(1.0, 1.2, 0.0, 0.0, 5.0, Linear)]) },
    CameraMove { id: "move.side_to_side", name: n_("One side, then the other"), about: n_("Stays on the left half, then goes to the right half: two people, two places"), beats: None, shape: across(&[Pose(0.0, 1.7, -0.85, 0.0, 0.0, Linear), Pose(0.42, 1.7, -0.85, 0.0, 0.0, Smooth), Pose(0.58, 1.7, 0.85, 0.0, 0.0, Linear), Pose(1.0, 1.7, 0.85, 0.0, 0.0, Linear)]) },
    CameraMove { id: "move.crash", name: n_("Crash zoom"), about: n_("Calm, then a sudden zoom in the middle of the clip"), beats: None, shape: poses(&[Pose(0.0, 1.0, 0.0, 0.0, 0.0, Linear), Pose(0.44, 1.05, 0.0, 0.0, 0.0, Slow), Pose(0.54, 1.85, 0.0, 0.0, 0.0, Linear), Pose(1.0, 1.95, 0.0, 0.0, 0.0, Linear)]) },
    CameraMove { id: "move.landing", name: n_("Landing"), about: n_("Moves back fast, then settles: to come out of a cut"), beats: None, shape: poses(&[Pose(0.0, 1.9, 0.0, 0.0, 0.0, Fast), Pose(0.22, 1.1, 0.0, 0.0, 0.0, Linear), Pose(1.0, 1.02, 0.0, 0.0, 0.0, Linear)]) },
    CameraMove { id: "move.handheld", name: n_("Handheld"), about: n_("Small natural movements, as if the camera were held by hand: brings a still picture to life"), beats: None, shape: Shape::Handheld },
    CameraMove { id: "move.beat_hits", name: n_("Zoom hits"), about: n_("Jumps closer on each beat, then moves back"), beats: Some(1), shape: poses(&[Pose(0.0, 1.22, 0.0, 0.0, 0.0, Fast), Pose(0.7, 1.0, 0.0, 0.0, 0.0, Hold)]) },
    CameraMove { id: "move.beat_breath", name: n_("Breathing"), about: n_("Swells softly on each beat"), beats: Some(1), shape: poses(&[Pose(0.0, 1.1, 0.0, 0.0, 0.0, Smooth), Pose(0.5, 1.0, 0.0, 0.0, 0.0, Smooth)]) },
    CameraMove { id: "move.beat_cuts", name: n_("Near and far"), about: n_("Close-up, wide shot, close-up: one change per beat, as if there were two cameras"), beats: Some(2), shape: poses(&[Pose(0.0, 1.0, 0.0, 0.0, 0.0, Hold), Pose(1.0, 1.35, 0.0, 0.0, 0.0, Hold)]) },
    CameraMove { id: "move.beat_steps", name: n_("Closer and closer"), about: n_("One step closer on each beat, then back after four"), beats: Some(4), shape: poses(&[Pose(0.0, 1.0, 0.0, 0.0, 0.0, Hold), Pose(1.0, 1.2, 0.0, 0.0, 0.0, Hold), Pose(2.0, 1.45, 0.0, 0.0, 0.0, Hold), Pose(3.0, 1.75, 0.0, 0.0, 0.0, Hold)]) },
    CameraMove {
        id: "move.beat_shakes",
        name: n_("Shakes"),
        about: n_("The camera is shaken on each beat, then calms down"),
        beats: Some(1),
        shape: poses(&[
            Pose(0.0, 1.1, 0.9, -0.7, 1.2, Linear),
            Pose(0.07, 1.1, -0.85, 0.7, -1.0, Linear),
            Pose(0.14, 1.1, 0.65, 0.5, 0.8, Linear),
            Pose(0.21, 1.1, -0.45, -0.45, -0.5, Linear),
            Pose(0.29, 1.1, 0.25, 0.2, 0.3, Linear),
            Pose(0.38, 1.1, 0.0, 0.0, 0.0, Hold),
        ]),
    },
    CameraMove { id: "move.beat_swing", name: n_("Swing"), about: n_("Leans to one side on a beat, to the other on the next"), beats: Some(2), shape: poses(&[Pose(0.0, 1.17, 0.0, 0.0, -3.5, Smooth), Pose(1.0, 1.17, 0.0, 0.0, 3.5, Smooth)]) },
    CameraMove {
        id: "move.beat_whips",
        name: n_("Whips"),
        about: n_("Dashes from one side to the other on each beat"),
        beats: Some(2),
        shape: across(&[Pose(0.0, 1.45, 0.9, 0.0, 0.0, Fast), Pose(0.32, 1.45, -0.9, 0.0, 0.0, Hold), Pose(1.0, 1.45, -0.9, 0.0, 0.0, Fast), Pose(1.32, 1.45, 0.9, 0.0, 0.0, Hold)]),
    },
    CameraMove {
        id: "move.beat_corners",
        name: n_("Four corners"),
        about: n_("Another part of the picture on each beat: details of a photo"),
        beats: Some(4),
        shape: across(&[
            Pose(0.0, 1.7, -0.85, -0.85, 0.0, Hold),
            Pose(1.0, 1.7, 0.85, 0.85, 0.0, Hold),
            Pose(2.0, 1.7, 0.85, -0.85, 0.0, Hold),
            Pose(3.0, 1.7, -0.85, 0.85, 0.0, Hold),
        ]),
    },
];

/// The moves given in turn to several clips by "A different move for each".
const IN_TURN: [&str; 6] = ["move.push_in", "move.pan_right", "move.pull_out", "move.ken_burns", "move.pan_left", "move.tilt_up"];

pub fn camera_move(id: &str) -> Option<&'static CameraMove> {
    CAMERA_MOVES.iter().find(|m| m.id == id)
}

/// The move of the `k`-th clip when each gets a different one.
pub fn in_turn(k: usize) -> &'static CameraMove {
    camera_move(IN_TURN[k % IN_TURN.len()]).unwrap_or(&CAMERA_MOVES[0])
}

/// How a move is applied.
#[derive(Copy, Clone, Debug, PartialEq)]
pub struct MoveOptions {
    /// The beats that carry it (moves on the beat).
    pub every: Every,
    /// 0: no move; 1: the move as it is; above: wider.
    pub strength: f64,
    /// The picture always fills the frame: photos of other proportions are cropped. Otherwise,
    /// the move starts from the frame as it is, bars included.
    pub fill: bool,
    /// Motion blur on what moves fast.
    pub blur: bool,
}

impl Default for MoveOptions {
    fn default() -> MoveOptions {
        MoveOptions { every: Every::Beat, strength: 1.0, fill: true, blur: true }
    }
}

/// What a move applies to: the frame it starts from, on a source of size `src`, for a clip that
/// lasts `length`.
struct Stage<'a> {
    base: CropRect,
    src: (u32, u32),
    fit: Fit,
    options: &'a MoveOptions,
    length: Time,
    /// Makes the hand of one clip different from that of another.
    seed: u64,
}

impl Stage<'_> {
    /// The frame of a pose.
    fn frame(&self, across: bool, pose: &Pose) -> CropRect {
        let Pose(_, zoom, dx, dy, turn, _) = *pose;
        let k = self.options.strength;
        let zoom = (1.0 + (zoom - 1.0) * k).max(0.1);
        // The same turn on screen when the picture is mirrored.
        let mirrored = self.fit.flip_h != self.fit.flip_v;
        let turn = if mirrored { -turn * k } else { turn * k };
        let mut r = self.base.zoom(zoom).rotated(self.base.rotation + turn);
        if self.options.fill {
            // A hair less than the picture: a turning frame reaches slightly further on its way.
            r = if turn != 0.0 { r.zoom(1.004) } else { r }.kept_inside(self.src);
        }
        let (sin, cos) = self.base.rotation.to_radians().sin_cos();
        for (amount, axis, size, flip) in [(dx, (cos, sin), (self.base.width, r.width), self.fit.flip_h), (dy, (-sin, cos), (self.base.height, r.height), self.fit.flip_v)] {
            let way = amount.signum() * if flip { -1.0 } else { 1.0 };
            let dir = (axis.0 * way, axis.1 * way);
            let room = if across && self.options.fill { r.room(self.src, dir) } else { ((size.0 - size.1) / 2.0).max(0.0) };
            let d = room * amount.abs();
            r = r.centered_at(r.center_x + dir.0 * d, r.center_y + dir.1 * d);
        }
        if self.options.fill { r.kept_inside(self.src) } else { r }
    }

    fn key(&self, time: Time, across: bool, pose: &Pose) -> Keyframe<CropRect> {
        Keyframe::new(time, self.frame(across, pose), pose.5)
    }

    /// The hand: a few slow waves of unrelated periods, read eight times a second.
    fn handheld(&self) -> Envelope<CropRect> {
        let step = Time::from_seconds(0.125);
        let phase = |i: u64| {
            let mut x = self.seed.wrapping_mul(0x9E37_79B9_7F4A_7C15).wrapping_add(i.wrapping_mul(0xD1B5_4A32_D192_ED03));
            x ^= x >> 29;
            x = x.wrapping_mul(0xBF58_476D_1CE4_E5B9);
            (x >> 40) as f64 / (1u64 << 24) as f64 * std::f64::consts::TAU
        };
        let wave = |t: f64, i: u64| 0.55 * (t * 2.1 + phase(i)).sin() + 0.3 * (t * 4.7 + phase(i + 10)).sin() + 0.15 * (t * 9.3 + phase(i + 20)).sin();
        let n = (self.length.0 / step.0.max(1)).max(1) + 1;
        Envelope::from_keys((0..=n).map(|k| {
            let t = Time(step.0 * k).min(self.length);
            let x = t.seconds();
            self.key(t, false, &Pose(0.0, 1.08, wave(x, 0), wave(x, 1), 0.7 * wave(x * 0.8, 2), Linear))
        }))
    }
}

impl CameraMove {
    /// The keyframes on a stage; `grid`: the instants of the clip that carry a move on the beat,
    /// which cover it whole, and the rank of the first interval ([`beats::grid_of_clip`]).
    fn keys(&self, stage: &Stage, grid: Option<(&[Time], usize)>) -> Option<Envelope<CropRect>> {
        let (across, poses) = match &self.shape {
            Shape::Handheld => return Some(stage.handheld()),
            Shape::Poses { across, poses } => (*across, *poses),
        };
        let Some(span) = self.beats else {
            return Some(Envelope::from_keys(poses.iter().map(|p| stage.key(stage.length.scale(p.0), across, p))));
        };
        let (grid, first) = grid.filter(|(g, _)| g.len() >= 2)?;
        let mut keys = Vec::new();
        for (i, w) in grid.windows(2).enumerate() {
            let turn = ((first + i) as u32 % span) as f64;
            for p in poses.iter().filter(|p| p.0 >= turn && p.0 < turn + 1.0) {
                keys.push(stage.key(w[0] + (w[1] - w[0]).scale(p.0 - turn), across, p));
            }
        }
        // The last interval goes toward the pose of the beat after it.
        let next = ((first + grid.len() - 1) as u32 % span) as f64;
        if let Some(p) = poses.iter().find(|p| p.0 >= next) {
            keys.push(stage.key(grid[grid.len() - 1], across, p));
        }
        // Only the keys around the clip (one on each side), as after a trim.
        Some(Envelope::from_keys(keys).split_at(Time::ZERO).1.split_at(stage.length).0)
    }

    /// The move on a picture 160 × 90, over one second (four beats for a move on the beat), for a
    /// drawing.
    pub fn outline(&self, strength: f64) -> PanCrop {
        let options = MoveOptions { strength, ..Default::default() };
        let length = Time::from_seconds(if matches!(self.shape, Shape::Handheld) { 6.0 } else { 1.0 });
        let stage = Stage { base: CropRect::full(160, 90), src: (160, 90), fit: Fit::KEEP, options: &options, length, seed: 1 };
        let grid: Vec<Time> = (0..=4).map(|k| Time(length.0 * k / 4)).collect();
        let keys = self.keys(&stage, Some((&grid, 0))).unwrap_or_else(|| Envelope::constant(stage.base));
        // The hand's six seconds in one.
        PanCrop::new(keys.stretched(1.0 / length.seconds()))
    }
}

/// The Pan/Crop a clip has without any setting of its own.
pub fn default_frame(p: &Project, rt: &Runtime, id: Id) -> Option<PanCrop> {
    let e = edit::video_event(p, id).filter(|e| !rt.awaits_picture(e.media))?;
    Some(PanCrop::default_for(rt.shown(e).size(), (p.settings.width, p.settings.height)))
}

/// Gives the video clip `id` the camera move `mv`, from its Pan/Crop `before` (the one it had
/// before any move; `None`: the default frame): its frame at the start of the clip, its flips, its
/// bars, the subject it follows. `false`: nothing done (no such clip, its picture is not there
/// yet, or a move on the beat without a known beat).
pub fn apply(p: &mut Project, rt: &Runtime, id: Id, mv: &CameraMove, options: &MoveOptions, before: Option<&PanCrop>) -> bool {
    let Some((start, end, _)) = edit::span(p, id) else { return false };
    let Some(media) = edit::video_event(p, id).map(|e| e.media).filter(|m| !rt.awaits_picture(*m)) else { return false };
    let grid = match mv.beats {
        Some(_) => match beats::grid_of_clip(p, options.every, start, end) {
            Some(g) => Some(g),
            None => return false,
        },
        None => None,
    };
    let (src, out) = (rt.video(media).size(), (p.settings.width, p.settings.height));
    let before = before.cloned().unwrap_or_else(|| PanCrop::default_for(src, out));
    let fit = before.fit();
    let base = before.keyed_at(Time::ZERO).seen(fit, out.0 as f64 / out.1.max(1) as f64);
    let base = if options.fill { base.kept_inside(src) } else { base };
    let stage = Stage { base, src, fit, options, length: end - start, seed: id.0 };
    let Some(frame) = mv.keys(&stage, grid.as_ref().map(|(g, first)| (g.as_slice(), *first))) else { return false };
    let Some(e) = edit::video_event_mut(p, id) else { return false };
    e.pan_crop = Some(PanCrop { frame, even: true, motion_blur: if options.blur { MotionBlur::USUAL } else { 0.0 }, on_pictures: false, ..before });
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::beats::Beats;
    use crate::model::*;
    use rveg_core::PluginRef;
    use rveg_core::params::values;
    use rveg_video::Placing;

    fn s(x: f64) -> Time {
        Time::from_seconds(x)
    }

    /// Music at 100 from 1.3 s, and a 3 s clip at 2 s, of a media of size `src`.
    fn project(src: (u32, u32)) -> (Project, Runtime, Id) {
        let mut p = Project::new(ProjectSettings { width: 320, height: 180, ..Default::default() });
        let music = p.add_media("Music", MediaSource::AudioGenerator { generator: PluginRef::new("rveg.gen.demo_song", values([("length", 60.0.into())])) });
        p.media[0].beats = Some(Beats { bpm: 100.0, first: s(0.0), free: Vec::new(), bar: 4, downbeat: 0 });
        let a = p.new_id();
        p.add_audio_track("A").add(AudioEvent::new(a, music, s(1.3), s(20.0)));
        let media = p.add_media("Picture", MediaSource::VideoGenerator { generator: PluginRef::new("rveg.gen.clock", Default::default()), width: src.0, height: src.1 });
        let id = p.new_id();
        p.add_video_track("V").add(VideoEvent::new(id, media, s(2.0), s(3.0)));
        let rt = Runtime::for_project(&p);
        (p, rt, id)
    }

    fn pan_crop(p: &Project, id: Id) -> PanCrop {
        edit::video_event(p, id).unwrap().pan_crop.clone().unwrap()
    }

    #[test]
    fn no_move_is_made_from_a_size_not_known_yet() {
        let (mut p, _, id) = project((1920, 1080));
        let shot = p.add_media("Shot", MediaSource::File { path: "shot.mkv".into() });
        edit::video_event_mut(&mut p, id).unwrap().media = shot;
        let mut rt = Runtime::new(std::sync::Arc::new(crate::Registry::builtin()));
        rt.sync_but_files(&p);
        assert!(rt.awaits_picture(shot) && default_frame(&p, &rt, id).is_none());
        let still = CAMERA_MOVES.iter().find(|m| m.beats.is_none()).unwrap();
        assert!(!apply(&mut p, &rt, id, still, &MoveOptions::default(), None));
        assert!(edit::video_event(&p, id).unwrap().pan_crop.is_none());
        rt.give_up_opening();
        assert!(!rt.awaits_picture(shot) && default_frame(&p, &rt, id).is_some());
    }

    #[test]
    fn no_move_ever_shows_bars() {
        // A video, a photo, a panorama, a phone video, from the default frame or a chosen one.
        for src in [(1920, 1080), (1600, 1200), (4000, 1000), (1080, 1920)] {
            let chosen = CropRect::full(src.0, src.1).zoom(2.2).rotated(4.0).centered_at(src.0 as f64 * 0.7, src.1 as f64 * 0.4);
            for before in [None, Some(PanCrop::new(Envelope::constant(chosen))), Some(PanCrop { flip_h: true, ..PanCrop::new(Envelope::constant(chosen)) })] {
                for mv in CAMERA_MOVES {
                    for strength in [0.4, 1.0, 1.6] {
                        let (mut p, rt, id) = project(src);
                        let o = MoveOptions { strength, ..Default::default() };
                        assert!(apply(&mut p, &rt, id, mv, &o, before.as_ref()), "{}", mv.id);
                        let pc = pan_crop(&p, id);
                        for k in 0..=150 {
                            let r = pc.rect_at(s(k as f64 * 0.02), src, (320, 180));
                            assert!(Placing::new(&r, pc.fit(), 320.0, 180.0).covers(src), "{} × {strength} on {src:?} at {k}: {r:?}", mv.id);
                        }
                        assert!(p.validate().is_ok());
                    }
                }
            }
        }
    }

    #[test]
    fn every_move_moves_and_a_panorama_is_crossed_whole() {
        for mv in CAMERA_MOVES {
            let (mut p, rt, id) = project((1920, 1080));
            assert!(apply(&mut p, &rt, id, mv, &MoveOptions::default(), None));
            let pc = pan_crop(&p, id);
            let frames: Vec<CropRect> = (0..90).map(|k| pc.keyed_at(s(k as f64 / 30.0))).collect();
            assert!(frames.iter().any(|r| (r.width / frames[0].width - 1.0).abs() > 0.03 || (r.center_x - frames[0].center_x).abs() > 10.0 || (r.center_y - frames[0].center_y).abs() > 10.0 || (r.rotation - frames[0].rotation).abs() > 1.0), "{}", mv.id);
            // Without strength: still.
            assert!(apply(&mut p, &rt, id, mv, &MoveOptions { strength: 0.0, ..Default::default() }, None));
            if !matches!(mv.shape, Shape::Poses { across: true, .. }) {
                let pc = pan_crop(&p, id);
                assert!((0..90).all(|k| (pc.keyed_at(s(k as f64 / 30.0)).width - 1920.0).abs() < 1e-6), "{}", mv.id);
            }
        }
        let (mut p, rt, id) = project((4000, 1000));
        assert!(apply(&mut p, &rt, id, camera_move("move.pan_right").unwrap(), &MoveOptions::default(), None));
        let (a, b) = (pan_crop(&p, id).keyed_at(Time::ZERO), pan_crop(&p, id).keyed_at(s(3.0)));
        assert!((a.center_x - a.width / 2.0).abs() < 1e-6 && (b.center_x + b.width / 2.0 - 4000.0).abs() < 1e-6, "{a:?} {b:?}");
        // Mirrored, the picture still seems to be crossed to the right.
        let flipped = PanCrop { flip_h: true, ..default_frame(&p, &rt, id).unwrap() };
        assert!(apply(&mut p, &rt, id, camera_move("move.pan_right").unwrap(), &MoveOptions::default(), Some(&flipped)));
        assert!(pan_crop(&p, id).keyed_at(Time::ZERO).center_x > pan_crop(&p, id).keyed_at(s(3.0)).center_x);
    }

    #[test]
    fn the_hits_fall_on_the_beats() {
        let (mut p, rt, id) = project((1920, 1080));
        assert!(apply(&mut p, &rt, id, camera_move("move.beat_hits").unwrap(), &MoveOptions::default(), None));
        let pc = pan_crop(&p, id);
        // Beats at 1.3 + 0.6 k: 2.5, 3.1… on the timeline, 0.5, 1.1… in the clip.
        for k in 0..4 {
            let t = 0.5 + 0.6 * k as f64;
            assert!((pc.keyed_at(s(t)).width - 1920.0 / 1.22).abs() < 0.01, "at {t}: {:?}", pc.keyed_at(s(t)));
            assert!((pc.keyed_at(s(t - 0.01)).width - 1920.0).abs() < 0.01, "before {t}");
        }
        // The keys stay around the clip.
        assert!(pc.frame.keys().iter().filter(|k| k.time < Time::ZERO).count() <= 1 && pc.frame.keys().iter().filter(|k| k.time > s(3.0)).count() <= 1);
        // Trimmed, they stay on the beats; a move that goes once over the clip starts with it.
        let on_beat = |p: &Project| pan_crop(p, id).frame.keys().iter().map(|k| k.time + edit::video_event(p, id).unwrap().start).collect::<Vec<_>>();
        let trimmed = |p: &Project| {
            let mut after = p.clone();
            edit::trim_start(&mut after, id, s(2.6), s(1.0 / 30.0));
            edit::points_follow_edges(p, &mut after);
            after
        };
        assert_eq!(on_beat(&trimmed(&p)), on_beat(&p));
        let mut once = p.clone();
        assert!(apply(&mut once, &rt, id, camera_move("move.push_in").unwrap(), &MoveOptions::default(), None));
        assert_eq!(pan_crop(&trimmed(&once), id).frame.keys()[0].time, Time::ZERO);
        // No beat known: refused, nothing changed.
        p.media[0].beats = None;
        let kept = p.clone();
        assert!(!apply(&mut p, &rt, id, camera_move("move.beat_hits").unwrap(), &MoveOptions::default(), None));
        assert_eq!(p, kept);
    }

    #[test]
    fn a_move_keeps_the_frame_it_starts_from() {
        let (mut p, rt, id) = project((1080, 1920));
        // A tall video shown whole, with its bars: they stay if asked.
        let before = PanCrop { bars: rveg_video::Bars::BLUR, flip_v: true, ..default_frame(&p, &rt, id).unwrap() };
        let push = camera_move("move.push_in").unwrap();
        assert!(apply(&mut p, &rt, id, push, &MoveOptions { fill: false, ..Default::default() }, Some(&before)));
        let pc = pan_crop(&p, id);
        assert_eq!(pc.keyed_at(Time::ZERO), before.keyed_at(Time::ZERO));
        assert!(pc.flip_v && pc.bars == before.bars);
        assert!((pc.keyed_at(s(3.0)).height - 1920.0 / 1.25).abs() < 1e-6);
        // Each clip its own move, in turn, and every one of them is known.
        assert!((0..12).all(|k| std::ptr::eq(in_turn(k), in_turn(k + 6))));
        assert!(IN_TURN.iter().all(|id| camera_move(id).is_some()));
        let mut ids: Vec<&str> = CAMERA_MOVES.iter().map(|m| m.id).collect();
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(ids.len(), CAMERA_MOVES.len());
    }
}
