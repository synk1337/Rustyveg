//! Event Pan/Crop (priority #3).
//!
//! As in Vegas, a **frame** placed on the source image is animated (center position, width,
//! height, rotation); what the frame contains fills the output image. Shrinking the frame zooms
//! in, moving it pans, rotating it turns the image the other way.
//! Keyframes use the same curves as envelopes (Linear, Smooth, Hold…). Between two of them, a zoom
//! goes at an even pace ([`CropRect::between`]), where Vegas's linear one seems to speed up. The
//! frame can glide through its keyframes, along a curve ([`crate::glide`]).
//!
//! The frame can follow a subject tracked in the picture ([`Follow`]), leave a trail when it moves
//! fast ([`PanCrop::motion_blur`]) and fill what the picture does not cover ([`Bars`]).
//!
//! Rendering inverts the transform for each output pixel, samples the source bilinearly and
//! supersamples when the frame is larger than the output (anti-aliasing when zooming out, the
//! equivalent of Vegas's "Best" quality).

use rveg_core::plane::Warp;
use rveg_core::window::{Window, WindowKind, WindowShape};
use rveg_core::{Curve, Envelope, Keyframe, Lerp, Time};

use crate::fx::gaussian_blur;
use crate::optics::{to_display, to_linear};
use crate::{Frame, Rgba};

/// Pan/Crop frame, in source pixels.
#[derive(Copy, Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct CropRect {
    pub center_x: f64,
    pub center_y: f64,
    pub width: f64,
    pub height: f64,
    /// Frame rotation in degrees (clockwise on screen).
    pub rotation: f64,
}

impl Lerp for CropRect {
    fn lerp(a: Self, b: Self, t: f64) -> Self {
        // Past one of the two frames, it gets small, never less than nothing.
        let size = |a: f64, b: f64| if (0.0..=1.0).contains(&t) { f64::lerp(a, b, t) } else { f64::lerp(a, b, t).max(a.min(b) * 0.01) };
        CropRect {
            center_x: f64::lerp(a.center_x, b.center_x, t),
            center_y: f64::lerp(a.center_y, b.center_y, t),
            width: size(a.width, b.width),
            height: size(a.height, b.height),
            rotation: f64::lerp(a.rotation, b.rotation, t),
        }
    }
}

impl CropRect {
    /// The whole source, no cropping.
    pub fn full(src_w: u32, src_h: u32) -> CropRect {
        CropRect {
            center_x: src_w as f64 / 2.0,
            center_y: src_h as f64 / 2.0,
            width: src_w as f64,
            height: src_h as f64,
            rotation: 0.0,
        }
    }

    /// Frame with ratio `out_aspect` that contains the whole source ("Match output aspect"): the
    /// source appears whole, with bars if needed.
    pub fn fit(src_w: u32, src_h: u32, out_aspect: f64) -> CropRect {
        let mut r = CropRect::full(src_w, src_h);
        if r.width / r.height > out_aspect {
            r.height = r.width / out_aspect;
        } else {
            r.width = r.height * out_aspect;
        }
        r
    }

    /// Frame with ratio `out_aspect` completely filled by the source (crop, no bars).
    pub fn fill(src_w: u32, src_h: u32, out_aspect: f64) -> CropRect {
        let mut r = CropRect::full(src_w, src_h);
        if r.width / r.height > out_aspect {
            r.width = r.height * out_aspect;
        } else {
            r.height = r.width / out_aspect;
        }
        r
    }

    /// Zoom in by a factor `factor` (> 1 gets closer) around the current center.
    pub fn zoom(self, factor: f64) -> CropRect {
        CropRect { width: self.width / factor, height: self.height / factor, ..self }
    }

    /// Moves the frame's center.
    pub fn centered_at(self, x: f64, y: f64) -> CropRect {
        CropRect { center_x: x, center_y: y, ..self }
    }

    /// The same frame, expressed in a source reduced by a factor `k` (low-resolution preview).
    pub fn scaled(self, k: f64) -> CropRect {
        CropRect { center_x: self.center_x * k, center_y: self.center_y * k, width: self.width * k, height: self.height * k, ..self }
    }

    pub fn rotated(self, degrees: f64) -> CropRect {
        CropRect { rotation: degrees, ..self }
    }

    /// [`CropRect::fit`] for a frame turned by `rotation`: the whole source visible in it, turned
    /// (a phone video turned a quarter: the whole picture, with bars on its sides).
    pub fn fit_turned(src_w: u32, src_h: u32, out_aspect: f64, rotation: f64) -> CropRect {
        let (sin, cos) = rotation.to_radians().sin_cos();
        let (sw, sh) = (src_w as f64, src_h as f64);
        let (w, h) = (sw * cos.abs() + sh * sin.abs(), sw * sin.abs() + sh * cos.abs());
        let (width, height) = if w / h > out_aspect { (w, w / out_aspect) } else { (h * out_aspect, h) };
        CropRect { center_x: sw / 2.0, center_y: sh / 2.0, width, height, rotation }
    }

    /// [`CropRect::fill`] for a frame turned by `rotation`, to the nearest quarter turn.
    pub fn fill_turned(src_w: u32, src_h: u32, out_aspect: f64, rotation: f64) -> CropRect {
        let (sin, cos) = rotation.to_radians().sin_cos();
        let (w, h) = if sin.abs() > cos.abs() { (src_h, src_w) } else { (src_w, src_h) };
        let r = CropRect::fill(w, h, out_aspect);
        CropRect { center_x: src_w as f64 / 2.0, center_y: src_h as f64 / 2.0, rotation, ..r }
    }

    /// From `a` to `b`, `t` of the way, at a pace that looks even: the size changes by the same
    /// ratio at every instant, and the center moves with it, so the point the zoom goes to stays in
    /// place and a pan keeps its speed on screen. (Sizes that grow by the same number of pixels
    /// make a zoom in seem to speed up, a zoom out to slow down.)
    pub fn between(a: CropRect, b: CropRect, t: f64) -> CropRect {
        let ratio = ((b.width * b.height) / (a.width * a.height)).abs().sqrt();
        let u = if ratio.is_finite() && ratio > 1e-6 && (ratio - 1.0).abs() > 1e-6 { (ratio.powf(t) - 1.0) / (ratio - 1.0) } else { t };
        CropRect { rotation: f64::lerp(a.rotation, b.rotation, t), ..CropRect::lerp(a, b, u) }
    }

    /// [`CropRect::between`], or with sizes that change by the same number of pixels at every instant.
    pub(crate) fn way(a: CropRect, b: CropRect, t: f64, even: bool) -> CropRect {
        if even { CropRect::between(a, b, t) } else { CropRect::lerp(a, b, t) }
    }

    /// Half the width and the height of the area the frame covers, along the source's axes.
    fn reach(&self) -> (f64, f64) {
        let (sin, cos) = self.rotation.to_radians().sin_cos();
        let (w, h) = (self.width.abs() / 2.0, self.height.abs() / 2.0);
        (w * cos.abs() + h * sin.abs(), w * sin.abs() + h * cos.abs())
    }

    /// The same frame at the proportions of the output, widened to all that is seen (a frame of
    /// other proportions shows more than itself, unless it is stretched).
    pub fn seen(self, fit: Fit, out_aspect: f64) -> CropRect {
        if fit.stretch {
            return self;
        }
        let width = self.width.max(self.height * out_aspect);
        CropRect { width, height: width / out_aspect, ..self }
    }

    /// The frame brought back within the picture, made smaller if it is larger: no bars.
    pub fn kept_inside(self, src: (u32, u32)) -> CropRect {
        let (sw, sh) = (src.0 as f64, src.1 as f64);
        let (rx, ry) = self.reach();
        let k = (sw / 2.0 / rx.max(1e-9)).min(sh / 2.0 / ry.max(1e-9)).min(1.0);
        let (rx, ry) = ((rx * k).min(sw / 2.0), (ry * k).min(sh / 2.0));
        CropRect { center_x: self.center_x.clamp(rx, sw - rx), center_y: self.center_y.clamp(ry, sh - ry), width: self.width * k, height: self.height * k, ..self }
    }

    /// How far the frame can go in the direction `dir` (a unit vector, source axes) before it
    /// leaves the picture; 0 if it already reaches out.
    pub fn room(&self, src: (u32, u32), dir: (f64, f64)) -> f64 {
        let (rx, ry) = self.reach();
        let along = |c: f64, r: f64, size: f64, d: f64| match d {
            d if d > 1e-9 => (size - r - c) / d,
            d if d < -1e-9 => (r - c) / d,
            _ => f64::INFINITY,
        };
        let t = along(self.center_x, rx, src.0 as f64, dir.0).min(along(self.center_y, ry, src.1 as f64, dir.1));
        if t.is_finite() { t.max(0.0) } else { 0.0 }
    }
}

#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct PanCrop {
    /// Frame keyframes (time local to the event).
    pub frame: Envelope<CropRect>,
    /// `false` (Vegas default): keeps the proportions, adds bars if the frame does not have the
    /// output's ratio. `true`: stretches the content to fill the output.
    pub stretch_to_fill: bool,
    /// The picture mirrored left to right, top to bottom (for the whole clip).
    #[serde(default, skip_serializing_if = "is_false")]
    pub flip_h: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub flip_v: bool,
    /// Zooms at an even pace ([`CropRect::between`]). Off in the projects made before it, which
    /// keep the pace they were made with.
    #[serde(default, skip_serializing_if = "is_false")]
    pub even: bool,
    /// How long the shutter stays open while the frame moves, in frames (0: sharp; 0.5: that of a
    /// film camera). See [`PanCrop::trail`].
    #[serde(default, skip_serializing_if = "is_zero")]
    pub motion_blur: f32,
    /// What shows where the picture does not reach.
    #[serde(default, skip_serializing_if = "Bars::is_empty")]
    pub bars: Bars,
    /// The subject the frame follows.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub follow: Option<Follow>,
    /// Not animated: one frame for the whole clip, changed as a whole wherever the cursor is
    /// ([`PanCrop::is_still`]).
    #[serde(default, skip_serializing_if = "is_false")]
    pub still: bool,
    /// Its keyframes were made from what the pictures show (the frame of a vertical version goes
    /// after a person): they stay on those pictures when the clip is trimmed, instead of moving with
    /// its edge.
    #[serde(default, skip_serializing_if = "is_false")]
    pub on_pictures: bool,
}

fn is_zero(x: &f32) -> bool {
    *x == 0.0
}

fn is_false(b: &bool) -> bool {
    !*b
}

impl PanCrop {
    pub fn new(frame: Envelope<CropRect>) -> PanCrop {
        PanCrop { frame, stretch_to_fill: false, flip_h: false, flip_v: false, even: true, motion_blur: 0.0, bars: Bars::Empty, follow: None, still: false, on_pictures: false }
    }

    /// The frame of the keyframes at local time `t`, before it follows its subject.
    pub fn keyed_at(&self, t: Time) -> CropRect {
        let Some(i) = self.leg(t) else { return self.frame.value_at(t) };
        let (a, b) = (&self.frame.keys()[i], &self.frame.keys()[i + 1]);
        let x = a.curve.shape((t - a.time).0 as f64 / (b.time - a.time).0 as f64);
        if self.glides(i) { crate::glide::between(self.frame.keys(), i, x, self.even) } else { CropRect::way(a.value, b.value, x, self.even) }
    }

    /// The keyframe before `t`, if there is one after it too.
    fn leg(&self, t: Time) -> Option<usize> {
        let i = self.frame.keys().partition_point(|k| k.time <= t);
        (i > 0 && i < self.frame.keys().len()).then(|| i - 1)
    }

    /// Whether the frame glides between the keyframe `i` and the next one.
    fn glides(&self, i: usize) -> bool {
        let (a, b) = (&self.frame.keys()[i], &self.frame.keys()[i + 1]);
        (a.glide > 0.0 || b.glide > 0.0) && a.curve != Curve::Hold
    }

    /// The keyframes at `times` glide by `glide` (0 to 1).
    pub fn set_glide(&mut self, times: &[Time], glide: f32) {
        for i in 0..self.frame.keys().len() {
            if times.contains(&self.frame.keys()[i].time) {
                self.frame.set_glide(i, glide);
            }
        }
    }

    /// A new keyframe at `t`, with the curve of the one before it, gliding as it does.
    fn new_key(&mut self, t: Time, value: CropRect) {
        self.frame.place(t, value);
    }

    /// One frame for the whole clip. Otherwise (the default) the frame is animated, even with a
    /// single keyframe: a change made elsewhere adds one.
    pub fn is_still(&self) -> bool {
        self.still && self.frame.is_constant()
    }

    /// One frame for the whole clip, the one at `t`; or keyframes from now on, the first at the
    /// start.
    pub fn set_still(&mut self, still: bool, t: Time) {
        self.frame = if still { Envelope::constant(self.keyed_at(t)) } else { self.frame.clone() };
        self.still = still;
        self.on_pictures &= !still;
    }

    /// Gives the keyframes `value` at `t`: that of the key within `tolerance`, or a new one. The
    /// others stay as they are, the first one too.
    pub fn set_at(&mut self, t: Time, tolerance: Time, value: CropRect) {
        if self.is_still() {
            self.frame = Envelope::constant(value);
            return;
        }
        let keys = self.frame.keys();
        match keys.iter().position(|k| (k.time - t).0.abs() <= tolerance.0) {
            Some(i) => {
                let time = keys[i].time;
                self.frame.move_key(i, time, value);
            }
            None => self.new_key(t, value),
        }
    }

    /// The only keyframe of a clip of this `length`, brought back within it (it can be outside
    /// after a trim or a split): it is where the animation starts.
    pub fn settled(mut self, length: Time) -> PanCrop {
        if self.frame.is_constant() {
            let k = self.frame.keys()[0].clone();
            self.frame.move_key(0, k.time.clamp(Time::ZERO, length.max(Time::ZERO)), k.value);
        }
        self
    }

    /// A keyframe at `t` that changes nothing of what shows there.
    pub fn add_key(&mut self, t: Time) {
        self.still = false;
        self.new_key(t, self.keyed_at(t));
    }

    /// A keyframe at `t` that changes nothing at all: the frame goes through it as it did.
    pub fn cut_key(&mut self, t: Time) {
        self.still = false;
        self.frame.cut_as(t, self.keyed_at(t));
    }

    /// The frame at local time `t` on a source of size `src`, for an output of size `out`.
    pub fn rect_at(&self, t: Time, src: (u32, u32), out: (u32, u32)) -> CropRect {
        let r = self.in_turns(self.keyed_at(t), t, src, out);
        match &self.follow {
            Some(f) => f.carry(r, t, self.fit(), src, out),
            None => r,
        }
    }

    /// The frame `r` of the keyframes at `t`: a curve goes wide of its keyframes, and would show bars
    /// where they lean on the edge of the picture. It then goes along the edge.
    fn in_turns(&self, r: CropRect, t: Time, src: (u32, u32), out: (u32, u32)) -> CropRect {
        let Some(i) = self.leg(t).filter(|i| self.glides(*i)) else { return r };
        let kept = |r: CropRect| {
            let seen = r.seen(self.fit(), out.0 as f64 / out.1 as f64);
            (seen, seen.kept_inside(src))
        };
        let whole = |r: CropRect| {
            let (a, b) = kept(r);
            (a.center_x - b.center_x).abs().max((a.center_y - b.center_y).abs()).max((a.width - b.width).abs()) < 1e-6 * src.0 as f64
        };
        if !whole(self.frame.keys()[i].value) || !whole(self.frame.keys()[i + 1].value) {
            return r;
        }
        let (seen, inside) = kept(r);
        let k = inside.width / seen.width;
        CropRect { center_x: inside.center_x, center_y: inside.center_y, width: r.width * k, height: r.height * k, ..r }
    }

    /// The frame to give the keyframes so that `shown` is what shows at `t` ([`PanCrop::rect_at`],
    /// but for a frame kept within the picture).
    pub fn keyed_for(&self, shown: CropRect, t: Time, src: (u32, u32)) -> CropRect {
        self.follow.as_ref().map_or(shown, |f| f.uncarry(shown, t, src))
    }

    /// Where the frame is at the end of the shutter's opening, `open` after `t`, and the number of
    /// positions to average on the way so that the trail is one, not a row of copies (for a
    /// picture of `out` pixels). `None`: it does not move, or by less than a pixel or two. A frame
    /// on hold jumps to the next one: it leaves no trail.
    pub fn trail(&self, t: Time, open: Time, src: (u32, u32), out: (u32, u32)) -> Option<(CropRect, u32)> {
        let keys = self.frame.keys();
        let i = keys.partition_point(|k| k.time <= t);
        let held = i > 0 && i < keys.len() && keys[i - 1].curve == Curve::Hold;
        if open.0 <= 0 || held || (self.frame.is_constant() && self.follow.is_none()) {
            return None;
        }
        let (a, b) = (self.rect_at(t, src, out), self.rect_at(t + open, src, out));
        positions(&a, &b, self.fit(), out).map(|n| (b, n))
    }

    /// The frame that covers the whole output with the picture, for blurred [`Bars`]: upright or
    /// turned by quarters as the clip is at first (it does not move with the frame).
    pub fn behind(&self, src: (u32, u32), out: (u32, u32)) -> CropRect {
        let turn = (self.frame.keys()[0].value.rotation / 90.0).round() * 90.0;
        CropRect::fill_turned(src.0, src.1, out.0 as f64 / out.1 as f64, turn)
    }

    /// The same with a subject to follow, whose window is at first in the middle of the frame `rect`
    /// that shows. The frame fills the output (a wide video in a tall project shows a slice of it);
    /// as large as the picture, it could not go anywhere: it gets closer.
    pub fn following(&self, rect: CropRect, src: (u32, u32), out_aspect: f64) -> PanCrop {
        let filling = |r: CropRect| r.seen(self.fit(), out_aspect).kept_inside(src);
        let mut seen = filling(rect);
        let room = [(1.0, 0.0), (-1.0, 0.0), (0.0, 1.0), (0.0, -1.0)].into_iter().map(|d| seen.room(src, d)).fold(0.0, f64::max);
        let closer = if room < 0.04 * seen.width { 1.4 } else { 1.0 };
        let mut p = self.clone();
        p.frame.each_value(|r| *r = filling(*r).zoom(closer));
        seen = seen.zoom(closer);
        let h = f64::from(src.1.max(1));
        let size = seen.width.min(seen.height) / h;
        let mut follow = Follow::default();
        follow.window.shape = Envelope::constant(WindowShape {
            x: ((seen.center_x - f64::from(src.0) / 2.0) / h) as f32,
            y: ((seen.center_y - f64::from(src.1) / 2.0) / h) as f32,
            width: (0.35 * size) as f32,
            height: (0.45 * size) as f32,
            ..WindowShape::default()
        });
        p.follow = Some(follow);
        p
    }

    /// The same without the subject it follows: its frames where the subject has them at `t`.
    pub fn left_at(&self, t: Time, src: (u32, u32), out: (u32, u32)) -> PanCrop {
        let mut p = self.clone();
        if let Some(f) = p.follow.take() {
            p.frame.each_value(|r| *r = f.carry(*r, t, self.fit(), src, out));
        }
        p
    }

    /// The subject it follows in the middle of the frame, all along.
    pub fn center_on_subject(&mut self, src: (u32, u32)) {
        let Some(f) = &self.follow else { return };
        self.frame = Envelope::from_keys(self.frame.keys().iter().map(|k| {
            let still = f.window.shape.value_at(k.time);
            let (x, y) = Follow::pixels([still.x as f64, still.y as f64], src);
            Keyframe { value: k.value.centered_at(x, y), ..*k }
        }));
    }

    /// Everything shifted by `dt` (the start of the event trimmed).
    pub fn shifted(&self, dt: Time) -> PanCrop {
        let follow = self.follow.as_ref().map(|f| Follow { window: f.window.shifted(dt), ..f.clone() });
        PanCrop { frame: self.frame.shifted(dt), follow, ..self.clone() }
    }

    /// Everything stretched in time by `factor` (> 0): the frame stays with what the clip shows.
    pub fn stretched(&self, factor: f64) -> PanCrop {
        let follow = self.follow.as_ref().map(|f| {
            let window = f.window.stretched(factor);
            Follow { window, ..f.clone() }
        });
        PanCrop { frame: self.frame.stretched(factor), follow, ..self.clone() }
    }

    /// Both parts of an event split at local time `at`.
    pub fn split_at(&self, at: Time) -> (PanCrop, PanCrop) {
        let (mut a, mut b) = self.frame.split_at(at);
        // Gliding through a keyframe depends on the one beyond it, which is kept too.
        let keys = self.frame.keys();
        let (last, first) = (keys.partition_point(|k| k.time < at), keys.partition_point(|k| k.time <= at).saturating_sub(1));
        if let Some(k) = keys.get(last + 1).filter(|_| keys[last].glide > 0.0) {
            a.insert(k.clone());
        }
        if first > 0 && keys[first].glide > 0.0 {
            b.insert(Keyframe { time: keys[first - 1].time - at, ..keys[first - 1].clone() });
        }
        let (fa, fb) = match &self.follow {
            Some(f) => {
                let (wa, wb) = f.window.split_at(at);
                (Some(Follow { window: wa, ..f.clone() }), Some(Follow { window: wb, ..f.clone() }))
            }
            None => (None, None),
        };
        (PanCrop { frame: a, follow: fa, ..self.clone() }, PanCrop { frame: b, follow: fb, ..self.clone() })
    }

    /// How the frame fills the output: stretched, mirrored.
    pub fn fit(&self) -> Fit {
        Fit { stretch: self.stretch_to_fill, flip_h: self.flip_h, flip_v: self.flip_v }
    }

    /// Default setting of a new event: whole source, at the output's ratio.
    pub fn default_for(src: (u32, u32), out: (u32, u32)) -> PanCrop {
        PanCrop::new(Envelope::constant(CropRect::fit(src.0, src.1, out.0 as f64 / out.1 as f64)))
    }

    /// Renders the output frame at local time `t`.
    pub fn render(&self, src: &Frame, t: Time, out_w: u32, out_h: u32) -> Frame {
        render_rect(src, &self.rect_at(t, src.size(), (out_w, out_h)), self.fit(), out_w, out_h)
    }
}

/// Most positions averaged along a trail.
pub const MOST_POSITIONS: u32 = 96;

/// The number of positions to average from frame `a` to frame `b` so that the trail is one, not a row
/// of copies, for a picture of `out` pixels. `None`: they are the same, or less than a pixel or two
/// apart.
pub fn positions(a: &CropRect, b: &CropRect, fit: Fit, out: (u32, u32)) -> Option<u32> {
    let n = (path(a, b, fit, out) / 1.5).ceil();
    (n > 1.0).then_some(n.min(MOST_POSITIONS as f64) as u32)
}

/// The longest way a point of the output goes when the frame passes from `a` to `b` (output
/// pixels).
fn path(a: &CropRect, b: &CropRect, fit: Fit, out: (u32, u32)) -> f64 {
    let (w, h) = (out.0 as f64, out.1 as f64);
    let (pa, pb) = (Placing::new(a, fit, w, h), Placing::new(b, fit, w, h));
    let (sx, sy) = fit.scales(a, w, h);
    let s = sx.abs().max(sy.abs());
    [(0.0, 0.0), (w, 0.0), (w, h), (0.0, h), (w / 2.0, h / 2.0)].into_iter().map(|(x, y)| {
        let (p, q) = (pa.source(x, y), pb.source(x, y));
        (p.0 - q.0).hypot(p.1 - q.1) * s
    }).fold(0.0, f64::max)
}

/// What shows where the picture of a clip does not reach: its bars.
#[derive(Copy, Clone, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Bars {
    /// The tracks beneath, or black.
    #[default]
    Empty,
    /// The picture itself, enlarged to cover the frame, blurred and darkened (both 0 to 1).
    Blur { blur: f32, dim: f32 },
    /// A color.
    Color([f32; 3]),
}

impl Bars {
    /// Blurred bars as they start.
    pub const BLUR: Bars = Bars::Blur { blur: 0.5, dim: 0.25 };

    pub fn is_empty(&self) -> bool {
        *self == Bars::Empty
    }

    /// Blurred bars for an output `height` pixels tall: the blur (sigma, pixels), and how many
    /// times smaller the picture behind is made to blur it faster.
    pub fn blur_at(blur: f32, height: u32) -> (f32, u32) {
        let sigma = blur.clamp(0.0, 1.0) * 0.06 * height as f32;
        (sigma, if sigma >= 12.0 { 4 } else if sigma >= 5.0 { 2 } else { 1 })
    }
}

/// The frame follows a subject of the picture: a window put on it, which goes with a tracking cross
/// (its [`Attach`](rveg_core::Attach)) or, in older projects, has its own track. The frame keeps its own keyframes: the subject stays where it was in the
/// frame, whatever the frame does.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct Follow {
    /// Around the subject, with its track (unit: the height of the source, from its center).
    pub window: Window,
    /// How calm the frame is: the seconds of motion averaged around each instant (0: glued to the
    /// subject).
    pub smooth: f32,
    /// The frame also grows and shrinks with the subject, which keeps its size.
    pub size: bool,
    /// The frame never leaves the picture (no bars).
    pub inside: bool,
}

impl Default for Follow {
    fn default() -> Follow {
        let mut window = Window::new(WindowKind::Rectangle);
        window.shape = Envelope::constant(WindowShape { x: 0.0, y: 0.0, width: 0.3, height: 0.4, angle: 0.0, soft: 0.0, ..WindowShape::default() });
        Follow { window, smooth: 0.4, size: false, inside: true }
    }
}

impl Follow {
    /// Where the subject would be without its motion, where it is, and how many times larger it has
    /// become, smoothed (source heights, from the center).
    fn subject(&self, t: Time) -> ([f64; 2], [f64; 2], f64) {
        let still = self.window.shape.value_at(t);
        let from = [still.x as f64, still.y as f64];
        let Some(track) = &self.window.track else { return (from, from, 1.0) };
        let at = |t: Time| {
            let m = track.value_at(t);
            let p = m.apply([still.x, still.y]);
            [p[0] as f64, p[1] as f64, (m.scale.max(1e-3) as f64).ln()]
        };
        let sigma = self.smooth.clamp(0.0, 5.0) as f64;
        if sigma < 1e-3 {
            let [x, y, s] = at(t);
            return (from, [x, y], s.exp());
        }
        // Past the ends of the track, its motion is carried on by a mirror: a still average would
        // pull the frame back before the subject stops.
        let (first, last) = (track.keys()[0].time, track.keys()[track.keys().len() - 1].time);
        let (start, end) = (at(first), at(last));
        let (mut acc, mut total) = ([0.0; 3], 0.0);
        for k in -12i32..=12 {
            let z = k as f64 / 4.0;
            let u = t + Time::from_seconds(z * sigma);
            let v = if u < first {
                let m = at((first + (first - u)).min(last));
                [0, 1, 2].map(|i| 2.0 * start[i] - m[i])
            } else if u > last {
                let m = at((last - (u - last)).max(first));
                [0, 1, 2].map(|i| 2.0 * end[i] - m[i])
            } else {
                at(u)
            };
            let w = (-0.5 * z * z).exp();
            (0..3).for_each(|i| acc[i] += v[i] * w);
            total += w;
        }
        let [x, y, s] = acc.map(|v| v / total);
        (from, [x, y], s.exp())
    }

    fn grown(&self, k: f64) -> f64 {
        if self.size { k.clamp(0.05, 20.0) } else { 1.0 }
    }

    /// Source pixels of a point in source heights from the center.
    fn pixels(p: [f64; 2], src: (u32, u32)) -> (f64, f64) {
        (src.0 as f64 / 2.0 + p[0] * src.1 as f64, src.1 as f64 / 2.0 + p[1] * src.1 as f64)
    }

    /// The frame `r` carried along with the subject.
    fn carry(&self, r: CropRect, t: Time, fit: Fit, src: (u32, u32), out: (u32, u32)) -> CropRect {
        let (from, to, k) = self.subject(t);
        let k = self.grown(k);
        let (a, b) = (Follow::pixels(from, src), Follow::pixels(to, src));
        let moved = CropRect { center_x: b.0 + (r.center_x - a.0) * k, center_y: b.1 + (r.center_y - a.1) * k, width: r.width * k, height: r.height * k, ..r };
        if self.inside && self.window.track.is_some() { moved.seen(fit, out.0 as f64 / out.1 as f64).kept_inside(src) } else { moved }
    }

    /// The opposite of [`Follow::carry`].
    fn uncarry(&self, r: CropRect, t: Time, src: (u32, u32)) -> CropRect {
        let (from, to, k) = self.subject(t);
        let k = self.grown(k);
        let (a, b) = (Follow::pixels(from, src), Follow::pixels(to, src));
        CropRect { center_x: a.0 + (r.center_x - b.0) / k, center_y: a.1 + (r.center_y - b.1) / k, width: r.width / k, height: r.height / k, ..r }
    }
}

/// How a frame fills the output: its proportions kept (bars) or stretched, the picture mirrored.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub struct Fit {
    pub stretch: bool,
    pub flip_h: bool,
    pub flip_v: bool,
}

impl Fit {
    pub const KEEP: Fit = Fit { stretch: false, flip_h: false, flip_v: false };

    /// Output pixels per source pixel across and down (negative: mirrored) for `rect` filling an
    /// output of `out_w × out_h`.
    pub fn scales(self, rect: &CropRect, out_w: f64, out_h: f64) -> (f64, f64) {
        let (mut sx, mut sy) = (out_w / rect.width, out_h / rect.height);
        if !self.stretch {
            let s = sx.min(sy);
            (sx, sy) = (s, s);
        }
        (if self.flip_h { -sx } else { sx }, if self.flip_v { -sy } else { sy })
    }
}

/// Where each pixel of the output reads the source, for a frame.
#[derive(Copy, Clone, Debug)]
pub struct Placing {
    /// Source pixels per output pixel (negative: mirrored).
    pub step: (f64, f64),
    pub sin: f64,
    pub cos: f64,
    pub center: (f64, f64),
    half: (f64, f64),
}

impl Placing {
    pub fn new(rect: &CropRect, fit: Fit, out_w: f64, out_h: f64) -> Placing {
        let (sx, sy) = fit.scales(rect, out_w, out_h);
        let (sin, cos) = rect.rotation.to_radians().sin_cos();
        Placing { step: (1.0 / sx, 1.0 / sy), sin, cos, center: (rect.center_x, rect.center_y), half: (out_w / 2.0, out_h / 2.0) }
    }

    /// The point of the source at (`x`, `y`) of the output (pixels).
    pub fn source(&self, x: f64, y: f64) -> (f64, f64) {
        let (dx, dy) = ((x - self.half.0) * self.step.0, (y - self.half.1) * self.step.1);
        (self.center.0 + dx * self.cos - dy * self.sin, self.center.1 + dx * self.sin + dy * self.cos)
    }

    /// The place in the output of the point (`x`, `y`) of the source.
    pub fn output(&self, x: f64, y: f64) -> (f64, f64) {
        let (dx, dy) = (x - self.center.0, y - self.center.1);
        (self.half.0 + (dx * self.cos + dy * self.sin) / self.step.0, self.half.1 + (-dx * self.sin + dy * self.cos) / self.step.1)
    }

    /// The same from a place of the output in heights of it from its center: what brings it to the source.
    pub fn reads(&self) -> Warp {
        let (x, y) = (2.0 * self.half.1 * self.step.0, 2.0 * self.half.1 * self.step.1);
        Warp([x * self.cos, -y * self.sin, self.center.0, x * self.sin, y * self.cos, self.center.1, 0.0, 0.0, 1.0])
    }

    /// Whether a source of the size of the output is left where it is: the output is the source, pixel
    /// for pixel.
    pub fn is_still(&self) -> bool {
        let same = |a: f64, b: f64, most: f64| (a - b).abs() <= most;
        let ((sx, sy), (cx, cy), (hx, hy)) = (self.step, self.center, self.half);
        same(sx, 1.0, 1e-9) && same(sy, 1.0, 1e-9) && same(self.sin, 0.0, 1e-9) && self.cos > 0.0 && same(cx, hx, 1e-6) && same(cy, hy, 1e-6)
    }

    /// Whether the source covers the whole output: no bars.
    pub fn covers(&self, src: (u32, u32)) -> bool {
        let (w, h) = (2.0 * self.half.0, 2.0 * self.half.1);
        let (tx, ty) = (0.01 * self.step.0.abs().max(1.0), 0.01 * self.step.1.abs().max(1.0));
        [(0.0, 0.0), (w, 0.0), (w, h), (0.0, h)].into_iter().all(|(x, y)| {
            let (x, y) = self.source(x, y);
            x >= -tx && y >= -ty && x <= src.0 as f64 + tx && y <= src.1 as f64 + ty
        })
    }
}

/// Samples across a pixel of the output (n × n): the larger the frame relative to the output, the
/// more there are (max 4 × 4; along a trail, 2 × 2 at each position).
pub fn samples(rect: &CropRect, fit: Fit, out_w: u32, out_h: u32, trail: bool) -> usize {
    let (sx, sy) = fit.scales(rect, out_w as f64, out_h as f64);
    ((1.0 / sx.abs().min(sy.abs())).ceil() as usize).clamp(1, if trail { 2 } else { 4 })
}

/// Renders the content of frame `rect` of `src` into an `out_w × out_h` image.
pub fn render_rect(src: &Frame, rect: &CropRect, fit: Fit, out_w: u32, out_h: u32) -> Frame {
    render_trail(src, rect, None, fit, out_w, out_h)
}

/// [`render_rect`] for a frame that moves from `rect` to another while the shutter is open
/// ([`PanCrop::trail`]).
pub fn render_trail(src: &Frame, rect: &CropRect, trail: Option<(CropRect, u32)>, fit: Fit, out_w: u32, out_h: u32) -> Frame {
    let n = samples(rect, fit, out_w, out_h, trail.is_some());
    let inv_n = 1.0 / n as f64;
    let (w, h) = (out_w as f64, out_h as f64);
    let first = Placing::new(rect, fit, w, h);
    let steps: Vec<Placing> = match &trail {
        None => vec![first],
        Some((to, count)) => {
            let last = Placing::new(to, fit, w, h);
            (0..*count)
                .map(|k| {
                    let u = (k as f64 + 0.5) / *count as f64;
                    let l = |a: f64, b: f64| a + (b - a) * u;
                    let (sin, cos) = l(rect.rotation, to.rotation).to_radians().sin_cos();
                    let pair = |a: (f64, f64), b: (f64, f64)| (l(a.0, b.0), l(a.1, b.1));
                    Placing { step: pair(first.step, last.step), sin, cos, center: pair(first.center, last.center), half: first.half }
                })
                .collect()
        }
    };
    let weight = 1.0 / (n * n * steps.len()) as f32;
    // A trail averages light, as on a sensor: a lamp stays bright.
    let light = trail.is_some().then(|| {
        let mut src = src.clone();
        to_linear(&mut src);
        src
    });
    let src = light.as_ref().unwrap_or(src);
    let mut out = Frame::from_fn(out_w, out_h, |ox, oy| {
        let mut acc = Rgba::TRANSPARENT;
        for p in &steps {
            for j in 0..n {
                for i in 0..n {
                    let (x, y) = p.source(ox as f64 + (i as f64 + 0.5) * inv_n, oy as f64 + (j as f64 + 0.5) * inv_n);
                    acc = acc + src.sample(x as f32, y as f32);
                }
            }
        }
        acc.scale(weight)
    });
    if light.is_some() {
        to_display(&mut out);
    }
    out
}

/// `front` (the picture placed in the frame) over its bars: the picture `src` through the frame
/// `behind`, blurred and darkened, or a color.
pub fn over_bars(front: &Frame, src: &Frame, bars: Bars, behind: &CropRect, fit: Fit) -> Frame {
    let (w, h) = front.size();
    let back = match bars {
        Bars::Empty => return front.clone(),
        Bars::Color([r, g, b]) => Frame::filled(w, h, Rgba::rgb(r, g, b)),
        Bars::Blur { blur, dim } => {
            let (sigma, k) = Bars::blur_at(blur, h);
            let (sw, sh) = ((w / k).max(2), (h / k).max(2));
            let mut small = render_rect(src, behind, fit, sw, sh);
            let sigma = sigma / k as f32;
            if sigma > 0.15 {
                small = gaussian_blur(&small, sigma);
            }
            let mut back = if k == 1 { small } else { render_rect(&small, &CropRect::full(sw, sh), Fit { stretch: true, ..Fit::KEEP }, w, h) };
            let light = 1.0 - dim.clamp(0.0, 1.0);
            back.map_in_place(|p| p.scale(light));
            back
        }
    };
    let mut out = back;
    for (b, f) in out.pixels_mut().iter_mut().zip(front.pixels()) {
        *b = Rgba { a: 1.0, ..f.over(*b) };
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use rveg_core::Curve;

    fn quadrants(w: u32, h: u32) -> Frame {
        // Top-left red, top-right green, bottom-left blue, bottom-right white.
        Frame::from_fn(w, h, |x, y| match (x < w / 2, y < h / 2) {
            (true, true) => Rgba::rgb(1.0, 0.0, 0.0),
            (false, true) => Rgba::rgb(0.0, 1.0, 0.0),
            (true, false) => Rgba::rgb(0.0, 0.0, 1.0),
            (false, false) => Rgba::WHITE,
        })
    }

    #[test]
    fn identity_reproduces_source() {
        let src = quadrants(16, 8);
        let out = render_rect(&src, &CropRect::full(16, 8), Fit::KEEP, 16, 8);
        assert_eq!(out, src);
    }

    #[test]
    fn a_picture_is_still_only_where_it_already_is() {
        let still = |rect: CropRect, fit: Fit| Placing::new(&rect, fit, 1920.0, 1080.0).is_still();
        let full = CropRect::full(1920, 1080);
        assert!(still(full, Fit::KEEP) && still(CropRect::fit(1920, 1080, 1920.0 / 1080.0), Fit::KEEP));
        // Half of a picture twice as small, as in a reduced preview.
        assert!(Placing::new(&CropRect::full(1920, 1080).scaled(0.5), Fit::KEEP, 960.0, 540.0).is_still());
        for moved in [full.centered_at(961.0, 540.0), full.centered_at(960.0, 540.01), full.zoom(1.0001), CropRect { rotation: 0.01, ..full }, CropRect { rotation: 180.0, ..full }] {
            assert!(!still(moved, Fit::KEEP), "{moved:?}");
        }
        assert!(!still(full, Fit { flip_h: true, ..Fit::KEEP }) && !still(full, Fit { flip_v: true, ..Fit::KEEP }));
    }

    #[test]
    fn zoom_on_top_left_quadrant() {
        let src = quadrants(16, 8);
        let rect = CropRect::full(16, 8).zoom(2.0).centered_at(4.0, 2.0);
        let out = render_rect(&src, &rect, Fit::KEEP, 16, 8);
        // The outer edge blends (bilinear) with the neighboring quadrants; the inside is red.
        for y in 1..7 {
            for x in 1..15 {
                assert_eq!(out.get(x, y), Rgba::rgb(1.0, 0.0, 0.0), "pixel ({x}, {y})");
            }
        }
    }

    #[test]
    fn rotation_180_swaps_corners() {
        let src = quadrants(16, 8);
        let out = render_rect(&src, &CropRect::full(16, 8).rotated(180.0), Fit::KEEP, 16, 8);
        let near = |a: Rgba, b: Rgba| (a.r - b.r).abs() + (a.g - b.g).abs() + (a.b - b.b).abs() < 1e-4;
        assert!(near(out.get(1, 1), Rgba::WHITE));
        assert!(near(out.get(14, 6), Rgba::rgb(1.0, 0.0, 0.0)));
    }

    #[test]
    fn a_frame_turned_a_quarter_still_fits_the_whole_source() {
        let fit = CropRect::fit_turned(16, 8, 2.0, -90.0);
        assert!((fit.height - 16.0).abs() < 1e-9 && (fit.width - 32.0).abs() < 1e-9, "{fit:?}");
        assert_eq!(CropRect::fit_turned(16, 8, 2.0, 0.0), CropRect::fit(16, 8, 2.0));
        let src = quadrants(16, 8);
        let out = render_rect(&src, &fit, Fit::KEEP, 32, 16);
        // Turned a quarter clockwise: the red top left goes to the top right, bars on the sides.
        let near = |a: Rgba, b: Rgba| (a.r - b.r).abs() + (a.g - b.g).abs() + (a.b - b.b).abs() < 1e-4;
        assert!(near(out.get(19, 2), Rgba::rgb(1.0, 0.0, 0.0)), "{:?}", out.get(19, 2));
        assert_eq!(out.get(2, 8).a, 0.0);
        let fill = CropRect::fill_turned(16, 8, 2.0, 90.0);
        assert!((fill.width - 8.0).abs() < 1e-9 && (fill.height - 4.0).abs() < 1e-9, "{fill:?}");
    }

    #[test]
    fn flips_mirror_the_picture_and_keep_its_place() {
        let src = quadrants(16, 8);
        let near = |a: Rgba, b: Rgba| (a.r - b.r).abs() + (a.g - b.g).abs() + (a.b - b.b).abs() < 1e-4;
        let mirrored = render_rect(&src, &CropRect::full(16, 8), Fit { flip_h: true, ..Fit::KEEP }, 16, 8);
        assert!(near(mirrored.get(1, 1), Rgba::rgb(0.0, 1.0, 0.0)), "top left: what was top right");
        assert!(near(mirrored.get(14, 6), Rgba::rgb(0.0, 0.0, 1.0)), "bottom right: what was bottom left");
        let upside = render_rect(&src, &CropRect::full(16, 8), Fit { flip_v: true, ..Fit::KEEP }, 16, 8);
        assert!(near(upside.get(1, 1), Rgba::rgb(0.0, 0.0, 1.0)));
        // Both: half a turn.
        let both = render_rect(&src, &CropRect::full(16, 8), Fit { flip_h: true, flip_v: true, ..Fit::KEEP }, 16, 8);
        assert_eq!(both, render_rect(&src, &CropRect::full(16, 8).rotated(180.0), Fit::KEEP, 16, 8));
        // Zoomed out: the bars stay where they were, the picture stays whole.
        let small = CropRect::full(16, 8).zoom(0.5);
        let a = render_rect(&src, &small, Fit::KEEP, 16, 8);
        let b = render_rect(&src, &small, Fit { flip_h: true, ..Fit::KEEP }, 16, 8);
        assert_eq!(a.get(1, 4).a, 0.0);
        assert_eq!(b.get(1, 4).a, 0.0);
    }

    #[test]
    fn fit_letterboxes_a_square_source() {
        // Square source in a 2:1 output: transparent bars on the left and right.
        let src = Frame::filled(8, 8, Rgba::WHITE);
        let pc = PanCrop::default_for((8, 8), (16, 8));
        let out = pc.render(&src, Time::ZERO, 16, 8);
        assert_eq!(out.get(0, 4).a, 0.0);
        assert_eq!(out.get(8, 4), Rgba::WHITE);
    }

    #[test]
    fn keyframes_interpolate_the_frame() {
        let a = CropRect::full(100, 50);
        let b = a.zoom(4.0);
        let pc = PanCrop::new(Envelope::ramp(Time::ZERO, a, Time::from_seconds(2.0), b, Curve::Linear));
        let mid = pc.frame.value_at(Time::from_seconds(1.0));
        assert!((mid.width - 62.5).abs() < 1e-9);
    }

    #[test]
    fn a_zoom_goes_at_an_even_pace_around_a_still_point() {
        let s = Time::from_seconds;
        let (a, b) = (CropRect::full(1600, 900), CropRect::full(1600, 900).zoom(4.0).centered_at(1200.0, 300.0));
        let pc = PanCrop::new(Envelope::ramp(Time::ZERO, a, s(2.0), b, Curve::Linear));
        // Each quarter of the way gets closer by the same ratio (4^¼).
        for k in 0..4 {
            let (p, q) = (pc.keyed_at(s(k as f64 * 0.5)), pc.keyed_at(s((k + 1) as f64 * 0.5)));
            assert!((p.width / q.width - 2f64.sqrt()).abs() < 1e-9, "{}", p.width / q.width);
        }
        // The point the zoom goes to does not move in the output.
        let still = (a.center_x + (b.center_x - a.center_x) / (1.0 - 0.25), a.center_y + (b.center_y - a.center_y) / (1.0 - 0.25));
        let place = |t: f64| Placing::new(&pc.keyed_at(s(t)), Fit::KEEP, 1600.0, 900.0).output(still.0, still.1);
        for t in [0.3, 1.0, 1.7, 2.0] {
            assert!((place(t).0 - place(0.0).0).abs() < 1e-6 && (place(t).1 - place(0.0).1).abs() < 1e-6, "{:?} at {t}", place(t));
        }
        // A pan alone, a turn alone: as before. A project made before keeps its pace.
        assert_eq!(CropRect::between(a, a.centered_at(900.0, 450.0), 0.25), CropRect::lerp(a, a.centered_at(900.0, 450.0), 0.25));
        let old = PanCrop { even: false, ..pc.clone() };
        assert_eq!(old.keyed_at(s(1.0)), old.frame.value_at(s(1.0)));
        // Splitting changes nothing of what shows.
        let (l, r) = pc.split_at(s(0.7));
        assert_eq!(l.keyed_at(s(0.6)), pc.keyed_at(s(0.6)));
        let (x, y) = (r.keyed_at(s(0.8)), pc.keyed_at(s(1.5)));
        assert!((x.width - y.width).abs() < 1e-6 && (x.center_x - y.center_x).abs() < 1e-6);
        // A keyframe added on the way neither (but for the pace, the same on both sides).
        let mut more = pc.clone();
        more.add_key(s(0.5));
        assert!((more.keyed_at(s(1.3)).width - pc.keyed_at(s(1.3)).width).abs() < 1e-6);
    }

    #[test]
    fn a_frame_is_kept_inside_the_picture() {
        let src = (1600, 900);
        let far = CropRect::full(1600, 900).zoom(2.0).centered_at(3000.0, -50.0);
        let kept = far.kept_inside(src);
        assert_eq!((kept.center_x, kept.center_y, kept.width), (1200.0, 225.0, 800.0));
        assert_eq!(kept.room(src, (1.0, 0.0)), 0.0);
        assert_eq!(kept.room(src, (-1.0, 0.0)), 800.0);
        for (turn, zoom) in [(0.0, 0.5), (12.0, 1.0), (90.0, 1.0), (-37.0, 1.3)] {
            let r = CropRect::full(1600, 900).zoom(zoom).rotated(turn).centered_at(300.0, 880.0).kept_inside(src);
            assert!(Placing::new(&r, Fit::KEEP, 1600.0, 900.0).covers(src), "{turn}° × {zoom}: {r:?}");
        }
        assert!(!Placing::new(&far, Fit::KEEP, 1600.0, 900.0).covers(src));
        // A square frame shows more than itself in a wide output.
        let square = CropRect { width: 900.0, height: 900.0, ..CropRect::full(1600, 900) };
        assert_eq!(square.seen(Fit::KEEP, 2.0).width, 1800.0);
        assert_eq!(square.seen(Fit { stretch: true, ..Fit::KEEP }, 2.0), square);
    }

    #[test]
    fn a_fast_frame_leaves_a_trail_and_a_held_one_none() {
        let s = Time::from_seconds;
        let r = CropRect::full(160, 90).zoom(2.0);
        let at = |x: f64| r.centered_at(x, 45.0);
        let (size, open) = ((160, 90), s(0.02));
        let fast = PanCrop::new(Envelope::ramp(Time::ZERO, at(40.0), s(0.2), at(120.0), Curve::Linear));
        // 80 source pixels in 0.2 s, twice as many on screen: 16 px while the shutter is open.
        let (to, n) = fast.trail(s(0.1), open, size, size).unwrap();
        assert!((to.center_x - 88.0).abs() < 1e-6 && n == 11, "{to:?} {n}");
        assert!(fast.trail(s(1.0), open, size, size).is_none(), "still after the last key");
        let held = PanCrop::new(Envelope::ramp(Time::ZERO, at(40.0), s(0.2), at(120.0), Curve::Hold));
        assert!(held.trail(s(0.19), open, size, size).is_none());
        // The trail smears along the motion only.
        let src = Frame::from_fn(160, 90, |x, y| if (78..82).contains(&x) && (40..50).contains(&y) { Rgba::WHITE } else { Rgba::BLACK });
        let sharp = render_rect(&src, &at(80.0), Fit::KEEP, 160, 90);
        let trail = render_trail(&src, &at(80.0), Some((at(90.0), 14)), Fit::KEEP, 160, 90);
        let lit = |f: &Frame, y: u32| (0..160).filter(|&x| f.get(x, y).r > 0.02).count();
        assert!(lit(&trail, 45) > lit(&sharp, 45) + 14, "{} {}", lit(&trail, 45), lit(&sharp, 45));
        assert_eq!(lit(&trail, 20), 0);
        // As much light as in the picture, twice as large each way, spread.
        let light: f32 = trail.pixels().iter().map(|p| p.r.powf(2.4)).sum();
        assert!((light / (4.0 * 40.0) - 1.0).abs() < 0.02, "{light}");
    }

    #[test]
    fn bars_are_filled_with_the_picture_or_a_color() {
        // A tall picture, red above and blue below, in a wide output.
        let src = Frame::from_fn(40, 80, |_, y| if y < 40 { Rgba::rgb(1.0, 0.0, 0.0) } else { Rgba::rgb(0.0, 0.0, 1.0) });
        let pc = PanCrop::default_for((40, 80), (160, 80));
        let front = pc.render(&src, Time::ZERO, 160, 80);
        assert_eq!(front.get(10, 10).a, 0.0);
        let behind = pc.behind((40, 80), (160, 80));
        let full = over_bars(&front, &src, Bars::Blur { blur: 0.3, dim: 0.5 }, &behind, Fit::KEEP);
        assert!(full.pixels().iter().all(|p| p.a == 1.0));
        // Beside the picture: its middle enlarged, half as bright; the picture itself unchanged.
        let side = full.get(10, 5);
        assert!((side.r - 0.5).abs() < 0.05 && side.b < 0.05, "{side:?}");
        assert_eq!(full.get(80, 10), front.get(80, 10));
        let green = over_bars(&front, &src, Bars::Color([0.0, 1.0, 0.0]), &behind, Fit::KEEP);
        assert_eq!(green.get(10, 40), Rgba::rgb(0.0, 1.0, 0.0));
        // Saved, read again, and a project from before opens as it was.
        let kept = PanCrop { bars: Bars::BLUR, motion_blur: 0.5, follow: Some(Follow::default()), ..pc.clone() };
        let json = serde_json::to_string(&kept).unwrap();
        assert_eq!(serde_json::from_str::<PanCrop>(&json).unwrap(), kept);
        let old = r#"{"frame":[{"time":0,"value":{"center_x":1.0,"center_y":2.0,"width":3.0,"height":4.0,"rotation":0.0},"curve":"linear"}],"stretch_to_fill":false}"#;
        let old: PanCrop = serde_json::from_str(old).unwrap();
        assert!(!old.even && old.bars.is_empty() && old.follow.is_none() && old.motion_blur == 0.0);
    }

    #[test]
    fn a_frame_is_animated_from_its_first_keyframe() {
        let s = Time::from_seconds;
        let zoom = |k: f64| CropRect::full(100, 50).zoom(k);
        let half = s(1.0 / 60.0);
        let mut pc = PanCrop::default_for((100, 50), (100, 50));
        // Set at the start, then later: the start stays as it was set.
        pc.set_at(Time::ZERO, half, zoom(2.0));
        pc.set_at(s(3.0), half, zoom(4.0));
        assert_eq!((pc.frame.keys().len(), pc.keyed_at(Time::ZERO), pc.keyed_at(s(3.0))), (2, zoom(2.0), zoom(4.0)));
        // Again at the same place: the same key.
        pc.set_at(s(3.01), half, zoom(5.0));
        assert_eq!((pc.frame.keys().len(), pc.keyed_at(s(3.0))), (2, zoom(5.0)));
        // Not animated: the whole clip, wherever the cursor is; kept in the file.
        pc.set_still(true, s(3.0));
        assert!(pc.is_still() && pc.keyed_at(Time::ZERO) == zoom(5.0));
        pc.set_at(s(1.0), half, zoom(3.0));
        assert!(pc.is_still() && pc.keyed_at(s(9.0)) == zoom(3.0));
        assert_eq!(serde_json::from_str::<PanCrop>(&serde_json::to_string(&pc).unwrap()).unwrap(), pc);
        assert!(!serde_json::to_string(&PanCrop::default_for((100, 50), (100, 50))).unwrap().contains("still"));
        // A keyframe asked for: animated again.
        pc.add_key(s(1.0));
        assert!(!pc.is_still() && pc.frame.keys().len() == 2);
        // After a trim, the only key is back at the start of the clip.
        let cut = PanCrop::new(Envelope::constant(zoom(2.0)).shifted(s(-4.0))).settled(s(3.0));
        assert_eq!((cut.frame.keys()[0].time, cut.keyed_at(s(1.0))), (Time::ZERO, zoom(2.0)));
    }

    #[test]
    fn the_frame_follows_its_subject() {
        use rveg_core::window::Motion;
        let s = Time::from_seconds;
        let (src, out) = ((1600, 900), (900, 900));
        // The subject goes from the middle to 0.6 heights to the right in 2 s, then stops.
        let track = Envelope::from_keys((0..=60).map(|k| {
            let t = k as f64 / 20.0;
            Keyframe::new(s(t), Motion { x: 0.3 * t.min(2.0) as f32, ..Motion::IDENTITY }, Curve::Linear)
        }));
        let mut follow = Follow { smooth: 0.0, inside: false, ..Follow::default() };
        follow.window.track = Some(track);
        let mut pc = PanCrop::new(Envelope::constant(CropRect::fill(1600, 900, 1.0).zoom(2.0)));
        pc.follow = Some(follow);
        let x = |pc: &PanCrop, t: f64| pc.rect_at(s(t), src, out).center_x;
        assert!((x(&pc, 0.0) - 800.0).abs() < 0.01 && (x(&pc, 1.0) - (800.0 + 270.0)).abs() < 0.1 && (x(&pc, 3.0) - 1340.0).abs() < 0.1);
        // Smoothed: it starts from the same place, and rounds the stop.
        pc.follow.as_mut().unwrap().smooth = 0.3;
        assert!((x(&pc, 0.0) - 800.0).abs() < 2.0, "{}", x(&pc, 0.0));
        assert!((x(&pc, 1.0) - 1070.0).abs() < 2.0 && x(&pc, 2.0) < 1335.0);
        // Never past the picture: 1600 − 225.
        pc.follow.as_mut().unwrap().inside = true;
        pc.frame = Envelope::constant(CropRect::fill(1600, 900, 1.0).zoom(1.5));
        assert!((x(&pc, 3.0) - 1300.0).abs() < 1e-6, "{}", x(&pc, 3.0));
        // What is placed by hand shows where it was placed.
        pc.follow.as_mut().unwrap().inside = false;
        let want = CropRect::fill(1600, 900, 1.0).zoom(2.0).centered_at(700.0, 300.0);
        pc.frame = Envelope::constant(pc.keyed_for(want, s(1.4), src));
        let got = pc.rect_at(s(1.4), src, out);
        assert!((got.center_x - 700.0).abs() < 1e-6 && (got.center_y - 300.0).abs() < 1e-6);
    }
}
