//! Where what is attached to a tracking cross goes ([`rveg_core::Attach`], [`crate::cross`]).
//!
//! The cross is known in the pictures of its media; what is attached lives in the picture of its
//! own clip (an effect before the frame, a mask, a grade) or in the frame of the project (a title,
//! a picture, an effect of a track…). From one to the other, the clip that shows the media is
//! followed all the way: its speed, its stabilization, its Pan/Crop, and what it is itself attached
//! to. The preview and the engines ask the same functions: what is drawn is where it is rendered.

use std::borrow::Cow;

use rveg_core::plane::{Quad, Warp, is_flat};
use rveg_core::outline::Figure;
use rveg_core::space::Bent;
use rveg_core::window::{Object, Window, WindowShape};
use rveg_core::{Attach, Curve, Envelope, Keyframe, ParamValue, ParamValues, Params, PluginInfo, PluginRef, Time};
use rveg_video::color::Grade;
use rveg_video::pancrop::{Follow, PanCrop};
use rveg_video::tracking::Motion;
use rveg_video::{CropRect, Fit, Placing, VideoSource};

use crate::cross::Cross;
use crate::model::{Id, Project, VideoEvent};
use crate::render_video::{Cadence, Shutter, clamp_index, source_run, stabilization};
use crate::runtime::Runtime;
use crate::surface::Tones;

/// The frame of reference something attached is in.
#[derive(Clone, Copy, Debug)]
pub enum Space<'a> {
    /// The picture of a clip, stabilized, before its Pan/Crop.
    Picture(&'a VideoEvent),
    /// The frame of the project, for the effects of a clip once framed.
    Clip(&'a VideoEvent),
    /// The frame of the project, for a clip itself: it shows none of the crosses it goes with.
    Whole(&'a VideoEvent),
    /// The frame of the project, for a track (by its place), or for the output.
    Frame(Option<usize>),
}

impl<'a> Space<'a> {
    fn event(self) -> Option<&'a VideoEvent> {
        match self {
            Space::Picture(e) | Space::Clip(e) | Space::Whole(e) => Some(e),
            Space::Frame(_) => None,
        }
    }
}

/// Something attached to something that is itself attached, at most: beyond, it stays in place
/// (they may go round in circles).
const DEPTH: u32 = 3;

/// Pictures over which what hides with its detail fades.
const FADE: f64 = 2.5;

/// The settings of an effect that grow with the detail one of its points is attached to, when it
/// follows its size: how large what it draws is.
pub(crate) const GROWN: [(&str, &str); 5] = [(rveg_video::flare::ID, "size"), ("rveg.magnifier", "size"), ("rveg.bulge", "radius"), ("rveg.twirl", "radius"), ("rveg.title", "size")];

/// Whether effect `plugin` grows with what its point `point` is attached to.
pub fn grows(plugin: &str, point: &str) -> bool {
    point == "center" && GROWN.iter().any(|g| g.0 == plugin)
}

/// A clip that shows what is followed, where it is in its media, and over how many pictures on each side the motion is
/// averaged.
struct Sight<'a> {
    shown: &'a VideoEvent,
    src: std::sync::Arc<dyn VideoSource>,
    local: Time,
    pos: f64,
    around: f64,
}

/// How a clip is laid on a surface at an instant.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Laying {
    /// From the surface to the frame of the project, in heights of it from its center, or nearly when the lens bends it. Its
    /// sign says what is behind the camera.
    pub onto: Warp,
    /// The lens it is seen through when it bends: from the surface to the picture it took, then to the frame.
    pub bent: Option<(Bent, Warp)>,
    /// Its corners there. `None`: the camera is so near that it is not seen whole.
    pub corners: Option<Quad>,
    /// From the surface (0 to 1 across it and down it) to the frame of the clip, the one it would be in alone.
    pub own: Warp,
    pub cut: bool,
    /// How many times wider than high the surface is; the radius of its corners and how wide its edges fade, for a
    /// height of 1.
    pub wide: f64,
    pub round: f64,
    pub soft: f64,
}

/// The picture a surface is in, at an instant.
#[derive(Clone, Debug)]
pub struct Filmed<'a> {
    /// The clip that shows it.
    pub shown: &'a VideoEvent,
    /// The corners of the surface in its picture, as its file has it, in heights of it from its center.
    pub corners: Quad,
    /// What is seen of the surface there: the rest is behind something. `None`: that is not known, or not asked for.
    pub figure: Option<std::sync::Arc<Figure>>,
    pub tones: Option<Tones>,
    /// Pixels in the height of its picture.
    pub high: u32,
}

impl Laying {
    /// From the frame of the clip to that of the project.
    pub fn out(&self) -> Option<Warp> {
        Some(self.own.inverse()?.then(&self.onto))
    }

    /// Where the place `p` of the surface is in the frame, as the lens bends it.
    pub fn place(&self, p: [f64; 2]) -> Option<[f64; 2]> {
        self.bent.map_or_else(|| self.onto.apply(p), |(on, shown)| shown.apply(on.apply(p)?))
    }

    /// Where the place `p` of the frame of the clip goes.
    pub fn carry(&self, p: [f64; 2]) -> Option<[f64; 2]> {
        self.place(self.own.inverse()?.apply(p)?)
    }

    /// The way back: what of the frame of the clip is at the place `q` of the frame.
    pub fn back(&self, q: [f64; 2]) -> Option<[f64; 2]> {
        let on = match self.bent {
            Some((on, shown)) => on.back(shown.inverse()?.apply(q)?)?,
            None => self.onto.inverse()?.apply(q)?,
        };
        self.own.apply(on)
    }
}

/// The project at an instant, to look for what is attached to what.
#[derive(Clone, Copy)]
pub struct Scene<'a> {
    pub project: &'a Project,
    pub rt: &'a Runtime,
    pub(crate) shutter: Option<Shutter>,
    pub(crate) cadence: Cadence,
}

impl<'a> Scene<'a> {
    pub fn new(project: &'a Project, rt: &'a Runtime) -> Scene<'a> {
        Scene { project, rt, shutter: None, cadence: Cadence::of(project) }
    }

    /// The size of the picture of a clip, in pixels of the project for an adjustment clip.
    fn size(&self, e: &VideoEvent) -> (u32, u32) {
        if self.project.is_adjustment(e.media) { (self.project.settings.width, self.project.settings.height) } else { self.rt.shown(e).size() }
    }

    /// The width of the picture something is in, for a height of 1.
    pub fn aspect(&self, space: Space) -> f32 {
        let (w, h) = match space {
            Space::Picture(e) => self.size(e),
            _ => (self.project.settings.width, self.project.settings.height),
        };
        w as f32 / h.max(1) as f32
    }

    /// The clip that shows `media` at time `t` for something in `space`: its own clip if it does;
    /// otherwise the first one beneath it, then above it; if none does, the nearest in time, off or not.
    pub fn shown_by(&self, media: Id, space: Space, t: Time) -> Option<&'a VideoEvent> {
        let own = space.event();
        let itself = if let Space::Whole(e) = space { Some(e.id) } else { None };
        if let Some(e) = own.filter(|e| e.media == media && itself.is_none()) {
            // As it is in the project, not as it was given (they are the same).
            return self.project.video_tracks.iter().flat_map(|tr| &tr.events).find(|x| x.id == e.id);
        }
        let tracks = &self.project.video_tracks;
        let from = match space {
            Space::Frame(track) => track,
            _ => own.and_then(|e| tracks.iter().position(|tr| tr.events.iter().any(|x| x.id == e.id))),
        }
        .unwrap_or(0)
        .min(tracks.len());
        let order = || tracks[from..].iter().chain(tracks[..from].iter().rev());
        let there = |e: &&VideoEvent| e.media == media && itself != Some(e.id);
        order().find_map(|tr| tr.on().rev().filter(there).find(|e| e.start <= t && t < e.end())).or_else(|| {
            let far = |e: &VideoEvent| if t < e.start { (e.start - t).0 } else { (t - e.end()).0 };
            order().flat_map(|tr| tr.events.iter().filter(there)).min_by_key(|e| far(e))
        })
    }

    /// The picture of its media (fractional: on the way to the next one) that clip `e` shows at
    /// local time `local`.
    pub fn picture(&self, src: &dyn VideoSource, e: &VideoEvent, local: Time) -> f64 {
        if src.is_still() {
            return 0.0;
        }
        let now = source_run(src, e, local);
        // With motion blur, as it goes: from the picture shown when the shutter opens, at its pace.
        let opens = self.shutter.map_or(local, |s| (local - s.since).max(Time::ZERO));
        let pos = self.cadence.whole(src, e, opens).filter(|_| !src.is_continuous()).map_or(now, |k| {
            let opening = source_run(src, e, opens);
            (opening + k).floor() + (now - opening)
        });
        let whole = (pos + 1e-9).floor();
        clamp_index(src, e, whole as i64) as f64 + (pos - whole).max(0.0)
    }

    /// Where the cross (or the two) of `a` is at time `t` in `space`, and how much of it is seen
    /// (0..1). `None`: it does not exist, or nothing shows it.
    pub fn pose(&self, a: &Attach, space: Space, t: Time) -> Option<(Motion, f32)> {
        self.pose_in(a, space, t, 0)
    }

    fn pose_in(&self, a: &Attach, space: Space, t: Time, depth: u32) -> Option<(Motion, f32)> {
        let item = self.project.media_item(a.media)?;
        let cross = |id: Id| item.crosses.iter().find(|c| c.id == id);
        let (first, second) = (cross(a.cross)?, a.second.and_then(cross));
        let Sight { shown, src, local, pos, around } = self.sight(a, space, t)?;
        let at = |c: &Cross| c.steady(pos, around);
        let mut m = at(first);
        let mut seen = first.presence(pos, FADE);
        if let Some(second) = second {
            let o = at(second);
            let d = [o.x - m.x, o.y - m.y];
            m = Motion { scale: d[0].hypot(d[1]).max(1e-4), angle: d[1].atan2(d[0]).to_degrees(), ..m };
            seen = seen.min(second.presence(pos, FADE));
        }
        if let Some(inverse) = stabilization(src.as_ref(), shown, local, self.cadence.whole(src.as_ref(), shown, local)) {
            m = m.then(&inverse.inverse());
        }
        if matches!(space, Space::Picture(e) if e.id == shown.id) {
            return Some((m, seen));
        }
        m = carried(m, |p| self.to_frame(shown, shown.start + local, p, depth))?;
        if let Space::Picture(e) = space {
            m = carried(m, |p| self.to_picture(e, t, p, depth))?;
        }
        // Laid on a surface, a clip has its own frame.
        if let Space::Clip(e) = space
            && let Some(back) = self.laying(e, t, depth).and_then(|l| l.out()?.inverse())
        {
            m = carried(m, |p| back.apply(p).unwrap_or(p))?;
        }
        Some((m, seen))
    }

    /// The clip that shows what the crosses of `a` are on at time `t`, and where it is in its media.
    fn sight(&self, a: &Attach, space: Space, t: Time) -> Option<Sight<'a>> {
        let shown = self.shown_by(a.media, space, t)?;
        let src = self.rt.shown(shown);
        let local = (t - shown.start).max(Time::ZERO).min((shown.length - Time(1)).max(Time::ZERO));
        let pos = self.picture(src.as_ref(), shown, local);
        let around = f64::from(a.smooth.clamp(0.0, rveg_core::attach::MAX_SMOOTH)) * 0.5 * src.frame_rate().fps();
        Some(Sight { shown, src, local, pos, around })
    }

    /// How clip `e` is laid on the surface it goes with, at time `t`. `None`: it is laid on none.
    pub fn laid(&self, e: &VideoEvent, t: Time) -> Option<Laying> {
        self.laying(e, t, 0)
    }

    fn laying(&self, e: &VideoEvent, t: Time, depth: u32) -> Option<Laying> {
        let (a, lay) = e.attach.as_ref().and_then(|a| Some((a, a.lay?))).filter(|_| depth < DEPTH && !self.project.is_adjustment(e.media))?;
        let cross = self.project.media_item(a.media)?.crosses.iter().find(|c| c.id == a.cross)?;
        let surface = cross.surface.as_ref()?;
        let wide = surface.proportions();
        let corners = self.corners_in(a, cross, Space::Whole(e), t, depth + 1);
        let (onto, bent) = if cross.place.is_some() {
            let (on, shown) = self.filmed_in(a, cross, Space::Whole(e), t, depth + 1)?;
            (on.nearly().then(&shown), (on.bend != 0.0).then_some((on, shown)))
        } else {
            (Warp::onto(&corners?)?, None)
        };
        // Its picture as it is in its own frame, before its Pan/Crop.
        let ((sw, sh), s) = (self.size(e), &self.project.settings);
        let (picture, frame) = (f64::from(sw) / f64::from(sh.max(1)), f64::from(s.width) / f64::from(s.height.max(1)));
        let size = if picture >= frame { (frame, frame / picture) } else { (picture, 1.0) };
        let [kx, ky] = lay.fill.scales(size, wide);
        let own = match lay.part.map(|p| p.map(f64::from)) {
            Some([x0, y0, x1, y1]) if x1 - x0 > 1e-4 && y1 - y0 > 1e-4 => Warp::placed([x1 - x0, y1 - y0], [x0, y0]),
            _ => Warp::placed([wide / kx, 1.0 / ky], [-0.5 * wide / kx, -0.5 / ky]),
        };
        Some(Laying { onto, bent, corners, own, cut: lay.cut, wide, round: surface.radius(), soft: f64::from(lay.soft.clamp(0.0, rveg_core::attach::MAX_SOFT)) })
    }

    /// The picture the surface clip `e` is laid on is in at time `t`, when what is laid depends on it. `None`: it does
    /// not, or no clip shows the surface then.
    pub fn filmed(&self, e: &VideoEvent, t: Time) -> Option<Filmed<'a>> {
        let (a, lay) = e.attach.as_ref().and_then(|a| Some((a, a.lay?))).filter(|(_, lay)| lay.looks_at_it() && !self.project.is_adjustment(e.media))?;
        let item = self.project.media_item(a.media)?;
        let cross = item.crosses.iter().find(|c| c.id == a.cross)?;
        let Sight { shown, src, pos, around, .. } = self.sight(a, Space::Whole(e), t)?;
        if shown.off || t < shown.start || t >= shown.end() {
            return None;
        }
        let corners = cross.surface_at(pos, around)?;
        let (w, h) = src.size();
        let figure = lay.front.then(|| crate::cutout::seen_of(&item.cutouts, cross.id)?.at(pos, w as f32 / h.max(1) as f32)).flatten();
        let lit = lay.light > 0.0 || lay.shine > 0.0;
        (figure.is_some() || lit || lay.cut).then(|| Filmed { shown, corners, figure, tones: cross.surface.as_ref().and_then(|s| s.tones), high: h.max(1) })
    }

    /// Where the corners of the surface of `cross` are in the frame at time `t`, for what is in `space`, in
    /// heights of it from its center. `None`: it is no surface, or nothing shows it.
    pub fn corners(&self, media: Id, cross: &Cross, space: Space, t: Time) -> Option<Quad> {
        self.corners_in(&Attach::new(media, cross.id, Motion::IDENTITY), cross, space, t, 0)
    }

    fn corners_in(&self, a: &Attach, cross: &Cross, space: Space, t: Time, depth: u32) -> Option<Quad> {
        let Sight { shown, src, local, pos, around } = self.sight(a, space, t)?;
        let q = cross.surface_at(pos, around)?;
        let steadied = stabilization(src.as_ref(), shown, local, self.cadence.whole(src.as_ref(), shown, local)).map(|reads| reads.inverse());
        let q = q.map(|p| {
            let p = steadied.map_or(p, |m| m.apply(p.map(|v| v as f32)).map(f64::from));
            self.to_frame(shown, shown.start + local, p, depth)
        });
        (q.iter().flatten().all(|v| v.is_finite()) && is_flat(&q)).then_some(q)
    }

    /// What brings a surface put in the place the media of `a` was filmed in to the picture of it at time `t`, for what is in
    /// `space`, even when it is not seen whole; then what brings that picture to the frame. `None`: the camera is not known then.
    fn filmed_in(&self, a: &Attach, cross: &Cross, space: Space, t: Time, depth: u32) -> Option<(Bent, Warp)> {
        let Sight { shown, src, local, pos, .. } = self.sight(a, space, t)?;
        let on = cross.placed_at(pos)?;
        let steadied = stabilization(src.as_ref(), shown, local, self.cadence.whole(src.as_ref(), shown, local)).map(|reads| reads.inverse());
        // All the picture goes to the frame as one flat surface.
        let picture: Quad = [[-0.8, -0.45], [0.8, -0.45], [0.8, 0.45], [-0.8, 0.45]];
        let there = picture.map(|p| {
            let p = steadied.map_or(p, |m| m.apply(p.map(|v| v as f32)).map(f64::from));
            self.to_frame(shown, shown.start + local, p, depth)
        });
        Some((on, Warp::between(&picture, &there)?))
    }

    /// From heights of the picture of clip `e`, stabilized, to heights of the frame.
    fn to_frame(self, e: &VideoEvent, t: Time, p: [f64; 2], depth: u32) -> [f64; 2] {
        let Some((placing, (sw, sh), (w, h))) = self.placing(e, t, depth) else { return p };
        let (x, y) = placing.output(p[0] * sh + sw / 2.0, p[1] * sh + sh / 2.0);
        let own = [(x - w / 2.0) / h, (y - h / 2.0) / h];
        self.laying(e, t, depth).and_then(|l| l.carry(own)).unwrap_or(own)
    }

    fn to_picture(self, e: &VideoEvent, t: Time, p: [f64; 2], depth: u32) -> [f64; 2] {
        let Some((placing, (sw, sh), (w, h))) = self.placing(e, t, depth) else { return p };
        let p = self.laying(e, t, depth).and_then(|l| l.back(p)).unwrap_or(p);
        let (x, y) = placing.source(p[0] * h + w / 2.0, p[1] * h + h / 2.0);
        [(x - sw / 2.0) / sh, (y - sh / 2.0) / sh]
    }

    /// The picture of its media clip `e` shows at time `t`, and where the place `p` of the frame (in
    /// its heights, from its center) is in it, before its stabilization.
    pub fn in_picture(&self, e: &VideoEvent, t: Time, p: [f32; 2]) -> (f64, [f32; 2]) {
        let src = self.rt.shown(e);
        let local = t - e.start;
        let q = self.to_picture(e, t, p.map(f64::from), 0).map(|v| v as f32);
        let q = stabilization(src.as_ref(), e, local, self.cadence.whole(src.as_ref(), e, local)).map_or(q, |reads| reads.apply(q));
        (self.picture(src.as_ref(), e, local), q)
    }

    /// The other way round: where a place of the picture of clip `e` is in the frame at time `t`.
    pub fn in_frame(&self, e: &VideoEvent, t: Time, p: [f32; 2]) -> [f32; 2] {
        let (src, local) = (self.rt.shown(e), t - e.start);
        let reads = stabilization(src.as_ref(), e, local, self.cadence.whole(src.as_ref(), e, local));
        let q = reads.map_or(p, |reads| reads.inverse().apply(p));
        self.to_frame(e, t, q.map(f64::from), 0).map(|v| v as f32)
    }

    /// Where the place `p` of the frame is in the picture of clip `e` once stabilized, at time `t`.
    pub fn to_own(self, e: &VideoEvent, t: Time, p: [f32; 2]) -> [f32; 2] {
        self.to_picture(e, t, p.map(f64::from), 0).map(|v| v as f32)
    }

    /// Where the place `p` of the picture of clip `e`, once stabilized, is in the frame at time `t`.
    pub fn from_own(self, e: &VideoEvent, t: Time, p: [f32; 2]) -> [f32; 2] {
        self.to_frame(e, t, p.map(f64::from), 0).map(|v| v as f32)
    }

    /// How clip `e` is placed, with the size of its picture and that of the frame.
    #[allow(clippy::type_complexity)]
    fn placing(&self, e: &VideoEvent, t: Time, depth: u32) -> Option<(Placing, (f64, f64), (f64, f64))> {
        let (rect, fit) = self.placed_in(e, t, depth)?;
        let ((sw, sh), s) = (self.size(e), &self.project.settings);
        let (w, h) = (f64::from(s.width), f64::from(s.height));
        Some((Placing::new(&rect, fit, w, h), (f64::from(sw), f64::from(sh)), (w, h)))
    }

    /// The part of its picture clip `e` shows at time `t`: its Pan/Crop, carried by what it is
    /// attached to (laid on a surface, in its own frame: [`laid`](Self::laid)). `None`: an adjustment clip that is the frame beneath as it is.
    pub fn placed(&self, e: &VideoEvent, t: Time) -> Option<(CropRect, Fit)> {
        self.placed_in(e, t, 0)
    }

    fn placed_in(&self, e: &VideoEvent, t: Time, depth: u32) -> Option<(CropRect, Fit)> {
        let (rect, fit) = self.framed(e, t)?;
        Some((self.carry(e, t, rect, fit, depth), fit))
    }

    /// The same, left where its Pan/Crop puts it.
    pub fn framed(&self, e: &VideoEvent, t: Time) -> Option<(CropRect, Fit)> {
        let ((sw, sh), out) = (self.size(e), (self.project.settings.width, self.project.settings.height));
        match &e.pan_crop {
            Some(pc) => Some((self.solved(e, pc, t - e.start).rect_at(t - e.start, (sw, sh), out), pc.fit())),
            None if self.project.is_adjustment(e.media) => None,
            None => Some((CropRect::fit(sw, sh, f64::from(out.0) / f64::from(out.1)), Fit::KEEP)),
        }
    }

    /// `pc`, a Pan/Crop for clip `e`, around its local time `t` (a frame before and after, as far as
    /// it is smoothed): when its frame goes with a cross, the motion of the cross is in it.
    pub fn solved<'b>(&self, e: &VideoEvent, pc: &'b PanCrop, t: Time) -> Cow<'b, PanCrop> {
        self.solved_at(e, pc, |f| {
            let frame = self.project.settings.frame_rate.frame_duration();
            // Whole frames apart: between two of them, a picture is still the one before.
            let reach = (3.0 * f64::from(f.smooth.clamp(0.0, 5.0)) / frame.seconds()).ceil() as i64 + 1;
            let step = (reach / 45).max(1);
            (-reach / step - 1..=reach / step + 1).map(|k| t + frame.scale((k * step) as f64)).chain([t - frame, t + frame]).collect()
        })
    }

    /// The same for the whole clip: for its way on the picture, to an instant or so when it is long.
    pub fn solved_whole<'b>(&self, e: &VideoEvent, pc: &'b PanCrop) -> Cow<'b, PanCrop> {
        self.solved_at(e, pc, |_| {
            const MOST: i64 = 2000;
            let rate = self.project.settings.frame_rate;
            let n = rate.frame_at(e.length).max(1);
            if n <= MOST { (0..=n).map(|k| rate.time_of_frame(k)).collect() } else { (0..=MOST).map(|k| e.length.scale(k as f64 / MOST as f64)).collect() }
        })
    }

    fn solved_at<'b>(&self, e: &VideoEvent, pc: &'b PanCrop, times: impl FnOnce(&Follow) -> Vec<Time>) -> Cow<'b, PanCrop> {
        let Some((follow, a)) = pc.follow.as_ref().and_then(|f| Some((f, f.window.attach.as_ref()?))) else { return Cow::Borrowed(pc) };
        let last = (e.length - Time(1)).max(Time::ZERO);
        let mut times: Vec<Time> = times(follow).into_iter().map(|t| t.clamp(Time::ZERO, last)).collect();
        times.sort_unstable();
        times.dedup();
        // Only an object of its own picture.
        let motion = |t: Time| if a.media == e.media { self.motion(a, Space::Picture(e), e.start + t) } else { Motion::IDENTITY };
        let track = Envelope::from_keys(times.into_iter().map(|t| Keyframe::new(t, motion(t), Curve::Linear)));
        let window = Window { track: Some(track), attach: None, ..follow.window.clone() };
        Cow::Owned(PanCrop { follow: Some(Follow { window, ..follow.clone() }), ..pc.clone() })
    }

    /// `rect`, the part of its picture that clip `e` shows, once carried by what it is attached to.
    pub(crate) fn carry(&self, e: &VideoEvent, t: Time, rect: CropRect, fit: Fit, depth: u32) -> CropRect {
        let Some(a) = e.attach.as_ref().filter(|a| depth < DEPTH && a.lay.is_none()) else { return rect };
        let Some((now, _)) = self.pose_in(a, Space::Whole(e), t, depth + 1) else { return rect };
        let s = &self.project.settings;
        moved(&rect, fit, &a.motion(&now), (f64::from(s.width), f64::from(s.height)))
    }

    /// What carries the thing attached by `a`, in `space`, at time `t` (nothing if its cross is
    /// gone).
    pub fn motion(&self, a: &Attach, space: Space, t: Time) -> Motion {
        self.pose(a, space, t).map_or(Motion::IDENTITY, |(now, _)| a.motion(&now))
    }

    /// How much of the thing attached by `a` shows at time `t`.
    pub fn presence(&self, a: &Attach, space: Space, t: Time) -> f32 {
        if !a.hides {
            return 1.0;
        }
        // What is in a place goes with what shows it.
        let place = self.project.media_item(a.media).is_some_and(|m| m.crosses.iter().any(|c| c.id == a.cross && c.place.is_some()));
        if place && self.shown_by(a.media, space, t).is_none_or(|e| e.off || t < e.start || t >= e.end()) {
            return 0.0;
        }
        self.pose(a, space, t).map_or(1.0, |(_, seen)| seen)
    }

    /// The settings of effect `r` at time `t` (`local`, for its owner), its points where what they
    /// are attached to brings them, and how much of it shows. `None`: nothing is attached.
    pub fn params(&self, info: &PluginInfo, r: &PluginRef, space: Space, t: Time, local: Time) -> Option<(ParamValues, f32)> {
        if r.attach.is_empty() {
            return None;
        }
        let (now, aspect) = (Params::new(info.params, &r.params), self.aspect(space));
        let mut out = r.params.clone();
        let mut shows = 1.0f32;
        for (point, a) in &r.attach {
            let (x, y) = (format!("{point}_x"), format!("{point}_y"));
            if !now.is_number(&x) || !now.is_number(&y) {
                continue;
            }
            let Some((pose, seen)) = self.pose(a, space, t) else { continue };
            let m = a.motion(&pose);
            let p = m.apply([now.float(&x, local) / 100.0 * aspect, now.float(&y, local) / 100.0]);
            out.insert(x, ParamValue::Placed(p[0] / aspect * 100.0));
            out.insert(y, ParamValue::Placed(p[1] * 100.0));
            for (_, size) in GROWN.iter().filter(|g| g.0 == r.plugin && point == "center" && a.size && now.is_number(g.1)) {
                out.insert((*size).to_owned(), ParamValue::Float(Envelope::constant(now.float(size, local) * m.scale)));
            }
            if a.hides {
                shows = shows.min(seen);
            }
        }
        Some((out, shows))
    }

    /// The windows of a mask at time `t`, those attached where their cross brings them. `None`:
    /// none is.
    pub fn windows(&self, windows: &[Window], space: Space, t: Time) -> Option<Vec<Window>> {
        let place = |w: &Window| match &w.attach {
            Some(a) if let Some(warp) = self.warp(a, space, t) => Window { warp: Some(warp), track: None, attach: None, ..w.clone() },
            Some(a) => Window { track: Some(Envelope::constant(self.motion(a, space, t))), attach: None, ..w.clone() },
            None => w.object.as_ref().and_then(|o| self.outlined(w, o, space, t)).unwrap_or_else(|| w.clone()),
        };
        windows.iter().any(carried_away).then(|| windows.iter().map(place).collect())
    }

    /// What brings a window drawn on a surface, as `a` has it, from its own place to where the surface is at time `t`, in
    /// perspective. `None`: it is not on one, or nothing shows it.
    pub fn warp(&self, a: &Attach, space: Space, t: Time) -> Option<Warp> {
        let (from, now) = (a.corners?, self.corners_for(a, space, t)?);
        let warp = Warp::between(&from, &now)?;
        // Its middle is seen: what is behind the eye is on the other side.
        let m = [0, 1].map(|i| from.iter().map(|p| p[i]).sum::<f64>() / 4.0);
        let depth = warp.0[6] * m[0] + warp.0[7] * m[1] + warp.0[8];
        (depth.is_finite() && depth != 0.0).then(|| Warp(warp.0.map(|v| v / depth)))
    }

    /// Where the corners of the surface of `a` are at time `t`, in the frame of reference of what is in `space`.
    pub fn corners_for(&self, a: &Attach, space: Space, t: Time) -> Option<Quad> {
        let cross = self.project.media_item(a.media)?.crosses.iter().find(|c| c.id == a.cross)?;
        let Sight { shown, src, local, pos, around } = self.sight(a, space, t)?;
        let q = if matches!(space, Space::Picture(e) if e.id == shown.id) {
            let q = cross.surface_at(pos, around)?;
            let steadied = stabilization(src.as_ref(), shown, local, self.cadence.whole(src.as_ref(), shown, local)).map(|reads| reads.inverse());
            q.map(|p| steadied.map_or(p, |m| m.apply(p.map(|v| v as f32)).map(f64::from)))
        } else {
            let q = self.corners_in(a, cross, space, t, 0)?;
            match space {
                Space::Picture(e) => q.map(|p| self.to_picture(e, t, p, 0)),
                // Laid on a surface, a clip has its own frame.
                Space::Clip(e) => match self.laying(e, t, 0).and_then(|l| l.out()?.inverse()) {
                    Some(back) => back.quad(&q)?,
                    None => q,
                },
                _ => q,
            }
        };
        (q.iter().flatten().all(|v| v.is_finite()) && is_flat(&q)).then_some(q)
    }

    /// Window `w` along the outline of object `o`, where a clip shows it at time `t`. `None`: the object
    /// is not known any more, or nothing shows it.
    pub fn outlined(&self, w: &Window, o: &Object, space: Space, t: Time) -> Option<Window> {
        let cutout = self.project.media_item(o.media)?.cutouts.iter().find(|c| c.id == o.cutout)?;
        let shown = self.shown_by(o.media, space, t)?;
        let src = self.rt.shown(shown);
        let local = (t - shown.start).max(Time::ZERO).min((shown.length - Time(1)).max(Time::ZERO));
        let (pw, ph) = src.size();
        let figure = cutout.at(self.picture(src.as_ref(), shown, local), pw as f32 / ph.max(1) as f32)?;
        let steadied = stabilization(src.as_ref(), shown, local, self.cadence.whole(src.as_ref(), shown, local)).map(|reads| reads.inverse());
        let map = |p: [f64; 2]| {
            let q = p.map(|v| v as f32);
            let q = steadied.map_or(q, |m| m.apply(q)).map(f64::from);
            let own = matches!(space, Space::Picture(e) if e.id == shown.id);
            let q = if own { q } else { self.to_frame(shown, shown.start + local, q, 0) };
            if let (Space::Picture(e), false) = (space, own) { self.to_picture(e, t, q, 0) } else { q }
        };
        let placed = laid(figure.aspect(), map)?;
        Some(w.outlined(figure, placed))
    }

    /// The same for the windows of the layers of a grade.
    pub fn grade(&self, g: &Grade, space: Space, t: Time) -> Option<Grade> {
        if !g.layers.iter().any(|l| l.windows.iter().any(carried_away)) {
            return None;
        }
        let mut g = g.clone();
        for l in &mut g.layers {
            if let Some(windows) = self.windows(&l.windows, space, t) {
                l.windows = windows;
            }
        }
        Some(g)
    }
}

/// A window that is where something of a picture is.
fn carried_away(w: &Window) -> bool {
    w.attach.is_some() || w.object.is_some()
}

/// Where `map` brings a whole picture, `aspect` times wider than high: stretched, turned, or as in a
/// mirror (its width is then below 0). `None`: nowhere.
fn laid(aspect: f32, map: impl Fn([f64; 2]) -> [f64; 2]) -> Option<WindowShape> {
    const ARM: f64 = 0.25;
    let (o, across, down) = (map([0.0; 2]), map([ARM, 0.0]), map([0.0, ARM]));
    let (across, down) = ([across[0] - o[0], across[1] - o[1]], [down[0] - o[0], down[1] - o[1]]);
    let mirror = if across[0] * down[1] - across[1] * down[0] < 0.0 { -1.0 } else { 1.0 };
    let (width, height) = (f64::from(aspect) * across[0].hypot(across[1]) / ARM * mirror, down[0].hypot(down[1]) / ARM);
    let angle = (across[1] * mirror).atan2(across[0] * mirror).to_degrees();
    let s = WindowShape { x: o[0] as f32, y: o[1] as f32, width: width as f32, height: height as f32, angle: angle as f32, ..WindowShape::default() };
    let sane = [s.x, s.y, s.width, s.height, s.angle].iter().all(|v| v.is_finite());
    (sane && s.width.abs() > 1e-6 && s.height > 1e-6).then_some(s)
}

/// The pose `m` seen through `map`, which keeps shapes. `None`: it brings it nowhere.
fn carried(m: Motion, map: impl Fn([f64; 2]) -> [f64; 2]) -> Option<Motion> {
    const ARM: f64 = 0.05;
    let (s, c) = f64::from(m.angle).to_radians().sin_cos();
    let at = [f64::from(m.x), f64::from(m.y)];
    let (o, end) = (map(at), map([at[0] + ARM * c, at[1] + ARM * s]));
    let arm = [end[0] - o[0], end[1] - o[1]];
    let scale = f64::from(m.scale) * arm[0].hypot(arm[1]) / ARM;
    let out = Motion { x: o[0] as f32, y: o[1] as f32, scale: scale as f32, angle: arm[1].atan2(arm[0]).to_degrees() as f32 };
    (out.x.is_finite() && out.y.is_finite() && out.scale.is_finite() && out.scale > 0.0).then_some(out)
}

/// The part of a picture shown by a clip in a frame of `out` pixels, once the clip is moved there
/// by `m`: the other way round, `rect` moves, and grows as the clip gets smaller.
pub fn moved(rect: &CropRect, fit: Fit, m: &Motion, out: (f64, f64)) -> CropRect {
    let k = f64::from(m.scale).max(1e-4);
    let (sx, sy) = fit.scales(rect, out.0, out.1);
    // The middle of the frame, brought back to where it was before the motion.
    let (sin, cos) = f64::from(m.angle).to_radians().sin_cos();
    let (tx, ty) = (-f64::from(m.x) * out.1 / k, -f64::from(m.y) * out.1 / k);
    let (dx, dy) = ((tx * cos + ty * sin) / sx, (-tx * sin + ty * cos) / sy);
    let (rs, rc) = rect.rotation.to_radians().sin_cos();
    // Mirrored, it turns the other way.
    let turn = if fit.flip_h != fit.flip_v { f64::from(m.angle) } else { -f64::from(m.angle) };
    CropRect { center_x: rect.center_x + dx * rc - dy * rs, center_y: rect.center_y + dx * rs + dy * rc, width: rect.width / k, height: rect.height / k, rotation: rect.rotation + turn }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::cross::{self, Cross, Look};
    use crate::model::{MediaSource, MotionBlur, ProjectSettings, VideoTrack};
    use crate::render_video::{Quality, render_at};
    use rveg_core::params::values;
    use rveg_core::{Curve, FrameRate, Keyframe};
    use rveg_video::secondary::WindowKind;
    use rveg_video::{Frame, PanCrop, Rgba};
    use std::sync::Arc;

    pub const W: u32 = 480;
    pub const H: u32 = 270;

    pub fn s(x: f64) -> Time {
        Time::from_seconds(x)
    }

    /// A green ball with a pattern on a gray background, that wanders: 480 × 270, 25 frames per
    /// second, 4 seconds.
    #[derive(Debug)]
    pub struct Ball;

    impl Ball {
        /// Where it is in picture `i` (pixels).
        pub fn at(i: f64) -> [f64; 2] {
            let t = i / 25.0;
            [240.0 + 110.0 * (1.3 * t).sin(), 135.0 + 50.0 * (2.1 * t).sin()]
        }

        pub fn motion(i: f64) -> Motion {
            let [x, y] = Ball::at(i);
            Motion { x: ((x - 240.0) / 270.0) as f32, y: ((y - 135.0) / 270.0) as f32, ..Motion::IDENTITY }
        }
    }

    impl VideoSource for Ball {
        fn size(&self) -> (u32, u32) {
            (W, H)
        }
        fn frame_rate(&self) -> FrameRate {
            FrameRate::FPS_25
        }
        fn duration(&self) -> Option<Time> {
            Some(s(4.0))
        }
        fn frame(&self, i: i64) -> Frame {
            let [bx, by] = Ball::at(i as f64);
            Frame::from_fn(W, H, |x, y| {
                let (dx, dy) = (f64::from(x) + 0.5 - bx, f64::from(y) + 0.5 - by);
                let inside = (18.0 - dx.hypot(dy)).clamp(0.0, 1.0) as f32;
                let pattern = (0.6 + 0.4 * (dx * 0.45).sin() * (dy * 0.5 + 0.7).cos()) as f32;
                Rgba::rgb(0.05, 0.05 + inside * (0.8 * pattern), 0.05)
            })
        }
    }

    #[derive(Debug)]
    struct BallGenerator;

    static BALL: PluginInfo = PluginInfo { id: "test.ball", name: "Ball", category: "Test", params: &[] };

    impl rveg_video::VideoGenerator for BallGenerator {
        fn info(&self) -> &'static PluginInfo {
            &BALL
        }
        fn create(&self, _: &Params, _: u32, _: u32, _: FrameRate) -> Arc<dyn VideoSource> {
            Arc::new(Ball)
        }
    }

    fn generator(id: &str, params: ParamValues, width: u32, height: u32) -> MediaSource {
        MediaSource::VideoGenerator { generator: PluginRef::new(id, params), width, height }
    }

    /// The ball on the second track, from 1 s to 4 s, with its cross; above it, a red square of 20
    /// pixels from 1 to 4 s, attached to the ball, that was in its middle at picture 0.
    pub struct Case {
        pub p: Project,
        pub rt: Runtime,
        pub ball: Id,
        pub square: Id,
        pub media: Id,
        pub cross: Id,
    }

    impl Case {
        pub fn new() -> Case {
            let mut p = Project::new(ProjectSettings { width: W, height: H, frame_rate: FrameRate::FPS_25, ..Default::default() });
            let media = p.add_media("Ball", generator("test.ball", Default::default(), W, H));
            let red = p.add_media("Red", generator("rveg.gen.solid", values([("color", [1.0, 0.0, 0.0, 1.0].into())]), 20, 20));
            let (ball, square, cross) = (p.new_id(), p.new_id(), p.new_id());
            let mut c = Cross::new(cross, [0.0, 0.0], 0);
            let path: Vec<Option<Motion>> = (0..100).map(|i| Some(Ball::motion(f64::from(i)))).collect();
            c.learn(0, &path[..1], &path);
            p.media[0].crosses.push(c);
            let mut clip = VideoEvent::new(square, red, s(1.0), s(3.0));
            // 20 pixels stay 20 pixels.
            let mut rect = CropRect::full(20, 20);
            (rect.width, rect.height) = (f64::from(W), f64::from(H));
            clip.pan_crop = Some(PanCrop::new(Envelope::constant(rect)));
            clip.attach = Some(Attach::new(media, cross, Motion::IDENTITY));
            for e in [clip, VideoEvent::new(ball, media, s(1.0), s(3.0))] {
                let id = p.new_id();
                let mut track = VideoTrack::new(id, "V");
                track.add(e);
                p.video_tracks.push(track);
            }
            let mut registry = crate::Registry::builtin();
            registry.video_generators.push(Arc::new(BallGenerator));
            let mut rt = Runtime::new(Arc::new(registry));
            rt.sync(&p);
            Case { p, rt, ball, square, media, cross }
        }

        pub fn event(&mut self, id: Id) -> &mut VideoEvent {
            crate::edit::video_event_mut(&mut self.p, id).unwrap()
        }

        /// The middle of what is red, and of what is green, at time `t` (pixels), the square being
        /// taken away for the second.
        pub fn seen(&self, t: Time) -> ([f64; 2], [f64; 2]) {
            let middle = |p: &Project, c: fn(Rgba) -> f32| {
                let f = render_at(p, &self.rt, t, Quality::FULL);
                let (mut sum, mut x0, mut y0) = (0.0f64, 0.0, 0.0);
                for (i, px) in f.pixels().iter().enumerate() {
                    let v = f64::from((c(*px) - 0.1).max(0.0));
                    let (x, y) = ((i as u32 % W) as f64 + 0.5, (i as u32 / W) as f64 + 0.5);
                    (sum, x0, y0) = (sum + v, x0 + v * x, y0 + v * y);
                }
                [x0 / sum, y0 / sum]
            };
            let mut without = self.p.clone();
            without.video_tracks.remove(0);
            (middle(&self.p, |c| c.r), middle(&without, |c| if c.g > 0.1 { 1.0 } else { 0.0 }))
        }

        pub fn follows(&self, times: &[f64], tolerance: f64, what: &str) {
            for t in times {
                let (red, green) = self.seen(s(*t));
                let gap = (red[0] - green[0]).hypot(red[1] - green[1]);
                assert!(gap < tolerance, "{what}, {t} s: {red:?} on {green:?}");
            }
        }
    }

    pub const TIMES: [f64; 4] = [1.02, 1.9, 2.7, 3.94];

    #[test]
    fn a_clip_goes_with_the_detail_it_is_attached_to() {
        let mut c = Case::new();
        c.follows(&TIMES, 0.4, "as it is");
        // Off the ball, it stays as far from it.
        c.event(c.square).attach.as_mut().unwrap().from = Motion { x: -40.0 / 270.0, ..Motion::IDENTITY };
        let (red, green) = c.seen(s(2.0));
        assert!((red[0] - green[0] - 40.0).abs() < 0.4 && (red[1] - green[1]).abs() < 0.4, "{red:?} {green:?}");
        c.event(c.square).attach.as_mut().unwrap().from = Motion::IDENTITY;
        // Whatever becomes of the clip that shows it: cut, faster, backwards, moved, reframed.
        let ball = c.ball;
        c.event(ball).take_offset = s(0.6);
        c.event(ball).playback_rate = 1.4;
        c.follows(&TIMES, 0.4, "faster");
        c.event(ball).velocity = Some(Envelope::constant(1.0).key(s(0.0), 1.0, Curve::Linear).key(s(2.0), -1.0, Curve::Smooth));
        c.follows(&TIMES, 0.4, "with a velocity");
        let zoomed = CropRect { center_x: 220.0, center_y: 140.0, width: 330.0, height: 185.6, rotation: 20.0 };
        c.event(ball).pan_crop = Some(PanCrop { flip_h: true, ..PanCrop::new(Envelope::from_keys([Keyframe::new(s(0.0), CropRect::full(W, H), Curve::Linear), Keyframe::new(s(3.0), zoomed, Curve::Linear)])) });
        c.follows(&TIMES, 0.7, "reframed");
        // No clip shows it any more: it stays where it was last.
        c.event(ball).length = s(1.0);
        let c1 = c.p.video_tracks[0].events[0].clone();
        let scene = Scene::new(&c.p, &c.rt);
        assert_eq!(scene.placed(&c1, s(2.5)), scene.placed(&c1, s(3.5)));
        // Its cross gone, it is where its Pan/Crop puts it.
        c.p.media[0].crosses.clear();
        let scene = Scene::new(&c.p, &c.rt);
        assert_eq!(scene.placed(&c1, s(1.5)), scene.framed(&c1, s(1.5)));
    }

    /// The ball of a case, cut out of its media, its outline known every `step` pictures.
    pub fn cut(c: &mut Case, step: i64) -> Object {
        use crate::cutout::{Cutout, Shown, tests::disc};
        let at = |i: i64| disc([Ball::motion(i as f64).x, Ball::motion(i as f64).y], 17.5 / 270.0, W as f32 / H as f32);
        let id = c.p.new_id();
        let mut cutout = Cutout::new(id, Shown::default(), step, at(0));
        cutout.extend(true, (1..=100 / step).map(|k| at(k * step)));
        c.p.media[0].cutouts.push(cutout);
        Object { media: c.media, cutout: id }
    }

    #[test]
    fn a_cut_out_stays_on_its_object() {
        let mut c = Case::new();
        c.p.video_tracks.remove(0);
        let ball = c.ball;
        // How many pixels are on the wrong side of the edge at time `t`, out of those of the ball: the
        // red of the background says how much of the clip shows.
        let wrong = |c: &Case, masked: &Project, t: f64| {
            let [plain, cut] = [&c.p, masked].map(|p| render_at(p, &c.rt, s(t), Quality::FULL));
            let mut gap = [0.0f32; 2];
            for (a, b) in plain.pixels().iter().zip(cut.pixels()).filter(|(a, _)| a.r > 0.049) {
                let shows = (b.r / a.r).clamp(0.0, 1.0);
                let (inside, outside) = (a.g > 0.2, a.g < 0.051);
                gap[0] += if inside { 1.0 - shows } else if outside { shows } else { 0.0 };
                gap[1] += f32::from(inside);
            }
            (gap[0], gap[1])
        };
        let zoomed = CropRect { center_x: 220.0, center_y: 140.0, width: 330.0, height: 185.6, rotation: 20.0 };
        let shake: Vec<Motion> = (0..100).map(|k| k as f32).map(|t| Motion { x: 0.03 * (t * 1.7).sin(), y: 0.02 * (t * 2.3).cos(), scale: 1.0 + 0.02 * (t * 0.9).sin(), angle: 2.0 * (t * 1.3).sin() }).collect();
        type Change<'a> = (&'a str, &'a dyn Fn(&mut VideoEvent));
        let changes: [Change; 5] = [
            ("as it is", &|_| {}),
            ("cut and faster", &|e| (e.take_offset, e.playback_rate) = (s(0.6), 1.4)),
            ("backwards", &|e| e.velocity = Some(Envelope::constant(1.0).key(s(0.0), 1.0, Curve::Linear).key(s(2.0), -1.0, Curve::Smooth))),
            ("in a mirror, turned, larger", &|e| e.pan_crop = Some(PanCrop { flip_h: true, ..PanCrop::new(Envelope::from_keys([Keyframe::new(s(0.0), CropRect::full(W, H), Curve::Linear), Keyframe::new(s(3.0), zoomed, Curve::Linear)])) })),
            ("stabilized", &|e| {
                e.pan_crop = None;
                e.stabilize = Some(rveg_video::stabilize::Stabilize { path: shake.clone(), fps: 25.0, aspect: W as f32 / H as f32, smoothing: 0.4, ..Default::default() });
            }),
        ];
        let object = cut(&mut c, 1);
        let mask = |o: Object| PluginRef { mask: vec![Window::around(o)], ..PluginRef::new("rveg.mask", Default::default()) };
        for (what, change) in changes {
            change(c.event(ball));
            for on_track in [false, true] {
                let mut masked = c.p.clone();
                let track = &mut masked.video_tracks[0];
                if on_track { track.fx.push(mask(object)) } else { track.events[0].fx.push(mask(object)) }
                for t in [1.2, 1.9, 2.4, 3.3, 3.9] {
                    let (gap, size) = wrong(&c, &masked, t);
                    assert!(size > 500.0 && gap < 0.05 * size, "{what}, track {on_track}, at {t}: {gap} of {size}");
                }
            }
        }
        // Every other picture is enough; without its object, the whole picture shows.
        let every_other = cut(&mut c, 2);
        let mut masked = c.p.clone();
        masked.video_tracks[0].events[0].fx.push(mask(every_other));
        for t in [1.2, 2.44, 3.3] {
            let (gap, size) = wrong(&c, &masked, t);
            assert!(size > 500.0 && gap < 0.05 * size, "every other picture, at {t}: {gap} of {size}");
        }
        crate::cutout::remove(&mut masked, every_other);
        assert!(masked.media[0].cutouts.len() == 1 && masked.video_tracks[0].events[0].fx[0].mask.is_empty());
        assert_eq!(render_at(&masked, &c.rt, s(2.4), Quality::FULL), render_at(&c.p, &c.rt, s(2.4), Quality::FULL));
    }

    #[test]
    fn it_grows_and_turns_with_two_crosses() {
        let mut c = Case::new();
        // A second cross that goes away from the first one, and around it.
        let second = c.p.new_id();
        let mut other = Cross::new(second, [0.1, 0.0], 0);
        let path: Vec<Option<Motion>> = (0..100)
            .map(|i| {
                let m = Ball::motion(f64::from(i));
                let (sin, cos) = (i as f32 * 0.9f32).to_radians().sin_cos();
                let far = 0.1 * (1.0 + i as f32 / 50.0);
                Some(Motion { x: m.x + far * cos, y: m.y + far * sin, ..Motion::IDENTITY })
            })
            .collect();
        other.learn(0, &path[..1], &path);
        c.p.media[0].crosses.push(other);
        let from = Motion { scale: 0.1, ..Motion::IDENTITY };
        c.event(c.square).attach = Some(Attach { second: Some(second), size: true, rotation: true, from, ..Attach::new(c.media, c.cross, from) });
        c.follows(&TIMES, 0.5, "with two crosses");
        // Twice the size and turned by 45° after 50 pictures: 40 pixels wide along its diagonal.
        let f = render_at(&c.p, &c.rt, s(3.0), Quality::FULL);
        let red = f.pixels().iter().map(|p| f64::from(p.r.clamp(0.0, 1.0))).filter(|v| *v > 0.1).sum::<f64>();
        assert!((red - 1600.0).abs() < 60.0, "{red} pixels");
        let row = |y: u32| (0..W).filter(|x| f.get(*x, y).r > 0.5).count();
        let [_, y] = Ball::at(50.0);
        assert!((row(y as u32) as f64 - 56.6).abs() < 3.0, "{}", row(y as u32));
        // Attached to something that is attached to it: they do not go round forever.
        let (ball, square) = (c.ball, c.square);
        let red = c.p.media[1].id;
        let there = c.p.new_id();
        c.p.media[1].crosses.push(Cross::new(there, [0.0, 0.0], 0));
        c.event(ball).attach = Some(Attach::new(red, there, Motion::IDENTITY));
        let e = c.event(square).clone();
        assert!(Scene::new(&c.p, &c.rt).placed(&e, s(2.0)).is_some());
    }

    #[test]
    fn an_effect_and_a_mask_go_with_it_even_out_of_the_picture() {
        let mut c = Case::new();
        let (ball, media, cross) = (c.ball, c.media, c.cross);
        c.p.video_tracks.remove(0);
        // Its own clip, zoomed: the point is in the picture of the clip.
        c.event(ball).pan_crop = Some(PanCrop::new(Envelope::constant(CropRect { center_x: 200.0, center_y: 100.0, width: 240.0, height: 135.0, rotation: 0.0 })));
        let mut flare = PluginRef::new("rveg.fx_lens_flare", values([("center_x", 10.0.into()), ("center_y", 0.0.into())]));
        flare.attach.insert("center".into(), Attach::new(media, cross, Motion::IDENTITY));
        c.event(ball).fx = vec![flare.clone()];
        let e = c.event(ball).clone();
        let info = c.rt.registry.info("rveg.fx_lens_flare").unwrap();
        let place = |c: &Case, space: Space, t: f64| {
            let (v, shows) = Scene::new(&c.p, &c.rt).params(info, &flare, space, s(t), s(t - 1.0)).unwrap();
            let p = Params::new(info.params, &v);
            ([p.float("center_x", s(0.0)) as f64, p.float("center_y", s(0.0)) as f64], shows)
        };
        let [x, y] = Ball::at(25.0);
        let (at, shows) = place(&c, Space::Picture(&e), 2.0);
        assert!((at[0] - 10.0 - (x - 240.0) / 4.8).abs() < 0.01 && (at[1] - (y - 135.0) / 2.7).abs() < 0.01 && shows == 1.0, "{at:?}");
        // The same on its track: in the frame, twice as large, and beyond its edges.
        let (at, _) = place(&c, Space::Frame(Some(0)), 2.0);
        assert!((at[0] - 10.0 - (x - 200.0) / 2.4).abs() < 0.01 && (at[1] - (y - 100.0) / 1.35).abs() < 0.01 && at[0] > 50.0, "{at:?}");
        assert!(render_at(&c.p, &c.rt, s(2.0), Quality { scale: 0.5, ..Quality::FULL }).pixels().iter().all(|p| p.r.is_finite()));
        // A mask around the ball: outside of it, nothing changes.
        let window = Window { attach: Some(Attach::new(media, cross, Motion::IDENTITY)), ..Window::new(WindowKind::Ellipse) };
        let windows = Scene::new(&c.p, &c.rt).windows(std::slice::from_ref(&window), Space::Picture(&e), s(2.0)).unwrap();
        let shape = windows[0].shape_at(s(1.0));
        assert!((f64::from(shape.x) - (x - 240.0) / 270.0).abs() < 1e-4 && shape.width == window.shape_at(s(1.0)).width);
        // Hidden with it.
        c.p.media[0].crosses[0].hidden = vec![(20, 30)];
        let mut hides = flare.clone();
        hides.attach.get_mut("center").unwrap().hides = true;
        let shows = |c: &Case, r: &PluginRef, t: f64| Scene::new(&c.p, &c.rt).params(info, r, Space::Picture(&e), s(t), s(t - 1.0)).unwrap().1;
        assert_eq!((shows(&c, &flare, 2.0), shows(&c, &hides, 2.0), shows(&c, &hides, 1.4)), (1.0, 0.0, 1.0));
    }

    #[test]
    fn it_leaves_a_trail_with_the_motion_blur_of_the_project() {
        let mut c = Case::new();
        c.p.settings.motion_blur = Some(MotionBlur::new(1.0));
        let q = Quality { motion_blur: true, ..Quality::FULL };
        let width = |c: &Case| {
            let f = crate::render_frame(&c.p, &c.rt, 26, q);
            let y = Ball::at(1.0)[1] as u32;
            (0..W).filter(|x| f.get(*x, y).r > 0.08).count()
        };
        // 5.7 pixels per picture at the start.
        let moving = width(&c);
        assert!((24..=28).contains(&moving), "{moving}");
        c.event(c.square).attach = None;
        assert_eq!(width(&c), 20);
    }

    #[test]
    fn the_frames_it_shows_in_are_the_only_ones_computed_again() {
        let mut c = Case::new();
        let prints = |c: &Case| crate::frame_prints(&c.p, &c.rt, Quality::FULL, 0, 1, 110);
        let square = c.square;
        (c.event(square).start, c.event(square).length) = (s(2.0), s(1.0));
        let before = prints(&c);
        let changed = |c: &Case| prints(c).iter().zip(&before).enumerate().filter(|(_, (a, b))| a != b).map(|(i, _)| i).collect::<Vec<_>>();
        let was = c.p.clone();
        // The cross corrected: where the square is.
        c.p.media[0].crosses[0].learn(60, &[Some(Motion::IDENTITY)], &[Some(Motion::IDENTITY)]);
        assert_eq!(changed(&c), (50..75).collect::<Vec<_>>());
        c.p = was;
        // The clip that shows it moved: where it is, and where the square is.
        let ball = c.ball;
        c.event(ball).fx.push(PluginRef::new("rveg.invert", values([])));
        assert_eq!(changed(&c), (25..100).collect::<Vec<_>>());
        c.p.media[0].crosses.push(Cross::new(Id(999), [0.0, 0.0], 0));
        c.event(ball).fx.clear();
        assert!(changed(&c).is_empty());
        // An object cut out counts where a window is around it.
        let object = cut(&mut c, 1);
        assert!(changed(&c).is_empty());
        c.event(ball).fx.push(PluginRef { mask: vec![Window::around(object)], ..PluginRef::new("rveg.mask", values([])) });
        let before = prints(&c);
        let again = c.p.media[0].cutouts[0].outlines[3].clone();
        c.p.media[0].cutouts[0].extend(true, [again]);
        let now = prints(&c);
        assert_eq!((0..110).filter(|i| now[*i] != before[*i]).collect::<Vec<_>>(), (25..100).collect::<Vec<_>>());
    }

    #[test]
    fn a_detail_is_followed_from_a_click_to_the_render() {
        let mut c = Case::new();
        let src = c.rt.video(c.media);
        let e = c.event(c.ball).clone();
        let (first, last) = cross::span(&c.rt, &e, FrameRate::FPS_25).unwrap();
        assert_eq!((first, last), (0, 99));
        // Clicked in picture 40.
        let mut found = Cross { look: Look { radius: 0.05, ..Look::default() }, ..Cross::new(c.cross, [Ball::motion(40.0).x, Ball::motion(40.0).y], 40) };
        let there = found.at(40.0);
        let run = |to: i64| {
            let mut seen = Vec::new();
            assert!(cross::follow(src.as_ref(), found.look, there, 40, to, |i, m| {
                assert_eq!((i - 40).abs(), seen.len() as i64);
                seen.push(m);
                true
            }));
            seen
        };
        let (back, ahead) = (run(first), run(last));
        found.learn(40, &back, &ahead);
        assert_eq!((found.first, found.last(), found.hidden.len()), (0, 99, 0));
        let worst = (0..100).map(|i| (found.at(f64::from(i)), Ball::motion(f64::from(i)))).map(|(a, b)| 270.0 * (a.x - b.x).hypot(a.y - b.y)).fold(0.0f32, f32::max);
        assert!(worst < 0.3, "{worst} px");
        c.p.media[0].crosses[0] = found;
        c.follows(&TIMES, 0.6, "followed");
    }
}
