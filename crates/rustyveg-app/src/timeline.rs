//! The timeline: all the editing happens here, with the mouse. The Normal tool does almost
//! everything without switching tools; the toolbar at the bottom left (and D / Shift+D / Ctrl+D)
//! gives its modes and the Envelope, Selection and Zoom tools (see `tools`).
//!
//! - drag an event: move it (and change track); Shift turns off snapping; **Alt**: slip (the
//!   media moves under it); **Ctrl + Alt**: slide (it moves over its media, its neighbors follow;
//!   on a crossfade: the crossfade moves);
//! - drag an edge: trim (in an overlap, the end of the covered clip comes in front of the next
//!   clip, like its start); **Ctrl + drag** an edge: time stretch (the playback rate changes,
//!   picture and sound together); **Alt**: slip trim; **Ctrl + Alt**: rolling edit. The preview
//!   shows the frame of the edge in hand (see `edge_view`);
//! - pull an upper corner, then drag the yellow bar: fade-in / fade-out;
//! - the line over a sound clip: its volume (see `volume`), up and down; double-click = point;
//! - a clip dragged past the tracks makes one; on another track, it holds on to the moment it was at;
//! - icons at the top right of a video clip: Pan/Crop and Effects panels;
//! - track headers: M (mute), S (solo), FX (track effects);
//! - track envelopes (`V` / `P` or the header menu): volume, pan, opacity, over the events;
//!   drag the line or a point, double-click = point, right-click = curve;
//! - overlap two events: automatic crossfade; drop a transition on it: change it;
//! - right-click on a fade's bar, inside it, or in an overlap: its curve;
//! - velocity line: right-click between two points: the curve of that part; double-click: point;
//! - velocity point: its speed on hover; double-click: back to 100 %; right-click: type it (field
//!   already selected), ready-made speeds, delete, curve;
//! - click anywhere in a track after a copy: Ctrl+V pastes there;
//! - drag near an edge: the timeline scrolls by itself;
//! - wheel: zoom around the mouse; Ctrl + wheel: tracks; Shift + wheel: scrolling;
//!   Ctrl + Shift + wheel: cursor (or edge in keyboard trimming); with Alt: frame by frame;
//! - Shift + click: range selection; Ctrl + Shift + drag on an event: region;
//!   double-click on an event: region over its whole extent;
//! - click in the ruler: move the cursor; right-click: the event's menu;
//! - drag and drop from the panels: media, effects, transitions; from Explorer: files, placed
//!   where they are released. A dragged media shows its ghost: the place it will take
//!   (picture, sound, duration).

use std::collections::HashMap;
use std::sync::{Arc, Weak};

use rveg_core::i18n::{n_, tr};
use rveg_core::{Curve, Envelope, FrameRate, Keyframe, MAX_VELOCITY, MIN_VELOCITY, PluginRef, Time, tr, trn};
use rveg_audio::outline::CELL;
use rveg_engine::edit::{self, Kind};
use rveg_engine::markers;
use rveg_engine::pace::Pace;
use rveg_engine::pieces;
use rveg_engine::{buses as routes, sounds, streams};
use rveg_engine::transitions::{self, Overlap, overlap_of};
use rveg_engine::{AudioEvent, Fade, Id, Project, Sent, VideoEvent};
use rveg_video::animate::Motion;
use rveg_video::VideoSource;
use eframe::egui::{self, Align2, Color32, CursorIcon, Pos2, Rect, Sense, Stroke, StrokeKind, Vec2, pos2, vec2};

use crate::app::{Aimed, FxTarget, Payload, State};
use crate::curves::{What, Which};
use crate::shapes::Shapes;
use crate::dock::Tab;
use crate::edge_view::{self, Held};
use crate::file_drop::FileDrag;
use crate::keys::{self, Cmd};
use crate::thumbs::Thumbs;
use crate::tools::{self, Glyph, Mode, Tool};
use crate::{icons, theme, transition_ui};

mod buses;
pub use buses::{buses_shown, envelopes_menu, show_buses};
mod flags;
pub(crate) mod tracks;
mod volume;

pub(crate) use volume::LOUDEST as LOUDEST_CLIP;

const HEADER_W: f32 = 176.0;
const RULER_H: f32 = 28.0;
/// Render region band, above the ruler.
const REGION_H: f32 = 17.0;
/// Distance (px) at which the mouse "grabs" the playhead.
const CURSOR_GRAB: f32 = 5.0;
const VIDEO_H: f32 = 76.0;
const AUDIO_H: f32 = 64.0;
/// Possible heights of a track (drag the bottom edge of its header).
const MIN_TRACK_H: f32 = 40.0;
const MAX_TRACK_H: f32 = 360.0;
const STRIP_H: f32 = 16.0;
const EDGE: f32 = 6.0;
const SNAP_PX: f32 = 9.0;
/// A clip that changes track keeps its moment up to this far (pixels) to the side.
const HOLD_PX: f64 = 28.0;
/// How far above the first track a video clip makes one (pixels).
const ABOVE_PX: f32 = 14.0;
/// A transition dragged this close (pixels) to a cut goes on it.
const CUT_GRAB: f32 = 14.0;
const SCROLLBAR_H: f32 = 12.0;
/// Band at the bottom: the edit tools (under the headers) and the scroll bar.
const BOTTOM_H: f32 = 24.0;
/// Bar at the right that scrolls the tracks, when they do not all fit.
const TRACKS_BAR_W: f32 = 16.0;
/// Room kept below the last track, to drop a clip there.
const BELOW_TRACKS: f32 = 40.0;
/// What a notch of the wheel scrolls the tracks by: most of one.
const TRACKS_NOTCH: f32 = 60.0;

pub(crate) const BG: Color32 = theme::TABS_BG;
pub(crate) const LANE_A: Color32 = Color32::from_rgb(33, 35, 41);
const LANE_B: Color32 = Color32::from_rgb(29, 31, 37);
pub(crate) const HEADER_BG: Color32 = theme::BAR;
const HEADER_SEL: Color32 = Color32::from_rgb(52, 60, 82);
const HEADER_AIMED: Color32 = Color32::from_rgb(45, 49, 62);
pub(crate) const CURSOR: Color32 = theme::CURSOR;
const REGION: Color32 = Color32::from_rgb(90, 190, 255);
/// Yellow bar and square of the fades.
const HANDLE: Color32 = theme::MARK;
const HANDLE_HOT: Color32 = Color32::from_rgb(255, 234, 164);
/// Auto-scroll: margin (px) near the track edges where it starts during a drag.
const AUTOSCROLL_ZONE: f32 = 36.0;
pub(crate) const TEXT: Color32 = theme::TEXT;
pub(crate) const DIM: Color32 = theme::DIM;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Zone {
    Body,
    Left,
    Right,
    FadeIn,
    FadeOut,
    /// Point `n` of the velocity envelope.
    VelKey(usize),
    /// Line of the velocity envelope (double-click: new point).
    VelLine,
    /// The event's Pan/Crop icon (click: opens the Pan/Crop panel).
    PanCropIcon,
    /// The event's effects icon (click: opens the effects panel).
    FxIcon,
    /// The event's color grading icon (click: opens the Color panel).
    ColorIcon,
    /// The mark of an event that has several takes (click: their list).
    Takes,
    /// Point of a track envelope (the `Hit` then designates the track, not an event), or of the
    /// volume of a sound clip ([`TrackEnv::Clip`]: the `Hit` designates the clip).
    EnvKey(TrackEnv, usize),
    /// Line of an envelope: drag = raise or lower that segment; double-click
    /// = new point.
    EnvLine(TrackEnv),
    /// The inner end of the band of the event's animation `index` (its entrance, or its exit):
    /// drag = its length.
    Motion { index: usize, out: bool },
    /// The handle of a transition, at the bottom of an overlap (the `Hit` designates the incoming
    /// event): click = pick it, drag = move it along the cut.
    Transition,
    /// An end of that handle (`left`: its start): drag = longer or shorter, around its middle.
    TransitionEnd { left: bool },
}

/// The name of the animation `index` of `e` and how long it comes in or goes out.
fn motion_of(rt: &rveg_engine::Runtime, e: &VideoEvent, index: usize) -> Option<(String, f64)> {
    let r = e.fx.get(index)?;
    let f = rt.registry.video_fx(&r.plugin)?;
    match f.motion(&rveg_core::Params::new(f.info().params, &r.params))? {
        Motion::In(d) | Motion::Out(d) => Some((tr(f.info().name).to_owned(), d.min(e.length.seconds()))),
        Motion::Loop(_) => None,
    }
}

/// Height of an animation's band, at the bottom of its event.
const MOTION_H: f32 = 6.0;
/// An animation's band: teal, apart from the fades' yellow.
const MOTION: Color32 = Color32::from_rgb(70, 205, 195);
const MOTION_HOT: Color32 = Color32::from_rgb(150, 255, 245);

/// The animations of a chain that come in or go out ([`rveg_video::animate::Motion`]), by their
/// place in it: (index, seconds, out). Loops aside.
fn motions(rt: &rveg_engine::Runtime, fx: &[PluginRef]) -> Vec<(usize, rveg_video::animate::Motion)> {
    fx.iter()
        .enumerate()
        .filter(|(_, r)| r.enabled)
        .filter_map(|(i, r)| {
            let f = rt.registry.video_fx(&r.plugin)?;
            Some((i, f.motion(&rveg_core::Params::new(f.info().params, &r.params))?))
        })
        .collect()
}

/// Width of an event icon.
const ICON_W: f32 = 17.0;

/// Color, Pan/Crop and effects icons, at the top right of the visible part of a wide enough
/// event (`x0`, `x1`: visible edges; `top`: top of the event). An audio event has only the
/// last one, effects.
fn event_icons(x0: f32, x1: f32, top: f32) -> Option<[Rect; 3]> {
    if x1 - x0 < 116.0 {
        return None;
    }
    let fx = Rect::from_min_size(pos2(x1 - 13.0 - ICON_W, top + 2.0), vec2(ICON_W, STRIP_H - 4.0));
    let step = vec2(-(ICON_W + 1.0), 0.0);
    Some([fx.translate(step * 2.0), fx.translate(step), fx])
}

/// The mark of a clip that has several takes, at the left end of its strip (the corner stays to the
/// fade), and which one plays; `x`: what is seen of it.
fn takes_mark(project: &Project, id: Id, kind: Kind, (x0, x1): (f32, f32), top: f32) -> Option<(Rect, (usize, usize))> {
    let takes = match kind {
        Kind::Video => &edit::video_event(project, id)?.takes,
        Kind::Audio => &edit::audio_event(project, id)?.takes,
    };
    let count = rveg_engine::takes::count(takes)?;
    crate::takes_ui::mark_rect(x0 + 8.0, x1, top, STRIP_H, count).map(|r| (r, count))
}

/// Which `icons` of an event show: all of them beside a `name` that is whole, or under the mouse
/// (`hot`); otherwise only those that say something (`lit`), and the name takes the rest. They keep
/// their place, and answer to a click all the same. `left`: visible edge of the event.
fn icons_shown<const N: usize>(painter: &egui::Painter, icons: [Rect; N], lit: [bool; N], left: f32, name: &str, hot: bool) -> [Option<Rect>; N] {
    let width = painter.layout_no_wrap(name.to_owned(), theme::font(theme::SMALL), TEXT).size().x;
    let all = hot || left + 6.0 + width + 4.0 <= icons[0].left();
    std::array::from_fn(|i| (all || lit[i]).then_some(icons[i]))
}

/// Vertical band where a track's velocity envelope is drawn.
fn vel_band(row: &Row) -> (f32, f32) {
    (row.top + STRIP_H + 6.0, row.top + row.height - 8.0)
}

/// How far `p` is from a line of height `y`: where it is steep, a pixel aside is a long way up.
fn line_distance(y: impl Fn(f32) -> f32, p: Pos2) -> f32 {
    let at = |i: i32| pos2(p.x + i as f32, y(p.x + i as f32));
    let to = |(a, b): (Pos2, Pos2)| {
        let ab = b - a;
        let u = ((p - a).dot(ab) / ab.length_sq().max(1e-6)).clamp(0.0, 1.0);
        (a + ab * u).distance(p)
    };
    (-4..4).map(|i| to((at(i), at(i + 1)))).fold(f32::INFINITY, f32::min)
}

/// The part of an envelope between two of its points, at time `t`: the number of the first one, which
/// carries its curve. `None`: before the first point or after the last one.
fn part_at<T: rveg_core::Lerp>(env: &Envelope<T>, t: Time) -> Option<usize> {
    let after = env.keys().partition_point(|k| k.time <= t);
    (after > 0 && after < env.keys().len()).then(|| after - 1)
}

/// The velocity envelope drawn on a clip, and changed there: a sound that takes the speed of its
/// picture has its line on the picture.
fn own_velocity(p: &Project, id: Id) -> Option<&Envelope<f64>> {
    edit::velocity(p, id).filter(|_| edit::speed_owner(p, id) == id)
}

/// Vertical position of a velocity: −100 % at the bottom, 100 % at mid-height, 1000 % at the top. The
/// curves follow this line ([`rveg_core::speed_height`]): what is drawn is what is seen.
fn vel_y(v: f64, top: f32, bottom: f32) -> f32 {
    bottom - rveg_core::speed_height(v).clamp(0.0, 1.0) as f32 * (bottom - top)
}

/// `near`: how close (px) 0 % and 100 % catch it, if at all.
fn vel_from_y(y: f32, top: f32, bottom: f32, near: f32) -> f64 {
    let frac = ((bottom - y) / (bottom - top)).clamp(0.0, 1.0) as f64;
    let v = rveg_core::speed_at_height(frac);
    // Soft snap at 0 % and 100 %.
    for target in [0.0, 1.0] {
        if (v - target).abs() < 0.04 && (vel_y(target, top, bottom) - y).abs() <= near {
            return target;
        }
    }
    (v * 100.0).round() / 100.0
}

/// The velocity `v` moved `down` px.
fn vel_moved(v: f64, down: f32, (top, bottom): (f32, f32), near: f32) -> f64 {
    if down == 0.0 { v } else { vel_from_y(vel_y(v, top, bottom) + down, top, bottom, near) }
}

#[derive(Clone, Copy, Debug)]
struct Row {
    kind: Kind,
    track: usize,
    /// Track identifier (stable, unlike the index).
    id: Id,
    top: f32,
    height: f32,
}

/// Transition under the mouse: a right-click inside it offers its curve.
#[derive(Clone, Copy, Debug, PartialEq)]
enum FadeSpot {
    /// Fade-in (`fade_in`) or fade-out of an event.
    Edge { id: Id, kind: Kind, fade_in: bool, length: Time },
    /// Overlap of two events: the incoming one carries the transition and its curve.
    Cross { outgoing: Id, incoming: Id, kind: Kind, length: Time },
}

#[derive(Clone, Copy, Debug)]
struct Hit {
    id: Id,
    kind: Kind,
    zone: Zone,
}

/// What dragging an event does, given the tool, its mode and the held keys.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Action {
    Move,
    Shuffle,
    Slip,
    Slide,
    Trim,
    /// Trim that always ripples (shuffle mode).
    RippleTrim,
    Stretch,
    SlipTrim,
    Roll,
    SplitTrim,
}

impl Action {
    /// Mouse cursor: its base and its badge (`None`: the system's grab or resize cursor).
    fn cursor(self) -> Option<(Glyph, Option<Glyph>)> {
        match self {
            Action::Move | Action::Trim => None,
            Action::RippleTrim => Some((Glyph::Resize, Some(Glyph::Shuffle))),
            Action::Stretch => Some((Glyph::Resize, Some(Glyph::Stretch))),
            Action::SlipTrim => Some((Glyph::Resize, Some(Glyph::Slip))),
            Action::Roll => Some((Glyph::Resize, Some(Glyph::Slide))),
            Action::Shuffle => Some((Glyph::Arrow, Some(Glyph::Shuffle))),
            Action::Slip => Some((Glyph::Arrow, Some(Glyph::Slip))),
            Action::Slide => Some((Glyph::Arrow, Some(Glyph::Slide))),
            Action::SplitTrim => Some((Glyph::Arrow, Some(Glyph::SplitTrim))),
        }
    }
}

/// What dragging `zone` (an edge, or else the body) of an event does with the Normal tool in
/// `mode`. Held keys give the same actions in every mode: Alt slips, Ctrl + Alt slides (on an
/// edge: rolls the cut), Ctrl on an edge stretches (in the stretch mode: trims).
fn event_action(mode: Mode, zone: Zone, m: egui::Modifiers) -> Action {
    let (ctrl, alt) = (m.ctrl || m.command, m.alt);
    if matches!(zone, Zone::Left | Zone::Right) {
        return match (ctrl, alt) {
            (true, true) => Action::Roll,
            (false, true) => Action::SlipTrim,
            (true, false) if mode == Mode::Stretch => Action::Trim,
            (true, false) => Action::Stretch,
            (false, false) => match mode {
                Mode::Normal | Mode::SplitTrim => Action::Trim,
                Mode::Shuffle => Action::RippleTrim,
                Mode::Slip => Action::SlipTrim,
                Mode::Slide => Action::Roll,
                Mode::Stretch => Action::Stretch,
            },
        };
    }
    match (ctrl, alt) {
        (true, true) => Action::Slide,
        (false, true) => Action::Slip,
        _ => match mode {
            Mode::Normal | Mode::Stretch => Action::Move,
            Mode::Shuffle => Action::Shuffle,
            Mode::Slip => Action::Slip,
            Mode::Slide => Action::Slide,
            Mode::SplitTrim => Action::SplitTrim,
        },
    }
}

impl Zone {
    /// The body of an event, or a line drawn over it.
    fn is_body(self) -> bool {
        matches!(self, Zone::Body | Zone::VelLine | Zone::EnvLine(TrackEnv::Clip))
    }

    /// A point or the line of a track's envelope, not of a clip's.
    fn is_track_env(self) -> bool {
        matches!(self, Zone::EnvKey(env, _) | Zone::EnvLine(env) if env != TrackEnv::Clip)
    }
}

/// The volume line of a clip only answers to a plain drag, or with Ctrl: an action asked for with a
/// held key or a mode (slip, slide, shuffle, split trim) takes the clip under it.
fn volume_or_body(zone: Zone, tool: Tool, mode: Mode, m: egui::Modifiers) -> Zone {
    let line = zone == Zone::EnvLine(TrackEnv::Clip);
    let taken = tool == Tool::Selection || tool == Tool::Normal && (m.alt || !matches!(mode, Mode::Normal | Mode::Stretch));
    if line && taken { Zone::Body } else { zone }
}

/// The thumb of a bar `along` pixels long, for `view` pixels in sight and `hidden` more, scrolled by
/// `scroll`: where it starts, and its length.
fn thumb(along: f32, view: f32, hidden: f32, scroll: f32) -> (f32, f32) {
    let along = along.max(0.0);
    let length = (along * view.max(0.0) / (view.max(0.0) + hidden).max(1.0)).max(24.0).min(along);
    ((along - length) * (scroll / hidden.max(1.0)).clamp(0.0, 1.0), length)
}

/// The type and the number of the track at height `y`.
fn row_under(rows: &[Row], y: f32) -> Option<(Kind, usize)> {
    rows.iter().find(|r| y >= r.top && y < r.top + r.height).map(|r| (r.kind, r.track))
}

/// The track of type `kind` a clip held at height `y` goes to, `rows` being those it came from, which
/// end at `end`, and `count` how many there are of its type: below them all, one past the last of its
/// type; above the first pictures, −1. `None`: tracks of the other type.
fn aimed_track(rows: &[Row], (end, count): (f32, usize), kind: Kind, y: f32) -> Option<i64> {
    let first = rows.first()?;
    if y >= end {
        return Some(count as i64);
    }
    // A little further than the edge: the mouse often goes over it during a move along the track.
    if y < first.top - ABOVE_PX && kind == Kind::Video {
        return Some(-1);
    }
    // On the line of a folder: the track above it.
    let (under, track) = rows.iter().rev().find(|r| y >= r.top).or(Some(first)).map(|r| (r.kind, r.track))?;
    (under == kind).then_some(track as i64)
}

/// Over the tracks, whether the playhead comes before what lies beneath it (`under`), so it can be
/// grabbed along its height: over an event's body and over the velocity and envelope lines. The
/// edges and the small handles (points, fades, icons) keep priority: on a cut, where the playhead
/// often is, one trims. So do Ctrl and Alt, which ask for an event action (slip, slide, roll,
/// stretch); Ctrl + Shift draws a region.
fn playhead_first(under: Option<Zone>, m: egui::Modifiers) -> bool {
    let ctrl = m.ctrl || m.command;
    match under {
        None => !(ctrl && m.shift),
        Some(Zone::Body | Zone::VelLine | Zone::EnvLine(_)) => !ctrl && !m.alt,
        Some(_) => false,
    }
}

/// What a rectangle drawn with the mouse does.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Sweep {
    /// Selection tool: selects the events.
    Select,
    /// Envelope tool: selects the envelope points.
    Envelope,
    /// Zoom tool: zooms on that time and on those tracks.
    Zoom,
}

impl Sweep {
    fn glyph(self) -> Glyph {
        match self {
            Sweep::Select => Glyph::Selection,
            Sweep::Envelope => Glyph::Envelope,
            Sweep::Zoom => Glyph::ZoomIn,
        }
    }

    fn color(self) -> Color32 {
        match self {
            Sweep::Select => Color32::from_rgb(120, 200, 255),
            Sweep::Envelope => HANDLE,
            Sweep::Zoom => Color32::from_rgb(235, 238, 245),
        }
    }
}

/// What a rectangle covers: what it encloses, its time range on every track, or its tracks over
/// all their length. A right-click while drawing it goes from one to the next.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Axis {
    Both,
    Time,
    Tracks,
}

impl Axis {
    fn next(self) -> Axis {
        match self {
            Axis::Both => Axis::Time,
            Axis::Time => Axis::Tracks,
            Axis::Tracks => Axis::Both,
        }
    }

    fn name(self) -> &'static str {
        tr(match self {
            Axis::Both => n_("Rectangle"),
            Axis::Time => n_("Time range, all tracks"),
            Axis::Tracks => n_("Whole tracks"),
        })
    }
}

/// A selected point of a track envelope (Envelope tool).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct EnvPoint {
    kind: Kind,
    track: Id,
    env: TrackEnv,
    index: usize,
}

enum Drag {
    None,
    /// The playhead: under the mouse, or as far from it as it was taken ([`Timeline::apart`]).
    Scrub,
    Pan { scroll0: (f64, f32), from: Pos2 },
    /// The events `ids` move, `anchor` grabbed at `t0` (s) on the track `from`.
    Move { ids: Vec<Id>, anchor: Id, t0: f64, from: Option<(Kind, usize)> },
    /// Trim (`stretch`: time stretch); `ripple`: a ripple mode that replaces the current one.
    Trim { id: Id, left: bool, stretch: bool, ripple: Option<edit::Ripple> },
    /// Slip: the media moves under the event, grabbed at `t0` (s).
    Slip { id: Id, t0: f64 },
    /// Slip trim: the edge moves with its media.
    SlipTrim { id: Id, left: bool },
    /// Slide: the event moves over its media, grabbed at `t0` (s); its neighbors follow.
    Slide { id: Id, t0: f64 },
    /// Rolling edit of the cut at an edge, grabbed at `t0` (s).
    Roll { id: Id, left: bool, t0: f64 },
    /// Shuffle: the selection goes in at the cut of `anchor`'s track nearest to where its start
    /// is taken (grabbed at `t0`, s).
    Shuffle { ids: Vec<Id>, anchor: Id, t0: f64 },
    /// Split trim: split at `at`, then what the mouse covers goes.
    SplitTrim { id: Id, at: Time },
    /// Rectangle started at time `t0` (s) and at height `y0` in the tracks' content (scrolling
    /// included); `add`: Ctrl held, what it covers is added to what was selected before.
    Rect { sweep: Sweep, axis: Axis, t0: f64, y0: f32, add: bool, events: Vec<Id>, points: Vec<EnvPoint> },
    /// The selected envelope points, grabbed at time `t0` (s) and at height `y0`.
    EnvKeys { t0: f64, y0: f32 },
    VelKey { id: Id, index: usize },
    /// Point of a track envelope.
    EnvKey { kind: Kind, track: Id, env: TrackEnv, index: usize },
    /// Segment of a track envelope, grabbed at time `t0` (s) and at height `y0`.
    EnvLine { kind: Kind, track: Id, env: TrackEnv, t0: f64, y0: f32 },
    /// The volume line of a sound clip.
    ClipVolume(volume::Held),
    Fade { id: Id, fade_in: bool },
    /// A transition moves along its cut, grabbed at `t0` (s).
    TransitionMove { overlap: Overlap, t0: f64 },
    /// The length of the transitions picked, by an end of `grabbed`.
    TransitionLength { all: Vec<Overlap>, grabbed: Overlap, left: bool },
    /// The length of the entrance or exit animation `index` of event `id`.
    Motion { id: Id, index: usize, out: bool },
    ScrollBar { scroll0: f64, x0: f32, secs_per_px: f64 },
    /// `grab`: where the thumb of the bar of the tracks is held, from its top.
    TracksBar { grab: f32 },
    /// Drawing the render region (or moving one of its ends): the other end stays fixed.
    Region { anchor: Time },
    /// Moving the whole region.
    RegionMove { a0: Time, b0: Time, t0: f64 },
    /// The markers `ids` move, by the flag of `anchor`.
    Markers { ids: Vec<Id>, anchor: Id },
    /// An end of the marker `id` moves alone.
    MarkerEnd { id: Id, edge: markers::Edge },
}

/// How what is pressed follows the mouse ([`crate::grip`]): at once, or once it is no longer a slow
/// click.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Taken {
    Point,
    Body,
}

/// Where the mouse is in the region band.
enum RegionZone {
    /// On a handle: the other end of the region, which does not move.
    Edge(Time),
    Inside,
    Outside,
}

/// Something measured on a sound, by the address of that sound.
type BySound<T> = HashMap<usize, (Weak<dyn rveg_audio::AudioSource>, T)>;

pub struct Timeline {
    pub px_per_sec: f32,
    /// Zoom, time and height shown of the timelines that were open, by their tracks; the tracks of
    /// the one that is open.
    sights: HashMap<Id, (f32, f64, f32)>,
    open: Vec<Id>,
    /// Time (s) at the left edge of the tracks.
    pub scroll: f64,
    pub scroll_y: f32,
    drag: Drag,
    /// Where the gesture started: time (s) and height on screen.
    taken: (f64, f32),
    /// How far (s) what it moves is from the mouse: it was taken a little beside, and stays so.
    apart: f64,
    /// How far (px) the magnets pull, along each axis ([`crate::grip::pull`]).
    pull: Vec2,
    context: Option<Id>,
    context_key: Option<(Id, usize)>,
    /// "Speed" field of a velocity point's menu: typed text, and already focused?
    vel_entry: (String, bool),
    /// Moment of the last right-click.
    context_time: Time,
    /// Right-click in the region band.
    context_region: bool,
    /// Right-click on the ruler: on the flag of a marker, or beside.
    context_ruler: Option<bool>,
    /// The flags of the markers, as last drawn.
    flags: Vec<flags::Flag>,
    /// Where those that last can be taken by their end.
    ends: Vec<(Id, Rect)>,
    /// Right-click in a fade or an overlap.
    context_fade: Option<FadeSpot>,
    /// Right-click on a track envelope (point or line).
    context_env: Option<EnvContext>,
    /// Right-click on the velocity line of an event, at this time of the event.
    context_speed: Option<(Id, Time)>,
    /// The part of a velocity line under the mouse, or whose menu is open: it lights up.
    lit_speed: Option<(Id, usize)>,
    thumbs: Thumbs,
    /// When each sound effect of the tracks strikes, in its media. The sounds are held weakly:
    /// their address is not given to another one as long as its moment is here.
    strikes: BySound<Time>,
    lanes_width: f32,
    /// Height of the enlarged or reduced tracks (the others keep the normal height).
    heights: HashMap<Id, f32>,
    /// Track being resized: (track, starting height, starting y).
    resizing: Option<(Id, f32, f32)>,
    /// Heights from before all the tracks were reduced (key left of 1), to restore them.
    saved_heights: Option<HashMap<Id, f32>>,
    /// The folders of tracks that are closed, as of this frame, and those asked to open since.
    closed: std::collections::BTreeSet<Id>,
    to_open: Vec<Id>,
    /// The lines of the folders, at the last frame.
    heads: Vec<tracks::Head>,
    /// The buses on the timeline ([`buses`]).
    buses: buses::Pane,
    /// Tracks held by their headers, and the name of a track or a folder being typed.
    held: Option<tracks::Held>,
    naming: tracks::Naming,
    /// Visible height of the tracks (previous frame).
    view_h: f32,
    /// Event buttons (color, Pan/Crop, effects) shown (Ctrl+Shift+C).
    pub show_buttons: bool,
    /// Waveforms shown (Ctrl+Shift+W).
    pub show_waves: bool,
    /// Track envelopes shown (Ctrl+Shift+E).
    pub show_envs: bool,
    /// Vertical magnification of the waveforms (Shift+↑ / Shift+↓).
    pub wave_zoom: f32,
    /// Files dragged from Explorer over the window (their ghost).
    pub file_drag: Option<FileDrag>,
    /// Tracks at the previous frame: where a dropped file would land.
    geom: Option<Geom>,
    /// Envelope points selected with the Envelope tool.
    env_sel: Vec<EnvPoint>,
    /// A right-click changed what a rectangle covers: its release opens no menu.
    menu_blocked: bool,
}

/// Layout of the tracks at the last frame.
struct Geom {
    lanes: Rect,
    lane_left: f32,
    rows: Vec<Row>,
}

/// Where a media dropped on the timeline lands: the time and the tracks (a track that does not
/// exist yet will be created).
#[derive(Copy, Clone, Debug, PartialEq)]
pub struct DropSpot {
    pub at: Time,
    pub video_track: usize,
    pub audio_track: usize,
}

/// What a dropped media does to the clip it is dropped on.
#[derive(Clone, Debug)]
pub enum Onto {
    /// It takes its place, or that of the clips of the same place of the montage.
    Place(rveg_engine::slots::Slot),
    /// It becomes one of its takes.
    Take(Id),
}

impl From<Onto> for crate::spots_ui::To {
    fn from(onto: Onto) -> Self {
        match onto {
            Onto::Place(slot) => crate::spots_ui::To::Place(slot.clips),
            Onto::Take(id) => crate::spots_ui::To::Take(id),
        }
    }
}

impl Default for Timeline {
    fn default() -> Self {
        Timeline {
            px_per_sec: 90.0,
            sights: HashMap::new(),
            open: Vec::new(),
            scroll: 0.0,
            scroll_y: 0.0,
            drag: Drag::None,
            taken: (0.0, 0.0),
            apart: 0.0,
            pull: vec2(SNAP_PX, f32::INFINITY),
            context: None,
            context_key: None,
            vel_entry: (String::new(), false),
            context_time: Time::ZERO,
            context_region: false,
            context_ruler: None,
            flags: Vec::new(),
            ends: Vec::new(),
            context_fade: None,
            context_env: None,
            context_speed: None,
            lit_speed: None,
            thumbs: Thumbs::default(),
            strikes: HashMap::new(),
            lanes_width: 800.0,
            heights: HashMap::new(),
            resizing: None,
            saved_heights: None,
            closed: Default::default(),
            to_open: Vec::new(),
            heads: Vec::new(),
            buses: Default::default(),
            held: None,
            naming: None,
            view_h: 300.0,
            show_buttons: true,
            show_waves: true,
            show_envs: true,
            wave_zoom: 1.0,
            file_drag: None,
            geom: None,
            env_sel: Vec::new(),
            menu_blocked: false,
        }
    }
}

/// The tracks of the timeline that is open.
fn tracks_of(p: &Project) -> impl Iterator<Item = Id> + '_ {
    p.video_tracks.iter().map(|t| t.id).chain(p.audio_tracks.iter().map(|t| t.id))
}

/// `d` (s) rounded to whole frames.
fn frames(d: f64, rate: FrameRate) -> Time {
    let frame = rate.frame_duration();
    frame.scale((d / frame.seconds()).round())
}

/// A shift, signed, as a timecode; to the millisecond when it is free of the frames.
fn signed(rate: FrameRate, pace: Pace, d: Time) -> String {
    format!("{}{}", if d < Time::ZERO { "−" } else { "+" }, paced_text(rate, pace, Time(d.0.abs())))
}

fn paced_text(rate: FrameRate, pace: Pace, t: Time) -> String {
    if pace.is_free() { t.to_string() } else { rate.timecode(t) }
}

/// A time of a sound: as a timecode, or to the millisecond between two frames.
pub fn sound_time(rate: FrameRate, t: Time) -> String {
    let on = snap_to_frame(t, rate);
    if (t - on).0.abs() <= Time::from_millis(1).0 / 10 { rate.timecode(on) } else { t.to_string() }
}

/// The points of the envelopes of a sound go anywhere, as close as this; those of a picture, from frame
/// to frame.
fn env_pace(kind: Kind, rate: FrameRate) -> (Pace, Time) {
    if kind == Kind::Audio { (Pace::Free, Time::from_millis(1)) } else { (Pace::Frames(Time::ZERO), rate.frame_duration()) }
}

fn secs(t: Time) -> f64 {
    t.seconds()
}

/// Step of the ruler's ticks: that of the labels (the smallest that leaves ~90 px between
/// two) and that of the small ticks.
pub(crate) fn ruler_steps(rate: FrameRate, px_per_sec: f32) -> (f64, f64) {
    let fps = rate.fps();
    let steps = [1.0 / fps, 5.0 / fps, 10.0 / fps, 0.5, 1.0, 2.0, 5.0, 10.0, 15.0, 30.0, 60.0, 120.0, 300.0, 600.0, 1800.0, 3600.0];
    let label = steps.iter().copied().find(|s| s * px_per_sec as f64 >= 90.0).unwrap_or(3600.0);
    let minor = steps.iter().copied().rev().find(|s| *s < label && s * px_per_sec as f64 >= 8.0).unwrap_or(label);
    (label, minor)
}

/// Rounded to the nearest frame.
pub fn snap_to_frame(t: Time, rate: FrameRate) -> Time {
    let half = rate.frame_duration().scale(0.5);
    rate.time_of_frame(rate.frame_at(t + half))
}

impl Timeline {
    fn x_of(&self, lane_left: f32, t: f64) -> f32 {
        lane_left + ((t - self.scroll) * self.px_per_sec as f64) as f32
    }

    fn t_of(&self, lane_left: f32, x: f32) -> f64 {
        self.scroll + (x - lane_left) as f64 / self.px_per_sec as f64
    }

    /// Time (on a frame, unless it is a `sound` without a picture) and tracks where a media dropped at
    /// `p` would land: on a video track, it (and the first audio track for the sound); on an audio
    /// track, it (and the first video track for the picture); below the tracks, new tracks.
    /// With snapping, its start goes to the nearest snap point.
    fn spot_at(&self, st: &State, rows: &[Row], lane_left: f32, p: Pos2, snapping: bool, sound: bool) -> DropSpot {
        let project = &st.doc.project;
        let t = self.t_of(lane_left, p.x);
        let pace = Pace::placing(project, sound, st.ripple, Time::from_seconds(t));
        let at = self.drag_time(project, st.cursor, (pace, Time::ZERO), t, snapping, &[]);
        let (video_track, audio_track) = match self.track_at(rows, p.y) {
            Some((Kind::Video, track)) => (track, 0),
            Some((Kind::Audio, track)) => (0, track),
            None => (project.video_tracks.len(), project.audio_tracks.len()),
        };
        DropSpot { at, video_track, audio_track }
    }

    /// Where files dropped at `p` would land (`None`: off the tracks), according to the
    /// layout of the tracks at the last frame. `sound`: none of them has a picture.
    pub fn drop_spot(&self, st: &State, p: Pos2, snapping: bool, sound: bool) -> Option<DropSpot> {
        let g = self.geom.as_ref()?;
        g.lanes.contains(p).then(|| self.spot_at(st, &g.rows, g.lane_left, p, snapping, sound))
    }

    /// What a media dropped at `p` would do to the clip there: fill it if it is an empty place of the
    /// montage, or with Alt replace what any clip shows, or with Ctrl become a take of it. `None`: it
    /// would be placed beside the others. `video`: the media has a picture; a sound replaces none.
    pub fn onto(&self, st: &State, p: Pos2, keys: egui::Modifiers, video: bool) -> Option<Onto> {
        let g = self.geom.as_ref()?;
        let project = &st.doc.project;
        let take = keys.ctrl || keys.command;
        // Most of the time, nothing to look for.
        if !g.lanes.contains(p) || !(keys.alt || take || crate::spots_ui::any_empty(project)) {
            return None;
        }
        let hit = self.hit(&st.rt, project, &g.rows, g.lane_left, p).filter(|h| edit::span(project, h.id).is_some())?;
        if take && crate::takes_ui::can(st, hit.id) {
            return Some(Onto::Take(hit.id));
        }
        if !video || !(keys.alt || crate::spots_ui::is_card(project, hit.id)) {
            return None;
        }
        rveg_engine::slots::of_clip(project, &st.rt, hit.id).map(Onto::Place)
    }

    /// [`Timeline::onto`], for these pieces.
    fn onto_with(&self, st: &State, p: Pos2, keys: egui::Modifiers, list: &[(String, pieces::Piece)]) -> Option<Onto> {
        if list.is_empty() {
            return None;
        }
        self.onto(st, p, keys, list.iter().any(|(_, piece)| piece.video && st.rt.has_video(piece.media)))
    }

    /// The clips a dropped media would go in.
    fn paint_onto(&self, painter: &egui::Painter, st: &State, rows: &[Row], lane_left: f32, p: Pos2, onto: &Onto) {
        let project = &st.doc.project;
        let clips: Vec<Id> = match onto {
            Onto::Place(slot) => slot.clips.iter().flat_map(|id| edit::linked_sounds(project, *id)).chain(slot.clips.iter().copied()).collect(),
            Onto::Take(id) => rveg_engine::takes::family(project, *id),
        };
        for id in clips {
            let track = edit::locate(project, id);
            let row = rows.iter().find(|r| track.as_ref().is_some_and(|l| r.kind == l.kind && r.track == l.track));
            if let (Some(r), Some((a, b, _))) = (row, edit::span(project, id)) {
                let clip = Rect::from_min_max(pos2(self.x_of(lane_left, secs(a)), r.top + 1.0), pos2(self.x_of(lane_left, secs(b)), r.top + r.height - 1.0));
                painter.rect(clip, 3.0, theme::faded(theme::MARK, 0.22), Stroke::new(2.0, theme::MARK), StrokeKind::Inside);
            }
        }
        let text = match onto {
            Onto::Place(slot) if slot.empty => tr!("Put it here: the cuts, speed and effects stay"),
            Onto::Place(_) => tr!("Replace the clip: its cuts, speed and effects stay"),
            Onto::Take(_) => tr!("Add it to the takes of this clip: what the clip shows now waits in it"),
        };
        theme::tip_at(painter, p + vec2(20.0, 14.0), text.into(), TEXT);
    }

    /// Is `p` on the tracks (or the ruler), beside their headers?
    pub fn on_lanes(&self, p: Pos2) -> bool {
        self.geom.as_ref().is_some_and(|g| p.x >= g.lane_left && p.x <= g.lanes.right() && p.y <= g.lanes.bottom() && p.y >= g.lanes.top() - RULER_H)
    }

    /// Where a sound dropped at `p` strikes (on a snap point, otherwise right there; `true`: it
    /// snapped), and the audio track aimed at.
    fn sound_spot(&self, st: &State, rows: &[Row], lane_left: f32, p: Pos2, snapping: bool) -> (Time, bool, Option<usize>) {
        let project = &st.doc.project;
        let t = self.t_of(lane_left, p.x).max(0.0);
        let snapped = if snapping { self.snap(t, &Self::strike_points(project, st.cursor, &[])) } else { None };
        let at = Pace::Free.land(&project.settings, Time::ZERO, Time::from_seconds(snapped.unwrap_or(t)), snapped.is_some());
        let track = self.track_at(rows, p.y).filter(|t| t.0 == Kind::Audio).map(|t| t.1);
        (at, snapped.is_some(), track)
    }

    /// Ghost of a sound dragged at `p`: the place it will take, and a line where it strikes.
    #[allow(clippy::too_many_arguments)]
    fn paint_sound_ghost(&self, painter: &egui::Painter, st: &State, rows: &[Row], lanes: Rect, rows_bottom: f32, p: Pos2, snapping: bool, pick: &crate::sound_library::Pick) {
        let color = crate::sound_library::STRIKE;
        let (at, snapped, wanted) = self.sound_spot(st, rows, lanes.left(), p, snapping);
        let shape = crate::sound_library::placed_shape(&st.sounds, pick.shape.unwrap_or(sounds::Shape { length: Time::from_seconds(1.0), moment: Time::ZERO }));
        let (start, end, _) = shape.at(at);
        let track = sounds::track_for(&st.doc.project, &st.rt, start, end, wanted);
        let lane = track.and_then(|t| self.band_of(rows, Kind::Audio, t));
        let (top, height) = lane.unwrap_or((rows_bottom, AUDIO_H));
        let (x0, x1) = (self.x_of(lanes.left(), secs(start)), self.x_of(lanes.left(), secs(end)));
        let r = Rect::from_min_max(pos2(x0, top + 3.0), pos2(x1.max(x0 + 3.0), top + height - 3.0));
        painter.rect(r, 4.0, color.gamma_multiply(0.18), Stroke::new(1.5, color), StrokeKind::Inside);
        let label = if lane.is_none() { tr!("{name} — new track", name = pick.name) } else { pick.name.clone() };
        // Beside a short sound rather than cut off within it.
        let galley = painter.layout_no_wrap(label, theme::font(12.0), TEXT);
        let x = if galley.size().x + 12.0 < r.width() { r.left() + 6.0 } else { r.right() + 5.0 };
        painter.galley(pos2(x, r.top() + 4.0), galley, TEXT);
        // The track is chosen by itself when the mouse is elsewhere, and may be out of sight.
        if !(top..top + height).contains(&p.y) {
            let to = track.map_or_else(|| tr!("new track").to_owned(), |t| st.doc.project.audio_tracks[t].name.clone());
            theme::tip_at(painter, p + vec2(18.0, 22.0), icons::with(icons::ARROW_RIGHT, to), TEXT);
        }
        let x = self.x_of(lanes.left(), secs(at));
        painter.vline(x, lanes.y_range(), Stroke::new(if snapped { 2.5 } else { 1.5 }, color));
        if snapped {
            // Held by a cut, a beat, a marker…
            painter.add(egui::Shape::convex_polygon(vec![pos2(x - 6.0, lanes.top()), pos2(x + 6.0, lanes.top()), pos2(x, lanes.top() + 8.0)], color, Stroke::NONE));
        }
    }

    /// Ghost of the media dragged at `p`: the place each will take, one after another
    /// (still being read: the duration of a still image, paler).
    #[allow(clippy::too_many_arguments)]
    fn paint_ghost(&self, painter: &egui::Painter, st: &State, rows: &[Row], lanes: Rect, rows_bottom: f32, p: Pos2, snapping: bool, items: &[(String, Option<edit::Footprint>)]) {
        let spot = self.spot_at(st, rows, lanes.left(), p, snapping, items.iter().all(|(_, f)| f.as_ref().is_some_and(|f| !f.video)));
        let lane = |kind: Kind, track: usize| self.band_of(rows, kind, track).map(|band| (band, false));
        // Tracks to create: drawn below the others.
        let any_video = items.iter().any(|(_, f)| f.as_ref().is_none_or(|f| f.video));
        let video_lane = lane(Kind::Video, spot.video_track).unwrap_or(((rows_bottom, VIDEO_H), true));
        let below = if video_lane.1 && any_video { rows_bottom + VIDEO_H } else { rows_bottom };
        let known = st.doc.project.audio_tracks.len();
        let audio_lane = |track: usize| lane(Kind::Audio, track).unwrap_or(((below + track.saturating_sub(known) as f32 * AUDIO_H, AUDIO_H), true));
        let color = Color32::from_rgb(120, 200, 255);
        let mut start = spot.at;
        for (name, footprint) in items {
            let unknown = edit::Footprint { video: true, sounds: Vec::new(), length: edit::DEFAULT_STILL_LENGTH };
            let f = footprint.as_ref().unwrap_or(&unknown);
            let strength = if footprint.is_some() { 1.0 } else { 0.45 };
            let (x0, x1) = (self.x_of(lanes.left(), secs(start)), self.x_of(lanes.left(), secs(start + f.length)));
            let tracks = streams::tracks_of(&st.doc.project, &st.rt, f, start, spot.audio_track, st.ripple.is_on());
            let sounds = f.sounds.iter().zip(tracks).map(|(s, track)| (if s.name.is_empty() { name.clone() } else { format!("{} · {name}", s.name) }, audio_lane(track)));
            for (name, ((top, height), new)) in f.video.then(|| (name.clone(), video_lane)).into_iter().chain(sounds) {
                let r = Rect::from_min_max(pos2(x0, top + 3.0), pos2(x1.max(x0 + 3.0), top + height - 3.0));
                painter.rect(r, 4.0, color.gamma_multiply(0.18 * strength), Stroke::new(1.5, color.gamma_multiply(strength)), StrokeKind::Inside);
                let label = if new { tr!("{name} — new track", name = name) } else { name };
                painter.with_clip_rect(r.intersect(painter.clip_rect())).text(r.left_top() + vec2(6.0, 4.0), Align2::LEFT_TOP, label, theme::font(12.0), TEXT.gamma_multiply(strength));
            }
            start += f.length;
        }
        painter.vline(self.x_of(lanes.left(), secs(spot.at)), lanes.y_range(), Stroke::new(2.0, color));
    }

    /// Another timeline is open: seen as it was left, whole the first time.
    pub fn turn(&mut self, project: &Project) {
        (self.drag, self.context) = (Drag::None, None);
        (self.held, self.naming) = (None, None);
        self.env_sel.clear();
        let left = (self.px_per_sec, self.scroll, self.scroll_y);
        self.sights.extend(self.open.drain(..).map(|track| (track, left)));
        match tracks_of(project).find_map(|t| self.sights.get(&t)) {
            Some(&(zoom, scroll, y)) => (self.px_per_sec, self.scroll, self.scroll_y) = (zoom, scroll, y),
            None => {
                self.scroll_y = 0.0;
                self.zoom_to_fit(project);
            }
        }
    }

    /// Adjusts the zoom to see the whole project.
    pub fn zoom_to_fit(&mut self, project: &Project) {
        let d = secs(project.duration()).max(5.0);
        self.px_per_sec = ((self.lanes_width - 40.0) / d as f32).clamp(2.0, 4000.0);
        self.scroll = 0.0;
    }

    pub fn zoom(&mut self, factor: f32, around: Option<f64>) {
        let center = around.unwrap_or(self.scroll + self.lanes_width as f64 / 2.0 / self.px_per_sec as f64);
        let new = (self.px_per_sec * factor).clamp(2.0, 6000.0);
        self.scroll = (center - (center - self.scroll) * self.px_per_sec as f64 / new as f64).max(0.0);
        self.px_per_sec = new;
    }

    /// Scrolls to keep the cursor visible during playback (by pages, like Vegas).
    /// Keeps the cursor visible during playback, turning the page in the playback direction.
    pub fn follow(&mut self, t: Time, backward: bool) {
        let visible = self.lanes_width as f64 / self.px_per_sec as f64;
        let t = secs(t);
        if t > self.scroll + visible * 0.95 || t < self.scroll {
            self.scroll = (t - visible * if backward { 0.95 } else { 0.05 }).max(0.0);
        }
    }

    /// Visible time (s): start and end.
    pub fn visible_span(&self) -> (f64, f64) {
        (self.scroll, self.scroll + self.lanes_width as f64 / self.px_per_sec as f64)
    }

    /// Shows the interval `[a, b]` (s) across the full width, with a little margin.
    pub fn zoom_to(&mut self, a: f64, b: f64) {
        let d = (b - a).max(1e-3);
        self.px_per_sec = ((self.lanes_width - 40.0) / d as f32).clamp(2.0, 6000.0);
        self.scroll = (a - 20.0 / self.px_per_sec as f64).max(0.0);
    }

    /// Centers the view on time `t` (s).
    pub fn center_on(&mut self, t: f64) {
        self.scroll = (t - self.lanes_width as f64 / 2.0 / self.px_per_sec as f64).max(0.0);
    }

    /// Duration of one pixel (s).
    pub fn pixel(&self) -> f64 {
        1.0 / self.px_per_sec as f64
    }

    /// Gap (s) between two labeled ruler ticks (Page Up / Page Down).
    pub fn grid_step(&self, rate: FrameRate) -> f64 {
        let (label, _) = ruler_steps(rate, self.px_per_sec);
        label
    }

    /// Height of a track (normal if it has not been changed).
    fn height_of(&self, kind: Kind, id: Id) -> f32 {
        self.heights.get(&id).copied().unwrap_or(match kind {
            Kind::Video => VIDEO_H,
            Kind::Audio => AUDIO_H,
        })
    }

    /// All the tracks taller (`factor` > 1) or shorter.
    pub fn scale_heights(&mut self, project: &Project, factor: f32) {
        self.saved_heights = None;
        for r in self.rows(project, 0.0).iter().chain(self.buses.rows()).copied().collect::<Vec<_>>() {
            self.heights.insert(r.id, (r.height * factor).clamp(MIN_TRACK_H, MAX_TRACK_H).round());
        }
    }

    /// ² key: all the tracks to the minimum, or restored as before.
    pub fn toggle_minimized(&mut self, project: &Project) -> bool {
        if let Some(saved) = self.saved_heights.take() {
            self.heights = saved;
            return false;
        }
        self.saved_heights = Some(self.heights.clone());
        for r in self.rows(project, 0.0).iter().chain(self.buses.rows()).copied().collect::<Vec<_>>() {
            self.heights.insert(r.id, MIN_TRACK_H);
        }
        true
    }

    /// Ctrl+²: normal height everywhere.
    pub fn default_heights(&mut self) {
        self.heights.clear();
        self.saved_heights = None;
    }

    /// Scrolls vertically so that the track is visible.
    pub fn reveal_track(&mut self, project: &Project, kind: Kind, track: usize) {
        self.open_folder_of(project, kind, track);
        let Some(r) = self.rows(project, self.scroll_y).into_iter().find(|r| r.kind == kind && r.track == track) else { return };
        if r.top < self.scroll_y {
            self.scroll_y = r.top;
        } else if r.top + r.height > self.scroll_y + self.view_h {
            self.scroll_y = r.top + r.height - self.view_h;
        }
    }

    /// Whether `p` is over the tracks, or over the buses under them.
    fn over(&self, lanes: Rect, p: Pos2) -> bool {
        lanes.contains(p) || self.buses.holds(p) && lanes.x_range().contains(p.x)
    }

    /// The tracks in sight ([`Timeline::layout`]).
    fn rows(&self, project: &Project, top: f32) -> Vec<Row> {
        self.layout(project, top).0
    }

    /// Whether the mouse at `p`, over the tracks with the Normal tool, takes the playhead rather
    /// than `under` (see [`playhead_first`]).
    fn on_playhead(&self, st: &State, lane_left: f32, lanes: Rect, p: Pos2, under: Option<Zone>, m: egui::Modifiers) -> bool {
        self.by_playhead(st, lane_left, lanes, p) && playhead_first(under, m)
    }

    /// Whether it is close enough to the playhead to take it, were nothing beneath.
    fn by_playhead(&self, st: &State, lane_left: f32, lanes: Rect, p: Pos2) -> bool {
        st.tool == Tool::Normal && self.over(lanes, p) && (p.x - self.x_of(lane_left, secs(st.cursor))).abs() <= CURSOR_GRAB
    }

    fn hit(&self, rt: &rveg_engine::Runtime, project: &Project, rows: &[Row], lane_left: f32, p: Pos2) -> Option<Hit> {
        if self.buses.holds(p) {
            let row = self.buses.row_at(p.y)?;
            return self.env_zone(project, row, lane_left, p).map(|zone| Hit { id: row.id, kind: row.kind, zone });
        }
        let row = rows.iter().find(|r| p.y >= r.top && p.y < r.top + r.height)?;
        // Track envelopes shown: over the events.
        if let Some(zone) = self.env_zone(project, row, lane_left, p) {
            return Some(Hit { id: row.id, kind: row.kind, zone });
        }
        let spans: Vec<(Id, Time, Time, Time, Time)> = match row.kind {
            Kind::Video => project.video_tracks[row.track].events.iter().map(|e| (e.id, e.start, e.end(), e.fade_in.length, e.fade_out.length)).collect(),
            Kind::Audio => project.audio_tracks[row.track].events.iter().map(|e| (e.id, e.start, e.end(), e.fade_in.length, e.fade_out.length)).collect(),
        };
        // The handles of the transitions, drawn over the clips; the velocity points come first.
        if row.kind == Kind::Video
            && let Some((id, zone)) = self.transition_zone(rt, project, row, lane_left, p)
        {
            return Some(Hit { id, kind: row.kind, zone });
        }
        // Most recent first: it is the one drawn on top.
        for (i, &(id, start, end, fi, fo)) in spans.iter().enumerate().rev() {
            let (x0, x1) = (self.x_of(lane_left, secs(start)), self.x_of(lane_left, secs(end)));
            // Part not covered by the next event (where its icons are).
            let open_right = spans.get(i + 1).map_or(x1, |n| x1.min(self.x_of(lane_left, secs(n.1))));
            if p.x < x0 - 2.0 || p.x > x1 + 2.0 {
                continue;
            }
            // Just before a cut, one is on the clip that ends there: each edge has its own side.
            if p.x < x0 && spans[..i].last().is_some_and(|s| s.2 == start) {
                continue;
            }
            let near_top = p.y < row.top + STRIP_H + 2.0;
            if near_top && takes_mark(project, id, row.kind, (x0.max(lane_left), open_right), row.top + 2.0).is_some_and(|(r, _)| r.expand(1.0).contains(p)) {
                return Some(Hit { id, kind: row.kind, zone: Zone::Takes });
            }
            if near_top && self.show_buttons {
                if let Some([color, pan_crop, fx]) = event_icons(x0.max(lane_left), open_right.min(lane_left + self.lanes_width), row.top + 2.0) {
                    if row.kind == Kind::Video && color.expand(1.0).contains(p) {
                        return Some(Hit { id, kind: row.kind, zone: Zone::ColorIcon });
                    }
                    if row.kind == Kind::Video && pan_crop.expand(1.0).contains(p) {
                        return Some(Hit { id, kind: row.kind, zone: Zone::PanCropIcon });
                    }
                    if fx.expand(2.0).contains(p) {
                        return Some(Hit { id, kind: row.kind, zone: Zone::FxIcon });
                    }
                }
            }
            // End of a previous event, covered by this one (overlap): it comes to the front, so it
            // can be trimmed like the start of the next one. The start of that one keeps priority
            // if it is closer.
            let buried = spans[..i]
                .iter()
                .map(|s| (s.0, self.x_of(lane_left, secs(s.1)), self.x_of(lane_left, secs(s.2))))
                .filter(|&(_, bs, be)| be > x0 + 1.0 && be - bs > 3.0 * EDGE && (p.x - be).abs() <= EDGE)
                .min_by(|a, b| (p.x - a.2).abs().total_cmp(&(p.x - b.2).abs()));
            if let Some((earlier, _, be)) = buried {
                let own_left = x1 - x0 > 3.0 * EDGE && p.x - x0 <= EDGE && (p.x - x0).abs() < (p.x - be).abs();
                if !own_left {
                    return Some(Hit { id: earlier, kind: row.kind, zone: Zone::Right });
                }
            }
            // The inner end of an animation's band, at the bottom.
            if let Some(e) = edit::video_event(project, id).filter(|_| p.y >= row.top + row.height - MOTION_H - 8.0) {
                for (index, m) in motions(rt, &e.fx) {
                    let x = match m {
                        Motion::In(d) => x0 + d.min(secs(e.length)) as f32 * self.px_per_sec,
                        Motion::Out(d) => x1 - d.min(secs(e.length)) as f32 * self.px_per_sec,
                        Motion::Loop(_) => continue,
                    };
                    if (p.x - x).abs() <= 5.0 && x1 - x0 > 3.0 * EDGE {
                        return Some(Hit { id, kind: row.kind, zone: Zone::Motion { index, out: matches!(m, Motion::Out(_)) } });
                    }
                }
            }
            // Velocity envelope: its points come before the rest.
            if let Some(env) = own_velocity(project, id) {
                let (top, bottom) = vel_band(row);
                if p.y > top - 4.0 {
                    if let Some(i) = self.velocity_point(row, x0, env, p) {
                        return Some(Hit { id, kind: row.kind, zone: Zone::VelKey(i) });
                    }
                    let y = |x: f32| vel_y(env.value_at(Time::from_seconds(((x - x0) / self.px_per_sec) as f64)), top, bottom);
                    if p.x > x0 + EDGE && p.x < x1 - EDGE && line_distance(y, p) <= 4.0 {
                        return Some(Hit { id, kind: row.kind, zone: Zone::VelLine });
                    }
                }
            }
            let sound = if row.kind == Kind::Audio { project.audio_tracks[row.track].events.get(i) } else { None };
            if let Some(zone) = sound.and_then(|e| self.volume_key(row, lane_left, e, p)) {
                return Some(Hit { id, kind: row.kind, zone });
            }
            // Fades: the upper corner (to create one), then the yellow vertical bar that marks the
            // end of an existing fade, over its whole height.
            let (fx_in, fx_out) = (self.x_of(lane_left, secs(start + fi)), self.x_of(lane_left, secs(end - fo)));
            let bar_in = fi > Time::ZERO && (p.x - fx_in).abs() <= 4.0 && fx_in - x0 > EDGE && fx_in < x1;
            let bar_out = fo > Time::ZERO && (p.x - fx_out).abs() <= 4.0 && x1 - fx_out > EDGE && fx_out > x0;
            let zone = if near_top && (p.x - fx_in).abs() <= 7.0 && fx_in < x1 - 8.0 {
                Zone::FadeIn
            } else if near_top && (p.x - fx_out).abs() <= 7.0 && fx_out > x0 + 8.0 {
                Zone::FadeOut
            } else if bar_in {
                Zone::FadeIn
            } else if bar_out {
                Zone::FadeOut
            } else if x1 - x0 > 3.0 * EDGE && p.x - x0 <= EDGE {
                Zone::Left
            } else if x1 - x0 > 3.0 * EDGE && x1 - p.x <= EDGE {
                Zone::Right
            } else if sound.is_some_and(|e| self.on_volume(row, lane_left, e, p)) {
                Zone::EnvLine(TrackEnv::Clip)
            } else {
                Zone::Body
            };
            return Some(Hit { id, kind: row.kind, zone });
        }
        None
    }

    /// The point of the velocity envelope `env`, of an event that starts at `x0`, under `p`.
    fn velocity_point(&self, row: &Row, x0: f32, env: &Envelope<f64>, p: Pos2) -> Option<usize> {
        let (top, bottom) = vel_band(row);
        env.keys().iter().position(|k| pos2(x0 + secs(k.time) as f32 * self.px_per_sec, vel_y(k.value, top, bottom)).distance(p) <= 6.0)
    }

    /// The handle of the transition between `e` and `n`, which overlap: a band at the bottom of
    /// their overlap, above those of their animations. `None`: no room for it.
    fn transition_band(&self, rt: &rveg_engine::Runtime, row: &Row, lane_left: f32, e: &VideoEvent, n: &VideoEvent) -> Option<Rect> {
        let x = |t: Time| self.x_of(lane_left, secs(t));
        let animated = motions(rt, &e.fx).iter().any(|(_, m)| matches!(m, Motion::Out(_))) || motions(rt, &n.fx).iter().any(|(_, m)| matches!(m, Motion::In(_)));
        let lift = if animated { MOTION_H + 1.0 } else { 0.0 };
        let narrowest = secs(e.length.min(n.length)) as f32 * self.px_per_sec;
        transition_ui::band(x(n.start), x(e.end().min(n.end())), row.top + row.height - 5.0 - lift, row.height - 5.0 - STRIP_H - lift, narrowest)
    }

    /// The transition whose handle is under `p` (its incoming event), and what `p` takes of it.
    fn transition_zone(&self, rt: &rveg_engine::Runtime, project: &Project, row: &Row, lane_left: f32, p: Pos2) -> Option<(Id, Zone)> {
        let events = &project.video_tracks[row.track].events;
        let (n, end) = events.iter().zip(events.iter().skip(1)).filter(|(e, n)| n.start < e.end()).find_map(|(e, n)| {
            let end = transition_ui::grip(self.transition_band(rt, row, lane_left, e, n)?, p)?;
            // The velocity points of both clips stay within reach.
            let point = [e, n].into_iter().any(|v| v.velocity.as_ref().is_some_and(|env| self.velocity_point(row, self.x_of(lane_left, secs(v.start)), env, p).is_some()));
            (!point).then_some((n, end))
        })?;
        Some((n.id, end.map_or(Zone::Transition, |left| Zone::TransitionEnd { left })))
    }

    /// Transition under point `p`: overlap of two events first, then fade-in or fade-out of the
    /// hovered event.
    fn fade_spot(&self, project: &Project, rows: &[Row], lane_left: f32, p: Pos2) -> Option<FadeSpot> {
        let row = rows.iter().find(|r| p.y >= r.top && p.y < r.top + r.height)?;
        let spans: Vec<(Id, Time, Time, Time, Time)> = match row.kind {
            Kind::Video => project.video_tracks[row.track].events.iter().map(|e| (e.id, e.start, e.end(), e.fade_in.length, e.fade_out.length)).collect(),
            Kind::Audio => project.audio_tracks[row.track].events.iter().map(|e| (e.id, e.start, e.end(), e.fade_in.length, e.fade_out.length)).collect(),
        };
        let t = self.t_of(lane_left, p.x);
        let inside = |a: Time, b: Time| t >= secs(a) && t < secs(b);
        for (e, n) in spans.iter().zip(spans.iter().skip(1)) {
            let end = e.2.min(n.2);
            if n.1 < e.2 && inside(n.1, end) {
                return Some(FadeSpot::Cross { outgoing: e.0, incoming: n.0, kind: row.kind, length: end - n.1 });
            }
        }
        // Most recent first: it is the one drawn on top. The yellow bar that ends a fade (a few
        // pixels on either side) is part of it.
        let &(id, start, end, fi, fo) = spans.iter().rev().find(|s| inside(s.1, s.2))?;
        let bar = Time::from_seconds(5.0 / self.px_per_sec as f64);
        if fi > Time::ZERO && inside(start, start + fi + bar) {
            Some(FadeSpot::Edge { id, kind: row.kind, fade_in: true, length: fi })
        } else if fo > Time::ZERO && inside(end - fo - bar, end) {
            Some(FadeSpot::Edge { id, kind: row.kind, fade_in: false, length: fo })
        } else {
            None
        }
    }

    /// The cut of a video track under the mouse (a few pixels around it), and its row.
    fn cut_at(&self, st: &State, rows: &[Row], lane_left: f32, p: Pos2) -> Option<(edit::Cut, Row)> {
        let row = *rows.iter().find(|r| r.kind == Kind::Video && p.y >= r.top && p.y < r.top + r.height)?;
        let t = Time::from_seconds(self.t_of(lane_left, p.x));
        let tolerance = Time::from_seconds(CUT_GRAB as f64 / self.px_per_sec as f64);
        edit::video_cut_near(&st.doc.project, row.track, t, tolerance).map(|c| (c, row))
    }

    /// Where a transition dropped at `p` would go, other than an overlap: a cut, or the start or
    /// end of a video clip that nothing touches (a few pixels around it, or inside its fade).
    fn drop_point(&self, st: &State, rows: &[Row], lane_left: f32, p: Pos2) -> Option<(edit::EditPoint, Row)> {
        if let Some((cut, row)) = self.cut_at(st, rows, lane_left, p) {
            return Some((edit::EditPoint::Cut(cut), row));
        }
        let row = *rows.iter().find(|r| r.kind == Kind::Video && p.y >= r.top && p.y < r.top + r.height)?;
        let t = self.t_of(lane_left, p.x);
        let grab = CUT_GRAB as f64 / self.px_per_sec as f64;
        let project = &st.doc.project;
        // Most recent first: it is the one drawn on top.
        project.video_tracks[row.track].events.iter().rev().find_map(|e| {
            let (start, end) = (secs(e.start), secs(e.end()));
            let head = t >= start - grab && t < start + grab.max(secs(e.fade_in.length));
            let tail = t > end - grab.max(secs(e.fade_out.length)) && t <= end + grab;
            let point = if head { edit::free_end(project, e.id, true) } else { None };
            point.or_else(|| if tail { edit::free_end(project, e.id, false) } else { None }).map(|point| (point, row))
        })
    }

    /// Snap points: cursor, 0, markers, edges and beats of the events that are not being moved.
    fn snap_points(project: &Project, cursor: Time, exclude: &[Id]) -> Vec<f64> {
        let mut pts = vec![0.0, secs(cursor)];
        pts.extend(project.markers.iter().filter(|m| !exclude.contains(&m.id)).flat_map(|m| [secs(m.time), secs(m.end())]));
        pts.extend(rveg_engine::beats::between(project, Time::ZERO, project.duration(), exclude).iter().map(|b| secs(b.time)));
        for t in &project.video_tracks {
            for e in t.events.iter().filter(|e| !exclude.contains(&e.id)) {
                pts.push(secs(e.start));
                pts.push(secs(e.end()));
            }
        }
        for t in &project.audio_tracks {
            for e in t.events.iter().filter(|e| !exclude.contains(&e.id)) {
                pts.push(secs(e.start));
                pts.push(secs(e.end()));
            }
        }
        pts
    }

    /// Where a sound effect wants to strike: the snap points, and the middle of the transitions
    /// (a whoosh passes when the pictures do).
    fn strike_points(project: &Project, cursor: Time, exclude: &[Id]) -> Vec<f64> {
        let mut pts = Self::snap_points(project, cursor, exclude);
        for t in &project.video_tracks {
            pts.extend(t.events.windows(2).filter(|w| w[1].start < w[0].end()).map(|w| (secs(w[1].start) + secs(w[0].end())) / 2.0));
        }
        pts
    }

    fn snap(&self, value: f64, points: &[f64]) -> Option<f64> {
        let tol = self.pull.x as f64 / self.px_per_sec as f64;
        points.iter().copied().filter(|p| (p - value).abs() <= tol).min_by(|a, b| (a - value).abs().total_cmp(&(b - value).abs()))
    }

    pub fn show(&mut self, ui: &mut egui::Ui, st: &mut State) {
        self.open.clear();
        self.open.extend(tracks_of(&st.doc.project));
        let full = ui.available_rect_before_wrap();
        let (full, resp) = ui.allocate_exact_size(full.size(), Sense::click_and_drag());
        let painter = ui.painter_at(full);
        painter.rect_filled(full, 0.0, BG);
        self.follow_folders(st);
        // The bar of the tracks is there as soon as some are out of sight.
        let mut rows_height = self.layout(&st.doc.project, self.scroll_y).2;
        // A voice recorded on a track that will be new: its place, under the others.
        if st.live.as_ref().is_some_and(|l| l.track.is_none()) {
            rows_height += AUDIO_H;
        }
        let room = full.height() - REGION_H - RULER_H - BOTTOM_H;
        let pane = self.lay_buses(st, room);
        let hidden = (rows_height + BELOW_TRACKS - (room - pane)).max(0.0);
        let rect = if hidden > 0.0 { full.with_max_x(full.right() - TRACKS_BAR_W) } else { full };
        let lane_left = rect.left() + HEADER_W;
        self.lanes_width = (rect.right() - lane_left).max(50.0);
        let region_bar = Rect::from_min_max(pos2(lane_left, rect.top()), pos2(rect.right(), rect.top() + REGION_H));
        let ruler = Rect::from_min_max(pos2(lane_left, region_bar.bottom()), pos2(rect.right(), region_bar.bottom() + RULER_H));
        let tracks_area = Rect::from_min_max(pos2(rect.left(), ruler.bottom()), pos2(rect.right(), rect.bottom() - BOTTOM_H - pane));
        self.place_buses(Rect::from_min_max(tracks_area.left_bottom(), pos2(rect.right(), rect.bottom() - BOTTOM_H)));
        let lanes = Rect::from_min_max(pos2(lane_left, tracks_area.top()), tracks_area.max);
        // Down to the foot of the buses.
        let deep = lanes.with_max_y(rect.bottom() - BOTTOM_H);
        let rate = st.doc.project.settings.frame_rate;

        // ---- Wheel ------------------------------------------------------------------------
        // Wherever the mouse is in the timeline: buttons, bars, and with media in hand too.
        if let Some(hover) = ui.input(|i| i.pointer.latest_pos()).filter(|_| ui.rect_contains_pointer(full)) {
            let events = ui.input(|i| i.events.clone());
            for ev in events {
                if let egui::Event::MouseWheel { unit, delta, modifiers, .. } = ev {
                    let notches = match unit {
                        egui::MouseWheelUnit::Point => delta / 60.0,
                        egui::MouseWheelUnit::Line => delta,
                        egui::MouseWheelUnit::Page => delta * 8.0,
                    };
                    let d = notches.x + notches.y;
                    // Like Vegas: Ctrl = tracks, Shift = scrolling, Ctrl + Shift = cursor (or edge
                    // in keyboard trimming) in small steps, with Alt frame by frame.
                    let ctrl = modifiers.ctrl || modifiers.command;
                    if ctrl && modifiers.shift {
                        let notches = if d.abs() < 1.0 { d.signum() } else { d.round() } as f64;
                        let frame = rate.frame_duration().seconds();
                        if st.trim_edge.is_some() {
                            let step = if modifiers.alt { frame } else { self.pixel() };
                            st.nudge_edge(step * notches);
                        } else if notches != 0.0 {
                            let step = if modifiers.alt { frame } else { (5.0 * self.pixel()).max(frame) };
                            st.set_cursor(snap_to_frame(Time::from_seconds((secs(st.cursor) + step * notches).max(0.0)), rate));
                        }
                    } else if (ctrl || hover.x < lane_left) && self.buses.holds(hover) {
                        self.buses.wheel(d * TRACKS_NOTCH);
                    } else if ctrl || hover.x < lane_left || hover.x > rect.right() {
                        self.scroll_y -= d * TRACKS_NOTCH;
                    } else if modifiers.shift || hover.y > deep.bottom() {
                        self.scroll -= d as f64 * 80.0 / self.px_per_sec as f64;
                    } else {
                        let around = self.t_of(lane_left, hover.x);
                        self.zoom(1.2f32.powf(notches.y), Some(around));
                        // A wheel that tilts, two fingers sideways.
                        self.scroll -= notches.x as f64 * 80.0 / self.px_per_sec as f64;
                    }
                }
            }
        }
        // No scrolling back before 0 (neither with the wheel, nor dragging, nor zooming).
        self.scroll = self.scroll.max(0.0);
        self.view_h = tracks_area.height();
        if let Some(t) = st.show_time.take().map(secs) {
            let (a, b) = self.visible_span();
            if t < a || t > b - (b - a) * 0.05 {
                self.scroll = (t - (b - a) * 0.2).max(0.0);
            }
        }
        if let Some(live) = st.live.as_ref().filter(|l| l.begins) {
            match live.track.and_then(|id| st.doc.project.audio_tracks.iter().position(|t| t.id == id)) {
                Some(track) => self.reveal_track(&st.doc.project, Kind::Audio, track),
                None => self.scroll_y = hidden,
            }
        }
        if let Some(track) = st.sounds.placed.take() {
            self.reveal_track(&st.doc.project, Kind::Audio, track);
        }
        if let Some((kind, track)) = st.search.reveal.take() {
            self.reveal_track(&st.doc.project, kind, track);
            self.follow_folders(st);
        }
        // Media, a sound or files brought over the ruler or under the tracks: they scroll too.
        let brought = resp.dnd_hover_payload::<Payload>().and_then(|_| ui.ctx().pointer_hover_pos()).or(self.file_drag.as_ref().and_then(|d| d.pos));
        if let Some(p) = brought.filter(|p| rect.contains(*p) && p.x >= lane_left) {
            self.autoscroll_tracks(ui, lanes, p);
        }
        self.scroll_y = self.scroll_y.clamp(0.0, hidden);
        let (rows, heads, _) = self.layout(&st.doc.project, tracks_area.top());
        self.heads = heads;

        // ---- Track background and headers ---------------------------------------------------
        let lane_painter = painter.with_clip_rect(lanes);
        let head_painter = painter.with_clip_rect(Rect::from_min_max(tracks_area.min, pos2(lane_left, tracks_area.bottom())));
        for (i, row) in rows.iter().enumerate() {
            let r = Rect::from_min_max(pos2(lane_left, row.top), pos2(rect.right(), row.top + row.height));
            lane_painter.rect_filled(r, 0.0, if i % 2 == 0 { LANE_A } else { LANE_B });
            lane_painter.rect_filled(Rect::from_x_y_ranges(lanes.x_range(), row.top + row.height - 1.0..=row.top + row.height), 0.0, theme::BG);
        }
        self.headers(ui, st, &rows, &head_painter, rect.left(), tracks_area);
        // Tracks may have been added, removed or moved, folders opened or closed.
        let (rows, heads, end) = self.layout(&st.doc.project, tracks_area.top());
        if heads != self.heads || rows.len() != self.geom.as_ref().map_or(0, |g| g.rows.len()) {
            ui.ctx().request_repaint();
        }
        self.heads = heads;
        for h in &self.heads {
            self.folder_band(&lane_painter, st, h, lane_left);
        }
        // Header column: own background and separator down to the bottom, even below the last track.
        let rows_bottom = end.max(tracks_area.top());
        self.geom = Some(Geom { lanes, lane_left, rows: rows.clone() });
        if rows_bottom < tracks_area.bottom() {
            head_painter.rect_filled(Rect::from_min_max(pos2(rect.left(), rows_bottom), pos2(lane_left - 1.0, tracks_area.bottom())), 0.0, theme::PANEL);
        }
        // The times of the ruler, barely there across the tracks.
        let rows_area = Rect::from_min_max(lanes.min, pos2(lanes.right(), rows_bottom));
        let (step, _) = ruler_steps(rate, self.px_per_sec);
        for k in (self.scroll / step).ceil() as i64..=((self.scroll + rect.width() as f64 / self.px_per_sec as f64) / step).floor() as i64 {
            theme::vline(&lane_painter, self.x_of(lane_left, k as f64 * step), rows_area.y_range(), 1.0, Color32::from_white_alpha(9));
        }
        painter.rect_filled(Rect::from_min_max(pos2(lane_left - 1.0, rect.top()), pos2(lane_left, rect.bottom())), 0.0, theme::BG);

        // ---- Events -------------------------------------------------------------------------
        let hover_hit = resp.hover_pos().filter(|p| self.over(lanes, *p)).and_then(|p| self.hit(&st.rt, &st.doc.project, &rows, lane_left, p));
        // The playhead under the mouse comes before the event beneath it: then only it lights up.
        let modifiers = ui.input(|i| i.modifiers);
        let playhead_hover = matches!(self.drag, Drag::None) && resp.hover_pos().is_some_and(|p| self.on_playhead(st, lane_left, lanes, p, hover_hit.map(|h| h.zone), modifiers));
        // What the tool can grab lights up: everything with the Normal tool, only the envelopes
        // with the Envelope tool, nothing with the others (they draw rectangles).
        let shown_hit = match st.tool {
            Tool::Normal => hover_hit.filter(|_| !playhead_hover),
            Tool::Envelope => hover_hit.filter(|h| matches!(h.zone, Zone::EnvKey(..) | Zone::EnvLine(_) | Zone::VelKey(_) | Zone::VelLine)),
            Tool::Selection | Tool::Zoom => None,
        };
        // Hovered transition (outside handles): it lights up, right-click picks its curve.
        let on_handle = matches!(hover_hit.map(|h| h.zone), Some(Zone::FadeIn | Zone::FadeOut | Zone::Motion { .. } | Zone::Transition | Zone::TransitionEnd { .. } | Zone::VelKey(_) | Zone::EnvKey(..) | Zone::EnvLine(_)));
        let spot = resp
            .hover_pos()
            .filter(|p| lanes.contains(*p) && matches!(self.drag, Drag::None) && !on_handle && !playhead_hover && st.tool == Tool::Normal)
            .and_then(|p| self.fade_spot(&st.doc.project, &rows, lane_left, p));
        // Transition dragged from the panel: the overlap where it would land lights up.
        let dragging_transition = resp.dnd_hover_payload::<Payload>().is_some_and(|p| matches!(*p, Payload::Transition(_)));
        let drop_target = ui
            .ctx()
            .pointer_hover_pos()
            .filter(|p| dragging_transition && lanes.contains(*p))
            .and_then(|p| self.fade_spot(&st.doc.project, &rows, lane_left, p))
            .and_then(|s| if let FadeSpot::Cross { incoming, kind: Kind::Video, .. } = s { Some(incoming) } else { None });
        crate::duck_ui::follow(st);
        self.paint_events(ui.ctx(), st, &rows, &lane_painter, lane_left, shown_hit, spot, drop_target);
        if let Some(live) = &st.live {
            let lane = live.track.and_then(|id| rows.iter().find(|r| r.id == id)).map_or((rows_bottom, AUDIO_H), |r| (r.top, r.height));
            live.paint(&lane_painter, Rect::from_x_y_ranges(lanes.x_range(), lane.0..=lane.0 + lane.1), |t| self.x_of(lane_left, t));
        }
        let snaps = matches!(
            self.drag,
            Drag::Move { .. } | Drag::Trim { .. } | Drag::SlipTrim { .. } | Drag::Slide { .. } | Drag::Roll { .. } | Drag::SplitTrim { .. } | Drag::TransitionMove { .. } | Drag::TransitionLength { .. } | Drag::VelKey { .. } | Drag::EnvKey { .. } | Drag::Region { .. } | Drag::Markers { .. }
        );
        if snaps && st.snapping != ui.input(|i| i.modifiers.shift) {
            self.paint_beat_lines(&lane_painter, &st.doc.project, lane_left, lanes);
        }

        self.show_buses(ui, st, &painter, lane_left, shown_hit);

        // ---- Render region, ruler, markers, cursor -------------------------------------------
        let pointer = resp.hover_pos();
        self.paint_ruler(&painter, ruler, rate);
        self.paint_flags(&painter, st, ruler, deep, pointer);
        self.paint_region(&painter, st, lane_left, region_bar, Rect::from_min_max(ruler.min, deep.max), pointer);
        let cx = self.x_of(lane_left, secs(st.cursor));
        // Playhead highlighted when the mouse can grab it: in the ruler, or anywhere along it over
        // the tracks, events included (see `playhead_first`).
        let grab = playhead_hover || (matches!(self.drag, Drag::None) && pointer.is_some_and(|p| (p.x - cx).abs() <= CURSOR_GRAB && ruler.contains(p) && self.flag_at(p).is_none()));
        let hot = grab || matches!(self.drag, Drag::Scrub);
        if cx >= lane_left && cx <= rect.right() {
            // In the background while an edge or a fade it is on is under the mouse, or dragged.
            let edge = match &self.drag {
                Drag::None => shown_hit.is_some_and(|h| matches!(h.zone, Zone::Left | Zone::Right | Zone::FadeIn | Zone::FadeOut)),
                drag => matches!(drag, Drag::Trim { .. } | Drag::SlipTrim { .. } | Drag::Fade { .. }),
            };
            let behind = edge && pointer.is_some_and(|p| self.by_playhead(st, lane_left, lanes, p));
            theme::playhead(&painter, cx, (ruler.top()..=deep.bottom()).into(), hot, behind.then_some(lanes.top()));
        }
        if grab {
            ui.ctx().set_cursor_icon(CursorIcon::ResizeHorizontal);
        }
        // Top left corner: the cursor's timecode (and the region's duration).
        painter.rect_filled(Rect::from_min_max(rect.min, pos2(lane_left - 1.0, ruler.bottom() - 1.0)), 0.0, HEADER_BG);
        painter.text(pos2(rect.left() + 12.0, ruler.center().y), Align2::LEFT_CENTER, rate.timecode(st.cursor), theme::digits(16.0), CURSOR);
        if let Some((a, b)) = st.region {
            painter.text(pos2(rect.left() + 12.0, region_bar.center().y + 1.0), Align2::LEFT_CENTER, tr!("Region  {length}", length = rate.timecode(b - a)), theme::font(theme::TINY), REGION);
        }

        // Files dragged from Explorer: their ghost, where they would land.
        let snapping = st.snapping != ui.input(|i| i.modifiers.shift);
        let file_ghost = self.file_drag.as_ref().and_then(|d| d.pos.filter(|p| lanes.contains(*p)).map(|p| (p, &d.items)));
        let keys = ui.input(|i| i.modifiers);
        let onto = file_ghost.and_then(|(p, items)| self.onto(st, p, keys, items.iter().any(|(_, f)| f.as_ref().is_none_or(|f| f.video))));
        if let (Some((p, _)), Some(onto)) = (file_ghost, &onto) {
            self.paint_onto(&lane_painter, st, &rows, lane_left, p, onto);
        } else if let Some((p, items)) = file_ghost {
            self.paint_ghost(&lane_painter, st, &rows, lanes, rows_bottom, p, snapping, items);
        } else if st.doc.project.video_tracks.is_empty() && st.doc.project.audio_tracks.is_empty() && !egui::DragAndDrop::has_any_payload(ui.ctx()) {
            painter.text(lanes.center() - vec2(0.0, 24.0), Align2::CENTER_CENTER, icons::FILM, theme::font(34.0), theme::FAINT);
            painter.text(lanes.center() + vec2(0.0, 14.0), Align2::CENTER_CENTER, tr!("Drag media here, from “Project media” or File Explorer"), theme::font(15.0), DIM);
        }

        // ---- Scroll bar, and the edit tools under the headers ----------------------------------
        self.scrollbar(ui, st, &painter, Rect::from_min_max(pos2(lane_left, rect.bottom() - BOTTOM_H), rect.max));
        if hidden > 0.0 {
            self.tracks_bar(ui, &painter, Rect::from_min_max(pos2(rect.right(), full.top()), full.max), tracks_area.y_range(), hidden);
        } else if matches!(self.drag, Drag::TracksBar { .. }) {
            self.drag = Drag::None;
        }
        let tool_bar = Rect::from_min_max(pos2(rect.left(), rect.bottom() - BOTTOM_H), pos2(lane_left - 1.0, rect.bottom()));
        painter.rect_filled(tool_bar, 0.0, HEADER_BG);
        painter.rect_filled(Rect::from_min_size(tool_bar.min, vec2(tool_bar.width(), 1.0)), 0.0, theme::BG);
        tools::toolbar(ui, tool_bar, st);

        // ---- Drag and drop from the panels ---------------------------------------------------
        if let Some(payload) = resp.dnd_hover_payload::<Payload>() {
            if let Some(p) = ui.ctx().pointer_hover_pos() {
                if let Payload::Media(list) = &*payload
                    && lanes.contains(p)
                {
                    if let Some(onto) = self.onto_with(st, p, keys, list) {
                        self.paint_onto(&lane_painter, st, &rows, lane_left, p, &onto);
                    } else {
                        let items: Vec<_> = list.iter().map(|(name, piece)| (name.clone(), Some(pieces::footprint(&st.doc.project, &st.rt, piece).1))).collect();
                        self.paint_ghost(&lane_painter, st, &rows, lanes, rows_bottom, p, snapping, &items);
                    }
                }
                if let Payload::Sound(pick) = &*payload
                    && lanes.contains(p)
                {
                    self.paint_sound_ghost(&lane_painter, st, &rows, lanes, rows_bottom, p, snapping, pick);
                }
                if matches!(*payload, Payload::Transition(_)) && drop_target.is_none() && lanes.contains(p) {
                    // Near a cut or a free end: the overlap or the fade that the drop will make.
                    let length = st.library.length();
                    let hint = match self.drop_point(st, &rows, lane_left, p) {
                        Some((point, row)) => match edit::transition_span(&st.doc.project, &st.rt, point, length, rate.frame_duration()) {
                            Some((start, end)) => {
                                let (x0, x1) = (self.x_of(lane_left, secs(start)), self.x_of(lane_left, secs(end)));
                                let area = Rect::from_min_max(pos2(x0, row.top + 1.0), pos2(x1.max(x0 + 2.0), row.top + row.height - 1.0));
                                lane_painter.rect_filled(area, 2.0, Color32::from_rgba_unmultiplied(255, 186, 50, 110));
                                lane_painter.rect_stroke(area, 2.0, Stroke::new(2.0, HANDLE_HOT), StrokeKind::Inside);
                                match point {
                                    edit::EditPoint::Cut(cut) => {
                                        lane_painter.vline(self.x_of(lane_left, secs(cut.at)), area.y_range(), Stroke::new(1.0, Color32::from_white_alpha(140)));
                                        None
                                    }
                                    edit::EditPoint::Head(_) => Some(tr!("From black")),
                                    edit::EditPoint::Tail(_) => Some(tr!("To black")),
                                    edit::EditPoint::Overlap { .. } => None,
                                }
                            }
                            None => {
                                let at = match point {
                                    edit::EditPoint::Cut(cut) => cut.at,
                                    _ => Time::from_seconds(self.t_of(lane_left, p.x)),
                                };
                                let x = self.x_of(lane_left, secs(at));
                                lane_painter.vline(x, row.top..=row.top + row.height, Stroke::new(3.0, Color32::from_rgb(240, 90, 80)));
                                Some(match point {
                                    edit::EditPoint::Cut(_) => tr!("No pictures left beyond this cut: trim one of the clips first"),
                                    _ => tr!("This clip is too short for a transition"),
                                })
                            }
                        },
                        None => Some(tr!("Drop the transition on a cut, an overlap or the free end of a video clip")),
                    };
                    if let Some(hint) = hint {
                        theme::tip_at(&painter, p + vec2(20.0, 14.0), hint.into(), TEXT);
                    }
                }
            }
        }
        if let Some(payload) = resp.dnd_release_payload::<Payload>() {
            if let Some(p) = ui.ctx().pointer_interact_pos() {
                let list = if let Payload::Media(list) = &*payload { list.as_slice() } else { &[] };
                let pieces: Vec<pieces::Piece> = list.iter().map(|(_, piece)| *piece).collect();
                match self.onto_with(st, p, keys, list) {
                    _ if self.buses.holds(p) => self.drop_on_bus(st, p, &payload),
                    Some(Onto::Place(slot)) => drop(crate::spots_ui::replace(st, slot.clips[0], &pieces)),
                    Some(Onto::Take(id)) => crate::takes_ui::add(st, id, &pieces),
                    None => self.drop_payload(st, &rows, lane_left, p, snapping, &payload),
                }
            }
        }

        self.drag_headers(ui, st, &rows, (rect.left(), lanes), &painter);

        // ---- Mouse: clicks, drags ------------------------------------------------------------
        self.interact(ui, st, &resp, &rows, lane_left, region_bar, ruler, lanes, hover_hit);
        self.name_flag(ui, st, ruler);
        self.scroll = self.scroll.max(0.0);
    }

    /// The headers of the tracks and of the folders.
    fn headers(&mut self, ui: &mut egui::Ui, st: &mut State, rows: &[Row], painter: &egui::Painter, left: f32, area: Rect) {
        // What changes the tracks waits for the end of the loop: each row designates its track by its
        // index, which a removal would shift for the following rows.
        let mut asked: Option<tracks::Asked> = None;
        // The part of a header that is out of sight does not take clicks from the ruler or the tools.
        let clip = ui.clip_rect();
        ui.set_clip_rect(clip.intersect(area));
        for h in self.heads.clone().iter().filter(|h| h.top + tracks::HEAD_H > area.top() && h.top < area.bottom()) {
            self.folder_header(ui, st, h, painter, left, &mut asked);
        }
        let picked = st.picked_tracks();
        for row in rows {
            let r = Rect::from_min_max(pos2(left, row.top), pos2(left + HEADER_W - 1.0, row.top + row.height - 1.0));
            if r.bottom() < area.top() || r.top() > area.bottom() {
                continue;
            }
            // In a folder: under its line, and a little further.
            let inside = self.heads.iter().any(|h| h.kind == row.kind && (h.tracks.0..h.tracks.1).contains(&row.track));
            let r = if inside {
                painter.rect_filled(Rect::from_min_size(r.min, vec2(tracks::INDENT, r.height() + 1.0)), 0.0, theme::BAR);
                r.with_min_x(r.left() + tracks::INDENT)
            } else {
                r
            };
            let selected = picked.contains(&row.id);
            // The track clicked last, where a paste would go, stands out a little.
            let aimed = st.selected_track.is_none() && st.aimed.is_some_and(|a| a.track == row.id);
            painter.rect_filled(r, 0.0, if selected { HEADER_SEL } else if aimed { HEADER_AIMED } else { HEADER_BG });
            // Nothing overflows onto the next track when the track is short.
            let painter = &painter.with_clip_rect(r.intersect(painter.clip_rect()));
            let (name, muted, solo, fx, accent) = match row.kind {
                Kind::Video => {
                    let t = &st.doc.project.video_tracks[row.track];
                    (t.name.clone(), t.muted, t.solo, t.fx.len(), theme::VIDEO)
                }
                Kind::Audio => {
                    let t = &st.doc.project.audio_tracks[row.track];
                    (t.name.clone(), t.muted, t.solo, t.fx.len(), theme::AUDIO)
                }
            };
            painter.rect_filled(Rect::from_min_size(r.min, vec2(3.0, r.height())), 0.0, if selected || aimed { accent } else { theme::faded(accent, 0.75) });
            let number = match row.kind {
                Kind::Video => row.track + 1,
                Kind::Audio => st.doc.project.video_tracks.len() + row.track + 1,
            };
            // Matte badge (video): the matte this track shows through, or "Matte" on a matte track.
            let badge = if row.kind == Kind::Video { crate::compositing_ui::badge(&st.doc.project, row.track) } else { None };
            let badge_rect = badge.as_ref().map(|(text, ..)| {
                let w = painter.layout_no_wrap(text.clone(), theme::font(theme::TINY), TEXT).size().x + 8.0;
                Rect::from_min_size(pos2(r.right() - 90.0 - w, r.top() + 7.0), vec2(w, 16.0))
            });
            // The number in a column of its own, the name and the settings aligned after it.
            let column = r.left() + 29.0;
            painter.text(pos2(r.left() + 16.0, r.top() + 15.0), Align2::CENTER_CENTER, number, theme::font(theme::SMALL), if selected { TEXT } else { DIM });
            let room = badge_rect.map_or(r.right() - 90.0, |b| b.left() - 4.0) - column;
            let detail = match row.kind {
                Kind::Video => {
                    let t = &st.doc.project.video_tracks[row.track];
                    let level = tr!("Level {value}%", value = format!("{:.0}", t.opacity.value_at(st.cursor) * 100.0));
                    // A blend mode other than normal shows next to the level.
                    if t.blend == rveg_engine::BlendMode::SourceAlpha { level } else { format!("{level} · {}", t.blend.label()) }
                }
                Kind::Audio => {
                    let t = &st.doc.project.audio_tracks[row.track];
                    let (volume, v) = (format!("{:+.1}", t.volume_db.value_at(st.cursor)), t.pan.value_at(st.cursor));
                    let centered = v.abs() < 0.005;
                    // The bus it goes to takes the room of the words.
                    match (routes::of(&st.doc.project.buses, t).is_some(), centered) {
                        (true, true) => tr!("{volume} dB", volume = volume),
                        (true, false) => tr!("{volume} dB   {pan}", volume = volume, pan = crate::mixer::balance_text(v)),
                        _ => tr!("{volume} dB   pan {pan}", volume = volume, pan = if centered { tr!("center").to_owned() } else { crate::mixer::balance_text(v) }),
                    }
                }
            };
            let mut route = None;
            let mut lowered = None;
            if r.height() >= 44.0 {
                let detail = theme::cut(painter, &detail, theme::font(theme::SMALL), DIM, r.right() - 6.0 - column);
                painter.galley(pos2(column, r.top() + 35.0 - detail.size().y / 2.0), detail.clone(), DIM);
                let mut end = column + detail.size().x;
                // That it goes down while someone speaks.
                if let Some(tip) = crate::duck_ui::mark(&st.doc.project, row.id) {
                    lowered = Some((tip, Rect::from_center_size(pos2(end + 13.0, r.top() + 35.0), vec2(16.0, 16.0))));
                    end += 18.0;
                }
                // The bus it goes to, at the end of the line, in the room that is left.
                let to = (row.kind == Kind::Audio).then(|| routes::of(&st.doc.project.buses, &st.doc.project.audio_tracks[row.track])).flatten();
                if let Some(b) = to {
                    let left = end + 10.0;
                    let text = theme::cut(painter, &icons::with(icons::ARROW_RIGHT, &b.name), theme::font(theme::SMALL), theme::BUS, r.right() - 6.0 - left);
                    if r.right() - left > 30.0 {
                        route = Some((b.id, b.name.clone(), Rect::from_min_size(pos2(r.right() - 6.0 - text.size().x, r.top() + 35.0 - text.size().y / 2.0), text.size())));
                        painter.galley(pos2(r.right() - 6.0 - text.size().x, r.top() + 35.0 - text.size().y / 2.0), text, theme::BUS);
                    }
                }
            }

            // Buttons: FX (track effects), M (mute), S (solo).
            let solo_btn = Rect::from_min_size(pos2(r.right() - 30.0, r.top() + 6.0), vec2(24.0, 18.0));
            let mute = solo_btn.translate(vec2(-28.0, 0.0));
            let fx_btn = mute.translate(vec2(-28.0, 0.0));
            let id = ui.scope_id().with(("entete", row.kind as u8, row.track));
            // The whole header first: the buttons, registered afterwards, come in front of it.
            let hresp = ui.interact(r, id, Sense::click_and_drag());
            if let Some((bus, name, place)) = route {
                let resp = ui.interact(place.expand(2.0), id.with("bus"), Sense::click()).on_hover_cursor(CursorIcon::PointingHand);
                if resp.on_hover_text(tr!("Goes to the bus “{name}”: click to see it in the mixer", name = name)).clicked() {
                    st.select_bus(bus);
                    st.show_tab(Tab::Mixer);
                }
            }
            if let Some((tip, place)) = lowered {
                let resp = ui.interact(place, id.with("lowered"), Sense::click()).on_hover_cursor(CursorIcon::PointingHand);
                painter.text(place.center(), Align2::CENTER_CENTER, icons::LOWERED, theme::font(12.0), if resp.hovered() { theme::BRIGHT } else { theme::BUS });
                if resp.on_hover_text(tip).clicked() {
                    crate::duck_ui::show(st, row.id);
                }
            }
            let named = Rect::from_min_max(pos2(column - 5.0, r.top() + 5.0), pos2(column + room, r.top() + 26.0));
            if !self.naming_field(ui, row.id, named, &mut asked) {
                let title = theme::cut(painter, &name, theme::bold(13.0), if selected { theme::BRIGHT } else { TEXT }, room);
                if title.elided {
                    hresp.clone().on_hover_text(&name);
                }
                painter.galley(pos2(column, r.top() + 15.0 - title.size().y / 2.0), title, TEXT);
            }
            let solo_tip = if row.kind == Kind::Video {
                tr!("Solo: only this track plays (the other video tracks are hidden); several tracks can be soloed")
            } else {
                tr!("Solo: only this track plays (the other audio tracks are silent); several tracks can be soloed")
            };
            let sresp = ui.interact(solo_btn, id.with("s"), Sense::click()).on_hover_text(solo_tip);
            theme::small_key(painter, solo_btn, "S", solo.then_some(theme::SOLO), sresp.hovered());
            let mresp = ui.interact(mute, id.with("m"), Sense::click()).on_hover_text(tr!("Mute: the track no longer plays"));
            theme::small_key(painter, mute, "M", muted.then_some(theme::MUTE), mresp.hovered());
            if let (Some((text, tip, matte_track)), Some(b)) = (&badge, badge_rect) {
                let matte_track = *matte_track;
                let fill = if matte_track { Color32::from_rgb(120, 96, 40) } else { Color32::from_rgb(70, 84, 130) };
                painter.rect_filled(b, theme::ROUND, fill);
                painter.text(b.center(), Align2::CENTER_CENTER, text, theme::font(theme::TINY), theme::BRIGHT);
                ui.interact(b, id.with("matte"), Sense::hover()).on_hover_text(tip.as_str());
            }
            let fresp = ui.interact(fx_btn, id.with("fx"), Sense::click()).on_hover_text(tr!("Track FX (opens the Effects panel)"));
            theme::small_key(painter, fx_btn, "FX", (fx > 0).then_some(theme::FX), fresp.hovered());
            // Bottom edge of the header: drag to change the track's height,
            // double-click to return to the normal height.
            let grip = Rect::from_min_max(pos2(r.left(), r.bottom() - 3.0), pos2(r.right(), r.bottom() + 4.0));
            let gresp = ui.interact(grip, id.with("hauteur"), Sense::click_and_drag()).on_hover_cursor(CursorIcon::ResizeVertical);
            if gresp.hovered() || gresp.dragged() {
                painter.hline(r.x_range(), r.bottom() - 1.0, Stroke::new(2.0, theme::ACCENT));
            }
            crate::grip::point(&gresp);
            if gresp.drag_started() {
                let y0 = ui.input(|i| i.pointer.press_origin()).map_or(r.bottom(), |p| p.y);
                self.resizing = Some((row.id, row.height, y0));
            }
            if gresp.dragged() {
                if let (Some((track, h0, y0)), Some(p)) = (self.resizing, gresp.interact_pointer_pos()) {
                    if track == row.id {
                        self.heights.insert(row.id, (h0 + p.y - y0).clamp(MIN_TRACK_H, MAX_TRACK_H).round());
                    }
                }
            }
            if gresp.drag_stopped() {
                self.resizing = None;
            }
            if gresp.double_clicked() {
                self.heights.remove(&row.id);
            }
            // Those chosen with it do as it does.
            let together = || if selected { picked.clone() } else { vec![row.id] };
            if hresp.drag_started_by(egui::PointerButton::Primary) {
                self.hold_header(st, row, &name);
            }
            if mresp.clicked() {
                asked = Some(tracks::Asked::Mute(together(), !muted));
            } else if sresp.clicked() {
                asked = Some(tracks::Asked::Solo(together(), !solo));
            } else if fresp.clicked() {
                st.selected_track = Some((row.kind, row.track));
                st.selection.clear();
                st.selected_media = None;
                st.fx_target = Some(match row.kind {
                    Kind::Video => FxTarget::VideoTrack(row.id),
                    Kind::Audio => FxTarget::AudioTrack(row.id),
                });
                st.show_tab(Tab::Fx);
            } else if hresp.double_clicked() {
                self.naming = Some((row.id, name.clone(), false));
            } else if hresp.clicked() {
                self.click_header(st, rows, row, ui.input(|i| i.modifiers));
            }
            let mut env_toggle: Option<(TrackEnv, bool)> = None;
            // Video track: the pan of its sound is set on its linked audio tracks.
            let linked = if row.kind == Kind::Video { linked_audio_tracks(&st.doc.project, &video_track_groups(&st.doc.project, row.track)) } else { Vec::new() };
            let linked_on = !linked.is_empty() && linked.iter().all(|t| env_shown(&st.doc.project, Kind::Audio, *t).contains(&TrackEnv::Pan));
            let mut linked_toggle = false;
            hresp.context_menu(|ui| {
                // The track's envelopes (drawn on the timeline).
                env_toggle = env_entries(ui, &st.doc.project, row.kind, row.id);
                if !linked.is_empty() {
                    let mut on = linked_on;
                    if ui.checkbox(&mut on, crate::theme::entry(tr!("Pan of the video's audio\tP"))).on_hover_text(tr!("Shown on the audio track that carries this video's audio")).clicked() {
                        linked_toggle = true;
                        ui.close();
                    }
                }
                if row.kind == Kind::Audio {
                    let picked = st.picked_tracks();
                    if crate::voice_ui::track_menu(ui, st, if picked.contains(&row.id) { &picked } else { std::slice::from_ref(&row.id) }) {
                        ui.close();
                    }
                }
                ui.separator();
                self.tracks_menu(ui, st, row, &name, &mut asked);
            });
            if let Some((env, on)) = env_toggle {
                set_env_shown(st, row.kind, row.id, env, on);
            }
            if linked_toggle {
                toggle_linked_balance(st, &linked);
            }
        }
        ui.set_clip_rect(clip);
        if let Some(asked) = asked {
            self.answer(st, asked);
        }
    }

    /// A new track after the others of its type, selected and in sight.
    pub fn add_track(&mut self, st: &mut State, kind: Kind) {
        let mut index = 0;
        st.doc.edit(n_("Add track"), |p| match kind {
            Kind::Video => {
                index = p.video_tracks.len();
                p.add_video_track(&tr!("Video {n}", n = index + 1));
            }
            Kind::Audio => {
                index = p.audio_tracks.len();
                p.add_audio_track(&tr!("Audio {n}", n = index + 1));
            }
        });
        st.selected_track = Some((kind, index));
        self.reveal_track(&st.doc.project, kind, index);
    }

    /// Time of a region end: snapped (cursor, markers, event edges), then to the frame.
    fn region_time(&self, st: &State, t: f64, snapping: bool) -> Time {
        let mut t = t.max(0.0);
        if snapping {
            if let Some(sn) = self.snap(t, &Self::snap_points(&st.doc.project, st.cursor, &[])) {
                t = sn;
            }
        }
        snap_to_frame(Time::from_seconds(t), st.doc.project.settings.frame_rate)
    }

    fn region_zone(&self, lane_left: f32, region: Option<(Time, Time)>, x: f32) -> RegionZone {
        let Some((a, b)) = region else { return RegionZone::Outside };
        let (xa, xb) = (self.x_of(lane_left, secs(a)), self.x_of(lane_left, secs(b)));
        let (da, db) = ((x - xa).abs(), (x - xb).abs());
        if da.min(db) <= 7.0 {
            RegionZone::Edge(if da < db { b } else { a })
        } else if x > xa && x < xb {
            RegionZone::Inside
        } else {
            RegionZone::Outside
        }
    }

    /// Render region: top band with a round handle at each end, veil over the tracks.
    fn paint_region(&self, painter: &egui::Painter, st: &State, lane_left: f32, bar: Rect, below: Rect, pointer: Option<Pos2>) {
        painter.rect_filled(bar, 0.0, theme::TABS_BG);
        let p = painter.with_clip_rect(bar);
        self.paint_region_band(painter, st, lane_left, bar, below, pointer);
        // The RAM preview, over it: what is in memory, and fainter what is still to compute.
        for (from, to, right) in st.ram.iter().flat_map(|r| &r.spans) {
            let x = self.x_of(lane_left, secs(*from))..=self.x_of(lane_left, secs(*to));
            p.rect_filled(Rect::from_x_y_ranges(x, ram_strip(bar)), 0.0, if *right { theme::GOOD } else { theme::GOOD.gamma_multiply(0.3) });
        }
    }

    fn paint_region_band(&self, painter: &egui::Painter, st: &State, lane_left: f32, bar: Rect, below: Rect, pointer: Option<Pos2>) {
        let p = painter.with_clip_rect(bar);
        let Some((a, b)) = st.region else {
            p.text(pos2(bar.left() + 8.0, bar.center().y), Align2::LEFT_CENTER, tr!("Render region: drag here, or in an empty area of the tracks"), theme::font(theme::TINY), theme::FAINT);
            return;
        };
        let (xa, xb) = (self.x_of(lane_left, secs(a)), self.x_of(lane_left, secs(b)));
        let v = painter.with_clip_rect(below.intersect(painter.clip_rect()));
        v.rect_filled(Rect::from_x_y_ranges(xa..=xb, below.y_range()), 0.0, Color32::from_rgba_unmultiplied(90, 190, 255, 22));
        for x in [xa, xb] {
            v.vline(x, below.y_range(), Stroke::new(1.0, Color32::from_rgba_unmultiplied(90, 190, 255, 150)));
        }
        // The RAM preview has its line beneath.
        let bottom = if st.ram.is_some() { ram_strip(bar).min - 1.0 } else { bar.bottom() - 2.0 };
        let band = Rect::from_x_y_ranges(xa..=xb, (bar.top() + 1.0)..=bottom);
        let inside = pointer.is_some_and(|q| bar.contains(q) && matches!(self.region_zone(lane_left, st.region, q.x), RegionZone::Inside));
        p.rect_filled(band, 3.0, Color32::from_rgba_unmultiplied(90, 190, 255, if inside { 170 } else { 125 }));
        let rate = st.doc.project.settings.frame_rate;
        // Active region (playhead placed at its start by the region): playback stops at
        // its end.
        let text = if st.region_play { icons::with(icons::PLAY, rate.timecode(b - a)) } else { rate.timecode(b - a) };
        let galley = painter.layout_no_wrap(text, theme::digits(theme::TINY), theme::FIELD);
        if galley.size().x + 24.0 < xb - xa {
            p.galley(pos2((xa + xb - galley.size().x) / 2.0, band.center().y - galley.size().y / 2.0), galley, theme::FIELD);
        }
        for x in [xa, xb] {
            let hot = pointer.is_some_and(|q| bar.expand(2.0).contains(q) && (q.x - x).abs() <= 7.0);
            let c = pos2(x, band.center().y);
            p.circle_filled(c, if hot { 6.0 } else { 4.5 }, if hot { Color32::WHITE } else { Color32::from_rgb(214, 238, 255) });
            p.circle_stroke(c, if hot { 6.0 } else { 4.5 }, Stroke::new(1.5, REGION));
        }
    }

    fn paint_ruler(&self, painter: &egui::Painter, ruler: Rect, rate: FrameRate) {
        painter.rect_filled(ruler, 0.0, HEADER_BG);
        painter.rect_filled(Rect::from_min_max(pos2(ruler.left(), ruler.bottom() - 1.0), ruler.max), 0.0, theme::BG);
        let p = painter.with_clip_rect(ruler);
        let (label_step, minor) = ruler_steps(rate, self.px_per_sec);
        let bottom = ruler.bottom() - 1.0;
        let first = (self.scroll / minor).floor() as i64;
        let last = (self.scroll + ruler.width() as f64 / self.px_per_sec as f64) / minor;
        for k in first..=(last.floor() as i64).min(first + 5000) {
            let t = k as f64 * minor;
            let x = self.x_of(ruler.left(), t);
            let is_label = ((t / label_step).round() * label_step - t).abs() < minor * 0.01;
            let (height, color) = if is_label { (11.0, theme::FAINT) } else { (4.0, theme::PRESSED) };
            theme::vline(&p, x, (bottom - height..=bottom).into(), 1.0, color);
            if is_label && t >= -1e-9 {
                p.text(pos2(x + 4.0, ruler.top() + 1.0), Align2::LEFT_TOP, rate.timecode(Time::from_seconds(t)), theme::digits(theme::TINY), DIM);
            }
        }
    }

    /// `hover`: hovered event (and zone); `spot`: hovered transition; `drop_target`:
    /// overlap (incoming event) where a transition dragged from the panel would land.
    #[allow(clippy::too_many_arguments)]
    fn paint_events(&mut self, ctx: &egui::Context, st: &State, rows: &[Row], painter: &egui::Painter, lane_left: f32, hover: Option<Hit>, spot: Option<FadeSpot>, drop_target: Option<Id>) {
        let project = &st.doc.project;
        let clip = painter.clip_rect();
        self.thumbs.receive(ctx);
        let zone_of = |id: Id| hover.filter(|h| h.id == id).map(|h| h.zone);
        let video_solo = project.video_tracks.iter().any(|t| t.solo);
        let heard = project.heard();
        for row in rows {
            if row.top > clip.bottom() || row.top + row.height < clip.top() {
                continue;
            }
            let y0 = row.top + 2.0;
            let y1 = row.top + row.height - 3.0;
            // Muted track, or set aside by a solo: veiled after its events.
            let silenced = match row.kind {
                Kind::Video => {
                    let t = &project.video_tracks[row.track];
                    (!t.plays(video_solo)).then_some(if t.muted { tr!("Muted") } else { tr!("Not soloed") })
                }
                Kind::Audio => {
                    let t = &project.audio_tracks[row.track];
                    let muted = t.muted || routes::path(&project.buses, t.bus).any(|b| b.muted);
                    (!heard(t)).then_some(if muted { tr!("Muted") } else { tr!("Not soloed") })
                }
            };
            match row.kind {
                Kind::Video => {
                    let events = &project.video_tracks[row.track].events;
                    for (i, e) in events.iter().enumerate() {
                        let (x0, x1) = (self.x_of(lane_left, secs(e.start)), self.x_of(lane_left, secs(e.end())));
                        let open_right = events.get(i + 1).map_or(x1, |n| x1.min(self.x_of(lane_left, secs(n.start))));
                        if x1 < clip.left() || x0 > clip.right() {
                            continue;
                        }
                        let r = Rect::from_min_max(pos2(x0, y0), pos2(x1.max(x0 + 1.0), y1));
                        let sel = st.selection.contains(&e.id);
                        // An adjustment clip has no picture of its own: violet, hatched.
                        let adjust = project.is_adjustment(e.media);
                        // Nor does a transparent solid (a generated clip: its effects draw): no
                        // filmstrip of empty frames.
                        let blank = project.media_item(e.media).is_some_and(|m| {
                            matches!(&m.source, rveg_engine::MediaSource::VideoGenerator { generator, .. }
                                if generator.plugin == "rveg.gen.solid" && matches!(generator.params.get("color"), Some(rveg_core::ParamValue::Color(c)) if c[3] <= 0.0))
                        });
                        let (body, strip) = match (adjust, sel) {
                            // A timeline: teal, to be told from a plain clip at a glance.
                            (false, true) if project.is_timeline(e.media) => (Color32::from_rgb(38, 112, 134), Color32::from_rgb(62, 160, 188)),
                            (false, false) if project.is_timeline(e.media) => (Color32::from_rgb(24, 74, 90), Color32::from_rgb(38, 106, 128)),
                            (false, true) => (Color32::from_rgb(86, 104, 176), Color32::from_rgb(122, 146, 228)),
                            (false, false) => (Color32::from_rgb(56, 68, 116), Color32::from_rgb(78, 96, 158)),
                            (true, true) => (Color32::from_rgb(118, 80, 168), Color32::from_rgb(158, 116, 214)),
                            (true, false) => (Color32::from_rgb(80, 56, 118), Color32::from_rgb(112, 80, 160)),
                        };
                        let (body, strip) = if e.off { off_colors(sel) } else { (body, strip) };
                        painter.rect_filled(r, 3.0, body);
                        if adjust {
                            let lanes = Rect::from_min_max(pos2(r.left().max(clip.left()), r.top() + STRIP_H), pos2(r.right().min(clip.right()), r.bottom()));
                            let hatch = painter.with_clip_rect(lanes.intersect(clip));
                            let step = 12.0;
                            let mut x = r.left() + ((lanes.left() - r.left()) / step).floor() * step - lanes.height();
                            while x < lanes.right() {
                                hatch.line_segment([pos2(x, lanes.bottom()), pos2(x + lanes.height(), lanes.top())], Stroke::new(1.0, Color32::from_white_alpha(28)));
                                x += step;
                            }
                        }
                        let nested = project.media_item(e.media).filter(|m| project.is_timeline(m.id)).map(|m| icons::with(icons::TIMELINE, &m.name));
                        // Thumbnail filmstrip.
                        let to_come = st.rt.awaits_picture(e.media);
                        let src = st.rt.shown(e);
                        let thumb_h = r.height() - STRIP_H - 2.0;
                        let (sw, sh) = src.size();
                        let thumb_w = (thumb_h * sw as f32 / sh.max(1) as f32).clamp(8.0, 400.0);
                        // Size in real screen pixels (sharp on high density).
                        let ppp = ctx.pixels_per_point();
                        let px_h = ((thumb_h * ppp) as u32).clamp(4, 256);
                        let px_w = (px_h * sw / sh.max(1)).clamp(4, 512);
                        let mut x = r.left().max(clip.left() - thumb_w);
                        // Align the thumbnails to the event (not to the screen).
                        x = r.left() + ((x - r.left()) / thumb_w).floor() * thumb_w;
                        while x < r.right().min(clip.right()) && thumb_h > 10.0 && !adjust && !blank && !to_come {
                            let local = Time::from_seconds(((x - r.left()) / self.px_per_sec) as f64);
                            // Past the end of the timeline it shows, there is nothing.
                            if nested.is_some() && src.duration().is_some_and(|d| !e.loop_media && !(0.0..d.seconds()).contains(&e.source_seconds(local))) {
                                x += thumb_w;
                                continue;
                            }
                            let index = source_frame(e, src.as_ref(), local);
                            if let Some(tex) = self.thumbs.get(ctx, &src, index, (px_w, px_h)) {
                                let tr = Rect::from_min_size(pos2(x, r.top() + STRIP_H), vec2(thumb_w, thumb_h));
                                let shown = tr.intersect(r);
                                if shown.width() > 0.0 {
                                    let uv = Rect::from_min_max(
                                        pos2((shown.left() - tr.left()) / tr.width(), 0.0),
                                        pos2((shown.right() - tr.left()) / tr.width(), 1.0),
                                    );
                                    painter.image(tex.id(), shown, uv, Color32::from_white_alpha(if sel { 255 } else { 220 }));
                                }
                            }
                            x += thumb_w;
                        }
                        if e.off {
                            veil(painter, r);
                        }
                        painter.rect_filled(Rect::from_min_max(r.min, pos2(r.right(), r.top() + STRIP_H)), egui::CornerRadius { nw: 3, ne: 3, sw: 0, se: 0 }, strip);
                        // Color, Pan/Crop and effects icons at the top right; the name stops before them.
                        let edge = open_right.min(clip.right());
                        let name = project.media_item(e.media).map_or("?", |m| m.name.as_str());
                        // A title clip: its words, on the blank picture they are written on.
                        let words = rveg_engine::subtitles::title_text(e).filter(|_| rveg_engine::subtitles::is_title_clip(project, e));
                        let body = Rect::from_min_max(pos2(r.left().max(clip.left()), r.top() + STRIP_H), pos2(r.right().min(clip.right()), r.bottom())).shrink2(vec2(5.0, 2.0));
                        let one_line = words.filter(|_| body.height() < 14.0).map(|w| w.replace('\n', " "));
                        let name = one_line.as_deref().unwrap_or(name);
                        let name = nested.as_deref().unwrap_or(name);
                        // Of several cameras, the one it shows.
                        let camera = crate::cameras_ui::shown(&st.rt, e);
                        let name = camera.map_or(name, |c| c.1);
                        let off = e.off.then(|| icons::with(icons::POWER, name));
                        let name = off.as_deref().unwrap_or(name);
                        if let Some(words) = words.filter(|_| one_line.is_none() && body.width() > 40.0) {
                            let (font, color) = (theme::font(theme::SMALL), theme::faded(theme::BRIGHT, 0.85));
                            let mut job = egui::text::LayoutJob::simple(words.replace('\n', " "), font.clone(), color, body.width());
                            job.halign = egui::Align::Center;
                            job.wrap.max_rows = ((body.height() / 14.0) as usize).max(1);
                            // Never broken inside a word: too narrow for one, a single line cut short.
                            // Scripts without spaces break anywhere.
                            let whole = |w: &&str| w.chars().all(|c| c < '\u{2E80}');
                            if words.split_whitespace().filter(whole).any(|w| painter.layout_no_wrap(w.to_owned(), font.clone(), color).size().x > body.width()) {
                                (job.wrap.max_rows, job.wrap.break_anywhere) = (1, true);
                            }
                            let galley = painter.layout_job(job);
                            painter.with_clip_rect(body.intersect(clip)).galley(pos2(body.center().x, body.center().y - galley.size().y / 2.0), galley, theme::BRIGHT);
                        }
                        let lit = [e.grade.as_ref().is_some_and(|g| g.enabled && !g.is_neutral()), e.pan_crop.is_some(), !e.fx.is_empty()];
                        let marks = event_icons(x0.max(clip.left()), edge, r.top())
                            .filter(|_| self.show_buttons)
                            .map(|icons| icons_shown(painter, icons, lit, x0.max(clip.left()), name, zone_of(e.id).is_some()));
                        let mut more = Vec::new();
                        if (e.playback_rate - 1.0).abs() > rveg_engine::CLOCK {
                            more.push(format!("×{:.2}", e.playback_rate));
                        }
                        if e.velocity.is_some() {
                            more.push(icons::SPEED.to_owned());
                        }
                        // Without the icons, what they would light up for.
                        if marks.is_none() && !e.fx.is_empty() {
                            more.push("fx".to_owned());
                        }
                        let end = marks.iter().flatten().flatten().next().map_or(edge, |first| first.left());
                        let mark = takes_mark(project, e.id, Kind::Video, (r.left().max(clip.left()), end), r.top());
                        let left = mark.map_or(r.left().max(clip.left()) + 4.0, |(m, _)| m.right() + 3.0);
                        if let Some((m, count)) = mark {
                            crate::takes_ui::paint_mark(painter, m, count, zone_of(e.id) == Some(Zone::Takes));
                        }
                        match camera.filter(|_| end - left > STRIP_H + 2.0) {
                            Some((k, _)) => {
                                painter.rect_filled(Rect::from_min_max(pos2(r.left(), r.top() + STRIP_H - 1.0), pos2(r.right(), r.top() + STRIP_H + 1.0)), 0.0, crate::cameras_ui::color(k));
                                let after = crate::cameras_ui::number(painter, pos2(left, r.top() + (STRIP_H - 1.0) / 2.0), k, STRIP_H - 4.0);
                                clip_name(painter, Rect::from_min_max(pos2(after - 1.0, r.top()), r.max), end, name, &more.join("  "), sel);
                            }
                            None => {
                                paint_color(painter, project, e.media, r);
                                clip_name(painter, if mark.is_some() { r.with_min_x(left - 3.0) } else { r }, end, name, &more.join("  "), sel);
                            }
                        }
                        let fade_name = |t: &Option<PluginRef>| t.as_ref().and_then(|t| st.rt.registry.transition(&t.plugin)).map(|t| tr(t.info().name));
                        let names = [fade_name(&e.fade_in_transition), fade_name(&e.fade_out_transition)];
                        self.paint_fades(painter, r, e.fade_in, e.fade_out, zone_of(e.id), edge_spot(spot, e.id), names);
                        self.paint_motions(painter, r, &st.rt, e, zone_of(e.id));
                        if let Some(env) = &e.velocity {
                            self.paint_velocity(painter, row, e.id, (x0, x1), env);
                        }
                        if let Some([color, pan_crop, fx]) = marks {
                            let zone = zone_of(e.id);
                            if let Some(r) = color {
                                icon_color(painter, r, lit[0], zone == Some(Zone::ColorIcon));
                            }
                            if let Some(r) = pan_crop {
                                icon_pan_crop(painter, r, lit[1], zone == Some(Zone::PanCropIcon));
                            }
                            if let Some(r) = fx {
                                icon_fx(painter, r, lit[2], zone == Some(Zone::FxIcon));
                            }
                        }
                        outline_clip(painter, r, st, e.id, sel);
                    }
                    // Transitions, over the two events that overlap, and their handles.
                    for (e, n) in events.iter().zip(events.iter().skip(1)).filter(|(e, n)| n.start < e.end()) {
                        let name = transition_ui::name_of(&st.rt.registry, n.transition.as_ref());
                        let shape = if n.transition_keys.is_empty() { n.transition_curve.label() } else { tr!("Custom") };
                        let end = e.end().min(n.end());
                        let progress = |u: f32| n.transition_progress(u as f64);
                        let band = self.transition_band(&st.rt, row, lane_left, e, n);
                        let picked = st.transitions.ids.contains(&n.id);
                        let hot = match zone_of(n.id) {
                            Some(Zone::Transition) => Some(None),
                            Some(Zone::TransitionEnd { left }) => Some(Some(left)),
                            _ => None,
                        };
                        let label = if band.is_some() { String::new() } else { format!("{name} · {shape}") };
                        let lit = picked || hot.is_some() || cross_hot(spot, n.id);
                        self.paint_crossfade(painter, lane_left, (n.start, end), y0, y1, (&progress, false), &label, lit, drop_target == Some(n.id));
                        self.paint_asleep(painter, lane_left, (n.start, end), y0, y1, e.off || n.off);
                        if let Some(band) = band {
                            transition_ui::paint_band(painter, band, name, shape, picked, hot);
                            for v in [e, n] {
                                if let Some(env) = &v.velocity {
                                    self.paint_velocity_points(painter, row, self.x_of(lane_left, secs(v.start)), env, band.expand(4.0));
                                }
                            }
                        }
                    }
                }
                Kind::Audio => {
                    let events = &project.audio_tracks[row.track].events;
                    let lowered = volume::lowerings(st, row.track);
                    for (i, e) in events.iter().enumerate() {
                        let (x0, x1) = (self.x_of(lane_left, secs(e.start)), self.x_of(lane_left, secs(e.end())));
                        let open_right = events.get(i + 1).map_or(x1, |n| x1.min(self.x_of(lane_left, secs(n.start))));
                        if x1 < clip.left() || x0 > clip.right() {
                            continue;
                        }
                        let r = Rect::from_min_max(pos2(x0, y0), pos2(x1.max(x0 + 1.0), y1));
                        let sel = st.selection.contains(&e.id);
                        let (body, strip, wave) = if sel {
                            (Color32::from_rgb(52, 112, 94), Color32::from_rgb(84, 170, 140), Color32::from_rgb(200, 255, 225))
                        } else {
                            (Color32::from_rgb(38, 82, 70), Color32::from_rgb(58, 124, 104), Color32::from_rgb(140, 220, 180))
                        };
                        let ((body, strip), wave) = if e.off { (off_colors(sel), theme::DIM) } else { ((body, strip), wave) };
                        painter.rect_filled(r, 3.0, body);
                        // Under the line of its speed, the waveform steps back.
                        let speed_line = own_velocity(project, e.id);
                        let wave = if speed_line.is_some() { wave.gamma_multiply(0.5) } else { wave };
                        if st.rt.is_opening(e.media) && st.rt.sound(e.media, e.stream).is_none() {
                            let shown = r.intersect(clip);
                            let at = pos2(shown.left() + 8.0, (shown.top() + STRIP_H + shown.bottom()) / 2.0);
                            painter.with_clip_rect(shown).text(at, Align2::LEFT_CENTER, tr!("Reading the sound…"), theme::font(12.0), wave.gamma_multiply(0.8));
                        }
                        // Waveform (enlarged by Shift+↑, hidden by Ctrl+Shift+W).
                        if let Some(src) = st.rt.sound(e.media, e.stream).filter(|_| self.show_waves) {
                            if let Some(outline) = crate::waves::get(painter.ctx(), &src) {
                                let sr = project.settings.sample_rate as f64;
                                let mid = (r.top() + STRIP_H + r.bottom()) / 2.0;
                                let half = (r.bottom() - r.top() - STRIP_H) / 2.0 - 1.0;
                                let steady = rveg_audio::db_to_gain(e.gain_db) * self.wave_zoom;
                                let px0 = r.left().max(clip.left()).ceil() as i32;
                                let px1 = r.right().min(clip.right()).floor() as i32;
                                // What is heard at each instant: tighter where the sound is sped
                                // up, wider where it is slowed down, reversed where it goes back,
                                // flat where it stops.
                                let speeds = e.velocity.as_ref().map(|v| rveg_core::VelocityMap::new(v.clone()));
                                let bin = |local: f64| {
                                    let through = speeds.as_ref().map_or(local, |v| v.source_offset(Time::from_seconds(local)));
                                    (secs(e.take_offset) + through * e.playback_rate) * sr / CELL as f64
                                };
                                let mut next = bin(((px0 as f32 - r.left()) / self.px_per_sec) as f64);
                                for px in px0..px1 {
                                    let la = ((px as f32 - r.left()) / self.px_per_sec) as f64;
                                    let (from, to) = (next, bin(((px as f32 + 1.0 - r.left()) / self.px_per_sec) as f64));
                                    next = to;
                                    let a = from.min(to).floor().max(0.0) as usize;
                                    let b = (from.max(to).ceil().max(0.0) as usize).max(a + 1);
                                    if a >= outline.cells().len() || from.max(to) < 0.0 {
                                        continue;
                                    }
                                    let gain = if e.volume.is_some() { rveg_audio::db_to_gain(e.volume_at(Time::from_seconds(la))) * self.wave_zoom } else { steady };
                                    let gain = if lowered.is_empty() { gain } else { gain * rveg_audio::db_to_gain(volume::sum(&lowered, e.start + Time::from_seconds(la))) };
                                    let gain = gain * e.velocity.as_ref().map_or(1.0, |v| rveg_audio::stretch::audible(v.value_at(Time::from_seconds(la)) * e.playback_rate));
                                    let (lo, hi) = outline.extent(a, b);
                                    let g = gain * e.fade_in.gain_in(Time::from_seconds(la)) * e.fade_out.gain_out(e.length - Time::from_seconds(la));
                                    let (top, bot) = (mid - (hi * g).min(1.0) * half, mid - (lo * g).max(-1.0) * half);
                                    // Whole pixels, two at least: anything thinner would not be drawn.
                                    let line = mid.round();
                                    let bar = Rect::from_min_max(pos2(px as f32, top.floor().min(line - 1.0)), pos2(px as f32 + 1.0, bot.ceil().max(line + 1.0)));
                                    painter.rect_filled(bar, 0.0, wave);
                                }
                            }
                        }
                        if e.off {
                            veil(painter, r);
                        }
                        painter.rect_filled(Rect::from_min_max(r.min, pos2(r.right(), r.top() + STRIP_H)), egui::CornerRadius { nw: 3, ne: 3, sw: 0, se: 0 }, strip);
                        paint_color(painter, project, e.media, r);
                        self.paint_beats(painter, r, lane_left, &rveg_engine::beats::of_event(project, e));
                        // When a sound effect strikes: what snaps when it is moved.
                        if let Some(k) = self.strike_of(st, e).filter(|_| r.width() > 12.0) {
                            let (x, top) = (r.left() + secs(k) as f32 * self.px_per_sec, r.top() + STRIP_H);
                            let color = crate::sound_library::STRIKE;
                            painter.vline(x, top..=r.bottom(), Stroke::new(1.0, color.gamma_multiply(0.7)));
                            painter.add(egui::Shape::convex_polygon(vec![pos2(x - 4.0, top), pos2(x + 4.0, top), pos2(x, top + 6.0)], color, Stroke::NONE));
                        }
                        // The effects icon at the top right; the name stops before it.
                        let edge = open_right.min(clip.right());
                        let name = crate::clip_sounds::clip_name(project, &st.rt, e);
                        let name = &if project.is_timeline(e.media) { icons::with(icons::TIMELINE, &name) } else { name };
                        let name = &if e.off { icons::with(icons::POWER, name) } else { name.clone() };
                        let fx_icon = event_icons(x0.max(clip.left()), edge, r.top())
                            .filter(|_| self.show_buttons)
                            .and_then(|[_, _, fx]| icons_shown(painter, [fx], [!e.fx.is_empty()], x0.max(clip.left()), name, zone_of(e.id).is_some())[0]);
                        let mut more = Vec::new();
                        if (e.playback_rate - 1.0).abs() > rveg_engine::CLOCK {
                            more.push(format!("×{:.2}", e.playback_rate));
                        }
                        if e.velocity.is_some() {
                            more.push(icons::SPEED.to_owned());
                        }
                        if e.semitones != 0.0 {
                            more.push(icons::with(icons::MUSIC, crate::pitch::text(e.semitones)));
                        }
                        if e.volume.is_none() && e.gain_db.abs() > 0.05 {
                            more.push(TrackEnv::Clip.text(e.gain_db));
                        }
                        if fx_icon.is_none() && !e.fx.is_empty() {
                            more.push("fx".to_owned());
                        }
                        let end = fx_icon.map_or(edge, |fx| fx.left());
                        let mark = takes_mark(project, e.id, Kind::Audio, (r.left().max(clip.left()), end), r.top());
                        if let Some((m, count)) = mark {
                            crate::takes_ui::paint_mark(painter, m, count, zone_of(e.id) == Some(Zone::Takes));
                        }
                        clip_name(painter, mark.map_or(r, |(m, _)| r.with_min_x(m.right())), end, name, &more.join("  "), sel);
                        if let Some(env) = speed_line {
                            self.paint_velocity(painter, row, e.id, (x0, x1), env);
                        }
                        if let Some(fx) = fx_icon {
                            icon_fx(painter, fx, !e.fx.is_empty(), zone_of(e.id) == Some(Zone::FxIcon));
                        }
                        self.paint_lowered(painter, row, lane_left, e, (x0, x1), &lowered);
                        self.paint_spoken(painter, r, lane_left, st.ducking.lowered.spoken(row.id));
                        self.paint_volume(painter, row, e, (x0, x1), sel, zone_of(e.id));
                        outline_clip(painter, r, st, e.id, sel);
                        self.paint_fades(painter, r, e.fade_in, e.fade_out, zone_of(e.id), edge_spot(spot, e.id), [None, None]);
                    }
                    for (e, n) in events.iter().zip(events.iter().skip(1)).filter(|(e, n)| n.start < e.end()) {
                        let end = e.end().min(n.end());
                        let curve = n.transition_curve;
                        let progress = |u: f32| curve.shape_f32(u);
                        self.paint_crossfade(painter, lane_left, (n.start, end), y0, y1, (&progress, true), &format!("{} · {}", tr!("Crossfade"), curve.label()), cross_hot(spot, n.id), false);
                        self.paint_asleep(painter, lane_left, (n.start, end), y0, y1, e.off || n.off);
                    }
                }
            }
            if st.tool == Tool::Envelope {
                // Envelope tool: the events are locked, veiled under the envelopes.
                let lane = Rect::from_min_max(pos2(lane_left, row.top), pos2(clip.right(), row.top + row.height - 1.0));
                painter.rect_filled(lane, 0.0, Color32::from_black_alpha(90));
            }
            self.paint_track_envs(painter, project, row, lane_left, hover);
            // Hovered edge, or one being trimmed: over everything, even the end of an event covered
            // by the next one. Small brackets turned toward the event concerned. Keyboard trimming
            // (numpad 7 / 9, [ / ]): the chosen edge stays marked.
            let edge = match &self.drag {
                Drag::Trim { id, left, .. } | Drag::SlipTrim { id, left } | Drag::Roll { id, left, .. } => Some((*id, *left)),
                Drag::None => hover.filter(|h| matches!(h.zone, Zone::Left | Zone::Right)).map(|h| (h.id, h.zone == Zone::Left)).or(st.trim_edge),
                _ => None,
            };
            if let Some((id, left)) = edge {
                let here = edit::locate(project, id).is_some_and(|l| l.kind == row.kind && l.track == row.track);
                if let Some((s, e, _)) = edit::span(project, id).filter(|_| here) {
                    let x = self.x_of(lane_left, secs(if left { s } else { e }));
                    let inward = if left { 6.0 } else { -6.0 };
                    painter.vline(x, y0..=y1, Stroke::new(5.0, Color32::from_black_alpha(120)));
                    painter.vline(x, y0..=y1, Stroke::new(2.0, Color32::WHITE));
                    for y in [y0 + 1.0, y1 - 1.0] {
                        painter.line_segment([pos2(x, y), pos2(x + inward, y)], Stroke::new(2.0, Color32::WHITE));
                    }
                }
            }
            if let Some(why) = silenced {
                let lane = Rect::from_min_max(pos2(lane_left, row.top), pos2(clip.right(), row.top + row.height - 1.0));
                painter.rect_filled(lane, 0.0, Color32::from_black_alpha(120));
                painter.text(pos2(lane_left + 8.0, row.top + row.height - 8.0), Align2::LEFT_BOTTOM, why, theme::font(theme::SMALL), theme::WARN);
            }
        }
    }

    /// The beats of an audio event over its waveform: a short line each, a tall one where a bar
    /// starts. Too close together, only the bars, then nothing.
    fn paint_beats(&self, painter: &egui::Painter, r: Rect, lane_left: f32, beats: &[rveg_engine::Beat]) {
        let (Some(a), Some(b)) = (beats.first(), beats.last()) else { return };
        let gap = secs(b.time - a.time) as f32 * self.px_per_sec / (beats.len().max(2) - 1) as f32;
        let clip = painter.clip_rect();
        let top = r.top() + STRIP_H;
        for beat in beats {
            let bar = beat.starts_bar();
            if (!bar && gap < 5.0) || gap < 1.5 {
                continue;
            }
            let x = self.x_of(lane_left, secs(beat.time));
            if x < clip.left() - 1.0 || x > clip.right() + 1.0 {
                continue;
            }
            let color = crate::rhythm::BEAT;
            if bar {
                painter.vline(x, top..=r.bottom(), Stroke::new(1.0, color.gamma_multiply(0.45)));
                painter.vline(x, top..=top + 9.0, Stroke::new(2.0, color));
            } else {
                painter.vline(x, top..=top + 5.0, Stroke::new(1.5, color.gamma_multiply(0.8)));
            }
        }
    }

    /// The beats across the tracks, while something that snaps to them is dragged.
    fn paint_beat_lines(&self, painter: &egui::Painter, project: &Project, lane_left: f32, lanes: Rect) {
        let visible = |x: f32| Time::from_seconds(self.t_of(lane_left, x).max(0.0));
        let beats = rveg_engine::beats::between(project, visible(lanes.left()), visible(lanes.right()), &[]);
        if beats.len() as f32 * 6.0 > lanes.width() {
            return;
        }
        for b in beats {
            let x = self.x_of(lane_left, secs(b.time));
            painter.vline(x, lanes.y_range(), Stroke::new(1.0, crate::rhythm::BEAT.gamma_multiply(if b.starts_bar() { 0.5 } else { 0.22 })));
        }
    }

    /// When the sound of the clip `e` strikes, from the clip's start: only for a sound effect on
    /// its own that does not strike at its very beginning. Computed once per sound.
    fn strike_of(&mut self, st: &State, e: &rveg_engine::AudioEvent) -> Option<Time> {
        if e.group.is_some() || !st.sounds.align() || !sounds::is_effect(&st.doc.project, &st.rt, e.media) {
            return None;
        }
        let src = st.rt.sound(e.media, e.stream)?;
        let key = Arc::as_ptr(&src) as *const () as usize;
        let moment = match self.strikes.get(&key) {
            Some((_, m)) => *m,
            None => {
                let m = Time::from_seconds(rveg_audio::sounds::moment(src.as_ref()));
                self.strikes.retain(|_, (src, _)| src.strong_count() > 0);
                self.strikes.insert(key, (Arc::downgrade(&src), m));
                m
            }
        };
        sounds::strike(e, moment)
    }

    /// Fade-in and fade-out: shadow above the gain curve and **yellow vertical bar** at the limit of
    /// the fade (drag it; right-click: its curve). With no fade, the bar only appears when hovering
    /// the upper corner, from where it is pulled.
    ///
    /// `hover`: hovered zone of this event; `spot`: `Some(true)` if the mouse is in its fade-in,
    /// `Some(false)` in its fade-out (right-click: curve).
    /// `names`: the transitions the fade-in and the fade-out play, from and to black.
    #[allow(clippy::too_many_arguments)]
    fn paint_fades(&self, painter: &egui::Painter, r: Rect, fin: Fade, fout: Fade, hover: Option<Zone>, spot: Option<bool>, names: [Option<&str>; 2]) {
        let top = r.top() + STRIP_H;
        let shade = Color32::from_black_alpha(120);
        let line = theme::faded(HANDLE, 0.8);
        let (x0, x1) = (r.left(), r.right());
        let xin = x0 + secs(fin.length) as f32 * self.px_per_sec;
        let xout = x1 - secs(fout.length) as f32 * self.px_per_sec;
        if fin.length > Time::ZERO {
            curve_shade(painter, x0, xin, top, r.bottom(), |u| fin.curve.shape_f32(u), shade, line);
        }
        if fout.length > Time::ZERO {
            curve_shade(painter, xout, x1, top, r.bottom(), |u| 1.0 - fout.curve.shape_f32(u), shade, line);
        }
        // A fade that plays a transition: its name, as on an overlap.
        for ((a, b), name) in [((x0, xin), names[0]), ((xout, x1), names[1])] {
            let Some(name) = name.filter(|_| b - a > 1.0) else { continue };
            painter.rect_filled(Rect::from_min_max(pos2(a, top), pos2(b, r.bottom())), 0.0, Color32::from_rgba_unmultiplied(255, 186, 50, 36));
            transition_name(painter, a, b, top, r.bottom(), name);
        }
        for (fade_in, x, length) in [(true, xin, fin.length), (false, xout, fout.length)] {
            let grabbed = hover == Some(if fade_in { Zone::FadeIn } else { Zone::FadeOut });
            let hot = grabbed || spot == Some(fade_in);
            // Too short to be seen, it only softens a cut: its handle waits for the mouse.
            if length > Time::ZERO && (hot || secs(length) as f32 * self.px_per_sec >= 2.0) {
                // Under the name at rest, over the whole height once it can be taken; a halo so
                // that it can be seen on all images, and a handle at its top.
                let y = if hot { r.y_range() } else { (top..=r.bottom()).into() };
                theme::vline(painter, x, y, if hot { 7.0 } else { 3.0 }, Color32::from_black_alpha(if hot { 120 } else { 90 }));
                theme::vline(painter, x, y, if hot { 3.0 } else { 1.0 }, if hot { HANDLE_HOT } else { HANDLE });
                let knob = Rect::from_center_size(pos2(x.round(), top + 4.0), vec2(8.0, 8.0));
                painter.rect(knob, 2.0, if hot { HANDLE_HOT } else { HANDLE }, Stroke::new(1.0, Color32::from_black_alpha(160)), StrokeKind::Outside);
            } else if grabbed {
                // Hovered corner: the bar about to be pulled.
                painter.vline(x.min(x1 - 1.5).max(x0 + 1.5), r.y_range(), Stroke::new(3.0, HANDLE_HOT));
            }
        }
    }

    /// The animations of event `e` at the bottom of its rectangle `r`: a teal band over its entrance
    /// and its exit (an arrow in, an arrow out; the inner end can be dragged), a wave all along for
    /// a loop.
    fn paint_motions(&self, painter: &egui::Painter, r: Rect, rt: &rveg_engine::Runtime, e: &VideoEvent, hover: Option<Zone>) {
        let all = motions(rt, &e.fx);
        if all.is_empty() || r.width() < 6.0 {
            return;
        }
        let (bottom, top) = (r.bottom() - 2.0, r.bottom() - 2.0 - MOTION_H);
        let p = painter.with_clip_rect(r.intersect(painter.clip_rect()));
        let length = secs(e.length) as f32 * self.px_per_sec;
        for (index, m) in all {
            let hot = matches!(hover, Some(Zone::Motion { index: i, .. }) if i == index);
            let color = if hot { MOTION_HOT } else { MOTION };
            match m {
                Motion::In(d) | Motion::Out(d) => {
                    let w = (d as f32 * self.px_per_sec).min(length);
                    let out = matches!(m, Motion::Out(_));
                    let band = if out { Rect::from_min_max(pos2(r.right() - w, top), pos2(r.right(), bottom)) } else { Rect::from_min_max(pos2(r.left(), top), pos2(r.left() + w, bottom)) };
                    p.rect_filled(band.expand(1.0), 2.0, Color32::from_black_alpha(120));
                    p.rect_filled(band, 2.0, color.gamma_multiply(if hot { 0.95 } else { 0.7 }));
                    // An arrow toward the picture (in) or away from it (out), and the handle.
                    let (tip, handle) = if out { (band.right() - 1.0, band.left()) } else { (band.right() - 1.0, band.right()) };
                    if w > 14.0 {
                        let (cy, s) = (band.center().y, MOTION_H / 2.0 + 1.0);
                        let tip = if out { tip } else { tip - 3.0 };
                        p.add(egui::Shape::convex_polygon(vec![pos2(tip, cy), pos2(tip - s * 1.4, cy - s), pos2(tip - s * 1.4, cy + s)], Color32::from_rgb(20, 40, 45), Stroke::NONE));
                    }
                    p.vline(handle, (top - 3.0)..=bottom, Stroke::new(if hot { 3.0 } else { 2.0 }, color));
                }
                Motion::Loop(c) => {
                    // A wave, a period per cycle (a line when too tight to see).
                    let period = (c as f32 * self.px_per_sec).max(1.0);
                    let cy = (top + bottom) / 2.0;
                    let x_end = r.right().min(painter.clip_rect().right());
                    let mut x = r.left().max(painter.clip_rect().left() - 4.0);
                    let mut points = Vec::new();
                    while x <= x_end {
                        let wave = if period >= 8.0 { ((x - r.left()) / period * std::f32::consts::TAU).sin() * 2.0 } else { 0.0 };
                        points.push(pos2(x, cy - wave));
                        x += 2.0;
                    }
                    p.add(egui::Shape::line(points.clone(), Stroke::new(3.5, Color32::from_black_alpha(120))));
                    p.add(egui::Shape::line(points, Stroke::new(1.6, color)));
                }
            }
        }
    }

    /// Over a crossfade that does not play, as one of its clips is off: it comes back with it.
    fn paint_asleep(&self, painter: &egui::Painter, lane_left: f32, (start, end): (Time, Time), y0: f32, y1: f32, asleep: bool) {
        if asleep {
            let r = Rect::from_min_max(pos2(self.x_of(lane_left, secs(start)), y0 + STRIP_H), pos2(self.x_of(lane_left, secs(end)), y1));
            painter.rect_filled(r, 0.0, theme::faded(theme::BG, 0.6));
        }
    }

    /// Overlap of two events: the two layers "merge". Amber veil and X-shaped curves (the outgoing
    /// layer fades out, the incoming one appears). Brighter on hover (right-click: curve) and when a
    /// transition dragged from the panel would land there (`drop`). For sound (`audio`), the output
    /// is the input curve reversed in time (reciprocal); for picture, the complement of the
    /// progress.
    #[allow(clippy::too_many_arguments)]
    fn paint_crossfade(&self, painter: &egui::Painter, lane_left: f32, (start, end): (Time, Time), y0: f32, y1: f32, (progress, audio): (&dyn Fn(f32) -> f32, bool), label: &str, hot: bool, drop: bool) {
        let (x0, x1) = (self.x_of(lane_left, secs(start)), self.x_of(lane_left, secs(end)));
        let clip = painter.clip_rect();
        if x1 < clip.left() - 8.0 || x0 > clip.right() + 8.0 {
            return;
        }
        // Under the names of the two clips.
        let top = y0 + STRIP_H;
        let area = Rect::from_min_max(pos2(x0, top), pos2(x1.max(x0 + 1.0), y1));
        let p = painter.with_clip_rect(area.intersect(clip));
        p.rect_filled(area, 0.0, Color32::from_rgba_unmultiplied(255, 186, 50, if drop { 120 } else if hot { 72 } else { 46 }));
        let line = if hot || drop { HANDLE_HOT } else { theme::faded(HANDLE, 0.85) };
        let outgoing = |u: f32| if audio { progress(1.0 - u) } else { 1.0 - progress(u) };
        curve_shade(&p, x0, x1, top, y1, outgoing, Color32::from_black_alpha(70), line);
        curve_shade(&p, x0, x1, top, y1, progress, Color32::TRANSPARENT, line);
        for x in [x0, x1] {
            theme::vline(&p, x, (top..=y1).into(), 1.0, theme::faded(HANDLE, 0.6));
        }
        if !label.is_empty() {
            transition_name(&p, x0, x1, top, y1, label);
        }
        if drop {
            painter.rect_stroke(area, 2.0, Stroke::new(2.0, HANDLE_HOT), StrokeKind::Inside);
        }
    }

    /// Velocity envelope of event `id`, over its pictures or its waveform.
    fn paint_velocity(&self, painter: &egui::Painter, row: &Row, id: Id, (x0, x1): (f32, f32), env: &Envelope<f64>) {
        let (top, bottom) = vel_band(row);
        let clip = painter.clip_rect();
        let (a, b) = (x0.max(clip.left()), x1.min(clip.right()));
        if b <= a {
            return;
        }
        let green = Color32::from_rgb(90, 235, 120);
        for (v, alpha) in [(1.0, 40), (0.0, 22)] {
            painter.hline(a..=b, vel_y(v, top, bottom), Stroke::new(1.0, Color32::from_white_alpha(alpha)));
        }
        // Every other pixel, and at each point: the line goes through them.
        let at_keys = env.keys().iter().map(|k| x0 + secs(k.time) as f32 * self.px_per_sec).filter(|x| *x > a && *x < b);
        let mut xs: Vec<f32> = (0..=((b - a) / 2.0) as usize).map(|i| a + 2.0 * i as f32).chain(at_keys).chain([b]).collect();
        xs.sort_by(f32::total_cmp);
        let pts: Vec<Pos2> = xs.into_iter().map(|x| pos2(x, vel_y(env.value_at(Time::from_seconds(((x - x0) / self.px_per_sec) as f64)), top, bottom))).collect();
        // Its shadow keeps it apart from a waveform.
        painter.add(egui::Shape::line(pts.clone(), Stroke::new(4.0, Color32::from_black_alpha(110))));
        // The part between two points that a right-click would change.
        let part = self.lit_speed.filter(|(lit, _)| *lit == id).and_then(|(_, i)| env.keys().get(i..i + 2));
        let lit = part.map(|k| [0, 1].map(|j| x0 + secs(k[j].time) as f32 * self.px_per_sec));
        painter.add(egui::Shape::line(pts.clone(), Stroke::new(1.5, green)));
        if let Some([from, to]) = lit {
            let pts: Vec<Pos2> = pts.into_iter().filter(|q| (from..=to).contains(&q.x)).collect();
            painter.add(egui::Shape::line(pts, Stroke::new(3.0, Color32::from_rgb(170, 255, 185))));
        }
        self.paint_velocity_points(painter, row, x0, env, Rect::from_x_y_ranges(x0 - 1.0..=x1 + 1.0, f32::NEG_INFINITY..=f32::INFINITY));
    }

    /// The points of a velocity envelope, those `within` a part of the timeline.
    fn paint_velocity_points(&self, painter: &egui::Painter, row: &Row, x0: f32, env: &Envelope<f64>, within: Rect) {
        let (top, bottom) = vel_band(row);
        for k in env.keys() {
            let at = pos2(x0 + secs(k.time) as f32 * self.px_per_sec, vel_y(k.value, top, bottom));
            if within.contains(at) {
                let r = Rect::from_center_size(at, vec2(7.0, 7.0));
                painter.rect_filled(r, 1.0, Color32::from_rgb(90, 235, 120));
                painter.rect_stroke(r, 1.0, Stroke::new(1.0, Color32::BLACK), StrokeKind::Outside);
            }
        }
    }

    fn scrollbar(&mut self, ui: &mut egui::Ui, st: &State, painter: &egui::Painter, bar: Rect) {
        let id = ui.scope_id().with("defilement");
        painter.rect_filled(bar, 0.0, theme::TABS_BG);
        painter.rect_filled(Rect::from_min_size(bar.min, vec2(bar.width(), 1.0)), 0.0, theme::BG);
        let visible = bar.width() as f64 / self.px_per_sec as f64;
        let total = (secs(st.doc.project.duration()) + visible * 0.5).max(self.scroll + visible).max(visible);
        let x0 = bar.left() + (self.scroll.max(0.0) / total) as f32 * bar.width();
        let w = ((visible / total) as f32 * bar.width()).max(20.0).min(bar.width());
        let thumb = Rect::from_min_size(pos2(x0.min(bar.right() - w), bar.center().y - SCROLLBAR_H / 2.0 + 2.0), vec2(w, SCROLLBAR_H - 4.0));
        let resp = ui.interact(bar, id, Sense::click_and_drag()).on_hover_text(tr!("Drag: scroll · double-click: whole project"));
        crate::grip::point(&resp);
        if resp.double_clicked() {
            self.zoom_to_fit(&st.doc.project);
        }
        painter.rect_filled(thumb, 4.0, if resp.hovered() || resp.dragged() { theme::DIM } else { theme::PRESSED });
        if resp.drag_started() {
            self.drag = Drag::ScrollBar { scroll0: self.scroll, x0: ui.input(|i| i.pointer.press_origin()).map_or(0.0, |p| p.x), secs_per_px: total / bar.width() as f64 };
        }
        if let (Drag::ScrollBar { scroll0, x0, secs_per_px }, Some(p)) = (&self.drag, resp.interact_pointer_pos()) {
            if resp.dragged() {
                self.scroll = scroll0 + (p.x - x0) as f64 * secs_per_px;
            }
        }
        if resp.drag_stopped() {
            self.drag = Drag::None;
        }
    }

    /// The bar at the right of the tracks: its thumb, beside them (`along`), shows which ones are in
    /// sight; `hidden`: how far they scroll.
    fn tracks_bar(&mut self, ui: &mut egui::Ui, painter: &egui::Painter, bar: Rect, along: egui::Rangef, hidden: f32) {
        painter.rect_filled(bar, 0.0, theme::TABS_BG);
        theme::vline(painter, bar.left(), bar.y_range(), 1.0, theme::BG);
        let along = along.shrink(2.0);
        let (top, height) = thumb(along.span(), self.view_h, hidden, self.scroll_y);
        let resp = ui.interact(bar, ui.scope_id().with("tracks bar"), Sense::click_and_drag()).on_hover_text(tr!("Drag: scroll the tracks (or Ctrl + wheel, or the wheel over their headers)"));
        let held = resp.is_pointer_button_down_on() && ui.input(|i| i.pointer.primary_down());
        if let Some(p) = resp.interact_pointer_pos().filter(|_| held) {
            let y = p.y - along.min;
            let grab = match self.drag {
                Drag::TracksBar { grab } => grab,
                // Beside the thumb: it comes under the mouse.
                _ if (top..=top + height).contains(&y) => y - top,
                _ => height / 2.0,
            };
            self.drag = Drag::TracksBar { grab };
            self.scroll_y = (hidden * (y - grab) / (along.span() - height).max(1.0)).clamp(0.0, hidden);
            ui.ctx().request_repaint();
        } else if matches!(self.drag, Drag::TracksBar { .. }) {
            self.drag = Drag::None;
        }
        let (top, height) = thumb(along.span(), self.view_h, hidden, self.scroll_y);
        let shape = Rect::from_min_size(pos2(bar.center().x - 4.5, along.min + top), vec2(10.0, height));
        painter.rect_filled(shape, 4.0, if resp.hovered() || held { theme::DIM } else { theme::PRESSED });
    }

    fn drop_payload(&mut self, st: &mut State, rows: &[Row], lane_left: f32, p: Pos2, snapping: bool, payload: &Payload) {
        let sound = matches!(payload, Payload::Media(list) if list.iter().all(|(_, piece)| !pieces::footprint(&st.doc.project, &st.rt, piece).1.video));
        let spot = self.spot_at(st, rows, lane_left, p, snapping && matches!(payload, Payload::Media(_)), sound);
        let t = spot.at;
        let row = rows.iter().find(|r| p.y >= r.top && p.y < r.top + r.height).copied();
        let hit = self.hit(&st.rt, &st.doc.project, rows, lane_left, p);
        match payload {
            Payload::Media(list) if st.not_ready(list.iter().map(|(_, piece)| piece.media)) => {}
            Payload::Media(list) => {
                let rt = st.rt.clone();
                let (mut created, mut t) = (Vec::new(), t);
                let ripple = st.ripple;
                st.doc.edit(if ripple.is_on() { n_("Insert media") } else { n_("Add media") }, |p| {
                    for (_, piece) in list {
                        let (ids, length) = pieces::insert(p, &rt, piece, t, (spot.video_track, spot.audio_track), ripple);
                        created.extend(ids);
                        t += length;
                    }
                });
                let status = if ripple.is_on() { tr!("Media inserted: what follows moved later by the same amount (ripple editing)") } else { tr!("Media added to the timeline") };
                st.status = crate::clip_sounds::with_note(st, status.to_owned(), &created);
                st.selection = created;
            }
            Payload::Sound(pick) => {
                let (at, _, track) = self.sound_spot(st, rows, lane_left, p, snapping);
                crate::sound_library::place(st, pick, at, track);
            }
            Payload::VideoFx(pick) => {
                use crate::fx_library::Target;
                match (hit, row) {
                    (Some(Hit { id: ev, kind: Kind::Video, .. }), _) => crate::fx_library::apply(st, &Target::Clips(vec![ev]), pick),
                    // A gradient, a grid… on an empty spot of a track: a clip of its own.
                    (None, Some(Row { kind: Kind::Video, track, .. })) if p.x >= lane_left && crate::fx_library::generates(st, pick) => crate::fx_library::generated_clip(st, pick, track, t),
                    (_, Some(Row { kind: Kind::Video, track, .. })) => {
                        let id = st.doc.project.video_tracks[track].id;
                        crate::fx_library::apply(st, &Target::Track(id), pick);
                        st.selected_track = Some((Kind::Video, track));
                        st.selection.clear();
                    }
                    _ => crate::fx_library::apply(st, &Target::Output, pick),
                }
            }
            Payload::AudioFx(pick) => {
                use crate::audio_library::{Target, apply};
                match (hit, row) {
                    (Some(Hit { id: ev, kind: Kind::Audio, .. }), _) => apply(st, &Target::Clips(vec![ev]), pick),
                    (_, Some(Row { kind: Kind::Audio, track, .. })) => {
                        let id = st.doc.project.audio_tracks[track].id;
                        apply(st, &Target::Track(id), pick);
                        st.selected_track = Some((Kind::Audio, track));
                        st.selection.clear();
                    }
                    _ => apply(st, &Target::Master, pick),
                }
            }
            Payload::Transition(pick) => {
                // On an overlap, the incoming event carries the transition; on a cut, the two
                // clips are first made to overlap (see `edit::overlap_cut`); on a free end, the
                // fade plays it.
                match self.fade_spot(&st.doc.project, rows, lane_left, p) {
                    Some(FadeSpot::Cross { outgoing, incoming, kind: Kind::Video, .. }) => crate::library::apply(st, &[edit::EditPoint::Overlap { outgoing, incoming }], pick),
                    Some(FadeSpot::Cross { kind: Kind::Audio, .. }) => st.status = tr!("Image transitions go on video tracks; audio keeps its crossfade").into(),
                    _ => match self.drop_point(st, rows, lane_left, p) {
                        Some((point, _)) => crate::library::apply(st, &[point], pick),
                        None => st.status = tr!("Drop the transition on a cut, an overlap or the free end of a video clip").into(),
                    },
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn interact(&mut self, ui: &mut egui::Ui, st: &mut State, resp: &egui::Response, rows: &[Row], lane_left: f32, region_bar: Rect, ruler: Rect, lanes: Rect, hover: Option<Hit>) {
        let rate = st.doc.project.settings.frame_rate;
        let modifiers = ui.input(|i| i.modifiers);
        let min_len = rate.frame_duration();
        let snapping = st.snapping != modifiers.shift;
        // The playhead under the mouse comes before the event beneath it (see `playhead_first`).
        let playhead_hover = matches!(self.drag, Drag::None) && resp.hover_pos().is_some_and(|p| self.on_playhead(st, lane_left, lanes, p, hover.map(|h| h.zone), modifiers));
        let hover = hover.filter(|_| !playhead_hover);
        self.lit_speed = None;
        self.tell_flag(ui, st, resp);

        // Region band: handles, interior.
        if let Some(p) = resp.hover_pos().filter(|p| region_bar.contains(*p)) {
            match (self.region_zone(lane_left, st.region, p.x), &self.drag) {
                (RegionZone::Edge(_), _) => ui.ctx().set_cursor_icon(CursorIcon::ResizeHorizontal),
                (RegionZone::Inside, Drag::None) => ui.ctx().set_cursor_icon(CursorIcon::Grab),
                _ => {}
            }
            // Over the green strip of the RAM preview: what it holds.
            let t = Time::from_seconds(self.t_of(lane_left, p.x));
            if let Some(ram) = st.ram.as_ref().filter(|r| p.y >= ram_strip(region_bar).min - 1.0 && r.spans.iter().any(|(a, b, _)| *a <= t && t < *b)) {
                resp.clone().on_hover_text_at_pointer(crate::app::about_ram(&ram.status));
            }
        }
        if matches!(self.drag, Drag::RegionMove { .. }) {
            ui.ctx().set_cursor_icon(CursorIcon::Grabbing);
        }

        // Mouse cursor according to the tool, the hovered zone and the held keys: an action other
        // than moving or trimming, or a tool other than Normal, shows its icon by the arrow.
        let grabbed = hover.filter(|h| match st.tool {
            Tool::Normal => true,
            Tool::Envelope => matches!(h.zone, Zone::EnvKey(..) | Zone::EnvLine(_) | Zone::VelKey(_) | Zone::VelLine | Zone::PanCropIcon | Zone::FxIcon | Zone::ColorIcon | Zone::Takes),
            Tool::Selection => matches!(h.zone, Zone::PanCropIcon | Zone::FxIcon | Zone::ColorIcon | Zone::Takes) || (h.zone.is_body() && st.selection.contains(&h.id)),
            Tool::Zoom => false,
        });
        let mut tool_cursor: Option<(Glyph, Option<Glyph>)> = None;
        let near_playhead = resp.hover_pos().is_some_and(|p| (p.x - self.x_of(lane_left, secs(st.cursor))).abs() <= CURSOR_GRAB);
        if grabbed.is_none() && matches!(self.drag, Drag::None) && resp.hover_pos().is_some_and(|p| self.over(lanes, p)) {
            tool_cursor = match st.tool {
                Tool::Normal => (st.mode != Mode::Normal && !near_playhead).then_some((Glyph::Arrow, Some(st.mode.glyph()))),
                Tool::Envelope => Some((Glyph::Arrow, Some(Glyph::Envelope))),
                Tool::Selection => Some((Glyph::Arrow, Some(Glyph::Selection))),
                Tool::Zoom => Some((if modifiers.alt { Glyph::ZoomOut } else { Glyph::ZoomIn }, None)),
            };
        }
        if let Some(h) = grabbed {
            match (volume_or_body(h.zone, st.tool, st.mode, modifiers), &self.drag) {
                (Zone::Left | Zone::Right, Drag::None) => match event_action(st.mode, h.zone, modifiers).cursor() {
                    Some(c) => tool_cursor = Some(c),
                    None => ui.ctx().set_cursor_icon(CursorIcon::ResizeHorizontal),
                },
                (Zone::Left | Zone::Right, _) => ui.ctx().set_cursor_icon(CursorIcon::ResizeHorizontal),
                (Zone::FadeIn | Zone::FadeOut, _) => ui.ctx().set_cursor_icon(CursorIcon::ResizeHorizontal),
                (Zone::Motion { index, .. }, drag) => {
                    ui.ctx().set_cursor_icon(CursorIcon::ResizeHorizontal);
                    // On hover, which animation and how long, at once.
                    if matches!(drag, Drag::None)
                        && let (Some(p), Some(e)) = (resp.hover_pos(), edit::video_event(&st.doc.project, h.id))
                        && let Some((name, d)) = motion_of(&st.rt, e, index)
                    {
                        let rate = st.doc.project.settings.frame_rate;
                        drag_tip(ui, p, tr!("{name}: {time} (drag to change its length)", name = name, time = rate.timecode(Time::from_seconds(d))), MOTION_HOT);
                    }
                }
                (Zone::Body, Drag::None) => match event_action(st.mode, Zone::Body, modifiers).cursor().filter(|_| st.tool == Tool::Normal) {
                    Some(c) => tool_cursor = Some(c),
                    None => ui.ctx().set_cursor_icon(CursorIcon::Grab),
                },
                (Zone::VelKey(i), drag) => {
                    ui.ctx().set_cursor_icon(CursorIcon::Crosshair);
                    // On hover, the point's speed, nothing else, and immediately: drawn as during a
                    // drag, without the delay of a tooltip.
                    let key = edit::velocity(&st.doc.project, h.id).and_then(|env| env.keys().get(i));
                    if let (Some(k), Drag::None, Some(p), false) = (key, drag, resp.hover_pos(), egui::Popup::is_any_open(ui.ctx())) {
                        drag_tip(ui, p, velocity_text(k.value), Color32::from_rgb(120, 255, 150));
                    }
                }
                (Zone::VelLine, Drag::None) => {
                    ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
                    if let (Some(p), Some(env), Some((start, ..)), false) = (resp.hover_pos(), edit::velocity(&st.doc.project, h.id), edit::span(&st.doc.project, h.id), egui::Popup::is_any_open(ui.ctx())) {
                        let local = Time::from_seconds(self.t_of(lane_left, p.x)) - start;
                        let part = part_at(env, local);
                        self.lit_speed = part.map(|i| (h.id, i));
                        let hint = if part.is_some() { tr!("Right-click: curve between these two points · double-click: add a point") } else { tr!("Double-click: add a point") };
                        resp.clone().on_hover_text_at_pointer(format!("{}\n{hint}", velocity_text(env.value_at(local))));
                    }
                }
                (Zone::EnvKey(env, i), Drag::None) => {
                    ui.ctx().set_cursor_icon(CursorIcon::Crosshair);
                    if let Some(k) = track_env(&st.doc.project, h.kind, h.id, env).and_then(|e| e.keys().get(i)) {
                        resp.clone().on_hover_text_at_pointer(format!("{} {} · {}\n{}", env.called(&st.doc.project), env.text(k.value), rate.timecode(k.time), tr!("Drag: move · right-click: curve, delete")));
                    }
                }
                (Zone::EnvLine(env), Drag::None) => {
                    ui.ctx().set_cursor_icon(CursorIcon::ResizeVertical);
                    let v = resp.hover_pos().and_then(|p| env_value(&st.doc.project, h.kind, h.id, env, Time::from_seconds(self.t_of(lane_left, p.x).max(0.0))));
                    if let Some(v) = v {
                        let several = env == TrackEnv::Clip && track_env(&st.doc.project, h.kind, h.id, env).is_some_and(|e| e.keys().len() > 1);
                        let how = if several { tr!("Drag: this part, up / down (Ctrl: all of it) · double-click: add point") } else { tr!("Drag: up / down · double-click: add point") };
                        resp.clone().on_hover_text_at_pointer(format!("{} {}\n{how}", env.called(&st.doc.project), env.text(v)));
                    }
                }
                (Zone::Transition | Zone::TransitionEnd { .. }, Drag::None) => {
                    ui.ctx().set_cursor_icon(if h.zone == Zone::Transition { CursorIcon::Grab } else { CursorIcon::ResizeHorizontal });
                    if let Some(o) = overlap_of(&st.doc.project, h.id).filter(|_| !egui::Popup::is_any_open(ui.ctx())) {
                        let name = transition_ui::name_of(&st.rt.registry, edit::video_event(&st.doc.project, h.id).and_then(|e| e.transition.as_ref()));
                        let what = if h.zone == Zone::Transition { tr!("Drag: move it along the cut · click: its settings · double-click: play it · right-click: more") } else { tr!("Drag: longer or shorter, around its middle") };
                        resp.clone().on_hover_text_at_pointer(format!("{name} · {}\n{what}", rate.timecode(o.length())));
                    }
                }
                (Zone::PanCropIcon | Zone::FxIcon | Zone::ColorIcon | Zone::Takes, Drag::None) => {
                    ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
                    let tip = match h.zone {
                        Zone::Takes => tr!("Takes of this clip: choose the one that plays"),
                        Zone::PanCropIcon => tr!("Event Pan/Crop"),
                        Zone::ColorIcon => tr!("Event color grading (Color panel)"),
                        _ => tr!("Event FX"),
                    };
                    resp.clone().on_hover_text_at_pointer(tip);
                }
                _ => {}
            }
        }
        let dragging = match &self.drag {
            Drag::Move { .. } => {
                ui.ctx().set_cursor_icon(CursorIcon::Grabbing);
                None
            }
            Drag::ClipVolume(_) => {
                ui.ctx().set_cursor_icon(CursorIcon::ResizeVertical);
                None
            }
            Drag::Trim { stretch: true, .. } => Action::Stretch.cursor(),
            Drag::Trim { ripple: Some(_), .. } => Action::RippleTrim.cursor(),
            Drag::Slip { .. } => Action::Slip.cursor(),
            Drag::SlipTrim { .. } => Action::SlipTrim.cursor(),
            Drag::Slide { .. } => Action::Slide.cursor(),
            Drag::Roll { .. } | Drag::TransitionMove { .. } => Action::Roll.cursor(),
            Drag::TransitionLength { .. } => {
                ui.ctx().set_cursor_icon(CursorIcon::ResizeHorizontal);
                None
            }
            Drag::Shuffle { .. } => Action::Shuffle.cursor(),
            Drag::SplitTrim { .. } => Action::SplitTrim.cursor(),
            Drag::Rect { sweep: Sweep::Zoom, .. } => Some((Glyph::ZoomIn, None)),
            Drag::Rect { sweep, .. } => Some((Glyph::Arrow, Some(sweep.glyph()))),
            _ => None,
        };
        if let Some((base, badge)) = dragging.or(tool_cursor) {
            tools::set_cursor(ui.ctx(), base, badge);
        }

        // The track clicked: a paste goes there.
        if (resp.clicked() || resp.secondary_clicked()) && st.tool != Tool::Zoom
            && let Some(p) = resp.interact_pointer_pos().filter(|p| lanes.contains(*p))
        {
            st.aimed = row_under(rows, p.y).map(|(kind, track)| Aimed { kind, track: track_id(&st.doc.project, kind, track), since_copy: true });
        }
        // Simple click.
        if resp.clicked() {
            if let Some(p) = resp.interact_pointer_pos() {
                if let Some(id) = self.flag_at(p) {
                    // The cursor goes to it, unless others are being chosen with it.
                    st.click_marker(id, modifiers);
                    let end = self.end_at(p).is_some();
                    if let Some(t) = st.doc.project.marker(id).map(|m| if end { m.end() } else { m.time }).filter(|_| !modifiers.any()) {
                        st.set_cursor(t);
                    }
                } else if ruler.contains(p) || region_bar.contains(p) {
                    st.set_cursor(snap_to_frame(Time::from_seconds(self.t_of(lane_left, p.x).max(0.0)), rate));
                } else if self.over(lanes, p) && st.tool == Tool::Zoom {
                    // Zoom tool: a click zooms in around it (Alt: out).
                    self.zoom(if modifiers.alt { 0.5 } else { 2.0 }, Some(self.t_of(lane_left, p.x)));
                } else if self.over(lanes, p) {
                    let mut icon = false;
                    let hit = self.hit(&st.rt, &st.doc.project, rows, lane_left, p);
                    let ctrl = modifiers.ctrl || modifiers.command;
                    // A click on the playhead (lit up) leaves it where it is, the event beneath
                    // still being selected; so does one on the edge it is on.
                    let edge = matches!(hit.map(|h| h.zone), Some(Zone::Left | Zone::Right | Zone::FadeIn | Zone::FadeOut)) && self.by_playhead(st, lane_left, lanes, p);
                    let on_playhead = edge || self.on_playhead(st, lane_left, lanes, p, hit.map(|h| h.zone), modifiers);
                    match hit {
                        // An event's icons: open its panel, without moving the cursor.
                        Some(h) if h.zone == Zone::Takes => {
                            st.selection = vec![h.id];
                            st.selected_track = None;
                            st.selected_media = None;
                            crate::takes_ui::toggle(st, h.id, Rect::from_center_size(p, vec2(16.0, STRIP_H * 2.0)));
                            icon = true;
                        }
                        Some(h) if matches!(h.zone, Zone::PanCropIcon | Zone::FxIcon | Zone::ColorIcon) => {
                            st.selection = vec![h.id];
                            st.selected_track = None;
                            st.selected_media = None;
                            if h.zone == Zone::PanCropIcon {
                                st.pancrop = Some(h.id);
                                st.show_tab(Tab::PanCrop);
                            } else if h.zone == Zone::ColorIcon {
                                st.color_target = None;
                                st.show_tab(Tab::Color);
                            } else {
                                st.fx_target = Some(if h.kind == Kind::Audio { FxTarget::AudioEvent(h.id) } else { FxTarget::Event(h.id) });
                                st.show_tab(Tab::Fx);
                            }
                            icon = true;
                        }
                        // Envelope tool: a click picks an envelope point (Ctrl: adds or removes
                        // it); the events stay as they are.
                        _ if st.tool == Tool::Envelope => {
                            if let Some(Hit { id, kind, zone: Zone::EnvKey(env, index) }) = hit {
                                let point = EnvPoint { kind, track: id, env, index };
                                match self.env_sel.iter().position(|q| *q == point) {
                                    Some(i) if ctrl => drop(self.env_sel.remove(i)),
                                    None if ctrl => self.env_sel.push(point),
                                    _ => self.env_sel = vec![point],
                                }
                                icon = true;
                            } else if !ctrl {
                                self.env_sel.clear();
                            }
                        }
                        // Track envelope: it is adjusted, the playhead does not move.
                        Some(h) if h.zone.is_track_env() => icon = true,
                        // Split trim mode: a click splits the event at the mouse, or at the playhead
                        // when it is on it.
                        Some(h) if st.tool == Tool::Normal && h.zone.is_body() && h.zone != Zone::VelLine && !ctrl && !modifiers.shift && event_action(st.mode, Zone::Body, modifiers) == Action::SplitTrim => {
                            let pace = Pace::edge(&st.doc.project, &[h.id], Time::ZERO, edit::Ripple::Off, Time::ZERO);
                            let at = if on_playhead { st.cursor } else { pace.land(&st.doc.project.settings, Time::ZERO, Time::from_seconds(self.t_of(lane_left, p.x).max(0.0)), false) };
                            st.doc.edit(n_("Split"), |pr| {
                                edit::split(pr, h.id, at);
                            });
                            st.selection = vec![h.id];
                            st.selected_track = None;
                        }
                        // The handle of a transition: picked, alone or with others (Ctrl).
                        Some(Hit { id, zone: Zone::Transition | Zone::TransitionEnd { .. }, .. }) => {
                            let mut ids = if ctrl { std::mem::take(&mut st.transitions.ids) } else { Vec::new() };
                            match ids.iter().position(|i| *i == id) {
                                Some(i) => drop(ids.remove(i)),
                                None => ids.push(id),
                            }
                            st.pick_transitions(ids);
                        }
                        Some(h) => {
                            if modifiers.ctrl {
                                if let Some(i) = st.selection.iter().position(|s| *s == h.id) {
                                    st.selection.remove(i);
                                } else {
                                    st.selection.push(h.id);
                                }
                            } else if modifiers.shift && !st.selection.is_empty() {
                                // Shift + click: everything that starts between the starting event
                                // and this one, on the tracks that separate them.
                                let anchor = *st.selection.last().expect("selection");
                                st.selection = range_selection(&st.doc.project, anchor, h.id);
                            } else {
                                st.selection = vec![h.id];
                            }
                            st.selected_track = None;
                            st.selected_media = None;
                        }
                        // A bus: chosen, as with its header.
                        None if self.buses.holds(p) => self.buses.row_at(p.y).into_iter().for_each(|r| buses::choose(st, r.id)),
                        None => {
                            st.selection.clear();
                            st.transitions.ids.clear();
                            (st.selected_track, st.selected_bus, st.selected_master) = (None, None, false);
                        }
                    }
                    // As in Vegas, a click in the timeline also places the cursor.
                    if !icon && !on_playhead {
                        st.set_cursor(snap_to_frame(Time::from_seconds(self.t_of(lane_left, p.x).max(0.0)), rate));
                    }
                }
            }
        }
        if let Some(id) = resp.interact_pointer_pos().filter(|_| resp.double_clicked() && !modifiers.any()).and_then(|p| self.flag_at(p)) {
            st.name_marker(id, crate::markers_ui::Place::Ruler);
        } else if resp.double_clicked() && resp.interact_pointer_pos().is_some_and(|p| region_bar.contains(p)) {
            if st.region.take().is_some() {
                st.status = tr!("Render region removed").into();
            }
        } else if let Some(h) = resp.interact_pointer_pos().filter(|p| resp.double_clicked() && !self.buses.holds(*p)).and_then(|p| self.heads.iter().find(|h| p.y >= h.top && p.y < h.top + tracks::HEAD_H).copied()) {
            self.answer(st, tracks::Asked::Close(vec![h.folder], !h.closed));
        } else if resp.double_clicked() && st.tool != Tool::Zoom {
            let pointer = resp.interact_pointer_pos();
            match pointer.and_then(|p| self.hit(&st.rt, &st.doc.project, rows, lane_left, p)) {
                // A velocity point goes back to normal speed.
                Some(Hit { id, zone: Zone::VelKey(i), .. }) => {
                    st.doc.edit(n_("Velocity"), |p| {
                        if let Some(Some(env)) = edit::velocity_mut(p, id)
                            && let Some(t) = env.keys().get(i).map(|k| k.time)
                        {
                            edit::move_speed_point(env, i, t, 1.0);
                        }
                    });
                }
                Some(Hit { id, zone: Zone::VelLine, .. }) => {
                    let t = st.cursor;
                    st.doc.edit(n_("Velocity point"), |p| {
                        if let (Some((a, b, _)), Some(Some(env))) = (edit::span(p, id), edit::velocity_mut(p, id)) {
                            edit::add_speed_point(env, (t - a).max(Time::ZERO).min(b - a));
                        }
                    });
                }
                // New point on a track envelope (to the nearest frame, for a picture), without changing
                // the sound.
                Some(Hit { id, kind, zone: Zone::EnvLine(env) }) => {
                    let t = Time::from_seconds(pointer.map_or(0.0, |p| self.t_of(lane_left, p.x)).max(0.0));
                    let t = env_pace(kind, rate).0.land(&st.doc.project.settings, Time::ZERO, t, false);
                    let t = (t - env_origin(&st.doc.project, env, id)).max(Time::ZERO);
                    st.doc.edit(n_("Envelope point"), |p| {
                        if let Some(e) = track_env_mut(p, kind, id, env) {
                            edit::add_key_keeping_value(e, t);
                        }
                    });
                }
                Some(Hit { id, zone: Zone::Transition | Zone::TransitionEnd { .. }, .. }) => {
                    if let Some(o) = overlap_of(&st.doc.project, id) {
                        transition_ui::play(st, o.start, o.end);
                    }
                }
                // The clip of a timeline opens it.
                Some(Hit { id, zone: Zone::Body | Zone::Left | Zone::Right, .. }) if crate::timelines_ui::timeline_of(&st.doc.project, id).is_some() => {
                    if let Some(media) = crate::timelines_ui::timeline_of(&st.doc.project, id) {
                        crate::timelines_ui::open(st, media);
                    }
                }
                // Like Vegas: the render region takes the clip's extent, the playhead goes to its
                // start (Space plays it to its end).
                Some(Hit { id, zone: Zone::Body | Zone::Left | Zone::Right, .. }) => {
                    if let Some((a, b, _)) = edit::span(&st.doc.project, id).filter(|(a, b, _)| a < b) {
                        st.region = Some((a, b));
                        st.use_region();
                        st.region_of_clip = Some(id);
                        if !st.selection.contains(&id) {
                            st.selection = vec![id];
                        }
                        st.status = tr!("Render region on the clip: {start} → {end} ({length})  ·  Space: play it  ·  {key}: RAM preview", key = keys::said(Cmd::RamPreview), start = rate.timecode(a), end = rate.timecode(b), length = rate.timecode(b - a));
                    }
                }
                _ => {}
            }
        }
        // Zoom tool: a right-click in the tracks zooms out, without a menu. Nor does the right-click
        // that changed what a rectangle covers open one.
        if !matches!(self.drag, Drag::Rect { .. }) && !resp.secondary_clicked() && !ui.input(|i| i.pointer.secondary_down()) {
            self.menu_blocked = false;
        }
        let zoom_out = st.tool == Tool::Zoom && resp.secondary_clicked() && resp.interact_pointer_pos().is_some_and(|p| self.over(lanes, p));
        if let Some(p) = resp.interact_pointer_pos().filter(|_| zoom_out) {
            self.zoom(0.5, Some(self.t_of(lane_left, p.x)));
        }
        let blocked = resp.secondary_clicked() && std::mem::take(&mut self.menu_blocked);
        let menu = !zoom_out && !blocked;
        if resp.secondary_clicked() && menu {
            self.context_region = resp.interact_pointer_pos().is_some_and(|p| region_bar.contains(p));
            let flag = resp.interact_pointer_pos().and_then(|p| self.flag_at(p));
            if let Some(id) = flag.filter(|id| !st.markers.chosen.contains(id)) {
                st.click_marker(id, egui::Modifiers::NONE);
            }
            self.context_ruler = resp.interact_pointer_pos().filter(|p| ruler.contains(*p)).map(|_| flag.is_some());
            let hit = resp.interact_pointer_pos().filter(|_| !self.context_region && self.context_ruler.is_none()).and_then(|p| self.hit(&st.rt, &st.doc.project, rows, lane_left, p));
            self.context_key = hit.and_then(|h| if let Zone::VelKey(i) = h.zone { Some((h.id, i)) } else { None });
            if let Some((id, i)) = self.context_key {
                // "Speed" field of the menu: the point's value, fully selected.
                let v = edit::velocity(&st.doc.project, id).and_then(|env| env.keys().get(i)).map_or(1.0, |k| k.value);
                self.vel_entry = (velocity_number(v), false);
            }
            let t = Time::from_seconds(resp.interact_pointer_pos().map_or(0.0, |p| self.t_of(lane_left, p.x)).max(0.0));
            self.context_time = t;
            self.context_speed = hit.filter(|h| h.zone == Zone::VelLine).and_then(|h| Some((h.id, t - edit::span(&st.doc.project, h.id)?.0)));
            self.context_env = hit.and_then(|h| match h.zone {
                Zone::EnvKey(env, i) => Some(EnvContext { kind: h.kind, track: h.id, env, key: Some(i), t }),
                // The line of a clip's volume, away from its points: the menu of the clip, where its
                // volume is too.
                Zone::EnvLine(TrackEnv::Clip) if track_env(&st.doc.project, h.kind, h.id, TrackEnv::Clip).is_none_or(|e| part_at(e, t - env_origin(&st.doc.project, TrackEnv::Clip, h.id)).is_none()) => None,
                Zone::EnvLine(env) => Some(EnvContext { kind: h.kind, track: h.id, env, key: None, t }),
                _ => None,
            });
            let hit = hit.filter(|_| self.context_env.is_none());
            // Mouse in a fade or an overlap: the transition's menu (its curve).
            self.context_fade = resp
                .interact_pointer_pos()
                .filter(|p| self.context_key.is_none() && self.context_env.is_none() && self.context_speed.is_none() && !self.context_region && lanes.contains(*p))
                .and_then(|p| self.fade_spot(&st.doc.project, rows, lane_left, p));
            // Its handle goes beyond a short overlap.
            if let Some(o) = hit.filter(|h| matches!(h.zone, Zone::Transition | Zone::TransitionEnd { .. })).and_then(|h| overlap_of(&st.doc.project, h.id)) {
                self.context_fade = Some(FadeSpot::Cross { outgoing: o.outgoing, incoming: o.incoming, kind: Kind::Video, length: o.length() });
            }
            self.context = hit.map(|h| h.id);
            self.buses.menu = resp.interact_pointer_pos().filter(|p| self.context_env.is_none() && self.buses.holds(*p)).and_then(|p| self.buses.row_at(p.y)).map(|r| r.id);
            if let Some(FadeSpot::Cross { incoming, kind: Kind::Video, .. }) = self.context_fade {
                // The menu is about the transition, and those picked with it.
                if !st.transitions.ids.contains(&incoming) {
                    st.pick_transitions(vec![incoming]);
                }
            } else if let Some(id) = self.context {
                if !st.selection.contains(&id) {
                    st.selection = vec![id];
                }
            }
        }
        let (context, context_key) = (self.context, self.context_key);
        let (context_region, context_fade, context_env, context_speed) = (self.context_region, self.context_fade, self.context_env, self.context_speed);
        let (context_ruler, context_time) = (self.context_ruler, self.context_time);
        let open = if !menu {
            Some(egui::SetOpenCommand::Bool(false))
        } else if resp.secondary_clicked() {
            Some(egui::SetOpenCommand::Bool(true))
        } else if resp.clicked() {
            Some(egui::SetOpenCommand::Bool(false))
        } else {
            None
        };
        let shown = egui::Popup::context_menu(resp).open_memory(open).show(|ui| match (context, context_key, context_fade) {
            _ if context_region => region_menu(ui, st),
            _ if context_ruler == Some(true) => crate::markers_ui::menu(ui, st, crate::markers_ui::Place::Ruler),
            _ if context_ruler == Some(false) => flags::ruler_menu(ui, st, context_time),
            _ if context_env.is_some() => env_menu(ui, st, context_env.expect("envelope")),
            _ if self.buses.menu.is_some() => self.bus_menu(ui, st, self.buses.menu.expect("a bus")),
            _ if context_speed.is_some() => velocity_line_menu(ui, st, context_speed.expect("velocity line")),
            (_, Some((id, index)), _) => velocity_key_menu(ui, st, id, index, &mut self.vel_entry),
            (_, None, Some(spot)) => fade_menu(ui, st, spot),
            (Some(id), None, None) => event_menu(ui, st, id),
            (None, None, None) => {
                let paste = egui::Button::new(icons::with(icons::PASTE, tr!("Paste here"))).shortcut_text(keys::key_of(Cmd::Paste));
                if st.clips_copied && ui.add(paste).clicked() {
                    st.set_cursor(snap_to_frame(self.context_time, rate));
                    st.asked = Some(Cmd::Paste);
                    ui.close();
                }
                if ui.button(tr!("Add video track")).clicked() {
                    self.add_track(st, Kind::Video);
                    ui.close();
                }
                if ui.button(tr!("Add audio track")).clicked() {
                    self.add_track(st, Kind::Audio);
                    ui.close();
                }
            }
        });
        if let (Some(_), Some((id, t)), false) = (shown, context_speed, context_region || context_env.is_some()) {
            self.lit_speed = edit::velocity(&st.doc.project, id).and_then(|env| part_at(env, t)).map(|i| (id, i));
        }

        crate::takes_ui::popup(ui, st, &mut self.thumbs);

        // What is pressed says how soon it follows the mouse.
        if resp.is_pointer_button_down_on() && ui.input(|i| i.pointer.primary_pressed()) {
            // The markers are no longer what is in hand.
            if resp.interact_pointer_pos().is_some_and(|p| lanes.contains(p)) {
                st.markers.chosen.clear();
            }
            let taken = resp.interact_pointer_pos().and_then(|p| self.taken_by(st, rows, lane_left, (ruler, region_bar, lanes), p, modifiers));
            match taken {
                Some(Taken::Point) => crate::grip::point(resp),
                Some(Taken::Body) => crate::grip::body(resp),
                None => {}
            }
        }

        // Start of a drag: where it starts, the magnets have all their strength.
        self.pull = vec2(SNAP_PX, f32::INFINITY);
        if resp.drag_started_by(egui::PointerButton::Middle) {
            self.drag = Drag::Pan { scroll0: (self.scroll, self.scroll_y), from: resp.interact_pointer_pos().unwrap_or_default() };
        } else if resp.drag_started_by(egui::PointerButton::Primary) {
            let origin = ui.input(|i| i.pointer.press_origin()).or(resp.interact_pointer_pos());
            if let Some(p) = origin {
                st.doc.checkpoint(n_("Change"));
                let t = self.t_of(lane_left, p.x);
                self.taken = (t, p.y);
                let mut at = None;
                if let Some(id) = self.flag_at(p) {
                    if !st.markers.chosen.contains(&id) {
                        st.click_marker(id, egui::Modifiers { ctrl: modifiers.ctrl, ..Default::default() });
                    }
                    let edge = self.edge_taken(&st.doc.project, id, p, modifiers.alt);
                    at = st.doc.project.marker(id).map(|m| if edge == Some(markers::Edge::End) { m.end() } else { m.time });
                    self.drag = match edge {
                        Some(edge) => Drag::MarkerEnd { id, edge },
                        None => Drag::Markers { ids: st.markers.chosen.clone(), anchor: id },
                    };
                } else if region_bar.contains(p) {
                    self.drag = match (self.region_zone(lane_left, st.region, p.x), st.region) {
                        (RegionZone::Edge(fixed), Some((a, b))) => {
                            at = Some(if fixed == a { b } else { a });
                            Drag::Region { anchor: fixed }
                        }
                        (RegionZone::Inside, Some((a, b))) => Drag::RegionMove { a0: a, b0: b, t0: t },
                        _ => Drag::Region { anchor: self.region_time(st, t, snapping) },
                    };
                } else if ruler.contains(p) {
                    self.drag = Drag::Scrub;
                } else if self.over(lanes, p) && st.tool != Tool::Normal {
                    self.drag = if modifiers.shift && (modifiers.ctrl || modifiers.command) {
                        Drag::Region { anchor: self.region_time(st, t, st.snapping) }
                    } else {
                        self.tool_drag(st, rows, lane_left, p, modifiers)
                    };
                } else if self.on_playhead(st, lane_left, lanes, p, self.hit(&st.rt, &st.doc.project, rows, lane_left, p).map(|h| h.zone), modifiers) {
                    // The playhead, grabbed anywhere along it, over an event too.
                    at = Some(st.cursor);
                    self.drag = Drag::Scrub;
                } else if let Some(h) = self.hit(&st.rt, &st.doc.project, rows, lane_left, p).filter(|h| h.zone.is_track_env()) {
                    // Track envelope: the event selection does not change.
                    self.drag = match h.zone {
                        Zone::EnvKey(env, index) => Drag::EnvKey { kind: h.kind, track: h.id, env, index },
                        Zone::EnvLine(env) => Drag::EnvLine { kind: h.kind, track: h.id, env, t0: t, y0: p.y },
                        _ => Drag::None,
                    };
                } else if self.over(lanes, p) && modifiers.shift && (modifiers.ctrl || modifiers.command) {
                    // Ctrl + Shift + drag, even on an event: region (time selection).
                    self.drag = Drag::Region { anchor: self.region_time(st, t, st.snapping) };
                } else if let Some((h, overlap)) = self
                    .hit(&st.rt, &st.doc.project, rows, lane_left, p)
                    .filter(|h| matches!(h.zone, Zone::Transition | Zone::TransitionEnd { .. }))
                    .and_then(|h| Some((h, overlap_of(&st.doc.project, h.id)?)))
                {
                    // The handle of a transition: those picked with it get the same length.
                    if !st.transitions.ids.contains(&h.id) {
                        st.pick_transitions(vec![h.id]);
                    }
                    self.drag = match h.zone {
                        Zone::TransitionEnd { left } => Drag::TransitionLength { all: st.picked_transitions(), grabbed: overlap, left },
                        _ => Drag::TransitionMove { overlap, t0: t },
                    };
                } else if let Some(h) = self.hit(&st.rt, &st.doc.project, rows, lane_left, p) {
                    if !st.selection.contains(&h.id) {
                        if !modifiers.ctrl {
                            st.selection.clear();
                        }
                        st.selection.push(h.id);
                    }
                    st.selected_track = None;
                    let (id, left) = (h.id, h.zone == Zone::Left);
                    self.drag = match volume_or_body(h.zone, st.tool, st.mode, modifiers) {
                        Zone::VelKey(index) => Drag::VelKey { id, index },
                        Zone::EnvKey(env, index) => Drag::EnvKey { kind: h.kind, track: id, env, index },
                        Zone::EnvLine(_) => Drag::ClipVolume(volume::Held { id, ids: st.selection.clone(), t0: t, y0: p.y, whole: modifiers.ctrl || modifiers.command }),
                        Zone::Body | Zone::VelLine | Zone::PanCropIcon | Zone::FxIcon | Zone::ColorIcon | Zone::Takes => match event_action(st.mode, Zone::Body, modifiers) {
                            Action::Slip => Drag::Slip { id, t0: t },
                            // On a crossfade, sliding moves the crossfade: its cut rolls.
                            Action::Slide => match self.fade_spot(&st.doc.project, rows, lane_left, p) {
                                Some(FadeSpot::Cross { incoming, .. }) => Drag::Roll { id: incoming, left: true, t0: t },
                                _ => Drag::Slide { id, t0: t },
                            },
                            Action::Shuffle => Drag::Shuffle { ids: st.selection.clone(), anchor: id, t0: t },
                            Action::SplitTrim => {
                                let pace = Pace::edge(&st.doc.project, &[id], Time::ZERO, edit::Ripple::Off, Time::ZERO);
                                let at = self.drag_time(&st.doc.project, st.cursor, (pace, Time::ZERO), t, snapping, &edit::with_group(&st.doc.project, id));
                                Drag::SplitTrim { id, at }
                            }
                            _ => Drag::Move { ids: st.selection.clone(), anchor: id, t0: t, from: row_under(rows, p.y) },
                        },
                        Zone::Left | Zone::Right => match event_action(st.mode, h.zone, modifiers) {
                            Action::Stretch => Drag::Trim { id, left, stretch: true, ripple: None },
                            // Shuffle mode: the edges always ripple, like the moves.
                            Action::RippleTrim => Drag::Trim { id, left, stretch: false, ripple: Some(if st.ripple.is_on() { st.ripple } else { edit::Ripple::Tracks }) },
                            Action::SlipTrim => Drag::SlipTrim { id, left },
                            Action::Roll => Drag::Roll { id, left, t0: t },
                            _ => Drag::Trim { id, left, stretch: false, ripple: None },
                        },
                        Zone::FadeIn => Drag::Fade { id: h.id, fade_in: true },
                        Zone::FadeOut => Drag::Fade { id: h.id, fade_in: false },
                        Zone::Motion { index, out } => Drag::Motion { id: h.id, index, out },
                        Zone::Transition | Zone::TransitionEnd { .. } => Drag::None,
                    };
                } else if self.over(lanes, p) {
                    // In the empty space of the tracks: draw the render region (like Vegas's time
                    // selection).
                    self.drag = Drag::Region { anchor: self.region_time(st, t, snapping) };
                }
                self.apart = at.or_else(|| self.held_at(st)).map_or(0.0, |x| secs(x) - t);
            }
        }
        self.pull = vec2(crate::grip::pull(ui.ctx(), SNAP_PX).x, crate::grip::pull(ui.ctx(), f32::INFINITY).y);

        // Auto-scroll: while dragging (playhead, region, event, edge, fade) near an edge of the
        // tracks or beyond, the timeline scrolls, faster the farther the mouse goes. What is held
        // follows, since everything is recomputed from the mouse.
        let follows = matches!(
            self.drag,
            Drag::Scrub
                | Drag::Region { .. }
                | Drag::RegionMove { .. }
                | Drag::Move { .. }
                | Drag::Trim { .. }
                | Drag::Fade { .. }
                | Drag::Motion { .. }
                | Drag::VelKey { .. }
                | Drag::EnvKey { .. }
                | Drag::EnvKeys { .. }
                | Drag::SlipTrim { .. }
                | Drag::Slide { .. }
                | Drag::Roll { .. }
                | Drag::Shuffle { .. }
                | Drag::SplitTrim { .. }
                | Drag::TransitionMove { .. }
                | Drag::TransitionLength { .. }
                | Drag::Markers { .. }
                | Drag::MarkerEnd { .. }
        );
        if let Some(p) = resp.interact_pointer_pos().filter(|_| follows && resp.dragged()) {
            self.autoscroll(ui, lanes, p);
            if matches!(self.drag, Drag::Move { .. }) {
                self.autoscroll_tracks(ui, lanes, p);
            }
        }
        // Rectangle (Selection, Envelope and Zoom tools): followed with the pointer itself, since
        // the right-click that changes what it covers ends egui's drag.
        if matches!(self.drag, Drag::Rect { .. }) {
            self.sweep(ui, st, rows, lane_left, lanes);
        }

        // During the drag: restart from the starting state at every frame (no drift).
        if let Some(p) = resp.interact_pointer_pos().filter(|_| resp.dragged()) {
            let t_ptr = self.t_of(lane_left, p.x);
            // Where what is held goes; nowhere along time while the mouse has not left its column.
            let (t_held, still) = (t_ptr + self.apart, t_ptr == self.taken.0);
            let down = p.y - self.taken.1;
            let moved = if let Drag::Move { anchor, .. } = &self.drag { edit::audio_event(st.doc.baseline(), *anchor).cloned() } else { None };
            let strike = moved.and_then(|e| self.strike_of(st, &e));
            match &self.drag {
                Drag::Region { anchor } => {
                    let (anchor, t) = (*anchor, if still { Time::from_seconds(t_held) } else { self.region_time(st, t_held, snapping) });
                    st.region = Some((anchor.min(t), anchor.max(t))).filter(|(a, b)| b > a);
                }
                Drag::RegionMove { a0, b0, t0 } => {
                    let len = *b0 - *a0;
                    let mut a = secs(*a0) + (t_ptr - t0);
                    if snapping {
                        let pts = Self::snap_points(&st.doc.project, st.cursor, &[]);
                        if let Some(sn) = self.snap(a, &pts) {
                            a = sn;
                        } else if let Some(sn) = self.snap(a + secs(len), &pts) {
                            a = sn - secs(len);
                        }
                    }
                    let a = if still { *a0 } else { snap_to_frame(Time::from_seconds(a.max(0.0)), rate) };
                    st.region = Some((a, a + len));
                }
                Drag::Scrub => st.set_cursor(snap_to_frame(Time::from_seconds(t_held.max(0.0)), rate)),
                Drag::Markers { ids, anchor } => {
                    let Some((project, tip)) = self.move_markers(st, ids, *anchor, t_held, still, snapping) else { return };
                    drag_tip(ui, p, tip, TEXT);
                    st.set_live_project(project);
                }
                Drag::MarkerEnd { id, edge } => {
                    let Some((project, tip)) = self.pull_marker(st, *id, *edge, t_held, still, snapping) else { return };
                    drag_tip(ui, p, tip, TEXT);
                    st.set_live_project(project);
                }
                Drag::Pan { scroll0, from } => {
                    self.scroll = scroll0.0 - (p.x - from.x) as f64 / self.px_per_sec as f64;
                    self.scroll_y = scroll0.1 - (p.y - from.y);
                    ui.ctx().set_cursor_icon(CursorIcon::Grabbing);
                }
                Drag::Move { ids, anchor, t0, from } => {
                    let base = st.doc.baseline().clone();
                    // The tracks as they were: those the move makes do not count.
                    let (before, _, end) = self.layout(&base, lanes.top());
                    let count = |kind| if kind == Kind::Video { base.video_tracks.len() } else { base.audio_tracks.len() };
                    let by = from.and_then(|(kind, track)| Some(aimed_track(&before, (end, count(kind)), kind, p.y)? - track as i64)).unwrap_or(0);
                    let made = from.is_some_and(|(kind, track)| {
                        let n = if kind == Kind::Video { base.video_tracks.len() } else { base.audio_tracks.len() };
                        !(0..n as i64).contains(&(track as i64 + by))
                    });
                    // On another track, the clip holds on to the moment it was at.
                    let held = by != 0 && !modifiers.shift && ((t_ptr - t0) * self.px_per_sec as f64).abs() <= HOLD_PX;
                    let moving: Vec<Id> = ids.iter().flat_map(|id| edit::with_group(&base, *id)).collect();
                    let Some((s0, e0, _)) = edit::span(&base, *anchor) else { return };
                    let mut start = secs(s0) + (t_ptr - t0);
                    // A sound effect first by the moment it strikes, which then falls exactly on
                    // the cut or the beat.
                    let mut exact = (held || still).then_some(s0);
                    let mut joined = false;
                    if snapping && exact.is_none() {
                        let pts = Self::snap_points(&base, st.cursor, &moving);
                        let len = secs(e0) - secs(s0);
                        if let Some((at, k)) = strike.filter(|_| moving.iter().all(|id| edit::audio_event(&base, *id).is_some())).and_then(|k| self.snap(start + secs(k), &Self::strike_points(&base, st.cursor, &moving)).map(|at| (Time::from_seconds(at), k))).filter(|(at, k)| at >= k) {
                            exact = Some(at - k);
                        } else if let Some(sn) = self.snap(start, &pts) {
                            (start, joined) = (sn, true);
                        } else if let Some(sn) = self.snap(start + len, &pts) {
                            (start, joined) = (sn - len, true);
                        }
                    }
                    let pace = Pace::moving(&base, ids, *anchor, if by != 0 { edit::Ripple::Off } else { st.ripple });
                    let start = exact.unwrap_or_else(|| pace.land(&base.settings, s0, Time::from_seconds(start.max(0.0)), joined));
                    let mut project = base;
                    // When rippling, what follows goes along with the move (not on a track change).
                    edit::move_ripple(&mut project, ids, start - s0, if by != 0 { edit::Ripple::Off } else { st.ripple });
                    if let Some((kind, _)) = from.filter(|_| by != 0) {
                        let old = edit::locate(st.doc.baseline(), *anchor).filter(|l| l.kind == kind).and_then(|l| rows.iter().find(|r| r.id == track_id(st.doc.baseline(), l.kind, l.track)));
                        self.paint_old_place(&ui.painter().with_clip_rect(lanes), old, (self.x_of(lane_left, secs(s0)), self.x_of(lane_left, secs(e0))), p.y, held);
                        let name = |n: usize| if kind == Kind::Video { tr!("Video {n}", n = n) } else { tr!("Audio {n}", n = n) };
                        edit::move_tracks(&mut project, ids, kind, by, &name);
                        let moved = edit::span(&project, *anchor).map_or(Time::ZERO, |s| s.0 - s0);
                        let when = if held { tr!("Same moment: {time}", time = rate.timecode(s0)) } else { tr!("Moved by {time}", time = signed(rate, pace, moved)) };
                        let what = if made { format!("{}  ·  {when}", tr!("New track")) } else { when };
                        drag_tip(ui, p, what, if held { HANDLE_HOT } else { TEXT });
                    } else if pace.is_free() && !still {
                        // No frame to count: how far the sound went.
                        let moved = edit::span(&project, *anchor).map_or(Time::ZERO, |s| s.0 - s0);
                        drag_tip(ui, p, tr!("Moved by {time}", time = signed(rate, pace, moved)), TEXT);
                    }
                    st.set_live_project(project);
                }
                Drag::Trim { id, left, stretch, ripple } => {
                    let base = st.doc.baseline().clone();
                    let Some((s0, e0, _)) = edit::span(&base, *id) else { return };
                    let mode = ripple.unwrap_or(st.ripple);
                    let edge = if *left { s0 } else { e0 };
                    let pace = Pace::edge(&base, &[*id], edge, mode, e0);
                    let t = self.edge_time(&base, st.cursor, (pace, edge), t_ptr, snapping, &edit::with_group(&base, *id));
                    let min_len = pace.least(&base.settings);
                    let mut project = base;
                    match (*left, *stretch) {
                        (true, false) => edit::trim_start_ripple(&mut project, *id, t, min_len, mode),
                        (true, true) => edit::stretch_start_ripple(&mut project, *id, t, min_len, mode),
                        (false, stretch) => edit::trim_end_ripple(&mut project, *id, t, min_len, stretch, mode),
                    }
                    st.follow_edges(&mut project);
                    if let Some(r) = edit::rate_of(&project, *id).filter(|_| *stretch) {
                        drag_tip(ui, p, tr!("Playback rate {value}%", value = format!("{:.1}", r * 100.0)), HANDLE_HOT);
                    }
                    st.set_live_project(project);
                }
                Drag::Slip { id, t0 } => {
                    let mut project = st.doc.baseline().clone();
                    let pace = Pace::edge(&project, &[*id], Time::ZERO, edit::Ripple::Off, Time::ZERO);
                    let by = pace.land(&project.settings, Time::ZERO, Time::from_seconds(t_ptr - t0), false);
                    let d = edit::slip(&mut project, &st.rt, *id, by);
                    drag_tip(ui, p, tr!("Slip {time}", time = signed(rate, pace, d)), HANDLE_HOT);
                    st.set_live_project(project);
                }
                Drag::SlipTrim { id, left } => {
                    let base = st.doc.baseline().clone();
                    let Some((s0, e0, _)) = edit::span(&base, *id) else { return };
                    let edge = if *left { s0 } else { e0 };
                    let pace = Pace::edge(&base, &[*id], edge, edit::Ripple::Off, e0);
                    let t = self.edge_time(&base, st.cursor, (pace, edge), t_ptr, snapping, &edit::with_group(&base, *id));
                    let min_len = pace.least(&base.settings);
                    let mut project = base;
                    let d = edit::slip_trim(&mut project, &st.rt, *id, *left, t, min_len);
                    st.follow_edges(&mut project);
                    drag_tip(ui, p, tr!("Slip trim {time}", time = signed(rate, pace, d)), HANDLE_HOT);
                    st.set_live_project(project);
                }
                Drag::Slide { id, t0 } => {
                    let base = st.doc.baseline().clone();
                    let Some((s0, e0, _)) = edit::span(&base, *id) else { return };
                    let mut start = secs(s0) + (t_ptr - t0);
                    let mut joined = false;
                    if snapping {
                        // Its start or its end on a snap point; the cuts that move with it are not ones.
                        let mut moving = edit::with_group(&base, *id);
                        moving.extend([true, false].into_iter().filter_map(|left| edit::neighbor(&base, *id, left)));
                        let pts = Self::snap_points(&base, st.cursor, &moving);
                        let len = secs(e0) - secs(s0);
                        if let Some(sn) = self.snap(start, &pts) {
                            (start, joined) = (sn, true);
                        } else if let Some(sn) = self.snap(start + len, &pts) {
                            (start, joined) = (sn - len, true);
                        }
                    }
                    let pace = Pace::edge(&base, &[*id], Time::ZERO, edit::Ripple::Off, e0);
                    let by = pace.land(&base.settings, s0, Time::from_seconds(start), joined) - s0;
                    let min_len = pace.least(&base.settings);
                    let mut project = base;
                    let d = edit::slide(&mut project, &st.rt, *id, by, min_len);
                    st.follow_edges(&mut project);
                    drag_tip(ui, p, tr!("Slide {time}", time = signed(rate, pace, d)), HANDLE_HOT);
                    st.set_live_project(project);
                }
                Drag::Roll { id, left, t0 } => {
                    let base = st.doc.baseline().clone();
                    let Some((s0, e0, _)) = edit::span(&base, *id) else { return };
                    let edge = if *left { s0 } else { e0 };
                    let mut at = secs(edge) + (t_ptr - t0);
                    let mut joined = false;
                    let mut moving = edit::with_group(&base, *id);
                    if let Some(n) = edit::neighbor(&base, *id, *left) {
                        moving.extend(edit::with_group(&base, n));
                    }
                    if snapping && let Some(sn) = self.snap(at, &Self::snap_points(&base, st.cursor, &moving)) {
                        (at, joined) = (sn, true);
                    }
                    let pace = Pace::edge(&base, &moving, edge, edit::Ripple::Off, e0);
                    let by = pace.land(&base.settings, edge, Time::from_seconds(at), joined) - edge;
                    let min_len = pace.least(&base.settings);
                    let mut project = base;
                    let d = edit::roll(&mut project, *id, *left, by, min_len);
                    st.follow_edges(&mut project);
                    drag_tip(ui, p, tr!("Rolling edit {time}", time = signed(rate, pace, d)), HANDLE_HOT);
                    st.set_live_project(project);
                }
                Drag::TransitionMove { overlap, t0 } => {
                    let mut project = st.doc.baseline().clone();
                    let mut by = t_ptr - t0;
                    if snapping {
                        // Its middle, where the pictures change, or one of its edges.
                        let clips: Vec<Id> = [overlap.outgoing, overlap.incoming].iter().flat_map(|id| edit::with_group(&project, *id)).collect();
                        let points = Self::snap_points(&project, st.cursor, &clips);
                        let (a, b) = (secs(overlap.start), secs(overlap.end));
                        let shift = [(a + b) / 2.0, a, b].iter().filter_map(|x| self.snap(x + by, &points).map(|sn| sn - x - by)).min_by(|x, y| x.abs().total_cmp(&y.abs()));
                        by += shift.unwrap_or(0.0);
                    }
                    let asked = frames(by, rate);
                    let d = transitions::move_overlap(&mut project, &st.rt, overlap, asked, min_len);
                    st.follow_edges(&mut project);
                    transition_tip(ui, p, signed(rate, Pace::Frames(Time::ZERO), d), (asked - d).0.abs() >= min_len.0);
                    st.set_live_project(project);
                }
                Drag::TransitionLength { all, grabbed, left } => {
                    let mut project = st.doc.baseline().clone();
                    let clips: Vec<Id> = all.iter().flat_map(|o| [o.outgoing, o.incoming]).flat_map(|id| edit::with_group(&project, id)).collect();
                    let edge = self.edge_time(&project, st.cursor, (Pace::Frames(Time::ZERO), Time::ZERO), t_ptr, snapping, &clips);
                    let half = if *left { grabbed.middle(min_len) - edge } else { edge - grabbed.middle(min_len) };
                    let asked = Time((half.0 * 2).max(min_len.0));
                    for o in all {
                        edit::resize_overlap(&mut project, &st.rt, o.outgoing, o.incoming, asked, min_len);
                    }
                    let made = overlap_of(&project, grabbed.incoming).map_or(Time::ZERO, |o| o.length());
                    transition_tip(ui, p, rate.timecode(made), (asked - made).0.abs() >= min_len.0);
                    st.set_live_project(project);
                }
                Drag::Shuffle { ids, anchor, t0 } => {
                    let mut project = st.doc.baseline().clone();
                    let Some((s0, ..)) = edit::span(&project, *anchor) else { return };
                    let start = Time::from_seconds((secs(s0) + t_ptr - t0).max(0.0));
                    if let Some(at) = edit::shuffle(&mut project, ids, *anchor, start) {
                        // Where the clips went in, on the grabbed one's track.
                        let row = edit::locate(&project, *anchor).and_then(|l| rows.iter().find(|r| r.kind == l.kind && r.track == l.track));
                        if let Some(row) = row {
                            let x = self.x_of(lane_left, secs(at));
                            ui.painter().with_clip_rect(lanes).vline(x, row.top..=row.top + row.height, Stroke::new(3.0, HANDLE_HOT));
                        }
                        drag_tip(ui, p, tr!("Shuffle: goes in at {time}", time = rate.timecode(at)), HANDLE_HOT);
                    }
                    st.set_live_project(project);
                }
                Drag::SplitTrim { id, at } => {
                    let base = st.doc.baseline().clone();
                    let Some((s0, e0, _)) = edit::span(&base, *id) else { return };
                    let pace = Pace::edge(&base, &[*id], Time::ZERO, st.ripple, *at);
                    let to = self.drag_time(&base, st.cursor, (pace, *at), t_ptr, snapping, &edit::with_group(&base, *id));
                    let removed = if to > *at { to.min(e0) - *at } else { *at - to.max(s0) };
                    let min_len = pace.least(&base.settings);
                    let mut project = base;
                    edit::split_trim(&mut project, *id, *at, to, min_len, st.ripple);
                    drag_tip(ui, p, tr!("Split trim: removes {length}", length = paced_text(rate, pace, removed)), HANDLE_HOT);
                    st.set_live_project(project);
                }
                Drag::EnvKeys { t0, y0 } => {
                    let base = st.doc.baseline().clone();
                    let mut project = base.clone();
                    let groups = env_groups(&self.env_sel);
                    let pace = if groups.iter().all(|g| g.0 == Kind::Audio) { Pace::Free } else { Pace::Frames(Time::ZERO) };
                    // One shift for all the points: the largest that every envelope allows.
                    let mut dt = pace.land(&base.settings, Time::ZERO, Time::from_seconds(t_ptr - t0), false);
                    for (kind, track, env, indices) in &groups {
                        if let Some(e) = track_env(&base, *kind, *track, *env) {
                            dt = edit::move_keys(&mut e.clone(), indices, dt, |v| v, env_pace(*kind, rate).1);
                        }
                    }
                    for (kind, track, env, indices) in &groups {
                        let (Some(row), env) = (self.env_row(&base, rows, *env, *track), *env) else { continue };
                        let (top, bottom) = env_band(&row);
                        let (df, near) = ((p.y - y0) / (bottom - top), self.pull.y / (bottom - top));
                        if let Some(e) = track_env_mut(&mut project, *kind, *track, env) {
                            edit::move_keys(e, indices, dt, |v| env.moved(v, df, near), env_pace(*kind, rate).1);
                        }
                    }
                    drag_tip(ui, p, trn!("{n} point: {time}", "{n} points: {time}", self.env_sel.len(), time = signed(rate, pace, dt)), HANDLE_HOT);
                    st.set_live_project(project);
                }
                Drag::Fade { id, fade_in } => {
                    let mut project = st.doc.baseline().clone();
                    let t = Time::from_seconds(t_held);
                    let (id, fade_in) = (*id, *fade_in);
                    let settings = project.settings.clone();
                    if let Some((start, end, _)) = edit::span(&project, id) {
                        let audio = edit::audio_event(&project, id).is_some();
                        if let Some(fade) = fade_mut(&mut project, id, fade_in) {
                            // A fade pulled from a bare edge takes the default curve, like Vegas.
                            fade.curve = fade.curve_or_default(audio, fade_in);
                            let l = if fade_in { t - start } else { end - t };
                            let pace = if audio { Pace::Free } else { Pace::Frames(Time::ZERO) };
                            if !still {
                                fade.length = pace.land(&settings, Time::ZERO, l.max(Time::ZERO).min(end - start), false);
                            }
                            let tip = format!("{} {}", if fade_in { tr!("Fade-in") } else { tr!("Fade-out") }, paced_text(rate, pace, fade.length));
                            drag_tip(ui, p, tip, HANDLE_HOT);
                        }
                    }
                    st.set_live_project(project);
                }
                Drag::Motion { id, index, out } => {
                    let (id, index, out) = (*id, *index, *out);
                    let mut project = st.doc.baseline().clone();
                    let t = Time::from_seconds(t_held);
                    if let Some(e) = edit::video_event_mut(&mut project, id).filter(|_| !still) {
                        let l = if out { e.end() - t } else { t - e.start };
                        let d = snap_to_frame(l.max(Time::from_seconds(0.05)).min(e.length.min(Time::from_seconds(10.0))), rate);
                        if let Some(fx) = e.fx.get_mut(index) {
                            fx.params.insert("duration".to_owned(), rveg_core::ParamValue::from(secs(d) as f32));
                        }
                        if let Some((name, _)) = motion_of(&st.rt, e, index) {
                            drag_tip(ui, p, format!("{name} {}", rate.timecode(d)), MOTION_HOT);
                        }
                    }
                    st.set_live_project(project);
                }
                Drag::VelKey { id, index } => {
                    let (id, index) = (*id, *index);
                    let mut project = st.doc.baseline().clone();
                    let row = edit::locate(&project, id).and_then(|l| rows.iter().find(|r| r.kind == l.kind && r.track == l.track).copied());
                    // The beats of the sound itself move with its speed: nothing to hold on to.
                    let itself: &[Id] = if edit::audio_event(&project, id).is_some() { &[id] } else { &[] };
                    let snapped = if snapping { self.snap(t_held, &Self::snap_points(&project, st.cursor, itself)) } else { None };
                    let key = edit::velocity(&project, id).and_then(|env| env.keys().get(index)).map(|k| (k.time, k.value));
                    if let (Some(row), Some((start, end, _)), Some((time, value))) = (row, edit::span(&project, id), key) {
                        // On a beat, exactly there: a speed does not need a whole frame.
                        let pace = if itself.is_empty() { Pace::Frames(Time::ZERO) } else { Pace::Free };
                        let to = Time::from_seconds(snapped.unwrap_or(t_held)) - start;
                        let at = if still { time } else if snapped.is_some() { to } else { pace.land(&project.settings, Time::ZERO, to, false) };
                        let local = at.max(Time::ZERO).min(end - start);
                        let v = vel_moved(value, down, vel_band(&row), self.pull.y);
                        if let Some(Some(env)) = edit::velocity_mut(&mut project, id)
                            && index < env.keys().len()
                        {
                            edit::move_speed_point(env, index, local, v);
                        }
                        let source = rate.timecode(Time::from_seconds(edit::source_at(&project, id, local).unwrap_or(0.0).max(0.0)));
                        let tip = tr!("Velocity {value}%  ·  {time}  ·  source {source}", value = format!("{:.0}", v * 100.0), time = rate.timecode(local), source = source);
                        drag_tip(ui, p, tip, Color32::from_rgb(120, 255, 150));
                    }
                    st.set_live_project(project);
                }
                Drag::EnvKey { kind, track, env, index } => {
                    let (kind, track, env, index) = (*kind, *track, *env, *index);
                    let base = st.doc.baseline().clone();
                    let mut project = base.clone();
                    let (row, origin) = (self.env_row(&base, rows, env, track), env_origin(&base, env, track));
                    // The points of a clip stay on it.
                    let end = if env == TrackEnv::Clip { edit::audio_event(&base, track).map(|e| e.length) } else { None };
                    if let (Some(row), Some(e)) = (row, track_env_mut(&mut project, kind, track, env)) {
                        let (top, bottom) = env_band(&row);
                        let keys = e.keys();
                        if index < keys.len() {
                            // The point stays between its neighbors; the first stays at the start
                            // if it is there.
                            let (pace, least) = env_pace(kind, rate);
                            let lo = if index == 0 { Time::ZERO } else { keys[index - 1].time + least };
                            let hi = keys.get(index + 1).map(|k| k.time - least);
                            let to = self.edge_time(&base, st.cursor, (pace, Time::ZERO), t_ptr, snapping, &[]);
                            let mut t = (to - origin).max(lo).max(Time::ZERO);
                            if let Some(hi) = hi.into_iter().chain(end).min() {
                                t = t.min(hi.max(lo));
                            }
                            if index == 0 && keys[0].time == Time::ZERO {
                                t = Time::ZERO;
                            }
                            let v = env.moved(keys[index].value, down / (bottom - top), self.pull.y / (bottom - top));
                            e.move_key(index, t, v);
                            drag_tip(ui, p, format!("{} {}  ·  {}", env.called(&base), env.text(v), paced_text(rate, pace, t)), env.color());
                        }
                    }
                    st.set_live_project(project);
                }
                Drag::ClipVolume(held) => {
                    if let Some((project, v)) = self.volume_dragged(st.doc.baseline(), rows, held, p.y, modifiers.shift) {
                        drag_tip(ui, p, format!("{} {}", TrackEnv::Clip.name(), TrackEnv::Clip.text(v)), volume::COLOR);
                        st.set_live_project(project);
                    }
                }
                Drag::EnvLine { kind, track, env, t0, y0 } => {
                    let (kind, track, env, t0, y0) = (*kind, *track, *env, *t0, *y0);
                    let base = st.doc.baseline().clone();
                    let mut project = base.clone();
                    let row = self.env_row(&base, rows, env, track);
                    if let (Some(row), Some(e)) = (row, track_env_mut(&mut project, kind, track, env)) {
                        let (top, bottom) = env_band(&row);
                        // The two points that frame the grabbed segment rise or fall
                        // together (before the first or after the last: that point alone).
                        let t0 = Time::from_seconds(t0.max(0.0));
                        let keys = e.keys();
                        let i = keys.partition_point(|k| k.time <= t0).saturating_sub(1);
                        let moved: Vec<usize> = if keys[i].time > t0 || i + 1 >= keys.len() { vec![i] } else { vec![i, i + 1] };
                        let (dy, near) = ((p.y - y0) / (bottom - top), self.pull.y / (bottom - top));
                        let mut shown = None;
                        for j in moved {
                            let (kt, kv) = (e.keys()[j].time, e.keys()[j].value);
                            let v = env.moved(kv, dy, near);
                            e.move_key(j, kt, v);
                            shown.get_or_insert(v);
                        }
                        if let Some(v) = shown {
                            drag_tip(ui, p, format!("{} {}", env.called(&base), env.text(v)), env.color());
                        }
                    }
                    st.set_live_project(project);
                }
                Drag::None | Drag::ScrollBar { .. } | Drag::TracksBar { .. } | Drag::Rect { .. } => {}
            }
        }
        // Escape gives up; it also lets go of what is held: before that is taken for a release.
        if ui.input(|i| i.key_pressed(egui::Key::Escape)) && !matches!(self.drag, Drag::None | Drag::Rect { .. }) {
            st.doc.revert_live();
            self.drag = Drag::None;
        }
        if resp.drag_stopped() && !matches!(self.drag, Drag::Rect { .. }) {
            if let (Drag::Region { .. } | Drag::RegionMove { .. }, Some((a, b))) = (&self.drag, st.region) {
                // The playhead goes to the start of the region: Space plays it to its end.
                st.use_region();
                st.status = tr!("Render region: {start} → {end} ({length})  ·  Space: play it  ·  double-click in the top band to remove it", start = rate.timecode(a), end = rate.timecode(b), length = rate.timecode(b - a));
            }
            let label = match &self.drag {
                Drag::Move { .. } if st.ripple.is_on() => n_("Ripple move"),
                Drag::Move { .. } => n_("Move"),
                Drag::Trim { stretch: true, .. } => n_("Change playback rate"),
                Drag::Trim { ripple: Some(_), .. } => n_("Ripple trim"),
                Drag::Trim { .. } if st.ripple.is_on() => n_("Ripple trim"),
                Drag::Trim { .. } => n_("Trim"),
                Drag::Slip { .. } => n_("Slip"),
                Drag::SlipTrim { .. } => n_("Slip trim"),
                Drag::Slide { .. } => n_("Slide event"),
                Drag::Roll { .. } => n_("Rolling edit"),
                Drag::Shuffle { .. } => n_("Shuffle"),
                Drag::SplitTrim { .. } => n_("Split trim"),
                Drag::EnvKeys { .. } => n_("Move envelope points"),
                Drag::Fade { .. } => n_("Fade"),
                Drag::TransitionMove { .. } => n_("Move transition"),
                Drag::TransitionLength { .. } => n_("Transition duration"),
                Drag::Motion { .. } => n_("Animation length"),
                Drag::VelKey { .. } => n_("Velocity"),
                Drag::EnvKey { env, .. } | Drag::EnvLine { env, .. } => env.undo_label(),
                Drag::ClipVolume(_) => TrackEnv::Clip.undo_label(),
                Drag::Markers { .. } => n_("Move marker"),
                Drag::MarkerEnd { .. } => n_("Length of a marker"),
                _ => "",
            };
            if !label.is_empty() {
                st.doc.checkpoint(label);
            }
            self.drag = Drag::None;
        }
        st.edges = if resp.dragged() { self.held_edges(st) } else { Vec::new() };
    }
}

// ---- Edit tools -------------------------------------------------------------------------------

impl Timeline {
    /// The ends of clips that the gesture in progress changes, for the preview.
    fn held_edges(&self, st: &State) -> Vec<Held> {
        let p = &st.doc.project;
        match &self.drag {
            Drag::Trim { id, left, .. } => vec![Held { id: *id, first: *left }],
            // The picture the marker is put on.
            Drag::Markers { anchor, .. } => vec![Held { id: *anchor, first: true }],
            Drag::MarkerEnd { id, edge } => vec![Held { id: *id, first: *edge == markers::Edge::Start }],
            // Both change, or one moves and the other shows another moment of the media.
            Drag::Slip { id, .. } | Drag::SlipTrim { id, .. } | Drag::Slide { id, .. } => edge_view::both_ends(*id),
            Drag::Roll { id, left, .. } => edge_view::cut(p, *id, *left),
            // What is left on each side of what goes away.
            Drag::SplitTrim { id, at } => {
                let base = st.doc.baseline();
                let Some(loc) = edit::locate(base, *id) else { return Vec::new() };
                let new = |e: Id| edit::span(base, e).is_none();
                let piece = match loc.kind {
                    Kind::Video => p.video_tracks[loc.track].events.iter().map(|e| e.id).find(|e| new(*e)),
                    Kind::Audio => p.audio_tracks[loc.track].events.iter().map(|e| e.id).find(|e| new(*e)),
                };
                let before = edit::span(p, *id).is_some_and(|(_, end, _)| end <= *at).then_some(Held { id: *id, first: false });
                before.into_iter().chain(piece.map(|id| Held { id, first: true })).collect()
            }
            _ => Vec::new(),
        }
    }

    /// Where what the gesture that starts takes is, if it has a place of its own.
    fn held_at(&self, st: &State) -> Option<Time> {
        let p = &st.doc.project;
        match &self.drag {
            Drag::Trim { id, left, .. } | Drag::SlipTrim { id, left } => edit::span(p, *id).map(|(a, b, _)| if *left { a } else { b }),
            Drag::TransitionLength { grabbed, left, .. } => Some(if *left { grabbed.start } else { grabbed.end }),
            Drag::VelKey { id, index } => Some(edit::span(p, *id)?.0 + edit::velocity(p, *id)?.keys().get(*index)?.time),
            Drag::EnvKey { kind, track, env, index } => Some(env_origin(p, *env, *track) + track_env(p, *kind, *track, *env)?.keys().get(*index)?.time),
            Drag::Fade { id, fade_in } => {
                let (a, b, _) = edit::span(p, *id)?;
                let length = match (edit::video_event(p, *id), edit::audio_event(p, *id)) {
                    (Some(e), _) => if *fade_in { e.fade_in.length } else { e.fade_out.length },
                    (_, Some(e)) => if *fade_in { e.fade_in.length } else { e.fade_out.length },
                    _ => return None,
                };
                Some(if *fade_in { a + length } else { b - length })
            }
            Drag::Motion { id, index, out } => {
                let e = edit::video_event(p, *id)?;
                let length = Time::from_seconds(motion_of(&st.rt, e, *index)?.1);
                Some(if *out { e.end() - length } else { e.start + length })
            }
            _ => None,
        }
    }

    /// How soon what is at `p` follows the mouse once pressed; `None`: a press there draws
    /// something, or moves nothing.
    fn taken_by(&self, st: &State, rows: &[Row], lane_left: f32, (ruler, region_bar, lanes): (Rect, Rect, Rect), p: Pos2, m: egui::Modifiers) -> Option<Taken> {
        if region_bar.contains(p) {
            return match self.region_zone(lane_left, st.region, p.x) {
                RegionZone::Edge(_) => Some(Taken::Point),
                RegionZone::Inside => Some(Taken::Body),
                RegionZone::Outside => None,
            };
        }
        if ruler.contains(p) {
            return Some(Taken::Point);
        }
        if !self.over(lanes, p) {
            return None;
        }
        let hit = self.hit(&st.rt, &st.doc.project, rows, lane_left, p);
        if self.on_playhead(st, lane_left, lanes, p, hit.map(|h| h.zone), m) {
            return Some(Taken::Point);
        }
        let h = hit?;
        let finely = matches!(h.zone, Zone::VelKey(_) | Zone::EnvKey(..) | Zone::EnvLine(_));
        let taken = match st.tool {
            Tool::Normal if h.zone.is_track_env() => true,
            Tool::Normal => !(m.shift && (m.ctrl || m.command)),
            Tool::Envelope => finely,
            Tool::Selection => h.zone.is_body() && st.selection.contains(&h.id),
            _ => false,
        };
        // A click on the volume line of a clip is a click on the clip.
        let body = h.zone.is_body() || h.zone == Zone::EnvLine(TrackEnv::Clip);
        taken.then_some(if body { Taken::Body } else { Taken::Point })
    }

    /// Where an edge or a point taken with the mouse, now at time `t` (s), goes: as far from it as it
    /// was, on a snap point or at its pace; where it was while the mouse has not left its column.
    fn edge_time(&self, project: &Project, cursor: Time, pace: (Pace, Time), t: f64, snapping: bool, exclude: &[Id]) -> Time {
        if t == self.taken.0 { Time::from_seconds(t + self.apart) } else { self.drag_time(project, cursor, pace, t + self.apart, snapping, exclude) }
    }

    /// Mouse time `t` (s) for an edge or a cut: on a snap point if snapping (`exclude`: the events
    /// that move), then on a frame, or right there for a sound: what is moved goes at this pace from
    /// this place.
    fn drag_time(&self, project: &Project, cursor: Time, (pace, from): (Pace, Time), t: f64, snapping: bool, exclude: &[Id]) -> Time {
        let t = t.max(0.0);
        let snapped = if snapping { self.snap(t, &Self::snap_points(project, cursor, exclude)) } else { None };
        pace.land(&project.settings, from, Time::from_seconds(snapped.unwrap_or(t)), snapped.is_some())
    }

    /// While dragging near an edge of the tracks or beyond, the timeline scrolls, faster the
    /// farther the mouse goes.
    fn autoscroll(&mut self, ui: &egui::Ui, lanes: Rect, p: Pos2) {
        let (left, right) = (lanes.left() + AUTOSCROLL_ZONE, lanes.right() - AUTOSCROLL_ZONE);
        let d = if p.x < left { p.x - left } else if p.x > right { p.x - right } else { 0.0 };
        if d < 0.0 && self.scroll > 0.0 || d > 0.0 {
            let speed = (d * 12.0 + d * d.abs() * 0.1).clamp(-12000.0, 12000.0);
            let dt = ui.input(|i| i.stable_dt).clamp(0.001, 0.05);
            self.scroll = (self.scroll + (speed * dt / self.px_per_sec) as f64).max(0.0);
            ui.ctx().request_repaint();
        }
    }

    /// The same up and down, past the edges of the tracks: a clip reaches those out of sight, and the
    /// room below the last one.
    fn autoscroll_tracks(&mut self, ui: &egui::Ui, lanes: Rect, p: Pos2) {
        let d = if p.y > lanes.bottom() - 4.0 { p.y - lanes.bottom() + 4.0 } else { (p.y - lanes.top()).min(0.0) };
        if d > 0.0 || d < 0.0 && self.scroll_y > 0.0 {
            let dt = ui.input(|i| i.stable_dt).clamp(0.001, 0.05);
            // Its end is set when the tracks are laid out.
            self.scroll_y = (self.scroll_y + (d.signum() * 120.0 + d * 14.0).clamp(-1600.0, 1600.0) * dt).max(0.0);
            ui.ctx().request_repaint();
        }
    }

    /// Where a clip that changes track was: its outline on its track (`row`), between `x0` and `x1`,
    /// and its two edges down to the mouse (`y`), lit up while it holds on to that moment.
    fn paint_old_place(&self, painter: &egui::Painter, row: Option<&Row>, (x0, x1): (f32, f32), y: f32, held: bool) {
        let color = if held { HANDLE_HOT } else { theme::faded(HANDLE, 0.6) };
        let clip = painter.clip_rect();
        let (top, bottom) = row.map_or((y, y), |r| (r.top + 2.0, r.top + r.height - 3.0));
        for x in [x0, x1].into_iter().filter(|x| clip.x_range().contains(*x)) {
            painter.vline(x, top.min(y - 12.0)..=bottom.max(y + 12.0), Stroke::new(if held { 2.0 } else { 1.0 }, color));
        }
        if row.is_some() {
            let (a, b) = (x0.max(clip.left() - 4.0), x1.min(clip.right() + 4.0));
            let place = Rect::from_min_max(pos2(a, top), pos2(b.max(a), bottom));
            painter.rect_filled(place, 3.0, color.gamma_multiply(0.10));
            let corners = [place.left_top(), place.right_top(), place.right_bottom(), place.left_bottom(), place.left_top()];
            painter.extend(egui::Shape::dashed_line(&corners, Stroke::new(1.0, color), 5.0, 4.0));
        }
    }

    /// Start of a drag in the tracks with the Envelope, Selection or Zoom tool.
    fn tool_drag(&mut self, st: &State, rows: &[Row], lane_left: f32, p: Pos2, modifiers: egui::Modifiers) -> Drag {
        let t = self.t_of(lane_left, p.x);
        let ctrl = modifiers.ctrl || modifiers.command;
        let rect = |this: &Self, sweep| Drag::Rect { sweep, axis: Axis::Both, t0: t, y0: p.y + this.scroll_y, add: ctrl, events: st.selection.clone(), points: this.env_sel.clone() };
        let hit = self.hit(&st.rt, &st.doc.project, rows, lane_left, p);
        match (st.tool, hit) {
            // Envelope tool: a point drags the selected points along (Ctrl: adds it to them).
            (Tool::Envelope, Some(Hit { id, kind, zone: Zone::EnvKey(env, index) })) => {
                let point = EnvPoint { kind, track: id, env, index };
                if !self.env_sel.contains(&point) {
                    if !ctrl {
                        self.env_sel.clear();
                    }
                    self.env_sel.push(point);
                }
                Drag::EnvKeys { t0: t, y0: p.y }
            }
            (Tool::Envelope, Some(Hit { id, zone: Zone::EnvLine(TrackEnv::Clip), .. })) => Drag::ClipVolume(volume::Held { id, ids: vec![id], t0: t, y0: p.y, whole: ctrl }),
            (Tool::Envelope, Some(Hit { id, kind, zone: Zone::EnvLine(env) })) => Drag::EnvLine { kind, track: id, env, t0: t, y0: p.y },
            (Tool::Envelope, Some(Hit { id, zone: Zone::VelKey(index), .. })) => Drag::VelKey { id, index },
            (Tool::Envelope, _) => rect(self, Sweep::Envelope),
            // Selection tool: what is selected moves, without going back to the Normal tool.
            (Tool::Selection, Some(h)) if h.zone.is_body() && st.selection.contains(&h.id) => Drag::Move { ids: st.selection.clone(), anchor: h.id, t0: t, from: row_under(rows, p.y) },
            (Tool::Selection, _) => rect(self, Sweep::Select),
            _ => rect(self, Sweep::Zoom),
        }
    }

    /// A rectangle being drawn: a right-click changes what it covers, it follows the mouse, and
    /// acts when the button is released (Escape: cancelled).
    fn sweep(&mut self, ui: &egui::Ui, st: &mut State, rows: &[Row], lane_left: f32, lanes: Rect) {
        let (pos, down, right, escape) = ui.input(|i| (i.pointer.latest_pos(), i.pointer.primary_down(), i.pointer.button_pressed(egui::PointerButton::Secondary), i.key_pressed(egui::Key::Escape)));
        let Drag::Rect { sweep, axis, t0, y0, add, events, points } = &mut self.drag else { return };
        if right {
            *axis = axis.next();
            self.menu_blocked = true;
        }
        let (sweep, axis, t0, y0, add) = (*sweep, *axis, *t0, *y0, *add);
        if escape {
            st.selection = std::mem::take(events);
            self.env_sel = std::mem::take(points);
            self.drag = Drag::None;
            return;
        }
        let (events, points) = (events.clone(), points.clone());
        let Some(p) = pos else { return };
        self.autoscroll(ui, lanes, p);
        // From the buses, which stay where they are, the tracks have no reason to move.
        if axis != Axis::Time && y0 - self.scroll_y < lanes.bottom() {
            self.autoscroll_tracks(ui, lanes, p);
        }
        // What it covers: a time range (s) and a height on the screen.
        let t1 = self.t_of(lane_left, p.x);
        let (ta, tb) = if axis == Axis::Tracks { (f64::NEG_INFINITY, f64::INFINITY) } else { (t0.min(t1), t0.max(t1)) };
        let y_start = y0 - self.scroll_y;
        let (ya, yb) = if axis == Axis::Time { (f32::NEG_INFINITY, f32::INFINITY) } else { (y_start.min(p.y), y_start.max(p.y)) };
        let seen = yb.min(lanes.bottom());
        let covered: Vec<Row> = rows.iter().filter(|r| r.top < seen && r.top + r.height > ya).copied().collect();
        let deep = self.buses.foot(lanes);
        let area = Rect::from_min_max(
            pos2(if axis == Axis::Tracks { lanes.left() } else { self.x_of(lane_left, ta) }, ya.max(lanes.top() - 2.0)),
            pos2(if axis == Axis::Tracks { lanes.right() } else { self.x_of(lane_left, tb) }, yb.min(deep.bottom() + 2.0)),
        );
        let painter = ui.painter().with_clip_rect(deep);
        let color = sweep.color();
        painter.rect_filled(area, 0.0, color.gamma_multiply(0.12));
        let corners = [area.left_top(), area.right_top(), area.right_bottom(), area.left_bottom(), area.left_top()];
        painter.extend(egui::Shape::dashed_line(&corners, Stroke::new(1.5, color), 6.0, 4.0));
        let what = match sweep {
            Sweep::Select => tr!("Select events"),
            Sweep::Envelope => tr!("Select envelope points"),
            Sweep::Zoom => tr!("Zoom"),
        };
        drag_tip(ui, p, format!("{what} · {}  ({})", axis.name(), tr!("right-click: change")), color);
        match sweep {
            Sweep::Select => {
                let mut selection = if add { events } else { Vec::new() };
                for r in &covered {
                    let spans: Vec<(Id, Time, Time)> = match r.kind {
                        Kind::Video => st.doc.project.video_tracks[r.track].events.iter().map(|e| (e.id, e.start, e.end())).collect(),
                        Kind::Audio => st.doc.project.audio_tracks[r.track].events.iter().map(|e| (e.id, e.start, e.end())).collect(),
                    };
                    for (id, s, e) in spans {
                        if secs(s) < tb && secs(e) > ta && !selection.contains(&id) {
                            selection.push(id);
                        }
                    }
                }
                st.selection = selection;
                st.selected_track = None;
            }
            Sweep::Envelope => {
                let mut selection = if add { points } else { Vec::new() };
                let under = self.buses.rows().iter().filter(|r| r.top < yb && r.top + r.height > ya);
                for r in covered.iter().chain(under).filter(|_| self.show_envs) {
                    let (top, bottom) = env_band(r);
                    for (id, env) in envs_on(&st.doc.project, r.kind, r.id) {
                        let Some(e) = track_env(&st.doc.project, r.kind, id, env) else { continue };
                        let origin = env_origin(&st.doc.project, env, id);
                        for (index, k) in e.keys().iter().enumerate() {
                            let (y, t) = (env_y(env, k.value, top, bottom), secs(origin + k.time));
                            let inside = t >= ta && t <= tb && (axis != Axis::Both || (y >= ya - 3.0 && y <= yb + 3.0));
                            let point = EnvPoint { kind: r.kind, track: id, env, index };
                            if inside && !selection.contains(&point) {
                                selection.push(point);
                            }
                        }
                    }
                }
                self.env_sel = selection;
            }
            Sweep::Zoom => {}
        }
        if !down {
            match sweep {
                Sweep::Select => st.status = trn!("{n} event selected", "{n} events selected", st.selection.len()),
                Sweep::Envelope => {
                    st.status = trn!("{n} envelope point selected: drag one to move them all, Delete removes them", "{n} envelope points selected: drag one to move them all, Delete removes them", self.env_sel.len());
                }
                Sweep::Zoom => self.zoom_rect(axis, (ta, tb), (ya, yb), &covered, lanes),
            }
            self.drag = Drag::None;
        }
    }

    /// Zoom tool, rectangle released: its time range across the width, its tracks across the
    /// height (each in proportion to its height), according to what it covers.
    fn zoom_rect(&mut self, axis: Axis, (ta, tb): (f64, f64), (ya, yb): (f32, f32), covered: &[Row], lanes: Rect) {
        if axis != Axis::Tracks && (tb - ta) * self.px_per_sec as f64 >= 4.0 {
            self.zoom_to(ta.max(0.0), tb);
        }
        if axis != Axis::Time && yb - ya >= 4.0 && !covered.is_empty() {
            let total: f32 = covered.iter().map(|r| r.height).sum();
            let k = self.view_h / total;
            for r in covered {
                self.heights.insert(r.id, (r.height * k).clamp(MIN_TRACK_H, MAX_TRACK_H).round());
            }
            self.saved_heights = None;
            self.scroll_y = (covered[0].top - lanes.top() + self.scroll_y).max(0.0);
        }
    }

    /// Envelope tool, Delete: removes the selected envelope points.
    pub fn delete_env_points(&mut self, st: &mut State) {
        let n = self.env_sel.len();
        if n == 0 {
            st.status = tr!("No envelope point selected: with the Envelope tool, click points or drag a rectangle around them").into();
            return;
        }
        let groups = env_groups(&std::mem::take(&mut self.env_sel));
        st.doc.edit(n_("Delete envelope points"), |p| {
            for (kind, track, env, indices) in &groups {
                if let Some(e) = track_env_mut(p, *kind, *track, *env) {
                    edit::remove_keys(e, indices);
                }
            }
        });
        st.status = trn!("{n} envelope point deleted", "{n} envelope points deleted", n);
    }

    /// Envelope tool, Ctrl+A: every point of the envelopes shown.
    pub fn select_all_env_points(&mut self, st: &mut State) {
        let p = &st.doc.project;
        self.env_sel.clear();
        let tracks = p.video_tracks.iter().map(|t| (Kind::Video, t.id)).chain(p.audio_tracks.iter().map(|t| (Kind::Audio, t.id)));
        for (kind, id) in tracks.chain(self.buses.rows().iter().map(|r| (r.kind, r.id))).filter(|_| self.show_envs) {
            for (track, env) in envs_on(p, kind, id) {
                let n = track_env(p, kind, track, env).map_or(0, |e| e.keys().len());
                self.env_sel.extend((0..n).map(|index| EnvPoint { kind, track, env, index }));
            }
        }
        st.status = trn!("{n} envelope point selected: drag one to move them all, Delete removes them", "{n} envelope points selected: drag one to move them all, Delete removes them", self.env_sel.len());
    }

    /// No envelope point selected any more.
    pub fn clear_env_points(&mut self) {
        self.env_sel.clear();
    }
}

/// Envelope points by envelope: (track type, track, envelope, indices of the points).
fn env_groups(points: &[EnvPoint]) -> Vec<(Kind, Id, TrackEnv, Vec<usize>)> {
    let mut groups: Vec<(Kind, Id, TrackEnv, Vec<usize>)> = Vec::new();
    for q in points {
        match groups.iter_mut().find(|g| g.0 == q.kind && g.1 == q.track && g.2 == q.env) {
            Some(g) => g.3.push(q.index),
            None => groups.push((q.kind, q.track, q.env, vec![q.index])),
        }
    }
    groups
}

/// Extent of the selected events (start of the first, end of the last).
/// Shift + click: the events that start between the start of `anchor` and that of `to`, on
/// the tracks from one to the other (video then audio, in screen order).
pub fn range_selection(p: &Project, anchor: Id, to: Id) -> Vec<Id> {
    let row_of = |id: Id| {
        edit::locate(p, id).map(|l| match l.kind {
            Kind::Video => l.track,
            Kind::Audio => p.video_tracks.len() + l.track,
        })
    };
    let (Some(ra), Some(rb), Some((sa, ..)), Some((sb, ..))) = (row_of(anchor), row_of(to), edit::span(p, anchor), edit::span(p, to)) else { return vec![to] };
    let (r0, r1, t0, t1) = (ra.min(rb), ra.max(rb), sa.min(sb), sa.max(sb));
    let video = p.video_tracks.iter().enumerate().flat_map(|(i, t)| t.events.iter().map(move |e| (i, e.id, e.start)));
    let audio = p.audio_tracks.iter().enumerate().flat_map(|(i, t)| t.events.iter().map(move |e| (p.video_tracks.len() + i, e.id, e.start)));
    let mut ids: Vec<Id> = video.chain(audio).filter(|&(r, _, s)| r >= r0 && r <= r1 && s >= t0 && s <= t1).map(|(_, id, _)| id).collect();
    // The starting event stays the last one: another Shift + click starts again from it.
    ids.retain(|id| *id != anchor);
    ids.push(anchor);
    ids
}

fn selection_span(st: &State) -> Option<(Time, Time)> {
    st.selection.iter().filter_map(|id| edit::span(&st.doc.project, *id)).fold(None, |acc, (s, e, _)| Some(acc.map_or((s, e), |(a, b): (Time, Time)| (a.min(s), b.max(e)))))
}

/// Right-click in the render region band.
fn region_menu(ui: &mut egui::Ui, st: &mut State) {
    let rate = st.doc.project.settings.frame_rate;
    if let Some((a, b)) = st.region {
        ui.label(tr!("Region: {start} → {end}", start = rate.timecode(a), end = rate.timecode(b)));
        ui.separator();
    }
    if let Some(region) = st.region {
        if ui.button(icons::with(icons::FLAG, tr!("Marker that lasts as long"))).on_hover_text(tr!("A marker from the start to the end of the region")).clicked() {
            crate::markers_ui::add_over(st, region);
            ui.close();
        }
    }
    let span = selection_span(st);
    if ui.add_enabled(span.is_some(), egui::Button::new(tr!("Region = selected events"))).clicked() {
        st.region = span;
        st.use_region();
        ui.close();
    }
    let d = st.doc.project.duration();
    if ui.add_enabled(d > Time::ZERO, egui::Button::new(tr!("Region = whole project"))).clicked() {
        st.region = Some((Time::ZERO, d));
        st.use_region();
        ui.close();
    }
    if ui.add_enabled(st.region.is_some(), egui::Button::new(crate::theme::entry(tr!("Remove region\tdouble-click")))).clicked() {
        st.region = None;
        ui.close();
    }
    ui.separator();
    let entry = |name: &str, cmd| egui::Button::new(crate::theme::entry(&format!("{name}\t{}", keys::key_of(cmd))));
    for (name, cmd, on) in [(tr!("RAM preview"), Cmd::RamPreview, d > Time::ZERO), (tr!("Remove the RAM preview"), Cmd::ClearRamPreview, st.ram.is_some())] {
        if ui.add_enabled(on, entry(name, cmd)).clicked() {
            st.asked = Some(cmd);
            ui.close();
        }
    }
}

/// Where the RAM preview shows in the bar of the region: along its bottom.
fn ram_strip(bar: Rect) -> egui::Rangef {
    egui::Rangef::new(bar.bottom() - 4.0, bar.bottom() - 1.0)
}

/// Curves offered for a fade or a transition (hold makes no sense here), with their effect
/// for a fade-in, a fade-out, a video crossfade and an audio crossfade
/// (where the outgoing sound follows the reciprocal curve).
const FADE_CURVES: [(Curve, [&str; 4]); 5] = [
    (
        Curve::Linear,
        [n_("Even fade-in"), n_("Even fade-out"), n_("Even blend from start to end"), n_("Constant level for the same sound; 3 dB dip between two different sounds")],
    ),
    (
        Curve::Fast,
        [
            n_("Rises quickly, then eases off (default for audio)"),
            n_("Drops quickly, then eases off"),
            n_("The new shot comes in quickly, then the blend slows down"),
            n_("Constant power: ideal between two different sounds (default)"),
        ],
    ),
    (
        Curve::Slow,
        [
            n_("Rises gently, then speeds up"),
            n_("Fades gently, then speeds up (default for audio)"),
            n_("The new shot comes in gently, then speeds up"),
            n_("Dip in the middle: both sounds fade together"),
        ],
    ),
    (
        Curve::Smooth,
        [
            n_("Gentle start and finish (default for video)"),
            n_("Gentle start and finish (default for video)"),
            n_("Gentle start and finish (default)"),
            n_("Constant level: ideal for joining the same sound"),
        ],
    ),
    (
        Curve::Sharp,
        [
            n_("Quick at both ends, steady in the middle"),
            n_("Quick at both ends, steady in the middle"),
            n_("Quick switch at both ends, steady blend in the middle"),
            n_("Quick switch at both ends, constant level"),
        ],
    ),
];

/// `Some(true)` if `spot` is `id`'s fade-in, `Some(false)` its fade-out.
fn edge_spot(spot: Option<FadeSpot>, id: Id) -> Option<bool> {
    match spot {
        Some(FadeSpot::Edge { id: i, fade_in, .. }) if i == id => Some(fade_in),
        _ => None,
    }
}

/// Is `spot` the overlap whose incoming event is `incoming`?
fn cross_hot(spot: Option<FadeSpot>, incoming: Id) -> bool {
    matches!(spot, Some(FadeSpot::Cross { incoming: i, .. }) if i == incoming)
}

/// Fade-in or fade-out of a video or audio event.
fn fade_mut(p: &mut Project, id: Id, fade_in: bool) -> Option<&mut Fade> {
    if edit::video_event(p, id).is_some() {
        let e = edit::video_event_mut(p, id)?;
        return Some(if fade_in { &mut e.fade_in } else { &mut e.fade_out });
    }
    let e = edit::audio_event_mut(p, id)?;
    Some(if fade_in { &mut e.fade_in } else { &mut e.fade_out })
}

/// Current curve of a fade or a transition.
fn spot_curve(p: &Project, spot: FadeSpot) -> Option<Curve> {
    match spot {
        FadeSpot::Edge { id, fade_in, .. } => {
            let pick = |fi: Fade, fo: Fade| if fade_in { fi.curve } else { fo.curve };
            edit::video_event(p, id).map(|e| pick(e.fade_in, e.fade_out)).or_else(|| edit::audio_event(p, id).map(|e| pick(e.fade_in, e.fade_out)))
        }
        FadeSpot::Cross { incoming, .. } => edit::video_event(p, incoming).map(|e| e.transition_curve).or_else(|| edit::audio_event(p, incoming).map(|e| e.transition_curve)),
    }
}

/// Small drawing of the gain curve (descending for a fade-out), to the left of the choices.
fn curve_icon(ui: &mut egui::Ui, way: impl Fn(f64) -> f64, selected: bool, falling: bool) {
    let (r, _) = ui.allocate_exact_size(vec2(26.0, 16.0), Sense::hover());
    let p = ui.painter();
    p.rect_filled(r, 2.0, Color32::from_rgb(28, 30, 36));
    let color = if selected { HANDLE } else { Color32::from_rgb(190, 196, 210) };
    let inner = r.shrink(3.0);
    let pts: Vec<Pos2> = (0..=16)
        .map(|k| {
            let u = k as f32 / 16.0;
            let y = way(u.into()) as f32;
            let g = if falling { 1.0 - y } else { y };
            pos2(inner.left() + u * inner.width(), inner.bottom() - g * inner.height())
        })
        .collect();
    p.add(egui::Shape::line(pts, Stroke::new(1.5, color)));
}

/// A curve to choose in a menu: its shape (`falling`: toward a lower value), then its name.
pub(crate) fn curve_row(ui: &mut egui::Ui, curve: Curve, selected: bool, falling: bool) -> egui::Response {
    shape_row(ui, |x| curve.shape(x), curve.label(), selected, falling)
}

/// The same for any shape: `way`, the part of the way gone at each part of the time.
pub(crate) fn shape_row(ui: &mut egui::Ui, way: impl Fn(f64) -> f64, name: &str, selected: bool, falling: bool) -> egui::Response {
    let row = ui.horizontal(|ui| {
        curve_icon(ui, way, selected, falling);
        ui.selectable_label(selected, name)
    });
    row.inner | row.response.interact(Sense::click())
}

/// The entry after them, that leads to the Curves panel; `on`: what is there was drawn in it. Whether it is clicked.
pub(crate) fn by_hand_row(ui: &mut egui::Ui, on: bool) -> bool {
    let row = ui.horizontal(|ui| {
        let (r, _) = ui.allocate_exact_size(vec2(26.0, 16.0), Sense::hover());
        ui.painter().text(r.center(), Align2::CENTER_CENTER, icons::CURVE, theme::font(14.0), if on { HANDLE } else { TEXT });
        ui.selectable_label(on, tr!("Shape it by hand…"))
    });
    (row.inner | row.response.interact(Sense::click())).on_hover_text(tr!("In the Curves panel, with handles")).clicked()
}

/// What is chosen for a part of an envelope.
enum Shaped {
    With(Curve),
    /// In the Curves panel.
    ByHand,
}

/// The curves of the part of `env` that starts at its point `i`, to choose from. Nothing without a
/// point after it.
fn curve_rows<T: rveg_core::Lerp + PartialOrd>(ui: &mut egui::Ui, env: &Envelope<T>, i: usize, shapes: &mut Shapes) -> Option<Shaped> {
    let (key, next) = (env.keys().get(i)?, env.keys().get(i + 1)?);
    let falling = next.value < key.value;
    let mut chosen = None;
    for c in Curve::ALL {
        if curve_row(ui, c, key.curve == c, falling).clicked() {
            chosen = Some(Shaped::With(c));
        }
    }
    shapes.load();
    let ends = key.value.height().zip(next.value.height()).unwrap_or((0.0, 1.0));
    if let Some(shape) = crate::shapes::rows(ui, shapes.own(), T::PAST, falling, |shape| shape.is(key.curve, ends)) {
        chosen = Some(Shaped::With(shape.between(ends)));
    }
    if by_hand_row(ui, matches!(key.curve, Curve::Free(_))) {
        chosen = Some(Shaped::ByHand);
    }
    chosen
}

/// Right-click menu in a transition (fade-in, fade-out or overlap): its curve, and a way to
/// remove it or return to the crossfade. Changing the transition is done by dragging another
/// one from the "Transitions" panel.
fn fade_menu(ui: &mut egui::Ui, st: &mut State, spot: FadeSpot) {
    let Some(curve) = spot_curve(&st.doc.project, spot) else { return ui.close() };
    let rate = st.doc.project.settings.frame_rate;
    // 0: in, 1: out, 2: video crossfade, 3: audio crossfade.
    let registry = &st.rt.registry;
    let name_of = |t: Option<&PluginRef>| t.and_then(|t| registry.transition(&t.plugin)).map(|t| tr(t.info().name));
    // The transition a video fade plays, from or to black.
    let fade_transition = match spot {
        FadeSpot::Edge { id, fade_in, .. } => name_of(edit::video_event(&st.doc.project, id).and_then(|e| e.fade_transition(fade_in))),
        FadeSpot::Cross { .. } => None,
    };
    // Points on the progress: none of the curves is the whole shape.
    let custom = matches!(spot, FadeSpot::Cross { incoming, .. } if edit::video_event(&st.doc.project, incoming).is_some_and(|e| !e.transition_keys.is_empty()));
    let (title, length, which) = match spot {
        FadeSpot::Edge { fade_in: true, length, .. } => (tr!("Fade-in"), length, 0),
        FadeSpot::Edge { fade_in: false, length, .. } => (tr!("Fade-out"), length, 1),
        FadeSpot::Cross { incoming, length, .. } => {
            let audio = edit::audio_event(&st.doc.project, incoming).is_some();
            let name = name_of(edit::video_event(&st.doc.project, incoming).and_then(|e| e.transition.as_ref())).unwrap_or(tr!("Crossfade"));
            (name, length, if audio { 3 } else { 2 })
        }
    };
    ui.set_min_width(230.0);
    let heading = match fade_transition {
        Some(name) => format!("{title} · {name} · {}", rate.timecode(length)),
        None => format!("{title} · {}", rate.timecode(length)),
    };
    ui.label(egui::RichText::new(heading).strong());
    ui.weak(tr!("Curve"));
    if custom {
        ui.weak(tr!("Custom progress (Properties panel): a curve replaces it"));
    }
    for (c, hints) in FADE_CURVES {
        let selected = c == curve && !custom;
        let clicked = curve_row(ui, c, selected, which == 1).on_hover_text(tr(hints[which])).clicked();
        if clicked {
            st.doc.edit(if which >= 2 { n_("Transition curve") } else { n_("Fade curve") }, |p| match spot {
                FadeSpot::Edge { id, fade_in, .. } => {
                    if let Some(f) = fade_mut(p, id, fade_in) {
                        f.curve = c;
                    }
                }
                FadeSpot::Cross { incoming, .. } => {
                    if let Some(e) = edit::video_event_mut(p, incoming) {
                        e.transition_curve = c;
                        e.transition_keys.clear();
                    } else if let Some(e) = edit::audio_event_mut(p, incoming) {
                        e.transition_curve = c;
                    }
                }
            });
            st.status = tr!("{fade}: {curve} curve", fade = title, curve = c.label().to_lowercase());
            ui.close();
        }
    }
    match spot {
        FadeSpot::Edge { id, fade_in, .. } => {
            ui.separator();
            if fade_transition.is_some() && ui.button(tr!("Revert to a plain fade")).clicked() {
                st.doc.edit(n_("Fade"), |p| {
                    if let Some(e) = edit::video_event_mut(p, id) {
                        *e.fade_transition_mut(fade_in) = None;
                    }
                });
                ui.close();
            }
            if ui.button(if fade_in { tr!("Delete fade-in") } else { tr!("Delete fade-out") }).clicked() {
                st.doc.edit(n_("Delete fade"), |p| {
                    if let Some(f) = fade_mut(p, id, fade_in) {
                        f.length = Time::ZERO;
                    }
                    if let Some(e) = edit::video_event_mut(p, id) {
                        *e.fade_transition_mut(fade_in) = None;
                    }
                });
                ui.close();
            }
            if edit::video_event(&st.doc.project, id).is_some() {
                ui.weak(if fade_in { tr!("From black with a transition: drag one here from the “Transitions” panel") } else { tr!("To black with a transition: drag one here from the “Transitions” panel") });
            }
        }
        FadeSpot::Cross { incoming, kind: Kind::Video, .. } => {
            ui.separator();
            if transition_ui::menu(ui, st, incoming) {
                ui.close();
            }
        }
        FadeSpot::Cross { outgoing, incoming, kind: Kind::Audio, .. } => {
            ui.separator();
            if ui.button(icons::with(icons::TRASH, tr!("Delete crossfade"))).on_hover_text(tr!("Back to a cut, in the middle of the crossfade")).clicked() {
                let frame = rate.frame_duration();
                st.doc.edit(n_("Delete crossfade"), |p| {
                    transitions::remove(p, outgoing, incoming, frame);
                });
                ui.close();
            }
        }
    }
}

/// Number of a speed percentage, with the language's decimal separator: "250", "37.5", "−100".
fn velocity_number(v: f64) -> String {
    let p = (v * 1000.0).round() / 10.0;
    let digits = if p.fract() == 0.0 { format!("{:.0}", p.abs()) } else { rveg_core::i18n::decimal(p.abs(), 1) };
    if p < 0.0 { format!("−{digits}") } else { digits }
}

/// Speed of a velocity point: "250 %".
pub(crate) fn velocity_text(v: f64) -> String {
    tr!("{value}%", value = velocity_number(v))
}

/// Typed percentage ("250", "37.5 %", "-100"); `None` if it is not a number.
fn parse_percent(text: &str) -> Option<f64> {
    rveg_core::i18n::parse_decimal(text.trim().trim_end_matches('%'))
}

/// Opens the Curves panel on the setting `what` of the clip or the track `id`.
fn shape_by_hand(ui: &mut egui::Ui, st: &mut State, id: Id, what: What) {
    let p = &st.doc.project;
    let of = if edit::video_event(p, id).is_some() {
        FxTarget::Event(id)
    } else if edit::audio_event(p, id).is_some() {
        FxTarget::AudioEvent(id)
    } else if p.video_tracks.iter().any(|t| t.id == id) {
        FxTarget::VideoTrack(id)
    } else if id == buses::MASTER {
        FxTarget::Master
    } else if p.bus(id).is_some() {
        FxTarget::Bus(id)
    } else {
        FxTarget::AudioTrack(id)
    };
    crate::curves_ui::open(st, Which { of, what });
    ui.close();
}

/// Menu of a velocity envelope point. At the top, what is used most: the speed to type
/// (field already selected: type, Enter), ready-made speeds and deletion; below,
/// the curve toward the next point.
fn velocity_key_menu(ui: &mut egui::Ui, st: &mut State, id: Id, index: usize, (text, focused): &mut (String, bool)) {
    let Some((env, key)) = edit::velocity(&st.doc.project, id).and_then(|env| Some((env.clone(), env.keys().get(index)?.clone()))) else {
        ui.close();
        return;
    };
    ui.set_min_width(250.0);
    type Change = Box<dyn FnOnce(&mut Envelope<f64>)>;
    let mut change: Option<Change> = None;
    let t = key.time;
    let set = move |v: f64| -> Change {
        Box::new(move |env: &mut Envelope<f64>| {
            edit::move_speed_point(env, index, t, v);
        })
    };
    let typed = parse_percent(text);
    ui.horizontal(|ui| {
        ui.label(tr!("Speed"));
        let mut out = egui::TextEdit::singleline(text).desired_width(70.0).align(Align2::RIGHT_CENTER).show(ui);
        let r = out.response.response.clone();
        if !*focused {
            // Like Ctrl+G: the value is fully selected, what is typed replaces it.
            r.request_focus();
            let n = text.chars().count();
            out.state.cursor.set_char_range(Some(egui::text::CCursorRange::two(egui::text::CCursor::new(0), egui::text::CCursor::new(n))));
            out.state.store(ui.ctx(), r.id);
            *focused = true;
        }
        ui.label("%");
        let enter = r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
        if (enter || ui.add_enabled(typed.is_some(), egui::Button::new(tr!("OK"))).clicked())
            && let Some(p) = typed
        {
            change = Some(set((p / 100.0).clamp(MIN_VELOCITY, MAX_VELOCITY)));
        }
    });
    match typed {
        None if !text.trim().is_empty() => {
            ui.colored_label(Color32::from_rgb(255, 140, 120), tr!("Type a percentage, for example 250"));
        }
        Some(p) if !(MIN_VELOCITY * 100.0..=MAX_VELOCITY * 100.0).contains(&p) => {
            ui.colored_label(Color32::from_rgb(255, 200, 110), tr!("From −100% (reverse) to 1000%: clamped to the limit"));
        }
        _ => {}
    }
    let current = |v: f64| (key.value - v).abs() < 1e-9;
    ui.horizontal(|ui| {
        for v in [0.25, 0.5, 1.0, 2.0, 4.0] {
            if ui.selectable_label(current(v), velocity_text(v)).clicked() {
                change = Some(set(v));
            }
        }
    });
    ui.horizontal(|ui| {
        let stop = if edit::audio_event(&st.doc.project, id).is_some() { tr!("Stop (0%)") } else { tr!("Freeze frame (0%)") };
        if ui.selectable_label(current(0.0), stop).clicked() {
            change = Some(set(0.0));
        }
        if ui.selectable_label(current(-1.0), tr!("Reverse (−100%)")).clicked() {
            change = Some(set(-1.0));
        }
    });
    if ui.button(tr!("Delete point")).clicked() {
        change = Some(Box::new(move |env| {
            env.remove(index);
        }));
    }
    if index + 1 < env.keys().len() {
        ui.separator();
        ui.weak(tr!("Curve to next point"));
        match curve_rows(ui, &env, index, &mut st.shapes) {
            Some(Shaped::With(c)) => change = Some(Box::new(move |env| edit::set_speed_curve(env, index, c))),
            Some(Shaped::ByHand) => shape_by_hand(ui, st, id, What::Speed),
            None => {}
        }
    }
    if let Some(f) = change {
        st.doc.edit(n_("Velocity"), |p| {
            if let Some(Some(env)) = edit::velocity_mut(p, id) {
                f(env);
            }
        });
        ui.close();
    }
}

/// Menu of the velocity line of event `id`, at its time `t`: how the speed goes from the point before
/// to the next one, a new point there, and what the menu of the clip offers for its speed.
fn velocity_line_menu(ui: &mut egui::Ui, st: &mut State, (id, t): (Id, Time)) {
    let Some(env) = edit::velocity(&st.doc.project, id).cloned() else {
        ui.close();
        return;
    };
    let part = part_at(&env, t);
    ui.set_min_width(200.0);
    let what = match part {
        Some(i) => format!("{} → {}", velocity_text(env.keys()[i].value), velocity_text(env.keys()[i + 1].value)),
        None => velocity_text(env.value_at(t)),
    };
    ui.label(egui::RichText::new(format!("{} · {what}", tr!("Velocity"))).strong());
    if let Some(i) = part {
        ui.weak(tr!("Curve between these two points"));
        match curve_rows(ui, &env, i, &mut st.shapes) {
            Some(Shaped::With(c)) => {
                st.doc.edit(n_("Velocity curve"), |p| {
                    if let Some(Some(env)) = edit::velocity_mut(p, id) {
                        edit::set_speed_curve(env, i, c);
                    }
                });
                st.status = tr!("Velocity: {curve} curve", curve = c.label().to_lowercase());
                ui.close();
            }
            Some(Shaped::ByHand) => shape_by_hand(ui, st, id, What::Speed),
            None => {}
        }
    }
    ui.separator();
    if ui.button(theme::entry(tr!("Add point here\tdouble-click"))).clicked() {
        let rate = st.doc.project.settings.frame_rate;
        let sound = edit::audio_event(&st.doc.project, id).is_some();
        st.doc.edit(n_("Velocity point"), |p| {
            if let (Some((a, b, _)), Some(Some(env))) = (edit::span(p, id), edit::velocity_mut(p, id)) {
                let at = if sound { t } else { snap_to_frame(a + t, rate) - a };
                edit::add_speed_point(env, at.max(Time::ZERO).min(b - a));
            }
        });
        ui.close();
    }
    let mut done = false;
    ui.menu_button(tr!("Speed (velocity)"), |ui| done |= speed_menu(ui, st, id, &[id]));
    if done {
        ui.close();
    }
}

/// The speed of a clip, in its menu: its velocity envelope, the ramps, how its sound follows.
/// `true`: done.
fn speed_menu(ui: &mut egui::Ui, st: &mut State, id: Id, targets: &[Id]) -> bool {
    use crate::inspector::TRUE_CURVES;
    // Any of the clips chosen may come from before.
    let p = &st.doc.project;
    let mut old: Vec<Id> = targets.iter().map(|t| edit::speed_owner(p, *t)).filter(|t| edit::velocity(p, *t).is_some_and(rveg_core::looks_uneven)).collect();
    old.sort();
    old.dedup();
    if !old.is_empty() && ui.button(tr(TRUE_CURVES.0)).on_hover_text(tr(TRUE_CURVES.1)).clicked() {
        st.doc.edit(TRUE_CURVES.0, |p| {
            for id in &old {
                if let Some(Some(v)) = edit::velocity_mut(p, *id) {
                    *v = v.clone().even();
                }
            }
        });
        return true;
    }
    // The speed of a sound that follows its picture is the picture's.
    let owner = edit::speed_owner(&st.doc.project, id);
    if edit::velocity(&st.doc.project, owner).is_none() {
        if ui.button(tr!("Insert velocity envelope")).clicked() {
            st.doc.edit(n_("Velocity envelope"), |p| edit::velocity_mut(p, owner).map(|v| *v = Some(edit::normal_speed())).unwrap_or_default());
            st.selection = vec![owner];
            return true;
        }
    } else {
        let rough = edit::velocity(&st.doc.project, owner).is_some_and(edit::is_rough);
        if rough && ui.button(tr!("Smooth the speed curve")).on_hover_text(tr!("Every point takes the smooth curve: the speed changes without a jolt. Freezes stay as they are.")).clicked() {
            st.doc.edit(n_("Smooth the speed curve"), |p| {
                if let Some(Some(v)) = edit::velocity_mut(p, owner) {
                    *v = edit::smoothed(v);
                }
            });
            return true;
        }
        if ui.button(tr!("Remove velocity envelope")).clicked() {
            st.doc.edit(n_("Remove velocity"), |p| edit::velocity_mut(p, owner).map(|v| *v = None).unwrap_or_default());
            return true;
        }
    }
    crate::ramps::copy_menu(ui, st, id, targets) || crate::rhythm::ramps_menu(ui, st, targets) || crate::inspector::sound_speed_menu(ui, st, targets)
}

/// Context menu of an event.
fn event_menu(ui: &mut egui::Ui, st: &mut State, id: Id) {
    if ui.button(crate::theme::entry(tr!("Split at cursor\tS"))).clicked() {
        st.split_selection();
        ui.close();
    }
    if ui.button(crate::theme::entry(tr!("Delete\tDelete"))).clicked() {
        st.delete_selection();
        ui.close();
    }
    let clips = if st.selection.contains(&id) { st.selection.clone() } else { vec![id] };
    let off = edit::are_off(&st.doc.project, &clips);
    let turn = egui::Button::new(if off { tr!("Turn back on") } else { tr!("Turn off") }).shortcut_text(keys::key_of(Cmd::TurnOff));
    if ui.add(turn).on_hover_text(tr!("Off, the clip stays there with all its settings, but everything goes on as if it were not: it is neither seen, nor heard, nor exported")).clicked() {
        st.turn_clips(&clips);
        ui.close();
    }
    if crate::attributes_ui::menu(ui, st, &clips) {
        ui.close();
    }
    ui.separator();
    if ui.button(tr!("Open its media in the source viewer")).on_hover_text(tr!("To look at all of it, or take another piece of it")).clicked() {
        crate::source_viewer::open_clip(st, id);
        ui.close();
    }
    if let Some(media) = crate::separate_ui::media_of(&st.doc.project, id) {
        if ui.button(tr!("Show it among the project media")).clicked() {
            crate::media_ui::reveal(st, media);
            ui.close();
        }
    }
    if rveg_engine::slots::of_clip(&st.doc.project, &st.rt, id).is_some_and(|s| !s.stays) && ui.button(tr!("Replace the clip…")).on_hover_text(tr!("Another file in its place: its cuts, speed, effects and transitions stay. Or drop one on it with Alt")).clicked() {
        crate::spots_ui::pick_for(st, id);
        ui.close();
    }
    if crate::takes_ui::menu(ui, st, id, &clips) || crate::timelines_ui::clip_menu(ui, st, id, &clips) {
        ui.close();
    }
    ui.separator();
    if edit::rate_of(&st.doc.project, id).is_some_and(|r| (r - 1.0).abs() > 1e-9) && ui.button(tr!("Restore normal playback rate (×1)")).clicked() {
        let frame = st.doc.project.settings.frame_rate.frame_duration();
        st.doc.edit(n_("Normal playback rate"), |p| edit::restore_rate(p, id, frame));
        ui.close();
    }
    let targets = if st.selection.contains(&id) { st.selection.clone() } else { vec![id] };
    if edit::audio_event(&st.doc.project, id).is_some() {
        // On a sound, the volume first; its speed is rarely changed.
        let mut done = volume::menu(ui, st, id);
        ui.menu_button(tr!("Speed (velocity)"), |ui| done |= speed_menu(ui, st, id, &targets));
        if done || crate::pitch::menu(ui, st, &targets) {
            ui.close();
        }
    } else if speed_menu(ui, st, id, &targets) || crate::pitch::menu(ui, st, &targets) {
        ui.close();
    }
    crate::clip_sounds::menu(ui, st, id, &targets);
    if crate::separate_ui::menu(ui, st, id, &targets) || crate::voice_ui::clip_menu(ui, st, id, &targets) {
        ui.close();
    }
    if let Some(e) = edit::video_event(&st.doc.project, id).cloned() {
        if crate::rhythm::beat_menu(ui, st, &targets) || crate::moves_ui::menu(ui, st, &targets) || crate::own_moves_ui::copy_menu(ui, st, id, &targets) || crate::masks::menu(ui, st, &targets) || crate::crosses::menu(ui, st, &targets) {
            ui.close();
        }
        ui.menu_button(tr!("Resample"), |ui| {
            // This clip, or every selected video clip with it.
            let targets: Vec<Id> = if st.selection.contains(&id) { st.selection.iter().copied().filter(|s| edit::video_event(&st.doc.project, *s).is_some()).collect() } else { vec![id] };
            if targets.len() > 1 {
                ui.label(egui::RichText::new(trn!("For the {n} selected clip", "For the {n} selected clips", targets.len())).color(Color32::GRAY));
            }
            for (mode, hint) in crate::inspector::RESAMPLES {
                let all = targets.iter().all(|t| edit::video_event(&st.doc.project, *t).is_some_and(|e| e.resample == mode));
                if ui.radio(all, crate::inspector::resample_name(mode)).on_hover_text(tr(hint)).clicked() {
                    st.doc.edit(n_("Resample"), |p| {
                        for t in &targets {
                            if let Some(e) = edit::video_event_mut(p, *t) {
                                e.resample = mode;
                            }
                        }
                    });
                    ui.close();
                }
            }
        });
        if e.transition.is_some() && ui.button(tr!("Transition: revert to crossfade")).clicked() {
            st.doc.edit(n_("Crossfade"), |p| {
                if let Some(e) = edit::video_event_mut(p, id) {
                    e.transition = None;
                }
            });
            ui.close();
        }
        ui.menu_button(tr!("Add effect"), |ui| {
            let fx: Vec<_> = st.rt.registry.video_fx.iter().map(|f| f.info()).collect();
            for info in fx {
                if ui.button(tr(info.name)).clicked() {
                    st.doc.edit(n_("Add effect"), |p| {
                        if let Some(e) = edit::video_event_mut(p, id) {
                            e.fx.push(rveg_video::fx::ready_plugin(info));
                        }
                    });
                    ui.close();
                }
            }
        });
    }
    // Clips placed in a vertical project, still framed for a wide one.
    let upright = st.doc.project.settings.width <= st.doc.project.settings.height;
    let filmed: Vec<Id> = targets.iter().copied().filter(|id| edit::video_event(&st.doc.project, *id).is_some_and(|e| rveg_engine::vertical::filmed(&st.doc.project, e.media))).collect();
    if upright && !filmed.is_empty() && ui.button(tr!("Frame automatically…")).clicked() {
        st.upright = Some(filmed);
        ui.close();
    }
    let speaks = edit::sounds_of(&st.doc.project, &targets);
    if !speaks.is_empty() && ui.button(tr!("Automatic subtitles…")).clicked() {
        st.caption = Some(speaks.clone());
        ui.close();
    }
    let mut recordings: Vec<Id> = speaks.iter().filter_map(|id| edit::audio_event(&st.doc.project, *id)).map(|e| e.media).filter(|m| crate::highlights_ui::can(st, *m)).collect();
    recordings.sort_unstable();
    recordings.dedup();
    if !recordings.is_empty() && ui.button(tr!("Find the best moments…")).clicked() {
        crate::highlights_ui::find(st, &recordings);
        ui.close();
    }
    if edit::audio_event(&st.doc.project, id).is_some() && ui.button(tr!("Edit by the text")).clicked() {
        crate::text_ui::open_for(st, id);
        ui.close();
    }
    if let Some((media, stream)) = edit::audio_event(&st.doc.project, id).map(|e| (e.media, e.stream)) {
        let known = st.doc.project.media_item(media).is_some_and(|m| m.beats.is_some());
        if !known && ui.add_enabled(st.rt.has_audio(media), egui::Button::new(tr!("Find the beat"))).clicked() {
            st.rhythm.listen(media, Some(stream));
            ui.close();
        }
        if known && crate::rhythm::beat_menu(ui, st, &targets) {
            ui.close();
        }
    }
    if edit::span(&st.doc.project, id).is_some_and(|s| s.2.is_some()) && ui.button(crate::theme::entry(tr!("Ungroup\tU"))).clicked() {
        st.ungroup_selection();
        ui.close();
    }
    if st.selection.len() > 1 && ui.button(crate::theme::entry(tr!("Group selection\tG"))).clicked() {
        st.group_selection();
        ui.close();
    }
    if ui.button(tr!("Render region on selection")).clicked() {
        st.region = selection_span(st);
        st.use_region();
        ui.close();
    }
    if let Some(e) = edit::video_event(&st.doc.project, id) {
        let grade = e.grade.clone();
        ui.separator();
        if ui.button(crate::theme::entry(&format!("{}\t{}", tr!("Color grade…"), keys::key_of(Cmd::ShowColor)))).clicked() {
            st.selection = vec![id];
            st.color_target = None;
            st.show_tab(Tab::Color);
            ui.close();
        }
        if grade.is_some() && ui.button(tr!("Copy color grade")).clicked() {
            st.grade_clipboard = grade.clone();
            st.status = tr!("Color grade copied").into();
            ui.close();
        }
        if let Some(clip) = st.grade_clipboard.clone() {
            let targets: Vec<Id> = if st.selection.contains(&id) { st.selection.clone() } else { vec![id] };
            let label = if targets.len() > 1 { trn!("Paste color grade onto {n} clip", "Paste color grade onto the {n} clips", targets.len()) } else { tr!("Paste color grade").to_owned() };
            if ui.button(label).clicked() {
                st.doc.edit(n_("Paste color grade"), |p| {
                    for t in &targets {
                        if let Some(e) = edit::video_event_mut(p, *t) {
                            e.grade = Some(clip.clone());
                        }
                    }
                });
                ui.close();
            }
        }
        // The other selected clips take this one's colors.
        let others: Vec<Id> = st.selection.iter().copied().filter(|s| *s != id && edit::video_event(&st.doc.project, *s).is_some()).collect();
        let what = match others.len() {
            0 | 1 => tr!("Match selection to this shot").to_owned(),
            n => trn!("Match the other {n} clip to this shot", "Match the other {n} clips to this shot", n),
        };
        if ui
            .add_enabled(!others.is_empty(), egui::Button::new(what))
            .on_hover_text(tr!("Brings the colors of the other selected clips closer to this shot's (wheels and saturation of the Color panel)"))
            .on_disabled_hover_text(tr!("Also select the clips to match (Ctrl+click), then right-click this shot"))
            .clicked()
        {
            st.gallery_requests.push(crate::gallery::GalleryRequest::MatchToEvent { reference: id, targets: others });
            ui.close();
        }
        if grade.is_some() && ui.button(tr!("Remove color grade")).clicked() {
            st.doc.edit(n_("Remove color grade"), |p| {
                if let Some(e) = edit::video_event_mut(p, id) {
                    e.grade = None;
                }
            });
            ui.close();
        }
    }
}

/// Shadow above a gain curve `g(u)` (u ∈ [0, 1]) and the curve's outline.
#[allow(clippy::too_many_arguments)]
fn curve_shade(painter: &egui::Painter, x0: f32, x1: f32, top: f32, bottom: f32, g: impl Fn(f32) -> f32, shade: Color32, line: Color32) {
    if x1 - x0 < 1.0 {
        return;
    }
    let n = ((x1 - x0) / 3.0).clamp(4.0, 64.0) as usize;
    let mut mesh = egui::Mesh::default();
    let mut pts = Vec::with_capacity(n + 1);
    for k in 0..=n {
        let u = k as f32 / n as f32;
        let x = x0 + (x1 - x0) * u;
        let y = bottom - g(u).clamp(0.0, 1.0) * (bottom - top);
        pts.push(pos2(x, y));
        if shade != Color32::TRANSPARENT {
            mesh.colored_vertex(pos2(x, top), shade);
            mesh.colored_vertex(pos2(x, y), shade);
            if k > 0 {
                let i = (2 * k) as u32;
                mesh.add_triangle(i - 2, i - 1, i);
                mesh.add_triangle(i - 1, i, i + 1);
            }
        }
    }
    if shade != Color32::TRANSPARENT {
        painter.add(egui::Shape::mesh(mesh));
    }
    painter.add(egui::Shape::line(pts, Stroke::new(1.5, line)));
}

/// Source frame shown by a video event at local time `local` (for the thumbnails).
fn source_frame(e: &VideoEvent, src: &dyn VideoSource, local: Time) -> i64 {
    // Thumbnails quantized to a tenth of a second: the cache stays small.
    ((seconds_shown(e, src, local) * 10.0).floor() / 10.0 * src.frame_rate().fps()).floor() as i64
}

/// Where a clip is in its media (s) at `local`, without going past its ends.
pub fn seconds_shown(e: &VideoEvent, src: &dyn VideoSource, local: Time) -> f64 {
    let s = e.source_seconds(local);
    match src.duration().map(|d| d.seconds()) {
        Some(d) if e.loop_media => s.rem_euclid(d),
        Some(d) => s.clamp(0.0, d),
        None => s,
    }
}

/// The body and the strip of a clip that is off.
fn off_colors(selected: bool) -> (Color32, Color32) {
    if selected { (Color32::from_rgb(62, 65, 74), Color32::from_rgb(112, 117, 131)) } else { (Color32::from_rgb(40, 42, 49), Color32::from_rgb(66, 69, 79)) }
}

/// Over what a clip that is off shows: it is there, and not used.
fn veil(painter: &egui::Painter, r: Rect) {
    let r = Rect::from_min_max(pos2(r.left(), r.top() + STRIP_H), r.max);
    painter.rect_filled(r, egui::CornerRadius { nw: 0, ne: 0, sw: 3, se: 3 }, theme::faded(theme::BG, 0.68));
    let seen = r.intersect(painter.clip_rect());
    if seen.is_positive() {
        let step = 9.0;
        let painter = painter.with_clip_rect(seen);
        let mut x = r.left() + ((seen.left() - r.left()) / step).floor() * step - r.height();
        while x < seen.right() {
            painter.line_segment([pos2(x, r.bottom()), pos2(x + r.height(), r.top())], Stroke::new(1.0, Color32::from_white_alpha(20)));
            x += step;
        }
    }
}

/// The color given to a media, under the strip of its clips.
fn paint_color(painter: &egui::Painter, project: &Project, media: Id, r: Rect) {
    if let Some(color) = project.media_item(media).and_then(|m| m.color) {
        let line = Rect::from_min_max(pos2(r.left(), r.top() + STRIP_H - 1.0), pos2(r.right(), r.top() + STRIP_H + 2.0));
        painter.rect_filled(line, 0.0, crate::markers_ui::color_of(color));
    }
}

/// The name of a clip in the strip at the top of its rectangle `r`, up to `right`, then `more` (its
/// speed, its volume…) if there is room. It stays in sight while the clip's start is scrolled away.
fn clip_name(painter: &egui::Painter, r: Rect, right: f32, name: &str, more: &str, selected: bool) {
    let left = r.left().max(painter.clip_rect().left()) + 6.0;
    let room = right - 4.0 - left;
    if room < 16.0 {
        return;
    }
    let y = r.top() + STRIP_H / 2.0;
    let color = if selected { Color32::WHITE } else { Color32::from_rgb(228, 232, 244) };
    let name = theme::cut(painter, name, theme::font(theme::SMALL), color, room);
    let more = painter.layout_no_wrap(more.to_owned(), theme::font(theme::TINY), theme::faded(color, 0.75));
    let after = left + name.size().x + 8.0;
    painter.galley(pos2(left, y - name.size().y / 2.0), name, color);
    if after + more.size().x <= right - 4.0 {
        painter.galley(pos2(after, y - more.size().y / 2.0), more, color);
    }
}

/// The name of a transition at the bottom of the place it plays in, when it fits.
fn transition_name(painter: &egui::Painter, x0: f32, x1: f32, top: f32, bottom: f32, name: &str) {
    let galley = painter.layout_no_wrap(icons::with(icons::TRANSITION, name), theme::font(theme::TINY), HANDLE_HOT);
    if galley.size().x + 14.0 < x1 - x0 && bottom - top > 34.0 {
        let pos = pos2(((x0 + x1 - galley.size().x) / 2.0).round(), bottom - galley.size().y - 4.0);
        painter.rect_filled(Rect::from_min_size(pos - vec2(5.0, 1.0), galley.size() + vec2(10.0, 2.0)), 2.0, Color32::from_black_alpha(180));
        painter.galley(pos, galley, HANDLE_HOT);
    }
}

/// Small label near the mouse during a drag (fade duration, velocity value) or when hovering a
/// velocity point, on a dark background to stay legible over the ruler and the thumbnails.
/// Drawn to the nearest frame, without the tooltip delay.
fn drag_tip(ui: &egui::Ui, p: Pos2, text: String, color: Color32) {
    let painter = ui.ctx().layer_painter(egui::LayerId::new(egui::Order::Tooltip, egui::Id::unique("rveg_drag_tip")));
    theme::tip_at(&painter, p + vec2(18.0, -32.0), text, color);
}

/// The label of a transition being moved or made longer, and whether it goes no further (`stuck`).
fn transition_tip(ui: &egui::Ui, p: Pos2, what: String, stuck: bool) {
    let text = tr!("Transition {time}", time = what);
    if stuck { drag_tip(ui, p, format!("{text}  ·  {}", tr!("it goes no further")), theme::WARN) } else { drag_tip(ui, p, text, HANDLE_HOT) }
}

/// Background of an event icon: none at rest, light when the item is active or hovered. Returns
/// the color of the icon.
fn icon_back(painter: &egui::Painter, r: Rect, active: Color32, on: bool, hot: bool) -> Color32 {
    if hot || on {
        painter.rect_filled(r, 2.0, if hot { theme::BRIGHT } else { active });
        theme::FIELD
    } else {
        theme::faded(theme::BRIGHT, 0.7)
    }
}

/// Pan/Crop icon: a frame and its center (lit when the event has a Pan/Crop set).
fn icon_pan_crop(painter: &egui::Painter, r: Rect, on: bool, hot: bool) {
    let fg = icon_back(painter, r, Color32::from_rgb(170, 200, 255), on, hot);
    let f = r.shrink2(vec2(4.5, 3.0));
    let s = Stroke::new(1.2, fg);
    for (a, b, c) in [(f.left_top(), vec2(3.0, 0.0), vec2(0.0, 3.0)), (f.right_top(), vec2(-3.0, 0.0), vec2(0.0, 3.0)), (f.left_bottom(), vec2(3.0, 0.0), vec2(0.0, -3.0)), (f.right_bottom(), vec2(-3.0, 0.0), vec2(0.0, -3.0))] {
        painter.line_segment([a, a + b], s);
        painter.line_segment([a, a + c], s);
    }
    painter.circle_filled(f.center(), 1.3, fg);
}

/// Color grading icon: three discs red, green, blue (lit when the clip is graded).
fn icon_color(painter: &egui::Painter, r: Rect, on: bool, hot: bool) {
    icon_back(painter, r, Color32::from_rgb(255, 214, 150), on, hot);
    let c = r.center();
    let alpha = if on || hot { 255 } else { 190 };
    for (k, rgb) in [(0.0f32, (235, 70, 70)), (1.0, (70, 200, 90)), (2.0, (80, 120, 240))] {
        let a = (k * 120.0 - 90.0).to_radians();
        let p = c + vec2(a.cos(), a.sin()) * 2.6;
        painter.circle_filled(p, 2.9, Color32::from_rgba_unmultiplied(rgb.0, rgb.1, rgb.2, alpha));
    }
}

/// Effects icon: "fx" (lit when the event has effects).
fn icon_fx(painter: &egui::Painter, r: Rect, on: bool, hot: bool) {
    let fg = icon_back(painter, r, Color32::from_rgb(120, 220, 140), on, hot);
    painter.text(r.center() - vec2(0.0, 0.5), Align2::CENTER_CENTER, "fx", theme::bold(theme::TINY), fg);
}

// ---- Track envelopes -------------------------------------------------------------------------

/// Envelope drawn on the timeline: volume and pan of a track (audio) or of a bus, what it sends to a bus,
/// opacity (video), and the volume of a sound clip, which stands for the track wherever one is asked for.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum TrackEnv {
    Volume,
    Pan,
    /// In a project on six speakers: from the front, at the top, to behind who listens.
    Depth,
    Send(Id),
    Opacity,
    Clip,
}

/// Silence at the bottom of the volume envelope (−96 dB: zero gain for the engine).
const SILENCE_DB: f32 = -96.0;

impl TrackEnv {
    fn of(kind: Kind) -> &'static [TrackEnv] {
        match kind {
            Kind::Video => &[TrackEnv::Opacity],
            Kind::Audio => &[TrackEnv::Volume, TrackEnv::Pan, TrackEnv::Depth],
        }
    }

    fn name(self) -> &'static str {
        tr(match self {
            TrackEnv::Volume | TrackEnv::Clip => n_("Volume"),
            TrackEnv::Pan => n_("Pan"),
            TrackEnv::Depth => n_("Front / back"),
            TrackEnv::Send(_) => n_("Part sent"),
            TrackEnv::Opacity => n_("Opacity"),
        })
    }

    /// Its name, with that of the bus that gets what is sent.
    fn called(self, p: &Project) -> String {
        match self {
            TrackEnv::Send(to) => tr!("Part to “{name}”", name = p.bus(to).map_or("", |b| b.name.as_str())),
            _ => self.name().to_owned(),
        }
    }

    /// History label (saved in English: translate it with `tr` where it is shown).
    fn undo_label(self) -> &'static str {
        match self {
            TrackEnv::Volume => n_("Volume envelope"),
            TrackEnv::Pan => n_("Pan envelope"),
            TrackEnv::Depth => n_("Front / back envelope"),
            TrackEnv::Send(_) => n_("Level of a send"),
            TrackEnv::Opacity => n_("Opacity envelope"),
            TrackEnv::Clip => n_("Clip volume"),
        }
    }

    fn menu_label(self) -> &'static str {
        tr(match self {
            TrackEnv::Volume | TrackEnv::Clip => n_("Volume envelope\tV"),
            TrackEnv::Pan => n_("Pan envelope\tP"),
            TrackEnv::Depth => n_("Front / back envelope"),
            TrackEnv::Send(_) => n_("Part sent"),
            TrackEnv::Opacity => n_("Opacity envelope\tV"),
        })
    }

    fn color(self) -> Color32 {
        match self {
            TrackEnv::Volume | TrackEnv::Opacity => Color32::from_rgb(90, 170, 255),
            TrackEnv::Pan => Color32::from_rgb(255, 130, 90),
            TrackEnv::Depth => crate::around_ui::COLOR,
            TrackEnv::Send(_) => Color32::from_rgb(110, 214, 160),
            TrackEnv::Clip => volume::COLOR,
        }
    }

    /// In the Curves panel.
    fn what(self) -> What {
        match self {
            TrackEnv::Volume | TrackEnv::Clip => What::Volume,
            TrackEnv::Pan => What::Pan,
            TrackEnv::Depth => What::Depth,
            TrackEnv::Send(to) => What::Send(to),
            TrackEnv::Opacity => What::Opacity,
        }
    }

    fn default_value(self) -> f32 {
        match self {
            TrackEnv::Volume | TrackEnv::Pan | TrackEnv::Depth | TrackEnv::Send(_) | TrackEnv::Clip => 0.0,
            TrackEnv::Opacity => 1.0,
        }
    }

    /// Relative height of a value (0 at the bottom, 1 at the top). Volume: same scale as the
    /// mixer's faders; pan: left at the top, like Vegas.
    fn frac(self, v: f32) -> f32 {
        match self {
            TrackEnv::Volume | TrackEnv::Send(_) | TrackEnv::Clip => crate::mixer::pos_of(v),
            TrackEnv::Pan => 1.0 - (v.clamp(-1.0, 1.0) + 1.0) / 2.0,
            TrackEnv::Depth => 1.0 - v.clamp(0.0, 1.0),
            TrackEnv::Opacity => v.clamp(0.0, 1.0),
        }
    }

    /// The value `v` moved down by `by` (of the height of the band).
    fn moved(self, v: f32, by: f32, near: f32) -> f32 {
        if by == 0.0 { v } else { self.value_of_frac(self.frac(v) - by, near) }
    }

    /// Value of a relative height, snapped to round values (0 dB, center, 0 and 100 %) no farther
    /// than `near`.
    fn value_of_frac(self, f: f32, near: f32) -> f32 {
        let f = f.clamp(0.0, 1.0);
        let caught = |v: f32| (self.frac(v) - f).abs() <= near;
        match self {
            TrackEnv::Volume | TrackEnv::Send(_) | TrackEnv::Clip => {
                if f <= 0.005 {
                    return SILENCE_DB;
                }
                let db = crate::mixer::db_of(f);
                if db.abs() < 0.5 && caught(0.0) { 0.0 } else { (db * 10.0).round() / 10.0 }
            }
            TrackEnv::Pan => {
                let v = (1.0 - f) * 2.0 - 1.0;
                if v.abs() < 0.04 && caught(0.0) { 0.0 } else { (v * 100.0).round() / 100.0 }
            }
            TrackEnv::Depth => {
                let v = 1.0 - f;
                if v < 0.015 && caught(0.0) {
                    0.0
                } else if v > 0.985 && caught(1.0) {
                    1.0
                } else {
                    (v * 100.0).round() / 100.0
                }
            }
            TrackEnv::Opacity => {
                if f > 0.985 && caught(1.0) {
                    1.0
                } else if f < 0.015 && caught(0.0) {
                    0.0
                } else {
                    (f * 100.0).round() / 100.0
                }
            }
        }
    }

    fn text(self, v: f32) -> String {
        match self {
            TrackEnv::Volume | TrackEnv::Send(_) | TrackEnv::Clip if v <= -60.0 => "−∞ dB".to_owned(),
            TrackEnv::Volume | TrackEnv::Send(_) | TrackEnv::Clip => format!("{v:+.1} dB").replace('-', "−"),
            TrackEnv::Pan if v.abs() < 0.005 => tr!("center").to_owned(),
            TrackEnv::Pan if v < 0.0 => tr!("{value}% left", value = format!("{:.0}", -v * 100.0)),
            TrackEnv::Pan => tr!("{value}% right", value = format!("{:.0}", v * 100.0)),
            TrackEnv::Depth => crate::around_ui::depth_text(v),
            TrackEnv::Opacity => tr!("{value}%", value = format!("{:.0}", v * 100.0)),
        }
    }
}

/// Right-click on a track envelope: its point (`key`) or its line, at time `t`.
#[derive(Clone, Copy, Debug)]
struct EnvContext {
    kind: Kind,
    track: Id,
    env: TrackEnv,
    key: Option<usize>,
    t: Time,
}

/// Vertical band of the track envelopes: below the events' title bar (which stays free
/// for moving them and for their icons) down to the bottom of the track. All the row of a bus.
fn env_band(row: &Row) -> (f32, f32) {
    if row.is_bus() {
        return (row.top + 5.0, row.top + row.height - 6.0);
    }
    (row.top + STRIP_H + 4.0, row.top + row.height - 6.0)
}

fn env_y(env: TrackEnv, v: f32, top: f32, bottom: f32) -> f32 {
    bottom - env.frac(v) * (bottom - top)
}

fn track_env(p: &Project, kind: Kind, track: Id, env: TrackEnv) -> Option<&Envelope<f32>> {
    match (kind, env) {
        (Kind::Video, TrackEnv::Opacity) => p.video_tracks.iter().find(|t| t.id == track).map(|t| &t.opacity),
        (Kind::Audio, TrackEnv::Volume) if track == buses::MASTER => Some(&p.master_volume_db),
        (Kind::Audio, TrackEnv::Volume) => p.audio_tracks.iter().find(|t| t.id == track).map(|t| &t.volume_db).or_else(|| p.bus(track).map(|b| &b.volume_db)),
        (Kind::Audio, TrackEnv::Pan) => p.audio_tracks.iter().find(|t| t.id == track).map(|t| &t.pan).or_else(|| p.bus(track).map(|b| &b.pan)),
        (Kind::Audio, TrackEnv::Depth) => crate::around_ui::of(p, track).map(|(_, a)| &a.depth),
        (Kind::Audio, TrackEnv::Send(to)) => crate::buses_ui::sent(p, track, to).map(|s| &s.level_db),
        (Kind::Audio, TrackEnv::Clip) => edit::audio_event(p, track)?.volume.as_ref(),
        _ => None,
    }
}

fn track_env_mut(p: &mut Project, kind: Kind, track: Id, env: TrackEnv) -> Option<&mut Envelope<f32>> {
    match (kind, env) {
        (Kind::Video, TrackEnv::Opacity) => p.video_tracks.iter_mut().find(|t| t.id == track).map(|t| &mut t.opacity),
        (Kind::Audio, TrackEnv::Volume) if track == buses::MASTER => Some(&mut p.master_volume_db),
        (Kind::Audio, TrackEnv::Volume | TrackEnv::Pan) => {
            let (volume, pan) = match p.audio_tracks.iter_mut().find(|t| t.id == track) {
                Some(t) => (&mut t.volume_db, &mut t.pan),
                None => p.buses.iter_mut().find(|b| b.id == track).map(|b| (&mut b.volume_db, &mut b.pan))?,
            };
            Some(if env == TrackEnv::Pan { pan } else { volume })
        }
        (Kind::Audio, TrackEnv::Depth) => crate::around_ui::of_mut(p, track).map(|(_, a)| &mut a.depth),
        (Kind::Audio, TrackEnv::Send(to)) => crate::buses_ui::sent_mut(p, track, to).map(|s| &mut s.level_db),
        (Kind::Audio, TrackEnv::Clip) => edit::audio_event_mut(p, track).map(AudioEvent::volume_mut),
        _ => None,
    }
}

/// The value of an envelope at the instant `t` of the project.
fn env_value(p: &Project, kind: Kind, track: Id, env: TrackEnv, t: Time) -> Option<f32> {
    match env {
        TrackEnv::Clip => edit::audio_event(p, track).map(|e| e.volume_at(t - e.start)),
        _ => track_env(p, kind, track, env).map(|e| e.value_at(t)),
    }
}

/// Where the time of an envelope starts: at its clip, else with the project.
fn env_origin(p: &Project, env: TrackEnv, track: Id) -> Time {
    if env == TrackEnv::Clip { edit::audio_event(p, track).map_or(Time::ZERO, |e| e.start) } else { Time::ZERO }
}

fn track_id(p: &Project, kind: Kind, track: usize) -> Id {
    if kind == Kind::Video { p.video_tracks[track].id } else { p.audio_tracks[track].id }
}

/// The outline of a clip. While something is looked for, those that answer are lit, the others step
/// back.
fn outline_clip(painter: &egui::Painter, r: Rect, st: &State, id: Id, sel: bool) {
    let found = st.search.on().then(|| st.search.finds(id));
    if found == Some(false) {
        painter.rect_filled(r, 3.0, theme::faded(theme::BG, 0.62));
    }
    let line = match found {
        _ if sel => Stroke::new(2.0, theme::BRIGHT),
        Some(true) => Stroke::new(2.0, theme::MARK),
        _ => Stroke::new(1.0, theme::BG),
    };
    painter.rect_stroke(r, 3.0, line, StrokeKind::Inside);
}

/// The envelopes with points drawn on the track or the bus `id`: its own, then those of its clips.
fn envs_on(p: &Project, kind: Kind, id: Id) -> Vec<(Id, TrackEnv)> {
    let own = env_shown(p, kind, id).into_iter().map(|env| (id, env));
    let clips = p.audio_tracks.iter().find(|t| t.id == id).map_or(&[][..], |t| &t.events);
    own.chain(clips.iter().filter(|e| e.volume.is_some()).map(|e| (e.id, TrackEnv::Clip))).collect()
}

/// Envelopes shown on a track or a bus.
fn env_shown(p: &Project, kind: Kind, track: Id) -> Vec<TrackEnv> {
    match kind {
        Kind::Video => p.video_tracks.iter().find(|t| t.id == track).filter(|t| t.show_opacity).map(|_| vec![TrackEnv::Opacity]).unwrap_or_default(),
        Kind::Audio => {
            let list = |volume: bool, pan: bool, depth: bool, sends: &[Sent]| -> Vec<TrackEnv> {
                let own = [(volume, TrackEnv::Volume), (pan, TrackEnv::Pan), (depth && p.settings.is_around(), TrackEnv::Depth)].into_iter().filter(|e| e.0).map(|e| e.1);
                own.chain(sends.iter().filter(|s| s.show).map(|s| TrackEnv::Send(s.to))).collect()
            };
            if let Some(t) = p.audio_tracks.iter().find(|t| t.id == track) {
                list(t.show_volume, t.show_pan, t.around.show, &t.sends)
            } else if let Some(b) = p.bus(track) {
                list(b.show_volume, b.show_pan, b.around.show, &b.sends)
            } else {
                list(track == buses::MASTER && p.show_master, false, false, &[])
            }
        }
    }
}

/// Shows or hides an envelope (history step, as in Vegas).
fn set_env_shown(st: &mut State, kind: Kind, track: Id, env: TrackEnv, on: bool) {
    set_envs_shown(st, kind, &[track], env, on);
}

/// Same for several tracks of the same type, in a single history step.
fn set_envs_shown(st: &mut State, kind: Kind, tracks: &[Id], env: TrackEnv, on: bool) {
    // That of a bus is seen.
    st.hide_buses &= !(on && tracks.iter().any(|id| *id == buses::MASTER || st.doc.project.bus(*id).is_some()));
    st.doc.edit(if on { n_("Show envelope") } else { n_("Hide envelope") }, |p| tracks.iter().for_each(|id| show_env(p, kind, *id, env, on)));
}

/// An envelope of a track or of a bus is drawn, or no longer is.
fn show_env(p: &mut Project, kind: Kind, id: Id, env: TrackEnv, on: bool) {
    match (kind, env) {
        (Kind::Video, _) => p.video_tracks.iter_mut().filter(|t| t.id == id).for_each(|t| t.show_opacity = on),
        (_, TrackEnv::Send(to)) => crate::buses_ui::sent_mut(p, id, to).into_iter().for_each(|s| s.show = on),
        (_, TrackEnv::Depth) => crate::around_ui::of_mut(p, id).into_iter().for_each(|(_, a)| a.show = on),
        (_, TrackEnv::Volume) if id == buses::MASTER => p.show_master = on,
        _ => {
            let tracks = p.audio_tracks.iter_mut().filter(|t| t.id == id).map(|t| (&mut t.show_volume, &mut t.show_pan));
            for (volume, pan) in tracks.chain(p.buses.iter_mut().filter(|b| b.id == id).map(|b| (&mut b.show_volume, &mut b.show_pan))) {
                *(if env == TrackEnv::Pan { pan } else { volume }) = on;
            }
        }
    }
}

/// The lines of a menu that show the envelopes of a track or of a bus on the timeline: the one to show or to hide,
/// once clicked.
fn env_entries(ui: &mut egui::Ui, p: &Project, kind: Kind, id: Id) -> Option<(TrackEnv, bool)> {
    let own = TrackEnv::of(kind).iter().copied().filter(|env| (id != buses::MASTER || *env == TrackEnv::Volume) && (*env != TrackEnv::Depth || p.settings.is_around()));
    let sends = p.sends(id).unwrap_or_default().iter().map(|s| TrackEnv::Send(s.to));
    let shown = env_shown(p, kind, id);
    let mut out = None;
    for env in own.chain(sends) {
        let mut on = shown.contains(&env);
        let label = if let TrackEnv::Send(_) = env { theme::entry(&env.called(p)) } else { theme::entry(env.menu_label()) };
        if ui.checkbox(&mut on, label).clicked() {
            out = Some((env, on));
            ui.close();
        }
    }
    out
}

/// Audio tracks that carry the sound of video events: those of `groups` (a video imported with
/// sound is grouped with its audio event).
fn linked_audio_tracks(p: &Project, groups: &[Id]) -> Vec<Id> {
    p.audio_tracks.iter().filter(|t| t.events.iter().any(|e| e.group.is_some_and(|g| groups.contains(&g)))).map(|t| t.id).collect()
}

/// Groups of the events of a video track.
fn video_track_groups(p: &Project, track: usize) -> Vec<Id> {
    p.video_tracks.get(track).map_or(Vec::new(), |t| t.events.iter().filter_map(|e| e.group).collect())
}

/// P on a video track: the pan of the sound that goes with it (linked audio tracks).
fn toggle_linked_balance(st: &mut State, tracks: &[Id]) {
    let p = &st.doc.project;
    if tracks.is_empty() {
        st.status = tr!("This video has no linked audio: pan is set on an audio track (select it, then press {key})", key = keys::said(Cmd::BalanceEnvelope));
        return;
    }
    let on = !tracks.iter().all(|t| env_shown(p, Kind::Audio, *t).contains(&TrackEnv::Pan));
    let names: Vec<String> = p.audio_tracks.iter().filter(|t| tracks.contains(&t.id)).map(|t| tr!("“{name}”", name = t.name)).collect();
    set_envs_shown(st, Kind::Audio, tracks, TrackEnv::Pan, on);
    let list = names.join(", ");
    st.status = if on {
        tr!("Pan of the video's audio shown (track {tracks})  ·  drag the orange line: left at the top, right at the bottom", tracks = list)
    } else {
        tr!("Pan of the video's audio hidden (track {tracks})  ·  drag the orange line: left at the top, right at the bottom", tracks = list)
    };
}

/// V / P: shows or hides the volume envelope (opacity on a video track) or the pan envelope
/// of the selected track, or of the first selected event's track. On a video
/// track, P acts on the pan of its sound (linked audio tracks).
pub fn toggle_envelope(st: &mut State, pan: bool) {
    let p = &st.doc.project;
    if let Some(id) = buses::chosen(st) {
        let env = if pan { TrackEnv::Pan } else { TrackEnv::Volume };
        if pan && id == buses::MASTER {
            st.status = tr!("The master bus has no pan").into();
        } else {
            let on = !env_shown(p, Kind::Audio, id).contains(&env);
            set_env_shown(st, Kind::Audio, id, env, on);
            st.status = said_shown(env, on);
        }
        return;
    }
    let target = st.selected_track.or_else(|| st.selection.first().and_then(|id| edit::locate(p, *id)).map(|l| (l.kind, l.track)));
    let Some((kind, index)) = target else {
        st.status = tr!("Select a track (or one of its events) to show its envelope").into();
        return;
    };
    let env = match (kind, pan) {
        (Kind::Audio, false) => TrackEnv::Volume,
        (Kind::Audio, true) => TrackEnv::Pan,
        (Kind::Video, false) => TrackEnv::Opacity,
        (Kind::Video, true) => {
            // Selected video events: their sound; otherwise, that of the whole track.
            let groups = if st.selected_track.is_some() {
                video_track_groups(p, index)
            } else {
                st.selection.iter().filter_map(|id| edit::video_event(p, *id)).filter_map(|e| e.group).collect()
            };
            let tracks = linked_audio_tracks(p, &groups);
            toggle_linked_balance(st, &tracks);
            return;
        }
    };
    let track = match kind {
        Kind::Video => p.video_tracks.get(index).map(|t| t.id),
        Kind::Audio => p.audio_tracks.get(index).map(|t| t.id),
    };
    let Some(track) = track else { return };
    let on = !env_shown(p, kind, track).contains(&env);
    set_env_shown(st, kind, track, env, on);
    st.status = said_shown(env, on);
}

/// What was just shown or hidden, in the bar at the bottom.
fn said_shown(env: TrackEnv, on: bool) -> String {
    let envelope = tr(env.undo_label());
    if on {
        tr!("{envelope} shown  ·  drag the line: up / down · double-click: point · right-click: options", envelope = envelope)
    } else {
        tr!("{envelope} hidden  ·  drag the line: up / down · double-click: point · right-click: options", envelope = envelope)
    }
}

/// Tracks targeted by a track shortcut: the chosen track, otherwise those of the selected
/// events. Volume (`pan` = false): opacity on a video track. Pan: on a video track, that of the
/// audio tracks that carry its sound.
fn env_targets(st: &State, pan: bool) -> Vec<(Kind, Id, TrackEnv)> {
    let p = &st.doc.project;
    if let Some(id) = buses::chosen(st) {
        let env = if pan { TrackEnv::Pan } else { TrackEnv::Volume };
        return if pan && id == buses::MASTER { Vec::new() } else { vec![(Kind::Audio, id, env)] };
    }
    let mut tracks: Vec<(Kind, usize)> = match st.selected_track {
        Some(t) => vec![t],
        None => st.selection.iter().filter_map(|id| edit::locate(p, *id)).map(|l| (l.kind, l.track)).collect(),
    };
    tracks.sort_by_key(|(k, t)| (*k == Kind::Audio, *t));
    tracks.dedup();
    let mut out: Vec<(Kind, Id, TrackEnv)> = Vec::new();
    for (kind, index) in tracks {
        match (kind, pan) {
            (Kind::Video, false) => out.extend(p.video_tracks.get(index).map(|t| (Kind::Video, t.id, TrackEnv::Opacity))),
            (Kind::Audio, false) => out.extend(p.audio_tracks.get(index).map(|t| (Kind::Audio, t.id, TrackEnv::Volume))),
            (Kind::Audio, true) => out.extend(p.audio_tracks.get(index).map(|t| (Kind::Audio, t.id, TrackEnv::Pan))),
            (Kind::Video, true) => {
                let groups = if st.selected_track.is_some() {
                    video_track_groups(p, index)
                } else {
                    st.selection.iter().filter_map(|id| edit::video_event(p, *id)).filter(|e| p.video_tracks.get(index).is_some_and(|t| t.events.iter().any(|x| x.id == e.id))).filter_map(|e| e.group).collect()
                };
                out.extend(linked_audio_tracks(p, &groups).into_iter().map(|t| (Kind::Audio, t, TrackEnv::Pan)));
            }
        }
    }
    out.dedup();
    out
}

fn track_name(p: &Project, kind: Kind, track: Id) -> String {
    match kind {
        Kind::Video => p.video_tracks.iter().find(|t| t.id == track).map(|t| t.name.clone()),
        Kind::Audio if track == buses::MASTER => Some(tr!("Master").to_owned()),
        Kind::Audio => Some(crate::duck_ui::name_of(p, track)),
    }
    .unwrap_or_default()
}

/// Shift+V / Shift+P: removes the volume envelope (opacity for video) or pan envelope: its points
/// disappear (the normal value returns) and it is hidden. A fixed value (set at the
/// mixer) is kept: it is the track's fader.
pub fn remove_envelope(st: &mut State, pan: bool) {
    let targets = env_targets(st, pan);
    if targets.is_empty() {
        st.status = if pan { tr!("Select an audio track, or a video that has audio, to remove its pan").into() } else { tr!("Select a track (or one of its events) to remove its envelope").into() };
        return;
    }
    let env = targets[0].2;
    st.doc.edit(if pan { n_("Remove pan envelope") } else { n_("Remove envelope") }, |p| {
        for &(kind, track, env) in &targets {
            if let Some(e) = track_env_mut(p, kind, track, env) {
                if !e.is_constant() {
                    *e = Envelope::constant(env.default_value());
                }
            }
            show_env(p, kind, track, env, false);
        }
    });
    st.status = tr!("{envelope} removed", envelope = tr(env.undo_label()));
}

/// Ctrl+← / → (volume, or level of a video track) and Ctrl+Shift+← / → (pan) on the chosen
/// track: one notch more or less at the cursor's time, like its fader.
pub fn nudge_track(st: &mut State, pan: bool, dir: f32) {
    let targets = env_targets(st, pan);
    if targets.is_empty() {
        st.status = tr!("This video has no linked audio: pan is set on an audio track").into();
        return;
    }
    let (t, rate) = (st.cursor, st.doc.project.settings.frame_rate);
    let mut shown = Vec::new();
    st.doc.edit(if pan { n_("Pan") } else { n_("Track level") }, |p| {
        for &(kind, track, env) in &targets {
            let Some(e) = track_env_mut(p, kind, track, env) else { continue };
            let v = e.value_at(t);
            let v = match env {
                TrackEnv::Volume | TrackEnv::Send(_) | TrackEnv::Clip => (if v <= crate::mixer::FLOOR_DB && dir > 0.0 { crate::mixer::FLOOR_DB } else { v } + dir).clamp(SILENCE_DB, crate::mixer::TOP_DB),
                TrackEnv::Opacity | TrackEnv::Depth => (v + 0.05 * dir).clamp(0.0, 1.0),
                TrackEnv::Pan => (v + 0.05 * dir).clamp(-1.0, 1.0),
            };
            // Rounded to the notch: 1 dB, 5 %.
            let v = match env {
                TrackEnv::Volume | TrackEnv::Send(_) | TrackEnv::Clip if v > crate::mixer::FLOOR_DB => v.round(),
                TrackEnv::Volume | TrackEnv::Send(_) | TrackEnv::Clip => SILENCE_DB,
                _ => (v * 20.0).round() / 20.0,
            };
            crate::inspector::set_at(e, t, crate::inspector::half_frame(rate), v);
            shown.push(tr!("“{name}” {value}", name = track_name(p, kind, track), value = env.text(v)));
        }
    });
    st.status = tr!("{what}: {values}", what = if pan { tr!("Pan") } else { targets[0].2.name() }, values = shown.join(", "));
}

/// Menu of a track envelope: curve, round values, deleting a point; or, on the line, adding a
/// point, reset, hiding.
fn env_menu(ui: &mut egui::Ui, st: &mut State, c: EnvContext) {
    let Some(e) = track_env(&st.doc.project, c.kind, c.track, c.env).cloned() else {
        ui.close();
        return;
    };
    let rate = st.doc.project.settings.frame_rate;
    type Change = Box<dyn FnOnce(&mut Envelope<f32>)>;
    let mut change: Option<Change> = None;
    let mut hide = false;
    match c.key.and_then(|i| e.keys().get(i).cloned().map(|k| (i, k))) {
        Some((i, key)) => {
            ui.label(egui::RichText::new(tr!("Point · {envelope} {value} · {time}", envelope = c.env.called(&st.doc.project), value = c.env.text(key.value), time = rate.timecode(env_origin(&st.doc.project, c.env, c.track) + key.time))).strong());
            ui.separator();
            if i + 1 < e.keys().len() {
                ui.label(egui::RichText::new(tr!("Curve to next point")).weak());
                match curve_rows(ui, &e, i, &mut st.shapes) {
                    Some(Shaped::With(cv)) => change = Some(Box::new(move |env| env.set_curve(i, cv))),
                    Some(Shaped::ByHand) => shape_by_hand(ui, st, c.track, c.env.what()),
                    None => {}
                }
                ui.separator();
            }
            let presets: Vec<(String, f32)> = match c.env {
                TrackEnv::Volume | TrackEnv::Send(_) | TrackEnv::Clip => vec![("0 dB".to_owned(), 0.0), ("−6 dB".to_owned(), -6.0), ("−12 dB".to_owned(), -12.0), (tr!("Silence (−∞)").to_owned(), SILENCE_DB)],
                TrackEnv::Pan => vec![(tr!("Center").to_owned(), 0.0), (tr!("Left").to_owned(), -1.0), (tr!("Right").to_owned(), 1.0)],
                TrackEnv::Depth => vec![(tr!("In front").to_owned(), 0.0), (tr!("Beside").to_owned(), 0.5), (tr!("Behind").to_owned(), 1.0)],
                TrackEnv::Opacity => vec![(tr!("{value}%", value = 100), 1.0), (tr!("{value}%", value = 50), 0.5), (tr!("{value}% (invisible)", value = 0), 0.0)],
            };
            for (label, v) in presets {
                if ui.button(label).clicked() {
                    let t = key.time;
                    change = Some(Box::new(move |env| {
                        env.move_key(i, t, v);
                    }));
                }
            }
            ui.separator();
            if ui.add_enabled(e.keys().len() > 1, egui::Button::new(tr!("Delete point"))).clicked() {
                change = Some(Box::new(move |env| {
                    env.remove(i);
                }));
            }
            if c.env == TrackEnv::Clip && volume::menu(ui, st, c.track) {
                ui.close();
            }
        }
        None => {
            let origin = env_origin(&st.doc.project, c.env, c.track);
            ui.label(egui::RichText::new(format!("{} {}", c.env.called(&st.doc.project), c.env.text(e.value_at(c.t - origin)))).strong());
            if let Some(i) = part_at(&e, c.t - origin) {
                ui.weak(tr!("Curve between these two points"));
                match curve_rows(ui, &e, i, &mut st.shapes) {
                    Some(Shaped::With(cv)) => change = Some(Box::new(move |env| env.set_curve(i, cv))),
                    Some(Shaped::ByHand) => shape_by_hand(ui, st, c.track, c.env.what()),
                    None => {}
                }
            }
            ui.separator();
            let t = (env_pace(c.kind, rate).0.land(&st.doc.project.settings, Time::ZERO, c.t, false) - origin).max(Time::ZERO);
            if ui.button(crate::theme::entry(tr!("Add point here\tdouble-click"))).clicked() {
                change = Some(Box::new(move |env| edit::add_key_keeping_value(env, t)));
            }
            let default = c.env.default_value();
            if ui.add_enabled(!e.is_constant() || e.keys()[0].value != default, egui::Button::new(tr!("Reset (no points)"))).clicked() {
                change = Some(Box::new(move |env| *env = Envelope::constant(default)));
            }
            if c.env == TrackEnv::Clip {
                if volume::menu(ui, st, c.track) {
                    ui.close();
                }
            } else if ui.button(tr!("Hide envelope")).on_hover_text(tr!("It keeps working; {volume} or {balance} (or the track header menu) shows it again", volume = keys::said(Cmd::VolumeEnvelope), balance = keys::said(Cmd::BalanceEnvelope))).clicked() {
                hide = true;
            }
        }
    }
    if let Some(f) = change {
        st.doc.edit(c.env.undo_label(), |p| {
            if let Some(env) = track_env_mut(p, c.kind, c.track, c.env) {
                f(env);
            }
        });
        ui.close();
    }
    if hide {
        set_env_shown(st, c.kind, c.track, c.env, false);
        ui.close();
    }
}

impl Timeline {
    /// Point or line of a track envelope shown under `p` (the nearest point
    /// first).
    fn env_zone(&self, project: &Project, row: &Row, lane_left: f32, p: Pos2) -> Option<Zone> {
        let shown = env_shown(project, row.kind, row.id);
        if shown.is_empty() || p.x < lane_left || !self.show_envs {
            return None;
        }
        let (top, bottom) = env_band(row);
        let mut best: Option<(f32, Zone)> = None;
        for &env in &shown {
            let Some(e) = track_env(project, row.kind, row.id, env) else { continue };
            for (i, k) in e.keys().iter().enumerate() {
                let d = pos2(self.x_of(lane_left, secs(k.time)), env_y(env, k.value, top, bottom)).distance(p);
                if d <= 6.0 && best.is_none_or(|(bd, _)| d < bd) {
                    best = Some((d, Zone::EnvKey(env, i)));
                }
            }
        }
        if best.is_none() {
            for &env in &shown {
                let Some(e) = track_env(project, row.kind, row.id, env) else { continue };
                let d = line_distance(|x| env_y(env, e.value_at(Time::from_seconds(self.t_of(lane_left, x).max(0.0))), top, bottom), p);
                if d <= 4.0 && best.is_none_or(|(bd, _)| d < bd) {
                    best = Some((d, Zone::EnvLine(env)));
                }
            }
        }
        best.map(|(_, z)| z)
    }

    /// Envelopes shown on a track, over its events: line, points, and the value
    /// at the left edge.
    fn paint_track_envs(&self, painter: &egui::Painter, project: &Project, row: &Row, lane_left: f32, hover: Option<Hit>) {
        let shown = env_shown(project, row.kind, row.id);
        if shown.is_empty() || !self.show_envs {
            return;
        }
        let clip = painter.clip_rect();
        let (a, b) = (lane_left.max(clip.left()), clip.right());
        if b <= a {
            return;
        }
        let (top, bottom) = env_band(row);
        let hover_zone = hover.filter(|h| h.id == row.id).map(|h| h.zone);
        let dragged = match self.drag {
            Drag::EnvKey { track, env, index, .. } if track == row.id => Some((env, index)),
            _ => None,
        };
        let mut label_x = a + 6.0;
        for env in shown {
            let Some(e) = track_env(project, row.kind, row.id, env) else { continue };
            let color = env.color();
            let mut pts = Vec::new();
            let mut x = a;
            loop {
                let t = Time::from_seconds(self.t_of(lane_left, x).max(0.0));
                pts.push(pos2(x, env_y(env, e.value_at(t), top, bottom)));
                if x >= b {
                    break;
                }
                x = (x + 2.0).min(b);
            }
            let hot_line = hover_zone == Some(Zone::EnvLine(env)) || matches!(self.drag, Drag::EnvLine { track, env: de, .. } if track == row.id && de == env);
            painter.add(egui::Shape::line(pts.clone(), Stroke::new(4.0, Color32::from_black_alpha(90))));
            painter.add(egui::Shape::line(pts, Stroke::new(if hot_line { 2.5 } else { 1.5 }, color)));
            for (i, k) in e.keys().iter().enumerate() {
                let kx = self.x_of(lane_left, secs(k.time));
                if kx < a - 6.0 || kx > b + 6.0 {
                    continue;
                }
                let hot = hover_zone == Some(Zone::EnvKey(env, i)) || dragged == Some((env, i));
                let selected = self.env_sel.contains(&EnvPoint { kind: row.kind, track: row.id, env, index: i });
                let side = if hot || selected { 9.0 } else { 7.0 };
                let r = Rect::from_center_size(pos2(kx, env_y(env, k.value, top, bottom)), vec2(side, side));
                painter.rect_filled(r, 1.0, if hot { Color32::WHITE } else if selected { HANDLE } else { color });
                painter.rect_stroke(r, 1.0, Stroke::new(1.0, Color32::BLACK), StrokeKind::Outside);
                if selected {
                    painter.rect_stroke(r.expand(2.0), 2.0, Stroke::new(1.5, HANDLE), StrokeKind::Outside);
                }
            }
            // Value at the left edge, on the line (above, or below near the top).
            let v = e.value_at(Time::from_seconds(self.t_of(lane_left, a).max(0.0)));
            let y = env_y(env, v, top, bottom);
            let text = format!("{} {}", env.called(project), env.text(v));
            let galley = painter.layout_no_wrap(text, theme::font(theme::TINY), color);
            let above = y - galley.size().y - 3.0;
            let pos = pos2(label_x, if above > top - 2.0 { above } else { y + 4.0 });
            label_x += galley.size().x + 14.0;
            painter.rect_filled(Rect::from_min_size(pos - vec2(3.0, 1.0), galley.size() + vec2(6.0, 2.0)), 3.0, Color32::from_black_alpha(150));
            painter.galley(pos, galley, color);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_clip_aims_at_a_track_or_at_a_new_one() {
        let row = |kind, track, top, height| Row { kind, track, id: Id(track as u64), top, height };
        let rows = [row(Kind::Video, 0, 100.0, 60.0), row(Kind::Video, 1, 160.0, 60.0), row(Kind::Audio, 0, 220.0, 50.0)];
        let aimed = |kind, y| aimed_track(&rows, (270.0, if kind == Kind::Video { 2 } else { 1 }), kind, y);
        assert_eq!([aimed(Kind::Video, 120.0), aimed(Kind::Video, 200.0), aimed(Kind::Audio, 230.0)], [Some(0), Some(1), Some(0)]);
        // Tracks of the other type: the clip stays on its own.
        assert_eq!([aimed(Kind::Video, 230.0), aimed(Kind::Audio, 120.0), aimed(Kind::Audio, 50.0)], [None, None, None]);
        // Below them all, a new one; above the first pictures too, a little further than their edge.
        assert_eq!([aimed(Kind::Video, 300.0), aimed(Kind::Audio, 300.0)], [Some(2), Some(1)]);
        assert_eq!([aimed(Kind::Video, 95.0), aimed(Kind::Video, 80.0)], [Some(0), Some(-1)]);
    }

    #[test]
    fn the_bar_of_the_tracks_shows_the_part_in_sight() {
        // A third in sight: at the top, in the middle, at the bottom.
        assert_eq!([0.0, 300.0, 600.0].map(|s| thumb(300.0, 300.0, 600.0, s)), [(0.0, 100.0), (100.0, 100.0), (200.0, 100.0)]);
        // A hundred tracks: still wide enough to be held, and it reaches the end.
        assert_eq!(thumb(300.0, 300.0, 6000.0, 6000.0), (276.0, 24.0));
        // A timeline that has no height left.
        assert_eq!((thumb(10.0, 10.0, 500.0, 80.0), thumb(-5.0, -5.0, 500.0, 0.0)), ((0.0, 10.0), (0.0, 0.0)));
    }

    #[test]
    fn the_volume_line_leaves_the_clip_to_the_other_actions() {
        let (line, none) = (Zone::EnvLine(TrackEnv::Clip), egui::Modifiers::NONE);
        assert_eq!(volume_or_body(line, Tool::Normal, Mode::Normal, none), line);
        assert_eq!(volume_or_body(line, Tool::Normal, Mode::Normal, egui::Modifiers::CTRL), line);
        assert_eq!(volume_or_body(line, Tool::Envelope, Mode::Normal, none), line);
        assert_eq!(volume_or_body(line, Tool::Normal, Mode::Normal, egui::Modifiers::ALT), Zone::Body);
        assert_eq!(volume_or_body(line, Tool::Selection, Mode::Normal, none), Zone::Body);
        assert_eq!(volume_or_body(Zone::EnvLine(TrackEnv::Volume), Tool::Normal, Mode::Normal, egui::Modifiers::ALT), Zone::EnvLine(TrackEnv::Volume));
    }

    #[test]
    fn the_velocity_line_has_no_corner_at_normal_speed() {
        let y = |v: f64| vel_y(v, 0.0, 1000.0);
        assert_eq!([y(-1.0), y(1.0), y(10.0)].map(|y| y.round()), [1000.0, 500.0, 0.0]);
        // As steep just above 100 % as just below, and never flat.
        let slope = |v: f64| (y(v) - y(v + 0.01)) as f64 / 0.01;
        assert!((slope(1.0) / slope(0.98) - 1.0).abs() < 0.02, "{} {}", slope(1.0), slope(0.98));
        assert!((0..1099).all(|i| slope(-1.0 + i as f64 / 100.0) > 10.0));
        // The mouse finds the speed drawn under it.
        for v in [-0.7, 0.35, 1.3, 2.5, 6.0, 9.5] {
            assert!((vel_from_y(y(v), 0.0, 1000.0, f32::INFINITY) - v).abs() < 0.011, "{v}");
        }
    }

    #[test]
    fn a_steep_line_is_found_beside_it_too() {
        // 300 pixels up in 3: a pixel aside, the line is far above or below.
        let steep = |x: f32| (100.0 * (x - 50.0)).clamp(0.0, 300.0);
        assert!(line_distance(steep, pos2(52.5, 150.0)) < 2.0 && (steep(52.5) - 150.0).abs() > 90.0);
        assert!(line_distance(steep, pos2(70.0, 150.0)) > 4.0);
        let flat = |_: f32| 20.0;
        assert_eq!((line_distance(flat, pos2(0.0, 23.0)), line_distance(flat, pos2(0.0, 26.0))), (3.0, 6.0));
    }

    #[test]
    fn a_part_of_an_envelope_is_between_two_of_its_points() {
        let s = Time::from_seconds;
        let env = Envelope::constant(1.0f64).key(s(1.0), 2.0, Curve::Linear).key(s(3.0), 0.5, Curve::Hold);
        assert_eq!([0.0, 0.5, 1.0, 2.9, 3.0, 9.0].map(|t| part_at(&env, s(t))), [Some(0), Some(0), Some(1), Some(1), None, None]);
        assert_eq!(part_at(&env.shifted(s(1.0)), s(0.5)), None, "before the first one");
        assert_eq!(part_at(&Envelope::constant(1.0f64), s(1.0)), None);
    }

    #[test]
    fn the_icons_of_a_clip_give_way_to_its_name() {
        let ctx = egui::Context::default();
        let _ = ctx.run_ui(egui::RawInput::default(), |ui| {
            let icons = event_icons(0.0, 130.0, 0.0).expect("wide enough");
            let shown = |lit, name, hot| icons_shown(ui.painter(), icons, lit, 0.0, name, hot).map(|r| r.is_some());
            let long = "A name too long for its clip";
            assert_eq!(shown([false; 3], "Clip", false), [true; 3]);
            assert_eq!(shown([false; 3], long, false), [false; 3]);
            // What says something stays, and the mouse brings all of them back, where they were.
            assert_eq!(shown([false, false, true], long, false), [false, false, true]);
            assert_eq!(icons_shown(ui.painter(), icons, [false; 3], 0.0, long, true), icons.map(Some));
        });
    }

    #[test]
    fn track_envelope_heights_round_trip_and_snap() {
        for (env, values) in [
            (TrackEnv::Volume, &[-40.0, -12.0, -6.0, -3.5, 0.0, 4.0, 12.0][..]),
            (TrackEnv::Pan, &[-1.0, -0.5, 0.0, 0.25, 1.0][..]),
            (TrackEnv::Depth, &[0.0, 0.3, 0.64, 1.0][..]),
            (TrackEnv::Opacity, &[0.0, 0.3, 0.64, 1.0][..]),
        ] {
            for &v in values {
                let back = env.value_of_frac(env.frac(v), 1.0);
                assert!((back - v).abs() < 0.11, "{env:?} {v} → {back}");
            }
            // Higher = louder / more opaque; pan goes up toward the left, and what is in front is above what is behind.
            let (lo, hi) = (env.frac(values[0]), env.frac(values[values.len() - 1]));
            assert!(if matches!(env, TrackEnv::Pan | TrackEnv::Depth) { lo > hi } else { lo < hi });
        }
        // The bottom of the volume envelope is silence; 0 dB, the center, 100 % snap.
        assert_eq!(TrackEnv::Volume.value_of_frac(0.0, 1.0), SILENCE_DB);
        assert_eq!(TrackEnv::Volume.value_of_frac(crate::mixer::pos_of(0.3), 1.0), 0.0);
        assert_eq!(TrackEnv::Pan.value_of_frac(0.51, 1.0), 0.0);
        assert_eq!(TrackEnv::Opacity.value_of_frac(0.99, 1.0), 1.0);
        assert_eq!(TrackEnv::Volume.text(SILENCE_DB), "−∞ dB");
        assert_eq!(TrackEnv::Pan.text(-0.74), "74% left");
    }

    /// The demo project in a timeline, and the mouse on it.
    pub(super) struct Hand {
        ctx: egui::Context,
        pub(super) t: Timeline,
        pub(super) st: State,
        pub(super) time: f64,
        keys: egui::Modifiers,
        /// The texts drawn over everything in the last frame.
        tips: Vec<String>,
    }

    impl Hand {
        pub(super) fn new() -> Hand {
            let ctx = egui::Context::default();
            crate::grip::install(&ctx, false);
            let st = State::new(rveg_engine::Document::new(rveg_engine::demo::build()));
            let mut h = Hand { ctx, t: Timeline { px_per_sec: 200.0, ..Timeline::default() }, st, time: 0.0, keys: Default::default(), tips: Vec::new() };
            h.frame(vec![]);
            h
        }

        pub(super) fn frame(&mut self, mut events: Vec<egui::Event>) {
            self.time += 0.016;
            events.insert(0, egui::Event::ModifiersChanged(self.keys));
            let input = egui::RawInput { screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1400.0, 900.0))), time: Some(self.time), events, ..Default::default() };
            let (t, st) = (&mut self.t, &mut self.st);
            let out = self.ctx.clone().run_ui(input, |ui| t.show(ui, st));
            self.tips = out.shapes.iter().rev().map_while(|s| match &s.shape {
                egui::Shape::Text(t) => Some(t.galley.text().to_owned()),
                egui::Shape::Rect(_) => Some(String::new()),
                _ => None,
            }).filter(|t| !t.is_empty()).collect();
        }

        pub(super) fn to(&mut self, p: Pos2) {
            self.frame(vec![egui::Event::PointerMoved(p)]);
        }

        pub(super) fn button(&mut self, pos: Pos2, pressed: bool) {
            self.frame(vec![egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers: self.keys }]);
        }

        fn key(&mut self, key: egui::Key) {
            for pressed in [true, false] {
                self.frame(vec![egui::Event::Key { key, physical_key: None, pressed, repeat: false, modifiers: self.keys }]);
            }
        }

        /// The middle of the number of the marker `i`, its place from the left.
        fn flag(&self, i: usize) -> Pos2 {
            let id = self.st.doc.project.markers[i].id;
            let f = self.t.flags.iter().find(|f| f.id == id).expect("in sight");
            pos2(f.whole.left() + 5.0, f.whole.center().y)
        }

        /// A click, long after what was done before.
        pub(super) fn click(&mut self, p: Pos2) {
            self.time += 1.0;
            self.to(p);
            self.frame(vec![]);
            self.button(p, true);
            self.button(p, false);
        }

        /// The places of the markers that are chosen, from the left.
        fn chosen(&self) -> Vec<usize> {
            let mut all: Vec<usize> = self.st.markers.chosen.iter().map(|id| self.st.doc.project.marker_number(*id).unwrap() - 1).collect();
            all.sort();
            all
        }

        /// Pressed there, and held long enough not to be a click that trembles.
        pub(super) fn press(&mut self, p: Pos2) {
            self.to(p);
            self.frame(vec![]);
            self.button(p, true);
            self.time += 0.25;
            self.frame(vec![]);
        }

        /// The clip that shows the test pattern, its row, and the left of the tracks.
        fn clip(&self) -> (Id, Row, f32) {
            let g = self.t.geom.as_ref().unwrap();
            (self.st.doc.project.video_tracks[1].events[0].id, *g.rows.iter().find(|r| r.kind == Kind::Video && r.track == 1).unwrap(), g.lane_left)
        }

        fn velocity(&self, i: usize) -> (Time, f64) {
            let k = edit::velocity(&self.st.doc.project, self.clip().0).unwrap().keys()[i].clone();
            (k.time, k.value)
        }

        /// Where the velocity point `i` is drawn.
        fn point(&self, i: usize) -> Pos2 {
            let ((id, row, left), (time, v)) = (self.clip(), self.velocity(i));
            let (top, bottom) = vel_band(&row);
            pos2(self.t.x_of(left, secs(edit::span(&self.st.doc.project, id).unwrap().0 + time)), vel_y(v, top, bottom))
        }
    }

    #[test]
    fn a_velocity_point_leaves_by_one_pixel() {
        // At 100 %, where a magnet holds what comes: taken on its middle, then on its side.
        for beside in [vec2(0.0, 0.0), vec2(3.0, 2.0), vec2(-3.0, -3.0)] {
            let mut h = Hand::new();
            let (from, was) = (h.point(1), h.velocity(1));
            assert_eq!(was.1, 1.0);
            h.press(from + beside);
            assert_eq!(h.velocity(1), was, "pressed {beside} beside");
            for (down, across) in [(1.0, 0.0), (2.0, 0.0), (5.0, 0.0), (5.0, 7.0), (-1.0, 0.0)] {
                h.to(from + beside + vec2(across, down));
                let by = h.point(1) - from;
                assert!((by.y - down).abs() < 0.8 && by.y * down > 0.0, "{beside}: moved by {down}, it went by {by}");
                // On the frames of the project, 6.7 px apart.
                assert!((by.x - across).abs() < 3.5, "{beside}: moved by {across}, it went by {by}");
            }
            // And back where it was taken.
            h.to(from + beside);
            assert_eq!(h.velocity(1), was, "back, {beside} beside");
            h.button(from + beside, false);
        }
    }

    #[test]
    fn a_double_click_on_a_velocity_point_still_works() {
        let mut h = Hand::new();
        let at = h.point(4);
        assert_eq!(h.velocity(4).1, 4.0);
        h.to(at);
        h.frame(vec![]);
        h.button(at, true);
        h.to(at + vec2(0.0, 1.0));
        h.button(at + vec2(0.0, 1.0), false);
        h.button(at + vec2(1.0, 1.0), true);
        h.button(at + vec2(1.0, 1.0), false);
        h.frame(vec![]);
        assert_eq!(h.velocity(4).1, 1.0);
        assert_eq!(edit::velocity(&h.st.doc.project, h.clip().0).unwrap().keys().len(), 9);
    }

    #[test]
    fn an_edge_leaves_the_place_that_holds_it() {
        // The end of the last clip, with the playhead right on it.
        let length = |h: &Hand| h.st.doc.project.video_tracks[1].events.last().unwrap().length;
        for beside in [-5.0, -2.0, 0.0] {
            let mut h = Hand::new();
            let (_, row, left) = h.clip();
            let end = h.st.doc.project.video_tracks[1].events.last().unwrap().end();
            h.t.scroll = 8.0;
            h.st.set_cursor(end);
            h.frame(vec![]);
            let was = length(&h);
            let at = pos2(h.t.x_of(left, secs(end)) + beside, row.top + row.height * 0.6);
            h.press(at);
            assert_eq!(length(&h), was, "pressed {beside} beside");
            h.to(at - vec2(2.0, 0.0));
            assert_eq!(length(&h), was, "less than half a frame");
            h.to(at - vec2(5.0, 0.0));
            assert_eq!(h.st.doc.project.settings.frame_rate.frame_at(was - length(&h)), 1, "{beside} beside");
            h.button(at - vec2(5.0, 0.0), false);
        }
    }

    #[test]
    fn a_clip_is_clicked_without_moving_it_and_dragged_from_where_it_is() {
        let mut h = Hand::new();
        let (_, row, left) = h.clip();
        let start = |h: &Hand| h.st.doc.project.video_tracks[0].events[0].start;
        let titles = *h.t.geom.as_ref().unwrap().rows.iter().find(|r| r.kind == Kind::Video && r.track == 0).unwrap();
        assert!(row.top > titles.top);
        let at = pos2(h.t.x_of(left, 1.0), titles.top + titles.height * 0.6);
        let was = start(&h);
        h.press(at);
        h.to(at + vec2(1.0, 1.0));
        h.button(at + vec2(1.0, 1.0), false);
        assert_eq!(start(&h), was, "clicked");
        // The click brought the playhead there, and it would be what is taken.
        let at = at + vec2(60.0, 0.0);
        h.time += 1.0;
        h.press(at);
        h.to(at + vec2(7.0, 0.0));
        let by = secs(start(&h) - was) * 200.0;
        assert!(by > 0.0 && (by - 7.0).abs() < 3.5, "dragged by 7 px, it went by {by}");
        h.button(at + vec2(7.0, 0.0), false);
        // Escape, while it is held: back where it was, and the release does nothing more.
        let (was, at) = (start(&h), at + vec2(7.0, 0.0));
        h.time += 1.0;
        h.press(at);
        h.to(at + vec2(50.0, 0.0));
        assert_ne!(start(&h), was);
        h.key(egui::Key::Escape);
        h.to(at + vec2(90.0, 0.0));
        h.button(at + vec2(90.0, 0.0), false);
        h.frame(vec![]);
        assert_eq!(start(&h), was, "given up");
    }

    /// The markers of the demo project in sight: 3.25, 4.5, 6.25 s.
    fn on_markers() -> Hand {
        let mut h = Hand::new();
        h.t.scroll = 2.5;
        h.st.set_cursor(Time::ZERO);
        h.frame(vec![]);
        h
    }

    #[test]
    fn a_click_on_a_flag_chooses_its_marker() {
        let mut h = on_markers();
        h.st.selection = vec![h.clip().0];
        h.click(h.flag(1));
        assert_eq!((h.chosen(), h.st.cursor, h.st.selection.len()), (vec![1], Time::from_seconds(4.5), 0));
        // With Ctrl, one more, then one less, and the cursor stays.
        h.keys = egui::Modifiers::CTRL;
        h.click(h.flag(0));
        assert_eq!((h.chosen(), h.st.cursor), (vec![0, 1], Time::from_seconds(4.5)));
        h.click(h.flag(1));
        assert_eq!(h.chosen(), [0]);
        // With Shift, all of them from the last one clicked.
        h.keys = egui::Modifiers::NONE;
        h.click(h.flag(0));
        h.keys = egui::Modifiers::SHIFT;
        h.click(h.flag(2));
        assert_eq!((h.chosen(), h.st.cursor), (vec![0, 1, 2], Time::from_seconds(3.25)));
        // Beside, on the ruler: the cursor goes there, they stay chosen. In the tracks, they no longer are.
        h.keys = egui::Modifiers::NONE;
        let beside = h.flag(0) - vec2(40.0, 0.0);
        h.click(beside);
        assert_eq!(h.chosen().len(), 3);
        assert!(h.st.cursor < Time::from_seconds(3.25));
        let (_, row, _) = h.clip();
        h.click(pos2(beside.x, row.top + row.height * 0.6));
        assert_eq!(h.chosen(), [0usize; 0]);
        assert!(!h.st.selection.is_empty());
    }

    #[test]
    fn markers_follow_the_mouse_together() {
        let times = |h: &Hand| h.st.doc.project.markers.iter().map(|m| m.time.seconds()).collect::<Vec<_>>();
        let mut h = on_markers();
        let was = times(&h);
        h.click(h.flag(0));
        h.keys = egui::Modifiers::CTRL;
        h.click(h.flag(1));
        h.keys = egui::Modifiers::NONE;
        h.time += 1.0;
        let at = h.flag(1);
        h.press(at);
        assert_eq!(times(&h), was, "pressed");
        // By one frame as soon as the mouse is on it, from there and back.
        let frame = h.st.doc.project.settings.frame_rate.frame_duration().seconds();
        for by in [frame, 0.5, -0.4, 0.0] {
            h.to(at + vec2((by * 200.0) as f32, 0.0));
            let now = times(&h);
            assert!((now[0] - was[0] - by).abs() < frame && (now[1] - was[1] - by).abs() < frame, "{by}: {now:?}");
            assert!((now[1] - now[0] - (was[1] - was[0])).abs() < 1e-9 && now[2..] == was[2..], "{by}: {now:?}");
        }
        h.to(at + vec2(100.0, 0.0));
        for i in 0..5 {
            assert_eq!(h.tips[0], "00:00:05:00  (+00:00:00:15)", "{i} frames later");
            h.time += 0.3;
            h.frame(vec![]);
        }
        h.button(at + vec2(100.0, 0.0), false);
        assert_eq!(times(&h)[..2], [3.75, 5.0]);
        assert_eq!(h.chosen(), [0, 1]);
        // One step back undoes it all.
        h.st.doc.undo();
        assert_eq!(times(&h), was);
        // And Escape, while it moves.
        h.frame(vec![]);
        h.time += 1.0;
        h.press(at);
        h.to(at + vec2(60.0, 0.0));
        assert_ne!(times(&h), was);
        h.key(egui::Key::Escape);
        h.button(at + vec2(60.0, 0.0), false);
        assert_eq!(times(&h), was);
    }

    #[test]
    fn the_ends_of_a_marker_are_dragged() {
        let spans = |h: &Hand| h.st.doc.project.markers.iter().map(|m| (m.time.seconds(), m.end().seconds())).collect::<Vec<_>>();
        let mut h = on_markers();
        h.st.snapping = false;
        let (was, id) = (spans(&h), h.st.doc.project.markers[1].id);
        let drag = |h: &mut Hand, from: Pos2, to: Pos2| {
            h.time += 1.0;
            h.press(from);
            h.to(to);
            h.frame(vec![]);
            let tip = h.tips.first().cloned().unwrap_or_default();
            h.button(to, false);
            h.frame(vec![]);
            tip
        };
        // With Alt, a marker that marks a moment is made to last; 200 px are a second.
        h.keys = egui::Modifiers::ALT;
        let at = h.flag(1);
        assert_eq!(drag(&mut h, at, at + vec2(400.0, 0.0)), "00:00:06:15  (00:00:02:00)");
        assert_eq!((spans(&h)[1], h.chosen()), ((4.5, 6.5), vec![1]));
        // Its end is taken by itself then, a little beside: it does not jump, and follows from there.
        h.keys = egui::Modifiers::NONE;
        let end = |h: &Hand| h.t.ends.iter().find(|e| e.0 == id).expect("its end").1.center();
        let at = end(&h) + vec2(3.0, 0.0);
        drag(&mut h, at, at);
        assert_eq!(spans(&h)[1], (4.5, 6.5));
        drag(&mut h, at, at - vec2(100.0, 0.0));
        assert_eq!(spans(&h)[..3], [was[0], (4.5, 6.0), was[2]]);
        // What it goes over is left to the cursor, and to the other flags.
        let over = pos2(end(&h).x - 20.0, end(&h).y);
        assert!(over.x > h.t.flags.iter().find(|f| f.id == id).unwrap().whole.right());
        h.click(over);
        assert!((h.st.cursor.seconds() - 5.9).abs() < 0.04, "{:?}", h.st.cursor);
        let other = h.flag(0);
        h.click(other);
        assert_eq!(h.chosen(), [0]);
        // A click on its end goes there. By its flag, all of it moves; with Alt, its start alone.
        let p = end(&h);
        h.click(p);
        assert_eq!((h.chosen(), h.st.cursor.seconds()), (vec![1], 6.0));
        let at = h.flag(1);
        drag(&mut h, at, at + vec2(100.0, 0.0));
        assert_eq!(spans(&h)[1], (5.0, 6.5));
        h.keys = egui::Modifiers::ALT;
        let at = h.flag(1);
        drag(&mut h, at, at - vec2(100.0, 0.0));
        assert_eq!(spans(&h)[1], (4.5, 6.5));
        // Back over its start: a moment again. Each gesture is one step back.
        h.keys = egui::Modifiers::NONE;
        let p = end(&h);
        drag(&mut h, p, p - vec2(600.0, 0.0));
        assert_eq!(spans(&h)[1], (4.5, 4.5));
        assert!(h.t.ends.is_empty());
        for _ in 0..5 {
            h.st.doc.undo();
        }
        assert_eq!(spans(&h), was);
    }

    #[test]
    fn a_marker_catches_by_its_end_too() {
        let mut h = on_markers();
        assert!(h.st.snapping);
        let (first, second) = (h.st.doc.project.markers[0].id, h.st.doc.project.markers[1].time);
        h.st.doc.edit("test", |p| {
            // On a picture, as those that are put with the key.
            p.markers[0].time = Time::from_seconds(3.2);
            markers::pull(p, first, markers::Edge::End, Time::from_seconds(4.0));
        });
        h.frame(vec![]);
        // 97 px instead of 100: its end is at the start of the next one.
        h.time += 1.0;
        let at = h.flag(0);
        h.press(at);
        h.to(at + vec2(97.0, 0.0));
        h.to(at + vec2(97.0, 0.0));
        h.button(at + vec2(97.0, 0.0), false);
        assert_eq!(h.st.doc.project.marker(first).unwrap().end(), second);
    }

    #[test]
    fn a_marker_lasts_as_long_as_the_region_or_until_the_next_one() {
        let mut h = on_markers();
        let n = h.st.doc.project.markers.len();
        let s = Time::from_seconds;
        crate::markers_ui::add_over(&mut h.st, (s(5.0), s(6.0)));
        let id = h.st.markers.chosen[0];
        let span = |h: &Hand| h.st.doc.project.marker(id).map(|m| (m.time.seconds(), m.end().seconds())).unwrap();
        assert_eq!((h.st.doc.project.markers.len(), span(&h), h.st.naming_marker(crate::markers_ui::Place::Ruler)), (n + 1, (5.0, 6.0), Some(id)));
        // The one that is there already takes the length.
        crate::markers_ui::add_over(&mut h.st, (s(5.0), s(5.5)));
        assert_eq!((h.st.doc.project.markers.len(), span(&h)), (n + 1, (5.0, 5.5)));
        h.st.doc.edit("test", |p| markers::until_next(p, &[id]));
        assert_eq!(span(&h), (5.0, 6.25));
        assert_eq!(["3.5 s", "42 s", "1 min 05 s"], [3.5, 42.0, 65.0].map(|t| crate::markers_ui::lasts_for(s(t))));
    }

    #[test]
    fn a_double_click_names_a_marker_where_it_is() {
        let names = |h: &Hand| h.st.doc.project.markers.iter().map(|m| m.label.clone()).collect::<Vec<_>>();
        let twice = |h: &mut Hand, p: Pos2| {
            h.click(p);
            h.button(p, true);
            h.button(p, false);
            h.frame(vec![]);
            h.frame(vec![]);
        };
        let mut h = on_markers();
        let was = names(&h);
        let p = h.flag(1);
        twice(&mut h, p);
        // What it was is chosen: typing replaces it.
        h.frame(vec![egui::Event::Text("Ace".into())]);
        h.key(egui::Key::Enter);
        assert_eq!(names(&h)[1], "Ace");
        assert!(h.st.naming_marker(crate::markers_ui::Place::Ruler).is_none());
        twice(&mut h, p);
        h.frame(vec![egui::Event::Text("no".into())]);
        h.key(egui::Key::Escape);
        assert_eq!(names(&h)[1], "Ace", "left as it was");
        // The marker with no name left has its number.
        twice(&mut h, p);
        h.key(egui::Key::Delete);
        h.key(egui::Key::Enter);
        assert_eq!(crate::markers_ui::name_of(&h.st.doc.project, h.st.doc.project.markers[1].id), "Marker 2");
        h.st.doc.undo();
        h.st.doc.undo();
        assert_eq!(names(&h), was);
    }

    #[test]
    fn a_right_click_on_a_flag_is_for_that_marker() {
        let mut h = on_markers();
        let right = |h: &mut Hand, p: Pos2| {
            h.time += 1.0;
            h.to(p);
            h.frame(vec![]);
            for pressed in [true, false] {
                h.frame(vec![egui::Event::PointerButton { pos: p, button: egui::PointerButton::Secondary, pressed, modifiers: h.keys }]);
            }
            h.frame(vec![]);
        };
        let (flag, was) = (h.flag(2), h.st.cursor);
        right(&mut h, flag);
        assert_eq!((h.chosen(), h.t.context_ruler, h.st.cursor), (vec![2], Some(true), was));
        assert!(egui::Popup::is_any_open(&h.ctx));
        egui::Popup::close_all(&h.ctx);
        h.frame(vec![]);
        right(&mut h, flag - vec2(60.0, 0.0));
        assert_eq!((h.chosen(), h.t.context_ruler), (vec![2], Some(false)));
    }

    #[test]
    fn the_moment_of_a_marker_is_typed() {
        let mut h = on_markers();
        let (first, other) = (h.st.doc.project.markers[0].id, h.st.doc.project.markers[1].id);
        let time = |h: &Hand, id: Id| h.st.doc.project.marker(id).unwrap().time.seconds();
        // The Properties alone, with the mouse and the keys on them.
        let show = |h: &mut Hand, events: Vec<egui::Event>| {
            h.time += 0.4;
            let input = egui::RawInput { screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(420.0, 400.0))), time: Some(h.time), events, ..Default::default() };
            let (ctx, st) = (h.ctx.clone(), &mut h.st);
            st.settle_markers(false);
            let mut at = None;
            let out = ctx.run_ui(input, |ui| {
                crate::markers_ui::settings(ui, st);
            });
            for s in &out.shapes {
                if let egui::Shape::Text(t) = &s.shape {
                    if t.galley.text().starts_with("00:") {
                        at = Some(t.pos + vec2(4.0, 6.0));
                    }
                }
            }
            at
        };
        let enter = |key: egui::Key| egui::Event::Key { key, physical_key: None, pressed: true, repeat: false, modifiers: Default::default() };
        let write = |h: &mut Hand, text: &str| {
            let p = show(h, vec![]).expect("its moment");
            for pressed in [true, false] {
                show(h, vec![egui::Event::PointerMoved(p), egui::Event::PointerButton { pos: p, button: egui::PointerButton::Primary, pressed, modifiers: Default::default() }]);
            }
            let all = egui::Modifiers::COMMAND | egui::Modifiers::CTRL;
            show(h, vec![egui::Event::ModifiersChanged(all), egui::Event::Key { key: egui::Key::A, physical_key: None, pressed: true, repeat: false, modifiers: all }]);
            show(h, vec![egui::Event::ModifiersChanged(Default::default()), egui::Event::Text(text.into())]);
        };
        h.st.choose_markers(vec![first]);
        write(&mut h, "2,5");
        assert_eq!(time(&h, first), 3.25, "not before it is typed");
        show(&mut h, vec![enter(egui::Key::Enter)]);
        assert_eq!(time(&h, first), 2.5);
        write(&mut h, "9");
        show(&mut h, vec![enter(egui::Key::Escape)]);
        write(&mut h, "what");
        show(&mut h, vec![enter(egui::Key::Enter)]);
        assert_eq!(time(&h, first), 2.5, "given up, then no moment at all");
        // Another flag is clicked meanwhile: what was typed is for the first one.
        write(&mut h, "1");
        h.st.choose_markers(vec![other]);
        show(&mut h, vec![]);
        show(&mut h, vec![]);
        assert_eq!((time(&h, first), time(&h, other)), (1.0, 4.5));
        // How long it lasts is typed below, once it does.
        h.st.doc.edit("test", |p| markers::pull(p, other, markers::Edge::End, Time::from_seconds(5.0)));
        let lasts = |h: &Hand| h.st.doc.project.marker(other).unwrap().length.seconds();
        write(&mut h, "2");
        show(&mut h, vec![enter(egui::Key::Enter)]);
        assert_eq!((time(&h, other), lasts(&h)), (4.5, 2.0));
        write(&mut h, " ");
        show(&mut h, vec![enter(egui::Key::Enter)]);
        assert_eq!((time(&h, other), lasts(&h)), (4.5, 0.0));
    }

    #[test]
    fn a_marker_is_added_once_on_a_picture() {
        let mut h = on_markers();
        let n = h.st.doc.project.markers.len();
        crate::markers_ui::add(&mut h.st, Time::from_seconds(5.0));
        assert_eq!((h.st.doc.project.markers.len(), h.st.doc.project.markers[2].time), (n + 1, Time::from_seconds(5.0)));
        // Again on the same picture: its name. While it plays: nothing.
        h.st.playing = true;
        crate::markers_ui::add(&mut h.st, Time::from_seconds(5.001));
        assert_eq!(h.st.naming_marker(crate::markers_ui::Place::Ruler), None);
        h.st.playing = false;
        crate::markers_ui::add(&mut h.st, Time::from_seconds(5.001));
        assert_eq!(h.st.naming_marker(crate::markers_ui::Place::Ruler), Some(h.st.doc.project.markers[2].id));
        assert_eq!(h.st.doc.project.markers.len(), n + 1);
        // Moved by the keys, by a picture; deleted.
        h.st.choose_markers(vec![h.st.doc.project.markers[2].id]);
        crate::markers_ui::nudge(&mut h.st, Time::from_millis(1));
        assert_eq!(h.st.doc.project.markers[2].time, Time::from_seconds(5.0) + h.st.doc.project.settings.frame_rate.frame_duration());
        crate::markers_ui::remove(&mut h.st);
        assert_eq!((h.st.doc.project.markers.len(), h.chosen().len()), (n, 0));
    }

    /// So close that a frame is 100 px wide, on the last sound effect: its row, where it starts, and
    /// where the picture that lasts over it starts.
    fn up_close(from: f64) -> (Hand, Id, Id) {
        let mut h = Hand::new();
        h.st.snapping = false;
        (h.t.px_per_sec, h.t.scroll) = (3000.0, from);
        h.st.set_cursor(Time::ZERO);
        h.frame(vec![]);
        let sound = h.st.doc.project.audio_tracks[1].events.last().unwrap().id;
        let picture = h.st.doc.project.video_tracks[1].events.last().unwrap().id;
        (h, sound, picture)
    }

    /// Pixels at this scale, from the place it had.
    fn went(h: &Hand, id: Id, was: Time, end: bool) -> f64 {
        let (s, e, _) = edit::span(&h.st.doc.project, id).unwrap();
        secs(if end { e } else { s } - was) * 3000.0
    }

    fn row(h: &Hand, kind: Kind, track: usize) -> Row {
        *h.t.geom.as_ref().unwrap().rows.iter().find(|r| r.kind == kind && r.track == track).unwrap()
    }

    #[test]
    fn a_sound_follows_every_pixel_and_a_picture_goes_from_frame_to_frame() {
        let (mut h, sound, picture) = up_close(9.99);
        let left = h.t.geom.as_ref().unwrap().lane_left;
        let (own, seen) = (row(&h, Kind::Audio, 1), row(&h, Kind::Video, 1));
        let was = edit::span(&h.st.doc.project, sound).unwrap().0;
        let at = pos2(h.t.x_of(left, 10.2), own.top + STRIP_H * 0.5);
        h.press(at);
        // More than a slow click trembles, then pixel by pixel.
        for by in [3.0, 1.0, 2.0, 7.0, 33.0, 60.0, 149.0, -3.0, 0.0] {
            h.to(at + vec2(by, 0.0));
            assert!((went(&h, sound, was, false) - f64::from(by)).abs() < 0.1, "the sound: {by} px, it went by {}", went(&h, sound, was, false));
        }
        h.to(at + vec2(33.0, 0.0));
        h.button(at + vec2(33.0, 0.0), false);
        let start = edit::span(&h.st.doc.project, sound).unwrap().0;
        assert_eq!(Time::from_samples(start.to_samples(48_000), 48_000), start, "on a sample");
        // The picture, beside: whole frames.
        let was = edit::span(&h.st.doc.project, picture).unwrap().0;
        let at = pos2(at.x, seen.top + STRIP_H * 0.5);
        h.press(at);
        for (by, frames) in [(1.0, 0.0), (33.0, 0.0), (60.0, 1.0), (149.0, 1.0), (160.0, 2.0)] {
            h.to(at + vec2(by, 0.0));
            assert!((went(&h, picture, was, false) - frames * 100.0).abs() < 0.1, "the picture: {by} px, it went by {}", went(&h, picture, was, false));
        }
        h.button(at + vec2(160.0, 0.0), false);
    }

    #[test]
    fn the_edge_of_a_sound_follows_every_pixel() {
        let (mut h, sound, _) = up_close(11.2);
        let left = h.t.geom.as_ref().unwrap().lane_left;
        let own = row(&h, Kind::Audio, 1);
        let was = edit::span(&h.st.doc.project, sound).unwrap().1;
        let at = pos2(h.t.x_of(left, secs(was)) - 2.0, own.top + own.height * 0.6);
        h.press(at);
        for by in [-1.0, -2.0, -40.0, -61.0, -7.0] {
            h.to(at + vec2(by, 0.0));
            assert!((went(&h, sound, was, true) - f64::from(by)).abs() < 0.1, "{by} px, it went by {}", went(&h, sound, was, true));
        }
        h.button(at + vec2(-7.0, 0.0), false);
        assert!((went(&h, sound, was, true) + 7.0).abs() < 0.1);
    }

    #[test]
    fn a_sound_with_its_picture_goes_from_frame_to_frame() {
        let (mut h, sound, picture) = up_close(9.99);
        let group = h.st.doc.project.new_id();
        edit::video_event_mut(&mut h.st.doc.project, picture).unwrap().group = Some(group);
        edit::audio_event_mut(&mut h.st.doc.project, sound).unwrap().group = Some(group);
        h.frame(vec![]);
        let left = h.t.geom.as_ref().unwrap().lane_left;
        let (a, b) = (edit::span(&h.st.doc.project, sound).unwrap().0, edit::span(&h.st.doc.project, picture).unwrap().0);
        let at = pos2(h.t.x_of(left, 10.2), row(&h, Kind::Audio, 1).top + STRIP_H * 0.5);
        h.press(at);
        for (by, frames) in [(33.0, 0.0), (60.0, 1.0), (149.0, 1.0)] {
            h.to(at + vec2(by, 0.0));
            assert!((went(&h, sound, a, false) - frames * 100.0).abs() < 0.1 && (went(&h, picture, b, false) - frames * 100.0).abs() < 0.1, "{by} px");
        }
        h.button(at + vec2(149.0, 0.0), false);
    }

    #[test]
    fn the_volume_points_and_the_fades_of_a_sound_follow_every_pixel() {
        let (mut h, sound, _) = up_close(9.99);
        let track = &mut h.st.doc.project.audio_tracks[1];
        track.volume_db = Envelope::from_keys([Keyframe::at(10.1, 0.0, Curve::Linear), Keyframe::at(10.2, -6.0, Curve::Linear), Keyframe::at(10.3, 0.0, Curve::Linear)]);
        track.show_volume = true;
        h.frame(vec![]);
        let left = h.t.geom.as_ref().unwrap().lane_left;
        let own = row(&h, Kind::Audio, 1);
        let (top, bottom) = env_band(&own);
        let at = pos2(h.t.x_of(left, 10.2), env_y(TrackEnv::Volume, -6.0, top, bottom));
        h.press(at);
        for by in [1.0, 2.0, 45.0, 130.0, -17.0] {
            h.to(at + vec2(by, 0.0));
            let t = h.st.doc.project.audio_tracks[1].volume_db.keys()[1].time;
            assert!(((secs(t) - 10.2) * 3000.0 - f64::from(by)).abs() < 0.1, "{by} px, the point is at {t}");
        }
        // Not past its neighbors.
        h.to(at + vec2(500.0, 0.0));
        let keys = h.st.doc.project.audio_tracks[1].volume_db.keys().to_vec();
        assert_eq!((keys.len(), keys[2].time - keys[1].time), (3, Time::from_millis(1)));
        h.button(at + vec2(500.0, 0.0), false);
        h.st.doc.project.audio_tracks[1].show_volume = false;
        h.frame(vec![]);
        // The fade-in, by its handle in the corner.
        let corner = (0..40).flat_map(|x| (0..30).map(move |y| (x as f32, y as f32)));
        let start = h.t.x_of(left, 10.0);
        let at = corner.map(|(x, y)| pos2(start + x, own.top + STRIP_H + y)).find(|p| h.t.hit(&h.st.rt, &h.st.doc.project, &h.t.geom.as_ref().unwrap().rows, left, *p).is_some_and(|z| z.zone == Zone::FadeIn)).unwrap();
        let fade = |h: &Hand| secs(edit::audio_event(&h.st.doc.project, sound).unwrap().fade_in.length) * 3000.0;
        h.press(at);
        h.to(at + vec2(40.0, 0.0));
        let first = fade(&h);
        for by in [41.0, 43.0, 71.0] {
            h.to(at + vec2(by, 0.0));
            assert!((fade(&h) - first - f64::from(by - 40.0)).abs() < 0.1, "{by} px, the fade is {} px", fade(&h));
        }
        h.button(at + vec2(71.0, 0.0), false);
    }

    #[test]
    fn a_time_of_a_sound_is_shown_to_the_millisecond_between_two_frames() {
        let rate = FrameRate::FPS_30;
        assert_eq!(sound_time(rate, rate.time_of_frame(31)), rate.timecode(rate.time_of_frame(31)));
        assert_eq!(sound_time(rate, Time::from_millis(1_013)), "00:00:01.013");
        assert_eq!(signed(rate, Pace::Free, Time::from_millis(-13)), "−00:00:00.013");
        assert_eq!(signed(rate, Pace::Frames(Time::ZERO), rate.time_of_frame(-2)), format!("−{}", rate.timecode(rate.time_of_frame(2))));
    }

    /// Over the tracks, the playhead comes before an event's body and the lines over it, not before
    /// its edges and the small handles, nor when Ctrl or Alt ask for an event action.
    #[test]
    fn the_playhead_comes_before_the_events_beneath_it() {
        let none = egui::Modifiers::NONE;
        let (ctrl, alt, shift) = (egui::Modifiers::CTRL, egui::Modifiers::ALT, egui::Modifiers::SHIFT);
        for zone in [None, Some(Zone::Body), Some(Zone::VelLine), Some(Zone::EnvLine(TrackEnv::Volume))] {
            assert!(playhead_first(zone, none), "{zone:?}");
            // Shift only changes the snapping.
            assert!(playhead_first(zone, shift), "{zone:?}");
        }
        for zone in [Zone::Left, Zone::Right, Zone::Transition, Zone::TransitionEnd { left: true }, Zone::FadeIn, Zone::FadeOut, Zone::VelKey(0), Zone::EnvKey(TrackEnv::Volume, 0), Zone::PanCropIcon, Zone::FxIcon, Zone::ColorIcon, Zone::Motion { index: 0, out: true }] {
            assert!(!playhead_first(Some(zone), none), "{zone:?}");
        }
        // Slip (Alt), stretch (Ctrl), slide or roll (Ctrl + Alt): the event.
        for m in [ctrl, alt, ctrl | alt] {
            assert!(!playhead_first(Some(Zone::Body), m));
            assert!(!playhead_first(Some(Zone::Right), m));
        }
        // In the empty space, only Ctrl + Shift (a region) passes it by.
        assert!(playhead_first(None, ctrl));
        assert!(!playhead_first(None, ctrl | shift));
    }

    /// Speed of a velocity point: shown on hover, typed in its menu.
    #[test]
    fn velocity_percent_text_and_typing() {
        assert_eq!(velocity_text(2.5), "250%");
        assert_eq!(velocity_text(0.375), "37.5%");
        assert_eq!(velocity_text(-1.0), "−100%");
        assert_eq!(velocity_text(0.0), "0%");
        for (typed, percent) in [("250", 250.0), (" 37,5 % ", 37.5), ("-100", -100.0), ("−50%", -50.0), ("12.5", 12.5)] {
            assert_eq!(parse_percent(typed), Some(percent), "“{typed}”");
        }
        assert_eq!(parse_percent("fast"), None);
        assert_eq!(parse_percent(""), None);
        // What is displayed reads back as is.
        for v in [0.2, 2.5, -1.0, 0.375, 10.0] {
            assert_eq!(parse_percent(&velocity_number(v)).map(|p| p / 100.0), Some(v));
        }
    }
}
