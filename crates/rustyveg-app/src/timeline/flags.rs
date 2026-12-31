//! The flags of the markers, at the bottom of the ruler: a tab with the number, then the name. The mouse
//! chooses them, moves them, names them ([`crate::markers_ui`]); the rest of the ruler moves the cursor.
//!
//! What a marker that lasts goes over is a band of its color, which lets the mouse through: only its end, at the
//! other side, is taken.

use rveg_engine::markers::Edge;

use super::*;
use crate::markers_ui::{self, Place, color_of};

/// A flag as it is drawn.
#[derive(Clone, Copy, Debug)]
pub(super) struct Flag {
    pub id: Id,
    /// Its number alone.
    tab: Rect,
    /// Its number, at the moment of the marker, and its name.
    pub whole: Rect,
}

/// Height of a flag.
const TALL: f32 = 13.0;
/// The longest a name is drawn.
const NAME_W: f32 = 320.0;
/// How far on each side of it the end of a marker is taken.
const END_GRAB: f32 = 5.0;

impl Timeline {
    /// The marker under the mouse: its flag, the one drawn over the others, or its end.
    pub(super) fn flag_at(&self, p: Pos2) -> Option<Id> {
        self.end_at(p).or_else(|| self.flags.iter().rev().find(|f| f.whole.contains(p)).map(|f| f.id))
    }

    /// The marker whose end is under the mouse. It is over a name, but under a number: the next one often starts there.
    pub(super) fn end_at(&self, p: Pos2) -> Option<Id> {
        self.ends.iter().rev().find(|e| e.1.contains(p)).filter(|_| !self.flags.iter().any(|f| f.tab.contains(p))).map(|e| e.0)
    }

    /// The end that a drag from `p` moves alone: the one under the mouse; with Alt (`apart`), the start of a marker
    /// that lasts, and the end of one that does not yet. `None`: all of it moves.
    pub(super) fn edge_taken(&self, project: &Project, id: Id, p: Pos2, apart: bool) -> Option<Edge> {
        let lasts = project.marker(id).is_some_and(|m| m.lasts());
        match self.end_at(p) {
            Some(_) => Some(Edge::End),
            None if apart => Some(if lasts { Edge::Start } else { Edge::End }),
            None => None,
        }
    }

    /// The flags on the `ruler`, and a line across the tracks (`lanes`) for those in hand.
    pub(super) fn paint_flags(&mut self, painter: &egui::Painter, st: &State, ruler: Rect, lanes: Rect, pointer: Option<Pos2>) {
        let p = painter.with_clip_rect(ruler);
        let across = painter.with_clip_rect(lanes);
        let markers = &st.doc.project.markers;
        let bottom = ruler.bottom() - 1.0;
        let x_of = |m: &rveg_engine::Marker| self.x_of(ruler.left(), secs(m.time)).round();
        // Those that are chosen over the others.
        let (over, under): (Vec<usize>, Vec<usize>) = (0..markers.len()).partition(|i| st.markers.chosen.contains(&markers[*i].id));
        let (mut flags, mut ends) = (Vec::new(), Vec::new());
        let order: Vec<usize> = under.into_iter().chain(over).collect();
        // What they go over first: the flags are read on it.
        for &i in &order {
            let (m, x) = (&markers[i], x_of(&markers[i]));
            let to = self.x_of(ruler.left(), secs(m.end())).round();
            if !m.lasts() || x > ruler.right() || to < ruler.left() - END_GRAB {
                continue;
            }
            let (color, chosen) = (color_of(m.color), st.markers.chosen.contains(&m.id));
            let band = Rect::from_min_max(pos2(x, bottom - TALL), pos2(to.max(x + 1.0), bottom));
            p.rect_filled(band, 0.0, theme::faded(color, if chosen { 0.34 } else { 0.2 }));
            p.rect_filled(Rect::from_min_max(pos2(band.left(), bottom - 2.0), band.max), 0.0, color);
            // Of a very short one, it is taken beside its number.
            let grab = Rect::from_x_y_ranges(egui::Rangef::point(to.max(x + markers_ui::tab_width(i + 1))).expand(END_GRAB), bottom - TALL..=bottom);
            let held = matches!(self.drag, Drag::MarkerEnd { id, edge: Edge::End } if id == m.id);
            let hot = held || matches!(self.drag, Drag::None) && pointer.is_some_and(|q| grab.contains(q) && self.end_at(q) == Some(m.id));
            let cap = Rect::from_min_max(pos2(to - if hot { 3.0 } else { 2.0 }, bottom - TALL), pos2(to + if hot { 1.0 } else { 0.0 }, bottom));
            p.rect_filled(cap, 0.0, if hot { theme::BRIGHT } else { color });
            if chosen || hot {
                across.rect_filled(Rect::from_x_y_ranges(x..=to, lanes.y_range()), 0.0, theme::faded(color, 0.05));
                theme::vline(&across, to + 0.5, lanes.y_range(), 1.0, theme::faded(color, 0.5));
            }
            ends.push((m.id, grab));
        }
        for i in order {
            let (m, x) = (&markers[i], x_of(&markers[i]));
            if x > ruler.right() || x < ruler.left() - NAME_W - 60.0 {
                continue;
            }
            let tab = Rect::from_min_max(pos2(x, bottom - TALL), pos2(x + markers_ui::tab_width(i + 1), bottom));
            // The name stops at the next flag.
            let room = markers.get(i + 1).map_or(NAME_W, |n| (x_of(n) - tab.right() - 6.0).min(NAME_W));
            let color = color_of(m.color);
            let chosen = st.markers.chosen.contains(&m.id);
            let mut whole = tab;
            if !m.label.is_empty() && room >= 14.0 {
                let name = theme::cut(&p, &m.label, theme::font(theme::TINY), if chosen { theme::BRIGHT } else { color }, room);
                whole.max.x += name.size().x + 6.0;
                // Over the marks of the times.
                p.rect_filled(whole, 1.0, if chosen { theme::PRESSED } else { HEADER_BG });
                // Its band goes on under it.
                let to = whole.right().min(self.x_of(ruler.left(), secs(m.end())).round());
                if m.lasts() && to > whole.left() {
                    let band = Rect::from_min_max(whole.min, pos2(to, bottom));
                    p.rect_filled(band, 0.0, theme::faded(color, if chosen { 0.34 } else { 0.2 }));
                    p.rect_filled(band.with_min_y(bottom - 2.0), 0.0, color);
                }
                p.galley(pos2(tab.right() + 3.0, tab.center().y - name.size().y / 2.0), name, color);
            }
            let hot = matches!(self.drag, Drag::None) && pointer.is_some_and(|q| whole.contains(q));
            if chosen || hot {
                theme::vline(&across, x + 0.5, lanes.y_range(), 1.0, theme::faded(color, if chosen { 0.7 } else { 0.4 }));
            }
            markers_ui::paint_tab(&p, tab, i + 1, m.color, chosen);
            flags.push(Flag { id: m.id, tab, whole });
        }
        crate::robot::spots(flags.iter().map(|f| f.whole).chain(ends.iter().map(|e| e.1)));
        (self.flags, self.ends) = (flags, ends);
    }

    /// The name being typed, on its flag; in sight even if its marker no longer is.
    pub(super) fn name_flag(&self, ui: &mut egui::Ui, st: &mut State, ruler: Rect) {
        let Some(id) = st.naming_marker(Place::Ruler) else { return };
        let Some((n, time)) = st.doc.project.marker_number(id).zip(st.doc.project.marker(id).map(|m| m.time)) else { return };
        let width = 180.0_f32.min(ruler.width());
        let x = (self.x_of(ruler.left(), secs(time)).round() + markers_ui::tab_width(n) + 1.0).clamp(ruler.left(), ruler.right() - width);
        markers_ui::name_field(ui, st, Rect::from_min_max(pos2(x, ruler.bottom() - 21.0), pos2(x + width, ruler.bottom() - 1.0)));
    }

    /// What a flag under the mouse can do.
    pub(super) fn tell_flag(&self, ui: &egui::Ui, st: &State, resp: &egui::Response) {
        match self.drag {
            Drag::Markers { .. } => ui.ctx().set_cursor_icon(CursorIcon::Grabbing),
            Drag::MarkerEnd { .. } => ui.ctx().set_cursor_icon(CursorIcon::ResizeHorizontal),
            _ => {}
        }
        let Some(id) = resp.hover_pos().and_then(|p| self.flag_at(p)).filter(|_| matches!(self.drag, Drag::None)) else { return };
        let edge = resp.hover_pos().and_then(|p| self.edge_taken(&st.doc.project, id, p, ui.input(|i| i.modifiers.alt)));
        ui.ctx().set_cursor_icon(if edge.is_some() { CursorIcon::ResizeHorizontal } else { CursorIcon::PointingHand });
        if let Some(m) = st.doc.project.marker(id).filter(|_| !egui::Popup::is_any_open(ui.ctx())) {
            let what = match (edge, m.lasts()) {
                (Some(Edge::End), true) => tr!("Drag: it ends sooner or later").to_owned(),
                (Some(_), true) => tr!("Drag: it starts sooner or later").to_owned(),
                (_, true) => format!("{}\n{}", tr!("Drag: move it · double-click: its name · right-click: color, delete…"), tr!("Alt + drag: its start alone")),
                (_, false) => format!("{}\n{}", tr!("Drag: move it · double-click: its name · right-click: color, delete…"), tr!("Alt + drag: make it last")),
            };
            let rate = st.doc.project.settings.frame_rate;
            let when = if m.lasts() { format!("{} → {}  ({})", rate.timecode(m.time), rate.timecode(m.end()), rate.timecode(m.length)) } else { rate.timecode(m.time) };
            resp.clone().on_hover_text_at_pointer(format!("{}\n{when}\n{what}", markers_ui::name_of(&st.doc.project, id)));
        }
    }

    /// The markers `ids` follow the mouse, `anchor` at `to` (s) at the most: on a snap point, then on a picture.
    pub(super) fn move_markers(&self, st: &State, ids: &[Id], anchor: Id, to: f64, still: bool, snapping: bool) -> Option<(Project, String)> {
        let mut project = st.doc.baseline().clone();
        let rate = project.settings.frame_rate;
        let (from, length) = project.marker(anchor).map(|m| (m.time, secs(m.length)))?;
        let on = if snapping {
            let points = Self::snap_points(&project, st.cursor, ids);
            // By its start or by its end, the nearest.
            let caught = [self.snap(to, &points), self.snap(to + length, &points).map(|t| t - length)];
            caught.into_iter().flatten().min_by(|a, b| (a - to).abs().total_cmp(&(b - to).abs()))
        } else {
            None
        };
        let to = if still { from } else { snap_to_frame(Time::from_seconds(on.unwrap_or(to).max(0.0)), rate) };
        let by = markers::shift(&mut project, ids, to - from);
        let sign = if by < Time::ZERO { "−" } else { "+" };
        Some((project, format!("{}  ({sign}{})", rate.timecode(from + by), rate.timecode(Time(by.0.abs())))))
    }
}

impl Timeline {
    /// An end of the marker `id` follows the mouse, at `to` (s) at the most.
    pub(super) fn pull_marker(&self, st: &State, id: Id, edge: Edge, to: f64, still: bool, snapping: bool) -> Option<(Project, String)> {
        let mut project = st.doc.baseline().clone();
        let rate = project.settings.frame_rate;
        if !still {
            let on = if snapping { self.snap(to, &Self::snap_points(&project, st.cursor, &[id])) } else { None };
            markers::pull(&mut project, id, edge, snap_to_frame(Time::from_seconds(on.unwrap_or(to).max(0.0)), rate));
        }
        let m = project.marker(id)?;
        let tip = format!("{}  ({})", rate.timecode(if edge == Edge::End { m.end() } else { m.time }), rate.timecode(m.length));
        Some((project, tip))
    }
}

/// The menu of the ruler, away from the flags.
pub(super) fn ruler_menu(ui: &mut egui::Ui, st: &mut State, at: Time) {
    if ui.button(icons::with(icons::FLAG, tr!("Add a marker here"))).clicked() {
        markers_ui::add(st, at);
        ui.close();
    }
    let paste = egui::Button::new(icons::with(icons::PASTE, tr!("Paste here"))).shortcut_text(keys::key_of(Cmd::Paste));
    if st.clips_copied && ui.add(paste).clicked() {
        st.set_cursor(snap_to_frame(at, st.doc.project.settings.frame_rate));
        st.asked = Some(Cmd::Paste);
        ui.close();
    }
}
