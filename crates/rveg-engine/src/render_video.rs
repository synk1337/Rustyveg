//! Video rendering of one timeline frame.
//!
//! Rendering is a **pure function** of the project, the media and the time: no frame depends
//! on the previous one. So we can render in any order and in parallel, and the preview
//! is guaranteed identical to the export (up to resolution).
//!
//! It happens in two steps. [`plan_frame`] reads the sources (decoding, velocity) and describes the
//! rest of the computation as a **render graph** ([`Node`]): color grades, effects, Pan/Crop,
//! transitions, fades, track compositing. [`run`] executes this graph on the CPU; the
//! application's GPU engine executes the same graph on the GPU, which guarantees
//! they render the same frame.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use rveg_core::params::held;
use rveg_core::{ParamValues, Params, PluginInfo, PluginRef, Time};
use rveg_core::plane::{Quad, Warp};
use rveg_core::window::{MaskOp, Motion};
use rveg_video::color::{ColorSpace, Grade, GradeOp, Hdr, Lut};
use rveg_video::matching::{ColorStats, Matched, SAMPLE, match_shot, reduce};
use rveg_video::film::Film;
use rveg_video::laid::{self, Laid};
use rveg_video::pancrop::{Bars, Fit, Placing, over_bars, render_trail};
use rveg_video::secondary::MaskView;
use rveg_video::exposure::{Exposure, Seen, expose};
use rveg_video::flow::{Flow, flow_size};
use rveg_video::optics::{to_display, to_linear};
use rveg_video::transition::{CROSSFADE_ID, TransitionFx, interpolate_along};
use rveg_video::{CropRect, Frame, FxContext, Picture, Planes, Rgba, VideoFx, VideoSource};

use crate::attached::{Scene, Space};
use crate::cameras::{self, Camera};
use crate::model::{BlendMode, Id, Matte, MatteKind, Project, ProjectSettings, Resample, VideoEvent, VideoTrack, lacks_frames};
use rveg_video::blend;
use rveg_video::time::{EchoMode, Temporal};
use crate::nested::Nested;
use crate::runtime::Runtime;

/// Whether the light copies of the videos (proxies) can stand for them.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub enum Copies {
    /// Only the originals: export, RAM preview, a picture at rest.
    #[default]
    Never,
    /// Those with enough pixels for the quality, and those of the clips that go through their media faster
    /// than it can be decoded ([`TOO_FAST`]): playback.
    Enough,
    /// Any of them: the cursor on the move.
    Any,
}

/// What it takes to read the sources of a frame ([`reading`]).
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub struct Reading {
    /// An original is not at hand: a decoder must go and find it.
    pub slow: bool,
    /// A copy stands for one of them.
    pub copied: bool,
}

/// Render quality: full for export, reduced for preview.
#[derive(Copy, Clone, Debug, PartialEq)]
pub struct Quality {
    /// Resolution relative to the project's (1 = full, 0.5 = half, 2 = twice…).
    pub scale: f32,
    /// The sources are read as finely as the result needs, whatever the scale; otherwise a scale
    /// under 1 reduces them first, which is faster but softens a clip that is zoomed in.
    pub whole: bool,
    pub motion_blur: bool,
        /// Color grades applied (otherwise: only the interpretation of the sources).
    pub grades: bool,
        /// Before / after comparison: to the left of this fraction of the width, the picture without
        /// grading.
    pub compare: Option<f32>,
        /// Mask of a correction layer shown in place of the result (Color panel).
    pub mask_view: Option<(GradeSlot, MaskView)>,
    pub copies: Copies,
    /// Over nothing instead of black: what no clip hides is transparent.
    pub clear: bool,
}

/// Where a color grade sits.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum GradeSlot {
    Event(Id),
    Track(Id),
    Output,
}

impl Quality {
    pub const FULL: Quality = Quality { scale: 1.0, whole: true, motion_blur: true, grades: true, compare: None, mask_view: None, copies: Copies::Never, clear: false };

        /// Preview: reduced resolution, no motion blur.
    pub fn preview(scale: f32) -> Quality {
        Quality { scale: scale.clamp(0.05, 1.0), whole: false, motion_blur: false, grades: true, compare: None, mask_view: None, copies: Copies::Never, clear: false }
    }
}

/// Render graph of a frame: what remains to be computed once the sources are read.
pub enum Node {
        /// Ready-made frame (decoded source, velocity and resampling applied).
    Image(Frame),
    /// Decoded source, still as its file keeps it: the engine turns it into RGB.
    Planes(Planes),
    /// A frame of a single color (transparent: the "nothing" of a transition from or to black).
    Fill { width: u32, height: u32, color: Rgba },
        /// Area-average reduction (reduced-resolution preview).
    Downscale { input: Box<Node>, width: u32, height: u32 },
        /// Color grade; `view`: the mask of a layer shown in place of the result.
    Grade { input: Box<Node>, op: Box<GradeOp>, view: Option<MaskView> },
        /// A video effect.
    /// `mix`: how much of the effect's result is kept (0 to 1, see `fx::MIX`); `mask`: where
    /// (the whole frame without one).
    Fx { input: Box<Node>, fx: Arc<dyn VideoFx>, params: ParamValues, ctx: FxContext, mix: f32, mask: Option<MaskOp> },
        /// Stabilization: each pixel reads its input at `inverse` of its position (frame heights
    /// from the center).
    Stabilize { input: Box<Node>, inverse: Motion },
        /// Pan/Crop: the source's `rect` frame placed in a `width × height` frame.
    /// `trail`: where the frame is when the shutter closes, and the positions to average on the way
    /// ([`rveg_video::PanCrop::trail`]); `bars`: what fills the part of the output the source does not reach,
    /// and the frame that covers it all.
    Place { input: Box<Node>, rect: CropRect, trail: Option<(CropRect, u32)>, bars: Option<(Bars, CropRect)>, fit: Fit, width: u32, height: u32 },
    /// A picture laid flat on a surface, in perspective ([`rveg_video::laid`]). `film`: with the picture that surface
    /// is in, when it is behind what passes in front there, or in its light ([`rveg_video::film`]).
    Lay { input: Box<Node>, laid: Laid, film: Option<(Box<Film>, Box<Node>)>, width: u32, height: u32 },
        /// Transition from `a` to `b` (crossfade without a plug-in).
    Transition { a: Box<Node>, b: Box<Node>, fx: Option<Arc<dyn TransitionFx>>, params: ParamValues, progress: f32, ctx: FxContext },
        /// The frame `progress` of the way from `a` to `b`, two neighboring frames of a clip
        /// resampled with the optical flow ([`rveg_video::transition::interpolate`]); the flow
        /// between them is kept under `key` ([`cached_flow`]).
    /// `ai`: made by the AI engine, if it can ([`crate::between`]).
    Between { a: Box<Node>, b: Box<Node>, progress: f32, key: FlowKey, ai: bool },
    /// Motion blur between two neighboring frames ([`rveg_video::exposure`]): what is seen of the
    /// way from `a` to `b` while the shutter is open, in linear light. Without a `key`, the flow is
    /// kept under what the two pictures look like. `grade`: applied to both once the flow is
    /// known, so that it is light that adds up, whatever the camera's curve.
    Expose { a: Box<Node>, b: Box<Node>, exposure: Exposure, key: Option<FlowKey>, grade: Option<(Box<GradeOp>, Option<MaskView>)> },
        /// Opacity (fade-in and fade-out).
    Gain { input: Box<Node>, gain: f32 },
    /// An event mixed with what lies beneath its track (the layers below it in the stack) by
    /// a blend mode, as a layer to lay normally ([`rveg_video::blend::layer_pixel`]).
    Blend { input: Box<Node>, mode: BlendMode },
    /// A track shown only where its matte says: the matte's alpha or brightness (`luma`),
    /// `invert`ed if asked.
    Matte { input: Box<Node>, matte: Box<Node>, luma: bool, invert: bool },
    /// The picture beneath the layer (the tracks below), `width × height`: the source of an
    /// adjustment clip. Transparent outside a stack.
    Backdrop { width: u32, height: u32 },
    /// A picture (the first, weight 1) and its echoes at other instants, combined
    /// ([`rveg_video::time::echo`]).
    Echo { layers: Vec<(Node, f32)>, mode: EchoMode },
    /// A video wall painted screen by screen, each with its own picture (the first screen
    /// first, [`rveg_video::transform::Wall::paint`]).
    Wall { layers: Vec<Node>, wall: rveg_video::transform::Wall },
    /// A picture repaired with the frames around it ([`rveg_video::repair::repair`]).
    Repair { now: Box<Node>, others: Vec<Node>, repair: rveg_video::repair::Repair },
    /// `before` toward `after` by `mix`, within `mask` if there is one: the mix and the mask of
    /// an effect of time.
    Mixed { before: Box<Node>, after: Box<Node>, mix: f32, mask: Option<MaskOp> },
        /// Tracks composited from lowest to highest, (frame, opacity, mode), then laid over black,
    /// unless it is `clear`: a timeline inside another one, transparent where nothing is on it.
    /// Each layer can read the picture of those beneath it (blend modes, light wrap).
    Stack { width: u32, height: u32, layers: Vec<(Node, f32, BlendMode)>, clear: bool },
        /// Before / after: the columns to the left of `x` come from `before`.
    Split { before: Box<Node>, after: Box<Node>, x: u32 },
    /// Average of several times, in linear light (motion blur).
    Average(Vec<Node>),
}

impl From<Picture> for Node {
    fn from(p: Picture) -> Node {
        match p {
            Picture::Rgb(frame) => Node::Image(frame),
            Picture::Yuv(planes) => Node::Planes(planes),
        }
    }
}

impl Node {
    fn boxed(self) -> Box<Node> {
        Box::new(self)
    }

    /// Memory taken by the pictures of the graph (bytes): each counts once, and not at all when it is
    /// kept elsewhere anyway, as a photo is.
    pub fn weight(&self) -> usize {
        // Where it is, how many hold it beside the graph, its size.
        let mut pictures: Vec<(usize, usize, usize)> = Vec::new();
        self.each(&mut |node| {
            let (at, holders, bytes) = match node {
                Node::Image(f) => (f.shared().0, f.shared().1, std::mem::size_of_val(f.pixels())),
                // Those of a decoder leave its memory at any time.
                Node::Planes(p) => (Arc::as_ptr(p.data()) as usize, 1, p.data().len()),
                _ => return,
            };
            match pictures.iter_mut().find(|p| p.0 == at) {
                Some(p) => p.1 = p.1.saturating_sub(1),
                None => pictures.push((at, holders.saturating_sub(1), bytes)),
            }
        });
        pictures.iter().filter(|p| p.1 == 0).map(|p| p.2).sum()
    }

    /// Memory it takes to compute the graph on the processor, beside its sources (bytes): a few pictures as large as
    /// the largest one, where the effects work.
    pub fn working(&self) -> usize {
        let mut largest = 0;
        self.each(&mut |node| {
            let (w, h) = match node {
                Node::Image(f) => f.size(),
                Node::Planes(p) => p.size(),
                Node::Fill { width, height, .. } | Node::Downscale { width, height, .. } | Node::Place { width, height, .. } | Node::Lay { width, height, .. } | Node::Backdrop { width, height } | Node::Stack { width, height, .. } => (*width, *height),
                _ => return,
            };
            largest = largest.max(w as usize * h as usize);
        });
        5 * largest * std::mem::size_of::<Rgba>()
    }

    /// Calls `f` on every node.
    fn each(&self, f: &mut dyn FnMut(&Node)) {
        f(self);
        match self {
            Node::Image(_) | Node::Planes(_) | Node::Fill { .. } | Node::Backdrop { .. } => {}
            Node::Downscale { input, .. }
            | Node::Grade { input, .. }
            | Node::Fx { input, .. }
            | Node::Stabilize { input, .. }
            | Node::Place { input, .. }
            | Node::Gain { input, .. }
            | Node::Blend { input, .. } => input.each(f),
            Node::Lay { input, film, .. } => [input].into_iter().chain(film.iter().map(|f| &f.1)).for_each(|n| n.each(f)),
            Node::Transition { a, b, .. } | Node::Between { a, b, .. } | Node::Expose { a, b, .. } => [a, b].into_iter().for_each(|n| n.each(f)),
            Node::Matte { input: a, matte: b, .. } | Node::Mixed { before: a, after: b, .. } | Node::Split { before: a, after: b, .. } => [a, b].into_iter().for_each(|n| n.each(f)),
            Node::Echo { layers, .. } => layers.iter().for_each(|l| l.0.each(f)),
            Node::Stack { layers, .. } => layers.iter().for_each(|l| l.0.each(f)),
            Node::Wall { layers: nodes, .. } | Node::Average(nodes) => nodes.iter().for_each(|n| n.each(f)),
            Node::Repair { now, others, .. } => {
                now.each(f);
                others.iter().for_each(|n| n.each(f));
            }
        }
    }
}

/// Color grade ready to apply (LUT read from disk; if missing or unreadable, it is ignored).
pub fn grade_op(rt: &Runtime, g: &Grade, t: Time, detected: ColorSpace, hdr: Option<&Hdr>) -> GradeOp {
    GradeOp::new(g, t, detected, grade_lut(rt, g)).for_output(hdr)
}

fn grade_lut(rt: &Runtime, g: &Grade) -> Option<std::sync::Arc<Lut>> {
    g.lut.as_ref().and_then(|l| rveg_video::color::load_cube(&rt.resolve(std::path::Path::new(&l.path))).ok())
}

/// Local time of an event for project time `t`, brought back inside the event.
fn local_in(e: &VideoEvent, t: Time) -> Time {
    (t - e.start).max(Time::ZERO).min((e.length - Time(1)).max(Time::ZERO))
}

/// Source frame of an event at project time `t` (before grading, effects and Pan/Crop),
/// reduced so its longest side doesn't exceed `max`, and the color space detected in
/// its file. For the analyses: one of its own frames, even where the render makes one.
pub fn event_source(rt: &Runtime, e: &VideoEvent, t: Time, max: u32) -> (Frame, ColorSpace) {
    let src = rt.shown(e);
    let local = local_in(e, t);
    let frame = reduce(&source_frame(src.as_ref(), e, local, max), max);
    let frame = match stabilization(src.as_ref(), e, local, whole_frame(e.resample)) {
        Some(inverse) => rveg_video::stabilize::warp(&frame, &inverse),
        None => frame,
    };
    (frame, src.color_space())
}

/// The stabilization of an event at local time `local`: where each pixel of its source frame
/// reads (`None`: not stabilized). `whole`: see [`Cadence::whole`].
pub(crate) fn stabilization(src: &dyn VideoSource, e: &VideoEvent, local: Time, whole: Option<f64>) -> Option<Motion> {
    let s = e.stabilize.as_ref().filter(|s| s.active())?;
    let pos = source_position(src, e, local);
    s.inverse_at(whole.filter(|_| !src.is_continuous()).map_or(pos, |k| clamp_index(src, e, (pos + k).floor() as i64) as f64))
}

/// What to add to a position in the source before its integer part, for the frame that stands for
/// it: the one that covers the instant, or the nearest one. `None`: both neighbors, blended.
fn whole_frame(resample: Resample) -> Option<f64> {
    match resample {
        Resample::Nearest => Some(1e-6),
        // A little more than half: halfway between two frames, always the same one.
        Resample::OpticalFlow | Resample::Ai => Some(0.5 + 1e-6),
        Resample::Blend => None,
    }
}

/// Is the clip `e`, or a video on the timeline it shows, slowed down somewhere until it has too few
/// frames of its own for an output that shows `needed` a second?
pub fn repeats_frames(rt: &Runtime, e: &VideoEvent, needed: f64) -> bool {
    fn within(rt: &Runtime, e: &VideoEvent, needed: f64, outer: f64) -> bool {
        let Some(speed) = e.slowest().map(|s| s * outer) else { return false };
        if let Some(nested) = rt.nested(e.media) {
            return nested.project().video_tracks.iter().flat_map(|t| t.on()).any(|x| within(nested.rt(), x, needed, speed));
        }
        let src = rt.shown(e);
        let fps = src.frame_rate().fps();
        // At its own speed, a media that has fewer than the output is not slow motion.
        !src.is_still() && !src.is_continuous() && lacks_frames(speed, fps, needed.min(fps))
    }
    within(rt, e, needed, 1.0)
}

/// How fast the output goes through a timeline: what says whether the clips on it have enough
/// frames of their own, or whether some are to be made.
#[derive(Copy, Clone, Debug)]
pub(crate) struct Cadence {
    /// Frames shown for each second of the timeline: those of the project, more of them inside a
    /// slowed-down clip.
    needed: f64,
    /// The clip this timeline is in asks for the frames that are missing, made this way.
    made: Option<Resample>,
}

impl Cadence {
    pub(crate) fn of(project: &Project) -> Cadence {
        Cadence { needed: project.settings.frame_rate.fps(), made: None }
    }

    /// The pace of what is on the timeline the clip `e` shows, at local time `local`.
    fn within(self, e: &VideoEvent, local: Time) -> Cadence {
        // Standing still, no frame follows: it is as if they were all needed.
        Cadence { needed: self.needed / e.speed(local).abs().max(1e-6), made: Some(self.mode(e)).filter(|m| m.makes_frames()) }
    }

    /// How the clip `e` is resampled, by its own setting or by that of the clip its timeline is in.
    fn mode(self, e: &VideoEvent) -> Resample {
        self.made.filter(|_| e.resample == Resample::Nearest).unwrap_or(e.resample)
    }

    /// [`whole_frame`] of the clip `e` at local time `local`. `None` too where it has too few of them
    /// and the missing ones are made.
    pub(crate) fn whole(self, src: &dyn VideoSource, e: &VideoEvent, local: Time) -> Option<f64> {
        let mode = self.mode(e);
        let made = mode.makes_frames() && lacks_frames(e.speed(local), src.frame_rate().fps(), self.needed);
        whole_frame(mode).filter(|_| !made)
    }
}

/// The source frames an event shows (first, last), for the analysis of its stabilization.
pub(crate) fn source_span(src: &dyn VideoSource, e: &VideoEvent, rate: rveg_core::FrameRate) -> Option<(i64, i64)> {
    let (first, last) = crate::track::event_frames(e, rate)?;
    let (mut lo, mut hi) = (i64::MAX, i64::MIN);
    for f in first..=last {
        let pos = source_position(src, e, (rate.time_of_frame(f) - e.start).max(Time::ZERO));
        for i in [pos.floor() as i64, pos.ceil() as i64] {
            let i = clamp_index(src, e, i);
            (lo, hi) = (lo.min(i), hi.max(i));
        }
    }
    (lo <= hi).then_some((lo, hi))
}

/// Frame of an event with its color grade (layers included), without effects or Pan/Crop: the
/// reference for matching to that shot. `hdr`: the project's HDR output.
pub fn event_graded(rt: &Runtime, e: &VideoEvent, t: Time, max: u32, hdr: Option<&Hdr>) -> Frame {
    let (mut frame, detected) = event_source(rt, e, t, max);
    let local = local_in(e, t);
    match e.grade.as_ref().filter(|g| g.enabled) {
        Some(g) => grade_op(rt, g, local, detected, hdr).apply(&mut frame),
        None if detected != ColorSpace::Rec709 => grade_op(rt, &Grade::default(), local, detected, hdr).apply(&mut frame),
        None => {}
    }
    frame
}

/// Matches an event to reference statistics, measured at project time `t`:
/// the wheels and saturation to set at the returned local time. A disabled grade is
/// counted as active (matching re-enables it).
pub fn match_event(rt: &Runtime, e: &VideoEvent, t: Time, target: &ColorStats) -> Option<(Time, Matched)> {
    let (source, detected) = event_source(rt, e, t, SAMPLE);
    let grade = e.grade.clone().unwrap_or_default();
    let local = local_in(e, t);
    match_shot(&grade, local, detected, grade_lut(rt, &grade), &source, target).map(|m| (local, m))
}

/// Size of the rendered frame for a given quality.
pub fn output_size(s: &ProjectSettings, q: Quality) -> (u32, u32) {
    if q.scale == 1.0 {
        return (s.width, s.height);
    }
    (((s.width as f32 * q.scale).round() as u32).max(2), ((s.height as f32 * q.scale).round() as u32).max(2))
}

struct Ctx<'a> {
    project: &'a Project,
    rt: &'a Runtime,
    width: u32,
    height: u32,
    scale: f32,
    whole: bool,
    grades: bool,
    mask_view: Option<(GradeSlot, MaskView)>,
    /// The project's motion blur: what moves leaves a trail until the next instant averaged. That
    /// of a moving frame is then over it, instead of its own shutter's.
    shutter: Option<Shutter>,
    copies: Copies,
    /// Size of the copy of each media, looked up once: a proxy that arrives meanwhile would change
    /// the size of a clip in the middle of a frame.
    sizes: RefCell<HashMap<Id, Option<(u32, u32)>>>,
    /// The sources are not read: only what it would take is noted.
    reading: Option<&'a Cell<Reading>>,
    /// The range of the output, for the timelines inside it too.
    hdr: Option<&'a Hdr>,
    /// A timeline inside another one: transparent where nothing is on it.
    clear: bool,
    /// For a small picture of the timeline: the sources are read apart from the playback.
    thumbnail: bool,
    /// Only one of the cameras of this timeline is seen: which one, among those.
    camera: Option<(Id, &'a [Camera])>,
    cadence: Cadence,
    /// A clip by itself: what is beneath it in the project is not there.
    apart: bool,
}

/// Pixels to decode for each second of playback beyond which the originals do not follow: a 4K clip at
/// 60 frames per second at normal speed is below, a clip at 600 frames per second is above as soon as it
/// goes faster than a third of its speed.
const TOO_FAST: f64 = 6e8;

/// Pixels of the media the clip `e` goes through for each second of playback, where it is the fastest: all
/// its pictures are decoded, those that are not shown too.
fn pixels_per_second(e: &VideoEvent, src: &dyn VideoSource) -> f64 {
    let fastest = e.velocity.as_ref().map_or(1.0, |v| v.keys().iter().fold(0.0, |most: f64, k| most.max(k.value.abs())));
    let (w, h) = src.size();
    f64::from(w) * f64::from(h) * src.frame_rate().fps() * e.playback_rate.abs() * fastest
}

impl<'a> Ctx<'a> {
    fn new(project: &'a Project, rt: &'a Runtime, q: Quality) -> Ctx<'a> {
        let (width, height) = output_size(&project.settings, q);
        Ctx { project, rt, width, height, scale: q.scale, whole: q.whole, grades: q.grades, mask_view: None, shutter: None, copies: q.copies, sizes: RefCell::default(), reading: None, hdr: project.settings.hdr.as_ref(), clear: q.clear, thumbnail: false, camera: None, cadence: Cadence::of(project), apart: false }
    }

    /// The size an event is read at from the copy of its media, if one can stand for it: `exact` is
    /// the size of the original at this quality.
    fn copy_size(&self, e: &VideoEvent, src: &dyn VideoSource, exact: (u32, u32)) -> Option<(u32, u32)> {
        if self.copies == Copies::Never {
            return None;
        }
        let (w, h) = (*self.sizes.borrow_mut().entry(e.media).or_insert_with(|| src.copy_size()))?;
        if w >= exact.0 {
            return Some(exact);
        }
        // Smaller than the original at this quality: enough if the frame shows no more pixels, at
        // the closest of its Pan/Crop (the same for the whole clip, so that it does not change size
        // on the way).
        let s = &self.project.settings;
        let (sw, sh) = src.size();
        let shown = match &e.pan_crop {
            Some(pc) => pc.frame.keys().iter().map(|k| k.value.width).fold(f64::INFINITY, f64::min),
            None => CropRect::fit(sw, sh, s.width as f64 / s.height as f64).width,
        };
        let needed = f64::from(sw) * f64::from(self.width) / shown.max(1.0);
        (self.copies == Copies::Any || f64::from(w) >= needed * 0.99 || pixels_per_second(e, src) > TOO_FAST).then_some((w, h))
    }

    /// The size the original is read at, at full quality: native, or the whole fraction of it that
    /// still has a pixel for each one shown, at the closest of the Pan/Crop. A 4K clip in a Full HD
    /// project is then read four times lighter, for the same picture: the framing averages those
    /// pixels anyway. Effects that work on the source itself, with sizes in its pixels, get it whole.
    fn read_size(&self, e: &VideoEvent, src: &dyn VideoSource) -> (u32, u32) {
        let (sw, sh) = src.size();
        if e.fx[..framed_from(self.rt, &e.fx)].iter().any(|r| r.enabled) {
            return (sw, sh);
        }
        let s = &self.project.settings;
        // Pixels of the output per pixel of the source.
        let scale = |r: &CropRect, fit: Fit| fit.scales(r, f64::from(self.width), f64::from(self.height));
        let (kx, ky) = match &e.pan_crop {
            Some(pc) => pc.frame.keys().iter().map(|k| scale(&k.value, pc.fit())).fold((0.0, 0.0), |a: (f64, f64), b| (a.0.max(b.0.abs()), a.1.max(b.1.abs()))),
            None => scale(&CropRect::fit(sw, sh, s.width as f64 / s.height as f64), Fit::KEEP),
        };
        // A clip that grows with what it is attached to, at its full size. On a surface, at that of the surface.
        let (kx, ky) = match e.attach.as_ref() {
            Some(a) if a.lay.is_some() => match self.on_surface(e, a) {
                Some([gx, gy]) => (kx * gx, ky * gy),
                None => return (sw, sh),
            },
            Some(a) if a.size => return (sw, sh),
            _ => (kx, ky),
        };
        // A hair less: a source framed from edge to edge falls a rounding away.
        let needed = |source: u32, k: f64| (f64::from(source) * k * 0.999).ceil() as u32;
        src.read_size((needed(sw, kx), needed(sh, ky)))
    }

    /// How many times larger than in its own frame clip `e` is on its surface, across and down, where the surface is
    /// the closest: the same for the whole clip, so that its picture does not change size on the way. `None`: it
    /// is not known.
    fn on_surface(&self, e: &VideoEvent, a: &rveg_core::Attach) -> Option<[f64; 2]> {
        /// The near side of a surface in perspective is larger than its edges say.
        const NEAR: f64 = 1.5;
        let shown = self.scene().shown_by(a.media, Space::Whole(e), e.start)?;
        let still = |x: &VideoEvent| x.attach.is_none() && x.pan_crop.as_ref().is_none_or(|pc| pc.follow.is_none());
        let now = self.scene().laid(e, e.start).filter(|_| still(shown))?;
        let s = &self.project.settings;
        let (sw, sh) = self.rt.shown(shown).size();
        // Pixels of the output for a height of the picture the surface is in.
        let scale = |r: &CropRect, fit: Fit| { let (x, y) = fit.scales(r, f64::from(self.width), f64::from(self.height)); x.abs().max(y.abs()) * f64::from(sh) };
        let scale = match &shown.pan_crop {
            Some(pc) => pc.frame.keys().iter().map(|k| scale(&k.value, pc.fit())).fold(0.0, f64::max),
            None => scale(&CropRect::fit(sw, sh, s.width as f64 / s.height as f64), Fit::KEEP),
        };
        let surface = self.project.media_item(a.media)?.crosses.iter().find(|c| c.id == a.cross)?.surface.as_ref()?;
        let [across, down] = surface.largest().map(|v| v * scale * NEAR / f64::from(self.height));
        Some([across / now.own.0[0].abs(), down / now.own.0[4].abs()])
    }

    /// How many times larger than in its own frame a clip that is drawn, a title, is made for the surface it is on: as sharp
    /// there as anywhere.
    fn grown(&self, e: &VideoEvent, src: &dyn VideoSource) -> f32 {
        /// Most pixels it is made of: those of a 4K picture, for a whole output.
        const MOST: f64 = 3840.0 * 2160.0;
        let Some(a) = e.attach.as_ref().filter(|a| a.lay.is_some()) else { return 1.0 };
        let Some([kx, ky]) = self.on_surface(e, a) else { return 1.0 };
        let (w, h) = src.size();
        // By tenths: a hair larger is no other picture.
        let wanted = (kx.max(ky).min((MOST / (f64::from(w) * f64::from(h)).max(1.0)).sqrt()) * 10.0).ceil() / 10.0;
        if wanted.is_finite() { wanted.max(1.0) as f32 } else { 1.0 }
    }

    /// The size the original of `e` is read at, at the instant `local` of the clip: the largest one that the clips
    /// showing the same picture of it now want ([`Ctx::read_size`]), so that it is decoded once. A video in its own
    /// blurred background, for one.
    fn shared_size(&self, e: &VideoEvent, local: Time, src: &dyn VideoSource) -> (u32, u32) {
        let (t, own) = (e.start + local, self.read_size(e, src));
        if own == src.size() {
            return own;
        }
        let together = |o: &&VideoEvent| o.media == e.media && o.id != e.id && o.start <= t && t < o.end();
        let same = |o: &&VideoEvent| (source_position(src, o, t - o.start) - source_position(src, e, local)).abs() < 1.0;
        // Only those that count in the picture, or its print ([`crate::frame_prints`]) would not say it changes.
        let others = self.project.video_tracks.iter().flat_map(|t| t.on().filter(together).map(move |o| (t, o))).filter(|(t, o)| same(o) && counts(self.project, t));
        others.map(|(_, o)| self.read_size(o, src)).fold(own, |a, b| if b.0 > a.0 { b } else { a })
    }

    /// Where what is attached to a cross goes, at this instant of the shutter.
    fn scene(&self) -> Scene<'a> {
        Scene { project: self.project, rt: self.rt, shutter: self.shutter, cadence: self.cadence }
    }

    /// The operations of color grade `g` at `local`, for its owner (`t` in the project), its windows
    /// where what they are attached to brings them.
    fn grade(&self, g: &Grade, space: Space, t: Time, local: Time, detected: ColorSpace) -> GradeOp {
        let placed = self.scene().grade(g, space, t);
        grade_op(self.rt, placed.as_ref().unwrap_or(g), local, detected, self.hdr)
    }

        /// Mask view requested for this color grade.
    fn view(&self, slot: GradeSlot) -> Option<MaskView> {
        self.mask_view.filter(|(s, _)| *s == slot).map(|(_, v)| v)
    }

    fn fx(&self, time: Time, scale: f32) -> FxContext {
        FxContext { time, scale, frame_rate: self.project.settings.frame_rate, length: None }
    }

        /// Adds an effect chain (of a track, or of the output); disabled or unknown effects, and
        /// those mixed at 0 %, are ignored.
    fn chain(&self, chain: &[PluginRef], space: Space, mut node: Node, ctx: FxContext) -> Node {
        for r in chain.iter().filter(|r| r.enabled) {
            let Some(fx) = self.rt.registry.video_fx(&r.plugin) else { continue };
            let (params, mix) = self.settings(fx.info(), r, space, ctx.time, ctx.time);
            if mix > 0.0 {
                node = Node::Fx { input: node.boxed(), fx: fx.clone(), params, ctx, mix, mask: self.mask(r, space, ctx.time, ctx.time) };
            }
        }
        node
    }

    /// The settings of effect `r` at project time `t` (`local`, for its owner) and its mix, once its
    /// points are where what they are attached to brings them.
    fn settings(&self, info: &PluginInfo, r: &PluginRef, space: Space, t: Time, local: Time) -> (ParamValues, f32) {
        let mix = rveg_video::fx::mix_at(&r.params, local);
        let (params, shows) = self.scene().params(info, r, space, t, local).map_or((None, 1.0), |(params, shows)| (Some(params), shows));
        (held(info.params, params.as_ref().unwrap_or(&r.params), local).into_owned(), mix * shows)
    }

    fn mask(&self, r: &PluginRef, space: Space, t: Time, local: Time) -> Option<MaskOp> {
        let placed = self.scene().windows(&r.mask, space, t);
        MaskOp::new(placed.as_ref().unwrap_or(&r.mask), local)
    }
}

/// Adds a color grade, if it changes anything in the picture.
fn graded(node: Node, op: GradeOp, view: Option<MaskView>) -> Node {
    if op.changes(view) { Node::Grade { input: node.boxed(), op: Box::new(op), view } } else { node }
}

/// Renders frame number `index` of the project.
pub fn render_frame(project: &Project, rt: &Runtime, index: i64, q: Quality) -> Frame {
    run(plan_frame(project, rt, index, q))
}

/// Render graph of frame number `index` (motion blur included if the quality asks for it).
pub fn plan_frame(project: &Project, rt: &Runtime, index: i64, q: Quality) -> Node {
    plan_frame_with(project, rt, index, q, None)
}

fn plan_frame_with(project: &Project, rt: &Runtime, index: i64, q: Quality, reading: Option<&Cell<Reading>>) -> Node {
    let s = &project.settings;
    let t = s.frame_rate.time_of_frame(index);
    match s.motion_blur {
        Some(mb) if q.motion_blur && mb.shutter > 0.0 => {
            let open = s.frame_rate.frame_duration().scale(mb.shutter as f64);
            let n = instants(project, rt, t, open, output_size(s, q));
            let gap = open.scale(1.0 / n as f64);
            let mut nodes = (0..n).map(|k| {
                let since = open.scale(k as f64 / n as f64);
                plan_instant(project, rt, t + since, q, Some(Shutter { since, gap }), reading)
            });
            match nodes.next() {
                Some(only) if n == 1 => only,
                first => Node::Average(first.into_iter().chain(nodes).collect()),
            }
        }
        _ => plan_instant(project, rt, t, q, None, reading),
    }
}

/// The shutter of the project's motion blur, at one of the instants averaged while it is open.
#[derive(Copy, Clone, Debug)]
pub(crate) struct Shutter {
    /// Time since it opened.
    pub(crate) since: Time,
    /// Time to the next instant (or to its closing): what moves leaves its trail over it.
    gap: Time,
}

/// Most instants averaged for a frame, and those it takes when something moves that leaves no trail
/// of its own.
const INSTANTS: u32 = 16;

/// Instants to average from `t` over the shutter's opening `open`, for a picture of `size`. What a
/// video shows and the moves of a Pan/Crop leave a continuous trail by themselves ([`trail`],
/// [`rveg_video::PanCrop::trail`]): one is enough. More when an effect or a transition moves the
/// picture meanwhile, or when a clip goes through several frames of its media, one for each.
fn instants(project: &Project, rt: &Runtime, t: Time, open: Time, size: (u32, u32)) -> u32 {
    // An effect whose computation is not the same halfway through moves something.
    let moves = |chain: &[PluginRef], space: Space, time: Time, length: Option<Time>| {
        chain.iter().filter(|r| r.enabled).any(|r| {
            let Some(fx) = rt.registry.video_fx(&r.plugin) else { return false };
            let kernel = |since: Time| {
                let time = time + since;
                let scene = Scene { shutter: Some(Shutter { since, gap: open }), ..Scene::new(project, rt) };
                let placed = scene.params(fx.info(), r, space, t + since, time).map(|p| p.0);
                fx.kernel(&Params::new(fx.info().params, &held(fx.info().params, placed.as_ref().unwrap_or(&r.params), time)), &FxContext { time, scale: 1.0, frame_rate: project.settings.frame_rate, length }, size.0, size.1)
            };
            kernel(Time::ZERO) != kernel(open.scale(0.5))
        })
    };
    let transition = |r: Option<&PluginRef>| r.is_some_and(|r| r.enabled && r.plugin != CROSSFADE_ID);
    let solo = project.video_tracks.iter().any(|t| t.solo);
    let mut crossed = 1.0f64;
    let mut moving = moves(&project.video_output_fx, Space::Frame(None), t, Some(project.ends()));
    for (n, track) in project.video_tracks.iter().enumerate().filter(|(_, tr)| tr.plays(solo)) {
        let mut before = false;
        for e in track.on().filter(|e| e.start <= t && t < e.end()) {
            let local = t - e.start;
            let fading = |fade_in: bool| {
                let (fade, into) = if fade_in { (e.fade_in, local) } else { (e.fade_out, e.end() - t) };
                into < fade.length && transition(e.fade_transition(fade_in))
            };
            let framed = framed_from(rt, &e.fx);
            let own = || moves(&e.fx[..framed], Space::Picture(e), local, Some(e.length)) || moves(&e.fx[framed..], Space::Clip(e), local, Some(e.length));
            moving = moving || own() || (before && transition(e.transition.as_ref())) || fading(true) || fading(false);
            before = true;
            if let Some(nested) = rt.nested(e.media) {
                // As many as what is on it asks for.
                let (from, to) = (e.source_seconds(local), e.source_seconds((local + open).min(e.length)));
                let settings = &nested.project().settings;
                let inside = instants(nested.project(), nested.rt(), Time::from_seconds(from.min(to)), Time::from_seconds((to - from).abs()), (settings.width, settings.height));
                crossed = crossed.max(f64::from(inside));
            } else if let Some((_, _, rate)) = rt.video_format(e.media).filter(|_| !rt.is_still(e.media)) {
                crossed = crossed.max((e.source_seconds((local + open).min(e.length)) - e.source_seconds(local)).abs() * rate.fps());
            }
        }
        moving = moving || (before && moves(&track.fx, Space::Frame(Some(n)), t, None));
    }
    // A hair less: a whole number of frames falls a rounding away.
    if moving { INSTANTS } else { ((crossed - 1e-3).ceil() as u32).clamp(1, INSTANTS) }
}

/// Renders several frames in parallel (one per core), in the requested order.
pub fn render_frames(project: &Project, rt: &Runtime, indices: &[i64], q: Quality) -> Vec<Frame> {
    render_frames_with(indices, |index| render_frame(project, rt, index, q))
}

/// Renders several frames in parallel with `render` (CPU engine, GPU…), in order.
pub fn render_frames_with(indices: &[i64], render: impl Fn(i64) -> Frame + Sync) -> Vec<Frame> {
    let threads = std::thread::available_parallelism().map_or(4, |n| n.get()).min(indices.len().max(1));
    let next = AtomicUsize::new(0);
    let results: Mutex<Vec<Option<Frame>>> = Mutex::new(vec![None; indices.len()]);
    std::thread::scope(|scope| {
        for _ in 0..threads {
            scope.spawn(|| {
                loop {
                    let i = next.fetch_add(1, Ordering::Relaxed);
                    let Some(&index) = indices.get(i) else { break };
                    let frame = render(index);
                    results.lock().expect("poisoned lock")[i] = Some(frame);
                }
            });
        }
    });
    results.into_inner().expect("poisoned lock").into_iter().map(|f| f.expect("rendered frame")).collect()
}

/// What it takes to read the sources of frame number `index`, without reading them: whether an
/// original must be looked for (a jump in a file), and whether a copy would stand for one.
pub fn reading(project: &Project, rt: &Runtime, index: i64, q: Quality) -> Reading {
    let found = Cell::new(Reading::default());
    drop(plan_frame_with(project, rt, index, q, Some(&found)));
    found.get()
}

/// Renders the timeline at exact time `t` (no motion blur).
pub fn render_at(project: &Project, rt: &Runtime, t: Time, q: Quality) -> Frame {
    run(plan_at(project, rt, t, q))
}

/// One video event alone at project time `t`, as a transition receives it: its source, grade,
/// effects and Pan/Crop, in the project frame (the transitions library plays every transition on
/// the two clips of a cut). An adjustment clip changes the tracks beneath its own.
pub fn render_event(project: &Project, rt: &Runtime, e: &VideoEvent, t: Time, q: Quality) -> Frame {
    let c = Ctx { apart: true, ..Ctx::new(project, rt, q) };
    let below = project.is_adjustment(e.media).then(|| run(plan_stack(&c, tracks_beneath(project, e.id), t)));
    run_in(plan_event(&c, e, t), below.as_ref())
}

/// What lies beneath event `id` at project time `t`: the tracks below its own, composited over
/// black (the picture an adjustment clip starts from).
pub fn render_beneath(project: &Project, rt: &Runtime, id: Id, t: Time, q: Quality) -> Frame {
    let c = Ctx::new(project, rt, q);
    run(plan_stack(&c, tracks_beneath(project, id), t))
}

/// The video tracks below the one holding event `id` (all of them if none holds it).
fn tracks_beneath(project: &Project, id: Id) -> &[VideoTrack] {
    let tracks = &project.video_tracks;
    let own = tracks.iter().position(|tr| tr.events.iter().any(|e| e.id == id));
    &tracks[own.map_or(0, |i| i + 1)..]
}

/// Render graph of the timeline at exact time `t` (without the project's motion blur).
pub fn plan_at(project: &Project, rt: &Runtime, t: Time, q: Quality) -> Node {
    plan_instant(project, rt, t, q, None, None)
}

/// [`plan_at`], for one of the instants of the project's motion blur (`shutter`).
fn plan_instant(project: &Project, rt: &Runtime, t: Time, q: Quality, shutter: Option<Shutter>, reading: Option<&Cell<Reading>>) -> Node {
    if let Some(split) = q.compare {
        let after = plan_instant(project, rt, t, Quality { compare: None, ..q }, shutter, reading);
        let before = plan_instant(project, rt, t, Quality { compare: None, grades: false, ..q }, shutter, reading);
        let (w, _) = output_size(&project.settings, q);
        let x = (split.clamp(0.0, 1.0) * w as f32).round() as u32;
        return Node::Split { before: before.boxed(), after: after.boxed(), x };
    }
    let c = Ctx { mask_view: q.mask_view.filter(|_| q.grades), shutter, reading, ..Ctx::new(project, rt, q) };
    plan_whole(&c, t)
}

/// The tracks of the project, then its output.
fn plan_whole(c: &Ctx, t: Time) -> Node {
    let project = c.project;
    let mut out = plan_stack(c, &project.video_tracks, t);
    if let Some(g) = project.video_output_grade.as_ref().filter(|g| g.enabled && c.grades) {
        out = graded(out, c.grade(g, Space::Frame(None), t, t, ColorSpace::Rec709), c.view(GradeSlot::Output));
    }
    // The output's exit animation ends with the project.
    c.chain(&project.video_output_fx, Space::Frame(None), out, FxContext { length: Some(project.ends()), ..c.fx(t, c.scale) })
}

/// What a timeline inside another one shows at its time `t`, in a picture of `size`, for one of the
/// clips of `c`; `camera`: from that one only.
fn plan_nested(c: &Ctx, nested: &Nested, camera: Option<Id>, t: Time, size: (u32, u32), shutter: Option<Shutter>, cadence: Cadence) -> Node {
    let project = nested.project();
    let scale = size.0 as f32 / project.settings.width.max(1) as f32;
    let inside = Ctx { project, rt: nested.rt(), width: size.0, height: size.1, scale, mask_view: None, shutter, sizes: RefCell::default(), clear: true, camera: nested.camera(camera).map(|id| (id, nested.cameras())), cadence, apart: false, ..*c };
    plan_whole(&inside, t)
}

/// The picture of a timeline by itself, on the CPU: for what reads the media of a clip one frame
/// after another (thumbnails, tracking, colors…).
pub(crate) fn picture_of(nested: &Nested, camera: Option<Id>, t: Time, size: (u32, u32), copies: Copies, thumbnail: bool) -> Frame {
    let q = Quality { copies, ..Quality::preview(1.0) };
    let c = Ctx { thumbnail, ..Ctx::new(nested.project(), nested.rt(), q) };
    run(plan_nested(&c, nested, camera, t, size, None, c.cadence))
}

/// Whether what a timeline shows at time `t` can be read in no time.
pub(crate) fn is_at_hand(nested: &Nested, camera: Option<Id>, t: Time, size: (u32, u32)) -> bool {
    let found = Cell::new(Reading::default());
    let c = Ctx { reading: Some(&found), ..Ctx::new(nested.project(), nested.rt(), Quality::preview(1.0)) };
    drop(plan_nested(&c, nested, camera, t, size, None, c.cadence));
    !found.get().slow
}

/// `tracks` composited at time `t`, from the bottom one to the top one, over black.
fn plan_stack(c: &Ctx, tracks: &[VideoTrack], t: Time) -> Node {
    let (project, width, height) = (c.project, c.width, c.height);
    let mut layers = Vec::new();
    // A track that is another's matte is not shown.
    let solo = project.video_tracks.iter().any(|t| t.solo);
    let seen = |t: &VideoTrack| c.camera.map_or_else(|| t.plays(solo), |(chosen, cameras)| cameras::shows(cameras, chosen, t));
    for track in tracks.iter().rev().filter(|t| seen(t) && !is_matte(project, t.id)) {
        if let Some(mut layer) = plan_layer(c, track, t) {
            if let Some((m, matte)) = matte_of(project, track) {
                // No picture on the matte track: nothing shows (everything, inverted).
                let node = match plan_layer(c, matte, t) {
                    Some(n) => match matte.opacity.value_at(t).clamp(0.0, 1.0) {
                        o if o < 1.0 => Node::Gain { input: n.boxed(), gain: o },
                        _ => n,
                    },
                    None => Node::Fill { width, height, color: Rgba::TRANSPARENT },
                };
                layer = Node::Matte { input: layer.boxed(), matte: node.boxed(), luma: m.kind == MatteKind::Luma, invert: m.invert };
            }
            let opacity = track.opacity.value_at(t).clamp(0.0, 1.0);
            match layer {
                // A timeline shown as it is, with nothing beneath: its layers are the first ones here.
                Node::Stack { width: w, height: h, layers: inside, clear: true } if layers.is_empty() && opacity >= 1.0 && track.blend == BlendMode::SourceAlpha && (w, h) == (width, height) => layers = inside,
                layer => layers.push((layer, opacity, track.blend)),
            }
        }
    }
    Node::Stack { width, height, layers, clear: c.clear }
}

/// Picture of a track at time `t`, its grade and effects included (`None`: nothing there).
fn plan_layer(c: &Ctx, track: &VideoTrack, t: Time) -> Option<Node> {
    let mut layer = plan_track(c, track, t)?;
    let space = Space::Frame(c.project.video_tracks.iter().position(|x| x.id == track.id));
    if let Some(g) = track.grade.as_ref().filter(|g| g.enabled && c.grades) {
        layer = graded(layer, c.grade(g, space, t, t, ColorSpace::Rec709), c.view(GradeSlot::Track(track.id)));
    }
    Some(c.chain(&track.fx, space, layer, c.fx(t, c.scale)))
}

/// Whether track `id` is the matte of another track (then it is not shown itself).
pub fn is_matte(project: &Project, id: Id) -> bool {
    project.video_tracks.iter().any(|t| t.id != id && t.matte.is_some_and(|m| m.track == id))
}

/// The matte of `track` and its track, if it is in the project and not muted (muting the matte
/// track shows the track whole).
pub fn matte_of<'a>(project: &'a Project, track: &VideoTrack) -> Option<(Matte, &'a VideoTrack)> {
    let m = track.matte.filter(|m| m.track != track.id)?;
    project.video_tracks.iter().find(|t| t.id == m.track && !t.muted).map(|t| (m, t))
}

/// Whether the clips of `track` count in the picture: it is shown, or it is the matte of one that is.
pub(crate) fn counts(project: &Project, track: &VideoTrack) -> bool {
    let solo = project.video_tracks.iter().any(|t| t.solo);
    let shown = |t: &VideoTrack| t.plays(solo) && !is_matte(project, t.id);
    shown(track) || project.video_tracks.iter().any(|t| shown(t) && matte_of(project, t).is_some_and(|(_, m)| m.id == track.id))
}

/// Layer of a track at time `t`: an event, a transition, or nothing.
fn plan_track(c: &Ctx, track: &VideoTrack, t: Time) -> Option<Node> {
    let events = &track.events;
    let active = |e: &&VideoEvent| !e.off && e.start <= t && t < e.end();
    // The most recent event covering `t`, and possibly an older one still active
    // (if more than two overlap during a drag, only the last two count).
    let i = events.iter().rposition(|e| active(&e))?;
    let earlier = events[..i].iter().rposition(|e| active(&e));
    let a = &events[earlier.unwrap_or(i)];
    if let Some(b) = earlier.map(|_| &events[i]) {
        // Overlap: transition from `a` to `b`.
        let (from, to) = (b.start, a.end().min(b.end()));
        let x = ((t - from).seconds() / (to - from).seconds()).clamp(0.0, 1.0);
        let progress = b.transition_progress(x);
        let reg = &c.rt.registry;
        let chosen = b.transition.as_ref().filter(|r| r.enabled);
        let fx = chosen.and_then(|r| reg.transition(&r.plugin)).or_else(|| reg.transition(CROSSFADE_ID)).cloned();
        let params = chosen.map(|r| r.params.clone()).unwrap_or_default();
        let (na, nb) = (plan_event(c, a, t), plan_event(c, b, t));
        return Some(Node::Transition { a: na.boxed(), b: nb.boxed(), fx, params, progress, ctx: c.fx(t - b.start, c.scale) });
    }
    let mut node = plan_event(c, a, t);
    // The event's own fades don't apply on the side of an overlap.
    let overlaps_prev = events[..i].iter().any(|e| !e.off && e.end() > a.start);
    let overlaps_next = events[i + 1..].iter().any(|n| !n.off && n.start < a.end());
    let mut gain = 1.0;
    for (fade_in, free) in [(true, !overlaps_prev), (false, !overlaps_next)] {
        let fade = if fade_in { a.fade_in } else { a.fade_out };
        let into = if fade_in { t - a.start } else { a.end() - t };
        if !free || fade.is_none() || into >= fade.length {
            continue;
        }
        // A transition from nothing (the tracks below, or black) to the event, or back.
        let chosen = a.fade_transition(fade_in).filter(|r| r.enabled);
        match chosen.and_then(|r| c.rt.registry.transition(&r.plugin).map(|fx| (fx.clone(), r.params.clone()))) {
            Some((fx, params)) => {
                let x = into.seconds() / fade.length.seconds();
                let progress = fade.curve.shape(if fade_in { x } else { 1.0 - x }) as f32;
                let nothing = Node::Fill { width: c.width, height: c.height, color: Rgba::TRANSPARENT }.boxed();
                let (from, to) = if fade_in { (nothing, node.boxed()) } else { (node.boxed(), nothing) };
                node = Node::Transition { a: from, b: to, fx: Some(fx), params, progress, ctx: c.fx(t - a.start, c.scale) };
            }
            None if fade_in => gain *= fade.gain_in(into),
            None => gain *= fade.gain_out(into),
        }
    }
    Some(if gain < 1.0 { Node::Gain { input: node.boxed(), gain } } else { node })
}

/// The source frames an event shows at local time `local` (velocity and resampling): one, or
/// two neighbors and how far the instant is from the first. `whole`: see [`Cadence::whole`].
enum Pick {
    One(i64),
    Two(i64, i64, f32),
}

fn pick(src: &dyn VideoSource, e: &VideoEvent, local: Time, whole: Option<f64>) -> Pick {
    let pos = source_position(src, e, local);
    if let Some(k) = whole {
        return Pick::One(clamp_index(src, e, (pos + k).floor() as i64));
    }
    let f0 = pos.floor();
    let w = (pos - f0) as f32;
    let i0 = clamp_index(src, e, f0 as i64);
    let i1 = clamp_index(src, e, f0 as i64 + 1);
    if w < 1e-3 || i0 == i1 {
        Pick::One(i0)
    } else if w > 1.0 - 1e-3 {
        Pick::One(i1)
    } else {
        Pick::Two(i0, i1, w)
    }
}

/// The motion blur of a clip at local time `local`, from this instant of the shutter to the next:
/// two frames of its source, and what is seen of the way between them. `None`: a still, or a clip
/// that stands still.
///
/// Whatever the clip's resampling, the frames between are made along the motion. One that shows
/// whole frames only ([`Cadence::whole`]) keeps its pace: the trail starts from the frame shown.
fn trail(c: &Ctx, src: &dyn VideoSource, e: &VideoEvent, local: Time) -> Option<(i64, i64, Exposure)> {
    let shutter = c.shutter.filter(|_| !src.is_still())?;
    let (now, next) = (source_run(src, e, local), source_run(src, e, local + shutter.gap));
    if (next - now).abs() < 1e-4 {
        return None;
    }
    let opens = (local - shutter.since).max(Time::ZERO);
    let from = c.cadence.whole(src, e, opens).map_or(now, |k| {
        let opening = source_run(src, e, opens);
        (opening + k).floor() + (now - opening)
    });
    let to = from + (next - now);
    // Very fast, the frames are several apart.
    let stride = (next - now).abs().round().max(1.0) as i64;
    let mut first = (from.min(to) + 1e-6).floor() as i64;
    let at = |i: i64| clamp_index(src, e, i);
    // Two frames in the order of the media, as they follow each other there.
    let follow = |i: i64| at(i) < at(i + stride);
    if !follow(first) {
        // The last frame of the media (or of a loop): the motion that led there goes on.
        first -= stride;
        if !follow(first) {
            return None;
        }
    }
    let part = |pos: f64| ((pos - first as f64) / stride as f64) as f32;
    Some((at(first), at(first + stride), Exposure::new(part(from), part(to))))
}

/// The time from `local` to the instant where the source of the clip shows its next frame, or the
/// one before (`forward`), never less than a frame of the project: from there, the picture has moved
/// on whatever the frame rates and the speed.
fn next_picture(c: &Ctx, e: &VideoEvent, local: Time, forward: bool) -> Time {
    /// Slower than that, the source stands still.
    const MOST_FRAMES: f64 = 32.0;
    let sign = if forward { 1.0 } else { -1.0 };
    let frame = c.project.settings.frame_rate.frame_duration();
    let mut frames = 1.0;
    if !c.project.is_adjustment(e.media) && !c.rt.is_still(e.media) {
        let src = c.rt.shown(e);
        let run = |frames: f64| source_run(src.as_ref(), e, local + frame.scale(sign * frames)) - source_run(src.as_ref(), e, local);
        // A hair more than a frame of the source, by successive proportions (its speed may change).
        for _ in 0..4 {
            let done = run(frames).abs();
            if done < 1e-4 {
                break;
            }
            frames = (frames * 1.0005 / done).clamp(1.0, MOST_FRAMES);
        }
    }
    frame.scale(sign * frames)
}

/// The picture `now` of the clip blurred by its motion, around `t`, for `open` of the time from one
/// frame to the next (the **Motion blur** effect): half before and half after, along the optical
/// flow to the picture before and to the one after. At the ends of the clip, all along the only one.
/// `plan`: the picture at another time of the project.
fn exposed(c: &Ctx, e: &VideoEvent, t: Time, open: f32, plan: &dyn Fn(Time) -> Node) -> Option<Node> {
    let frame = c.project.settings.frame_rate.frame_duration();
    // The neighbor, and what half the opening is of the way to it.
    let side = |forward: bool| {
        let step = next_picture(c, e, t - e.start, forward);
        let half = (0.5 * f64::from(open) * frame.seconds() / step.seconds().abs()) as f32;
        let at = t + step;
        (at >= e.start && at < e.end()).then_some((at, half))
    };
    let trail = |a: Time, b: Time, from: f32, to: f32| Node::Expose { a: plan(a).boxed(), b: plan(b).boxed(), exposure: Exposure::new(from, to), key: None, grade: None };
    match (side(false), side(true)) {
        (Some((before, k)), Some((after, l))) => Some(Node::Average(vec![trail(before, t, 1.0 - k, 1.0), trail(t, after, 0.0, l)])),
        (None, Some((after, k))) => Some(trail(t, after, -k, k)),
        (Some((before, k)), None) => Some(trail(before, t, 1.0 - k, 1.0 + k)),
        (None, None) => None,
    }
}

/// What identifies the optical flow between two neighboring frames: a fingerprint of both, and
/// the size they are moved at (the preview at ½ reduces them first). Taken from their pixels, it
/// cannot mix up two clips, two takes of a file or a file replaced since.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FlowKey {
    print: u64,
    width: u32,
    height: u32,
}

impl FlowKey {
    fn of(a: &Picture, b: &Picture, width: u32, height: u32) -> FlowKey {
        FlowKey { print: b.print(a.print(0xcbf2_9ce4_8422_2325)), width, height }
    }

    /// Told apart from others by these numbers too (FNV-1a).
    fn with(self, numbers: impl IntoIterator<Item = u64>) -> FlowKey {
        FlowKey { print: numbers.into_iter().fold(self.print, |print, n| (print ^ n).wrapping_mul(0x100_0000_01b3)), ..self }
    }

    /// The key of two pictures of `width × height` known only once they are made, from what the flow
    /// is estimated on: both of them reduced.
    pub fn seen(a: &Frame, b: &Frame, width: u32, height: u32) -> FlowKey {
        let pixels = |f: &Frame| f.pixels().iter().map(|p| u64::from(p.r.to_bits()) << 32 ^ u64::from(p.g.to_bits()) << 16 ^ u64::from(p.b.to_bits())).collect::<Vec<_>>();
        FlowKey { print: 0xcbf2_9ce4_8422_2325, width, height }.with(pixels(a)).with(pixels(b))
    }
}

/// Flows between neighboring frames, most recent last: at 25 %, four frames in a row are made
/// between the same two, and the flow is the costly part (~60 ms in Full HD, the morph ~25).
static FLOWS: Mutex<Vec<(FlowKey, Arc<Flow>)>> = Mutex::new(Vec::new());
const FLOWS_KEPT: usize = 32;

/// The flow kept under `key`, or `compute`d (outside the lock: other render threads go on) and
/// kept. Both engines use it, so the GPU's and the CPU's frames follow the same flow.
pub fn cached_flow<E>(key: FlowKey, compute: impl FnOnce() -> Result<Flow, E>) -> Result<Arc<Flow>, E> {
    let found = FLOWS.lock().ok().and_then(|mut kept| {
        let i = kept.iter().position(|(k, _)| *k == key)?;
        let entry = kept.remove(i);
        let flow = entry.1.clone();
        kept.push(entry);
        Some(flow)
    });
    if let Some(flow) = found {
        return Ok(flow);
    }
    let flow = Arc::new(compute()?);
    if let Ok(mut kept) = FLOWS.lock() {
        if !kept.iter().any(|(k, _)| *k == key) {
            if kept.len() >= FLOWS_KEPT {
                kept.remove(0);
            }
            kept.push((key, flow.clone()));
        }
    }
    Ok(flow)
}

/// Forgets the kept flows: the tests, to make each engine estimate its own.
pub fn forget_flows() {
    if let Ok(mut kept) = FLOWS.lock() {
        kept.clear();
    }
}

/// Source frame of an event at local time `local` (velocity included), about to be reduced so that
/// its longest side is `max`: it may already be.
fn source_frame(src: &dyn VideoSource, e: &VideoEvent, local: Time, max: u32) -> Frame {
    let size = size_within(src.size(), max);
    match pick(src, e, local, whole_frame(e.resample)) {
        Pick::One(i) => src.frame_for(i, size, false),
        Pick::Two(i0, i1, w) => {
            let (mut a, mut b) = (src.frame_for(i0, size, false), src.frame_for(i1, size, false));
            if a.size() != b.size() {
                (a, b) = (a.downscale(size.0, size.1), b.downscale(size.0, size.1));
            }
            a.lerp(&b, w)
        }
    }
}

/// `size` reduced so that its longest side is at most `max`.
pub(crate) fn size_within((w, h): (u32, u32), max: u32) -> (u32, u32) {
    let k = (f64::from(max) / f64::from(w.max(h).max(1))).min(1.0);
    (((f64::from(w) * k).round() as u32).max(1), ((f64::from(h) * k).round() as u32).max(1))
}

/// Frame of an event at the output size: velocity → color grade → event FX → Pan/Crop → the
/// event FX that work on the framed picture (drop shadow, stroke…) and those after them; then its
/// opacity and blend mode.
fn plan_event(c: &Ctx, e: &VideoEvent, t: Time) -> Node {
    let shows = e.attach.as_ref().map_or(1.0, |a| c.scene().presence(a, Space::Whole(e), t));
    composited(e, plan_upto(c, e, t, e.fx.len(), 0), t - e.start, shows)
}

/// Effects of time within effects of time, at most: beyond, they are ignored.
const TIME_DEPTH: u32 = 2;

/// The event at project time `t` with the first `n` effects of its chain: in the frame of the
/// source before those that work on the framed picture, placed in the output frame for the first of
/// them and after (and always for the whole chain). An effect of time plans the event again at the instants it reads,
/// up to itself (`depth`: how many effects of time asked for this one).
fn plan_upto(c: &Ctx, e: &VideoEvent, t: Time, n: usize, depth: u32) -> Node {
    let local = t - e.start;
    let (mut node, (sw, sh), k, size) = plan_source(c, e, local);
    let framed = framed_from(c.rt, &e.fx);
    // The clip as it is seen, not what an effect of time reads of it.
    let whole = depth == 0 && n >= e.fx.len();
    let place = |node: Node| {
        let s = &c.project.settings;
        // An adjustment clip without Pan/Crop is already the frame beneath.
        let Some((still, fit)) = c.scene().framed(e, t) else { return node };
        let (src, out) = ((sw, sh), (s.width, s.height));
        let rect = c.scene().carry(e, t, still, fit, 0);
        let pc = e.pan_crop.as_ref();
        let own_blur = pc.map_or(0.0, |pc| pc.motion_blur);
        let lays = e.attach.as_ref().is_some_and(|a| a.lay.is_some());
        // The project's shutter blurs what goes with something; the clip's own, its Pan/Crop too.
        let open = match c.shutter {
            Some(s) if own_blur > 0.0 || (e.attach.is_some() && !lays) => Some(s.gap),
            None if own_blur > 0.0 => Some(s.frame_rate.frame_duration().scale(own_blur.min(1.0) as f64)),
            _ => None,
        };
        let trail = open.and_then(|open| {
            let framed = pc.filter(|_| own_blur > 0.0).and_then(|pc| c.scene().solved(e, pc, local).trail(local, open, src, (c.width, c.height)));
            if e.attach.is_none() || lays {
                return framed;
            }
            let since = c.shutter.map_or(Time::ZERO, |s| s.since);
            let scene = |more: Time| Scene { shutter: Some(Shutter { since: since + more, gap: open }), ..c.scene() };
            let from = scene(Time::ZERO).carry(e, t, still, fit, 0);
            let mut to = scene(open).carry(e, t + open, framed.map_or(still, |(to, _)| to), fit, 0);
            // From where it is drawn, the short way round.
            to.rotation = rect.rotation + (to.rotation - from.rotation + 180.0).rem_euclid(360.0) - 180.0;
            (to.center_x, to.center_y) = (to.center_x + rect.center_x - from.center_x, to.center_y + rect.center_y - from.center_y);
            rveg_video::positions(&rect, &to, fit, (c.width, c.height)).map(|n| (to, n))
        });
        // On a surface, straight from the source: its pixels are averaged once only.
        if whole && lays_at_once(c, e) {
            let trail = trail.as_ref();
            let reads = |u: f64| {
                let at = |r: &CropRect| Placing::new(&r.scaled(k), fit, f64::from(c.width), f64::from(c.height)).reads();
                let (a, b) = (at(&rect), trail.map(|(to, _)| at(to)));
                b.map_or(a, |b| Warp(std::array::from_fn(|i| a.0[i] + u * (b.0[i] - a.0[i]))))
            };
            if let Some(laid) = laid_on(c, e, t, &reads, trail.map_or(1, |t| t.1)) {
                return Node::Lay { input: node.boxed(), laid, film: film_of(c, e, t), width: c.width, height: c.height };
            }
        }
        // Bars that do not show are not computed.
        let covers = |r: &CropRect| Placing::new(r, fit, s.width as f64, s.height as f64).covers(src);
        let bars = pc.filter(|pc| !pc.bars.is_empty() && !(covers(&rect) && trail.as_ref().is_none_or(|(to, _)| covers(to)))).map(|pc| (pc.bars, pc.behind(src, out).scaled(k)));
        let trail = trail.map(|(to, n)| (to.scaled(k), n));
        let rect = rect.scaled(k);
        // A picture that fills the output, dot for dot, is already there: most clips of a project.
        if trail.is_none() && bars.is_none() && size == (c.width, c.height) && Placing::new(&rect, fit, f64::from(c.width), f64::from(c.height)).is_still() {
            return node;
        }
        Node::Place { input: node.boxed(), rect, trail, bars, fit, width: c.width, height: c.height }
    };
    let mut placed = false;
    for (i, r) in e.fx[..n.min(e.fx.len())].iter().enumerate() {
        if i == framed {
            node = place(node);
            placed = true;
        }
        let ctx = FxContext { length: Some(e.length), ..c.fx(local, if placed { c.scale } else { k as f32 }) };
        let Some(fx) = c.rt.registry.video_fx(&r.plugin).filter(|_| r.enabled) else { continue };
        let space = if placed { Space::Clip(e) } else { Space::Picture(e) };
        let (params, mix) = c.settings(fx.info(), r, space, t, local);
        if mix <= 0.0 {
            continue;
        }
        let mask = c.mask(r, space, t, local);
        let temporal = if depth < TIME_DEPTH { fx.temporal(&Params::new(fx.info().params, &params), &ctx) } else { None };
        node = match temporal {
            Some(tm) => {
                // The result, whether the picture received was taken for it, whether the mix is
                // already in it.
                let (result, taken, weighted) = match tm {
                    Temporal::Hold { at } => (plan_upto(c, e, e.start + Time::from_seconds(at.max(0.0)), i, depth + 1), false, false),
                    Temporal::Screens { offsets, wall } => {
                        // Before the start of the event, its first frame.
                        let now = std::mem::replace(&mut node, Node::Fill { width: 1, height: 1, color: Rgba::TRANSPARENT });
                        let mut layers = vec![now];
                        layers.extend(offsets.iter().map(|o| plan_upto(c, e, (t + Time::from_seconds(*o)).max(e.start), i, depth + 1)));
                        (Node::Wall { layers, wall }, true, false)
                    }
                    Temporal::Echo { taps, mode } => {
                        // The echoes before the start of the event are left out (within half a
                        // frame: its first frame); the mix of an echo is in its weights.
                        let now = std::mem::replace(&mut node, Node::Fill { width: 1, height: 1, color: Rgba::TRANSPARENT });
                        let mut layers = vec![(now, 1.0)];
                        let half = c.project.settings.frame_rate.frame_duration().scale(0.5);
                        for (offset, w) in taps {
                            let at = t + Time::from_seconds(offset);
                            if at + half > e.start {
                                layers.push((plan_upto(c, e, at.max(e.start), i, depth + 1), w * mix.min(1.0)));
                            }
                        }
                        (Node::Echo { layers, mode }, true, true)
                    }
                    Temporal::Repair { frames, repair } => {
                        // The frames around, within the event (its first or last frame past its
                        // edges).
                        let now = std::mem::replace(&mut node, Node::Fill { width: 1, height: 1, color: Rgba::TRANSPARENT });
                        let step = c.project.settings.frame_rate.frame_duration();
                        let last = (e.start + e.length - step).max(e.start);
                        let others = frames.iter().map(|k| plan_upto(c, e, (t + step.scale(*k as f64)).max(e.start).min(last), i, depth + 1)).collect();
                        (Node::Repair { now: now.boxed(), others, repair }, true, false)
                    }
                    Temporal::Expose { open } => match exposed(c, e, t, open, &|at| plan_upto(c, e, at, i, depth + 1)) {
                        Some(result) => (result, false, false),
                        // A clip of a single frame.
                        None => continue,
                    },
                };
                let mix = if weighted { 1.0 } else { mix.min(1.0) };
                if mix >= 1.0 && mask.is_none() {
                    result
                } else {
                    // The picture received (planned again after an echo or a wall, which took it)
                    // toward the result.
                    let before = if taken { plan_upto(c, e, t, i, depth) } else { node };
                    Node::Mixed { before: before.boxed(), after: result.boxed(), mix, mask }
                }
            }
            None => Node::Fx { input: node.boxed(), fx: fx.clone(), params, ctx, mix, mask },
        };
    }
    // The first framed effect may be one of time (motion blur): what it reads is placed too.
    if !placed && n >= framed {
        node = place(node);
    }
    if whole && !lays_at_once(c, e) {
        // Its own frame, as it is made, on the surface.
        let (w, h) = (f64::from(c.width), f64::from(c.height));
        if let Some(laid) = laid_on(c, e, t, &|_| Warp::placed([h, h], [w / 2.0, h / 2.0]), 1) {
            node = Node::Lay { input: node.boxed(), laid, film: film_of(c, e, t), width: c.width, height: c.height };
        }
    }
    node
}

/// Whether the picture of clip `e` goes on its surface without being made in its own frame first: nothing is added to
/// it there.
fn lays_at_once(c: &Ctx, e: &VideoEvent) -> bool {
    framed_from(c.rt, &e.fx) == e.fx.len() && e.pan_crop.as_ref().is_none_or(|pc| pc.bars.is_empty())
}

/// How clip `e` is laid on its surface at time `t`, and where it goes while the shutter is open. `reads` brings its own
/// frame (heights of it, from its center) to the picture, from the moment the shutter opens (0) to when it closes
/// (1), which takes `positions` places. `None`: it is laid on none.
fn laid_on(c: &Ctx, e: &VideoEvent, t: Time, reads: &dyn Fn(f64) -> Warp, positions: u32) -> Option<Laid> {
    let now = c.scene().laid(e, t)?;
    let (w, h) = (f64::from(c.width), f64::from(c.height));
    let at = |u: f64| {
        let s = c.shutter?;
        let more = s.gap.scale(u);
        Scene { shutter: Some(Shutter { since: s.since + more, gap: s.gap }), ..c.scene() }.laid(e, t + more)
    };
    let ends = at(0.0).zip(at(1.0));
    let way: Option<Quad> = ends.as_ref().and_then(|(a, b)| {
        let (from, to) = (a.corners?, b.corners?);
        Some(std::array::from_fn(|k| [0, 1].map(|i| to[k][i] - from[k][i])))
    });
    let far = match (&way, &ends) {
        (Some(way), _) => way.iter().map(|d| d[0].hypot(d[1])).fold(0.0, f64::max) * h,
        // Not seen whole: how far what is seen of it goes.
        (None, Some((a, b))) => went(&a.onto, &b.onto, w / h) * h,
        (None, None) => 0.0,
    };
    // A pixel or two apart, so that it is a trail and not a row of copies.
    let count = ((far / 1.5).ceil() as u32).max(positions).clamp(1, laid::MOST_PLACES);
    let out = Warp::placed([h, h], [w / 2.0, h / 2.0]);
    let place = |k: u32| {
        let u = if count == 1 { 0.0 } else { (f64::from(k) + 0.5) / f64::from(count) };
        if now.bent.is_some() {
            let (on, shown) = if ends.is_some() { at(u)?.bent? } else { now.bent? };
            return laid::Place::bent(&on, &shown.then(&out), &now.own.then(&reads(u)));
        }
        let onto = match (now.corners, way) {
            (Some(now), Some(way)) => Warp::onto(&std::array::from_fn(|k| [0, 1].map(|i| now[k][i] + u * way[k][i])))?,
            _ if ends.is_some() => at(u)?.onto,
            _ => now.onto,
        };
        laid::Place::new(&onto.then(&out), &now.own.then(&reads(u)))
    };
    Some(Laid { places: (0..count).filter_map(place).collect(), cut: now.cut, wide: now.wide as f32, round: now.round as f32, soft: now.soft as f32 })
}

/// How far the places of a frame `wide` × 1 that are on a surface go, from where `a` brings it to where `b` does.
fn went(a: &Warp, b: &Warp, wide: f64) -> f64 {
    const SIDE: i32 = 4;
    let Some(back) = a.inverse() else { return 0.0 };
    let all = (-SIDE..=SIDE).flat_map(|y| (-SIDE..=SIDE).map(move |x| [0.5 * wide * f64::from(x) / f64::from(SIDE), 0.5 * f64::from(y) / f64::from(SIDE)]));
    all.filter_map(|p| {
        let on = back.apply(p).filter(|q| q.iter().all(|v| (-0.1..=1.1).contains(v)))?;
        let q = b.apply(on)?;
        Some((q[0] - p[0]).hypot(q[1] - p[1]))
    }).fold(0.0, f64::max).min(wide)
}

/// The picture the surface clip `e` is laid on is in at time `t`, when what is laid depends on it: what is beneath the clip
/// if it is that picture, otherwise the clip that shows the surface, made again.
fn film_of(c: &Ctx, e: &VideoEvent, t: Time) -> Option<(Box<Film>, Box<Node>)> {
    let scene = c.scene();
    let (lay, now, filmed) = (e.attach.as_ref()?.lay?, scene.laid(e, t)?, scene.filmed(e, t)?);
    let (w, h) = (f64::from(c.width), f64::from(c.height));
    let corners = now.corners?.map(|[x, y]| [x * h + w / 2.0, y * h + h / 2.0]);
    let mut film = Film::new(&corners, &filmed.corners, (now.wide, now.round), filmed.figure)?;
    (film.light, film.shine) = (lay.light.clamp(0.0, 1.0), lay.shine.clamp(0.0, 1.0));
    if film.light > 0.0 || film.shine > 0.0 || film.is_cut() {
        let tones = filmed.tones.unwrap_or_default();
        film.tones = graded_tones(c, filmed.shown, t, [tones.bright, tones.dark]);
    }
    let tracks = &c.project.video_tracks;
    let place = |id: Id| tracks.iter().position(|tr| tr.events.iter().any(|x| x.id == id));
    let (own, under) = (place(e.id)?, place(filmed.shown.id)?);
    let solo = tracks.iter().any(|t| t.solo);
    let seen = |tr: &VideoTrack| c.camera.map_or_else(|| tr.plays(solo), |(chosen, cameras)| cameras::shows(cameras, chosen, tr)) && !is_matte(c.project, tr.id);
    let there = |tr: &VideoTrack| seen(tr) && tr.on().any(|x| x.start <= t && t < x.end());
    let beneath = !c.apart && under > own && seen(&tracks[own]) && seen(&tracks[under]) && !tracks[own + 1..under].iter().any(there);
    // Only the pixels that are laid as they are, right over the surface, can take away what is beneath them.
    film.mends = beneath && e.blend == BlendMode::SourceAlpha && tracks[own].grade.is_none() && !tracks[own].fx.iter().any(|x| x.enabled);
    if film.mends && lay.cut {
        film.hem = (film.scale() / filmed.high as f32).max(1.0);
    }
    if film.hem <= 0.0 && !film.is_cut() && film.light <= 0.0 && film.shine <= 0.0 {
        return None;
    }
    let node = if beneath {
        Node::Backdrop { width: c.width, height: c.height }
    } else if filmed.shown.attach.as_ref().is_some_and(|a| a.lay.is_some()) {
        // Itself on a surface: it would be made again, and the one it is on, and so on.
        return None;
    } else {
        plan_upto(c, filmed.shown, t, filmed.shown.fx.len(), 1)
    };
    Some((film.into(), node.boxed()))
}

/// Colors of the file of clip `e` as it shows them at time `t`, but for the parts of its grade that are somewhere in its picture.
fn graded_tones(c: &Ctx, e: &VideoEvent, t: Time, tones: [[f32; 3]; 2]) -> [[f32; 3]; 2] {
    let grade = e.grade.as_ref().map(|g| Grade { layers: g.layers.iter().filter(|l| l.windows.is_empty()).cloned().collect(), ..g.clone() });
    let Some(op) = source_grade(c, e, grade.as_ref(), t - e.start, c.rt.shown(e).color_space()) else { return tones };
    let mut frame = Frame::from_fn(2, 1, |x, _| { let [r, g, b] = tones[x as usize]; Rgba::rgb(r, g, b) });
    op.apply_with(&mut frame, None);
    [0, 1].map(|x| { let p = frame.get(x, 0); [p.r, p.g, p.b] })
}

/// What brings the colors of the file of clip `e`, in the space `detected`, to those of the project at local time
/// `local`, `grade` included. Without grading (or in "before" comparison), an HDR source is still brought down to the
/// display: that is its interpretation, not a correction.
fn source_grade(c: &Ctx, e: &VideoEvent, grade: Option<&Grade>, local: Time, detected: ColorSpace) -> Option<GradeOp> {
    match grade.filter(|g| g.enabled) {
        Some(g) if c.grades => Some(c.grade(g, Space::Picture(e), e.start + local, local, detected)),
        Some(g) => Some(grade_op(c.rt, &g.input_only(), local, detected, c.hdr)),
        None if detected != ColorSpace::Rec709 => Some(grade_op(c.rt, &Grade::default(), local, detected, c.hdr)),
        None => None,
    }
}

/// The picture an event starts from at local time `local`: its source (velocity, resampling,
/// reduced for the preview, stabilized) and its color grade, or the picture beneath it for an
/// adjustment clip. With the size of the source in project pixels, the reduction applied and the size
/// of the picture.
fn plan_source(c: &Ctx, e: &VideoEvent, local: Time) -> (Node, (u32, u32), f64, (u32, u32)) {
    let s = &c.project.settings;
    if c.project.is_adjustment(e.media) {
        // What lies beneath, already at the output's size; graded like a source.
        let mut node = Node::Backdrop { width: c.width, height: c.height };
        if let Some(g) = e.grade.as_ref().filter(|g| g.enabled && c.grades) {
            node = graded(node, c.grade(g, Space::Picture(e), e.start + local, local, ColorSpace::Rec709), c.view(GradeSlot::Event(e.id)));
        }
        return (node, (s.width, s.height), c.width as f64 / s.width.max(1) as f64, (c.width, c.height));
    }
    let src = c.rt.shown(e);
    let (sw, sh) = src.size();
    let nested = c.rt.nested(e.media);
    // Reduced preview: the source is shrunk before the effects (much faster), and
    // pixel-based parameters such as the Pan/Crop frame are scaled the same way.
    // A drawing without pixels of its own is made at the size of a larger output, the same way.
    // So is one that is larger on the surface it is on, or where it is in the scene.
    let drawn = src.any_size() && nested.is_none();
    let scale = c.scale * if drawn { c.grown(e, src.as_ref()) } else { 1.0 };
    let reduced = if c.scale < 1.0 { !c.whole && sw > 4 && sh > 4 } else { scale > 1.0 && drawn };
    let exact = if reduced { (((sw as f32 * scale).round() as u32).max(2), ((sh as f32 * scale).round() as u32).max(2)) } else { c.shared_size(e, local, src.as_ref()) };
    let copy = c.copy_size(e, src.as_ref(), exact);
    let size = copy.unwrap_or(exact);
    let k = if size == (sw, sh) { 1.0 } else { size.0 as f64 / sw as f64 };
    let read = |i: i64| {
        let Some(r) = c.reading else { return src.picture_for(i, size, copy.is_some()) };
        let now = r.get();
        r.set(Reading { slow: now.slow || !src.at_hand(i, exact), copied: now.copied || copy.is_some() });
        Picture::Rgb(Frame::new(4, 4))
    };
    let read = |i: i64| if c.thumbnail && c.reading.is_none() { Picture::Rgb(src.thumbnail(i, size.0, size.1)) } else { read(i) };
    let shrink = |picture: Picture| {
        let done = picture.size() == size;
        let node = Node::from(picture);
        if done { node } else { Node::Downscale { input: node.boxed(), width: size.0, height: size.1 } }
    };
    // Two neighbors and the key of the flow between them: what they look like, and their places,
    // since little may change from one to the next.
    let pair = |i0: i64, i1: i64| {
        let (a, b) = (read(i0), read(i1));
        let key = FlowKey::of(&a, &b, size.0, size.1).with([i0 as u64, i1 as u64]);
        (shrink(a), shrink(b), key)
    };
    // Motion blur: each neighbor stabilized on its own, the shutter sees what motion is left.
    let blurred = trail(c, src.as_ref(), e, local).filter(|_| nested.is_none()).map(|(i0, i1, exposure)| {
        let (mut a, mut b, mut key) = pair(i0, i1);
        for (node, i) in [(&mut a, i0), (&mut b, i1)] {
            if let Some(inverse) = e.stabilize.as_ref().and_then(|s| s.inverse_at(i as f64)) {
                key = key.with([inverse.x, inverse.y, inverse.scale, inverse.angle].map(|v| u64::from(v.to_bits())));
                let input = std::mem::replace(node, Node::Fill { width: 1, height: 1, color: Rgba::TRANSPARENT }).boxed();
                *node = Node::Stabilize { input, inverse };
            }
        }
        Node::Expose { a: a.boxed(), b: b.boxed(), exposure, key: Some(key), grade: None }
    });
    let unblurred = blurred.is_none();
    let whole = c.cadence.whole(src.as_ref(), e, local);
    let mut node = blurred.unwrap_or_else(|| match pick(src.as_ref(), e, local, whole) {
        // Not one of its frames: what is on it at that very instant.
        _ if nested.is_some() => nested.map_or_else(|| Node::Backdrop { width: size.0, height: size.1 }, |n| nested_source(c, n, e, local, size)),
        // The background of a title, a plain color: made where it is needed. One picture for each instant of a motion
        // blur, for each frame made at once, took gigabytes.
        Pick::One(_) if c.reading.is_none() && src.plain().is_some() => Node::Fill { width: size.0, height: size.1, color: src.plain().unwrap_or(Rgba::TRANSPARENT) },
        Pick::One(i) => shrink(read(i)),
        // Both neighbors go into the graph and the frame between them is made on the engine that
        // renders (the GPU too).
        Pick::Two(i0, i1, w) if c.cadence.mode(e).makes_frames() => {
            let (a, b, key) = pair(i0, i1);
            // The AI takes longer than a frame lasts: as for the copies of the originals, not during
            // playback nor while the cursor moves.
            let asked = c.cadence.mode(e) == Resample::Ai && !c.thumbnail;
            let ai = asked && c.copies == Copies::Never;
            if let Some(r) = c.reading.filter(|_| asked && !ai && crate::between::is_made()) {
                r.set(Reading { slow: true, copied: true });
            }
            Node::Between { a: a.boxed(), b: b.boxed(), progress: w, key, ai }
        }
        // The mix of both neighbors, on that engine too (a crossfade without a plug-in).
        Pick::Two(i0, i1, w) => {
            let (a, b) = (shrink(read(i0)).boxed(), shrink(read(i1)).boxed());
            Node::Transition { a, b, fx: None, params: ParamValues::default(), progress: w, ctx: c.fx(local, k as f32) }
        }
    });
    if let Some(inverse) = stabilization(src.as_ref(), e, local, whole).filter(|_| unblurred) {
        node = Node::Stabilize { input: node.boxed(), inverse };
    }
    if let Some(op) = source_grade(c, e, e.grade.as_ref(), local, src.color_space()) {
        let view = c.view(GradeSlot::Event(e.id));
        match &mut node {
            Node::Expose { grade, .. } => *grade = op.changes(view).then(|| (Box::new(op), view)),
            _ => node = graded(node, op, view),
        }
    }
    (node, (sw, sh), k, size)
}

/// What a clip of a timeline shows of it at local time `local`: slowed down, all the pictures of
/// what is on it, and the missing ones are made there, from the media themselves. Its motion blur is
/// that of what moves on it, at the pace of the clip.
fn nested_source(c: &Ctx, nested: &Nested, e: &VideoEvent, local: Time, size: (u32, u32)) -> Node {
    let (rate, lasts) = (nested.project().settings.frame_rate, nested.length().seconds());
    let at = |seconds: f64| Time::from_seconds(if e.loop_media { seconds.rem_euclid(lasts) } else { seconds });
    let now = e.source_seconds(local);
    let shutter = c.shutter.map(|s| {
        let pace = ((e.source_seconds(local + s.gap) - now) / s.gap.seconds().max(1e-9)).abs();
        Shutter { since: s.since.scale(pace), gap: s.gap.scale(pace) }
    });
    let cadence = c.cadence.within(e, local);
    let plan = |seconds: f64| plan_nested(c, nested, e.camera, at(seconds), size, shutter, cadence);
    let frame = now * rate.fps();
    let part = (frame - frame.floor()) as f32;
    if e.resample != Resample::Blend || shutter.is_some() || !(1e-3..=1.0 - 1e-3).contains(&part) {
        // On a frame, but for a rounding: that one.
        let whole = frame.round();
        return plan(if (frame - whole).abs() < 1e-3 { rate.time_of_frame(whole as i64).seconds() } else { now });
    }
    // Two of its frames, and the way from one to the other.
    let [i, j] = [frame.floor() as i64, frame.floor() as i64 + 1];
    let [a, b] = [i, j].map(|i| plan(rate.time_of_frame(i).seconds()).boxed());
    Node::Transition { a, b, fx: None, params: ParamValues::default(), progress: part, ctx: c.fx(local, size.0 as f32 / nested.project().settings.width.max(1) as f32) }
}

/// An event's opacity, then its blend mode, after its effects.
fn composited(e: &VideoEvent, mut node: Node, local: Time, shows: f32) -> Node {
    let opacity = e.opacity.value_at(local).clamp(0.0, 1.0) * shows;
    if opacity < 1.0 {
        node = Node::Gain { input: node.boxed(), gain: opacity };
    }
    if e.blend != BlendMode::SourceAlpha {
        node = Node::Blend { input: node.boxed(), mode: e.blend };
    }
    node
}

/// Where a clip's chain reaches the framed picture: the first enabled effect that works on it
/// ([`rveg_video::fx::VideoFx::framed`]), the length of the chain if none does.
pub fn framed_from(rt: &Runtime, chain: &[PluginRef]) -> usize {
    chain.iter().position(|r| r.enabled && rt.registry.video_fx(&r.plugin).is_some_and(|f| f.framed())).unwrap_or(chain.len())
}

/// Position (in source frames) reached at local time `local`, that a loop does not bring back.
pub(crate) fn source_run(src: &dyn VideoSource, e: &VideoEvent, local: Time) -> f64 {
    let secs = e.source_seconds(local);
    let secs = match src.duration() {
        Some(d) if !e.loop_media => secs.clamp(0.0, d.seconds()),
        _ => secs,
    };
    secs * src.frame_rate().fps()
}

/// Fractional position (in source frames) reached at local time `local`.
pub(crate) fn source_position(src: &dyn VideoSource, e: &VideoEvent, local: Time) -> f64 {
    let mut secs = e.source_seconds(local);
    if let Some(d) = src.duration() {
        let d = d.seconds();
        secs = if e.loop_media { secs.rem_euclid(d) } else { secs.clamp(0.0, d) };
    }
    secs * src.frame_rate().fps()
}

/// Brings a frame number into the media (looped or clamped to the first/last frame).
pub(crate) fn clamp_index(src: &dyn VideoSource, e: &VideoEvent, index: i64) -> i64 {
    match src.duration() {
        None => index.max(0),
        Some(d) => {
            let count = src.frame_rate().frame_at(d).max(1);
            if e.loop_media { index.rem_euclid(count) } else { index.clamp(0, count - 1) }
        }
    }
}

/// Executes a render graph on the CPU: the reference engine.
pub fn run(node: Node) -> Frame {
    run_in(node, None)
}

/// [`run`] for a layer of a stack: `below` is the picture of the layers beneath it.
fn run_in(node: Node, below: Option<&Frame>) -> Frame {
    let run = |node: Node| run_in(node, below);
    match node {
        Node::Image(frame) => frame,
        Node::Planes(planes) => planes.to_frame(),
        Node::Fill { width, height, color } => Frame::filled(width, height, color),
        Node::Downscale { input, width, height } => run(*input).downscale(width, height),
        Node::Grade { input, op, view } => {
            let mut frame = run(*input);
            op.apply_with(&mut frame, view);
            frame
        }
        Node::Fx { input, fx, params, ctx, mix, mask } => {
            let mut frame = run(*input);
            rveg_video::fx::apply_masked_over(fx.as_ref(), &mut frame, below, &Params::new(fx.info().params, &params), &ctx, mix, mask.as_ref());
            frame
        }
        Node::Stabilize { input, inverse } => rveg_video::stabilize::warp(&run(*input), &inverse),
        Node::Lay { input, laid, film, width, height } => {
            let out = laid.apply(&run(*input), width, height);
            match film.map(|(film, under)| (film, run(*under))) {
                Some((film, under)) if under.size() == out.size() => film.apply(&out, &under),
                _ => out,
            }
        }
        Node::Place { input, rect, trail, bars, fit, width, height } => {
            let src = run(*input);
            let front = render_trail(&src, &rect, trail, fit, width, height);
            match bars {
                Some((bars, behind)) => over_bars(&front, &src, bars, &behind, fit),
                None => front,
            }
        }
        Node::Blend { input, mode } => {
            let frame = run(*input);
            match below {
                Some(b) => blend::blended(&frame, b, mode),
                None => frame,
            }
        }
        Node::Backdrop { width, height } => match below {
            Some(b) if b.size() == (width, height) => b.clone(),
            _ => Frame::filled(width, height, Rgba::TRANSPARENT),
        },
        Node::Echo { layers, mode } => rveg_video::time::echo(layers.into_iter().map(|(n, w)| (run(n), w)).collect(), mode),
        Node::Repair { now, others, repair } => {
            let now = run(*now);
            let others: Vec<Frame> = others.into_iter().map(run).collect();
            rveg_video::repair::repair(&now, &others, &repair)
        }
        Node::Wall { layers, wall } => {
            let mut acc: Option<Frame> = None;
            for (k, n) in layers.into_iter().enumerate() {
                acc = Some(wall.paint(acc.as_ref(), &run(n), Some(k)));
            }
            acc.unwrap_or_else(|| Frame::new(2, 2))
        }
        Node::Mixed { before, after, mix, mask } => {
            let (before, mut after) = (run(*before), run(*after));
            rveg_video::fx::mix_masked(&before, &mut after, mix, mask.as_ref());
            after
        }
        Node::Matte { input, matte, luma, invert } => {
            let mut frame = run(*input);
            // The matte is a picture of its own, mixed with nothing beneath.
            blend::cut_out(&mut frame, &run_in(*matte, None), luma, invert);
            frame
        }
        Node::Transition { a, b, fx, params, progress, ctx } => {
            let (fa, fb) = (run(*a), run(*b));
            match fx {
                Some(tr) => tr.apply(&fa, &fb, progress, &Params::new(tr.info().params, &params), &ctx),
                None => fa.lerp(&fb, progress),
            }
        }
        Node::Between { a, b, progress, key, ai } => {
            let (fa, fb) = (run(*a), run(*b));
            if fa.size() != fb.size() {
                return fa;
            }
            let small = |w, h| Ok::<_, ()>([&fa, &fb].map(|f| if f.size() == (w, h) { f.clone() } else { f.downscale(w, h) }));
            if ai && let Ok(Some(ways)) = crate::between::ways(key, progress, fa.size(), small) {
                return ways.picture(&fa, &fb);
            }
            let (fw, fh) = flow_size(fa.width(), fa.height());
            match cached_flow(key, || Ok::<_, ()>(Flow::between(&fa.downscale(fw, fh), &fb.downscale(fw, fh)))) {
                Ok(flow) => interpolate_along(&fa, &fb, progress, &flow),
                Err(()) => fa,
            }
        }
        Node::Expose { a, b, exposure, key, grade } => {
            let (mut fa, mut fb) = (run(*a), run(*b));
            let (w, h) = fa.size();
            let seen = if fb.size() == (w, h) {
                let (fw, fh) = flow_size(w, h);
                let small = || (fa.downscale(fw, fh), fb.downscale(fw, fh));
                let flow = match key {
                    Some(key) => cached_flow(key, || Ok::<_, ()>(small()).map(|(a, b)| Flow::between(&a, &b))),
                    None => {
                        let (a, b) = small();
                        cached_flow(FlowKey::seen(&a, &b, w, h), || Ok(Flow::between(&a, &b)))
                    }
                };
                flow.ok().map(|flow| (exposure.seen(&flow, w, h), flow))
            } else {
                None
            };
            let grade = |f: &mut Frame| {
                if let Some((op, view)) = &grade {
                    op.apply_with(f, *view);
                }
            };
            match seen {
                Some((Seen::Trail(taps), flow)) => {
                    for f in [&mut fa, &mut fb] {
                        grade(f);
                        to_linear(f);
                    }
                    expose(&fa, &fb, &flow, exposure, taps)
                }
                Some((Seen::Second, _)) => {
                    grade(&mut fb);
                    fb
                }
                Some((Seen::First, _)) | None => {
                    grade(&mut fa);
                    fa
                }
            }
        }
        Node::Gain { input, gain } => {
            let mut frame = run(*input);
            frame.map_in_place(|p| p.scale(gain));
            frame
        }
        Node::Stack { width, height, layers, clear } => {
            // Over nothing, so a blend mode on the lowest layer leaves it as it is; then over black.
            let mut out = Frame::filled(width, height, Rgba::TRANSPARENT);
            for (k, (node, opacity, mode)) in layers.into_iter().enumerate() {
                let layer = run_in(node, Some(&out));
                if k == 0 && opacity >= 1.0 && mode == BlendMode::SourceAlpha && layer.size() == out.size() {
                    // Over nothing, it is the picture so far.
                    out = layer;
                    out.map_in_place(|p| if p.a > 0.0 { p } else { Rgba::TRANSPARENT });
                    continue;
                }
                blend::composite(&mut out, &layer, opacity, mode);
            }
            if !clear {
                out.map_in_place(|p| Rgba { a: 1.0, ..p });
            }
            out
        }
        Node::Split { before, after, x } => {
            let (before, after) = (run(*before), run(*after));
            let (w, h) = after.size();
            Frame::from_fn(w, h, |px, py| if px < x { before.get(px, py) } else { after.get(px, py) })
        }
        Node::Average(nodes) => {
            let n = nodes.len().max(1) as f32;
            let mut acc: Option<Frame> = None;
            for node in nodes {
                let mut sub = run(node);
                to_linear(&mut sub);
                match &mut acc {
                    None => acc = Some(sub),
                    Some(a) => {
                        for (p, q) in a.pixels_mut().iter_mut().zip(sub.pixels()) {
                            *p = *p + *q;
                        }
                    }
                }
            }
            let mut acc = acc.unwrap_or_else(|| Frame::new(2, 2));
            acc.map_in_place(|p| p.scale(1.0 / n));
            to_display(&mut acc);
            acc
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::edit;
    use crate::model::*;
    use rveg_core::params::values;
    use rveg_core::{Curve, Envelope, FrameRate, Keyframe};
    use rveg_video::PanCrop;

    fn settings() -> ProjectSettings {
        ProjectSettings { width: 32, height: 18, frame_rate: FrameRate::FPS_30, sample_rate: 48_000, channels: 2, motion_blur: None, hdr: None }
    }

    fn s(x: f64) -> Time {
        Time::from_seconds(x)
    }

    fn solid(p: &mut Project, rgba: [f32; 4]) -> Id {
        let generator = PluginRef::new("rveg.gen.solid", values([("color", rgba.into())]));
        p.add_media("color", MediaSource::VideoGenerator { generator, width: 32, height: 18 })
    }

        /// Clock test pattern at 30 fps: the hand makes one turn per second; the source frame is read via the
        /// red counter of a test source injected into the registry.
    #[derive(Debug)]
    struct Counter;
    impl VideoSource for Counter {
        fn size(&self) -> (u32, u32) {
            (32, 18)
        }
        fn frame_rate(&self) -> FrameRate {
            FrameRate::FPS_30
        }
        fn duration(&self) -> Option<Time> {
            Some(s(10.0))
        }
        fn frame(&self, index: i64) -> Frame {
            Frame::filled(32, 18, Rgba::rgb(index as f32 / 1000.0, 0.0, 0.0))
        }
    }

    #[derive(Debug)]
    struct CounterGen;
    static COUNTER: rveg_core::PluginInfo = rveg_core::PluginInfo { id: "test.counter", name: "Counter", category: "Test", params: &[] };
    impl rveg_video::VideoGenerator for CounterGen {
        fn info(&self) -> &'static rveg_core::PluginInfo {
            &COUNTER
        }
        fn create(&self, _: &Params, _: u32, _: u32, _: FrameRate) -> std::sync::Arc<dyn VideoSource> {
            std::sync::Arc::new(Counter)
        }
    }

    fn counter_project() -> (Project, Runtime, Id) {
        let mut p = Project::new(settings());
        let m = p.add_media("counter", MediaSource::VideoGenerator { generator: PluginRef::new("test.counter", Default::default()), width: 32, height: 18 });
        let mut reg = crate::Registry::builtin();
        reg.video_generators.push(std::sync::Arc::new(CounterGen));
        let mut rt = Runtime::new(std::sync::Arc::new(reg));
        rt.sync(&p);
        (p, rt, m)
    }

    /// A texture (sum of waves, as a real picture has broad shapes and finer detail) moved
    /// `shift` pixels to the right.
    fn drift_at(x: u32, y: u32, shift: f32) -> Rgba {
        let (x, y) = (x as f32 + 0.5 - shift, y as f32 + 0.5);
        let v = 0.5 + 0.12 * (0.05 * x + 0.03 * y).sin() + 0.1 * (0.031 * x - 0.07 * y + 1.0).sin() + 0.08 * (0.13 * x + 0.09 * y + 2.0).sin() + 0.06 * (0.31 * x - 0.17 * y + 3.0).sin();
        Rgba::rgb(v, v * 0.9, v * 0.8)
    }

    /// `test.drift`: the texture moves 2 px to the right at each frame (96 × 54, 30 fps).
    #[derive(Debug)]
    struct Drift;
    impl VideoSource for Drift {
        fn size(&self) -> (u32, u32) {
            (96, 54)
        }
        fn frame_rate(&self) -> FrameRate {
            FrameRate::FPS_30
        }
        fn duration(&self) -> Option<Time> {
            Some(s(10.0))
        }
        fn frame(&self, index: i64) -> Frame {
            Frame::from_fn(96, 54, |x, y| drift_at(x, y, 2.0 * index as f32))
        }
    }

    #[derive(Debug)]
    struct DriftGen;
    static DRIFT: rveg_core::PluginInfo = rveg_core::PluginInfo { id: "test.drift", name: "Drift", category: "Test", params: &[] };
    impl rveg_video::VideoGenerator for DriftGen {
        fn info(&self) -> &'static rveg_core::PluginInfo {
            &DRIFT
        }
        fn create(&self, _: &Params, _: u32, _: u32, _: FrameRate) -> std::sync::Arc<dyn VideoSource> {
            std::sync::Arc::new(Drift)
        }
    }

    #[test]
    fn a_picture_weighs_once_and_not_when_it_is_kept_elsewhere() {
        let bytes = 16 * 8 * 8;
        let picture = || Frame::new(8, 8);
        let mean = |nodes: Vec<Node>| Node::Average(nodes).weight();
        let own = picture();
        assert_eq!(mean(vec![Node::Image(own.clone()), Node::Image(own), Node::Image(picture())]), 2 * bytes);
        // A photo stays with its media.
        let photo = picture();
        assert_eq!(mean(vec![Node::Image(photo.clone()), Node::Image(photo.clone()), Node::Image(picture())]), bytes);
        // Changing a frame leaves the ones that shared its pixels alone.
        let mut painted = photo.clone();
        painted.set(1, 1, Rgba::WHITE);
        assert_eq!((photo.get(1, 1), painted.get(1, 1)), (Rgba::TRANSPARENT, Rgba::WHITE));
    }

    #[test]
    fn a_small_picture_made_of_large_ones_takes_what_the_large_ones_need() {
        let place = |n: Node| Node::Place { input: n.boxed(), rect: CropRect::full(400, 300), trail: None, bars: None, fit: Fit::default(), width: 40, height: 30 };
        let small = Node::Stack { width: 40, height: 30, layers: vec![(place(Node::Image(Frame::new(400, 300))), 1.0, BlendMode::SourceAlpha)], clear: false };
        assert_eq!(small.working(), 5 * 16 * 400 * 300);
        // One after the other: no more for several instants.
        assert_eq!(Node::Average(vec![small, place(Node::Fill { width: 8, height: 8, color: Rgba::WHITE })]).working(), 5 * 16 * 400 * 300);
    }

    #[test]
    fn optical_flow_resampling_finds_the_frame_between() {
        let mut p = Project::new(ProjectSettings { width: 96, height: 54, ..settings() });
        let m = p.add_media("drift", MediaSource::VideoGenerator { generator: PluginRef::new("test.drift", Default::default()), width: 96, height: 54 });
        let mut reg = crate::Registry::builtin();
        reg.video_generators.push(std::sync::Arc::new(DriftGen));
        let mut rt = Runtime::new(std::sync::Arc::new(reg));
        rt.sync(&p);
        let (tid, eid) = (p.new_id(), p.new_id());
        let mut track = VideoTrack::new(tid, "V1");
        track.add(VideoEvent::new(eid, m, Time::ZERO, s(2.0)).with_resample(Resample::OpticalFlow).with_velocity(Envelope::constant(0.5)));
        p.video_tracks.push(track);
        // Mean difference with the texture moved by `shift`, away from the edges.
        let error = |f: &Frame, shift: f32| {
            let mut sum = 0.0;
            let mut n = 0.0;
            for y in 6..48 {
                for x in 8..88 {
                    sum += (f.get(x, y).r - drift_at(x, y, shift).r).abs();
                    n += 1.0;
                }
            }
            sum / n
        };
        // Frame 1 at 50 % → source 0.5: the texture moved by 1 px, not two ghosts of it.
        let flow = error(&render_frame(&p, &rt, 1, Quality::FULL), 1.0);
        // A whole frame of the source stays as it is.
        assert!(error(&render_frame(&p, &rt, 2, Quality::FULL), 2.0) < 1e-4);
        p.video_tracks[0].events[0].resample = Resample::Blend;
        let blend = error(&render_frame(&p, &rt, 1, Quality::FULL), 1.0);
        assert!(flow < blend / 3.0, "optical flow {flow}, blend {blend}");
        // At ½ preview too; the analyses read a frame of the clip, not one that was made.
        p.video_tracks[0].events[0].resample = Resample::OpticalFlow;
        let half = render_frame(&p, &rt, 1, Quality::preview(0.5));
        assert_eq!(half.size(), (48, 27));
        let (made, _) = event_source(&rt, &p.video_tracks[0].events[0], p.settings.frame_rate.time_of_frame(1), 96);
        assert!(error(&made, 0.0).min(error(&made, 2.0)) < 1e-4);
    }

    /// A number that grows by one at each picture, of a media filmed at so many a second.
    #[derive(Debug)]
    struct Filmed(FrameRate);
    impl VideoSource for Filmed {
        fn size(&self) -> (u32, u32) {
            (32, 18)
        }
        fn frame_rate(&self) -> FrameRate {
            self.0
        }
        fn duration(&self) -> Option<Time> {
            Some(s(10.0))
        }
        fn frame(&self, index: i64) -> Frame {
            Frame::filled(32, 18, Rgba::rgb(index as f32 / 1000.0, 0.0, 0.0))
        }
    }

    /// A media that can be read two, four or eight times smaller, and what was asked of it.
    #[derive(Debug, Default)]
    struct Shrinks(std::sync::Mutex<std::collections::BTreeSet<(i64, (u32, u32))>>);
    impl VideoSource for Shrinks {
        fn size(&self) -> (u32, u32) {
            (320, 180)
        }
        fn frame_rate(&self) -> FrameRate {
            FrameRate::FPS_30
        }
        fn duration(&self) -> Option<Time> {
            Some(s(10.0))
        }
        fn frame(&self, index: i64) -> Frame {
            self.frame_for(index, self.size(), false)
        }
        fn frame_for(&self, index: i64, size: (u32, u32), _: bool) -> Frame {
            self.0.lock().unwrap().insert((index, size));
            Frame::filled(size.0, size.1, Rgba::rgb(0.5, 0.5, 0.5))
        }
        fn read_size(&self, needed: (u32, u32)) -> (u32, u32) {
            [8, 4, 2, 1].map(|by| (320 / by, 180 / by)).into_iter().find(|s| s.0 >= needed.0 && s.1 >= needed.1).unwrap_or((320, 180))
        }
    }

    #[test]
    fn clips_that_show_the_same_picture_read_it_once() {
        let mut p = Project::new(ProjectSettings { width: 64, height: 36, ..settings() });
        let m = p.add_media("film", MediaSource::File { path: "Z:/nowhere/film.mp4".into() });
        let film = std::sync::Arc::new(Shrinks::default());
        let mut rt = Runtime::for_project(&p);
        rt.set_video(m, film.clone());
        let (small, large) = (p.new_id(), p.new_id());
        p.add_video_track("The film").add(VideoEvent::new(small, m, Time::ZERO, s(2.0)));
        let close = PanCrop::new(Envelope::constant(rveg_video::CropRect::full(320, 180).zoom(2.0)));
        p.add_video_track("Behind it, closer").add(VideoEvent::new(large, m, Time::ZERO, s(1.0)).with_pan_crop(close));
        let asked = |p: &Project, at: f64| {
            film.0.lock().unwrap().clear();
            render_frame(p, &rt, p.settings.frame_rate.frame_at(s(at)), Quality::FULL);
            film.0.lock().unwrap().iter().map(|(_, size)| size.0).collect::<Vec<_>>()
        };
        assert_eq!(asked(&p, 0.5), [160], "one picture for both, the largest");
        assert_eq!(asked(&p, 1.5), [80], "alone, no larger than needed");
        // Not the same moment of the film.
        let mut q = p.clone();
        q.video_tracks[1].events[0].take_offset = s(3.0);
        assert_eq!(asked(&q, 0.5), [80, 160]);
        // What does not count in the picture changes nothing: its print would not say so.
        let mut q = p.clone();
        q.video_tracks[1].muted = true;
        assert_eq!(asked(&q, 0.5), [80]);
        let mut q = p.clone();
        let matte = q.video_tracks[1].id;
        let track = q.add_video_track("Masked");
        (track.muted, track.matte) = (true, Some(Matte { track: matte, kind: MatteKind::Luma, invert: false }));
        assert_eq!(asked(&q, 0.5), [80]);
    }

    /// A clip of ten seconds of [`Filmed`] in a project at 60, its missing frames made.
    fn filmed(num: u32, den: u32) -> (Project, Runtime) {
        let mut p = Project::new(ProjectSettings { frame_rate: FrameRate { num: 60, den: 1 }, ..settings() });
        let m = p.add_media("filmed", MediaSource::File { path: "Z:/nowhere/filmed.mp4".into() });
        let mut rt = Runtime::for_project(&p);
        rt.set_video(m, std::sync::Arc::new(Filmed(FrameRate { num, den })));
        let id = p.new_id();
        p.add_video_track("V1").add(VideoEvent::new(id, m, Time::ZERO, s(10.0)).with_resample(Resample::OpticalFlow));
        (p, rt)
    }

    /// The numbers shown over the frames `over`, each with where the clip exactly is.
    fn numbers(p: &Project, rt: &Runtime, over: std::ops::Range<i64>) -> Vec<(f64, f64)> {
        let e = &p.video_tracks[0].events[0];
        over.map(|f| {
            let local = p.settings.frame_rate.time_of_frame(f);
            let src = rt.shown(e);
            let shown = f64::from(red_at(p, rt, f));
            // What is attached to the clip follows the picture that is shown, made or not.
            let followed = Scene::new(p, rt).picture(src.as_ref(), e, local);
            assert!((followed - shown).abs() < 0.02, "frame {f}: {shown} shown, {followed} followed");
            (shown, source_position(src.as_ref(), e, local))
        })
        .collect()
    }

    fn is_whole(n: f64) -> bool {
        (n - n.round()).abs() < 0.005
    }

    #[test]
    fn frames_are_made_only_where_the_clip_has_too_few_of_its_own() {
        let cases = [
            (600, 1, 1.0, false), (600, 1, 0.37, false), (600, 1, 0.15, false), (600, 1, 0.1, false), (600, 1, 0.09, true), (600, 1, 0.02, true),
            (240, 1, 0.3, false), (240, 1, 0.25, false), (240, 1, 0.2, true),
            (120, 1, 0.55, false), (120, 1, 0.5, false), (120, 1, 0.4, true),
            (60, 1, 1.0, false), (60, 1, 1.3, false), (60, 1, 0.9, true),
            // A clip that has less than the project to begin with, and one all but at its rate.
            (30, 1, 1.0, true), (30, 1, 2.0, false), (60_000, 1001, 1.0, false),
        ];
        for (num, den, speed, made) in cases {
            let (mut p, rt) = filmed(num, den);
            // It does not go backwards faster than its own speed.
            for sign in [1.0, -1.0].into_iter().filter(|sign| sign * speed >= -1.0) {
                let e = &mut p.video_tracks[0].events[0];
                // Half a frame of the media further, where the nearest one is the least certain.
                e.take_offset = s(5.0 + 0.5 / rt.shown(e).frame_rate().fps());
                e.velocity = Some(Envelope::constant(sign * speed));
                let shown = numbers(&p, &rt, 0..60);
                let some = shown.iter().any(|(n, _)| !is_whole(*n));
                assert_eq!(some, made, "{num}/{den} at {speed}: {shown:?}");
                for (n, exact) in &shown {
                    assert!((n - exact).abs() < if made { 0.02 } else { 0.501 }, "{num}/{den} at {speed}: {n} for {exact}");
                }
                // None is shown twice, none is stepped over at the slowest they allow.
                let steps: Vec<f64> = shown.windows(2).map(|w| sign * (w[1].0 - w[0].0)).collect();
                assert!(steps.iter().all(|d| *d > 0.01 || den != 1), "{num}/{den} at {speed}: {steps:?}");
                // The playback rate does the same as the velocity.
                if sign > 0.0 {
                    let e = &mut p.video_tracks[0].events[0];
                    (e.velocity, e.playback_rate) = (None, speed);
                    assert_eq!(numbers(&p, &rt, 0..60).iter().any(|(n, _)| !is_whole(*n)), made, "{num}/{den} at the rate {speed}");
                    p.video_tracks[0].events[0].playback_rate = 1.0;
                }
            }
        }
    }

    #[test]
    fn along_a_ramp_frames_are_made_as_long_as_it_is_too_slow() {
        let (mut p, rt) = filmed(600, 1);
        // Down from its own speed to 2 %, then back up: too slow below 10 %.
        let ramp = Envelope::constant(1.0).key(s(0.5), 1.0, Curve::Smooth).key(s(1.5), 0.02, Curve::Smooth).key(s(2.0), 0.02, Curve::Smooth).key(s(3.0), 1.0, Curve::Smooth);
        p.video_tracks[0].events[0].velocity = Some(ramp);
        let shown = numbers(&p, &rt, 0..200);
        let e = &p.video_tracks[0].events[0];
        let slow = |f: usize| e.speed(p.settings.frame_rate.time_of_frame(f as i64)) < 0.099;
        let made = shown.iter().filter(|(n, _)| !is_whole(*n)).count();
        assert!(made > 30, "{made} made");
        for (f, (n, exact)) in shown.iter().enumerate() {
            assert!(slow(f) || is_whole(*n), "frame {f}: {n} was made at {}", e.speed(p.settings.frame_rate.time_of_frame(f as i64)));
            assert!((n - exact).abs() < if slow(f) { 0.02 } else { 0.501 }, "frame {f}: {n} for {exact}");
        }
        // On either side of the limit, it neither goes back nor jumps.
        assert!(shown.windows(2).all(|w| w[1].0 > w[0].0 && (w[1].0 - w[0].0) - (w[1].1 - w[0].1) < 1.01));
        assert!(e.lacks_frames(600.0, 60.0) && !e.lacks_frames(6000.0, 60.0));
        assert!(repeats_frames(&rt, e, 60.0) && !repeats_frames(&rt, e, 10.0));
        // Standing still, it stays on the picture it stopped at; and it is short of none.
        p.video_tracks[0].events[0].velocity = Some(Envelope::constant(1.0).key(s(0.5), 1.0, Curve::Hold).key(s(1.0), 0.0, Curve::Hold));
        let shown = numbers(&p, &rt, 60..90);
        assert!(shown.iter().all(|(n, _)| (n - shown[0].0).abs() < 1e-3 && is_whole(*n)), "{shown:?}");
        assert!(!p.video_tracks[0].events[0].lacks_frames(600.0, 60.0));
        // Between two fast points, one way then the other, it is slow in the middle.
        p.video_tracks[0].events[0].velocity = Some(Envelope::constant(1.0).key(s(1.0), -1.0, Curve::Linear));
        assert!(p.video_tracks[0].events[0].lacks_frames(600.0, 60.0));
        // A point past the end of the clip changes nothing on it.
        let e = &mut p.video_tracks[0].events[0];
        (e.length, e.velocity) = (s(1.0), Some(Envelope::constant(1.0).key(s(1.5), 1.0, Curve::Linear).key(s(9.0), 0.01, Curve::Linear)));
        assert!(!e.lacks_frames(600.0, 60.0));
    }

    fn red_at(p: &Project, rt: &Runtime, frame: i64) -> f32 {
        render_frame(p, rt, frame, Quality::FULL).get(16, 9).r * 1000.0
    }

    #[test]
    fn velocity_drives_the_source_frame() {
        let (mut p, rt, m) = counter_project();
        let (tid, eid) = (p.new_id(), p.new_id());
        let mut track = VideoTrack::new(tid, "V1");
        // 1 s at 100 %, then 1 s at 50 %, then 1 s at −100 %.
        track.add(VideoEvent::new(eid, m, Time::ZERO, s(3.0)).with_resample(Resample::Nearest).with_velocity(Envelope::from_keys([
            Keyframe::at(0.0, 1.0, Curve::Hold),
            Keyframe::at(1.0, 0.5, Curve::Hold),
            Keyframe::at(2.0, -1.0, Curve::Hold),
        ])));
        p.video_tracks.push(track);
        assert!((red_at(&p, &rt, 15) - 15.0).abs() < 0.01); // 0.5 s → frame 15
        assert!((red_at(&p, &rt, 45) - 37.0).abs() < 0.01); // 1 s + 0.5 s × 50 % = 1.25 s → frame 37
        assert!((red_at(&p, &rt, 75) - 30.0).abs() < 0.01); // 1.5 s − 0.5 s = 1 s → frame 30
    }

    /// Echo averages the frames just before (none before the clip starts), its mix weighs the
    /// echoes; a choppy frame rate holds each frame of the lower rate.
    #[test]
    fn effects_of_time_read_the_clip_at_other_instants() {
        let (mut p, rt, m) = counter_project();
        let (tid, eid) = (p.new_id(), p.new_id());
        let echo = PluginRef::new("rveg.echo", values([("count", 2.0.into()), ("delay", (1.0 / 30.0).into()), ("intensity", 100.0.into()), ("decay", 100.0.into())]));
        let mut track = VideoTrack::new(tid, "V1");
        track.add(VideoEvent::new(eid, m, Time::ZERO, s(3.0)).with_resample(Resample::Nearest).with_fx(echo));
        p.video_tracks.push(track);
        assert!((red_at(&p, &rt, 20) - 19.0).abs() < 0.01, "(20 + 19 + 18) / 3");
        assert!((red_at(&p, &rt, 0) - 0.0).abs() < 0.01 && (red_at(&p, &rt, 1) - 0.5).abs() < 0.01, "no echo before the start");
        p.video_tracks[0].events[0].fx[0].params.insert("mix".into(), 50.0.into());
        assert!((red_at(&p, &rt, 20) - (20.0 + 0.5 * 19.0 + 0.5 * 18.0) / 2.0).abs() < 0.01);
        p.video_tracks[0].events[0].fx[0] = PluginRef::new("rveg.choppy", values([("rate", 10.0.into())]));
        let frames: Vec<f32> = (0..7).map(|f| red_at(&p, &rt, f).round()).collect();
        assert_eq!(frames, [0.0, 0.0, 0.0, 3.0, 3.0, 3.0, 6.0]);
    }

    /// A video wall with a delay shows the clip a moment later on each next screen (its first
    /// frame before the start), and mixes like any effect.
    #[test]
    fn a_delayed_video_wall_shows_each_screen_a_moment_later() {
        let (mut p, rt, m) = counter_project();
        let (tid, eid) = (p.new_id(), p.new_id());
        let wall = PluginRef::new("rveg.video_wall", values([("rows", 1.0.into()), ("gap", 0.0.into()), ("delay", (5.0 / 30.0).into())]));
        let mut track = VideoTrack::new(tid, "V1");
        track.add(VideoEvent::new(eid, m, Time::ZERO, s(3.0)).with_resample(Resample::Nearest).with_fx(wall));
        p.video_tracks.push(track);
        let screens = |p: &Project, frame: i64| {
            let f = render_frame(p, &rt, frame, Quality::FULL);
            [(f.get(8, 9).r * 1000.0).round(), (f.get(24, 9).r * 1000.0).round()]
        };
        assert_eq!(screens(&p, 20), [20.0, 15.0]);
        assert_eq!(screens(&p, 2), [2.0, 0.0], "before the start: the first frame");
        p.video_tracks[0].events[0].fx[0].params.insert("mix".into(), 50.0.into());
        let [now, mixed] = screens(&p, 20);
        assert_eq!(now, 20.0);
        assert!((mixed - 17.5).abs() <= 0.5, "{mixed}");
        // Without a delay, every screen shows the same instant.
        p.video_tracks[0].events[0].fx[0].params.insert("delay".into(), 0.0.into());
        assert_eq!(screens(&p, 20), [20.0, 20.0]);
    }

    /// The background of a title that moves, with a motion blur: one large picture for each instant, all the same.
    #[test]
    fn a_plain_color_costs_no_picture() {
        let mut p = Project::new(ProjectSettings { motion_blur: Some(MotionBlur::new(0.5)), ..settings() });
        let generator = PluginRef::new("rveg.gen.solid", values([("color", [0.2, 0.4, 0.6, 1.0].into())]));
        let color = p.add_media("solid", MediaSource::VideoGenerator { generator, width: 1920, height: 1080 });
        let (tid, eid) = (p.new_id(), p.new_id());
        let mut track = VideoTrack::new(tid, "V1");
        let mut e = VideoEvent::new(eid, color, Time::ZERO, s(2.0));
        e.pan_crop = Some(PanCrop::new(Envelope::from_keys([(0.0, 1920), (1.0, 960)].map(|(t, w)| Keyframe::new(s(t), CropRect::full(w, w * 9 / 16), Curve::Linear)))));
        track.add(e);
        p.video_tracks.push(track);
        let rt = Runtime::for_project(&p);
        let node = plan_frame(&p, &rt, 10, Quality::FULL);
        assert_eq!((node.weight(), node.working()), (0, 5 * 16 * 1920 * 1080));
        let c = run(node).get(16, 9);
        assert!((c.r - 0.2).abs() < 1e-4 && (c.g - 0.4).abs() < 1e-4 && (c.b - 0.6).abs() < 1e-4, "{c:?}");
    }

    /// An adjustment clip's effects apply to what lies beneath it, for its length, with its
    /// opacity; over nothing, nothing.
    #[test]
    fn an_adjustment_clip_changes_the_tracks_below() {
        let mut p = Project::new(settings());
        let orange = solid(&mut p, [1.0, 0.6, 0.2, 1.0]);
        let adj = p.add_media("adj", MediaSource::VideoGenerator { generator: PluginRef::new(rveg_video::generator::ADJUSTMENT_ID, values([])), width: 32, height: 18 });
        assert!(p.is_adjustment(adj) && !p.is_adjustment(orange));
        let ids: Vec<Id> = (0..4).map(|_| p.new_id()).collect();
        let mut top = VideoTrack::new(ids[0], "Adjustments");
        top.add(VideoEvent::new(ids[1], adj, Time::ZERO, s(2.0)).with_fx(PluginRef::new("rveg.invert", values([("amount", 1.0.into())]))));
        let mut bottom = VideoTrack::new(ids[2], "Bottom");
        bottom.add(VideoEvent::new(ids[3], orange, Time::ZERO, s(1.0)));
        p.video_tracks = vec![top, bottom];
        let rt = Runtime::for_project(&p);
        let at = |p: &Project, t: f64| render_at(p, &rt, s(t), Quality::FULL).get(5, 5);
        let c = at(&p, 0.5);
        assert!((c.r - 0.0).abs() < 1e-4 && (c.g - 0.4).abs() < 1e-4 && (c.b - 0.8).abs() < 1e-4, "the orange inverted: {c:?}");
        assert_eq!(at(&p, 1.5), Rgba::BLACK, "nothing beneath: nothing to adjust");
        p.video_tracks[0].events[0].opacity = 0.5.into();
        assert!((at(&p, 0.5).g - 0.5).abs() < 1e-4, "half the effect");
        // Alone (the libraries' pictures), it changes the tracks beneath its own.
        let e = p.video_tracks[0].events[0].clone();
        assert!((render_event(&p, &rt, &e, s(0.5), Quality::FULL).get(5, 5).g - 0.2).abs() < 1e-4, "half the inverted orange, as a layer");
        assert_eq!(render_beneath(&p, &rt, e.id, s(0.5), Quality::FULL).get(5, 5), Rgba::rgb(1.0, 0.6, 0.2));
    }

    #[test]
    fn blend_resampling_mixes_neighbour_frames() {
        let (mut p, rt, m) = counter_project();
        let (tid, eid) = (p.new_id(), p.new_id());
        let mut track = VideoTrack::new(tid, "V1");
        track.add(VideoEvent::new(eid, m, Time::ZERO, s(2.0)).with_velocity(Envelope::constant(0.5)));
        p.video_tracks.push(track);
        // By default, the frame that covers the instant: frame 1 at 50 % → source 0.5 → frame 0.
        assert!(red_at(&p, &rt, 1).abs() < 0.01);
        // Blending chosen: half frame 0, half frame 1.
        p.video_tracks[0].events[0].resample = Resample::Blend;
        assert!((red_at(&p, &rt, 1) - 0.5).abs() < 0.01);
    }

    #[test]
    fn overlap_creates_a_transition() {
        let mut p = Project::new(settings());
        let red = solid(&mut p, [1.0, 0.0, 0.0, 1.0]);
        let blue = solid(&mut p, [0.0, 0.0, 1.0, 1.0]);
        let ids: Vec<Id> = (0..3).map(|_| p.new_id()).collect();
        let mut track = VideoTrack::new(ids[0], "V1");
        track.add(VideoEvent::new(ids[1], red, Time::ZERO, s(2.0)));
        track.add(VideoEvent::new(ids[2], blue, s(1.0), s(2.0)));
        p.video_tracks.push(track);
        let rt = Runtime::for_project(&p);
        let mid = render_at(&p, &rt, s(1.5), Quality::FULL).get(5, 5);
        assert!((mid.r - 0.5).abs() < 1e-3 && (mid.b - 0.5).abs() < 1e-3, "default crossfade");
        assert_eq!(render_at(&p, &rt, s(0.5), Quality::FULL).get(5, 5), Rgba::rgb(1.0, 0.0, 0.0));
        assert_eq!(render_at(&p, &rt, s(2.5), Quality::FULL).get(5, 5), Rgba::rgb(0.0, 0.0, 1.0));
        // Linear wipe chosen: at mid-course, left = new frame, right = old one.
        p.video_tracks[0].events[1].transition = Some(PluginRef::new("rveg.linear_wipe", values([("feather", 0.0.into())])));
        let f = render_at(&p, &rt, s(1.5), Quality::FULL);
        assert!(f.get(2, 9).b > 0.99 && f.get(29, 9).r > 0.99);
    }

    #[test]
    fn progress_points_pause_and_reshape_a_transition() {
        let mut p = Project::new(settings());
        let red = solid(&mut p, [1.0, 0.0, 0.0, 1.0]);
        let blue = solid(&mut p, [0.0, 0.0, 1.0, 1.0]);
        let ids: Vec<Id> = (0..3).map(|_| p.new_id()).collect();
        let mut track = VideoTrack::new(ids[0], "V1");
        track.add(VideoEvent::new(ids[1], red, Time::ZERO, s(2.0)));
        let mut b = VideoEvent::new(ids[2], blue, s(1.0), s(2.0));
        // Linear to 50 % at a quarter, a pause until three quarters, then linear to the end.
        b.transition_curve = Curve::Linear;
        b.transition_keys = vec![ProgressKey::new(0.25, 0.5, Curve::Linear), ProgressKey::new(0.75, 0.5, Curve::Linear)];
        track.add(b);
        p.video_tracks.push(track);
        let rt = Runtime::for_project(&p);
        let blue_at = |p: &Project, t: f64| render_at(p, &rt, s(t), Quality::FULL).get(5, 5).b;
        assert!((blue_at(&p, 1.125) - 0.25).abs() < 1e-3);
        for t in [1.25, 1.4, 1.6, 1.74] {
            assert!((blue_at(&p, t) - 0.5).abs() < 1e-3, "paused at 50 % ({t} s): {}", blue_at(&p, t));
        }
        assert!((blue_at(&p, 1.875) - 0.75).abs() < 1e-3);
        // The points follow the overlap when it changes: twice as long, the pause starts at 1.5 s.
        p.video_tracks[0].events[0].length = s(3.0);
        assert!((blue_at(&p, 1.5) - 0.5).abs() < 1e-3 && (blue_at(&p, 1.25) - 0.25).abs() < 1e-3);
    }

    #[test]
    fn a_fade_can_play_a_transition_from_and_to_black() {
        let mut p = Project::new(settings());
        let white = solid(&mut p, [1.0; 4]);
        let ids: Vec<Id> = (0..2).map(|_| p.new_id()).collect();
        let mut track = VideoTrack::new(ids[0], "V1");
        let mut e = VideoEvent::new(ids[1], white, Time::ZERO, s(4.0)).with_fades(Fade::new(s(1.0), Curve::Linear), Fade::new(s(1.0), Curve::Linear));
        e.fade_in_transition = Some(PluginRef::new("rveg.linear_wipe", values([("feather", 0.0.into())])));
        e.fade_out_transition = Some(PluginRef::new("rveg.linear_wipe", values([("feather", 0.0.into())])));
        track.add(e);
        p.video_tracks.push(track);
        let rt = Runtime::for_project(&p);
        let at = |t: f64| render_at(&p, &rt, s(t), Quality::FULL);
        // Halfway through the fade-in, the wipe has uncovered half of the clip; black elsewhere.
        let f = at(0.5);
        assert!(f.get(2, 9).r > 0.99 && f.get(29, 9).r < 0.01, "wipe in: {:?} {:?}", f.get(2, 9), f.get(29, 9));
        assert_eq!(at(2.0).get(29, 9), Rgba::WHITE, "after the fade-in, the clip");
        let f = at(3.5);
        assert!(f.get(2, 9).r < 0.01 && f.get(29, 9).r > 0.99, "wipe out: {:?} {:?}", f.get(2, 9), f.get(29, 9));
        // Without a transition, a plain fade again.
        p.video_tracks[0].events[0].fade_in_transition = None;
        assert!((render_at(&p, &rt, s(0.5), Quality::FULL).get(2, 9).r - 0.5).abs() < 1e-3);
    }

    #[test]
    fn fades_and_track_stacking() {
        let mut p = Project::new(settings());
        let white = solid(&mut p, [1.0; 4]);
        let ids: Vec<Id> = (0..4).map(|_| p.new_id()).collect();
        let mut top = VideoTrack::new(ids[0], "Top");
        top.opacity = 0.5.into();
        top.add(VideoEvent::new(ids[1], white, Time::ZERO, s(1.0)));
        let mut bottom = VideoTrack::new(ids[2], "Bottom");
        bottom.add(VideoEvent::new(ids[3], white, Time::ZERO, s(2.0)).with_fades(Fade::new(s(1.0), Curve::Linear), Fade::NONE));
        p.video_tracks.push(top);
        p.video_tracks.push(bottom);
        let rt = Runtime::for_project(&p);
        // t = 0.5 s: background at 50 % (fade), then white at 50 % opacity on top → 0.75.
        assert!((render_at(&p, &rt, s(0.5), Quality::FULL).get(1, 1).r - 0.75).abs() < 1e-3);
        assert_eq!(render_at(&p, &rt, s(5.0), Quality::FULL).get(1, 1), Rgba::BLACK);

        // Solo on the top track: the background disappears (white at 50 % over black); on the
        // bottom one: only the background remains (fade at 50 %). Mute wins over solo.
        let at = |p: &Project| render_at(p, &rt, s(0.5), Quality::FULL).get(1, 1).r;
        p.video_tracks[0].solo = true;
        assert!((at(&p) - 0.5).abs() < 1e-3);
        p.video_tracks[0].solo = false;
        p.video_tracks[1].solo = true;
        assert!((at(&p) - 0.5).abs() < 1e-3);
        p.video_tracks[1].muted = true;
        assert!(at(&p) < 1e-3, "the only solo track is muted: nothing");
    }

    /// A clip's blend mode mixes it with the tracks below (not with black when there are none),
    /// its opacity comes first, its track's mode after; old projects keep their track mode.
    #[test]
    fn clip_blend_modes_and_opacity_mix_with_the_tracks_below() {
        let mut p = Project::new(settings());
        let (grey, orange) = (solid(&mut p, [0.5, 0.5, 0.5, 1.0]), solid(&mut p, [1.0, 0.6, 0.2, 1.0]));
        let ids: Vec<Id> = (0..4).map(|_| p.new_id()).collect();
        let mut top = VideoTrack::new(ids[0], "Top");
        let mut e = VideoEvent::new(ids[1], grey, Time::ZERO, s(2.0));
        e.blend = BlendMode::Multiply;
        top.add(e);
        let mut bottom = VideoTrack::new(ids[2], "Bottom");
        bottom.add(VideoEvent::new(ids[3], orange, Time::ZERO, s(1.0)));
        p.video_tracks = vec![top, bottom];
        let rt = Runtime::for_project(&p);
        let at = |p: &Project, t: f64| render_at(p, &rt, s(t), Quality::FULL).get(1, 1);
        let c = at(&p, 0.5);
        assert!((c.r - 0.5).abs() < 1e-4 && (c.g - 0.3).abs() < 1e-4 && (c.b - 0.1).abs() < 1e-4, "grey × orange: {c:?}");
        // Over nothing (the bottom clip has ended), a mode leaves the clip as it is.
        assert!((at(&p, 1.5).r - 0.5).abs() < 1e-4);
        // At 50 % opacity: halfway between the orange and the multiplied picture.
        p.video_tracks[0].events[0].opacity = 0.5.into();
        assert!((at(&p, 0.5).g - 0.45).abs() < 1e-4);
        // Screen on the track after the clip's own mode: the multiplied picture, screened.
        p.video_tracks[0].events[0].opacity = 1.0.into();
        p.video_tracks[0].blend = BlendMode::Screen;
        let g = 1.0 - (1.0 - 0.3f32) * (1.0 - 0.6);
        assert!((at(&p, 0.5).g - g).abs() < 1e-4);
        // An opaque clip at full opacity in normal mode writes nothing more in the project.
        let json = serde_json::to_string(&p.video_tracks[0].events[0]).unwrap();
        assert!(json.contains("\"blend\":\"multiply\"") && !json.contains("opacity"), "{json}");
        // A track saved before the 26 modes and the mattes.
        let mut saved = serde_json::to_value(VideoTrack::new(ids[0], "V")).unwrap();
        assert!(saved.get("matte").is_none());
        saved["blend"] = "screen".into();
        let old: VideoTrack = serde_json::from_value(saved).unwrap();
        assert_eq!((old.blend, old.matte), (BlendMode::Screen, None));
    }

    /// A track shows only where its matte track's picture says, alpha or brightness, inverted or
    /// not; the matte track itself is hidden, and muting it shows the track whole.
    #[test]
    fn a_track_matte_cuts_out_the_track_and_hides_itself() {
        let mut p = Project::new(settings());
        let (white, red, blue) = (solid(&mut p, [1.0; 4]), solid(&mut p, [1.0, 0.0, 0.0, 1.0]), solid(&mut p, [0.0, 0.0, 1.0, 1.0]));
        let ids: Vec<Id> = (0..6).map(|_| p.new_id()).collect();
        // The matte: a white square on the left half of the frame, transparent elsewhere.
        let mut matte = VideoTrack::new(ids[0], "Matte");
        let left = PanCrop::new(Envelope::constant(rveg_video::CropRect::full(32, 18).zoom(0.5).centered_at(32.0, 9.0)));
        matte.add(VideoEvent::new(ids[1], white, Time::ZERO, s(1.0)).with_pan_crop(left));
        let mut fill = VideoTrack::new(ids[2], "Fill");
        fill.add(VideoEvent::new(ids[3], red, Time::ZERO, s(1.0)));
        fill.matte = Some(Matte { track: ids[0], kind: MatteKind::Alpha, invert: false });
        let mut bottom = VideoTrack::new(ids[4], "Bottom");
        bottom.add(VideoEvent::new(ids[5], blue, Time::ZERO, s(1.0)));
        p.video_tracks = vec![matte, fill, bottom];
        let rt = Runtime::for_project(&p);
        let frame = |p: &Project| render_at(p, &rt, s(0.5), Quality::FULL);
        let (inside, outside) = ((8, 9), (24, 9));
        let f = frame(&p);
        assert_eq!((f.get(inside.0, inside.1), f.get(outside.0, outside.1)), (Rgba::rgb(1.0, 0.0, 0.0), Rgba::rgb(0.0, 0.0, 1.0)), "red inside the matte, the blue track outside, no white");
        p.video_tracks[1].matte.as_mut().unwrap().invert = true;
        let f = frame(&p);
        assert_eq!((f.get(inside.0, inside.1), f.get(outside.0, outside.1)), (Rgba::rgb(0.0, 0.0, 1.0), Rgba::rgb(1.0, 0.0, 0.0)));
        // Brightness: the transparent part of the matte is black, so the same cut-out.
        p.video_tracks[1].matte = Some(Matte { track: ids[0], kind: MatteKind::Luma, invert: false });
        assert_eq!(frame(&p).get(outside.0, outside.1), Rgba::rgb(0.0, 0.0, 1.0));
        assert!(is_matte(&p, ids[0]) && !is_matte(&p, ids[2]));
        p.video_tracks[0].muted = true;
        assert_eq!(frame(&p).get(outside.0, outside.1), Rgba::rgb(1.0, 0.0, 0.0), "matte muted: the track shows whole");
        // The matte track gone: the track shows whole too.
        p.video_tracks[0].muted = false;
        p.video_tracks.remove(0);
        assert_eq!(frame(&p).get(outside.0, outside.1), Rgba::rgb(1.0, 0.0, 0.0));
    }

    #[test]
    fn grades_apply_per_event_track_and_output_and_compare_splits_the_image() {
        use rveg_video::color::{Grade, Wheel};
        let mut p = Project::new(settings());
        let grey = solid(&mut p, [0.5, 0.5, 0.5, 1.0]);
        let (tid, eid) = (p.new_id(), p.new_id());
        let mut track = VideoTrack::new(tid, "V1");
        let g = Grade { exposure: Envelope::constant(1.0), ..Grade::default() };
        track.add(VideoEvent { grade: Some(g), ..VideoEvent::new(eid, grey, Time::ZERO, s(2.0)) });
        p.video_tracks.push(track);
        let rt = Runtime::for_project(&p);
        let at = |p: &Project, q: Quality, x: u32| render_at(p, &rt, s(0.5), q).get(x, 4);
        // One more stop: 0.5 → 0.5 × 2^(1/2.4) ≈ 0.667 (gamma 2.4).
        let brighter = at(&p, Quality::FULL, 4);
        assert!((brighter.r - 0.667).abs() < 0.01 && (brighter.r - brighter.b).abs() < 1e-4, "{brighter:?}");
        // Before / after: the left half without grading.
        let split = Quality { compare: Some(0.5), ..Quality::FULL };
        assert!((at(&p, split, 4).r - 0.5).abs() < 1e-4);
        assert!((at(&p, split, 28).r - brighter.r).abs() < 1e-4);
        // Disabled: nothing.
        p.video_tracks[0].events[0].grade.as_mut().unwrap().enabled = false;
        assert!((at(&p, Quality::FULL, 4).r - 0.5).abs() < 1e-4);
        // Track then output: a gain towards red, then the desaturated output.
        p.video_tracks[0].grade = Some(Grade { gain: Envelope::constant(Wheel { x: -0.1, y: 0.6, master: 0.0 }), ..Grade::default() });
        let warm = at(&p, Quality::FULL, 4);
        assert!(warm.r > 0.52 && warm.b < 0.49, "{warm:?}");
        p.video_output_grade = Some(Grade { saturation: Envelope::constant(0.0), ..Grade::default() });
        let out = at(&p, Quality::FULL, 4);
        assert!((out.r - out.g).abs() < 1e-4 && (out.g - out.b).abs() < 1e-4, "{out:?}");
        // The file keeps everything.
        let back = crate::document::from_json(&crate::document::to_json(&p)).unwrap();
        assert_eq!(back, p);
        // Cutting the event keeps its color grade on both sides.
        p.video_tracks[0].events[0].grade.as_mut().unwrap().enabled = true;
        crate::edit::split(&mut p, eid, s(1.0));
        assert!(p.video_tracks[0].events.iter().all(|e| e.grade.as_ref().is_some_and(|g| (g.exposure.value_at(Time::ZERO) - 1.0).abs() < 1e-6)));
    }

    #[test]
    fn a_shot_is_matched_to_another_through_its_grade() {
        use rveg_video::color::{Grade, Wheel};
        let mut p = Project::new(settings());
        let warm = solid(&mut p, [0.62, 0.45, 0.28, 1.0]);
        let cool = solid(&mut p, [0.3, 0.42, 0.55, 1.0]);
        let (tid, a, b) = (p.new_id(), p.new_id(), p.new_id());
        let mut track = VideoTrack::new(tid, "V1");
        track.add(VideoEvent::new(a, warm, Time::ZERO, s(1.0)));
        // The reference already has its grade: it is its graded frame that we aim for.
        let look = Grade { gain: Envelope::constant(Wheel { x: 0.0, y: 0.2, master: 0.1 }), ..Grade::default() };
        track.add(VideoEvent { grade: Some(look), ..VideoEvent::new(b, cool, s(1.0), s(1.0)) });
        p.video_tracks.push(track);
        let rt = Runtime::for_project(&p);
        let reference = edit::video_event(&p, b).unwrap().clone();
        let target = ColorStats::of(&event_graded(&rt, &reference, s(1.5), SAMPLE, None)).unwrap();
        let shot = edit::video_event(&p, a).unwrap().clone();
        let (local, m) = match_event(&rt, &shot, s(0.5), &target).unwrap();
        assert_eq!(local, s(0.5));
        assert!(m.after < m.before / 10.0, "{m:?}");
        let mut g = Grade::default();
        (g.lift, g.gamma, g.gain, g.saturation) = (Envelope::constant(m.lift), Envelope::constant(m.gamma), Envelope::constant(m.gain), Envelope::constant(m.saturation));
        edit::video_event_mut(&mut p, a).unwrap().grade = Some(g);
        let (got, want) = (render_at(&p, &rt, s(0.5), Quality::FULL).get(8, 8), render_at(&p, &rt, s(1.5), Quality::FULL).get(8, 8));
        for (x, y) in [(got.r, want.r), (got.g, want.g), (got.b, want.b)] {
            assert!((x - y).abs() < 0.01, "matched shot {got:?}, reference {want:?}");
        }
        // Outside the event, the time is brought back inside.
        assert_eq!(match_event(&rt, &shot, s(9.0), &target).unwrap().0, s(1.0) - Time(1));
    }

    #[test]
    fn correction_layers_render_in_preview_and_export_and_show_their_mask() {
        use rveg_video::color::Grade;
        use rveg_video::secondary::{Layer, MaskStyle, MaskView, Window, WindowKind};
        let mut p = Project::new(settings());
        let red = solid(&mut p, [0.8, 0.2, 0.15, 1.0]);
        let (tid, eid) = (p.new_id(), p.new_id());
        let mut track = VideoTrack::new(tid, "V1");
        // An elliptical window at the center, which desaturates.
        let layer = Layer { windows: vec![Window::new(WindowKind::Ellipse)], correction: Grade { saturation: Envelope::constant(0.0), ..Grade::default() }, ..Layer::default() };
        track.add(VideoEvent { grade: Some(Grade { layers: vec![layer], ..Grade::default() }), ..VideoEvent::new(eid, red, Time::ZERO, s(2.0)) });
        p.video_tracks.push(track);
        let rt = Runtime::for_project(&p);
        let full = render_at(&p, &rt, s(0.5), Quality::FULL);
        let (centre, corner) = (full.get(16, 9), full.get(0, 0));
        assert!((centre.r - centre.g).abs() < 1e-3, "desaturated center: {centre:?}");
        assert!((corner.r - 0.8).abs() < 1e-4, "untouched corner: {corner:?}");
        // The ½ preview gives the same thing, reduced.
        let half = render_at(&p, &rt, s(0.5), Quality::preview(0.5));
        assert!((half.get(8, 4).r - half.get(8, 4).g).abs() < 0.02);
        // Mask view: only for the targeted grade.
        let view = |slot| Quality { mask_view: Some((slot, MaskView { layer: 0, style: MaskStyle::Matte })), ..Quality::FULL };
        let matte = render_at(&p, &rt, s(0.5), view(GradeSlot::Event(eid)));
        assert!(matte.get(16, 9).r > 0.99 && matte.get(0, 0).r < 0.01);
        assert_eq!(render_at(&p, &rt, s(0.5), view(GradeSlot::Track(tid))), full, "the track has no layer");
        // The file keeps the layers.
        let back = crate::document::from_json(&crate::document::to_json(&p)).unwrap();
        assert_eq!(back, p);
    }

    #[test]
    fn effects_are_resolved_and_unknown_ones_ignored() {
        let mut p = Project::new(settings());
        let grey = solid(&mut p, [0.25, 0.25, 0.25, 1.0]);
        let (tid, eid) = (p.new_id(), p.new_id());
        let mut track = VideoTrack::new(tid, "V1");
        track.add(
            VideoEvent::new(eid, grey, Time::ZERO, s(1.0))
                .with_fx(PluginRef::new("rveg.invert", Default::default()))
                .with_fx(PluginRef::new("plugin.that.does.not.exist", Default::default())),
        );
        p.video_tracks.push(track);
        let rt = Runtime::for_project(&p);
        assert!((render_at(&p, &rt, s(0.5), Quality::FULL).get(4, 4).r - 0.75).abs() < 1e-4);
        p.video_tracks[0].events[0].fx[0].enabled = false;
        assert!((render_at(&p, &rt, s(0.5), Quality::FULL).get(4, 4).r - 0.25).abs() < 1e-4);
    }

    #[test]
    fn what_an_effect_has_chosen_changes_at_its_keyframes() {
        let mut p = Project::new(settings());
        let grey = solid(&mut p, [0.25, 0.25, 0.25, 1.0]);
        let (tid, eid) = (p.new_id(), p.new_id());
        let mut track = VideoTrack::new(tid, "V1");
        let modes = Envelope::from_keys([(0.0, 0.0), (0.4, 1.0)].map(|(t, v)| rveg_core::Keyframe::at(t, v, rveg_core::Curve::Hold)));
        track.add(VideoEvent::new(eid, grey, s(1.0), s(1.0)).with_fx(PluginRef::new("rveg.luma_key", values([("remove", rveg_core::ParamValue::Float(modes.clone())), ("amount", 0.5.into()), ("softness", 0.0.into())]))));
        p.video_tracks.push(track);
        let rt = Runtime::for_project(&p);
        let seen = |p: &Project, t: f64| render_at(p, &rt, s(t), Quality::FULL).get(4, 4).r;
        let now = [1.0, 1.36, 1.44, 1.9].map(|t| seen(&p, t));
        // As with each of the two all along.
        let mut of = |k: u32| {
            p.video_tracks[0].events[0].fx[0].params.insert("remove".into(), rveg_core::ParamValue::Choice(k));
            seen(&p, 1.5)
        };
        let (first, second) = (of(0), of(1));
        assert!((first - second).abs() > 0.2, "{first} {second}");
        assert_eq!(now, [first, first, second, second]);
    }

    #[test]
    fn a_drop_shadow_falls_outside_a_picture_in_picture() {
        let mut p = Project::new(settings());
        let white = solid(&mut p, [1.0, 1.0, 1.0, 1.0]);
        let (tid, eid) = (p.new_id(), p.new_id());
        let mut track = VideoTrack::new(tid, "V1");
        // Zoomed out twice: the picture takes the middle 16 × 9 pixels.
        let small = CropRect { width: 64.0, height: 36.0, ..CropRect::full(32, 18) };
        let shadow = values([("color", [1.0, 0.0, 0.0, 1.0].into()), ("opacity", 100.0.into()), ("distance", 3.0.into()), ("angle", 90.0.into()), ("softness", 0.0.into())]);
        track.add(
            VideoEvent::new(eid, white, Time::ZERO, s(1.0))
                .with_pan_crop(PanCrop::new(Envelope::constant(small)))
                .with_fx(PluginRef::new("rveg.invert", values([("amount", 0.5.into())])))
                .with_fx(PluginRef::new("rveg.drop_shadow", shadow)),
        );
        p.video_tracks.push(track);
        let rt = Runtime::for_project(&p);
        let f = render_at(&p, &rt, s(0.5), Quality::FULL);
        assert!((f.get(16, 9).r - 0.5).abs() < 1e-4, "the effect above the shadow works on the clip");
        let red = f.get(25, 9);
        assert!(red.r > 0.99 && red.g < 0.01, "the shadow falls 3 pixels to the right of the picture: {red:?}");
        assert_eq!(f.get(6, 9), Rgba::BLACK);
        assert_eq!(framed_from(&rt, &p.video_tracks[0].events[0].fx), 1);
    }

    /// A 2560 × 1100 video at so many frames per second, with a copy half as large.
    #[derive(Debug)]
    struct Rapid(u32);
    impl VideoSource for Rapid {
        fn size(&self) -> (u32, u32) {
            (2560, 1100)
        }
        fn frame_rate(&self) -> FrameRate {
            FrameRate::new(self.0, 1)
        }
        fn duration(&self) -> Option<Time> {
            Some(s(60.0))
        }
        fn copy_size(&self) -> Option<(u32, u32)> {
            Some((1280, 550))
        }
        fn frame(&self, _: i64) -> Frame {
            Frame::new(2560, 1100)
        }
    }

    #[test]
    fn a_clip_too_fast_for_its_original_plays_from_its_copy() {
        let (mut p, mut rt, m) = counter_project();
        (p.settings.width, p.settings.height, p.settings.frame_rate) = (2560, 1100, FrameRate::FPS_25);
        let id = p.new_id();
        p.add_video_track("V").add(VideoEvent::new(id, m, Time::ZERO, s(4.0)));
        let playback = Quality { copies: Copies::Enough, ..Quality::preview(1.0) };
        let mut copied = |fps: u32, velocity: Option<Envelope<f64>>, quality: Quality| {
            rt.set_video(m, std::sync::Arc::new(Rapid(fps)));
            p.video_tracks[0].events[0].velocity = velocity;
            reading(&p, &rt, 10, quality).copied
        };
        // The copy has half the pixels: it stands for the original only where that one cannot follow.
        assert!(!copied(60, None, playback));
        assert!(copied(600, None, playback));
        assert!(!copied(600, Some(Envelope::constant(0.25)), playback), "slowed down, it is read at 150 frames per second");
        // For the whole clip, so that it is as sharp all along.
        assert!(copied(600, Some(Envelope::ramp(s(2.0), 0.25, s(2.2), 4.0, Curve::Smooth)), playback));
        assert!(copied(60, Some(Envelope::constant(-8.0)), playback));
        // At rest and in an export, never.
        assert!(!copied(600, None, Quality::preview(1.0)));
    }

    #[test]
    fn preview_matches_full_render_downscaled() {
        let mut p = Project::new(ProjectSettings { width: 64, height: 36, ..settings() });
        let photo = p.add_media(
            "photo",
            MediaSource::VideoGenerator { generator: PluginRef::new("rveg.gen.landscape", Default::default()), width: 256, height: 144 },
        );
        let (tid, eid) = (p.new_id(), p.new_id());
        let mut track = VideoTrack::new(tid, "V1");
        let rect = CropRect::fill(256, 144, 16.0 / 9.0).zoom(1.5).centered_at(100.0, 60.0);
        track.add(
            VideoEvent::new(eid, photo, Time::ZERO, s(1.0))
                .with_pan_crop(PanCrop::new(Envelope::constant(rect)))
                .with_fx(PluginRef::new("rveg.gaussian_blur", values([("radius", 6.0.into())]))),
        );
        p.video_tracks.push(track);
        let rt = Runtime::for_project(&p);
        let full = render_at(&p, &rt, s(0.5), Quality::FULL).downscale(32, 18);
        let half = render_at(&p, &rt, s(0.5), Quality::preview(0.5));
        assert_eq!(half.size(), (32, 18));
        let err: f32 = half.pixels().iter().zip(full.pixels()).map(|(a, b)| (a.r - b.r).abs() + (a.g - b.g).abs()).sum::<f32>() / (32.0 * 18.0);
        assert!(err < 0.04, "mean preview/export difference: {err}");
    }

    #[test]
    fn pan_crop_and_motion_blur_render_in_parallel() {
        let mut settings = settings();
        settings.motion_blur = Some(MotionBlur::new(0.5));
        let mut p = Project::new(settings);
        let clock = p.add_media("clock", MediaSource::VideoGenerator { generator: PluginRef::new("rveg.gen.clock", Default::default()), width: 64, height: 36 });
        let (tid, eid) = (p.new_id(), p.new_id());
        let mut track = VideoTrack::new(tid, "V1");
        track.add(VideoEvent::new(eid, clock, Time::ZERO, s(1.0)).with_pan_crop(PanCrop::new(Envelope::ramp(
            Time::ZERO,
            CropRect::full(64, 36),
            s(1.0),
            CropRect::full(64, 36).zoom(2.0).rotated(20.0),
            Curve::Smooth,
        ))));
        p.video_tracks.push(track);
        let rt = Runtime::for_project(&p);
        let frames = render_frames(&p, &rt, &[0, 10, 20], Quality::FULL);
        assert_eq!(frames.len(), 3);
        assert!(frames.iter().all(|f| f.size() == (32, 18)));
        assert_ne!(frames[0], frames[2]);
        assert_eq!(frames[1], render_frame(&p, &rt, 10, Quality::FULL), "the parallel render is deterministic");
    }

    /// A clip of the moving texture, and its mean difference with the exact picture of a shutter: the
    /// texture averaged, as light, from `from` to `to` pixels, away from the edges.
    fn drift_project() -> (Project, Runtime) {
        let mut p = Project::new(ProjectSettings { width: 96, height: 54, ..settings() });
        let m = p.add_media("drift", MediaSource::VideoGenerator { generator: PluginRef::new("test.drift", Default::default()), width: 96, height: 54 });
        let mut reg = crate::Registry::builtin();
        reg.video_generators.push(std::sync::Arc::new(DriftGen));
        let mut rt = Runtime::new(std::sync::Arc::new(reg));
        rt.sync(&p);
        let id = p.new_id();
        p.add_video_track("V1").add(VideoEvent::new(id, m, Time::ZERO, s(2.0)));
        (p, rt)
    }

    fn off_shutter(f: &Frame, from: f32, to: f32) -> f32 {
        let exact = |x: u32, y: u32| {
            let light = (0..32).map(|k| drift_at(x, y, from + (to - from) * (k as f32 + 0.5) / 32.0).r.powf(2.4)).sum::<f32>() / 32.0;
            light.powf(1.0 / 2.4)
        };
        let inside = || (6..48).flat_map(|y| (16..80).map(move |x| (x, y)));
        inside().map(|(x, y)| (f.get(x, y).r - exact(x, y)).abs()).sum::<f32>() / inside().count() as f32
    }

    #[test]
    fn motion_blur_shows_on_any_video_as_a_camera_would() {
        let (mut p, rt) = drift_project();
        // The texture moves 2 px per frame of the source, at 30 frames per second as the project: one
        // frame of the source for each. Moved faster by its speed.
        let mut at = |speed: f64, resample: Resample, shutter: f32, frame: i64| {
            p.settings.motion_blur = Some(MotionBlur::new(shutter));
            let e = &mut p.video_tracks[0].events[0];
            (e.velocity, e.resample) = ((speed != 1.0).then(|| Envelope::constant(speed)), resample);
            render_frame(&p, &rt, frame, Quality::FULL)
        };
        for (speed, shutter) in [(1.0, 0.5), (1.0, 1.0), (4.0, 0.5), (4.0, 1.0)] {
            for resample in [Resample::Nearest, Resample::Blend, Resample::OpticalFlow, Resample::Ai] {
                let (made, start) = (at(speed, resample, shutter, 3), 6.0 * speed as f32);
                let off = off_shutter(&made, start, start + 2.0 * speed as f32 * shutter);
                assert!(off < 0.004, "{speed} {shutter} {resample:?}: {off}");
                assert!(off_shutter(&made, start, start) > 2.0 * off, "it is blurred");
            }
        }
        // Slowed down, whole frames keep their pace (frame 3 at 50 %: frame 1 of the source) and
        // leave the trail of their speed; the flow gives the frame between.
        let off = off_shutter(&at(0.5, Resample::Nearest, 1.0, 3), 2.0, 3.0);
        assert!(off < 0.004, "whole frames in slow motion: {off}");
        let off = off_shutter(&at(0.5, Resample::OpticalFlow, 1.0, 3), 3.0, 4.0);
        assert!(off < 0.004, "slow motion along the flow: {off}");
        // Frozen: sharp.
        assert!(off_shutter(&at(0.0, Resample::Nearest, 1.0, 3), 0.0, 0.0) < 1e-4);
        // In reverse from the first second (frame 30 of the source), and on the last frame of the
        // media, which has none after it.
        p.video_tracks[0].events[0].take_offset = s(1.0);
        p.video_tracks[0].events[0].velocity = Some(Envelope::constant(-1.0));
        let off = off_shutter(&render_frame(&p, &rt, 3, Quality::FULL), 54.0, 52.0);
        assert!(off < 0.004, "in reverse: {off}");
        p.video_tracks[0].events[0].take_offset = s(9.0);
        p.video_tracks[0].events[0].velocity = None;
        let off = off_shutter(&render_frame(&p, &rt, 29, Quality::FULL), 598.0, 600.0);
        assert!(off < 0.004, "last frame: {off}");
    }

    #[test]
    fn the_motion_blur_effect_opens_the_shutter_around_the_frame() {
        let (mut p, rt) = drift_project();
        let at = |p: &mut Project, strength: f32, speed: f64, frame: i64| {
            let e = &mut p.video_tracks[0].events[0];
            e.velocity = (speed != 1.0).then(|| Envelope::constant(speed));
            e.fx = vec![PluginRef::new("rveg.motion_blur", values([("strength", strength.into())]))];
            render_frame(p, &rt, frame, Quality::preview(1.0))
        };
        // Half before, half after; beyond a whole frame too.
        for (strength, reach, close) in [(50.0, 0.5, 0.004), (100.0, 1.0, 0.004), (300.0, 3.0, 0.012)] {
            let off = off_shutter(&at(&mut p, strength, 1.0, 5), 10.0 - reach, 10.0 + reach);
            assert!(off < close, "{strength} %: {off}");
        }
        assert!(off_shutter(&at(&mut p, 0.0, 1.0, 5), 10.0, 10.0) < 1e-4, "nothing at 0 %");
        // The first and the last frame of the clip, which have a neighbor on one side only.
        assert!(off_shutter(&at(&mut p, 100.0, 1.0, 0), -1.0, 1.0) < 0.006);
        assert!(off_shutter(&at(&mut p, 100.0, 1.0, 59), 117.0, 119.0) < 0.006);
        // Each frame of the source shown three times (slowed down): the same trail on all of them,
        // that of the speed they are played at.
        for frame in [6, 7, 8] {
            let off = off_shutter(&at(&mut p, 300.0, 1.0 / 3.0, frame), 3.0, 5.0);
            assert!(off < 0.006, "frame {frame}: {off}");
        }
        // It blurs the picture as framed: the Pan/Crop stays, at any size of the output, and what
        // moves on screen is what leaves a trail (twice as far at a zoom of 2).
        let zoomed = |p: &mut Project, fx: bool| {
            let e = &mut p.video_tracks[0].events[0];
            e.pan_crop = Some(rveg_video::PanCrop::new(Envelope::constant(CropRect::full(96, 54).zoom(2.0))));
            e.fx = if fx { vec![PluginRef::new("rveg.motion_blur", values([("strength", 100.0.into())]))] } else { Vec::new() };
        };
        for (q, size) in [(Quality::FULL, (96, 54)), (Quality::preview(0.5), (48, 27)), (Quality { scale: 0.25, ..Quality::FULL }, (24, 14))] {
            p.video_tracks[0].events[0].velocity = None;
            zoomed(&mut p, false);
            let sharp = render_frame(&p, &rt, 5, q);
            let sides = [render_frame(&p, &rt, 4, q), render_frame(&p, &rt, 6, q)];
            zoomed(&mut p, true);
            let soft = render_frame(&p, &rt, 5, q);
            assert_eq!((soft.size(), sharp.size()), (size, size));
            // Between the frame and its neighbors, as the sides of a trail, never another framing.
            let far = |a: &Frame, b: &Frame| a.pixels().iter().zip(b.pixels()).map(|(a, b)| (a.r - b.r).abs()).sum::<f32>() / a.pixels().len() as f32;
            let step = far(&sides[0], &sharp).max(far(&sides[1], &sharp));
            assert!(far(&soft, &sharp) < step, "{size:?}: {} for {step}", far(&soft, &sharp));
        }
        p.video_tracks[0].events[0].pan_crop = None;
        p.video_tracks[0].events[0].velocity = Some(Envelope::constant(1.0 / 3.0));
        // Its mix, as for any effect.
        p.video_tracks[0].events[0].fx[0].params.insert("mix".into(), 0.0.into());
        assert!(off_shutter(&render_frame(&p, &rt, 6, Quality::preview(1.0)), 4.0, 4.0) < 1e-4);
    }

    #[test]
    fn the_shutter_takes_as_many_instants_as_what_moves_needs() {
        let mut p = Project::new(settings());
        let clock = p.add_media("clock", MediaSource::VideoGenerator { generator: PluginRef::new("rveg.gen.clock", Default::default()), width: 64, height: 36 });
        let (one, two) = (p.new_id(), p.new_id());
        p.add_video_track("V").add(VideoEvent::new(one, clock, Time::ZERO, s(2.0)));
        let rt = Runtime::for_project(&p);
        assert_eq!(rt.video_format(clock).unwrap().2.fps(), 240.0);
        let open = p.settings.frame_rate.frame_duration().scale(0.5);
        let count = |p: &Project, t: f64| instants(p, &rt, s(t), open, (32, 18));
        // 1/60 s at 240 images per second: 4 at normal speed, 16 at 400 %, 40 at 1000 %.
        let mut at = |speed: f64| {
            p.video_tracks[0].events[0].velocity = Some(Envelope::constant(speed));
            count(&p, 1.0)
        };
        assert_eq!([at(0.2), at(1.0), at(-1.0), at(4.0), at(10.0)], [1, 4, 4, 16, 16]);
        // An effect counts when it moves something: a camera shake, not a blur.
        at(0.0);
        p.video_tracks[0].events[0].fx.push(PluginRef::new("rveg.gaussian_blur", Default::default()));
        assert_eq!(count(&p, 1.0), 1);
        p.video_tracks[0].events[0].fx.push(PluginRef::new("rveg.shake", Default::default()));
        assert_eq!(count(&p, 1.0), INSTANTS);
        p.video_tracks[0].events[0].fx.clear();
        // A transition, where the two clips overlap; a crossfade moves nothing.
        p.video_tracks[0].add(VideoEvent::new(two, clock, s(1.5), s(2.0)).with_velocity(Envelope::constant(0.0)));
        assert_eq!(count(&p, 1.7), 1);
        p.video_tracks[0].events[1].transition = Some(PluginRef::new("rveg.push", Default::default()));
        assert_eq!([count(&p, 1.0), count(&p, 1.7)], [1, INSTANTS]);
    }

    #[test]
    fn validation_reports_problems_instead_of_crashing() {
        let mut p = Project::new(settings());
        let (tid, eid) = (p.new_id(), p.new_id());
        let mut track = VideoTrack::new(tid, "V1");
        track.add(VideoEvent::new(eid, Id(999), Time::ZERO, Time::ZERO));
        p.video_tracks.push(track);
        let errors = p.validate().unwrap_err();
        assert_eq!(errors.len(), 2, "{errors:?}");
        // Rendering an invalid project doesn't crash: offline test pattern.
        let rt = Runtime::for_project(&p);
        let _ = render_at(&p, &rt, s(0.0), Quality::FULL);
    }
}
