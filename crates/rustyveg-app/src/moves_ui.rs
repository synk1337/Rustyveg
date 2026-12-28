//! Camera moves ([`rveg_engine::moves`]) in the interface: the tiles of the Pan/Crop panel, where
//! each move plays on the clip's own picture, and the clips' menu. The user's own moves
//! ([`crate::own_moves_ui`]) are given and shown the same way.

use std::collections::HashMap;

use eframe::egui::{self, Color32, Pos2, Rect, Sense, Stroke, pos2, vec2};
use rveg_core::i18n::{n_, tr, trc};
use rveg_core::{Time, tr, trn};
use rveg_engine::moves::{self, CAMERA_MOVES, CameraMove, MoveOptions};
use rveg_engine::{Id, Project, Runtime, VideoEvent, edit, own_moves};
use rveg_video::{CropRect, Fit, PanCrop, Placing};

use crate::app::State;
use crate::own_moves_ui::Named;
use crate::theme;

/// A camera move: a ready-made one, or one of the user's.
#[derive(Clone)]
pub enum Move {
    Ready(&'static CameraMove),
    Own(Named),
}

impl Move {
    pub fn name(&self) -> &str {
        match self {
            Move::Ready(mv) => tr(mv.name),
            Move::Own(own) => &own.name,
        }
    }

    fn about(&self) -> String {
        match self {
            Move::Ready(mv) => tr(mv.about).to_owned(),
            Move::Own(own) => format!("{}\n{}", own.name, trn!("{n} keyframe. Right-click to delete it.", "{n} keyframes. Right-click to delete it.", own.mv.keys())),
        }
    }

    fn is(&self, other: &Move) -> bool {
        match (self, other) {
            (Move::Ready(a), Move::Ready(b)) => a.id == b.id,
            (Move::Own(a), Move::Own(b)) => a == b,
            _ => false,
        }
    }
}

/// The move given to a clip.
struct Given {
    mv: Move,
    /// The Pan/Crop it gave.
    made: PanCrop,
    /// The one the clip had before.
    before: Option<PanCrop>,
    /// The motion blur it takes back once the option is on again.
    blur: Option<f32>,
}

/// What the panel remembers of the moves given here: the options, and for each clip which move it
/// got, the Pan/Crop it gave (once its keyframes are changed by hand, it no longer counts) and the
/// one the clip had before.
#[derive(Default)]
pub struct Moves {
    pub options: MoveOptions,
    applied: HashMap<Id, Given>,
}

impl Moves {
    /// The move a clip has, if it still is as it was made (trimming the clip does not count).
    pub fn of(&self, e: &VideoEvent) -> Option<Move> {
        let given = self.applied.get(&e.id)?;
        let (now, made) = (e.pan_crop.as_ref()?.frame.keys(), given.made.frame.keys());
        let shift = now[0].time - made[0].time;
        let same = now.len() == made.len() && now.iter().zip(made).all(|(a, b)| a.time - b.time == shift && a.value == b.value && a.curve == b.curve && a.glide == b.glide);
        same.then(|| given.mv.clone())
    }

    /// The clip has the move of the user's just made of its own Pan/Crop.
    pub fn saved_as(&mut self, e: &VideoEvent, own: Named) {
        let Some(made) = e.pan_crop.clone() else { return };
        self.options.strength = 1.0;
        self.applied.insert(e.id, Given { mv: Move::Own(own), made, before: None, blur: None });
    }

    /// The Pan/Crop a clip had before its move, with the options (flips, bars, subject) it has now.
    fn before(&self, p: &Project, rt: &Runtime, e: &VideoEvent) -> Option<PanCrop> {
        if self.of(e).is_none() {
            return e.pan_crop.clone();
        }
        let first = self.applied.get(&e.id).and_then(|g| g.before.clone());
        let frame = first.or_else(|| moves::default_frame(p, rt, e.id))?.frame;
        e.pan_crop.clone().map(|now| PanCrop { frame, ..now })
    }

    /// The motion blur chosen for a clip, which its next move `mv` keeps; `None`: that of the move.
    /// `given`: the move it has; `set`: its blur now.
    fn blur_of(&self, given: Option<&Given>, mv: &Move, set: f32) -> Option<f32> {
        // One of the user's own moves comes with its blur.
        let goes_on = match (given, mv) {
            (Some(g), _) if g.mv.is(mv) => true,
            (_, Move::Own(_)) | (Some(Given { mv: Move::Own(_), .. }), _) => false,
            _ => true,
        };
        let aside = given.and_then(|g| g.blur);
        // Brought down to nothing by hand, it stays there.
        let none = given.is_some() && aside.is_none() && self.options.blur;
        Some(set).filter(|s| goes_on && (*s > 0.0 || none)).or(aside.filter(|_| goes_on))
    }

    /// Gives each clip its move (`pick`: by rank); returns how many took one.
    fn give(&mut self, p: &mut Project, rt: &Runtime, ids: &[Id], own_pace: bool, pick: impl Fn(usize) -> Move) -> usize {
        let mut done = 0;
        for id in ids {
            let Some(e) = edit::video_event(p, *id) else { continue };
            // Another move tried on the same clip starts from the frame it had before the first.
            let first = if self.of(e).is_some() { self.applied.get(id).and_then(|g| g.before.clone()) } else { e.pan_crop.clone() };
            let before = self.before(p, rt, e);
            let mv = pick(done);
            let given = self.applied.get(id).filter(|_| self.of(e).is_some());
            let set = e.pan_crop.as_ref().map_or(0.0, |pc| pc.motion_blur);
            let blur = self.blur_of(given, &mv, set);
            let options = MoveOptions { blur: true, ..self.options };
            let done_here = match &mv {
                Move::Ready(mv) => moves::apply(p, rt, *id, mv, &options, before.as_ref()),
                Move::Own(own) => own_moves::apply(p, rt, *id, &own.mv, self.options.strength, !own_pace, before.as_ref()),
            };
            if let Some(pc) = edit::video_event_mut(p, *id).and_then(|e| e.pan_crop.as_mut()).filter(|_| done_here) {
                let blur = blur.unwrap_or(pc.motion_blur);
                pc.motion_blur = if self.options.blur { blur } else { 0.0 };
                self.applied.insert(*id, Given { mv, made: pc.clone(), before: first, blur: (!self.options.blur).then_some(blur) });
                done += 1;
            }
        }
        done
    }

    /// The clip without its move: the frame it had before (its bars and flips as they are now).
    fn take_back(&mut self, p: &mut Project, rt: &Runtime, id: Id) {
        let Some(Given { before, .. }) = self.applied.remove(&id) else { return };
        let Some(first) = before.clone().or_else(|| moves::default_frame(p, rt, id)) else { return };
        if let Some(e) = edit::video_event_mut(p, id)
            && let Some(now) = e.pan_crop.take()
        {
            let back = PanCrop { frame: first.frame.clone(), even: first.even, motion_blur: first.motion_blur, ..now };
            e.pan_crop = (before.is_some() || back != first).then_some(back);
        }
    }
}

/// Gives the selected video clips a move, or a different one each (menus, captures).
pub fn move_selection(st: &mut State, ids: &[Id], mv: Option<Move>) {
    let (mut n, own_pace) = (0, st.own_moves.own_pace);
    let (moves, rt) = (&mut st.moves, st.rt.clone());
    st.doc.edit(n_("Camera move"), |p| n = moves.give(p, &rt, ids, own_pace, |k| mv.clone().unwrap_or_else(|| Move::Ready(moves::in_turn(k)))));
    if n > 0 {
        st.status = match &mv {
            Some(mv) => trn!("“{name}” on {n} clip", "“{name}” on {n} clips", n, name = mv.name()),
            None => trn!("A camera move on {n} clip", "Camera moves on {n} clips, a different one each", n),
        };
    }
}

/// "Camera moves" in the menu of the clips `ids`. `true`: something was done (the menu closes).
pub fn menu(ui: &mut egui::Ui, st: &mut State, ids: &[Id]) -> bool {
    let clips: Vec<Id> = ids.iter().copied().filter(|id| edit::video_event(&st.doc.project, *id).is_some()).collect();
    if clips.is_empty() {
        return false;
    }
    let beat = crate::rhythm::has_beat(&st.doc.project);
    let mut picked = None;
    let mut done = false;
    ui.menu_button(tr!("Camera moves"), |ui| {
        if clips.len() > 1 {
            if ui.button(tr!("A different move for each")).on_hover_text(tr!("Slow moves in turn: brings a series of photos to life")).clicked() {
                picked = Some(None);
            }
            ui.separator();
        }
        if let Some(mv) = crate::own_moves_ui::menu(ui, st) {
            picked = Some(Some(mv));
        }
        let entry = |ui: &mut egui::Ui, mv: &'static CameraMove, enabled: bool| ui.add_enabled(enabled, egui::Button::new(tr(mv.name))).on_hover_text(tr(mv.about)).clicked();
        for mv in CAMERA_MOVES.iter().filter(|m| m.beats.is_none()) {
            if entry(ui, mv, true) {
                picked = Some(Some(Move::Ready(mv)));
            }
        }
        ui.separator();
        ui.menu_button(tr!("On the beat"), |ui| {
            if !beat {
                let music = crate::rhythm::music_name(st);
                done |= crate::rhythm::find_button(ui, &mut st.rhythm, &music);
                ui.separator();
            }
            for mv in CAMERA_MOVES.iter().filter(|m| m.beats.is_some()) {
                if entry(ui, mv, beat) {
                    picked = Some(Some(Move::Ready(mv)));
                }
            }
        });
    });
    if let Some(mv) = picked {
        move_selection(st, &clips, mv);
        done = true;
    }
    done
}

/// The picture of the clip in the tiles: its texture, and its size in pixels.
#[derive(Copy, Clone)]
pub struct Sample {
    pub texture: egui::TextureId,
    pub size: (u32, u32),
}

/// The options of the moves, above their tiles. `true`: changed (the clip's move is made again).
pub fn options(ui: &mut egui::Ui, o: &mut MoveOptions) -> bool {
    let before = *o;
    theme::row(ui, tr!("Strength"), tr!("How far the moves go"), |ui| {
        let mut percent = o.strength * 100.0;
        if crate::grip::slider(ui, &mut percent, 0.0..=200.0, |s| s.suffix(trc("unit suffix", "%")).max_decimals(0)).changed() {
            o.strength = percent / 100.0;
        }
    });
    theme::flow(ui, |ui| {
        ui.checkbox(&mut o.fill, tr!("Without bars")).on_hover_text(tr!("The picture always fills the frame: a photo or a clip of other proportions is cropped. Otherwise, the move starts from the frame as it is, bars included."));
        ui.checkbox(&mut o.blur, tr!("Motion blur")).on_hover_text(tr!("Fast moves leave a trail, as with a real camera"));
    });
    *o != before
}

/// The tiles of all the moves, to scroll through. A tile under the mouse plays its move on the
/// clip's picture; a click gives it to the clip `id`.
pub fn gallery(ui: &mut egui::Ui, st: &mut State, id: Id, sample: Option<Sample>) {
    let Some(e) = edit::video_event(&st.doc.project, id) else { return };
    let current = st.moves.of(e);
    let mut picked = crate::own_moves_ui::section(ui, st, id, sample);
    let mut again = false;
    let beat = crate::rhythm::has_beat(&st.doc.project);
    let strength = st.moves.options.strength;
    ui.horizontal(|ui| {
        ui.label(theme::strong(tr!("Over the clip")));
        if current.is_some() && ui.small_button(tr!("Remove the move")).on_hover_text(tr!("Back to the frame the clip had before")).clicked() {
            let (moves, rt) = (&mut st.moves, st.rt.clone());
            st.doc.edit(n_("Remove the camera move"), |p| moves.take_back(p, &rt, id));
        }
    });
    let mut pick = |mv: &Move, resp: egui::Response| {
        if resp.clicked() {
            picked = Some(mv.clone());
        }
    };
    tiles(ui, &ready(false), current.as_ref(), true, strength, sample, &mut pick);
    ui.add_space(4.0);
    ui.horizontal(|ui| {
        ui.label(theme::strong(tr!("On the beat")));
        if beat {
            theme::combo("move_every").selected_text(st.moves.options.every.label()).show_ui(ui, |ui| {
                for every in rveg_engine::Every::ALL {
                    again |= ui.selectable_value(&mut st.moves.options.every, every, every.label()).changed();
                }
            });
        }
    });
    if !beat {
        let music = crate::rhythm::music_name(st);
        crate::rhythm::find_button(ui, &mut st.rhythm, &music);
    }
    tiles(ui, &ready(true), current.as_ref(), beat, strength, sample, &mut pick);
    if let Some(mv) = picked {
        move_selection(st, &[id], Some(mv));
    } else if again {
        renew(st, id);
    }
}

/// Makes the move of the clip again with the options as they are now (a live change).
pub fn renew(st: &mut State, id: Id) {
    let Some(mv) = edit::video_event(&st.doc.project, id).and_then(|e| st.moves.of(e)) else { return };
    let (rt, own_pace) = (st.rt.clone(), st.own_moves.own_pace);
    if st.moves.give(&mut st.doc.project, &rt, &[id], own_pace, |_| mv.clone()) > 0 {
        st.live(n_("Camera move"));
    }
}

fn ready(on_beat: bool) -> Vec<Move> {
    CAMERA_MOVES.iter().filter(|m| m.beats.is_some() == on_beat).map(Move::Ready).collect()
}

/// A tile for each move; `of` is told what the mouse does on it.
pub fn tiles(ui: &mut egui::Ui, list: &[Move], current: Option<&Move>, enabled: bool, strength: f64, sample: Option<Sample>, mut of: impl FnMut(&Move, egui::Response)) {
    let (n, width) = theme::columns(ui, 92.0, 150.0);
    for row in list.chunks(n) {
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = theme::TILE_GAP;
            for mv in row {
                let resp = tile(ui, mv, width, current.is_some_and(|c| c.is(mv)), enabled, strength, sample);
                of(mv, resp);
            }
        });
    }
}

/// How long a tile takes to play its move (s).
const PLAY: f64 = 2.4;

/// A move: its frames drawn on the picture, or under the mouse what they show, its name below.
fn tile(ui: &mut egui::Ui, mv: &Move, width: f32, chosen: bool, enabled: bool, strength: f64, sample: Option<Sample>) -> egui::Response {
    let height = (width * 0.5625).round();
    let (rect, resp) = ui.allocate_exact_size(vec2(width, height + 18.0), if enabled { Sense::click() } else { Sense::hover() });
    let resp = resp.on_hover_text(mv.about());
    resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, enabled, mv.name()));
    if !ui.is_rect_visible(rect) {
        return resp;
    }
    let hot = resp.hovered();
    let picture = Rect::from_min_size(rect.min, vec2(width, height));
    let p = ui.painter_at(rect);
    p.rect_filled(picture, 2.0, theme::STAGE);
    // A move of the user's may show the picture smaller than the frame: the tile is then the frame.
    let (path, fills) = match mv {
        Move::Ready(mv) => (mv.outline(strength), true),
        Move::Own(own) => (own.mv.outline(strength), own.mv.fills),
    };
    // The move is drawn for a picture of 160 × 90, the tile's proportions.
    let stage = (160.0, 90.0);
    let faded = if enabled { 1.0 } else { 0.4 };
    if hot && enabled {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
        let x = (ui.input(|i| i.time) / PLAY).fract();
        draw_through(&p, picture, &path.keyed_at(Time::from_seconds(x)), sample, stage);
        ui.ctx().request_repaint();
    } else {
        let shown = if fills { CropRect::full(160, 90) } else { path.keyed_at(Time::from_seconds(0.999)) };
        draw_through(&p, picture, &shown, sample, stage);
        p.rect_filled(picture, 2.0, Color32::from_black_alpha(if enabled { 120 } else { 185 }));
        // The frames it goes through, from the first (faint) to the last.
        let k = picture.width() as f64 / stage.0;
        let at = |t: f64| path.keyed_at(Time::from_seconds(t));
        let inner = p.with_clip_rect(picture);
        for (t, strong) in [(0.0, 0.35), (0.27, 0.45), (0.52, 0.6), (0.77, 0.75), (0.999, 1.0)] {
            let r = at(t);
            let points = if fills {
                crate::pancrop_ui::corners(&r).map(|(x, y)| pos2(picture.left() + (x * k) as f32, picture.top() + (y * k) as f32))
            } else {
                [(0.0, 0.0), (stage.0, 0.0), stage, (0.0, stage.1)].map(|(x, y)| through(&r, picture, x, y))
            };
            // Just inside, so that a frame as large as the picture shows.
            let c = points.iter().fold(vec2(0.0, 0.0), |acc, p| acc + p.to_vec2()) / 4.0;
            let points = points.map(|p| p + (c - p.to_vec2()).normalized() * 1.5).to_vec();
            inner.add(egui::Shape::closed_line(points, Stroke::new(if strong == 1.0 { 1.6 } else { 1.0 }, theme::MARK.gamma_multiply(strong * faded))));
        }
        let place = |r: &CropRect| if fills { pos2(picture.left() + (r.center_x * k) as f32, picture.top() + (r.center_y * k) as f32) } else { through(r, picture, stage.0 / 2.0, stage.1 / 2.0) };
        let stroke = Stroke::new(1.4, theme::BRIGHT.gamma_multiply(faded));
        match mv {
            Move::Ready(mv) => {
                let (a, b) = (place(&at(0.0)), place(&at(0.999)));
                if (b - a).length() > 6.0 && mv.beats.is_none() {
                    inner.arrow(a, b - a, stroke);
                }
            }
            // The way it goes, whatever it is, to a dot at its end.
            Move::Own(_) => {
                let way: Vec<Pos2> = (0..=48).map(|i| place(&at(i as f64 / 48.0 * 0.999))).collect();
                if way.iter().any(|p| p.distance(way[0]) > 3.0) {
                    inner.circle_filled(way[48], 2.5, stroke.color);
                    inner.add(egui::Shape::line(way, stroke));
                }
            }
        }
    }
    theme::tile_outline(&p, picture, hot && enabled, chosen);
    let color = if chosen || (hot && enabled) { theme::BRIGHT } else { theme::TEXT }.gamma_multiply(faded);
    let name = theme::cut(&p, mv.name(), theme::font(theme::TINY), color, width - 4.0);
    p.galley(pos2(rect.center().x - name.size().x / 2.0, picture.bottom() + 2.0), name, color);
    resp
}

/// Where the point (`x`, `y`) of a picture is in `area`, seen through its frame `rect`.
fn through(rect: &CropRect, area: Rect, x: f64, y: f64) -> Pos2 {
    let (x, y) = Placing::new(rect, Fit::KEEP, area.width() as f64, area.height() as f64).output(x, y);
    area.min + vec2(x as f32, y as f32)
}

/// What the frame `rect` of a picture of size `stage` shows, in `area`: the clip's picture, cropped
/// to the tile's proportions, or a plain landscape if there is none.
fn draw_through(p: &egui::Painter, area: Rect, rect: &CropRect, sample: Option<Sample>, stage: (f64, f64)) {
    let p = p.with_clip_rect(area.intersect(p.clip_rect()));
    let place = |x: f64, y: f64| through(rect, area, x, y);
    let quad = [(0.0, 0.0), (stage.0, 0.0), (stage.0, stage.1), (0.0, stage.1)].map(|(x, y)| place(x, y));
    let Some(s) = sample else {
        let color = theme::RAISED;
        p.add(egui::Shape::convex_polygon(quad.to_vec(), color, Stroke::NONE));
        let hill = [(0.0, 90.0), (0.0, 62.0), (45.0, 30.0), (80.0, 58.0), (110.0, 42.0), (160.0, 70.0), (160.0, 90.0)];
        for w in hill[1..6].windows(2) {
            p.add(egui::Shape::convex_polygon(vec![place(w[0].0, 90.0), place(w[0].0, w[0].1), place(w[1].0, w[1].1), place(w[1].0, 90.0)], theme::PRESSED, Stroke::NONE));
        }
        return;
    };
    let mid = CropRect::fill(s.size.0, s.size.1, stage.0 / stage.1);
    let (w, h) = (s.size.0.max(1) as f64, s.size.1.max(1) as f64);
    let uv = |x: f64, y: f64| pos2(((mid.center_x + x * mid.width) / w) as f32, ((mid.center_y + y * mid.height) / h) as f32);
    let mut mesh = egui::Mesh::with_texture(s.texture);
    for (at, uv) in quad.into_iter().zip([uv(-0.5, -0.5), uv(0.5, -0.5), uv(0.5, 0.5), uv(-0.5, 0.5)]) {
        mesh.vertices.push(egui::epaint::Vertex { pos: at, uv, color: Color32::WHITE });
    }
    mesh.indices = vec![0, 1, 2, 0, 2, 3];
    p.add(mesh);
}

#[cfg(test)]
mod tests {
    use super::*;
    use rveg_engine::Document;

    fn ready_made(id: &str) -> Option<Move> {
        moves::camera_move(id).map(Move::Ready)
    }

    fn id_of(st: &State, e: &VideoEvent) -> Option<&'static str> {
        st.moves.of(e).and_then(|mv| if let Move::Ready(mv) = mv { Some(mv.id) } else { None })
    }

    #[test]
    fn trying_moves_one_after_the_other_starts_from_the_same_frame() {
        let mut st = State::new(Document::new(rveg_engine::demo::build()));
        crate::rhythm::find_now(&mut st);
        let id = st.doc.project.video_tracks[1].events[1].id;
        let clip = |st: &State| edit::video_event(&st.doc.project, id).unwrap().clone();
        let before = clip(&st).pan_crop;
        move_selection(&mut st, &[id], ready_made("move.pull_out"));
        let once = clip(&st).pan_crop;
        for mv in CAMERA_MOVES {
            move_selection(&mut st, &[id], Some(Move::Ready(mv)));
            assert_eq!(id_of(&st, &clip(&st)), Some(mv.id));
        }
        move_selection(&mut st, &[id], ready_made("move.pull_out"));
        assert_eq!(clip(&st).pan_crop, once, "the moves tried in between left something");
        // The bars chosen since are kept by the next move, and by a change of strength.
        edit::video_event_mut(&mut st.doc.project, id).unwrap().pan_crop.as_mut().unwrap().bars = rveg_video::Bars::BLUR;
        st.moves.options.strength = 0.5;
        renew(&mut st, id);
        let now = clip(&st).pan_crop.unwrap();
        assert!(now.bars == rveg_video::Bars::BLUR && now.frame != once.as_ref().unwrap().frame);
        // Taken back: the frame from before, with these bars.
        let (moves, rt) = (&mut st.moves, st.rt.clone());
        st.doc.edit("back", |p| moves.take_back(p, &rt, id));
        let back = clip(&st).pan_crop.unwrap();
        assert_eq!(back.bars, rveg_video::Bars::BLUR);
        let first = before.clone().or_else(|| moves::default_frame(&st.doc.project, &st.rt, id)).unwrap();
        assert_eq!(PanCrop { bars: first.bars, ..back }, first);
        // Changed by hand: no longer that move, and the next one starts from there.
        move_selection(&mut st, &[id], ready_made("move.push_in"));
        edit::video_event_mut(&mut st.doc.project, id).unwrap().pan_crop.as_mut().unwrap().add_key(Time::from_seconds(0.4));
        assert_eq!(id_of(&st, &clip(&st)), None);
    }

    /// The motion blur chosen for a clip is there again once the option is, whatever changes meanwhile.
    #[test]
    fn the_motion_blur_of_a_move_comes_back_as_it_was() {
        let mut st = State::new(Document::new(rveg_engine::demo::build()));
        let id = st.doc.project.video_tracks[1].events[1].id;
        let blur = |st: &State| edit::video_event(&st.doc.project, id).unwrap().pan_crop.as_ref().unwrap().motion_blur;
        let set = |st: &mut State, blur: f32| edit::video_event_mut(&mut st.doc.project, id).unwrap().pan_crop.as_mut().unwrap().motion_blur = blur;
        let turn = |st: &mut State, on: bool| {
            st.moves.options.blur = on;
            renew(st, id);
        };
        // Given without it, then with it: that of a film camera.
        st.moves.options.blur = false;
        move_selection(&mut st, &[id], ready_made("move.push_in"));
        assert_eq!(blur(&st), 0.0);
        turn(&mut st, true);
        assert_eq!(blur(&st), 0.5);
        set(&mut st, 0.8);
        turn(&mut st, false);
        assert_eq!(blur(&st), 0.0);
        st.moves.options.strength = 0.7;
        renew(&mut st, id);
        turn(&mut st, true);
        assert_eq!(blur(&st), 0.8);
        // The strength of the move and another move leave it alone too.
        st.moves.options.strength = 0.9;
        renew(&mut st, id);
        move_selection(&mut st, &[id], ready_made("move.pull_out"));
        assert_eq!(blur(&st), 0.8);
        set(&mut st, 0.0);
        st.moves.options.strength = 1.0;
        renew(&mut st, id);
        assert_eq!(blur(&st), 0.0);
        turn(&mut st, false);
        turn(&mut st, true);
        assert_eq!(blur(&st), 0.5);
    }

    #[test]
    fn several_clips_get_a_move_each_in_one_step() {
        let mut st = State::new(Document::new(rveg_engine::demo::build()));
        let ids: Vec<Id> = st.doc.project.video_tracks[1].events.iter().map(|e| e.id).collect();
        assert!(ids.len() >= 3);
        let kept = st.doc.project.clone();
        move_selection(&mut st, &ids, None);
        let given: Vec<_> = st.doc.project.video_tracks[1].events.iter().map(|e| id_of(&st, e)).collect();
        assert!(given.iter().all(Option::is_some) && given[0] != given[1] && given[1] != given[2], "{given:?}");
        assert!(st.doc.undo().is_some());
        assert_eq!(st.doc.project, kept);
    }
}
