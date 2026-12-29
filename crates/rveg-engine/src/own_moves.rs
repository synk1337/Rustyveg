//! Camera moves of the user's: what the frame of a clip does, written so that it can be given to any
//! other, whatever the size and the proportions of its picture.
//!
//! Two kinds, told apart by what the clip shows:
//! - the picture fills the frame all along: each keyframe is written as how close it gets, and how
//!   much of the room there is it crosses, as the ready-made moves are ([`crate::moves`]). On another
//!   picture it goes as far, and never shows bars either;
//! - the picture is smaller than the frame at some time (it slides in, stays in a corner): each
//!   keyframe is written as where the picture is on screen and how large, and goes to the same place.

use rveg_core::{Curve, Envelope, Keyframe, Time};
use rveg_video::{CropRect, Fit, PanCrop, Placing};
use serde::{Deserialize, Serialize};

use crate::edit;
use crate::model::{Id, Project};
use crate::runtime::Runtime;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct OwnMove {
    /// How long the clip it comes from lasts.
    pub length: Time,
    /// The picture fills the frame all along.
    pub fills: bool,
    pub even: bool,
    #[serde(default)]
    pub motion_blur: f32,
    poses: Vec<Pose>,
}

/// A keyframe. `x`, `y`: how far across and down, −1 to 1 of the room there is, or where the middle
/// of the picture is on screen (0: in the middle; ±0.5: on an edge).
#[derive(Copy, Clone, Debug, PartialEq, Serialize, Deserialize)]
struct Pose {
    time: Time,
    /// 1: the picture just fills the frame, or just fits in it.
    zoom: f64,
    x: f64,
    y: f64,
    /// Degrees, as seen on screen.
    turn: f64,
    curve: Curve,
    #[serde(default)]
    glide: f32,
}

/// A picture of size `src` shown in an output of size `out`.
#[derive(Copy, Clone)]
struct Scene {
    src: (u32, u32),
    out: (u32, u32),
    fit: Fit,
}

impl Scene {
    fn aspect(&self) -> f64 {
        self.out.0 as f64 / self.out.1.max(1) as f64
    }

    fn seen(&self, r: CropRect) -> CropRect {
        r.seen(self.fit, self.aspect())
    }

    /// Whether the picture fills the frame `r`.
    fn filled(&self, r: CropRect) -> bool {
        let r = self.seen(r);
        let k = r.kept_inside(self.src);
        let most = 1e-6 * self.src.0.max(self.src.1) as f64;
        (r.center_x - k.center_x).abs() < most && (r.center_y - k.center_y).abs() < most && (r.width - k.width).abs() < most
    }

    /// The frame a move is written from: the whole picture, filling the output or fitting in it,
    /// turned by quarters.
    fn base(&self, fills: bool, turn: f64) -> CropRect {
        if fills { CropRect::fill_turned(self.src.0, self.src.1, self.aspect(), turn) } else { CropRect::fit_turned(self.src.0, self.src.1, self.aspect(), turn) }
    }

    /// A turn of the frame seen on screen, and the other way round.
    fn turn(&self, degrees: f64) -> f64 {
        if self.fit.flip_h != self.fit.flip_v { -degrees } else { degrees }
    }

    /// `base` closer by `zoom` and turned, before it goes anywhere.
    fn placed(&self, base: CropRect, fills: bool, zoom: f64, turn: f64) -> CropRect {
        let r = base.zoom(zoom).rotated(base.rotation + self.turn(turn));
        if fills { r.kept_inside(self.src) } else { r.centered_at(self.src.0 as f64 / 2.0, self.src.1 as f64 / 2.0) }
    }

    /// The directions across and down on screen, on the picture.
    fn axes(&self, base: &CropRect) -> [(f64, f64); 2] {
        let (sin, cos) = base.rotation.to_radians().sin_cos();
        let (h, v) = (if self.fit.flip_h { -1.0 } else { 1.0 }, if self.fit.flip_v { -1.0 } else { 1.0 });
        [(cos * h, sin * h), (-sin * v, cos * v)]
    }

    fn write(&self, base: CropRect, fills: bool, k: &Keyframe<CropRect>) -> Pose {
        let r = self.seen(k.value);
        let (zoom, turn) = (base.width / r.width, self.turn(r.rotation - base.rotation));
        let (x, y) = if fills {
            let mut at = self.placed(base, true, zoom, turn);
            let [x, y] = self.axes(&base).map(|(ax, ay)| {
                let far = (r.center_x - at.center_x) * ax + (r.center_y - at.center_y) * ay;
                let way = (ax * far.signum(), ay * far.signum());
                let room = at.room(self.src, way);
                at = at.centered_at(at.center_x + ax * far, at.center_y + ay * far);
                if room > 1e-6 * self.src.0 as f64 { (far / room).clamp(-1.0, 1.0) } else { 0.0 }
            });
            (x, y)
        } else {
            let (w, h) = (self.out.0 as f64, self.out.1 as f64);
            let (x, y) = Placing::new(&r, self.fit, w, h).output(self.src.0 as f64 / 2.0, self.src.1 as f64 / 2.0);
            (x / w - 0.5, y / h - 0.5)
        };
        Pose { time: k.time, zoom, x, y, turn, curve: k.curve, glide: k.glide }
    }

    /// `strength`: 1, as it was written.
    fn read(&self, base: CropRect, fills: bool, pose: &Pose, strength: f64) -> CropRect {
        let r = self.placed(base, fills, pose.zoom.powf(strength), pose.turn * strength);
        if fills {
            let mut at = r;
            for ((ax, ay), amount) in self.axes(&base).into_iter().zip([pose.x, pose.y]) {
                let way = (ax * amount.signum(), ay * amount.signum());
                let far = at.room(self.src, way) * amount.abs();
                at = at.centered_at(at.center_x + way.0 * far, at.center_y + way.1 * far);
            }
            return at.kept_inside(self.src);
        }
        // The frame goes the other way than the picture.
        let (w, h) = (self.out.0 as f64, self.out.1 as f64);
        let p = Placing::new(&r, self.fit, w, h);
        let (dx, dy) = (-pose.x * strength * w * p.step.0, -pose.y * strength * h * p.step.1);
        r.centered_at(r.center_x + dx * p.cos - dy * p.sin, r.center_y + dx * p.sin + dy * p.cos)
    }
}

impl OwnMove {
    /// What the frame does in `pc`, over a clip of this `length`. `None`: it does not move.
    pub fn of(pc: &PanCrop, length: Time, src: (u32, u32), out: (u32, u32)) -> Option<OwnMove> {
        (!pc.frame.is_constant() && length > Time::ZERO).then(|| OwnMove::written(pc, length, Scene { src, out, fit: pc.fit() }))
    }

    fn written(pc: &PanCrop, length: Time, scene: Scene) -> OwnMove {
        let keys = pc.frame.keys();
        let fills = keys.iter().all(|k| scene.filled(k.value));
        let base = scene.base(fills, (keys[0].value.rotation / 90.0).round() * 90.0);
        OwnMove { length, fills, even: pc.even, motion_blur: pc.motion_blur, poses: keys.iter().map(|k| scene.write(base, fills, k)).collect() }
    }

    /// Whether what was read from a file can be used.
    pub fn is_sound(&self) -> bool {
        let sound = |p: &Pose| p.zoom.is_finite() && p.zoom > 1e-4 && [p.x, p.y, p.turn].iter().all(|v| v.is_finite());
        self.length > Time::ZERO && self.poses.len() > 1 && self.poses.iter().all(sound)
    }

    pub fn keys(&self) -> usize {
        self.poses.len()
    }

    /// The keyframes, on a picture whose frame is `base`, with the times scaled by `pace`.
    fn frames(&self, scene: Scene, base: CropRect, strength: f64, pace: f64) -> Envelope<CropRect> {
        Envelope::from_keys(self.poses.iter().map(|p| Keyframe { glide: p.glide, ..Keyframe::new(p.time.scale(pace), scene.read(base, self.fills, p, strength), p.curve) }))
    }

    /// The move on a picture 160 × 90, over one second, for a drawing.
    pub fn outline(&self, strength: f64) -> PanCrop {
        let scene = Scene { src: (160, 90), out: (160, 90), fit: Fit::KEEP };
        PanCrop { even: self.even, ..PanCrop::new(self.frames(scene, CropRect::full(160, 90), strength, 1.0 / self.length.seconds())) }
    }
}

fn scene(p: &Project, rt: &Runtime, id: Id, fit: Fit) -> Option<Scene> {
    let e = edit::video_event(p, id).filter(|e| !rt.awaits_picture(e.media))?;
    Some(Scene { src: rt.shown(e).size(), out: (p.settings.width, p.settings.height), fit })
}

/// Gives the video clip `id` the move `mv`: over the whole clip (`whole`), or lasting as long as
/// where it comes from. From its Pan/Crop `before`, as [`crate::moves::apply`]: its flips, its bars
/// and, for a picture that fills the frame, how close it was at the start.
pub fn apply(p: &mut Project, rt: &Runtime, id: Id, mv: &OwnMove, strength: f64, whole: bool, before: Option<&PanCrop>) -> bool {
    let Some(before) = before.cloned().or_else(|| crate::moves::default_frame(p, rt, id)) else { return false };
    let Some(scene) = scene(p, rt, id, before.fit()) else { return false };
    let first = before.keyed_at(Time::ZERO);
    let base = if mv.fills { scene.seen(first).kept_inside(scene.src) } else { scene.base(false, (first.rotation / 90.0).round() * 90.0) };
    let Some(e) = edit::video_event_mut(p, id) else { return false };
    let pace = if whole { e.length.seconds() / mv.length.seconds() } else { 1.0 };
    e.pan_crop = Some(PanCrop { frame: mv.frames(scene, base, strength, pace), even: mv.even, motion_blur: mv.motion_blur, still: false, on_pictures: false, ..before });
    true
}

/// A Pan/Crop taken from a clip, to be given to others.
#[derive(Clone, Debug, PartialEq)]
pub struct Copied {
    pan_crop: PanCrop,
    src: (u32, u32),
    out: (u32, u32),
}

impl Copied {
    pub fn of(p: &Project, rt: &Runtime, id: Id) -> Option<Copied> {
        let pan_crop = edit::video_event(p, id)?.pan_crop.clone()?;
        let s = scene(p, rt, id, pan_crop.fit())?;
        Some(Copied { pan_crop, src: s.src, out: s.out })
    }

    /// Its keyframes `factor` times as far from the start of the clip.
    pub fn stretched(&self, factor: f64) -> Copied {
        Copied { pan_crop: self.pan_crop.stretched(factor), ..self.clone() }
    }

    /// Only its keyframes at `times`. `None`: there are none.
    pub fn keys(mut self, times: &[Time]) -> Option<Copied> {
        let kept: Vec<_> = self.pan_crop.frame.keys().iter().filter(|k| times.contains(&k.time)).cloned().collect();
        if kept.is_empty() {
            return None;
        }
        self.pan_crop.frame = Envelope::from_keys(kept);
        Some(self)
    }

    /// Its frames on the picture of `to`: the same on one of the same size, what shows the same on
    /// another.
    fn frames(&self, to: Scene) -> Envelope<CropRect> {
        let from = Scene { src: self.src, out: self.out, fit: self.pan_crop.fit() };
        if to.src == from.src && to.fit == from.fit {
            return self.pan_crop.frame.clone();
        }
        let mv = OwnMove::written(&self.pan_crop, Time::from_seconds(1.0), from);
        let turn = (self.pan_crop.frame.keys()[0].value.rotation / 90.0).round() * 90.0;
        mv.frames(to, to.base(mv.fills, turn), 1.0, 1.0)
    }

    /// Gives it to the clip `id`, at the same times. The subject followed stays that of its own
    /// clip.
    pub fn paste(&self, p: &mut Project, rt: &Runtime, id: Id) -> bool {
        let Some(to) = scene(p, rt, id, self.pan_crop.fit()) else { return false };
        let frame = self.frames(to);
        let Some(e) = edit::video_event_mut(p, id) else { return false };
        e.pan_crop = Some(PanCrop { frame, follow: None, ..self.pan_crop.clone() });
        true
    }

    /// Adds its keyframes to those of the clip `id`, in the place of those they cover: the first one
    /// at `at`, or (`None`) as far from the start as where they come from. The rest of the
    /// Pan/Crop of the clip (its flips, its bars, what it follows) stays. Returns their instants.
    pub fn paste_keys(&self, p: &mut Project, rt: &Runtime, id: Id, at: Option<Time>) -> Vec<Time> {
        let Some(own) = edit::video_event(p, id).map(|e| e.pan_crop.clone()) else { return Vec::new() };
        let Some(before) = own.clone().or_else(|| crate::moves::default_frame(p, rt, id)) else { return Vec::new() };
        let Some(to) = scene(p, rt, id, before.fit()) else { return Vec::new() };
        let frames = self.frames(to);
        let first = frames.keys()[0].time;
        let frames = frames.shifted(at.map_or(Time::ZERO, |t| t - first));
        let times: Vec<Time> = frames.keys().iter().map(|k| k.time).collect();
        let covered = times[0]..=times[times.len() - 1];
        // A frame that does not move has no keyframe to keep.
        let others = own.filter(|pc| !pc.is_still()).map_or(Vec::new(), |pc| pc.frame.keys().iter().filter(|k| !covered.contains(&k.time)).cloned().collect());
        let Some(e) = edit::video_event_mut(p, id) else { return Vec::new() };
        let frame = Envelope::from_keys(others.into_iter().chain(frames.keys().iter().cloned()));
        e.pan_crop = Some(PanCrop { frame, still: false, ..before });
        times
    }
}

#[cfg(test)]
mod tests {
    use rveg_core::PluginRef;

    use super::*;
    use crate::model::*;

    fn s(x: f64) -> Time {
        Time::from_seconds(x)
    }

    /// A clip of each of these sizes, 4 s long (the last one 2 s), in a 1920 × 1080 project.
    fn project(sizes: &[(u32, u32)]) -> (Project, Runtime, Vec<Id>) {
        let mut p = Project::new(ProjectSettings { width: 1920, height: 1080, ..Default::default() });
        let ids: Vec<Id> = sizes
            .iter()
            .enumerate()
            .map(|(i, (width, height))| {
                let media = p.add_media("Picture", MediaSource::VideoGenerator { generator: PluginRef::new("rveg.gen.clock", Default::default()), width: *width, height: *height });
                let id = p.new_id();
                p.add_video_track("V").add(VideoEvent::new(id, media, s(5.0 * i as f64), s(if i + 1 == sizes.len() { 2.0 } else { 4.0 })));
                id
            })
            .collect();
        let rt = Runtime::for_project(&p);
        (p, rt, ids)
    }

    fn pan_crop(p: &Project, id: Id) -> PanCrop {
        edit::video_event(p, id).unwrap().pan_crop.clone().unwrap()
    }

    fn near(a: CropRect, b: CropRect) -> bool {
        [a.center_x - b.center_x, a.center_y - b.center_y, a.width - b.width, a.height - b.height, a.rotation - b.rotation].iter().all(|d| d.abs() < 1e-3)
    }

    /// Frames of a 1920 × 1080 picture: instant, center, zoom, angle.
    fn path(keys: &[(f64, (f64, f64), f64, f64)]) -> PanCrop {
        let r = CropRect::full(1920, 1080);
        PanCrop::new(Envelope::from_keys(keys.iter().map(|(t, c, zoom, turn)| Keyframe { glide: 0.5, ..Keyframe::at(*t, r.zoom(*zoom).centered_at(c.0, c.1).rotated(*turn), Curve::Smooth) })))
    }

    const INSIDE: &[(f64, (f64, f64), f64, f64)] = &[(0.0, (500.0, 300.0), 2.5, 0.0), (1.5, (1400.0, 320.0), 3.0, 3.0), (3.0, (1300.0, 800.0), 4.0, -5.0), (4.5, (960.0, 540.0), 1.0, 0.0)];
    /// Slides in from the left, stays in a corner.
    const CORNER: &[(f64, (f64, f64), f64, f64)] = &[(0.0, (4600.0, -1200.0), 0.35, 0.0), (1.0, (2300.0, -900.0), 0.35, 6.0), (3.0, (2300.0, -900.0), 0.4, 0.0)];

    #[test]
    fn a_move_given_back_to_its_clip_is_the_same() {
        for (keys, fills) in [(INSIDE, true), (CORNER, false)] {
            for (flip_h, flip_v) in [(false, false), (true, false), (true, true)] {
                let (mut p, rt, ids) = project(&[(1920, 1080), (1920, 1080)]);
                let made = PanCrop { flip_h, flip_v, ..path(keys) };
                let mv = OwnMove::of(&made, s(4.0), (1920, 1080), (1920, 1080)).unwrap();
                assert!(mv.fills == fills && mv.is_sound() && mv.keys() == keys.len());
                let before = PanCrop { flip_h, flip_v, ..crate::moves::default_frame(&p, &rt, ids[0]).unwrap() };
                assert!(apply(&mut p, &rt, ids[0], &mv, 1.0, true, Some(&before)));
                let given = pan_crop(&p, ids[0]);
                for (a, b) in given.frame.keys().iter().zip(made.frame.keys()) {
                    assert!(near(a.value, b.value) && a.time == b.time && a.curve == b.curve && a.glide == b.glide, "{a:?}\n{b:?}");
                }
                // On a shorter clip, over the whole of it or at its own pace.
                assert!(apply(&mut p, &rt, ids[1], &mv, 1.0, true, Some(&before)));
                assert!(near(pan_crop(&p, ids[1]).keyed_at(s(0.6)), made.keyed_at(s(1.2))));
                assert!(apply(&mut p, &rt, ids[1], &mv, 1.0, false, Some(&before)));
                assert!(near(pan_crop(&p, ids[1]).keyed_at(s(1.2)), made.keyed_at(s(1.2))));
                assert!(p.validate().is_ok());
                // Kept in a file.
                let read: OwnMove = serde_json::from_str(&serde_json::to_string(&mv).unwrap()).unwrap();
                assert!((read.length, read.fills, read.even, read.keys()) == (mv.length, mv.fills, mv.even, mv.keys()));
                for (a, b) in read.outline(1.0).frame.keys().iter().zip(mv.outline(1.0).frame.keys()) {
                    assert!(near(a.value, b.value) && (a.time, a.curve, a.glide) == (b.time, b.curve, b.glide));
                }
            }
        }
        assert!(OwnMove::of(&path(&INSIDE[..1]), s(4.0), (1920, 1080), (1920, 1080)).is_none(), "a frame that does not move");
    }

    #[test]
    fn on_any_picture_it_never_shows_bars_and_goes_as_far() {
        let mv = OwnMove::of(&path(INSIDE), s(4.0), (1920, 1080), (1920, 1080)).unwrap();
        let sizes = [(1600, 1200), (4000, 1000), (1080, 1920), (1280, 720)];
        for strength in [0.0, 0.5, 1.0, 1.8] {
            let (mut p, rt, ids) = project(&sizes);
            for (id, src) in ids.iter().zip(sizes) {
                assert!(apply(&mut p, &rt, *id, &mv, strength, true, None));
                let pc = pan_crop(&p, *id);
                for k in 0..=200 {
                    let r = pc.rect_at(s(k as f64 * 0.02), src, (1920, 1080));
                    assert!(Placing::new(&r, pc.fit(), 1920.0, 1080.0).covers(src), "× {strength} on {src:?} at {k}: {r:?}");
                }
            }
        }
        // As close to the edge of a picture twice as small: the same frames, half the size.
        let (mut p, rt, ids) = project(&[(960, 540)]);
        assert!(apply(&mut p, &rt, ids[0], &mv, 1.0, false, None));
        for t in [0.0, 1.5, 3.0] {
            assert!(near(pan_crop(&p, ids[0]).keyed_at(s(t)), path(INSIDE).keyed_at(s(t)).scaled(0.5)), "{t}");
        }
    }

    #[test]
    fn a_small_picture_goes_to_the_same_places_on_screen() {
        let mv = OwnMove::of(&path(CORNER), s(4.0), (1920, 1080), (1920, 1080)).unwrap();
        let place = |pc: &PanCrop, t: f64, src: (u32, u32)| Placing::new(&pc.keyed_at(s(t)), pc.fit(), 1920.0, 1080.0).output(src.0 as f64 / 2.0, src.1 as f64 / 2.0);
        let sizes = [(1080, 1920), (800, 800), (3840, 2160)];
        let (mut p, rt, ids) = project(&sizes);
        for (id, src) in ids.iter().zip(sizes) {
            assert!(apply(&mut p, &rt, *id, &mv, 1.0, false, None));
            for t in [0.0, 1.0, 3.0] {
                let (a, b) = (place(&pan_crop(&p, *id), t, src), place(&path(CORNER), t, (1920, 1080)));
                assert!((a.0 - b.0).abs() < 1e-3 && (a.1 - b.1).abs() < 1e-3, "{src:?} at {t}: {a:?}, {b:?}");
            }
        }
    }

    #[test]
    fn a_pan_crop_is_pasted_as_it_shows() {
        let (mut p, rt, ids) = project(&[(1920, 1080), (1920, 1080), (960, 540), (1080, 1920)]);
        assert!(Copied::of(&p, &rt, ids[0]).is_none(), "nothing of its own to copy");
        let made = PanCrop { bars: rveg_video::Bars::BLUR, flip_h: true, follow: Some(Default::default()), ..path(INSIDE) };
        edit::video_event_mut(&mut p, ids[0]).unwrap().pan_crop = Some(made.clone());
        let copied = Copied::of(&p, &rt, ids[0]).unwrap();
        for id in &ids[1..] {
            assert!(copied.paste(&mut p, &rt, *id));
        }
        assert_eq!(pan_crop(&p, ids[1]), PanCrop { follow: None, ..made.clone() });
        let half = pan_crop(&p, ids[2]);
        assert!(half.flip_h && half.bars == made.bars && near(half.keyed_at(s(1.5)), made.keyed_at(s(1.5)).scaled(0.5)));
        // One frame, on a picture of other proportions: as close.
        let still = PanCrop::new(Envelope::constant(CropRect::full(1920, 1080).zoom(2.0)));
        edit::video_event_mut(&mut p, ids[0]).unwrap().pan_crop = Some(still);
        assert!(Copied::of(&p, &rt, ids[0]).unwrap().paste(&mut p, &rt, ids[3]));
        assert!((pan_crop(&p, ids[3]).keyed_at(Time::ZERO).width - 540.0).abs() < 1e-6);
        assert!(p.validate().is_ok());
    }

    #[test]
    fn some_keyframes_go_to_another_clip() {
        let (mut p, rt, ids) = project(&[(1920, 1080), (1920, 1080), (960, 540), (1920, 1080)]);
        let made = PanCrop { flip_h: true, ..path(INSIDE) };
        let times: Vec<Time> = made.frame.keys().iter().map(|k| k.time).collect();
        edit::video_event_mut(&mut p, ids[0]).unwrap().pan_crop = Some(made.clone());
        let copied = Copied::of(&p, &rt, ids[0]).unwrap();
        assert!(copied.clone().keys(&[s(77.0)]).is_none());
        // All of them, at the same instants, on a clip that had no Pan/Crop: not the flip.
        assert_eq!(copied.paste_keys(&mut p, &rt, ids[1], None), times);
        let pasted = pan_crop(&p, ids[1]);
        assert!(!pasted.flip_h && !pasted.still && pasted.frame.keys().len() == times.len());
        assert!((pasted.keyed_at(s(1.5)).width - made.keyed_at(s(1.5)).width).abs() < 1e-3, "as close");
        // The last two, the first of them at 0.5 s, on a picture half the size: those of the clip
        // they cover make way for them, the others stay.
        let own = [0.0, 0.8, 9.0].map(|t| Keyframe::at(t, CropRect::full(960, 540), Curve::Hold));
        edit::video_event_mut(&mut p, ids[2]).unwrap().pan_crop = Some(PanCrop { flip_v: true, ..PanCrop::new(Envelope::from_keys(own)) });
        let some = copied.clone().keys(&times[times.len() - 2..]).unwrap();
        let there = some.paste_keys(&mut p, &rt, ids[2], Some(s(0.5)));
        assert_eq!((there.len(), there[0], there[1] - there[0]), (2, s(0.5), times[times.len() - 1] - times[times.len() - 2]));
        let after = pan_crop(&p, ids[2]);
        assert_eq!(after.frame.keys().iter().map(|k| k.time).collect::<Vec<_>>(), [s(0.0), there[0], there[1], s(9.0)]);
        assert!(after.flip_v && !after.flip_h);
        // One frame for the whole clip: it gives way.
        edit::video_event_mut(&mut p, ids[3]).unwrap().pan_crop = Some(PanCrop { still: true, ..PanCrop::new(Envelope::constant(CropRect::full(1920, 1080))) });
        copied.paste_keys(&mut p, &rt, ids[3], Some(s(1.0)));
        assert_eq!(pan_crop(&p, ids[3]).frame.keys().len(), times.len());
        assert!(p.validate().is_ok());
    }
}
