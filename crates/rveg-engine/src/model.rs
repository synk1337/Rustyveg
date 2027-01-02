//! Project model: **exactly** what is written in a `.rveg` file.
//!
//! The model only holds data (no decoder, no DSP processor): it can be cloned, compared and
//! serialized. Open media live alongside, in the [`Runtime`](crate::Runtime).
//!
//! Video tracks are ordered top to bottom: track 0 is in the foreground. On a track, two
//! overlapping events form a transition (crossfade by default): this "auto-overlap" is what makes
//! editing so fast.

use std::borrow::Cow;
use std::path::PathBuf;
use std::sync::Arc;

use rveg_audio::stretch::Shift;
use rveg_core::{Curve, Envelope, FrameRate, Keyframe, MAX_VELOCITY, MIN_VELOCITY, Param, PluginRef, Time, VelocityMap, tr};
use rveg_video::{PanCrop, Reading};
use rveg_video::color::{Grade, Hdr};
use rveg_video::stabilize::Stabilize;
use rveg_video::tracking::Motion;
use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::markers::MarkerColor;

pub use rveg_core::{Attach, Id};

use crate::duck::Duck;
use crate::loud::Loudness;

#[derive(Copy, Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct MotionBlur {
    /// Written for the versions up to 0.8.0, which had this setting and do not open the project
    /// without it; the trails are continuous since, and nothing reads it.
    #[serde(default = "MotionBlur::usual_samples")]
    samples: u32,
    /// Shutter opening as a fraction of the frame duration (0.5 = 180°). 0: it is off.
    pub shutter: f32,
    /// The opening it had when it was turned off, and takes back once turned on again.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    kept: Option<f32>,
}

impl MotionBlur {
    /// That of a film camera.
    pub const USUAL: f32 = 0.5;

    pub fn new(shutter: f32) -> MotionBlur {
        MotionBlur { samples: Self::usual_samples(), shutter, kept: None }
    }

    pub fn is_on(&self) -> bool {
        self.shutter > 0.0
    }

    /// Its opening, or the one it takes back once turned on.
    pub fn strength(&self) -> f32 {
        if self.is_on() { self.shutter } else { self.kept.filter(|k| *k > 0.0).unwrap_or(Self::USUAL).min(1.0) }
    }

    /// Turns it on or off; its opening is kept meanwhile.
    pub fn turn(&mut self, on: bool) {
        let strength = self.strength();
        (self.shutter, self.kept) = if on { (strength, None) } else { (0.0, Some(strength)) };
    }

    fn usual_samples() -> u32 {
        16
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ProjectSettings {
    pub width: u32,
    pub height: u32,
    pub frame_rate: FrameRate,
    pub sample_rate: u32,
    /// 2, or 6: on six speakers ([`rveg_audio::around`]).
    pub channels: usize,
        /// Motion blur (`None` = disabled).
    #[serde(default)]
    pub motion_blur: Option<MotionBlur>,
        /// HDR output (Rec.2020 PQ or HLG); `None`: SDR Rec.709.
    #[serde(default)]
    pub hdr: Option<Hdr>,
}

impl ProjectSettings {
    /// Whether its sound is made for six speakers around who listens (5.1).
    pub fn is_around(&self) -> bool {
        self.channels == rveg_audio::around::AROUND
    }
}

impl Default for ProjectSettings {
    fn default() -> Self {
        ProjectSettings { width: 1920, height: 1080, frame_rate: FrameRate::FPS_30, sample_rate: 48_000, channels: 2, motion_blur: None, hdr: None }
    }
}

/// Fade-in or fade-out of an event (the corner "handle" in the timeline).
#[derive(Copy, Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Fade {
    pub length: Time,
    pub curve: Curve,
}

impl Default for Fade {
    fn default() -> Self {
        Fade::NONE
    }
}

impl Fade {
    pub const NONE: Fade = Fade { length: Time::ZERO, curve: Curve::Smooth };

    pub fn new(length: Time, curve: Curve) -> Fade {
        Fade { length, curve }
    }

    pub fn is_none(&self) -> bool {
        self.length <= Time::ZERO
    }

    /// As a new event has it: not worth writing. (A curve chosen for a fade of no length is.)
    fn is_untouched(&self) -> bool {
        *self == Fade::NONE
    }

        /// Curve of a fade dragged from an event edge, like Vegas Pro 2026 (measured): smooth for
        /// video; for audio, fast at the entry and slow at the exit, the pair that keeps the
        /// power roughly constant in a crossfade (the "+3 dB" of Premiere or
        /// Resolve).
    pub fn default_curve(audio: bool, fade_in: bool) -> Curve {
        match (audio, fade_in) {
            (false, _) => Curve::Smooth,
            (true, true) => Curve::Fast,
            (true, false) => Curve::Slow,
        }
    }

        /// Curve this fade will use: its own, or the default one if it is still zero and
        /// no other has been chosen.
    pub fn curve_or_default(&self, audio: bool, fade_in: bool) -> Curve {
        if self.is_none() && self.curve == Fade::NONE.curve { Fade::default_curve(audio, fade_in) } else { self.curve }
    }

        /// Gain of a fade-in at `x` from the start.
    pub fn gain_in(&self, x: Time) -> f32 {
        if self.length <= Time::ZERO || x >= self.length {
            1.0
        } else {
            self.curve.shape(x.seconds() / self.length.seconds()) as f32
        }
    }

        /// Gain of a fade-out at `remaining` from the end.
    pub fn gain_out(&self, remaining: Time) -> f32 {
        if self.length <= Time::ZERO || remaining >= self.length {
            1.0
        } else {
            1.0 - self.curve.shape(1.0 - remaining.seconds() / self.length.seconds()) as f32
        }
    }
}

/// A point of a transition's progress, between its start (0 %) and its end (100 %), like the
/// progress envelope of Vegas, but kept to the overlap: the points follow it when it gets longer
/// or shorter.
#[derive(Copy, Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ProgressKey {
    /// Where in the overlap, as a fraction of its length (0..1).
    pub at: f32,
    /// Progress of the transition there (0..1).
    pub progress: f32,
    /// Shape of the segment that follows.
    pub curve: Curve,
}

impl ProgressKey {
    pub fn new(at: f32, progress: f32, curve: Curve) -> ProgressKey {
        ProgressKey { at, progress, curve }
    }
}

/// Progress at `x` (fraction of the overlap, 0..1) of a transition that goes from 0 % at its start
/// to 100 % at its end, through `keys` (sorted by `at`); `curve` shapes the first segment, each key
/// the one that follows it.
pub fn progress_at(curve: Curve, keys: &[ProgressKey], x: f64) -> f32 {
    let x = x.clamp(0.0, 1.0);
    let segment = |(x0, y0): (f64, f64), (x1, y1): (f64, f64), c: Curve| if x1 <= x0 { y1 } else { y0 + (y1 - y0) * c.shape((x - x0) / (x1 - x0)) };
    let (mut from, mut c) = ((0.0, 0.0), curve);
    for k in keys {
        let to = (k.at.clamp(0.0, 1.0) as f64, k.progress.clamp(0.0, 1.0) as f64);
        if x < to.0 {
            return segment(from, to, c) as f32;
        }
        (from, c) = (to, k.curve);
    }
    segment(from, (1.0, 1.0), c) as f32
}

/// Choice of the source frame when the instant falls between two of them (a clip slowed down or
/// sped up, a source whose frame rate is not the project's).
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Resample {
        /// The frame that covers the instant: every frame sharp (no double images when frame
        /// rates are mixed), choppy in slow motion. The default, as in Premiere Pro and Resolve.
    #[default]
    Nearest,
        /// Blend of the two neighboring frames: smoother slow motion, but ghosting.
    Blend,
        /// Where the clip has too few frames of its own for the output (see [`lacks_frames`]), the
        /// frame between the two neighbors, made by moving each along the optical flow between
        /// them (`rveg_video::flow`, the smooth cut's morph): smooth slow motion without double
        /// images; where the motion explains nothing (what was hidden), the nearest frame takes
        /// over quickly. Everywhere else, the nearest of its frames, as it was filmed.
    OpticalFlow,
    /// The same frames, where the clip has too few, made by the AI engine: sharper, truer where one thing
    /// passes before another, slower. The optical flow stands for it where there is no such engine, and
    /// during playback ([`crate::between`]).
    Ai,
}

impl Resample {
    /// Are the frames a slowed-down clip lacks made, not repeated or mixed?
    pub fn makes_frames(self) -> bool {
        matches!(self, Resample::OpticalFlow | Resample::Ai)
    }
}

/// Too few frames of a media of `fps` frames a second, gone through at `speed`, to show `needed` of
/// them a second? A clip filmed at 600 has enough for a project at 60 down to a tenth of its speed.
///
/// To within one in a hundred: a clip at 59.94 is not short of any in a project at 60.
pub fn lacks_frames(speed: f64, fps: f64, needed: f64) -> bool {
    speed.abs() * fps < 0.99 * needed
}

fn one() -> f64 {
    1.0
}

fn yes() -> bool {
    true
}

fn is_one(v: &f64) -> bool {
    *v == 1.0
}

fn is_false(b: &bool) -> bool {
    !*b
}

fn is_zero_time(t: &Time) -> bool {
    *t == Time::ZERO
}

fn opaque() -> Param {
    Envelope::constant(1.0)
}

fn is_opaque(p: &Param) -> bool {
    *p == opaque()
}

fn is_normal(b: &BlendMode) -> bool {
    *b == BlendMode::SourceAlpha
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct VideoEvent {
    pub id: Id,
    pub media: Id,
    /// The track of its media it shows, when that is a timeline with several cameras
    /// ([`crate::cameras`]); `None`: the timeline as it is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub camera: Option<Id>,
    pub start: Time,
    pub length: Time,
    /// It keeps its place, and is not seen: the picture is what it would be without it.
    #[serde(default, skip_serializing_if = "is_false")]
    pub off: bool,
    /// Linked events (video + audio of the same file): moved and cut together.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group: Option<Id>,
        /// Position in the media at the start of the event.
    #[serde(default, skip_serializing_if = "is_zero_time")]
    pub take_offset: Time,
        /// Playback rate (Ctrl + drag the edge), multiplies the velocity.
    #[serde(default = "one", skip_serializing_if = "is_one")]
    pub playback_rate: f64,
        /// Velocity envelope (−100 % .. 1000 %).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub velocity: Option<Envelope<f64>>,
        /// Loop the media if it is shorter than what the event consumes.
    #[serde(default = "yes")]
    pub loop_media: bool,
    #[serde(default)]
    pub resample: Resample,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub fx: Vec<PluginRef>,
        /// `None` = default setting (whole source at the output's aspect ratio).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pan_crop: Option<PanCrop>,
    /// A detail of another clip it goes with, once framed ([`crate::attached`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attach: Option<Attach>,
    #[serde(default, skip_serializing_if = "Fade::is_untouched")]
    pub fade_in: Fade,
    #[serde(default, skip_serializing_if = "Fade::is_untouched")]
    pub fade_out: Fade,
    /// Transition played by the fade-in, from nothing (the tracks below, or black) to the event;
    /// `None`: a plain fade.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fade_in_transition: Option<PluginRef>,
    /// Transition played by the fade-out, from the event to nothing; `None`: a plain fade.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fade_out_transition: Option<PluginRef>,
        /// Transition used when this event overlaps the previous one (`None` = crossfade).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transition: Option<PluginRef>,
        /// Shape of the transition's progress (smooth for a new event, like Vegas): of its first
        /// segment when it has [`transition_keys`](Self::transition_keys).
    #[serde(default)]
    pub transition_curve: Curve,
    /// Points of the progress between 0 % at the start of the overlap and 100 % at its end: a
    /// pause, a stronger ease, a back and forth… Empty: a single segment.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub transition_keys: Vec<ProgressKey>,
        /// Color grade (Color panel), applied to the source before the effects.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub grade: Option<Grade>,
    /// Stabilization of a shaky camera, applied to the source before its grade.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stabilize: Option<Stabilize>,
    /// Opacity of the event (0..1, animatable, in local time), before its blend mode.
    #[serde(default = "opaque", skip_serializing_if = "is_opaque")]
    pub opacity: Param,
    /// How the event mixes with the tracks below it (its track's mode comes after).
    #[serde(default, skip_serializing_if = "is_normal")]
    pub blend: BlendMode,
    /// The place it has in a template ([`crate::slots`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub slot: Option<InSlot>,
    /// The other versions of the shot it holds, if any ([`crate::takes`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub takes: Option<Takes>,
}

/// A clip in a place of a template, which another media can take.
#[derive(Copy, Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct InSlot {
    /// Those of the same place are filled together.
    pub id: Id,
    /// What its speed was multiplied by, for a media too short to last as long as the place.
    #[serde(default = "one", skip_serializing_if = "is_one")]
    pub slowed: f64,
}

/// The takes of a clip, or of one of its sounds ([`crate::takes`]).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Takes {
    /// The one that plays: what it plays is said by the clip itself, not by its line in `all`.
    pub playing: Id,
    /// All of them, in order, with the one that plays.
    pub all: Vec<Take>,
}

/// A take of a clip.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Take {
    /// The same for the picture and for the sounds of a clip.
    pub id: Id,
    /// Given by the user, or that of the piece it comes from; empty: that of its media.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub name: String,
    pub media: Id,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub camera: Option<Id>,
    /// For a sound. One its media does not have: silence.
    #[serde(default, skip_serializing_if = "is_first")]
    pub stream: usize,
    /// How much later in its media it starts than the one that plays does in its own. The clip can
    /// be trimmed or cut: they all go on from the same moment.
    #[serde(default, skip_serializing_if = "is_zero_time")]
    pub later: Time,
    /// What was its own when another one took its place.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub own: Option<Box<Own>>,
}

/// What a take keeps for itself, because it depends on what its picture shows. The rest (speed,
/// effects, colors, fades, opacity) is that of the clip.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Own {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pan_crop: Option<PanCrop>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stabilize: Option<Stabilize>,
    /// What the masks of the clip followed.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tracks: Vec<OwnTrack>,
    /// Where the clip started in its media then, and its rate: it may have been trimmed since.
    pub from: Time,
    #[serde(default = "one", skip_serializing_if = "is_one")]
    pub rate: f64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct OwnTrack {
    /// The effect the mask is on; empty: a layer of the grade.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub plugin: String,
    /// The effect (or the layer), and the mask in it, by their places.
    pub at: (usize, usize),
    pub track: Envelope<Motion>,
}

impl Takes {
    pub fn get(&self, id: Id) -> Option<&Take> {
        self.all.iter().find(|t| t.id == id)
    }

    /// Those that wait.
    pub fn others(&self) -> impl Iterator<Item = &Take> {
        self.all.iter().filter(|t| t.id != self.playing)
    }

    /// The one that plays starts `by` later in its media; the others stay where they are.
    fn slipped(&mut self, by: Time) {
        let playing = self.playing;
        self.all.iter_mut().filter(|t| t.id != playing).for_each(|t| t.later -= by);
    }
}

impl VideoEvent {
    /// Shows another moment of its media: that of the take that plays only.
    pub fn set_offset(&mut self, offset: Time) {
        let by = offset - self.take_offset;
        self.take_offset = offset;
        self.takes.iter_mut().for_each(|t| t.slipped(by));
    }

    /// The media it shows, and those of its other takes.
    pub fn every_media(&self) -> impl Iterator<Item = Id> + '_ {
        std::iter::once(self.media).chain(self.takes.iter().flat_map(Takes::others).map(|t| t.media))
    }

    pub fn new(id: Id, media: Id, start: Time, length: Time) -> VideoEvent {
        VideoEvent {
            id,
            media,
            camera: None,
            start,
            length,
            off: false,
            group: None,
            take_offset: Time::ZERO,
            playback_rate: 1.0,
            velocity: None,
            loop_media: true,
            resample: Resample::Nearest,
            fx: Vec::new(),
            pan_crop: None,
            attach: None,
            fade_in: Fade::NONE,
            fade_out: Fade::NONE,
            fade_in_transition: None,
            fade_out_transition: None,
            transition: None,
            transition_curve: Curve::Smooth,
            transition_keys: Vec::new(),
            grade: None,
            stabilize: None,
            opacity: opaque(),
            blend: BlendMode::SourceAlpha,
            slot: None,
            takes: None,
        }
    }

    /// Progress of the transition with the previous event at fraction `x` (0..1) of their overlap.
    pub fn transition_progress(&self, x: f64) -> f32 {
        progress_at(self.transition_curve, &self.transition_keys, x)
    }

    /// Transition of the fade-in (`fade_in`) or of the fade-out.
    pub fn fade_transition(&self, fade_in: bool) -> Option<&PluginRef> {
        if fade_in { self.fade_in_transition.as_ref() } else { self.fade_out_transition.as_ref() }
    }

    pub fn fade_transition_mut(&mut self, fade_in: bool) -> &mut Option<PluginRef> {
        if fade_in { &mut self.fade_in_transition } else { &mut self.fade_out_transition }
    }

    pub fn end(&self) -> Time {
        self.start + self.length
    }

    pub fn with_velocity(mut self, envelope: Envelope<f64>) -> Self {
        self.velocity = Some(envelope);
        self
    }

    pub fn with_pan_crop(mut self, pan_crop: PanCrop) -> Self {
        self.pan_crop = Some(pan_crop);
        self
    }

    pub fn with_fx(mut self, fx: PluginRef) -> Self {
        self.fx.push(fx);
        self
    }

    pub fn with_transition(mut self, transition: PluginRef, curve: Curve) -> Self {
        self.transition = Some(transition);
        self.transition_curve = curve;
        self
    }

    pub fn with_fades(mut self, fade_in: Fade, fade_out: Fade) -> Self {
        self.fade_in = fade_in;
        self.fade_out = fade_out;
        self
    }

    /// Does it play at its own speed all along?
    pub fn at_own_speed(&self) -> bool {
        own_speed(self.playback_rate, &self.velocity)
    }

    /// Does it play at its own speed, but for the difference between two clocks
    /// ([`crate::same_moment`])?
    pub fn at_clock_speed(&self) -> bool {
        (self.playback_rate - 1.0).abs() <= CLOCK && own_speed(1.0, &self.velocity)
    }

    pub fn with_take_offset(mut self, offset: Time) -> Self {
        self.take_offset = offset;
        self
    }

    pub fn with_resample(mut self, resample: Resample) -> Self {
        self.resample = resample;
        self
    }

    /// How fast it goes through its media at local time `local` (1: its own speed; negative:
    /// backwards).
    pub fn speed(&self, local: Time) -> f64 {
        self.playback_rate * self.velocity.as_ref().map_or(1.0, |v| v.value_at(local).clamp(MIN_VELOCITY, MAX_VELOCITY))
    }

    /// The slowest it goes through its media, either way (1: its own speed): 0 where it turns back.
    /// Where it stands still does not count (`None`: all along).
    pub fn slowest(&self) -> Option<f64> {
        let Some(v) = &self.velocity else { return Some(self.playback_rate.abs()).filter(|s| *s > 0.0) };
        let at = |k: &Keyframe<f64>| self.speed(k.time.max(Time::ZERO).min(self.length));
        // The speed goes straight from one point to the next: it is the slowest at one of them, or on
        // the way when it turns back.
        let turns = |k: &[Keyframe<f64>]| k[0].curve != Curve::Hold && at(&k[0]) * at(&k[1]) < 0.0;
        if v.keys().windows(2).any(turns) {
            return Some(0.0);
        }
        v.keys().iter().map(|k| at(k).abs()).filter(|s| *s > 0.0).min_by(f64::total_cmp)
    }

    /// Does it, somewhere, show fewer than `needed` frames a second of a media that has `fps`? Not
    /// where it stands still.
    pub fn lacks_frames(&self, fps: f64, needed: f64) -> bool {
        self.slowest().is_some_and(|speed| lacks_frames(speed, fps, needed))
    }

        /// Position in the media (seconds, before looping) at local time `local`.
    pub fn source_seconds(&self, local: Time) -> f64 {
        let advance = match &self.velocity {
            Some(env) => VelocityMap::new(env.clone()).source_offset(local),
            None => local.seconds(),
        };
        self.take_offset.seconds() + self.playback_rate * advance
    }
}

pub use rveg_video::blend::BlendMode;

/// A track's matte: another track whose picture says where this one shows (Vegas's parent /
/// child compositing, Premiere Pro's track matte). The matte track itself is not shown.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Matte {
    /// The matte track.
    pub track: Id,
    #[serde(default)]
    pub kind: MatteKind,
    /// Shows the track outside the matte rather than inside.
    #[serde(default, skip_serializing_if = "is_false")]
    pub invert: bool,
}

/// What of the matte track's picture cuts the track out.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MatteKind {
    /// Its transparency: a title, a shape, a keyed subject.
    #[default]
    Alpha,
    /// Its brightness: white shows the track, black hides it.
    Luma,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct VideoTrack {
    pub id: Id,
    pub name: String,
        /// Sorted by start.
    pub events: Vec<VideoEvent>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub fx: Vec<PluginRef>,
        /// Compositing level 0..1.
    pub opacity: Param,
    #[serde(default)]
    pub blend: BlendMode,
    #[serde(default)]
    pub muted: bool,
        /// Solo: if at least one video track is soloed, only those are rendered.
    #[serde(default, skip_serializing_if = "is_false")]
    pub solo: bool,
        /// Opacity envelope drawn on the timeline (display only: hidden, it still
        /// applies).
    #[serde(default, skip_serializing_if = "is_false")]
    pub show_opacity: bool,
        /// Color grade of the whole track, before its effects.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub grade: Option<Grade>,
    /// The track is shown only where another track's picture says (its matte).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub matte: Option<Matte>,
    /// The folder it is in ([`crate::folders`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub folder: Option<Id>,
    /// Whether its titles are subtitles; `None`: nobody said it ([`crate::subtitles::holds_them`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subtitles: Option<SubtitleTrack>,
}

/// What is said of the titles of a track, when they are what is said in the movie.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct SubtitleTrack {
    pub on: bool,
    /// The code of their language ("fr"); empty: nobody said it.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub language: String,
}

/// A folder of tracks: see [`crate::folders`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Folder {
    pub id: Id,
    pub name: String,
    /// While the whole folder is muted, those of its tracks that already were.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub muted_before: Vec<Id>,
}

impl VideoTrack {
    pub fn new(id: Id, name: &str) -> VideoTrack {
        VideoTrack { id, name: name.to_owned(), events: Vec::new(), fx: Vec::new(), opacity: 1.0.into(), blend: BlendMode::SourceAlpha, muted: false, solo: false, show_opacity: false, grade: None, matte: None, folder: None, subtitles: None }
    }

        /// Is the track rendered? `any_solo`: at least one video track is soloed.
        /// A muted track stays muted, even when soloed.
    pub fn plays(&self, any_solo: bool) -> bool {
        !self.muted && (self.solo || !any_solo)
    }

    /// The clips that are not off.
    pub fn on(&self) -> impl DoubleEndedIterator<Item = &VideoEvent> {
        self.events.iter().filter(|e| !e.off)
    }

        /// Adds an event, keeping chronological order.
    pub fn add(&mut self, event: VideoEvent) -> &mut Self {
        let i = self.events.partition_point(|e| e.start <= event.start);
        self.events.insert(i, event);
        self
    }

    pub fn sort(&mut self) {
        self.events.sort_by_key(|e| e.start);
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AudioEvent {
    pub id: Id,
    pub media: Id,
    /// Which of the sounds of the media, when it has several.
    #[serde(default, skip_serializing_if = "is_first")]
    pub stream: usize,
    pub start: Time,
    pub length: Time,
    /// It keeps its place, and is not heard: the sound is what it would be without it.
    #[serde(default, skip_serializing_if = "is_false")]
    pub off: bool,
    /// It was off before its picture was: it still is once the picture is turned back on.
    #[serde(default, skip_serializing_if = "is_false")]
    pub stays_off: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group: Option<Id>,
    #[serde(default, skip_serializing_if = "is_zero_time")]
    pub take_offset: Time,
        /// Playback rate (time stretch tool, Ctrl + drag an edge), multiplies the velocity: the
        /// same as the video it is grouped with, so both stay in sync.
    #[serde(default = "one", skip_serializing_if = "is_one")]
    pub playback_rate: f64,
    /// Velocity envelope, like a video event's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub velocity: Option<Envelope<f64>>,
    /// The sound of a picture (same media, same group) takes its speed
    /// ([`edit::follow_pictures`](crate::edit::follow_pictures)). Absent from the file: no, as
    /// before this setting.
    #[serde(default, skip_serializing_if = "is_false")]
    pub follows: bool,
    /// The pitch at another speed than its own. Absent from the file: like a tape, as before this
    /// setting.
    #[serde(default, skip_serializing_if = "Pitch::is_tape")]
    pub pitch: Pitch,
    /// Semitones added to the pitch, whatever the speed; the length stays. At most
    /// [`MAX_SEMITONES`] either way.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub semitones: f32,
    /// With `semitones`, the timbre stays: a voice remains that of the same person, and drums are
    /// played as they are.
    #[serde(default, skip_serializing_if = "is_false")]
    pub natural: bool,
    #[serde(default)]
    pub gain_db: f32,
    /// Its volume along the clip (dB, in the clip's time) once it has points: it then replaces
    /// `gain_db` ([`AudioEvent::volume_at`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub volume: Option<Param>,
    #[serde(default, skip_serializing_if = "Fade::is_untouched")]
    pub fade_in: Fade,
    #[serde(default, skip_serializing_if = "Fade::is_untouched")]
    pub fade_out: Fade,
        /// Shape of the crossfade when this event overlaps the previous one: the incoming sound
        /// follows this curve, the outgoing one its reciprocal ([`Curve::reciprocal`]), like Vegas.
        /// Fast for a new event: roughly constant power, to chain two different
        /// sounds; smooth (or linear) keeps the level of the same sound spliced together. Absent from the
        /// file, it is "smooth" (projects from before this setting).
    #[serde(default = "smooth_curve", skip_serializing_if = "is_smooth_curve")]
    pub transition_curve: Curve,
        /// The clip's own audio effects, on its sound alone, before its gain and its fades
        /// (Vegas's event FX); their time is the clip's.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub fx: Vec<PluginRef>,
    /// The other versions it holds, if any ([`crate::takes`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub takes: Option<Takes>,
}

/// The speed of a clip this close to the normal one makes up for a clock that is not right: less than
/// a tenth of a semitone.
pub const CLOCK: f64 = 0.005;

fn own_speed(rate: f64, velocity: &Option<Envelope<f64>>) -> bool {
    (rate - 1.0).abs() < 1e-9 && velocity.as_ref().is_none_or(|v| v.is_constant() && v.keys()[0].value == 1.0)
}

/// Two octaves.
pub const MAX_SEMITONES: f32 = 24.0;

fn is_first(stream: &usize) -> bool {
    *stream == 0
}

fn is_zero(x: &f32) -> bool {
    *x == 0.0
}

/// The pitch of a sound that does not play at its own speed.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Pitch {
    /// It goes with the speed, like a tape or a record.
    #[default]
    Tape,
    /// It stays (a new event): a voice stays the same voice.
    Kept,
}

impl Pitch {
    fn is_tape(&self) -> bool {
        *self == Pitch::Tape
    }
}

fn smooth_curve() -> Curve {
    Curve::Smooth
}

fn is_smooth_curve(c: &Curve) -> bool {
    *c == Curve::Smooth
}

/// The loudest a clip, a track or an output gets (dB).
pub const LOUDEST_DB: f32 = 24.0;

/// The volume `v` at the instant `t`, in decibels. A curve drawn by hand may go past its points: never
/// further than [`LOUDEST_DB`].
pub fn volume_of(v: &Param, t: Time) -> f32 {
    v.value_at(t).min(LOUDEST_DB)
}

impl AudioEvent {
    /// Plays another moment of its media: that of the take that plays only.
    pub fn set_offset(&mut self, offset: Time) {
        let by = offset - self.take_offset;
        self.take_offset = offset;
        self.takes.iter_mut().for_each(|t| t.slipped(by));
    }

    /// The media it plays, and those of its other takes.
    pub fn every_media(&self) -> impl Iterator<Item = Id> + '_ {
        std::iter::once(self.media).chain(self.takes.iter().flat_map(Takes::others).map(|t| t.media))
    }

    pub fn new(id: Id, media: Id, start: Time, length: Time) -> AudioEvent {
        AudioEvent { id, media, stream: 0, start, length, off: false, stays_off: false, group: None, take_offset: Time::ZERO, playback_rate: 1.0, velocity: None, follows: true, pitch: Pitch::Kept, semitones: 0.0, natural: false, gain_db: 0.0, volume: None, fade_in: Fade::NONE, fade_out: Fade::NONE, transition_curve: Curve::Fast, fx: Vec::new(), takes: None }
    }

    pub fn with_fx(mut self, fx: PluginRef) -> Self {
        self.fx.push(fx);
        self
    }

    pub fn end(&self) -> Time {
        self.start + self.length
    }

        /// Position in the media at local time `local` (the playback rate and the velocity
        /// applied).
    pub fn source_time(&self, local: Time) -> Time {
        match &self.velocity {
            Some(env) => self.take_offset + Time::from_seconds(self.playback_rate * VelocityMap::new(env.clone()).source_offset(local)),
            None => self.take_offset + local.scale(self.playback_rate),
        }
    }

    /// The lowest and the highest position played in the media: a velocity envelope may go back.
    pub fn played(&self) -> (Time, Time) {
        let parts = if self.velocity.is_some() { 32 } else { 1 };
        let times = (0..=parts).map(|k| self.source_time(self.length.scale(f64::from(k) / f64::from(parts))));
        times.fold((Time::MAX, Time(i64::MIN)), |(a, b), t| (a.min(t), b.max(t)))
    }

    /// When the event plays each of `times` (positions in the media, sorted), from its start:
    /// index in `times` and local time, in order. A moment played several times comes back.
    pub fn locals_of(&self, times: &[Time]) -> Vec<(usize, Time)> {
        let rate = self.playback_rate.max(1e-6);
        match &self.velocity {
            Some(env) => {
                let offsets: Vec<f64> = times.iter().map(|t| (*t - self.take_offset).seconds() / rate).collect();
                VelocityMap::new(env.clone()).crossings(&offsets, self.length)
            }
            None => times.iter().map(|t| (*t - self.take_offset).scale(1.0 / rate)).enumerate().filter(|(_, t)| (Time::ZERO..=self.length).contains(t)).collect(),
        }
    }

    /// Does it play at its own speed all along?
    pub fn at_own_speed(&self) -> bool {
        own_speed(self.playback_rate, &self.velocity)
    }

    /// Does it play at its own speed, but for the difference between two clocks
    /// ([`crate::same_moment`])?
    pub fn at_clock_speed(&self) -> bool {
        (self.playback_rate - 1.0).abs() <= CLOCK && own_speed(1.0, &self.velocity)
    }

    /// Its volume at local time `local`, in decibels.
    pub fn volume_at(&self, local: Time) -> f32 {
        self.volume.as_ref().map_or(self.gain_db, |v| volume_of(v, local))
    }

    /// Its volume envelope, made from its gain if it has none.
    pub fn volume_mut(&mut self) -> &mut Param {
        let gain = self.gain_db;
        self.volume.get_or_insert_with(|| gain.into())
    }

    /// One volume for the whole clip, without points.
    pub fn set_gain(&mut self, db: f32) {
        (self.gain_db, self.volume) = (db, None);
    }

    /// Louder by `db` all along, points included, each value between `range`.
    pub fn louder(&mut self, db: f32, range: std::ops::RangeInclusive<f32>) {
        let by = |v: &mut f32| *v = (*v + db).clamp(*range.start(), *range.end());
        by(&mut self.gain_db);
        self.volume.iter_mut().for_each(|v| v.each_value(by));
    }

    /// How its pitch is moved ([`AudioEvent::semitones`]).
    pub fn shift(&self) -> Shift {
        Shift { semitones: if self.semitones.is_finite() { self.semitones.clamp(-MAX_SEMITONES, MAX_SEMITONES) } else { 0.0 }, natural: self.natural }
    }

    pub fn with_velocity(mut self, envelope: Envelope<f64>) -> Self {
        self.velocity = Some(envelope);
        self
    }

    pub fn with_gain(mut self, db: f32) -> Self {
        self.gain_db = db;
        self
    }

    pub fn with_fades(mut self, fade_in: Fade, fade_out: Fade) -> Self {
        self.fade_in = fade_in;
        self.fade_out = fade_out;
        self
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AudioTrack {
    pub id: Id,
    pub name: String,
        /// Sorted by start.
    pub events: Vec<AudioEvent>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub fx: Vec<PluginRef>,
    pub volume_db: Param,
        /// −1 (left) .. 1 (right).
    pub pan: Param,
    #[serde(default, skip_serializing_if = "Around::is_plain")]
    pub around: Around,
    #[serde(default)]
    pub muted: bool,
        /// Solo: if at least one audio track is soloed, only those are heard.
    #[serde(default, skip_serializing_if = "is_false")]
    pub solo: bool,
        /// Volume and pan envelopes drawn on the timeline (display only).
    #[serde(default, skip_serializing_if = "is_false")]
    pub show_volume: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub show_pan: bool,
    /// The folder it is in ([`crate::folders`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub folder: Option<Id>,
    /// The bus it goes to ([`crate::buses`]); `None`: straight to the master bus.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bus: Option<Id>,
    /// What other buses get of it besides.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sends: Vec<Sent>,
    /// It goes down while someone speaks on the others ([`crate::duck`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duck: Option<Duck>,
}

/// Where the sound of a track or a bus is around who listens, in a project on six speakers: besides its pan, which is
/// its left and right ([`rveg_audio::around`]).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Around {
    /// 0 (in front) .. 1 (behind).
    #[serde(default = "nowhere")]
    pub depth: Param,
    /// How much of what is in front comes from the speaker in the middle: 0 .. 1.
    #[serde(default, skip_serializing_if = "is_nothing")]
    pub center: f32,
    /// The speaker of the lowest sounds plays those of this one, this loud (dB): kept while it does not.
    #[serde(default, skip_serializing_if = "is_false")]
    pub low: bool,
    #[serde(default, skip_serializing_if = "is_nothing")]
    pub low_db: f32,
    /// Its depth drawn on the timeline (display only).
    #[serde(default, skip_serializing_if = "is_false")]
    pub show: bool,
}

fn nowhere() -> Param {
    0.0.into()
}

fn is_nothing(v: &f32) -> bool {
    *v == 0.0
}

impl Default for Around {
    fn default() -> Around {
        Around { depth: nowhere(), center: 0.0, low: false, low_db: 0.0, show: false }
    }
}

impl Around {
    /// In front, as in a project on two speakers.
    pub fn is_plain(&self) -> bool {
        *self == Around::default()
    }

    /// It plays as if it was not there: only shown on the timeline, perhaps.
    pub fn does_nothing(&self) -> bool {
        Around { show: false, low_db: if self.low { self.low_db } else { 0.0 }, ..self.clone() }.is_plain()
    }

    /// How loud its lowest sounds are given to their speaker (dB), if they are.
    pub fn lows(&self) -> Option<f32> {
        self.low.then_some(self.low_db)
    }

    /// The same, all of its keyframes put elsewhere.
    pub(crate) fn moved(&self, to: impl Fn(&Param) -> Param) -> Around {
        Around { depth: to(&self.depth), ..self.clone() }
    }

    pub fn place(&self, pan: &Param, t: Time) -> rveg_audio::around::Place {
        rveg_audio::around::Place { pan: pan.value_at(t), depth: self.depth.value_at(t), center: self.center }
    }
}

/// A part of the sound of a track or of a bus, that a bus gets besides where it all goes: as much of each voice
/// as one likes in the same reverb.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Sent {
    /// The bus that gets it.
    pub to: Id,
    /// How much of it (dB).
    pub level_db: Param,
    /// Taken before the volume and the pan of what it comes from: they change nothing to it.
    #[serde(default, skip_serializing_if = "is_false")]
    pub before: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub off: bool,
    /// Its level drawn on the timeline (display only).
    #[serde(default, skip_serializing_if = "is_false")]
    pub show: bool,
}

impl Sent {
    pub fn new(to: Id, level_db: f32) -> Sent {
        Sent { to, level_db: level_db.into(), before: false, off: false, show: false }
    }
}

/// Audio tracks that sound together, under one volume and the same effects ([`crate::buses`]).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Bus {
    pub id: Id,
    pub name: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub fx: Vec<PluginRef>,
    pub volume_db: Param,
    /// −1 (left) .. 1 (right).
    pub pan: Param,
    #[serde(default, skip_serializing_if = "Around::is_plain")]
    pub around: Around,
    #[serde(default, skip_serializing_if = "is_false")]
    pub muted: bool,
    /// Solo: only the tracks that go to it are heard, with those soloed themselves.
    #[serde(default, skip_serializing_if = "is_false")]
    pub solo: bool,
    /// Volume and pan envelopes drawn on the timeline (display only).
    #[serde(default, skip_serializing_if = "is_false")]
    pub show_volume: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub show_pan: bool,
    /// The bus it goes to in its turn; `None`: straight to the master bus.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bus: Option<Id>,
    /// What other buses get of it besides.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sends: Vec<Sent>,
    /// It goes down while someone speaks on the tracks that do not go to it ([`crate::duck`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duck: Option<Duck>,
}

impl Bus {
    pub fn new(id: Id, name: &str) -> Bus {
        Bus { id, name: name.to_owned(), fx: Vec::new(), volume_db: 0.0.into(), pan: 0.0.into(), around: Around::default(), muted: false, solo: false, show_volume: false, show_pan: false, bus: None, sends: Vec::new(), duck: None }
    }
}

impl AudioTrack {
    pub fn new(id: Id, name: &str) -> AudioTrack {
        AudioTrack { id, name: name.to_owned(), events: Vec::new(), fx: Vec::new(), volume_db: 0.0.into(), pan: 0.0.into(), around: Around::default(), muted: false, solo: false, show_volume: false, show_pan: false, folder: None, bus: None, sends: Vec::new(), duck: None }
    }

    /// The clips that are not off.
    pub fn on(&self) -> impl DoubleEndedIterator<Item = &AudioEvent> {
        self.events.iter().filter(|e| !e.off)
    }

    pub fn add(&mut self, event: AudioEvent) -> &mut Self {
        let i = self.events.partition_point(|e| e.start <= event.start);
        self.events.insert(i, event);
        self
    }

    pub fn sort(&mut self) {
        self.events.sort_by_key(|e| e.start);
    }
}

/// Where a media comes from.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum MediaSource {
        /// File on disk. The path is stored as-is (absolute or relative to the project).
    File { path: PathBuf },
        /// Video generator (solid color, text, test pattern…) at a given size.
    VideoGenerator { generator: PluginRef, width: u32, height: u32 },
        /// Audio generator (sound effect, tone…).
    AudioGenerator { generator: PluginRef },
    /// Another timeline of the project, that of this media ([`crate::timelines`]).
    Timeline,
}

/// A piece of a media kept aside, ready to be placed (see [`crate::pieces`]), in the media's time.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Part {
    pub id: Id,
    pub name: String,
    pub start: Time,
    pub end: Time,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct MediaItem {
    pub id: Id,
    pub name: String,
    pub source: MediaSource,
    /// The beat of its music, once found (or set by hand).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub beats: Option<crate::beats::Beats>,
    /// Its pieces kept aside, in the order of their in points.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub parts: Vec<Part>,
    /// The sounds it brings on the timeline, by their numbers in the file; `None`: all those that
    /// would not be heard twice ([`rveg_audio::Aside`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sounds: Option<Vec<usize>>,
    /// What is said in it, once listened to: one for each of its sounds that was.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub transcripts: Vec<crate::speech::Transcript>,
    /// When someone speaks in it, for what goes down meanwhile ([`crate::duck`]).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub talk: Vec<crate::duck::Talk>,
    /// The details followed in its picture ([`crate::cross`]).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub crosses: Vec<crate::cross::Cross>,
    /// How the camera went in some of its shots ([`crate::filming`]).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub filmings: Vec<crate::filming::Filming>,
    /// The objects cut out of its picture ([`crate::cutout`]).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub cutouts: Vec<crate::cutout::Cutout>,
    /// Its sounds taken apart ([`crate::apart`]).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub apart: Vec<crate::apart::Apart>,
    /// It belongs to the montage (a logo, a texture), or gives its place to another one in a
    /// template; `None`: by what it is ([`crate::slots::staying`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stays: Option<bool>,
    /// A voice recorded here ([`crate::voice_over`]): said again, it is another take of its clip.
    #[serde(default, skip_serializing_if = "is_false")]
    pub recorded: bool,
    /// What the user says of it ([`crate::media_folders`]).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color: Option<crate::markers::MarkerColor>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub note: String,
    /// The folder it was put in.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub folder: Option<Id>,
    /// How its file is read, where the user has a say in it.
    #[serde(default, skip_serializing_if = "Reading::is_usual")]
    pub reading: Reading,
}

impl MediaItem {
    pub fn new(id: Id, name: &str, source: MediaSource) -> MediaItem {
        MediaItem { id, name: name.to_owned(), source, beats: None, parts: Vec::new(), sounds: None, transcripts: Vec::new(), talk: Vec::new(), crosses: Vec::new(), filmings: Vec::new(), cutouts: Vec::new(), apart: Vec::new(), stays: None, recorded: false, tags: Vec::new(), color: None, note: String::new(), folder: None, reading: Reading::default() }
    }

    /// The files it is made of: its own, and those of its sounds taken apart.
    pub fn files(&self) -> impl Iterator<Item = &std::path::PathBuf> {
        let own = if let MediaSource::File { path } = &self.source { Some(path) } else { None };
        own.into_iter().chain(self.apart.iter().map(|a| &a.path))
    }

    pub fn files_mut(&mut self) -> impl Iterator<Item = &mut std::path::PathBuf> {
        let own = if let MediaSource::File { path } = &mut self.source { Some(path) } else { None };
        own.into_iter().chain(self.apart.iter_mut().map(|a| &mut a.path))
    }

    /// The numbered pictures it is, if it is some and one of them is there.
    pub fn series(&self, rt: &crate::Runtime) -> Option<rveg_media::Series> {
        match &self.source {
            MediaSource::File { path } if self.reading.pictures.is_some() => rveg_media::Series::from(&rt.resolve(path)),
            _ => None,
        }
    }

    /// Is it the picture of a place still to be filled?
    pub fn is_empty_slot(&self) -> bool {
        matches!(&self.source, MediaSource::VideoGenerator { generator, .. } if generator.plugin == rveg_video::generator::SLOT_ID)
    }
}

/// Timeline marker (M key): see [`crate::markers`].
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Marker {
    /// 0: none yet, in a file from before they had one ([`crate::markers::adopt`]).
    #[serde(default, skip_serializing_if = "unnamed")]
    pub id: Id,
    pub time: Time,
    /// How long what it marks lasts; zero: it marks a moment.
    #[serde(default, skip_serializing_if = "is_zero_time")]
    pub length: Time,
    /// Its name; empty: its number says enough.
    #[serde(default)]
    pub label: String,
    #[serde(default, skip_serializing_if = "MarkerColor::is_usual")]
    pub color: MarkerColor,
}

fn unnamed(id: &Id) -> bool {
    *id == Id::default()
}

/// A timeline of the project while another one is open ([`crate::timelines`]): what the project
/// itself holds of the one that is.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Timeline {
    /// Its media: its name, and what places it in another one.
    pub media: Id,
    pub width: u32,
    pub height: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub motion_blur: Option<MotionBlur>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub video_tracks: Vec<VideoTrack>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub audio_tracks: Vec<AudioTrack>,
    /// What several of them may go through ([`crate::buses`]).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub buses: Vec<Bus>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub video_output_fx: Vec<PluginRef>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub video_output_grade: Option<Grade>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub master_fx: Vec<PluginRef>,
    pub master_volume_db: Param,
    /// The master volume drawn on the timeline (display only).
    #[serde(default, skip_serializing_if = "is_false")]
    pub show_master: bool,
    /// How loud it comes out in the end ([`crate::loud`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub loudness: Option<Loudness>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub markers: Vec<Marker>,
    /// The folders its tracks are in ([`crate::folders`]).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub folders: Vec<Folder>,
}

/// Something large that does not change where it is: the states of the history, and the threads
/// that render, all hold the same one. It is written as what it holds.
#[derive(Debug)]
pub struct Shared<T>(Arc<T>);

impl<T> Shared<T> {
    pub fn new(value: T) -> Shared<T> {
        Shared(Arc::new(value))
    }

    /// The very same one, not only an equal one.
    pub fn is(&self, other: &Shared<T>) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

impl<T: Clone> Shared<T> {
    pub fn take(self) -> T {
        Arc::unwrap_or_clone(self.0)
    }

    /// To change it: the others that hold it keep it as it was.
    pub fn make_mut(&mut self) -> &mut T {
        Arc::make_mut(&mut self.0)
    }
}

impl<T> Clone for Shared<T> {
    fn clone(&self) -> Shared<T> {
        Shared(self.0.clone())
    }
}

impl<T> std::ops::Deref for Shared<T> {
    type Target = T;

    fn deref(&self) -> &T {
        &self.0
    }
}

impl<T: PartialEq> PartialEq for Shared<T> {
    fn eq(&self, other: &Shared<T>) -> bool {
        self.is(other) || *self.0 == *other.0
    }
}

impl<T: Serialize> Serialize for Shared<T> {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        (**self).serialize(s)
    }
}

impl<'de, T: Deserialize<'de>> Deserialize<'de> for Shared<T> {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Shared<T>, D::Error> {
        T::deserialize(d).map(Shared::new)
    }
}

/// The settings, the tracks, the output and the markers are those of the timeline that is open. The
/// others wait in `timelines`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Project {
    pub settings: ProjectSettings,
    #[serde(default)]
    pub media: Vec<MediaItem>,
    /// The folders they are in ([`crate::media_folders`]).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub media_folders: Vec<crate::media_folders::MediaFolder>,
        /// Track 0 = foreground.
    #[serde(default)]
    pub video_tracks: Vec<VideoTrack>,
    #[serde(default)]
    pub audio_tracks: Vec<AudioTrack>,
    /// What several of them may go through before the master bus ([`crate::buses`]).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub buses: Vec<Bus>,
        /// Effects of the video output bus.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub video_output_fx: Vec<PluginRef>,
        /// Color grade of the final picture, before the output effects.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub video_output_grade: Option<Grade>,
        /// Effects of the audio master bus.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub master_fx: Vec<PluginRef>,
    pub master_volume_db: Param,
    /// The master volume drawn on the timeline (display only).
    #[serde(default, skip_serializing_if = "is_false")]
    pub show_master: bool,
    /// How loud it comes out in the end ([`crate::loud`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub loudness: Option<Loudness>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub markers: Vec<Marker>,
    /// The folders its tracks are in ([`crate::folders`]).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub folders: Vec<Folder>,
    /// The media of the timeline that is open; `None`: the project has no other one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub open_timeline: Option<Id>,
    /// The other timelines, in no particular order.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub timelines: Vec<Shared<Timeline>>,
    /// Its sounds say whether they follow the speed of their picture. Absent from the file: it may be from
    /// before they could, and [`edit::adopt_sounds`](crate::edit::adopt_sounds) makes them ready to.
    #[serde(default, skip_serializing_if = "is_false")]
    pub sounds_follow: bool,
        /// Next free identifier.
    pub next_id: u64,
}

impl Default for Project {
    fn default() -> Self {
        Project::new(ProjectSettings::default())
    }
}

impl Project {
    pub fn new(settings: ProjectSettings) -> Project {
        Project {
            settings,
            media: Vec::new(),
            media_folders: Vec::new(),
            video_tracks: Vec::new(),
            audio_tracks: Vec::new(),
            buses: Vec::new(),
            video_output_fx: Vec::new(),
            video_output_grade: None,
            master_fx: Vec::new(),
            master_volume_db: 0.0.into(),
            show_master: false,
            loudness: None,
            markers: Vec::new(),
            folders: Vec::new(),
            open_timeline: None,
            timelines: Vec::new(),
            sounds_follow: true,
            next_id: 1,
        }
    }

    pub fn new_id(&mut self) -> Id {
        let id = Id(self.next_id);
        self.next_id += 1;
        id
    }

        /// Adds a media and returns its identifier.
    pub fn add_media(&mut self, name: &str, source: MediaSource) -> Id {
        let id = self.new_id();
        self.media.push(MediaItem::new(id, name, source));
        id
    }

    pub fn media_item(&self, id: Id) -> Option<&MediaItem> {
        self.media.iter().find(|m| m.id == id)
    }

    /// Whether media `id` is an adjustment clip ([`rveg_video::generator::ADJUSTMENT_ID`]).
    pub fn is_adjustment(&self, id: Id) -> bool {
        self.media_item(id).is_some_and(|m| matches!(&m.source, MediaSource::VideoGenerator { generator, .. } if generator.plugin == rveg_video::generator::ADJUSTMENT_ID))
    }

    pub fn add_video_track(&mut self, name: &str) -> &mut VideoTrack {
        let id = self.new_id();
        self.video_tracks.push(VideoTrack::new(id, name));
        self.video_tracks.last_mut().expect("track added")
    }

    pub fn add_audio_track(&mut self, name: &str) -> &mut AudioTrack {
        let id = self.new_id();
        self.audio_tracks.push(AudioTrack::new(id, name));
        self.audio_tracks.last_mut().expect("track added")
    }

    /// Where what plays ends: the last clip that is not off.
    pub fn ends(&self) -> Time {
        let v = self.video_tracks.iter().flat_map(|t| t.on()).map(|e| e.end());
        let a = self.audio_tracks.iter().flat_map(|t| t.on()).map(|e| e.end());
        v.chain(a).max().unwrap_or(Time::ZERO)
    }

    /// The project as it plays: without the clips that are off.
    pub fn playing(&self) -> Cow<'_, Project> {
        let all = || self.each_timeline();
        if !all().flat_map(|t| t.video).flat_map(|t| &t.events).any(|e| e.off) && !all().flat_map(|t| t.audio).flat_map(|t| &t.events).any(|e| e.off) {
            return Cow::Borrowed(self);
        }
        let mut p = self.clone();
        p.video_tracks.iter_mut().for_each(|t| t.events.retain(|e| !e.off));
        p.audio_tracks.iter_mut().for_each(|t| t.events.retain(|e| !e.off));
        for t in &mut p.timelines {
            if t.video_tracks.iter().any(|t| t.events.iter().any(|e| e.off)) || t.audio_tracks.iter().any(|t| t.events.iter().any(|e| e.off)) {
                let t = t.make_mut();
                t.video_tracks.iter_mut().for_each(|t| t.events.retain(|e| !e.off));
                t.audio_tracks.iter_mut().for_each(|t| t.events.retain(|e| !e.off));
            }
        }
        Cow::Owned(p)
    }

        /// End of the last event, on or off.
    pub fn duration(&self) -> Time {
        let v = self.video_tracks.iter().flat_map(|t| t.events.iter().map(|e| e.end()));
        let a = self.audio_tracks.iter().flat_map(|t| t.events.iter().map(|e| e.end()));
        v.chain(a).max().unwrap_or(Time::ZERO)
    }

        /// Number of frames to render to cover all that plays.
    pub fn frame_count(&self) -> i64 {
        let rate = self.settings.frame_rate;
        let end = self.ends();
        let n = rate.frame_at(end);
        if rate.time_of_frame(n) < end { n + 1 } else { n }
    }

        /// Checks the project's consistency **before** rendering: an invalid project is refused with
        /// the list of problems, instead of crashing in the middle of an export.
    pub fn validate(&self) -> Result<(), Vec<String>> {
        let mut errors = Vec::new();
        let s = &self.settings;
        if s.width == 0 || s.height == 0 || s.width % 2 == 1 || s.height % 2 == 1 || s.width > 16384 || s.height > 16384 {
            errors.push(tr!("invalid output size: {width}×{height} (even dimensions required)", width = s.width, height = s.height));
        }
        if FrameRate::reduced(s.frame_rate.num as u64, s.frame_rate.den as u64).is_none() {
            errors.push(tr!("invalid frame rate: {num}/{den} (1 to {max} fps)", num = s.frame_rate.num, den = s.frame_rate.den, max = FrameRate::MAX_FPS));
        }
        if !(8_000..=384_000).contains(&s.sample_rate) || !(1..=8).contains(&s.channels) {
            errors.push(tr!("invalid audio format: {rate} Hz, {channels} channels", rate = s.sample_rate, channels = s.channels));
        }
        let mut ids = std::collections::HashSet::new();
        let mut check_id = |id: Id, errors: &mut Vec<String>| {
            if !ids.insert(id) || id.0 >= self.next_id {
                errors.push(tr!("identifier {id} duplicated or out of range", id = id.0));
            }
        };
        for m in &self.media {
            check_id(m.id, &mut errors);
        }
        for m in self.markers.iter().chain(self.timelines.iter().flat_map(|t| &t.markers)) {
            check_id(m.id, &mut errors);
        }
        for track in self.each_timeline().flat_map(|t| t.video) {
            check_id(track.id, &mut errors);
            for (i, e) in track.events.iter().enumerate() {
                check_id(e.id, &mut errors);
                let at = tr!("video track “{track}”, event {event}", track = track.name, event = i + 1);
                if self.media_item(e.media).is_none() {
                    errors.push(tr!("{at}: media {media} not found", at = at, media = e.media.0));
                }
                if e.length <= Time::ZERO {
                    errors.push(tr!("{at}: zero or negative length", at = at));
                }
                if !(e.playback_rate.is_finite() && e.playback_rate > 0.0) {
                    errors.push(tr!("{at}: invalid playback rate ({rate})", at = at, rate = e.playback_rate));
                }
                if i > 0 && track.events[i - 1].start > e.start {
                    errors.push(tr!("{at}: events out of order", at = at));
                }
            }
        }
        for track in self.each_timeline().flat_map(|t| t.audio) {
            check_id(track.id, &mut errors);
            for (i, e) in track.events.iter().enumerate() {
                check_id(e.id, &mut errors);
                let at = tr!("audio track “{track}”, event {event}", track = track.name, event = i + 1);
                if self.media_item(e.media).is_none() {
                    errors.push(tr!("{at}: media {media} not found", at = at, media = e.media.0));
                }
                if e.length <= Time::ZERO {
                    errors.push(tr!("{at}: zero or negative length", at = at));
                }
                if !(e.playback_rate.is_finite() && e.playback_rate > 0.0) {
                    errors.push(tr!("{at}: invalid playback rate ({rate})", at = at, rate = e.playback_rate));
                }
                if i > 0 && track.events[i - 1].start > e.start {
                    errors.push(tr!("{at}: events out of order", at = at));
                }
            }
        }
        errors.extend(self.timeline_errors());
        if errors.is_empty() { Ok(()) } else { Err(errors) }
    }

    /// Video events that a transition cannot place: a third one over two others, or one that ends
    /// before the one it covers. They play all the same (the last two count), but nobody wants them
    /// from a command that lays clips by itself.
    pub fn crowded(&self) -> usize {
        let on = |events: &[VideoEvent]| (1..events.len()).filter(|&i| events[i - 1].end() >= events[i].end() || i >= 2 && events[i - 2].end() > events[i].start).count();
        self.video_tracks.iter().map(|t| on(&t.events)).sum()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

        /// Default curves of fades and crossfades, measured in Vegas Pro 2026.
    #[test]
    fn default_fade_curves_follow_vegas() {
        assert_eq!(Fade::NONE.curve_or_default(false, true), Curve::Smooth);
        assert_eq!(Fade::NONE.curve_or_default(true, true), Curve::Fast);
        assert_eq!(Fade::NONE.curve_or_default(true, false), Curve::Slow);
        // A curve already chosen, or a fade already dragged, keeps its own.
        assert_eq!(Fade { curve: Curve::Linear, ..Fade::NONE }.curve_or_default(true, true), Curve::Linear);
        assert_eq!(Fade::new(Time::from_seconds(1.0), Curve::Smooth).curve_or_default(true, true), Curve::Smooth);
        assert_eq!(AudioEvent::new(Id(1), Id(2), Time::ZERO, Time::from_seconds(1.0)).transition_curve, Curve::Fast);
        assert_eq!(VideoEvent::new(Id(1), Id(2), Time::ZERO, Time::from_seconds(1.0)).transition_curve, Curve::Smooth);
    }

        /// A file from before this setting (audio crossfade absent) keeps its smooth curve.
    #[test]
    fn old_audio_crossfades_stay_smooth() {
        let json = r#"{"id":1,"media":2,"start":0,"length":705600000}"#;
        let e: AudioEvent = serde_json::from_str(json).unwrap();
        assert_eq!(e.transition_curve, Curve::Smooth);
        let saved = serde_json::to_string(&AudioEvent::new(Id(1), Id(2), Time::ZERO, Time::from_seconds(1.0))).unwrap();
        assert!(saved.contains("\"transition_curve\":\"fast\""), "{saved}");
    }

    /// Up to 0.8.0, the motion blur had a number of samples, and a project did not open without it.
    #[test]
    fn motion_blur_keeps_its_opening_between_versions() {
        let old: MotionBlur = serde_json::from_str(r#"{"samples":8,"shutter":0.7}"#).unwrap();
        assert_eq!(old.shutter, 0.7);
        let new: MotionBlur = serde_json::from_str(r#"{"shutter":0.7}"#).unwrap();
        assert_eq!(new, MotionBlur::new(0.7));
        assert_eq!(serde_json::to_string(&new).unwrap(), r#"{"samples":16,"shutter":0.7}"#);
    }

    #[test]
    fn motion_blur_turned_off_and_on_again_is_as_it_was() {
        let mut blur = MotionBlur::new(0.8);
        blur.turn(false);
        assert!(!blur.is_on() && blur.shutter == 0.0 && blur.strength() == 0.8);
        // Also in a project closed in between, and turned off twice.
        let mut blur: MotionBlur = serde_json::from_str(&serde_json::to_string(&blur).unwrap()).unwrap();
        blur.turn(false);
        blur.turn(true);
        assert_eq!(blur, MotionBlur::new(0.8));
        let mut never = MotionBlur::new(0.0);
        never.turn(true);
        assert_eq!(never, MotionBlur::new(MotionBlur::USUAL));
    }
}
