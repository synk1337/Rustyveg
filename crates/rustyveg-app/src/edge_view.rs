//! The picture at the edge of a clip while it is trimmed: the preview shows the first or the last
//! frame of the clip, or two of them when two change (both sides of a cut that rolls, both ends of a
//! clip that slips or slides), instead of the frame under the playhead, which does not move.
//!
//! The clip is shown whole: without its fades, its entrance and its transition, and in front of what
//! hides it. A clip that opens on a fade would otherwise show black just where its edge matters.

use eframe::egui::{self, Color32, Rect, vec2};
use rveg_core::{Param, Time, tr};
use rveg_engine::attached::Scene;
use rveg_engine::edit::{self, Kind};
use rveg_engine::{Fade, Id, MediaSource, Project, Runtime, VideoEvent};
use rveg_video::blend::BlendMode;
use rveg_video::pancrop::Placing;

use crate::app::State;
use crate::theme;

/// An end of a clip in hand: its first frame, or its last one. Or a marker, by its number.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub struct Held {
    pub id: Id,
    pub first: bool,
}

/// What the preview shows of it.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub struct Side {
    pub held: Held,
    /// Number of the frame of the timeline.
    pub frame: i64,
}

impl Side {
    /// The end `held` in `p`: that of the picture grouped with it, for a sound. `None`: no such clip.
    pub fn of(p: &Project, held: Held) -> Option<Side> {
        let rate = p.settings.frame_rate;
        // A marker being moved: the picture it is on.
        if let Some(m) = p.marker(held.id) {
            let last = rate.frame_at((m.end() - Time(1)).max(m.time));
            return Some(Side { held, frame: if held.first { rate.frame_at(m.time) } else { last } });
        }
        let id = picture_of(p, held.id).unwrap_or(held.id);
        let (start, end, _) = edit::span(p, id)?;
        let last = rate.frame_at(end - Time(1)).max(0);
        // A clip may start between two frames: the first one that shows it.
        let first = rate.frame_at(start) + i64::from(rate.time_of_frame(rate.frame_at(start)) < start);
        Some(Side { held: Held { id, ..held }, frame: if held.first { first.min(last) } else { last } })
    }

    /// What sets the content of the preview apart from the project's own. 0: that is what it shows (the
    /// edge of a sound without a picture).
    pub fn key(&self, p: &Project) -> u64 {
        use std::hash::{Hash, Hasher};
        if edit::video_event(p, self.held.id).is_none() {
            return 0;
        }
        let mut h = std::collections::hash_map::DefaultHasher::new();
        (self, "edge").hash(&mut h);
        h.finish() | 1
    }

    /// The project to show: see [`alone`].
    pub fn project(&self, p: &Project, rt: &Runtime) -> Project {
        alone(p, rt, self.held.id, p.settings.frame_rate.time_of_frame(self.frame))
    }

    /// Over its picture: which end this is, of which clip.
    pub fn caption(&self, ui: &egui::Ui, p: &Project, img: Rect) {
        if let Some(m) = p.marker(self.held.id) {
            let name = crate::markers_ui::name_of(p, m.id);
            let name = if self.held.first { name } else { tr!("Last frame · {name}", name = name) };
            return theme::caption(ui, img, &name, crate::markers_ui::color_of(m.color));
        }
        let name = crate::app::event_name(p, self.held.id);
        let picture = edit::video_event(p, self.held.id).is_some();
        let text = match (picture, self.held.first) {
            (true, true) => tr!("First frame · {name}", name = name),
            (true, false) => tr!("Last frame · {name}", name = name),
            (false, true) => tr!("Start of “{name}”", name = name),
            (false, false) => tr!("End of “{name}”", name = name),
        };
        theme::caption(ui, img, &text, theme::MARK);
    }
}

/// The picture grouped with event `id`, or itself: the one whose edge is seen.
fn picture_of(p: &Project, id: Id) -> Option<Id> {
    edit::with_group(p, id).into_iter().filter(|m| edit::video_event(p, *m).is_some()).min_by_key(|m| *m != id)
}

/// Both ends of `id`.
pub fn both_ends(id: Id) -> Vec<Held> {
    vec![Held { id, first: true }, Held { id, first: false }]
}

/// Both sides of the cut at an edge of `id` (`left`: its start), those there are.
pub fn cut(p: &Project, id: Id, left: bool) -> Vec<Held> {
    let id = picture_of(p, id).unwrap_or(id);
    let other = edit::neighbor(p, id, left).map(|n| Held { id: n, first: !left });
    let own = Held { id, first: left };
    if left { other.into_iter().chain([own]).collect() } else { [own].into_iter().chain(other).collect() }
}

/// The ends in hand now: those of the gesture in the timeline, otherwise the edge chosen by keyboard
/// trimming as long as the playhead has not been taken elsewhere.
pub fn held(st: &State) -> Vec<Side> {
    let p = &st.doc.project;
    let of = |list: &[Held]| list.iter().filter_map(|h| Side::of(p, *h)).collect::<Vec<_>>();
    if !st.edges.is_empty() {
        return of(&st.edges);
    }
    let Some((id, first)) = st.trim_edge else { return Vec::new() };
    let mut sides = of(&[Held { id, first }]);
    let at = p.settings.frame_rate.frame_at(st.cursor);
    sides.retain(|s| s.frame == at || st.trim_from == Some(st.cursor));
    sides
}

/// `p` with event `id` whole at time `at`: without its fades, entrance, exit and transition, on a
/// track that shows, and without the clips above that hide it. The tracks beneath stay, for a clip
/// smaller than the frame. A sound changes nothing.
pub fn alone(p: &Project, rt: &Runtime, id: Id, at: Time) -> Project {
    let mut out = p.clone();
    let Some(loc) = edit::locate(p, id).filter(|l| l.kind == Kind::Video) else { return out };
    let solo = p.video_tracks.iter().any(|t| t.solo);
    for (track, before) in out.video_tracks[..loc.track].iter_mut().zip(&p.video_tracks) {
        let over = before.blend == BlendMode::SourceAlpha && steady(&before.opacity).value_at(at) >= 1.0 && before.matte.is_none() && !rveg_engine::is_matte(p, before.id);
        track.events.retain(|e| !(over && !e.off && e.start <= at && at < e.end() && hides(p, rt, e, at)));
    }
    let track = &mut out.video_tracks[loc.track];
    // The others of its track: they overlap it, or are elsewhere.
    track.events.retain(|e| e.id == id);
    track.muted = false;
    track.solo = solo;
    track.opacity = steady(&track.opacity);
    if let Some(e) = track.events.first_mut() {
        e.off = false;
        (e.fade_in, e.fade_out) = (Fade::default(), Fade::default());
        e.opacity = steady(&e.opacity);
        // The loop stays: it does not hide the clip.
        e.fx.retain(|f| !matches!(f.plugin.as_str(), "rveg.anim_in" | "rveg.anim_out"));
    }
    out
}

/// An opacity that moves, at its highest: it may start from nothing.
fn steady(opacity: &Param) -> Param {
    if opacity.is_animated() { opacity.keys().iter().map(|k| k.value).fold(0.0, f32::max).into() } else { opacity.clone() }
}

/// The effects that may let through what is beneath: keys, masks, shapes, frames turned or animated.
const OPENING: [&str; 4] = ["Keying", "Compositing", "Transform", "Animate"];

/// The generated media that fill their whole frame.
const FULL: [&str; 5] = ["rveg.gen.checker", "rveg.gen.clock", "rveg.gen.landscape", "rveg.gen.plasma", "rveg.gen.solid"];

/// Whether event `e` fills the frame at time `at`: a video over all of it, as far as its framing
/// tells. A photo may be a frame or a logo with holes; a title, an adjustment clip or a blend lets
/// through what is beneath.
fn hides(p: &Project, rt: &Runtime, e: &VideoEvent, at: Time) -> bool {
    let source = rt.shown(e);
    let full = p.media_item(e.media).is_some_and(|m| match &m.source {
        MediaSource::File { .. } => !source.is_still(),
        MediaSource::VideoGenerator { generator, .. } => FULL.contains(&generator.plugin.as_str()),
        MediaSource::Timeline => true,
        MediaSource::AudioGenerator { .. } => false,
    });
    if !full || e.blend != BlendMode::SourceAlpha || e.opacity.value_at(at - e.start) < 1.0 {
        return false;
    }
    if e.fx.iter().filter(|f| f.enabled).any(|f| rt.registry.info(&f.plugin).is_some_and(|i| OPENING.contains(&i.category))) {
        return false;
    }
    let (src, frame) = (source.size(), (p.settings.width, p.settings.height));
    let framed = e.pan_crop.as_ref().and_then(|_| Scene::new(p, rt).framed(e, at));
    framed.is_none_or(|(rect, fit)| Placing::new(&rect, fit, f64::from(frame.0), f64::from(frame.1)).covers(src))
}

/// The places of `n` pictures of `w` × `h` side by side in `area`.
pub fn places(area: Rect, n: usize, (w, h): (f32, f32)) -> Vec<Rect> {
    const GAP: f32 = 6.0;
    let width = (area.width() - GAP * (n.max(1) - 1) as f32) / n.max(1) as f32;
    let k = (width / w).min(area.height() / h);
    (0..n)
        .map(|i| {
            let slot = Rect::from_min_size(area.min + vec2(i as f32 * (width + GAP), 0.0), vec2(width, area.height()));
            // Two pictures touch in the middle: the cut is there.
            let x = match (n, i) {
                (2, 0) => slot.right() - w * k,
                (2, 1) => slot.left(),
                _ => slot.center().x - w * k / 2.0,
            };
            Rect::from_min_size(egui::pos2(x, slot.center().y - h * k / 2.0), vec2(w * k, h * k))
        })
        .collect()
}

/// One picture of the preview.
pub fn paint(painter: &egui::Painter, texture: Option<&crate::direct::Shown>, img: Rect) {
    if let Some(t) = texture {
        painter.image(t.id(), img, Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)), Color32::WHITE);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rveg_core::{Curve, PluginRef};
    use rveg_engine::{Quality, render_frame};
    use rveg_video::Rgba;

    fn s(x: f64) -> Time {
        Time::from_seconds(x)
    }

    fn color(p: &mut Project, [r, g, b]: [f32; 3]) -> Id {
        let params = [("color".to_owned(), rveg_core::ParamValue::Color([r, g, b, 1.0]))].into_iter().collect();
        p.add_media("color", MediaSource::VideoGenerator { generator: PluginRef::new("rveg.gen.solid", params), width: 64, height: 36 })
    }

    /// Red then blue, half a second over one another, under a clip whose file is missing (a picture
    /// over the whole frame). Returns both, and that clip.
    fn project() -> (Project, Id, Id, Id) {
        let mut p = Project::new(Default::default());
        (p.settings.width, p.settings.height) = (64, 36);
        let (red, blue) = (color(&mut p, [1.0, 0.0, 0.0]), color(&mut p, [0.0, 0.0, 1.0]));
        let file = p.add_media("file", MediaSource::File { path: "missing.mp4".into() });
        let [over, a, b] = [0; 3].map(|_| p.new_id());
        p.add_video_track("Over").add(VideoEvent::new(over, file, s(0.0), s(8.0)));
        let first = VideoEvent::new(a, red, s(1.0), s(2.0)).with_fades(Fade::new(s(0.5), Curve::Linear), Fade::default());
        p.add_video_track("Clips").add(first).add(VideoEvent::new(b, blue, s(2.5), s(2.0)));
        (p, a, b, over)
    }

    fn shown(p: &Project, id: Id, first: bool) -> (i64, Rgba) {
        let rt = Runtime::for_project(p);
        let side = Side::of(p, Held { id, first }).expect("a clip");
        (side.frame, render_frame(&side.project(p, &rt), &rt, side.frame, Quality::FULL).get(32, 18))
    }

    #[test]
    fn an_edge_shows_its_clip_whole_and_uncovered() {
        let (mut p, a, b, _) = project();
        let rate = p.settings.frame_rate;
        let (red, blue) = (Rgba::rgb(1.0, 0.0, 0.0), Rgba::rgb(0.0, 0.0, 1.0));
        // Neither the fade-in, nor the crossfade between the two, nor the clip above.
        assert_eq!(shown(&p, a, true), (rate.frame_at(s(1.0)), red));
        assert_eq!(shown(&p, a, false), (rate.frame_at(s(3.0)) - 1, red));
        assert_eq!(shown(&p, b, true), (rate.frame_at(s(2.5)), blue));
        // Nor a silenced track.
        p.video_tracks[1].muted = true;
        assert_eq!(shown(&p, b, false), (rate.frame_at(s(4.5)) - 1, blue));
    }

    #[test]
    fn what_lets_through_the_clip_stays_above_it() {
        let (mut p, a, _, over) = project();
        let rt = Runtime::for_project(&p);
        let above = |p: &Project| alone(p, &rt, a, s(1.0)).video_tracks[0].events.len();
        assert_eq!(above(&p), 0, "it hides the clip");
        let set = |p: &mut Project, f: &dyn Fn(&mut VideoEvent)| f(edit::video_event_mut(p, over).expect("the clip above"));
        set(&mut p, &|e| e.fx.push(PluginRef::new("rveg.gaussian_blur", Default::default())));
        assert_eq!(above(&p), 0, "blurred, it still does");
        set(&mut p, &|e| e.fx.push(PluginRef::new("rveg.chroma_key", Default::default())));
        assert_eq!(above(&p), 1, "keyed out");
        set(&mut p, &|e| {
            e.fx.clear();
            e.opacity = 0.5.into();
        });
        assert_eq!(above(&p), 1, "see-through");
    }

    #[test]
    fn both_sides_of_a_cut() {
        let (mut p, a, b, over) = project();
        edit::trim_end(&mut p, a, s(2.5), Time(1));
        let expected = vec![Held { id: a, first: false }, Held { id: b, first: true }];
        assert_eq!((cut(&p, a, false), cut(&p, b, true)), (expected.clone(), expected));
        // The outer edges have no other side.
        assert_eq!(cut(&p, a, true), [Held { id: a, first: true }]);
        assert_eq!(cut(&p, over, false), [Held { id: over, first: false }]);
        // They are next to each other, the project's own shape, and stay in the area.
        let area = Rect::from_min_size(egui::pos2(10.0, 20.0), vec2(606.0, 300.0));
        let [l, r]: [Rect; 2] = places(area, 2, (64.0, 36.0)).try_into().expect("two");
        assert!(area.contains_rect(l) && area.contains_rect(r) && (r.left() - l.right() - 6.0).abs() < 0.01 && (l.width() / l.height() - 64.0 / 36.0).abs() < 0.01);
        assert_eq!(places(area, 1, (64.0, 36.0))[0].center(), area.center());
    }
}
