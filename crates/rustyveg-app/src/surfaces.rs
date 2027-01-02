//! Flat surfaces in the editor ([`rveg_engine::surface`]): a screen, a sign, a door, the side of a car, on which a
//! picture is laid in perspective.
//!
//! "Lay on a surface" waits for one in the preview. The AI engine finds it under the mouse, and its four corners
//! from its outline ([`flats`]); or they are put by hand, one after the other, or with a frame
//! ([`pick_overlay`]). It is then followed like any cross ([`crate::crosses`]). Its corners show over the preview
//! and are dragged where they should be, in any picture: they are then right in all of them ([`on_preview`]).

use eframe::egui::{self, Color32, CursorIcon, Pos2, Rect, Sense, Stroke, pos2, vec2};
use rveg_core::i18n::{n_, trc};
use rveg_core::outline::{Figure, Outline};
use rveg_core::{Attach, Fill, Lay, tr, trn};
use rveg_engine::attaching::Thing;
use rveg_engine::cross::Cross;
use rveg_engine::cutout::Shown;
use rveg_engine::surface::{self, Corners, Surface};
use rveg_engine::{Id, VideoEvent, edit};
use rveg_video::tracking::Gray;

use crate::app::State;
use crate::crosses::{self, Crosses, Request, Wish};
use crate::cutout_work::Guess;
use crate::window_overlay::Map;
use crate::{icons, theme};

/// The proportions of a surface: how many times wider than high.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Sides {
    /// As its perspective tells.
    found: f32,
    /// As said by hand.
    said: Option<f32>,
}

impl Sides {
    pub fn of(s: &Surface) -> Sides {
        Sides { found: s.wide, said: s.shape }
    }
}

/// What is changed in a surface.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Change {
    Shape(Option<f32>),
    /// A quarter turn, to the right or to the left.
    Turn(bool),
}

impl Change {
    pub fn step(self) -> &'static str {
        match self {
            Change::Shape(_) => n_("Proportions of the surface"),
            Change::Turn(_) => n_("Turn the surface"),
        }
    }

    pub fn on(self, c: &mut Cross) {
        match self {
            Change::Shape(shape) => {
                if let Some(s) = &mut c.surface {
                    s.shape = shape;
                }
            }
            // What was on its left side is then on top.
            Change::Turn(right) => c.turn_surface(!right),
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Pointed at

/// What to do in the preview; `found`: the surface is found under the mouse.
pub fn asked(found: bool) -> &'static str {
    if found {
        tr!("Click the screen, the sign, the door… to lay it on · Drag a frame around it · Right-click: another one · Esc: cancel")
    } else {
        tr!("Click its four corners one after the other, or drag a frame over it · Right-click: take the last one back · Esc: cancel")
    }
}

/// What to say once `done` clips are laid on a surface.
pub fn laid_said(done: usize) -> String {
    if done == 0 { tr!("No clip shows this surface here: put the cursor where it is seen") } else { tr!("Laid on the surface: it goes with it. Drag its corners in the preview to put them right") }.to_owned()
}

pub fn followed_said(done: usize, lost: usize, secs: &str) -> String {
    if lost == 0 {
        trn!("Surface followed over {n} frame ({secs} s).", "Surface followed over {n} frames ({secs} s).", done, secs = secs)
    } else {
        trn!("Surface followed over {frames} frames ({secs} s), out of sight {n} time.", "Surface followed over {frames} frames ({secs} s), out of sight {n} times.", lost, frames = done, secs = secs)
    }
}

/// Below this, what was found is not the outline of a flat surface.
const SURE: f64 = 0.8;

/// The flat surfaces among `guesses` under what was `shown`, in a `picture` `aspect` times wider than high, the
/// likeliest first: a screen before the frame around it.
pub fn flats(shown: &Shown, guesses: &[Guess], picture: &Gray, aspect: f32) -> Vec<Corners> {
    let at = shown.clicks.last().map(|c| c.at).or(shown.frame.map(|[a, b]| [0.5 * (a[0] + b[0]), 0.5 * (a[1] + b[1])]));
    // What is beside the mouse, a sign for the wall it is on, is not what is meant.
    let under = |c: &Corners| at.is_none_or(|p| surface::holds(c, p));
    let flat = |g: &Guess| {
        // The line around the most of it.
        let size = |line: &[[f32; 2]]| (0..line.len()).map(|i| { let (a, b) = (line[i], line[(i + 1) % line.len()]); a[0] * b[1] - b[0] * a[1] }).sum::<f32>().abs();
        let lines = Figure::of(&Outline::of(&g.mask), aspect).lines();
        surface::flat(&lines.into_iter().max_by(|a, b| size(a).total_cmp(&size(b)))?)
    };
    let mut found: Vec<(Corners, f64)> = guesses.iter().filter_map(flat).filter(|f| f.1 > SURE && under(&f.0)).collect();
    // One that is hardly flat comes after those that clearly are.
    found.sort_by_key(|f| f.1 < 0.5 * (1.0 + SURE));
    // The picture is read as a square.
    let across = |c: Corners, k: f32| c.map(|p| [p[0] * k, p[1]]);
    let mut kept: Vec<Corners> = Vec::new();
    for (c, _) in found {
        let sharp = surface::sharpened(picture, &across(c, 1.0 / aspect));
        for c in [surface::framed(picture, &sharp), Some(sharp)].into_iter().flatten() {
            let c = across(c, aspect);
            if !kept.iter().any(|k| (0..4).all(|i| (k[i][0] - c[i][0]).hypot(k[i][1] - c[i][1]) < 0.01)) {
                kept.push(c);
            }
        }
    }
    kept
}

/// A surface over the picture `map` leads to: its edges, and its corners.
pub fn draw(painter: &egui::Painter, corners: &Corners, map: &Map, color: Color32, full: bool) {
    let at = corners.map(|p| map.screen(p));
    if full {
        painter.add(egui::Shape::convex_polygon(at.to_vec(), theme::faded(color, 0.22), Stroke::NONE));
    }
    edges(painter, &at, color);
    at.iter().for_each(|p| knob(painter, *p, color, false));
}

fn edges(painter: &egui::Painter, at: &[Pos2; 4], color: Color32) {
    painter.add(egui::Shape::closed_line(at.to_vec(), Stroke::new(3.0, Color32::from_black_alpha(110))));
    painter.add(egui::Shape::closed_line(at.to_vec(), Stroke::new(1.3, color)));
}

fn knob(painter: &egui::Painter, at: Pos2, color: Color32, hot: bool) {
    let side = if hot { 10.0 } else { 7.0 };
    painter.rect(Rect::from_center_size(at, vec2(side, side)), 0.5, if hot { Color32::WHITE } else { color }, Stroke::new(1.0, Color32::from_black_alpha(190)), egui::StrokeKind::Outside);
}

/// The corners put by hand so far, in the picture of a clip.
#[derive(Clone, Debug, Default)]
pub struct ByHand {
    /// The clip, and the picture of its media it shows.
    on: Option<(Id, i64)>,
    corners: Vec<[f32; 2]>,
    /// Where the frame being drawn starts.
    from: Option<Pos2>,
}

/// While a surface is put by hand: its corners one after the other, or a frame over it.
pub fn pick_overlay(ui: &mut egui::Ui, st: &mut State, img: Rect, area: Rect, tex: Option<egui::TextureId>) {
    /// Shorter than this on screen, a frame is a click that trembled.
    const FRAME: f32 = 12.0;
    let resp = ui.interact(area, ui.scope_id().with("surface to follow"), Sense::click_and_drag());
    let painter = ui.painter_at(area);
    let Some(mut hand) = st.crosses.hand().cloned() else { return };
    let clip = hand.on.and_then(|(id, _)| edit::video_event(&st.doc.project, id)).cloned();
    // Its corners are all in the same picture.
    if clip.as_ref().map(|e| (e.id, crosses::picture(st, e))) != hand.on {
        hand = ByHand::default();
    }
    let clip = clip.filter(|_| hand.on.is_some());
    crate::masks::hint(&painter, img.intersect(area), asked(false), area.width() - 24.0);
    let mouse = resp.hover_pos().or(resp.interact_pointer_pos());
    if resp.secondary_clicked() {
        hand.corners.pop();
    }
    if resp.drag_started_by(egui::PointerButton::Primary) && hand.corners.is_empty() {
        hand.from = ui.input(|i| i.pointer.press_origin()).filter(|q| img.contains(*q));
    }
    let frame = |from: Pos2, to: Pos2| [from, pos2(to.x, from.y), to, pos2(from.x, to.y)];
    let put = resp.clicked() || resp.drag_stopped_by(egui::PointerButton::Primary);
    let drawn = hand.from.zip(mouse).filter(|(from, q)| from.distance(*q) > FRAME);
    let mut done: Option<(VideoEvent, Corners)> = None;
    if let (Some((from, q)), true) = (drawn, put) {
        match crosses::under(st, from, img) {
            Some((e, _)) => {
                let map = crosses::picture_map(st, &e, img);
                let q = pos2(q.x.clamp(img.left(), img.right()), q.y.clamp(img.top(), img.bottom()));
                done = Some((e, frame(from, q).map(|q| map.window(q))));
            }
            None => st.status = no_video(),
        }
    } else if let Some(q) = mouse.filter(|_| put) {
        // The first one says in which clip.
        let found = match &clip {
            Some(e) => Some((e.clone(), crosses::picture_map(st, e, img).window(q))),
            None => crosses::under(st, q, img),
        };
        match found {
            Some((e, at)) => {
                hand.on = Some((e.id, crosses::picture(st, &e)));
                hand.corners.push(at);
                if let [a, b, c, d] = hand.corners[..] {
                    done = Some((e, [a, b, c, d]));
                }
            }
            None => st.status = no_video(),
        }
    }
    if !ui.input(|i| i.pointer.primary_down()) {
        hand.from = None;
    }
    if let Some((from, q)) = drawn.filter(|_| done.is_none()) {
        edges(&painter, &frame(from, q), theme::MARK);
    } else if let Some(e) = clip.filter(|_| done.is_none()) {
        let map = crosses::picture_map(st, &e, img);
        let mut at: Vec<Pos2> = hand.corners.iter().map(|p| map.screen(*p)).collect();
        let known = at.len();
        at.extend(mouse.filter(|q| img.contains(*q)));
        for pair in at.windows(2) {
            painter.line_segment([pair[0], pair[1]], Stroke::new(3.0, Color32::from_black_alpha(110)));
            painter.line_segment([pair[0], pair[1]], Stroke::new(1.3, theme::MARK));
        }
        if let (4, Some(first), Some(last)) = (at.len(), at.first(), at.last()) {
            painter.line_segment([*last, *first], Stroke::new(1.0, theme::faded(theme::MARK, 0.5)));
        }
        at[..known].iter().for_each(|p| knob(&painter, *p, theme::MARK, false));
    }
    if let Some(q) = mouse.filter(|q| img.contains(*q)) {
        ui.ctx().set_cursor_icon(CursorIcon::Crosshair);
        crosses::loupe(&painter, tex, img, area, q);
    }
    if let Some((e, corners)) = done {
        hand = ByHand::default();
        if !surface::in_order(&corners).is_some_and(|c| crosses::follow_surface(st, &e, &c)) {
            st.status = tr!("These four corners are not those of a flat surface: start again").to_owned();
        }
    }
    if let Some(h) = st.crosses.hand() {
        *h = hand;
    }
}

fn no_video() -> String {
    tr!("No video there: click an object of a clip that was filmed or recorded").to_owned()
}

/// What to say when nothing flat was found where it was clicked.
pub fn nothing_flat() -> &'static str {
    tr!("No flat surface stands out there. With \u{201c}Four corners\u{201d}, they are put by hand")
}

// ---------------------------------------------------------------------------------------------
// Over the preview

/// A corner of a surface held by the mouse, or all of it.
#[derive(Clone, Copy, Debug)]
pub struct Held {
    cross: Id,
    /// Which corner; all of them from its middle.
    corner: Option<usize>,
    now: Corners,
}

/// The surface `c` where clip `e` shows it now, through `map`, on the picture `img` (what `tex` shows): its corners
/// are dragged where they should be.
#[allow(clippy::type_complexity)]
pub fn on_preview(ui: &mut egui::Ui, st: &mut State, (e, c, name): (&VideoEvent, &Cross, &str), map: &Map, (img, area, tex): (Rect, Rect, Option<egui::TextureId>), several: bool) {
    let painter = ui.painter_at(area);
    let (id, i) = (c.id, crosses::picture(st, e));
    let (c, following) = st.crosses.as_followed(c);
    // Not followed up to there yet: where it is is not known.
    if following && !(c.first..=c.last()).contains(&i) {
        return;
    }
    let held = st.crosses.corner.filter(|h| h.cross == id);
    let Some(own) = c.surface_at(i as f64, 0.0).map(|q| q.map(|p| p.map(|v| v as f32))) else { return };
    let now = held.map_or(own, |h| h.now);
    let at = now.map(|p| map.screen(p));
    let middle = map.screen({
        let m = c.at(i as f64);
        if held.is_some() { [0, 1].map(|k| now.iter().map(|p| p[k]).sum::<f32>() / 4.0) } else { [m.x, m.y] }
    });
    let chosen = st.crosses.chosen() == Some((e.media, id));
    // Its corners are at hand for what is laid there, or once it is chosen.
    let holds = st.selection.iter().any(|s| edit::video_event(&st.doc.project, *s).is_some_and(|x| x.attach.as_ref().is_some_and(|a| a.holds(e.media, id))));
    let open = (chosen || holds || held.is_some()) && !following;
    // With Alt, the mouse takes what is under it.
    let through = ui.input(|i| i.modifiers.alt) && held.is_none();
    let mut hot = held.map(|h| h.corner);
    let handles = (0..4).filter(|_| open).map(|k| (Some(k), at[k], 18.0)).chain([(None, middle, 24.0)]);
    for (corner, at, side) in handles {
        // It does not move while it is followed.
        if through || following || !area.contains(at) && hot != Some(corner) {
            continue;
        }
        let resp = ui.interact(Rect::from_center_size(at, vec2(side, side)), ui.scope_id().with(("surface", id, corner)), Sense::click_and_drag());
        if resp.hovered() && hot.is_none() {
            hot = Some(corner);
        }
        crosses::menu_of(&resp, st, (e.media, id), None);
        if corner.is_some() { crate::grip::point(&resp) } else { crate::grip::body(&resp) }
        if resp.drag_started_by(egui::PointerButton::Primary) {
            st.crosses.corner = Some(Held { cross: id, corner, now: own });
        }
        if resp.dragged_by(egui::PointerButton::Primary)
            && let (Some(q), Some(h)) = (ui.input(|i| i.pointer.interact_pos()), &mut st.crosses.corner)
        {
            // Slowly with Shift.
            let slow = if ui.input(|i| i.modifiers.shift) { 0.2 } else { 1.0 };
            let (was, to) = (map.window(q - crate::grip::by(&resp)), map.window(q));
            let by = [slow * (to[0] - was[0]), slow * (to[1] - was[1])];
            for (_, p) in h.now.iter_mut().enumerate().filter(|(k, _)| corner.is_none_or(|c| c == *k)) {
                *p = [p[0] + by[0], p[1] + by[1]];
            }
            let now = h.now;
            if now != own {
                let mut put = false;
                crosses::change(&mut st.doc.project, e.media, id, |c| put = c.put_corners(i, &now.map(|p| p.map(f64::from))));
                if put {
                    st.live(n_("Corners of the surface"));
                }
            }
            crosses::loupe(&painter, tex, img, area, map.screen(corner.map_or([0, 1].map(|k| now.iter().map(|p| p[k]).sum::<f32>() / 4.0), |k| now[k])));
            ui.ctx().set_cursor_icon(CursorIcon::None);
        } else if resp.hovered() {
            ui.ctx().set_cursor_icon(if corner.is_some() { CursorIcon::Crosshair } else { CursorIcon::Grab });
        }
        if resp.drag_stopped() {
            st.crosses.corner = None;
        }
        if resp.clicked() && corner.is_none() {
            st.crosses.choose(e.media, id);
        }
        if held.is_none() {
            resp.on_hover_text(if corner.is_some() {
                tr!("Drag this corner where it should be: it is then right in all the pictures. Shift: slowly. Alt: what is under it. Right-click: more").to_owned()
            } else {
                tr!("{name}: drag it to move the whole surface, in all the pictures. Alt: what is under it. Right-click: more", name = name)
            });
        }
    }
    let seen = c.is_seen(i) || held.is_some();
    let color = if !seen { theme::BAD } else if chosen || hot.is_some() { theme::BRIGHT } else { theme::MARK };
    edges(&painter, &at, theme::faded(color, if open { 0.95 } else { 0.55 }));
    for (k, p) in at.iter().enumerate().filter(|_| open) {
        // The one that is held is under the loupe, and hides nothing.
        if held.is_none_or(|h| h.corner != Some(k)) {
            knob(&painter, *p, color, hot == Some(Some(k)));
        }
    }
    if chosen && held.is_none() {
        crosses::way(&painter, map, &c, i, st.rt.shown(e).frame_rate().fps());
    }
    crosses::mark(&painter, middle, color, 9.0);
    if several || hot == Some(None) {
        let text = painter.layout_no_wrap(name.to_owned(), theme::font(theme::TINY), color);
        let plate = egui::Align2::LEFT_BOTTOM.anchor_size(middle + vec2(8.0, -8.0), text.size() + vec2(8.0, 2.0));
        painter.rect_filled(plate, 2.0, Color32::from_black_alpha(170));
        painter.galley(plate.min + vec2(4.0, 1.0), text, color);
    }
}

// ---------------------------------------------------------------------------------------------
// In the panels and the menus

/// What can be done with a surface in its menu; nothing for the other crosses.
pub fn menu(ui: &mut egui::Ui, st: &State, (media, cross): (Id, Id)) -> Option<Change> {
    crosses::cross_of(&st.doc.project, media, cross)?.surface.as_ref()?;
    let mut wanted = None;
    for (right, icon, text) in [(true, icons::REDO, tr!("Turn a quarter to the right")), (false, icons::UNDO, tr!("Turn a quarter to the left"))] {
        if ui.button(icons::with(icon, text)).on_hover_text(quarter()).clicked() {
            wanted = Some(Change::Turn(right));
        }
    }
    ui.separator();
    wanted
}

fn quarter() -> &'static str {
    tr!("What is laid on the surface turns on it: for a phone held sideways, or when its top is not the right side")
}

/// The button, or the menu entry, that lays `things` on a surface: at once with a click in the preview, or a list
/// when there are surfaces already. Whether something was chosen.
pub fn lay_button(ui: &mut egui::Ui, crosses: &mut Crosses, things: &[Thing], in_menu: bool) -> bool {
    let tip = tr!("A screen, a sign, a door, the side of a car of another clip: this one is laid on it in perspective, and goes with it. Point at the surface in the preview, it is followed by itself");
    let text = if in_menu { tr!("Lay on a surface").to_owned() } else { icons::with(icons::SURFACE, tr!("Lay on a surface")) };
    let ask = || Request::AskSurface(Wish::Things(things.to_vec()));
    if crosses.surfaces().next().is_none() {
        let clicked = ui.button(text).on_hover_text(tip).clicked();
        if clicked {
            crosses.ask(ask());
        }
        return clicked;
    }
    let mut asked = None;
    ui.menu_button(text, |ui| {
        if ui.button(icons::with(icons::SURFACE, tr!("Point at it in the preview…"))).clicked() {
            asked = Some(ask());
        }
        ui.separator();
        for k in crosses.surfaces() {
            if ui.button(icons::with(icons::SURFACE, k.label())).clicked() {
                asked = Some(Request::Follow(things.to_vec(), k.media, k.cross));
            }
        }
        if asked.is_some() {
            ui.close();
        }
    })
    .response
    .on_hover_text(tip);
    let done = asked.is_some();
    asked.into_iter().for_each(|r| crosses.ask(r));
    done
}

/// On the surface, or beside it as with any object.
pub fn placed_ui(ui: &mut egui::Ui, crosses: &mut Crosses, thing: &Thing, a: &Attach) {
    theme::row(ui, tr!("Placed"), "", |ui| {
        theme::flow(ui, |ui| {
            for (on, text, tip) in [
                (true, trc("surface", "On it"), tr!("Laid flat on the surface, in perspective")),
                (false, trc("surface", "Beside it"), tr!("In its own frame, it goes with the surface as with any object")),
            ] {
                if ui.selectable_label(a.lay.is_some() == on, text).on_hover_text(tip).clicked() && a.lay.is_some() != on {
                    crosses.ask(Request::Lay(thing.clone(), on));
                }
            }
        });
    });
}

/// How a clip is laid on the surface `a` goes with.
pub fn lay_ui(ui: &mut egui::Ui, crosses: &mut Crosses, a: &mut Attach, sides: &Sides) {
    let (media, cross) = (a.media, a.cross);
    let Some(lay) = &mut a.lay else { return };
    theme::row(ui, trc("surface", "Picture"), tr!("When it is wider or higher than the surface. Its Pan/Crop chooses what is seen of it"), |ui| {
        theme::flow(ui, |ui| {
            for (fill, text, tip) in [
                (Fill::Cover, trc("surface", "Covers it"), tr!("The surface is filled: what is too wide or too high is beyond its edges")),
                (Fill::Whole, trc("surface", "Whole"), tr!("All of the picture is on the surface, which is seen around it")),
                (Fill::Stretch, trc("surface", "Stretched"), tr!("To the edges of the surface, whatever its proportions")),
            ] {
                if ui.selectable_label(lay.fill == fill, text).on_hover_text(tip).clicked() {
                    *lay = Lay { fill, ..*lay };
                }
            }
        });
    });
    ui.checkbox(&mut lay.cut, tr!("Cut at the edges of the surface")).on_hover_text(tr!("What goes beyond them is not seen: a picture framed closer, a title that is too long"));
    shape_ui(ui, crosses, (media, cross), sides);
}

/// The proportions a surface usually has.
const USUAL: [(f32, &str); 8] = [(16.0 / 9.0, "16:9"), (16.0 / 10.0, "16:10"), (4.0 / 3.0, "4:3"), (21.0 / 9.0, "21:9"), (1.0, "1:1"), (9.0 / 16.0, "9:16"), (9.0 / 19.5, "9:19.5"), (3.0 / 4.0, "3:4")];

/// The proportions of a surface, and which way up it is.
pub fn shape_ui(ui: &mut egui::Ui, crosses: &mut Crosses, (media, cross): (Id, Id), sides: &Sides) {
    let same = |a: f32, b: f32| (a / b - 1.0).abs() < 0.004;
    let mut wanted = None;
    theme::row(ui, tr!("Surface"), tr!("How many times wider than high it really is, which its perspective tells: say it when what is laid on it looks squashed"), |ui| {
        let by_itself = format!("{} ({})", tr!("Automatic"), rveg_core::i18n::decimal(sides.found.into(), 2));
        let current = sides.said.map_or_else(|| by_itself.clone(), |s| USUAL.iter().find(|u| same(u.0, s)).map_or_else(|| rveg_core::i18n::decimal(s.into(), 2), |u| u.1.to_owned()));
        theme::combo(("sides of a surface", cross)).selected_text(current).show_ui(ui, |ui| {
            if ui.selectable_label(sides.said.is_none(), by_itself).clicked() && sides.said.is_some() {
                wanted = Some(Change::Shape(None));
            }
            for (wide, text) in USUAL {
                if ui.selectable_label(sides.said.is_some_and(|s| same(s, wide)), text).clicked() {
                    wanted = Some(Change::Shape(Some(wide)));
                }
            }
        });
        for (right, icon, text) in [(false, icons::UNDO, tr!("Turn a quarter to the left")), (true, icons::REDO, tr!("Turn a quarter to the right"))] {
            if theme::tool(ui, icon, format!("{text}\n{}", quarter())).clicked() {
                wanted = Some(Change::Turn(right));
            }
        }
    });
    if let Some(wanted) = wanted {
        crosses.ask(Request::Surface(media, cross, wanted));
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use rveg_core::plane::Warp;
    use rveg_core::{FrameRate, Params, PluginInfo, Time};
    use rveg_engine::attached::Scene;
    use rveg_engine::cutout::Click;
    use rveg_video::{Frame, Rgba, VideoGenerator, VideoSource};

    use super::*;
    use crate::crosses::tests::{H, W, shot_of, work};

    /// A sign on a wall, filmed by someone who walks past it.
    #[derive(Debug)]
    struct Sign;

    fn fine(c: &Corners) -> [[f64; 2]; 4] {
        c.map(|p| p.map(f64::from))
    }

    /// Where its corners are in picture `i` (heights of the picture, from its center).
    fn sign(i: f64) -> Corners {
        let t = i / 25.0;
        let ((st, ct), (ss, cs)) = ((8.0 + 6.0 * (1.1 * t).sin()).to_radians().sin_cos(), (26.0 - 9.0 * t).to_radians().sin_cos());
        let (x0, y0, far) = (0.15 * (1.3 * t).sin(), 0.08 * (1.7 * t).cos(), 2.6 - 0.12 * t);
        [[0.0, 0.0], [1.0, 0.0], [1.0, 1.0], [0.0, 1.0]].map(|[u, v]: [f64; 2]| {
            let (x, y) = ((u - 0.5) * 1.5, v - 0.5);
            let (y, z) = (y * ct, y * st);
            let (x, z) = (x * cs + z * ss, z * cs - x * ss);
            [1.4 * (x + x0) / (z + far), 1.4 * (y + y0) / (z + far)].map(|v| v as f32)
        })
    }

    impl VideoSource for Sign {
        fn size(&self) -> (u32, u32) {
            (W, H)
        }
        fn frame_rate(&self) -> FrameRate {
            FrameRate::FPS_25
        }
        fn duration(&self) -> Option<Time> {
            Some(Time::from_seconds(8.0))
        }
        fn frame(&self, i: i64) -> Frame {
            let back = Warp::onto(&fine(&sign(i as f64))).unwrap().inverse().unwrap();
            let wave = |u: f64, v: f64| (9.0 * u + 4.0 * v).sin() * (11.0 * v - 3.0 * u).cos() + 0.5 * (23.0 * u - 17.0 * v).sin();
            let (w, h) = (f64::from(W), f64::from(H));
            Frame::from_fn(W, H, |x, y| {
                let mut sum = 0.0;
                for k in 0..4 {
                    let p = [(f64::from(x) + 0.25 + 0.5 * f64::from(k % 2) - w / 2.0) / h, (f64::from(y) + 0.25 + 0.5 * f64::from(k / 2) - h / 2.0) / h];
                    let on = back.apply(p).filter(|q| q.iter().all(|v| (0.0..=1.0).contains(v)));
                    sum += on.map_or(0.15, |[u, v]| 0.55 + 0.2 * wave(u, v));
                }
                let l = (sum / 4.0) as f32;
                Rgba::rgb(l, l, l)
            })
        }
    }

    #[derive(Debug)]
    struct SignGenerator;

    static SIGN: PluginInfo = PluginInfo { id: "test.sign", name: "Sign", category: "Test", params: &[] };

    impl VideoGenerator for SignGenerator {
        fn info(&self) -> &'static PluginInfo {
            &SIGN
        }
        fn create(&self, _: &Params, _: u32, _: u32, _: FrameRate) -> Arc<dyn VideoSource> {
            Arc::new(Sign)
        }
    }

    /// The preview, and the mouse over it.
    struct Hand {
        ctx: egui::Context,
        time: f64,
    }

    const IMG: Rect = Rect { min: pos2(40.0, 30.0), max: pos2(40.0 + W as f32 * 1.5, 30.0 + H as f32 * 1.5) };

    fn on_screen(p: [f32; 2]) -> Pos2 {
        IMG.center() + vec2(p[0], p[1]) * IMG.height()
    }

    impl Hand {
        fn new() -> Hand {
            let ctx = egui::Context::default();
            crate::grip::install(&ctx, false);
            Hand { ctx, time: 0.0 }
        }

        fn frame(&mut self, st: &mut State, events: Vec<egui::Event>) {
            self.time += 0.05;
            let area = IMG.expand(25.0);
            let input = egui::RawInput { screen_rect: Some(area.expand(5.0)), time: Some(self.time), events, ..Default::default() };
            let _ = self.ctx.clone().run_ui(input, |ui| {
                if !crosses::pick_overlay(ui, st, IMG, area, None) {
                    crate::reframe::overlay(ui, st, IMG, area);
                    crosses::overlay(ui, st, IMG, area, None, (false, false));
                }
                if let Some(label) = st.live_label.take_if(|_| !ui.input(|i| i.pointer.any_down())) {
                    st.doc.checkpoint(label);
                }
            });
            crosses::poll(st, &self.ctx.clone());
        }

        fn button(&mut self, st: &mut State, pos: Pos2, button: egui::PointerButton, pressed: bool) {
            self.frame(st, vec![egui::Event::PointerMoved(pos)]);
            self.frame(st, vec![egui::Event::PointerButton { pos, button, pressed, modifiers: Default::default() }]);
        }

        fn click(&mut self, st: &mut State, at: [f32; 2], button: egui::PointerButton) {
            let q = on_screen(at);
            self.button(st, q, button, true);
            self.button(st, q, button, false);
        }

        fn drag(&mut self, st: &mut State, from: [f32; 2], to: [f32; 2]) {
            let (a, b) = (on_screen(from), on_screen(to));
            self.button(st, a, egui::PointerButton::Primary, true);
            for k in 1..=6 {
                self.frame(st, vec![egui::Event::PointerMoved(a + (b - a) * (k as f32 / 6.0))]);
            }
            self.button(st, b, egui::PointerButton::Primary, false);
            self.frame(st, Vec::new());
        }
    }

    fn shot() -> (State, Id, Id) {
        let (mut st, clip, title) = shot_of("test.sign", Arc::new(SignGenerator));
        st.selection = vec![title];
        (st, clip, title)
    }

    fn apart(a: &Corners, b: &Corners) -> f32 {
        a.iter().zip(b).map(|(p, q)| (p[0] - q[0]).hypot(p[1] - q[1])).fold(0.0, f32::max)
    }

    /// How far what is laid is from `wanted` (on the sign) between these times of the project.
    fn strays(st: &State, id: Id, (from, to): (f64, f64), wanted: impl Fn(&Corners) -> Corners) -> f32 {
        let e = edit::video_event(&st.doc.project, id).unwrap();
        let scene = Scene::new(&st.doc.project, &st.rt);
        let off = |f: i64| {
            let laid = scene.laid(e, Time::from_seconds(f as f64 / 25.0)).expect("laid").corners.map(|p| p.map(|v| v as f32));
            apart(&laid, &wanted(&sign((f - 25) as f64)))
        };
        ((from * 25.0) as i64..(to * 25.0) as i64).map(off).fold(0.0, f32::max)
    }

    fn surface_of(st: &State) -> &Cross {
        &st.doc.project.media[0].crosses[0]
    }

    #[test]
    fn a_title_is_laid_on_a_sign_whose_four_corners_are_clicked() {
        let (mut st, clip, title) = shot();
        let (steps, before, mut hand) = (st.doc.history.len(), st.doc.project.clone(), Hand::new());
        st.crosses.ask(Request::AskSurface(Wish::Things(vec![Thing::Clip(title)])));
        hand.frame(&mut st, Vec::new());
        // Meanwhile, the title does not hide the sign.
        assert!(st.crosses.is_flat() && st.crosses.is_waiting() && st.crosses.set_aside() == [title]);
        let [a, b, c, d] = sign(25.0);
        // In any order, one of them put twice and taken back.
        hand.click(&mut st, [a[0] + 0.3, a[1]], egui::PointerButton::Primary);
        hand.click(&mut st, a, egui::PointerButton::Secondary);
        for p in [c, a, d] {
            hand.click(&mut st, p, egui::PointerButton::Primary);
        }
        assert!(st.crosses.is_waiting() && st.doc.history.len() == steps);
        hand.click(&mut st, [b[0] + 0.002, b[1] - 0.001], egui::PointerButton::Primary);
        assert!(!st.crosses.is_waiting() && !st.crosses.is_flat());
        work(&mut st);
        // One step; known as far as the title needs, and a second more; on the sign all along.
        assert_eq!(st.doc.history.len(), steps + 1);
        assert!(surface_of(&st).surface.is_some() && surface_of(&st).covers(10, 99) && !surface_of(&st).covers(0, 130));
        let off = strays(&st, title, (1.4, 5.0), |c| *c);
        assert!(off < 0.004, "{off}");
        // Made longer, it is followed on; the step is that of the change.
        st.doc.edit("longer", |p| edit::video_event_mut(p, title).unwrap().length = Time::from_seconds(4.5));
        work(&mut st);
        let off = strays(&st, title, (1.4, 5.9), |c| *c);
        assert!(off < 0.006 && st.doc.history.len() == steps + 2, "{off}");
        // What is laid is moved by its corners, not by its frame: the film is taken beneath it.
        assert!(edit::video_event(&st.doc.project, title).unwrap().pan_crop.is_none() && clip != title);
        st.doc.undo();
        st.doc.undo();
        assert_eq!(st.doc.project, before);
    }

    #[test]
    fn a_corner_dragged_is_right_in_all_the_pictures() {
        let (mut st, _, title) = shot();
        let mut hand = Hand::new();
        st.crosses.ask(Request::AskSurface(Wish::Things(vec![Thing::Clip(title)])));
        hand.frame(&mut st, Vec::new());
        sign(25.0).iter().for_each(|p| hand.click(&mut st, *p, egui::PointerButton::Primary));
        work(&mut st);
        let steps = st.doc.history.len();
        // Seen later, the corner goes to the middle of the top edge, as it is on the sign.
        st.cursor = Time::from_seconds(3.0);
        let half = |c: &Corners| Warp::onto(&fine(c)).unwrap().apply([0.5, 0.0]).unwrap().map(|v| v as f32);
        let now = surface_of(&st).surface_at(50.0, 0.0).unwrap().map(|p| p.map(|v| v as f32));
        hand.frame(&mut st, Vec::new());
        // Taken beside its middle, it does not jump.
        let to = half(&sign(50.0));
        hand.drag(&mut st, [now[1][0] + 0.005, now[1][1] - 0.004], [to[0] + 0.005, to[1] - 0.004]);
        assert_eq!(st.doc.history.len(), steps + 1);
        let off = strays(&st, title, (1.4, 5.0), |c| [c[0], half(c), c[2], c[3]]);
        assert!(off < 0.006, "{off}");
        // All of it by its middle.
        let m = surface_of(&st).at(50.0);
        hand.drag(&mut st, [m.x, m.y], [m.x + 0.05, m.y]);
        let moved = surface_of(&st).at(50.0);
        assert!((moved.x - m.x - 0.05).abs() < 0.02 && st.doc.history.len() == steps + 2, "{m:?} {moved:?}");
        // Folded, it stays as it was.
        let was = surface_of(&st).clone();
        let q = was.surface_at(50.0, 0.0).unwrap().map(|p| p.map(|v| v as f32));
        hand.drag(&mut st, q[0], [q[2][0] + 0.2, q[2][1] + 0.1]);
        let kept = surface_of(&st).surface_at(50.0, 0.0).unwrap();
        assert!(rveg_core::plane::is_flat(&kept));
    }

    #[test]
    fn a_frame_drawn_over_a_wall_is_a_surface_too() {
        let (mut st, clip, title) = shot();
        let mut hand = Hand::new();
        // For later: a cross alone.
        st.selection = vec![clip];
        st.crosses.ask(Request::AskSurface(Wish::Cross));
        hand.frame(&mut st, Vec::new());
        let c = sign(25.0);
        let (from, to) = ([c[0][0] + 0.12, c[0][1] + 0.12], [c[2][0] - 0.12, c[2][1] - 0.12]);
        hand.drag(&mut st, from, to);
        assert!(!st.crosses.is_waiting());
        work(&mut st);
        let q = surface_of(&st).surface_at(25.0, 0.0).unwrap().map(|p| p.map(|v| v as f32));
        assert!(apart(&q, &[from, [to[0], from[1]], to, [from[0], to[1]]]) < 0.012, "{q:?}");
        // Then the title is laid on it, goes beside it, and comes back on it.
        let (media, cross) = (st.doc.project.media[0].id, surface_of(&st).id);
        let thing = Thing::Clip(title);
        for (r, laid) in [(Request::Follow(vec![thing.clone()], media, cross), true), (Request::Lay(thing.clone(), false), false), (Request::Lay(thing.clone(), true), true)] {
            st.crosses.ask(r);
            work(&mut st);
            assert_eq!(thing.lay(&st.doc.project).is_some(), laid);
        }
        // Its proportions said, then turned with it.
        for r in [Change::Shape(Some(2.0)), Change::Turn(true)] {
            st.crosses.ask(Request::Surface(media, cross, r));
            work(&mut st);
        }
        assert_eq!(surface_of(&st).surface.as_ref().unwrap().shape, Some(0.5));
        // Followed again from elsewhere, its corners are kept.
        let was = surface_of(&st).clone();
        st.cursor = Time::from_seconds(3.5);
        st.crosses.ask(Request::Again(media, cross));
        work(&mut st);
        for i in [30.0, 62.0, 90.0] {
            let [a, b] = [&was, surface_of(&st)].map(|c| c.surface_at(i, 0.0).unwrap().map(|p| p.map(|v| v as f32)));
            assert!(apart(&a, &b) < 0.008, "{i}: {a:?} {b:?}");
        }
        // Deleted, nothing is laid on it any more.
        st.crosses.ask(Request::Remove(media, cross));
        work(&mut st);
        assert!(thing.attach(&st.doc.project).is_none() && st.doc.project.media[0].crosses.is_empty());
    }

    #[test]
    fn only_what_is_flat_is_found_under_the_mouse() {
        const SIDE: usize = rveg_ai::cutout::MASK_SIDE;
        let guess = |choice: usize, inside: &dyn Fn(f32, f32) -> bool| {
            let at = |i: usize| ((i % SIDE) as f32 + 0.5) / SIDE as f32 - 0.5;
            let mask = (0..SIDE * SIDE).map(|i| if inside(at(i % SIDE) * 16.0 / 9.0, at(i / SIDE)) { 4.0 } else { -4.0 }).collect();
            Guess { mask, choice, out: false }
        };
        let screen = [[-0.3, -0.2], [0.25, -0.12], [0.24, 0.18], [-0.28, 0.24]];
        let back = Warp::onto(&fine(&screen)).unwrap().inverse().unwrap();
        // A screen, with its corners a little round, and a thumb over its edge.
        let on = |x: f32, y: f32| {
            let Some([u, v]) = back.apply([f64::from(x), f64::from(y)]) else { return false };
            let (dx, dy) = ((u - 0.5).abs() - 0.46, (v - 0.5).abs() - 0.44);
            (dx < 0.0 || dy < 0.0 || (dx / 0.04).hypot(dy / 0.06) < 1.0) && dx < 0.04 && dy < 0.06 && ((u - 1.0) / 0.05).hypot((v - 0.6) / 0.08) > 1.0
        };
        let (ball, face) = (|x: f32, y: f32| x.hypot(y) < 0.2, |x: f32, y: f32| (x / 0.12).hypot(y / 0.2) < 1.0);
        // Its picture, read as a square: the screen is lit, in a dark frame.
        const WIDE: f32 = 16.0 / 9.0;
        let picture = |lit: bool| {
            let side = 1024;
            let at = |i: usize| (i as f32 + 0.5) / side as f32 - 0.5;
            let light = |x: f32, y: f32| match back.apply([f64::from(x), f64::from(y)]) {
                _ if !on(x, y) => 0.5,
                Some([u, v]) if lit && (u - 0.5).abs() < 0.46 && (v - 0.5).abs() < 0.45 => 0.8,
                _ => 0.05,
            };
            Gray { width: side, height: side, data: (0..side * side).map(|i| light(at(i % side) * WIDE, at(i / side))).collect() }
        };
        let guesses = [guess(0, &ball), guess(1, &on), guess(2, &face)];
        let pointed = |x: f32, y: f32| Shown { clicks: vec![Click { at: [x, y], out: false }], ..Shown::default() };
        let middle = pointed(0.0, 0.0);
        let found = flats(&middle, &guesses, &picture(false), WIDE);
        assert!(found.len() == 1 && apart(&found[0], &screen) < 0.006, "{found:?}");
        // Then its frame, with a right click.
        let found = flats(&middle, &guesses, &picture(true), WIDE);
        let inside = [[0.04, 0.05], [0.96, 0.05], [0.96, 0.95], [0.04, 0.95]].map(|p| Warp::onto(&fine(&screen)).unwrap().apply(p).unwrap().map(|v| v as f32));
        assert!(found.len() == 2 && apart(&found[0], &inside) < 0.006 && apart(&found[1], &screen) < 0.006, "{found:?}");
        assert!(flats(&middle, &[guess(0, &|_, _| false)], &picture(false), WIDE).is_empty());
        // Pointed at beside it, on the wall, or in the middle of a frame drawn there.
        assert!(flats(&pointed(0.5, 0.3), &guesses, &picture(false), WIDE).is_empty());
        let drawn = |a, b| flats(&Shown { frame: Some([a, b]), ..Shown::default() }, &guesses, &picture(false), WIDE).len();
        assert_eq!((drawn([-0.35, -0.3], [0.3, 0.3]), drawn([0.4, 0.1], [0.8, 0.4])), (1, 0));
    }
}
