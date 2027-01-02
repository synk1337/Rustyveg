//! Attaching things to tracking crosses, and detaching them ([`crate::attached`] tells where they
//! are meanwhile).
//!
//! Nothing jumps: what is attached stays where it is at that instant, and goes with the cross from
//! there; what is detached stays where it was brought.

use std::collections::BTreeSet;

use rveg_core::window::{Motion, Window, WindowKind, WindowShape};
use rveg_core::{Attach, Curve, Envelope, Keyframe, Lay, ParamKind, ParamValue, Params, PluginRef, Time};
use rveg_video::color::Grade;
use rveg_video::pancrop::{CropRect, PanCrop};

use crate::attached::{GROWN, Scene, Space, moved};
use crate::edit;
use crate::model::{Fade, Id, Project, VideoEvent};
use crate::operator::strokes;
use crate::render_video::{Quality, framed_from, render_event};
use crate::runtime::Runtime;

/// What has effects and a color grade.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Host {
    Clip(Id),
    Track(Id),
    Output,
}

/// Something that can be attached to a cross.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Thing {
    /// A clip, once framed.
    Clip(Id),
    /// A point of an effect, by the name its settings start with (`center`).
    Point { host: Host, fx: usize, point: String },
    /// A window of the mask of an effect.
    Mask { host: Host, fx: usize, window: usize },
    /// A window of a layer of a color grade.
    Window { host: Host, layer: usize, window: usize },
    /// The Pan/Crop of a clip, that goes with an object of its own picture.
    Frame(Id),
}

fn chain(p: &Project, host: Host) -> Option<&Vec<PluginRef>> {
    match host {
        Host::Clip(id) => edit::video_event(p, id).map(|e| &e.fx),
        Host::Track(id) => p.video_tracks.iter().find(|t| t.id == id).map(|t| &t.fx),
        Host::Output => Some(&p.video_output_fx),
    }
}

fn chain_mut(p: &mut Project, host: Host) -> Option<&mut Vec<PluginRef>> {
    match host {
        Host::Clip(id) => edit::video_event_mut(p, id).map(|e| &mut e.fx),
        Host::Track(id) => p.video_tracks.iter_mut().find(|t| t.id == id).map(|t| &mut t.fx),
        Host::Output => Some(&mut p.video_output_fx),
    }
}

fn grade(p: &Project, host: Host) -> Option<&Grade> {
    match host {
        Host::Clip(id) => edit::video_event(p, id)?.grade.as_ref(),
        Host::Track(id) => p.video_tracks.iter().find(|t| t.id == id)?.grade.as_ref(),
        Host::Output => p.video_output_grade.as_ref(),
    }
}

fn grade_mut(p: &mut Project, host: Host) -> Option<&mut Grade> {
    match host {
        Host::Clip(id) => edit::video_event_mut(p, id)?.grade.as_mut(),
        Host::Track(id) => p.video_tracks.iter_mut().find(|t| t.id == id)?.grade.as_mut(),
        Host::Output => p.video_output_grade.as_mut(),
    }
}

impl Thing {
    fn host(&self) -> Host {
        match self {
            Thing::Clip(id) | Thing::Frame(id) => Host::Clip(*id),
            Thing::Point { host, .. } | Thing::Mask { host, .. } | Thing::Window { host, .. } => *host,
        }
    }

    /// The clip it is, or that it belongs to.
    pub fn clip(&self) -> Option<Id> {
        if let Host::Clip(id) = self.host() { Some(id) } else { None }
    }

    pub fn attach<'a>(&self, p: &'a Project) -> Option<&'a Attach> {
        match self {
            Thing::Clip(id) => edit::video_event(p, *id)?.attach.as_ref(),
            Thing::Point { host, fx, point } => chain(p, *host)?.get(*fx)?.attach.get(point),
            _ => self.window(p)?.attach.as_ref(),
        }
    }

    pub fn attach_mut<'a>(&self, p: &'a mut Project) -> Option<&'a mut Attach> {
        match self {
            Thing::Clip(id) => edit::video_event_mut(p, *id)?.attach.as_mut(),
            Thing::Point { host, fx, point } => chain_mut(p, *host)?.get_mut(*fx)?.attach.get_mut(point),
            _ => self.window_mut(p)?.attach.as_mut(),
        }
    }

    /// Whether it is there.
    fn set(&self, p: &mut Project, a: Option<Attach>) -> bool {
        match self {
            Thing::Clip(id) => edit::video_event_mut(p, *id).map(|e| e.attach = a).is_some(),
            Thing::Point { host, fx, point } => {
                let Some(r) = chain_mut(p, *host).and_then(|c| c.get_mut(*fx)) else { return false };
                match a {
                    Some(a) => drop(r.attach.insert(point.clone(), a)),
                    None => drop(r.attach.remove(point)),
                }
                true
            }
            _ => self.window_mut(p).map(|w| w.attach = a).is_some(),
        }
    }

    pub fn window<'a>(&self, p: &'a Project) -> Option<&'a Window> {
        match self {
            Thing::Mask { host, fx, window } => chain(p, *host)?.get(*fx)?.mask.get(*window),
            Thing::Window { host, layer, window } => grade(p, *host)?.layers.get(*layer)?.windows.get(*window),
            Thing::Frame(id) => edit::video_event(p, *id)?.pan_crop.as_ref()?.follow.as_ref().map(|f| &f.window),
            _ => None,
        }
    }

    fn window_mut<'a>(&self, p: &'a mut Project) -> Option<&'a mut Window> {
        match self {
            Thing::Mask { host, fx, window } => chain_mut(p, *host)?.get_mut(*fx)?.mask.get_mut(*window),
            Thing::Window { host, layer, window } => grade_mut(p, *host)?.layers.get_mut(*layer)?.windows.get_mut(*window),
            Thing::Frame(id) => edit::video_event_mut(p, *id)?.pan_crop.as_mut()?.follow.as_mut().map(|f| &mut f.window),
            _ => None,
        }
    }

    /// The frame of reference it is in.
    pub fn space<'a>(&self, p: &'a Project, rt: &Runtime) -> Option<Space<'a>> {
        let event = |id: Id| edit::video_event(p, id);
        Some(match (self, self.host()) {
            (Thing::Clip(id), _) => Space::Whole(event(*id)?),
            (Thing::Point { fx, .. } | Thing::Mask { fx, .. }, Host::Clip(id)) => {
                let e = event(id)?;
                if *fx < framed_from(rt, &e.fx) { Space::Picture(e) } else { Space::Clip(e) }
            }
            (_, Host::Clip(id)) => Space::Picture(event(id)?),
            (_, Host::Track(id)) => Space::Frame(Some(p.video_tracks.iter().position(|t| t.id == id)?)),
            (_, Host::Output) => Space::Frame(None),
        })
    }

    /// When it is there.
    pub fn extent(&self, p: &Project) -> (Time, Time) {
        match self.host() {
            Host::Clip(id) => edit::video_event(p, id).map_or((Time::ZERO, Time::ZERO), |e| (e.start, e.end())),
            _ => (Time::ZERO, p.duration()),
        }
    }

    /// `t`, or the closest instant when it is there.
    fn within(&self, p: &Project, t: Time) -> Time {
        let (from, to) = self.extent(p);
        t.min(to - Time(1)).max(from)
    }

    /// What carries it at `t` (nothing if it is attached to nothing).
    pub fn motion(&self, p: &Project, rt: &Runtime, t: Time) -> Motion {
        let t = self.within(p, t);
        let of = || Some(Scene::new(p, rt).motion(self.attach(p)?, self.space(p, rt)?, t));
        of().unwrap_or(Motion::IDENTITY)
    }

    /// Where its middle is by itself at `t`, before what carries it (in its frame of reference).
    pub fn place(&self, p: &Project, rt: &Runtime, t: Time) -> Option<[f32; 2]> {
        let t = self.within(p, t);
        match self {
            Thing::Clip(id) => Some(middle(p, rt, edit::video_event(p, *id)?, t)),
            Thing::Point { host, fx, point } => {
                let r = chain(p, *host)?.get(*fx)?;
                let (aspect, params) = (Scene::new(p, rt).aspect(self.space(p, rt)?), Params::new(rt.registry.info(&r.plugin)?.params, &r.params));
                if !["x", "y"].iter().all(|axis| params.is_number(&format!("{point}_{axis}"))) {
                    return None;
                }
                let at = |axis: &str| params.float(&format!("{point}_{axis}"), t - self.extent(p).0) / 100.0;
                Some([at("x") * aspect, at("y")])
            }
            // (On a surface, where it is on it: seen from where it was when the window was put there.)
            _ => {
                let s = self.window(p)?.shape.value_at(t - self.extent(p).0);
                Some([s.x, s.y])
            }
        }
    }

    /// Moves its own place by `m`, with all its keyframes.
    fn carry(&self, p: &mut Project, rt: &Runtime, m: &Motion) {
        if *m == Motion::IDENTITY {
            return;
        }
        match self {
            Thing::Clip(id) => {
                let out = (p.settings.width, p.settings.height);
                let Some(e) = edit::video_event_mut(p, *id) else { return };
                let src = rt.shown(e).size();
                let pc = e.pan_crop.get_or_insert_with(|| PanCrop::default_for(src, out));
                let size = (f64::from(out.0), f64::from(out.1));
                let keyed: Vec<CropRect> = pc.frame.keys().iter().map(|k| pc.keyed_for(moved(&pc.rect_at(k.time, src, out), pc.fit(), m, size), k.time, src)).collect();
                let mut keyed = keyed.into_iter();
                pc.frame.each_value(|r| *r = keyed.next().unwrap_or(*r));
            }
            Thing::Point { host, fx, point } => {
                let Some(aspect) = self.space(p, rt).map(|s| Scene::new(p, rt).aspect(s)) else { return };
                let Some(r) = chain_mut(p, *host).and_then(|c| c.get_mut(*fx)) else { return };
                let Some(info) = rt.registry.info(&r.plugin) else { return };
                let [x, y] = ["x", "y"].map(|axis| format!("{point}_{axis}"));
                if m.scale != 1.0 {
                    for (id, (min, max)) in grown(&r.plugin, point).filter_map(|id| Some((id, bounds(info, id)?))) {
                        let mut size = envelope(info, r, id);
                        size.each_scaled(m.scale.into(), |v| *v = (*v * m.scale).clamp(min, max));
                        r.params.insert(id.to_owned(), ParamValue::Float(size));
                    }
                }
                let (ex, ey) = (envelope(info, r, &x), envelope(info, r, &y));
                let (Some((x0, x1)), Some((y0, y1))) = (bounds(info, &x), bounds(info, &y)) else { return };
                let at = |t: Time| {
                    let q = m.apply([ex.value_at(t) / 100.0 * aspect, ey.value_at(t) / 100.0]);
                    [(q[0] / aspect * 100.0).clamp(x0, x1), (q[1] * 100.0).clamp(y0, y1)]
                };
                let new = [0, 1].map(|axis| {
                    // The keyframes of both, on each: one changes the other as soon as it turns.
                    let mut out = if ex.is_animated() || !ey.is_animated() { ex.clone() } else { ey.clone() };
                    for k in ey.keys().iter().filter(|_| ex.is_animated() && ey.is_animated()) {
                        if !out.keys().iter().any(|o| o.time == k.time) {
                            out.insert(k.clone());
                        }
                    }
                    let mut values: Vec<f32> = out.keys().iter().map(|k| at(k.time)[axis]).collect();
                    values.reverse();
                    out.each_value(|v| *v = values.pop().unwrap_or(*v));
                    out
                });
                for (id, env) in [x, y].into_iter().zip(new) {
                    r.params.insert(id, ParamValue::Float(env));
                }
            }
            _ => {
                if let Some(w) = self.window_mut(p) {
                    w.shape.each_value(|s| *s = m.shape(s));
                }
            }
        }
    }

    /// Goes with the cross from where it is at `t`; `on`: from the cross itself, its middle on it.
    /// Whether it does: there must be a clip that shows the cross, other than itself (itself, for its
    /// frame).
    pub fn follow(&self, p: &mut Project, rt: &Runtime, media: Id, cross: Id, t: Time, on: bool) -> bool {
        let t = self.within(p, t);
        let mut a = Attach::new(media, cross, Motion::IDENTITY);
        if let Thing::Frame(id) = self {
            return frame_goes(p, rt, *id, Attach { size: true, ..a }, t, on);
        }
        let now = |p: &Project, a: &Attach| Some(Scene::new(p, rt).pose(a, self.space(p, rt)?, t)?.0);
        // The effect may have no such point.
        if now(p, &a).is_none() || self.place(p, rt, t).is_none() {
            return false;
        }
        self.leave(p, rt, t);
        // What it was attached to may have carried the clip that shows the cross.
        let Some(from) = now(p, &a) else { return false };
        a.from = from;
        if on {
            self.put(p, rt, [from.x, from.y], t);
        }
        self.drop_track(p, rt, t);
        self.set(p, Some(a))
    }

    /// On the surface of a cross, in perspective, instead of going beside it. A clip is laid flat: its frame is then
    /// on the surface, and what it had of a smaller picture in the frame of the project goes back to the whole of it. A
    /// window stays where it is at `t`, as if it were drawn on the surface. Whether it is: there must be a surface, and
    /// a clip that shows it at `t`.
    pub fn lay_on(&self, p: &mut Project, rt: &Runtime, media: Id, cross: Id, t: Time) -> bool {
        let Thing::Clip(id) = self else { return self.draw_on(p, rt, media, cross, t) };
        let t = self.within(p, t);
        let Some(e) = edit::video_event(p, *id) else { return false };
        // The letters of a title may go past the edges.
        let lay = Lay { cut: !crate::subtitles::is_title_clip(p, e), ..Lay::default() };
        let mut a = Attach { size: true, rotation: true, hides: true, lay: Some(lay), ..Attach::new(media, cross, Motion::IDENTITY) };
        let scene = Scene::new(p, rt);
        let alone = VideoEvent { attach: Some(a.clone()), ..e.clone() };
        let Some((from, _)) = scene.pose(&a, Space::Whole(e), t).filter(|_| scene.laid(&alone, t).is_some()) else { return false };
        let whole = VideoEvent { attach: None, ..e.clone() };
        let fills = |e: &VideoEvent| scene.framed(e, t).map(|(rect, fit)| {
            let (w, h) = (f64::from(p.settings.width), f64::from(p.settings.height));
            let (sw, sh) = rt.shown(e).size();
            let place = rveg_video::Placing::new(&rect, fit, w, h);
            let corners = [(0.0, 0.0), (1.0, 0.0), (1.0, 1.0), (0.0, 1.0)].map(|(x, y)| place.output(x * f64::from(sw), y * f64::from(sh))).map(|(x, y)| [x, y]);
            0.5 * rveg_core::plane::area(&corners).abs()
        });
        let small = fills(&whole).zip(fills(&VideoEvent { pan_crop: None, ..whole.clone() })).is_some_and(|(now, usual)| now < 0.98 * usual);
        a.from = from;
        let Some(e) = edit::video_event_mut(p, *id) else { return false };
        if small {
            e.pan_crop = None;
        }
        e.attach = Some(a);
        true
    }

    /// The same for a window.
    fn draw_on(&self, p: &mut Project, rt: &Runtime, media: Id, cross: Id, t: Time) -> bool {
        if !matches!(self, Thing::Mask { .. } | Thing::Window { .. }) || self.window(p).is_none_or(|w| w.object.is_some()) {
            return false;
        }
        let t = self.within(p, t);
        let a = Attach { size: true, rotation: true, ..Attach::new(media, cross, Motion::IDENTITY) };
        let now = |p: &Project| {
            let (scene, space) = (Scene::new(p, rt), self.space(p, rt)?);
            Some((scene.corners_for(&a, space, t)?, scene.pose(&a, space, t)?.0))
        };
        if now(p).is_none() {
            return false;
        }
        self.leave(p, rt, t);
        // What it was attached to may have carried the clip that shows the surface.
        let Some((corners, from)) = now(p) else { return false };
        self.drop_track(p, rt, t);
        self.set(p, Some(Attach { from, corners: Some(corners), ..a }))
    }

    /// Its own tracking is now in its place, as at `t`.
    fn drop_track(&self, p: &mut Project, rt: &Runtime, t: Time) {
        if let Some(track) = self.window_mut(p).and_then(|w| w.track.take()) {
            let (start, _) = self.extent(p);
            self.carry(p, rt, &track.value_at(t - start));
        }
    }

    /// A window drawn on a surface takes its shape: its edges, and its corners when they are round. Whether it does.
    pub fn take_surface(&self, p: &mut Project) -> bool {
        let Some((corners, a)) = self.attach(p).and_then(|a| Some((a.corners?, a.clone()))) else { return false };
        let surface = p.media_item(a.media).and_then(|m| m.crosses.iter().find(|c| c.id == a.cross)).and_then(|c| c.surface.as_ref());
        let (Some(s), Some(onto)) = (surface, rveg_core::plane::Warp::onto(&corners)) else { return false };
        let way = rveg_core::path::Path::rounded(s.radius() as f32, s.proportions() as f32).warped(&onto);
        let Some(w) = self.window_mut(p) else { return false };
        let soft = w.shape.value_at(Time::ZERO).soft;
        w.take_ways(&Envelope::constant(way), |_| WindowShape { soft, ..WindowShape::default() });
        true
    }

    /// How it is laid on a surface, if it is.
    pub fn lay<'a>(&self, p: &'a Project) -> Option<&'a Lay> {
        self.attach(p)?.lay.as_ref()
    }

    /// Its middle at `at`, at time `t` (in its frame of reference, before what carries it).
    fn put(&self, p: &mut Project, rt: &Runtime, at: [f32; 2], t: Time) {
        if let Some(was) = self.place(p, rt, t) {
            self.carry(p, rt, &Motion { x: at[0] - was[0], y: at[1] - was[1], ..Motion::IDENTITY });
        }
    }

    /// Attached, its middle comes on the cross.
    pub fn center(&self, p: &mut Project, rt: &Runtime, t: Time) {
        if let Thing::Frame(id) = self {
            if let Some(e) = edit::video_event_mut(p, *id) {
                let size = rt.shown(e).size();
                e.pan_crop.iter_mut().for_each(|pc| pc.center_on_subject(size));
            }
            return;
        }
        // (On a surface, its middle is not that of what is drawn on it in perspective.)
        if let Some(from) = self.attach(p).filter(|a| !a.is_on()).map(|a| a.from) {
            self.put(p, rt, [from.x, from.y], self.within(p, t));
        }
    }

    /// Attached to nothing any more: it stays where it is at `t`; laid on a surface, it goes back to its own frame.
    pub fn leave(&self, p: &mut Project, rt: &Runtime, t: Time) {
        if let Thing::Frame(id) = self {
            let left = frame_left(p, rt, *id, self.within(p, t));
            if let (Some(pc), Some(e)) = (left, edit::video_event_mut(p, *id)) {
                e.pan_crop = Some(pc);
            }
        } else if self.lay(p).is_some() {
            self.set(p, None);
        } else if self.attach(p).is_some() {
            let t = self.within(p, t);
            let warp = self.attach(p).and_then(|a| Scene::new(p, rt).warp(a, self.space(p, rt)?, t));
            let m = self.motion(p, rt, t);
            self.set(p, None);
            match (warp, self.window_mut(p)) {
                (Some(warp), Some(w)) => *w = w.warped(&warp),
                _ => self.carry(p, rt, &m),
            }
        }
    }

    /// Its size and its rotation are now those of the line to a second cross, or without it those
    /// of the detail itself. It stays where it is at `t`.
    pub fn with_second(&self, p: &mut Project, rt: &Runtime, second: Option<Id>, t: Time) {
        let t = self.within(p, t);
        // A line goes from one cross to another one.
        let Some(mut a) = self.attach(p).cloned().filter(|a| a.second != second && second != Some(a.cross) && !a.is_on()) else { return };
        if a.second.is_none() {
            // What a second one is for.
            (a.size, a.rotation) = (true, true);
        }
        a.second = second;
        if let Thing::Frame(id) = self {
            frame_goes(p, rt, *id, a, t, false);
            return;
        }
        self.leave(p, rt, t);
        let from = self.space(p, rt).and_then(|space| Scene::new(p, rt).pose(&a, space, t));
        if let Some((from, _)) = from {
            a.from = from;
            self.set(p, Some(a));
        }
    }

    /// What carries it becomes ordinary keyframes: it is attached to nothing any more, and goes the
    /// same way.
    pub fn to_keys(&self, p: &mut Project, rt: &Runtime) {
        let (Some(a), (start, end)) = (self.attach(p).cloned(), self.extent(p)) else { return };
        if a.lay.is_some() {
            // No frame says a perspective.
            return;
        }
        let rate = p.settings.frame_rate;
        let times: Vec<Time> = (rate.frame_at(start)..=rate.frame_at(end - Time(1))).map(|f| (rate.time_of_frame(f) - start).max(Time::ZERO)).collect();
        if times.is_empty() {
            return self.leave(p, rt, start);
        }
        let shows: Vec<f32> = match self.space(p, rt) {
            Some(space) => times.iter().map(|t| Scene::new(p, rt).presence(&a, space, start + *t)).collect(),
            None => vec![1.0; times.len()],
        };
        let hides = shows.iter().any(|s| *s < 1.0);
        let faded = |env: &Envelope<f32>, whole: f32| {
            let values: Vec<f32> = times.iter().zip(&shows).map(|(t, s)| env.value_at(*t) * s).collect();
            keyed(&times, &values, |a, b| f64::from((a - b).abs() / whole) / 0.01)
        };
        match self {
            Thing::Clip(id) | Thing::Frame(id) => {
                let Some(e) = edit::video_event(p, *id) else { return };
                let (scene, whole) = (Scene::new(p, rt), matches!(self, Thing::Clip(_)));
                let rect = |t: Time| if whole { scene.placed(e, t) } else { scene.framed(e, t) };
                let Some(rects) = times.iter().map(|t| Some(rect(start + *t)?.0)).collect::<Option<Vec<CropRect>>>() else { return };
                let (src, out) = (rt.shown(e).size(), (p.settings.width, p.settings.height));
                let opacity = hides.then(|| faded(&e.opacity, 1.0));
                // How far apart two frames show the corners of the picture, 1 being a pixel and a half in Full HD.
                let fit = e.pan_crop.as_ref().map_or(rveg_video::Fit::KEEP, PanCrop::fit);
                let (w, h) = (f64::from(out.0), f64::from(out.1));
                let frame = keyed(&times, &rects, |a, b| {
                    let [a, b] = [a, b].map(|r| rveg_video::Placing::new(r, fit, w, h));
                    let corners = [(0.0, 0.0), (f64::from(src.0), 0.0), (0.0, f64::from(src.1))];
                    corners.iter().map(|(x, y)| (a.output(*x, *y), b.output(*x, *y))).map(|(p, q)| (p.0 - q.0).hypot(p.1 - q.1)).fold(0.0, f64::max) * 1080.0 / h / 1.5
                });
                let Some(e) = edit::video_event_mut(p, *id) else { return };
                let pc = e.pan_crop.get_or_insert_with(|| PanCrop::default_for(src, out));
                (pc.frame, pc.follow, pc.still, pc.even) = (frame, None, false, false);
                if whole {
                    e.opacity = opacity.unwrap_or_else(|| e.opacity.clone());
                    e.attach = None;
                }
            }
            Thing::Point { host, fx, point } => {
                let Some(r) = chain(p, *host).and_then(|c| c.get(*fx)) else { return };
                let (Some(info), Some(space)) = (rt.registry.info(&r.plugin), self.space(p, rt)) else { return };
                let only = PluginRef { attach: [(point.clone(), Attach { hides: false, ..a })].into(), ..r.clone() };
                let scene = Scene::new(p, rt);
                let settings: Vec<_> = times.iter().map(|t| scene.params(info, &only, space, start + *t, *t).map(|s| s.0).unwrap_or_default()).collect();
                let mut ids: Vec<(String, f64)> = ["x", "y"].map(|axis| (format!("{point}_{axis}"), 0.1)).into();
                if only.attach[point].size {
                    ids.extend(grown(&r.plugin, point).map(|id| (id.to_owned(), 0.2)));
                }
                let new: Vec<(String, Envelope<f32>)> = ids
                    .into_iter()
                    .filter_map(|(id, near)| {
                        let (min, max) = bounds(info, &id)?;
                        // Out of the picture, it waits at its edge: a setting goes no further.
                        let values: Vec<f32> = settings.iter().zip(&times).map(|(s, t)| Params::new(info.params, s).float(&id, *t).clamp(min, max)).collect();
                        let env = keyed(&times, &values, |a, b| f64::from((a - b).abs()) / near);
                        Some((id, env))
                    })
                    .collect();
                let mix = hides.then(|| faded(&mix(r), 100.0));
                let Some(r) = chain_mut(p, *host).and_then(|c| c.get_mut(*fx)) else { return };
                r.params.extend(new.into_iter().chain(mix.map(|m| (rveg_video::fx::MIX.id.to_owned(), m))).map(|(id, env)| (id, ParamValue::Float(env))));
                r.attach.remove(point);
            }
            _ if a.corners.is_some() => {
                let Some(w) = self.window(p).cloned() else { return };
                let Some(space) = self.space(p, rt) else { return };
                let scene = Scene::new(p, rt);
                let warps: Vec<_> = times.iter().map(|t| scene.warp(&a, space, start + *t)).collect();
                let free = Window { attach: None, track: None, ..w.clone() };
                let new = if w.kind == WindowKind::Gradient {
                    // It has no points: turned and moved as its middle is.
                    let shapes: Vec<WindowShape> = times.iter().zip(&warps).map(|(t, warp)| warp.map_or(w.shape.value_at(*t), |warp| w.shape_through(*t, &warp))).collect();
                    let apart = |a: &WindowShape, b: &WindowShape| f64::from((a.x - b.x).hypot(a.y - b.y).max((a.angle - b.angle).to_radians().abs() * 0.5)) / 0.0015;
                    Window { shape: keyed(&times, &shapes, apart), ..free }
                } else {
                    let ways: Vec<_> = times.iter().zip(&warps).map(|(t, warp)| w.way_at(*t, &warp.unwrap_or(rveg_core::plane::Warp::IDENTITY))).collect();
                    let far = |a: &rveg_core::path::Path, b: &rveg_core::path::Path| a.points.iter().zip(&b.points).map(|(p, q)| f64::from((p.at[0] - q.at[0]).hypot(p.at[1] - q.at[1])) / 0.0015).fold(0.0, f64::max);
                    let mut out = free;
                    out.take_ways(&keyed(&times, &ways, far), |t| {
                        let i = times.partition_point(|x| *x < t).min(times.len() - 1);
                        warps[i].map_or(w.shape.value_at(t), |warp| w.shape_through(t, &warp))
                    });
                    out
                };
                if let Some(w) = self.window_mut(p) {
                    *w = new;
                }
            }
            _ => {
                let motions: Vec<Motion> = times.iter().map(|t| self.motion(p, rt, start + *t)).collect();
                let far = |m: &Motion| [m.apply([0.0, 0.0]), m.apply([0.3, 0.0])];
                let track = keyed(&times, &motions, |a, b| far(a).iter().zip(far(b)).map(|(p, q)| f64::from((p[0] - q[0]).hypot(p[1] - q[1])) / 0.0015).fold(0.0, f64::max));
                if let Some(w) = self.window_mut(p) {
                    (w.track, w.attach) = (Some(track), None);
                }
            }
        }
    }
}

/// The Pan/Crop of clip `id` without the object its frame goes with, where it is at `t`. `None`: it
/// goes with none.
fn frame_left(p: &Project, rt: &Runtime, id: Id, t: Time) -> Option<PanCrop> {
    let e = edit::video_event(p, id)?;
    let pc = e.pan_crop.as_ref().filter(|pc| pc.follow.is_some())?;
    let local = t - e.start;
    Some(Scene::new(p, rt).solved(e, pc, local).left_at(local, rt.shown(e).size(), (p.settings.width, p.settings.height)))
}

/// The frame of clip `id` goes with what `a` names, on its own media: from where it is at `t`, or
/// with the object in its middle (`on`). Whether it does.
fn frame_goes(p: &mut Project, rt: &Runtime, id: Id, a: Attach, t: Time, on: bool) -> bool {
    let out = (p.settings.width, p.settings.height);
    let Some(e) = edit::video_event(p, id).filter(|e| e.media == a.media) else { return false };
    let (src, local) = (rt.shown(e).size(), t - e.start);
    let Some((from, _)) = Scene::new(p, rt).pose(&a, Space::Picture(e), t) else { return false };
    let was = e.pan_crop.as_ref().and_then(|pc| pc.follow.clone());
    let pc = frame_left(p, rt, id, t).or_else(|| e.pan_crop.clone()).unwrap_or_else(|| PanCrop::default_for(src, out));
    let mut pc = match was {
        Some(f) => PanCrop { follow: Some(f), ..pc },
        None => pc.following(pc.rect_at(local, src, out), src, f64::from(out.0) / f64::from(out.1.max(1))),
    };
    if let Some(f) = &mut pc.follow {
        let shape = f.window.shape.value_at(local);
        f.window.shape = Envelope::constant(WindowShape { x: from.x, y: from.y, ..shape });
        (f.window.track, f.window.attach) = (None, Some(Attach { from, ..a }));
    }
    if on {
        pc.center_on_subject(src);
    }
    edit::video_event_mut(p, id).map(|e| e.pan_crop = Some(pc)).is_some()
}

/// The settings of an effect that follow the size of what one of its points is attached to.
fn grown<'a>(plugin: &'a str, point: &'a str) -> impl Iterator<Item = &'static str> + 'a {
    GROWN.iter().filter(move |g| g.0 == plugin && point == "center").map(|g| g.1)
}

fn bounds(info: &rveg_core::PluginInfo, id: &str) -> Option<(f32, f32)> {
    info.params.iter().find(|s| s.id == id).and_then(|s| if let ParamKind::Float { min, max, .. } = s.kind { Some((min, max)) } else { None })
}

fn envelope(info: &rveg_core::PluginInfo, r: &PluginRef, id: &str) -> Envelope<f32> {
    match r.params.get(id) {
        Some(ParamValue::Float(env)) => env.clone(),
        _ => Envelope::constant(Params::new(info.params, &r.params).float(id, Time::ZERO)),
    }
}

/// How much of an effect is mixed in (%).
fn mix(r: &PluginRef) -> Envelope<f32> {
    match r.params.get(rveg_video::fx::MIX.id) {
        Some(ParamValue::Float(env)) => env.clone(),
        _ => Envelope::constant(100.0 * rveg_video::fx::mix_at(&r.params, Time::ZERO)),
    }
}

/// The fewest keyframes that go through these values, one for each frame, `apart` being how far a
/// value is from another, 1 the furthest allowed.
fn keyed<T: rveg_core::Lerp + PartialEq>(times: &[Time], values: &[T], apart: impl Fn(&T, &T) -> f64) -> Envelope<T> {
    if values.iter().all(|v| apart(v, &values[0]) <= 1.0) {
        return Envelope::constant(values[0].clone());
    }
    let away = |a: usize, b: usize, c: Curve| {
        let part = |i: usize| (times[i] - times[a]).seconds() / (times[b] - times[a]).seconds().max(1e-9);
        (a + 1..b).try_fold(0.0, |most: f64, i| {
            let d = apart(&T::lerp(values[a].clone(), values[b].clone(), c.shape(part(i))), &values[i]);
            (d <= 1.0).then_some(most.max(d))
        })
    };
    Envelope::from_keys(strokes(times.len(), away).into_iter().map(|(i, c)| Keyframe::new(times[i], values[i].clone(), c)))
}

/// The middle of what clip `e` draws in the frame at `t`, in heights from its center: that of the
/// letters of a title, not of its empty picture.
fn middle(p: &Project, rt: &Runtime, e: &VideoEvent, t: Time) -> [f32; 2] {
    let alone = VideoEvent { attach: None, opacity: Envelope::constant(1.0), fade_in: Fade::NONE, fade_out: Fade::NONE, ..e.clone() };
    let q = Quality::preview((360.0 / p.settings.height.max(1) as f32).min(1.0));
    let f = render_event(p, rt, &alone, t, q);
    let (w, h) = f.size();
    let mut area: Option<[u32; 4]> = None;
    for (i, _) in f.pixels().iter().enumerate().filter(|(_, px)| px.a > 0.05) {
        let (x, y) = (i as u32 % w, i as u32 / w);
        area = Some(area.map_or([x, y, x, y], |[l, t, r, b]| [l.min(x), t.min(y), r.max(x), b.max(y)]));
    }
    let Some([l, t, r, b]) = area else { return [0.0, 0.0] };
    let half = |a: u32, b: u32, size: u32| ((a + b + 1) as f32 - size as f32) / 2.0 / h as f32;
    [half(l, r, w), half(t, b, h)]
}

/// Every window of the masks and of the color grades of the project.
pub fn masks(p: &Project) -> Vec<Thing> {
    let mut out = Vec::new();
    let mut look = |host: Host, fx: &[PluginRef], grade: Option<&Grade>| {
        out.extend(fx.iter().enumerate().flat_map(|(fx, r)| (0..r.mask.len()).map(move |window| Thing::Mask { host, fx, window })));
        out.extend(grade.iter().flat_map(|g| g.layers.iter().enumerate()).flat_map(|(layer, l)| (0..l.windows.len()).map(move |window| Thing::Window { host, layer, window })));
    };
    for t in &p.video_tracks {
        look(Host::Track(t.id), &t.fx, t.grade.as_ref());
        t.events.iter().for_each(|e| look(Host::Clip(e.id), &e.fx, e.grade.as_ref()));
    }
    look(Host::Output, &p.video_output_fx, p.video_output_grade.as_ref());
    out
}

/// Everything attached in the project.
pub fn all(p: &Project) -> Vec<Thing> {
    let mut out = Vec::new();
    let mut look = |host: Host, fx: &[PluginRef], grade: Option<&Grade>| {
        for (i, r) in fx.iter().enumerate() {
            out.extend(r.attach.keys().map(|point| Thing::Point { host, fx: i, point: point.clone() }));
            out.extend(r.mask.iter().enumerate().filter(|(_, w)| w.attach.is_some()).map(|(window, _)| Thing::Mask { host, fx: i, window }));
        }
        for (layer, l) in grade.iter().flat_map(|g| g.layers.iter().enumerate()) {
            out.extend(l.windows.iter().enumerate().filter(|(_, w)| w.attach.is_some()).map(|(window, _)| Thing::Window { host, layer, window }));
        }
    };
    for t in &p.video_tracks {
        look(Host::Track(t.id), &t.fx, t.grade.as_ref());
        for e in &t.events {
            look(Host::Clip(e.id), &e.fx, e.grade.as_ref());
        }
    }
    look(Host::Output, &p.video_output_fx, p.video_output_grade.as_ref());
    for e in p.video_tracks.iter().flat_map(|t| &t.events) {
        out.extend(e.attach.is_some().then_some(Thing::Clip(e.id)));
        out.extend(Some(Thing::Frame(e.id)).filter(|x| x.attach(p).is_some()));
    }
    out
}

/// What is attached to a cross.
pub fn held(p: &Project, media: Id, cross: Id) -> Vec<Thing> {
    all(p).into_iter().filter(|thing| thing.attach(p).is_some_and(|a| a.holds(media, cross))).collect()
}

/// Takes a cross away: what was attached to it stays where it is at `t`. The object it went with is no longer
/// cut out, unless something shows it.
pub fn remove(p: &mut Project, rt: &Runtime, media: Id, cross: Id, t: Time) {
    // On the other timelines too: at the start of what follows it, there.
    let open = p.open_timeline;
    p.timelines_mut(|other| other.plays().any(|m| m == media), |p| {
        for thing in held(p, media, cross) {
            let t = if p.open_timeline == open { t } else { thing.extent(p).0 };
            if thing.attach(p).is_some_and(|a| a.cross == cross) {
                thing.leave(p, rt, t);
            } else {
                thing.with_second(p, rt, None, t);
            }
        }
    });
    let Some(m) = p.media.iter_mut().find(|m| m.id == media) else { return };
    let object = m.crosses.iter().find(|c| c.id == cross).and_then(|c| c.cutout);
    m.crosses.retain(|c| c.id != cross);
    if let Some(cutout) = object {
        crate::cutout::tidy(p, rveg_core::window::Object { media, cutout });
    }
}

/// After the frame of the project changed shape: what goes with a detail, in this frame, is as far
/// from it as before, by its size. `before`: the project as it was.
pub fn resettle(before: &Project, p: &mut Project, rt: &Runtime) {
    // What is drawn at the size of the frame has its new one.
    let mut after = rt.clone();
    after.sync_but_files(p);
    let clips: BTreeSet<Id> = before.video_tracks.iter().flat_map(|t| &t.events).map(|e| e.id).collect();
    for thing in all(p) {
        let there = thing.clip().is_none_or(|id| clips.contains(&id));
        // What is in the picture of a clip did not move in it.
        let moves = match thing.space(p, rt) {
            Some(Space::Picture(e)) => p.is_adjustment(e.media),
            Some(_) => true,
            None => false,
        };
        if !there || !moves {
            continue;
        }
        let (from, to) = thing.extent(p);
        let t = from + (to - from).scale(0.5);
        // What is on a surface stays there.
        let Some(a) = thing.attach(p).cloned().filter(|a| !a.is_on()) else { continue };
        let now = |p: &Project, rt: &Runtime| Some(Scene::new(p, rt).pose(&a, thing.space(p, rt)?, t)?.0);
        let was = thing.place(before, rt, t).map(|at| thing.motion(before, rt, t).apply(at));
        let (Some(old), Some(new), Some(was)) = (now(before, rt), now(p, &after), was) else { continue };
        // How much larger the detail is now, in heights of the frame.
        let k = (new.scale / old.scale.max(1e-4)).clamp(0.05, 20.0);
        let (w, h) = (p.settings.width as f32, p.settings.height.max(1) as f32);
        let reach = [0.5 * w / h - 0.08, 0.42];
        let at: [f32; 2] = std::array::from_fn(|i| {
            let (o, n) = if i == 0 { (old.x, new.x) } else { (old.y, new.y) };
            (n + k * (was[i] - o)).clamp(-reach[i], reach[i])
        });
        thing.set(p, None);
        thing.put(p, &after, at, t);
        thing.set(p, Some(Attach { from: new, ..a }));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::attached::tests::{Ball, Case, H, TIMES, W, s};
    use crate::cross::Cross;
    use rveg_core::params::values;
    use rveg_video::secondary::WindowKind;

    /// How far the square is from the ball, at each of [`TIMES`] (pixels).
    fn gaps(c: &Case) -> Vec<[f64; 2]> {
        let gap = |t: &f64| {
            let (red, green) = c.seen(s(*t));
            [red[0] - green[0], red[1] - green[1]]
        };
        TIMES.iter().map(gap).collect()
    }

    fn near(a: [f64; 2], b: [f64; 2], tolerance: f64) -> bool {
        (a[0] - b[0]).hypot(a[1] - b[1]) < tolerance
    }

    #[test]
    fn nothing_jumps_when_a_clip_is_attached_or_detached() {
        let mut c = Case::new();
        let (square, media, cross) = (Thing::Clip(c.square), c.media, c.cross);
        c.event(c.square).attach = None;
        c.event(c.square).pan_crop.as_mut().unwrap().frame.each_value(|r| *r = r.centered_at(30.0, -8.0));
        let (was, _) = c.seen(s(2.2));
        assert!(square.follow(&mut c.p, &c.rt, media, cross, s(2.2), false));
        let (now, ball) = c.seen(s(2.2));
        assert!(near(was, now, 0.1), "{was:?} {now:?}");
        // As far from the ball all along.
        assert!(gaps(&c).iter().all(|g| near(*g, [was[0] - ball[0], was[1] - ball[1]], 0.5)), "{:?}", gaps(&c));
        // Brought on it, then left where it is at another time.
        square.center(&mut c.p, &c.rt, s(3.0));
        c.follows(&TIMES, 0.5, "centered");
        let (there, _) = c.seen(s(3.5));
        square.leave(&mut c.p, &c.rt, s(3.5));
        assert!(TIMES.iter().all(|t| near(c.seen(s(*t)).0, there, 0.1)));
        assert!(square.attach(&c.p).is_none());
        // Attached with its middle on it at once; a cross on itself does not carry it.
        assert!(square.follow(&mut c.p, &c.rt, media, cross, s(9.0), true));
        c.follows(&TIMES, 0.5, "on it");
        assert!(!Thing::Clip(c.ball).follow(&mut c.p, &c.rt, media, cross, s(2.0), true));
    }

    #[test]
    fn its_way_becomes_keyframes() {
        let mut c = Case::new();
        let square = Thing::Clip(c.square);
        c.p.media[0].crosses[0].hidden = vec![(40, 50)];
        c.event(c.square).attach.as_mut().unwrap().hides = true;
        let frames = |c: &Case| (0..75).map(|i| crate::render_frame(&c.p, &c.rt, 25 + i, Quality::FULL)).collect::<Vec<_>>();
        let was = frames(&c);
        square.to_keys(&mut c.p, &c.rt);
        let e = c.event(c.square).clone();
        assert!(e.attach.is_none() && e.opacity.is_animated());
        let n = e.pan_crop.unwrap().frame.keys().len();
        assert!((4..45).contains(&n), "{n} keyframes for 75 pictures");
        let far = |a: &rveg_video::Frame, b: &rveg_video::Frame| a.pixels().iter().zip(b.pixels()).map(|(a, b)| (a.r - b.r).abs()).fold(0.0, f32::max);
        let worst = frames(&c).iter().zip(&was).map(|(a, b)| far(a, b)).fold(0.0, f32::max);
        assert!(worst < 0.5, "{worst}");
        assert!(all(&c.p).is_empty());
    }

    #[test]
    fn a_point_of_an_effect_is_put_on_the_detail_and_becomes_keyframes() {
        let mut c = Case::new();
        let (media, cross) = (c.media, c.cross);
        c.p.video_tracks.remove(0);
        c.event(c.ball).fx = vec![PluginRef::new("rveg.magnifier", values([("center_x", 30.0.into()), ("size", 20.0.into())]))];
        let host = Host::Clip(c.ball);
        let lens = Thing::Point { host, fx: 0, point: "center".into() };
        assert!(lens.follow(&mut c.p, &c.rt, media, cross, s(2.0), true));
        let info = c.rt.registry.info("rveg.magnifier").unwrap();
        let at = |c: &Case, t: f64| {
            let r = &chain(&c.p, host).unwrap()[0];
            let placed = Scene::new(&c.p, &c.rt).params(info, r, lens.space(&c.p, &c.rt).unwrap(), s(t), s(t - 1.0));
            let v = placed.map_or_else(|| r.params.clone(), |p| p.0);
            let p = Params::new(info.params, &v);
            let of = |id: &str| f64::from(p.float(id, s(t - 1.0)));
            [f64::from(W) * (0.5 + of("center_x") / 100.0), f64::from(H) * (0.5 + of("center_y") / 100.0), of("size")]
        };
        let on = |c: &Case, tolerance: f64| [1.0, 1.92, 2.72, 3.96].iter().all(|t| near([at(c, *t)[0], at(c, *t)[1]], Ball::at((t - 1.0) * 25.0), tolerance));
        assert!(on(&c, 0.1));
        // It grows with it.
        lens.attach_mut(&mut c.p).unwrap().size = true;
        let path: Vec<Option<Motion>> = (0..100).map(|i| Some(Motion { scale: 1.0 + i as f32 / 50.0, ..Ball::motion(f64::from(i)) })).collect();
        c.p.media[0].crosses[0].learn(0, &path[..1], &path);
        lens.attach_mut(&mut c.p).unwrap().from.scale = 1.0;
        assert!((at(&c, 3.0)[2] - 40.0).abs() < 0.1 && on(&c, 0.1), "{:?}", at(&c, 3.0));
        lens.to_keys(&mut c.p, &c.rt);
        assert!(chain(&c.p, host).unwrap()[0].attach.is_empty());
        assert!((at(&c, 3.0)[2] - 40.0).abs() < 0.3 && on(&c, 0.8), "{:?}", at(&c, 3.0));
    }

    #[test]
    fn a_window_and_two_crosses() {
        let mut c = Case::new();
        let (media, cross, ball) = (c.media, c.cross, c.ball);
        let mut r = PluginRef::new("rveg.invert", values([]));
        r.mask.push(Window::new(WindowKind::Ellipse));
        c.event(ball).fx = vec![r];
        let window = Thing::Mask { host: Host::Clip(ball), fx: 0, window: 0 };
        assert!(window.follow(&mut c.p, &c.rt, media, cross, s(2.0), true));
        // Where it is at time `t`, carried or by its keyframes.
        let at = |c: &Case, t: f64| {
            let w = window.window(&c.p).unwrap();
            let placed = Scene::new(&c.p, &c.rt).windows(std::slice::from_ref(w), window.space(&c.p, &c.rt).unwrap(), s(t));
            placed.map_or_else(|| w.clone(), |w| w[0].clone()).shape_at(s(t - 1.0))
        };
        let away = |c: &Case, t: f64, i: f64| (at(c, t).x - Ball::motion(i).x).hypot(at(c, t).y - Ball::motion(i).y);
        assert!(away(&c, 2.0, 25.0) < 1e-3 && away(&c, 3.0, 50.0) < 1e-3);
        // A second cross, further and further: it does not move at once, then it grows.
        let second = c.p.new_id();
        let mut other = Cross::new(second, [0.0, 0.0], 0);
        let path: Vec<Option<Motion>> = (0..100).map(|i| Some(Ball::motion(f64::from(i))).map(|m| Motion { x: m.x + 0.1 + 0.002 * i as f32, ..m })).collect();
        other.learn(0, &path[..1], &path);
        c.p.media[0].crosses.push(other);
        let was = at(&c, 2.0);
        window.with_second(&mut c.p, &c.rt, Some(second), s(2.0));
        assert!((at(&c, 2.0).width - was.width).abs() < 1e-4 && away(&c, 2.0, 25.0) < 1e-3);
        assert!((at(&c, 3.0).width / was.width - 0.2 / 0.15).abs() < 1e-3 && away(&c, 3.0, 50.0) < 1e-3);
        let bigger = at(&c, 3.0);
        window.to_keys(&mut c.p, &c.rt);
        assert!((at(&c, 3.0).width - bigger.width).abs() < 0.003 && away(&c, 3.0, 50.0) < 0.002 && away(&c, 2.0, 25.0) < 0.002);
        assert!(window.window(&c.p).unwrap().track.as_ref().unwrap().keys().len() < 50);
        // Tracked by itself, then attached: it does not move either.
        let was = at(&c, 3.0);
        assert!(window.follow(&mut c.p, &c.rt, media, cross, s(3.0), false));
        assert!(window.window(&c.p).unwrap().track.is_none() && (at(&c, 3.0).x - was.x).abs() < 1e-4 && (at(&c, 3.0).width - was.width).abs() < 1e-4);
        // The second cross taken away, then the first.
        window.with_second(&mut c.p, &c.rt, Some(cross), s(3.0));
        assert_eq!(window.attach(&c.p).unwrap().second, None, "the same cross twice is no line");
        window.with_second(&mut c.p, &c.rt, Some(second), s(3.0));
        assert_eq!((held(&c.p, media, cross).len(), held(&c.p, media, second).len()), (2, 1));
        remove(&mut c.p, &c.rt, media, second, s(3.0));
        assert_eq!(window.attach(&c.p).unwrap().second, None);
        remove(&mut c.p, &c.rt, media, cross, s(3.0));
        assert!(all(&c.p).is_empty() && c.p.media[0].crosses.is_empty());
        assert!((at(&c, 3.0).x - was.x).abs() < 1e-4 && (at(&c, 2.0).x - was.x).abs() < 1e-4);
    }

    #[test]
    fn the_frame_of_a_clip_goes_with_an_object_of_its_picture() {
        let mut c = Case::new();
        let (media, cross, ball, rate) = (c.media, c.cross, c.ball, c.p.settings.frame_rate);
        c.p.video_tracks.remove(0);
        let frame = Thing::Frame(ball);
        let seen = |c: &Case, t: f64| {
            let f = render_event(&c.p, &c.rt, &c.p.video_tracks[0].events[0], s(t), Quality::FULL);
            let (mut sum, mut at) = (0.0, [0.0; 2]);
            for (i, _) in f.pixels().iter().enumerate().filter(|(_, px)| px.g > 0.1) {
                (sum, at) = (sum + 1.0, [at[0] + (i as u32 % W) as f64 + 0.5, at[1] + (i as u32 / W) as f64 + 0.5]);
            }
            [at[0] / sum, at[1] / sum]
        };
        let was = seen(&c, 2.0);
        assert!(!frame.follow(&mut c.p, &c.rt, Id(999), cross, s(2.0), true) && c.event(ball).pan_crop.is_none());
        // The object comes in the middle of the frame, closer, and stays there.
        assert!(frame.follow(&mut c.p, &c.rt, media, cross, s(2.0), true));
        let e = c.event(ball);
        let f = e.pan_crop.as_mut().and_then(|pc| pc.follow.as_mut()).unwrap();
        assert!(f.inside && f.window.track.is_none());
        (f.smooth, f.inside) = (0.0, false);
        assert_eq!(all(&c.p), vec![frame.clone()]);
        let middle = [f64::from(W) / 2.0, f64::from(H) / 2.0];
        assert!(TIMES.iter().all(|t| near(seen(&c, *t), middle, 0.7)), "{:?}", TIMES.map(|t| seen(&c, t)));
        // Its image is not kept when the cross moves, nor changed by one that is on nothing.
        let q = Quality::FULL;
        let print = crate::prints::frame_prints(&c.p, &c.rt, q, 50, 1, 1);
        let mut other = c.p.clone();
        std::sync::Arc::make_mut(&mut other.media[0].crosses[0].path)[25].x += 0.1;
        assert_ne!(crate::prints::frame_prints(&other, &c.rt, q, 50, 1, 1), print);
        // Smoother, it is behind the object for a while, as much for the whole clip as for an instant.
        let e = c.event(ball);
        e.pan_crop.as_mut().unwrap().follow.as_mut().unwrap().smooth = 0.3;
        let (e, scene) = (c.p.video_tracks[0].events[0].clone(), Scene::new(&c.p, &c.rt));
        let pc = e.pan_crop.as_ref().unwrap();
        for k in 0..75 {
            let t = rate.time_of_frame(k);
            let [a, b] = [scene.solved(&e, pc, t), scene.solved_whole(&e, pc)].map(|pc| pc.rect_at(t, (W, H), (W, H)));
            assert!((a.center_x - b.center_x).hypot(a.center_y - b.center_y) < 0.05 && a.width == b.width, "{k}: {a:?} {b:?}");
        }
        assert!(TIMES.iter().any(|t| !near(seen(&c, *t), middle, 2.0)));
        // Its way in keyframes; or left as it is at an instant.
        let mut keyed = Case { p: c.p.clone(), rt: c.rt.clone(), ..Case::new() };
        frame.to_keys(&mut keyed.p, &keyed.rt);
        let pc = keyed.event(ball).pan_crop.clone().unwrap();
        assert!(pc.follow.is_none() && (5..45).contains(&pc.frame.keys().len()), "{}", pc.frame.keys().len());
        assert!([1.0, 1.92, 2.72, 3.96].iter().all(|t| near(seen(&keyed, *t), seen(&c, *t), 0.6)));
        let there = seen(&c, 2.7);
        remove(&mut c.p, &c.rt, media, cross, s(2.7));
        assert!(all(&c.p).is_empty() && c.event(ball).pan_crop.as_ref().unwrap().follow.is_none());
        assert!(near(seen(&c, 2.7), there, 0.1) && !near(seen(&c, 2.0), was, 2.0));
    }

    #[test]
    fn it_stays_beside_its_detail_when_the_frame_changes_shape() {
        let mut c = Case::new();
        let square = Thing::Clip(c.square);
        // Above the ball.
        c.event(c.square).attach.as_mut().unwrap().from = Motion { y: 40.0 / 270.0, ..Motion::IDENTITY };
        let before = c.p.clone();
        // Upright, the ball twice as large in it.
        (c.p.settings.width, c.p.settings.height) = (270, 480);
        c.event(c.ball).pan_crop = Some(PanCrop::new(Envelope::constant(CropRect { center_x: 340.0, center_y: 135.0, width: 135.0, height: 240.0, rotation: 0.0 })));
        resettle(&before, &mut c.p, &c.rt);
        c.rt.sync(&c.p);
        let (space, scene) = (square.space(&c.p, &c.rt).unwrap(), Scene::new(&c.p, &c.rt));
        let at = |t: f64| scene.motion(square.attach(&c.p).unwrap(), space, s(t)).apply(square.place(&c.p, &c.rt, s(t)).unwrap()).map(|v| f64::from(v) * 480.0);
        let ball = |t: f64| Ball::at((t - 1.0) * 25.0).map(|v| 2.0 * v);
        let gap = |t: f64| [at(t)[0] - (ball(t)[0] - 680.0), at(t)[1] - (ball(t)[1] - 270.0)];
        assert!(near(gap(2.52), gap(2.0), 0.5) && near(gap(2.52), [0.0, -80.0], 2.5), "{:?} {:?}", gap(2.52), gap(2.0));
    }

    #[test]
    fn a_longer_clip_follows_what_is_missing() {
        let mut c = Case::new();
        let mut short = Cross::new(c.cross, [Ball::motion(20.0).x, Ball::motion(20.0).y], 20);
        let seen = |r: std::ops::RangeInclusive<i64>| r.map(|i| Some(Ball::motion(i as f64))).collect::<Vec<_>>();
        short.learn(20, &seen(20..=20), &seen(20..=50));
        assert_eq!((short.end(true), short.end(false), short.covers(20, 60)), (Some(50), Some(20), false));
        short.extend(50, &seen(50..=50), &seen(50..=99));
        assert_eq!((short.first, short.last(), &short.fixes[..]), (20, 99, &[20][..]));
        assert!((short.at(75.0).x - Ball::motion(75.0).x).abs() < 1e-5);
        c.p.media[0].crosses[0] = short;
        c.follows(&TIMES[1..], 0.5, "longer");
    }
}
