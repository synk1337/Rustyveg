//! The cameras of a clip side by side, in place of the preview: a click on one of them, or its
//! number, cuts to it, while it plays too ([`rveg_engine::cameras`]).
//!
//! The wall has a preview of its own, of a project made for it: the cameras on the time of their
//! timeline. Cutting from one to another changes nothing there, so that playback goes on without a
//! jump.

use std::collections::HashSet;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::sync::Arc;

use eframe::egui::{self, Align2, Color32, CornerRadius, CursorIcon, Rect, Sense, Stroke, StrokeKind, pos2, vec2};
use rveg_core::i18n::n_;
use rveg_core::tr;
use rveg_engine::cameras::{self, Camera};
use rveg_engine::{Id, Project, Quality, Runtime, VideoEvent, edit};

use crate::app::State;
use crate::preview::{Preview, Use};
use crate::timeline::snap_to_frame;
use crate::{gpu, keys, theme};

/// What is asked of the wall.
#[derive(Default)]
pub struct Cameras {
    /// Shown whenever there is a clip with several cameras under the cursor.
    pub on: bool,
    /// With the picture of the project beside it.
    pub result: bool,
}

/// The color of each camera, on the wall and on the clips.
const COLORS: [Color32; 8] = [
    Color32::from_rgb(98, 156, 255),
    Color32::from_rgb(255, 160, 80),
    Color32::from_rgb(110, 212, 146),
    Color32::from_rgb(238, 118, 184),
    Color32::from_rgb(238, 206, 84),
    Color32::from_rgb(174, 138, 255),
    Color32::from_rgb(92, 206, 220),
    Color32::from_rgb(240, 116, 100),
];

pub fn color(index: usize) -> Color32 {
    COLORS[index % COLORS.len()]
}

/// The camera clip `e` shows: its number, from 0, and its name.
pub fn shown<'a>(rt: &'a Runtime, e: &VideoEvent) -> Option<(usize, &'a str)> {
    let chosen = e.camera?;
    rt.cameras(e.media).iter().enumerate().find(|(_, c)| c.track == chosen).map(|(k, c)| (k, c.name.as_str()))
}

/// A camera as it is written in the menus: its number, its name.
fn title(k: usize, c: &Camera) -> String {
    format!("{}   {}", k + 1, c.name)
}

/// Whether a clip of the timeline has several cameras.
pub fn any(p: &Project, rt: &Runtime) -> bool {
    !p.timelines.is_empty() && p.video_tracks.iter().flat_map(|t| &t.events).any(|e| rt.cameras(e.media).len() > 1)
}

/// The clip with several cameras under the cursor.
fn under(st: &State) -> Option<&VideoEvent> {
    let rate = st.doc.project.settings.frame_rate;
    let first: HashSet<Id> = st.selection.iter().copied().collect();
    cameras::clip_at(&st.doc.project, &st.rt, snap_to_frame(st.cursor, rate), &first)
}

/// Shows the wall, or puts it away.
pub fn toggle(st: &mut State) {
    st.cameras.on ^= true;
    if st.cameras.on {
        st.source.shown = false;
        if under(st).is_none() {
            st.status = if any(&st.doc.project, &st.rt) {
                tr!("The cameras show as soon as the cursor is on a clip that has several").into()
            } else {
                tr!("No clip with several cameras here: select them in the project's media, then “{menu}” in their menu", menu = tr!("Create a multicam timeline"))
            };
        }
    }
}

/// Clip `id` shows `camera` from the cursor on, or all along (`whole`).
pub fn choose(st: &mut State, id: Id, camera: Option<Id>, whole: bool) {
    let Some(e) = edit::video_event(&st.doc.project, id) else { return };
    let all = st.rt.cameras(e.media);
    st.status = match camera.and_then(|c| all.iter().position(|x| x.track == c)) {
        Some(k) => tr!("Camera {n}: {name}", n = k + 1, name = all[k].name),
        None => tr!("The timeline as it is").into(),
    };
    if e.camera == camera {
        return;
    }
    let t = snap_to_frame(st.cursor, st.doc.project.settings.frame_rate);
    let mut now = None;
    st.doc.edit(n_("Change of camera"), |p| now = if whole { cameras::show(p, &[id], camera).pop() } else { cameras::cut_to(p, id, camera, t) });
    // What was selected goes on with the piece that shows it.
    if let Some(now) = now.filter(|_| st.selection.contains(&id)) {
        st.selection = edit::with_group(&st.doc.project, now);
    }
}

/// The key of camera `n` (from 1). `false`: the wall is not there, the key does what it usually does.
pub fn key(st: &mut State, n: usize) -> bool {
    let Some(e) = under(st).filter(|_| st.cameras.on && !st.source.shown) else { return false };
    let (id, camera) = (e.id, st.rt.cameras(e.media).get(n - 1).map(|c| c.track));
    match camera {
        Some(camera) => choose(st, id, Some(camera), false),
        None => st.status = tr!("No camera {n}", n = n),
    }
    true
}

/// In the menu of clip `id`: which camera it shows; `targets`: the clips it is about. `true`: done.
pub fn clip_menu(ui: &mut egui::Ui, st: &mut State, id: Id, targets: &[Id]) -> bool {
    let Some(e) = edit::video_event(&st.doc.project, id) else { return false };
    let (media, now, all) = (e.media, e.camera, st.rt.cameras(e.media).to_vec());
    if all.len() < 2 {
        return false;
    }
    let of = |id: &Id| edit::video_event(&st.doc.project, *id).is_some_and(|e| e.media == media);
    let ids: Vec<Id> = if targets.contains(&id) { targets.iter().copied().filter(of).collect() } else { vec![id] };
    let mut chosen = None;
    let mut done = false;
    ui.menu_button(tr!("Camera"), |ui| {
        for (k, c) in all.iter().enumerate() {
            if ui.radio(now == Some(c.track), title(k, c)).clicked() {
                chosen = Some(Some(c.track));
            }
        }
        ui.separator();
        if ui.radio(now.is_none(), tr!("The timeline as it is")).clicked() {
            chosen = Some(None);
        }
        ui.separator();
        let mut on = st.cameras.on;
        if ui.checkbox(&mut on, theme::entry(&format!("{}\t{}", tr!("See them side by side"), keys::key_of(keys::Cmd::Cameras)))).clicked() {
            toggle(st);
            done = true;
        }
    });
    if let Some(camera) = chosen {
        let mut now = Vec::new();
        st.doc.edit(n_("Change of camera"), |p| now = cameras::show(p, &ids, camera));
        if !now.is_empty() {
            st.selection = now.iter().flat_map(|id| edit::with_group(&st.doc.project, *id)).collect();
        }
        done = true;
    }
    done
}

/// What the wall shows.
struct Now {
    clip: Id,
    camera: Option<Id>,
    media: Id,
    cameras: Vec<Camera>,
    /// How its cells are placed in its picture, and their size.
    columns: usize,
    cell: (u32, u32),
    /// The frame of their timeline.
    frame: i64,
}

#[derive(Default)]
pub struct Wall {
    preview: Option<Preview>,
    now: Option<Now>,
    /// How wide a camera is on screen, in its pixels.
    wide: f32,
}

/// Widths the cameras are rendered at.
const WIDTHS: [u32; 6] = [240, 320, 480, 640, 960, 1280];

impl Wall {
    pub fn is_on(&self) -> bool {
        self.now.is_some()
    }

    /// The preview of the cameras, for the automated checks.
    pub fn preview(&self) -> Option<&Preview> {
        self.preview.as_ref().filter(|_| self.is_on())
    }

    pub fn invalidate(&mut self) {
        self.preview.iter_mut().for_each(Preview::invalidate);
    }

    /// Nothing to show.
    pub fn rest(&mut self) {
        self.now = None;
        self.preview.iter_mut().for_each(Preview::clear);
    }

    /// Renders the cameras of the clip under the cursor at `frames` of the project, the first one being
    /// that of the cursor. Returns those that the preview itself has to show.
    pub fn follow(&mut self, ctx: &egui::Context, gpu: &gpu::Shared, st: &State, frames: &[i64], used: Use, scale: f32) -> Vec<i64> {
        let p = &st.doc.project;
        let rate = p.settings.frame_rate;
        let first: HashSet<Id> = st.selection.iter().copied().collect();
        let at = |f: i64| cameras::clip_at(p, &st.rt, rate.time_of_frame(f), &first);
        let Some(e) = frames.first().and_then(|f| at(*f)) else {
            self.now = None;
            // What comes next, if it is not on screen yet.
            let coming = frames.iter().find_map(|f| at(*f).map(|e| e.media));
            match coming {
                Some(media) => self.render(ctx, gpu, st, media, &frames[1..], &at, used, scale),
                None => self.preview.iter_mut().for_each(Preview::clear),
            }
            return frames.to_vec();
        };
        let (cameras, media) = (st.rt.cameras(e.media).to_vec(), e.media);
        self.render(ctx, gpu, st, media, frames, &at, used, scale);
        let (columns, cell) = self.layout(st, media, cameras.len(), scale);
        self.now = Some(Now { clip: e.id, camera: e.camera, media, cameras, columns, cell, frame: cameras::frame_at(&st.rt, e, rate.time_of_frame(frames[0])) });
        if used == Use::Still || st.cameras.result {
            return frames.to_vec();
        }
        frames.iter().copied().filter(|f| at(*f).is_none()).collect()
    }

    /// The columns of the wall's picture, and the size of a cell.
    fn layout(&self, st: &State, media: Id, count: usize, scale: f32) -> (usize, (u32, u32)) {
        let columns = (count as f64).sqrt().ceil() as usize;
        let (w, h, _) = st.rt.video_format(media).unwrap_or((1920, 1080, st.doc.project.settings.frame_rate));
        let wanted = if self.wide > 0.0 { self.wide } else { 480.0 } * scale;
        let most = w.min(if count > 9 { 640 } else { 1280 });
        let width = WIDTHS.into_iter().find(|x| *x as f32 >= wanted * 0.97).unwrap_or(WIDTHS[WIDTHS.len() - 1]).min(most.max(16));
        (columns.max(1), (width, ((u64::from(width) * u64::from(h) / u64::from(w.max(1))) as u32).max(2)))
    }

    #[allow(clippy::too_many_arguments)]
    fn render<'a>(&mut self, ctx: &egui::Context, gpu: &gpu::Shared, st: &'a State, media: Id, frames: &[i64], at: &dyn Fn(i64) -> Option<&'a VideoEvent>, used: Use, scale: f32) {
        let Some(nested) = st.rt.nested(media) else { return };
        let (columns, cell) = self.layout(st, media, nested.cameras().len(), scale);
        let mut key = DefaultHasher::new();
        (Arc::as_ptr(nested) as usize, media, columns, cell, st.doc.project.settings.hdr.is_some()).hash(&mut key);
        let preview = self.preview.get_or_insert_with(|| Preview::beside(ctx, gpu.clone(), 3).of_copies());
        let (p, rt) = (&st.doc.project, &st.rt);
        preview.set_content(key.finish(), Quality::preview(1.0), false, || (Arc::new(cameras::wall(p, rt, media, cell, columns).unwrap_or_default()), rt.clone()));
        let rate = p.settings.frame_rate;
        let mut wanted: Vec<i64> = Vec::new();
        for f in frames {
            if let Some(e) = at(*f).filter(|e| e.media == media) {
                let k = cameras::frame_at(rt, e, rate.time_of_frame(*f));
                if !wanted.contains(&k) {
                    wanted.push(k);
                }
            }
        }
        preview.request(ctx, &wanted, used);
    }

    /// The cameras in `area`; `result`: the picture of the project, to show beside them.
    pub fn show(&mut self, ui: &mut egui::Ui, st: &mut State, area: Rect, result: Option<egui::TextureId>) {
        let ctx = ui.ctx().clone();
        let Some(now) = &self.now else { return };
        let s = &st.doc.project.settings;
        let shape = |w: u32, h: u32| w as f32 / h.max(1) as f32;
        let (count, cell) = (now.cameras.len(), shape(now.cell.0, now.cell.1));
        let area = if st.cameras.result {
            let (out, cells) = shared(area, shape(s.width, s.height), count, cell);
            let img = fitted(out.shrink(GAP), shape(s.width, s.height));
            if let Some(tex) = result {
                ui.painter().image(tex, img, Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), Color32::WHITE);
            }
            theme::badge(ui.painter(), img.left_top() + vec2(8.0, 8.0), Align2::LEFT_TOP, tr!("Result"), theme::BRIGHT);
            cells
        } else {
            area
        };
        let cells = places(area, count, cell);
        self.wide = cells.first().map_or(0.0, |r| r.width() * ctx.pixels_per_point());
        let picture = self.preview.as_mut().and_then(|p| p.texture(&ctx, now.frame)).map(|t| t.id());
        let rows = count.div_ceil(now.columns);
        let held = ctx.input(|i| i.modifiers.alt);
        let mut act: Option<(Option<Id>, bool)> = None;
        let mut open = None;
        for (k, (camera, r)) in now.cameras.iter().zip(&cells).enumerate() {
            let resp = ui.interact(*r, egui::Id::unique(("camera", k)), Sense::click());
            let painter = ui.painter_at(*r);
            painter.rect_filled(*r, CornerRadius::ZERO, Color32::BLACK);
            if let Some(tex) = picture {
                // Half a pixel inside: nothing of the one beside it.
                let (w, h) = ((now.cell.0 * now.columns as u32) as f32, (now.cell.1 * rows as u32) as f32);
                let (x, y) = ((k % now.columns) as f32 * now.cell.0 as f32, (k / now.columns) as f32 * now.cell.1 as f32);
                let uv = Rect::from_min_max(pos2((x + 0.5) / w, (y + 0.5) / h), pos2((x + now.cell.0 as f32 - 0.5) / w, (y + now.cell.1 as f32 - 0.5) / h));
                painter.image(tex, *r, uv, Color32::WHITE);
            }
            if !cameras::films(&st.rt, now.media, camera.track, now.frame) {
                painter.text(r.center(), Align2::CENTER_CENTER, tr!("Not filming at this moment"), theme::font(theme::SMALL), theme::FAINT);
            }
            let on = now.camera == Some(camera.track);
            let stroke = match (on, resp.hovered()) {
                (true, _) => Stroke::new(3.0, color(k)),
                (_, true) => Stroke::new(2.0, theme::faded(color(k), 0.7)),
                _ => Stroke::new(1.0, theme::EDGE),
            };
            painter.rect_stroke(*r, CornerRadius::ZERO, stroke, StrokeKind::Inside);
            label(&painter, *r, k, &camera.name, on);
            // At once: the cut is where one pressed.
            if resp.contains_pointer() && resp.is_pointer_button_down_on() && ctx.input(|i| i.pointer.primary_pressed()) {
                act = Some((Some(camera.track), held));
            }
            let resp = resp.on_hover_cursor(CursorIcon::PointingHand);
            resp.context_menu(|ui| {
                if ui.button(tr!("Cut to this camera")).clicked() {
                    act = Some((Some(camera.track), false));
                    ui.close();
                }
                if ui.add(egui::Button::new(tr!("Show it on the whole piece")).shortcut_text(tr!("Alt+click"))).clicked() {
                    act = Some((Some(camera.track), true));
                    ui.close();
                }
                if ui.add_enabled(now.camera.is_some(), egui::Button::new(tr!("The timeline as it is"))).on_hover_text(tr!("All its tracks at once, from here on")).clicked() {
                    act = Some((None, false));
                    ui.close();
                }
                ui.separator();
                ui.checkbox(&mut st.cameras.result, tr!("The result beside them"));
                if ui.button(tr!("Open their timeline")).clicked() {
                    open = Some(now.media);
                    ui.close();
                }
            });
            if !st.playing {
                resp.on_hover_text(tr!("Click: cut to this camera at the cursor, while it plays too.\nAlt+click: the whole piece shows it.\nRight-click: more."));
            }
        }
        if let Some((camera, whole)) = act {
            choose(st, now.clip, camera, whole);
        }
        if let Some(media) = open {
            crate::timelines_ui::open(st, media);
        }
    }
}

/// Room between the cameras.
const GAP: f32 = 4.0;

/// The largest rectangle of this shape in the middle of `area`.
fn fitted(area: Rect, shape: f32) -> Rect {
    let w = area.width().min(area.height() * shape);
    Rect::from_center_size(area.center(), vec2(w, w / shape))
}

/// `area` between the result, of the shape `out`, and `count` cameras of the shape `cell`: the result
/// above or on the left, so that all of them are as large as possible.
fn shared(area: Rect, out: f32, count: usize, cell: f32) -> (Rect, Rect) {
    let ways = (6..=15).flat_map(|k| {
        let part = k as f32 * 0.05;
        [area.split_top_bottom_at_fraction(part), area.split_left_right_at_fraction(part)]
    });
    let size = |(a, b): &(Rect, Rect)| fitted(a.shrink(GAP), out).width() * places(*b, count, cell).first().map_or(0.0, Rect::width);
    ways.max_by(|a, b| size(a).total_cmp(&size(b))).unwrap_or((area, area))
}

/// Where `count` pictures of this shape go in `area`, as large as they can be.
fn places(area: Rect, count: usize, shape: f32) -> Vec<Rect> {
    let width = |columns: usize| {
        let rows = count.div_ceil(columns);
        let (w, h) = ((area.width() - GAP * (columns + 1) as f32) / columns as f32, (area.height() - GAP * (rows + 1) as f32) / rows as f32);
        w.min(h * shape).max(8.0)
    };
    let columns = (1..=count.max(1)).max_by(|a, b| width(*a).total_cmp(&width(*b)).then(b.cmp(a))).unwrap_or(1);
    let (w, rows) = (width(columns), count.div_ceil(columns));
    let step = vec2(w + GAP, w / shape + GAP);
    let top = area.center().y - (rows as f32 * step.y - GAP) / 2.0;
    let cell = |k: usize| {
        // The last row, in the middle.
        let on_it = if k / columns + 1 == rows { count - (rows - 1) * columns } else { columns };
        let left = area.center().x - (on_it as f32 * step.x - GAP) / 2.0;
        Rect::from_min_size(pos2(left + (k % columns) as f32 * step.x, top + (k / columns) as f32 * step.y), vec2(w, w / shape))
    };
    (0..count).map(cell).collect()
}

/// The number of a camera, on its color, at `at` (its left edge, its middle). Returns its right edge.
pub fn number(painter: &egui::Painter, at: egui::Pos2, k: usize, size: f32) -> f32 {
    let text = painter.layout_no_wrap((k + 1).to_string(), theme::bold(size * 0.72), theme::FIELD);
    let r = Rect::from_min_size(pos2(at.x, at.y - size / 2.0), vec2(size.max(text.size().x + 6.0), size));
    painter.rect_filled(r, CornerRadius::same(2), color(k));
    painter.galley(r.center() - text.size() / 2.0, text, theme::FIELD);
    r.right()
}

/// The number and the name of a camera, at the bottom of its picture.
fn label(painter: &egui::Painter, r: Rect, k: usize, name: &str, on: bool) {
    let size = if r.width() < 160.0 { 15.0 } else { 19.0 };
    let name = theme::cut(painter, name, theme::font(if r.width() < 160.0 { theme::TINY } else { theme::SMALL }), if on { theme::BRIGHT } else { theme::TEXT }, r.width() - size - 34.0);
    let back = Rect::from_min_size(pos2(r.left() + 6.0, r.bottom() - size - 12.0), vec2(size.max(18.0) + name.size().x + 18.0, size + 6.0));
    painter.rect_filled(back, CornerRadius::same(3), Color32::from_black_alpha(190));
    let after = number(painter, pos2(back.left() + 3.0, back.center().y), k, size);
    painter.galley(pos2(after + 7.0, back.center().y - name.size().y / 2.0), name, theme::BRIGHT);
}

#[cfg(test)]
mod tests {
    use super::*;
    use rveg_core::{PluginRef, Time};
    use rveg_engine::pieces::{self, Piece};
    use rveg_engine::{Document, MediaSource, ProjectSettings};

    fn s(x: f64) -> Time {
        Time::from_seconds(x)
    }

    /// Three cameras of ten seconds on three tracks, the second one starting a second later.
    fn filmed() -> (State, Vec<Id>) {
        let mut p = Project::new(ProjectSettings::default());
        let source = MediaSource::VideoGenerator { generator: PluginRef::new("rveg.gen.plasma", Default::default()), width: 320, height: 180 };
        let media = ["Wide", "Close", "Side"].map(|name| p.add_media(name, source.clone()));
        let mut st = State::new(Document::new(p));
        st.sync_runtime();
        let rt = st.rt.clone();
        let mut clips = Vec::new();
        st.doc.edit("Clips", |p| {
            for _ in 0..3 {
                p.add_video_track("");
            }
            clips = media.iter().enumerate().flat_map(|(k, m)| pieces::place(p, &rt, &Piece::whole(*m), s(if k == 1 { 6.0 } else { 5.0 }), k, 0)).collect();
            p.video_tracks.iter_mut().flat_map(|t| &mut t.events).for_each(|e| e.length = s(10.0));
        });
        (st, clips)
    }

    fn cuts(st: &State) -> Vec<(f32, usize)> {
        let mut all: Vec<_> = st.doc.project.video_tracks.iter().flat_map(|t| &t.events).filter_map(|e| Some((e.start.seconds() as f32, shown(&st.rt, e)?.0 + 1))).collect();
        all.sort_by(|a, b| a.0.total_cmp(&b.0));
        all
    }

    #[test]
    fn a_key_cuts_to_a_camera() {
        let (mut st, clips) = filmed();
        toggle(&mut st);
        assert!(st.cameras.on && !any(&st.doc.project, &st.rt) && st.status.contains("Create a multicam timeline"));
        assert!(!key(&mut st, 2), "the markers keep their keys");
        toggle(&mut st);

        crate::align_ui::gather(&mut st, &clips);
        assert!(st.cameras.on && any(&st.doc.project, &st.rt));
        assert_eq!((st.cursor, cuts(&st), st.selection.len()), (s(5.0), vec![(5.0, 1)], 1));
        assert_eq!(st.doc.history.undo_label(), Some("Multicam clip"));
        let steps = |st: &State| st.doc.history.undo_label().map(str::to_owned);

        // The same one: nothing. Another one: from the cursor on, which the selection follows.
        assert!(key(&mut st, 1) && steps(&st).as_deref() == Some("Multicam clip") && st.status == "Camera 1: Wide");
        st.set_cursor(s(8.0));
        assert!(key(&mut st, 2) && st.status == "Camera 2: Close");
        st.sync_runtime();
        assert_eq!(cuts(&st), [(5.0, 1), (8.0, 2)]);
        assert_eq!(edit::video_event(&st.doc.project, st.selection[0]).map(|e| e.start), Some(s(8.0)));
        st.set_cursor(s(11.0));
        assert!(key(&mut st, 3));
        assert_eq!((key(&mut st, 7), st.status.as_str()), (true, "No camera 7"));
        assert_eq!(cuts(&st), [(5.0, 1), (8.0, 2), (11.0, 3)]);

        // The whole piece; it joins the one before when they show the same.
        let last = under(&st).map(|e| e.id).unwrap();
        let second = st.rt.cameras(edit::video_event(&st.doc.project, last).unwrap().media)[1].track;
        choose(&mut st, last, Some(second), true);
        assert_eq!(cuts(&st), [(5.0, 1), (8.0, 2)]);
        while st.doc.undo().is_some_and(|label| label != "Multicam clip") {}
        assert_eq!(cuts(&st), []);

        // Put away, or outside of the clip, the keys go to the markers.
        st.doc.redo();
        st.sync_runtime();
        st.set_cursor(s(2.0));
        assert!(!key(&mut st, 2));
        st.set_cursor(s(6.0));
        toggle(&mut st);
        assert!(!key(&mut st, 2));
    }

    #[test]
    fn the_cameras_are_as_large_as_they_can_be() {
        let area = Rect::from_min_size(pos2(10.0, 20.0), vec2(800.0, 450.0));
        for count in 1..=16 {
            let all = places(area, count, 16.0 / 9.0);
            assert_eq!(all.len(), count);
            for (i, a) in all.iter().enumerate() {
                assert!(area.contains_rect(*a) && (a.width() / a.height() - 16.0 / 9.0).abs() < 1e-3, "{count}: {a:?}");
                assert!(all[i + 1..].iter().all(|b| !a.shrink(0.1).intersects(*b)), "{count}");
            }
        }
        let columns = |w: f32, h: f32, count: usize| {
            let all = places(Rect::from_min_size(pos2(0.0, 0.0), vec2(w, h)), count, 16.0 / 9.0);
            all.iter().filter(|r| r.top() == all[0].top()).count()
        };
        assert_eq!((columns(800.0, 450.0, 4), columns(800.0, 200.0, 3), columns(300.0, 800.0, 3), columns(800.0, 450.0, 3)), (2, 3, 1, 2));
        // With the result: above them where there is room, never over them.
        for (w, h) in [(780.0, 480.0), (400.0, 700.0), (1200.0, 300.0), (60.0, 40.0)] {
            let area = Rect::from_min_size(pos2(0.0, 0.0), vec2(w, h));
            let (out, cells) = shared(area, 16.0 / 9.0, 3, 16.0 / 9.0);
            assert!(!out.shrink(0.1).intersects(cells) && area.contains_rect(out) && area.contains_rect(cells));
        }
        // The one left alone on the last row is in the middle.
        let three = places(area, 3, 16.0 / 9.0);
        assert!((three[2].center().x - area.center().x).abs() < 0.01);
    }
}
