//! The flags of the markers, at the bottom of the ruler: a tab with the number, then the name. The mouse
//! chooses them, moves them, names them ([`crate::markers_ui`]); the rest of the ruler moves the cursor.

use super::*;
use crate::markers_ui::{self, Place, color_of};

/// A flag as it is drawn.
#[derive(Clone, Copy, Debug)]
pub(super) struct Flag {
    pub id: Id,
    /// Its number, at the moment of the marker, and its name.
    pub whole: Rect,
}

/// Height of a flag.
const TALL: f32 = 13.0;
/// The longest a name is drawn.
const NAME_W: f32 = 320.0;

impl Timeline {
    /// The flag under the mouse: the one drawn over the others.
    pub(super) fn flag_at(&self, p: Pos2) -> Option<Id> {
        self.flags.iter().rev().find(|f| f.whole.contains(p)).map(|f| f.id)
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
        let mut flags = Vec::new();
        for i in under.into_iter().chain(over) {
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
                p.galley(pos2(tab.right() + 3.0, tab.center().y - name.size().y / 2.0), name, color);
            }
            let hot = matches!(self.drag, Drag::None) && pointer.is_some_and(|q| whole.contains(q));
            if chosen || hot {
                theme::vline(&across, x + 0.5, lanes.y_range(), 1.0, theme::faded(color, if chosen { 0.7 } else { 0.4 }));
            }
            markers_ui::paint_tab(&p, tab, i + 1, m.color, chosen);
            flags.push(Flag { id: m.id, whole });
        }
        crate::robot::spots(flags.iter().map(|f| f.whole));
        self.flags = flags;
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
        if matches!(self.drag, Drag::Markers { .. }) {
            ui.ctx().set_cursor_icon(CursorIcon::Grabbing);
        }
        let Some(id) = resp.hover_pos().and_then(|p| self.flag_at(p)).filter(|_| matches!(self.drag, Drag::None)) else { return };
        ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
        if let Some(m) = st.doc.project.marker(id).filter(|_| !egui::Popup::is_any_open(ui.ctx())) {
            let what = tr!("Drag: move it · double-click: its name · right-click: color, delete…");
            resp.clone().on_hover_text_at_pointer(format!("{}\n{}\n{what}", markers_ui::name_of(&st.doc.project, id), st.doc.project.settings.frame_rate.timecode(m.time)));
        }
    }

    /// The markers `ids` follow the mouse, `anchor` at `to` (s) at the most: on a snap point, then on a picture.
    pub(super) fn move_markers(&self, st: &State, ids: &[Id], anchor: Id, to: f64, still: bool, snapping: bool) -> Option<(Project, String)> {
        let mut project = st.doc.baseline().clone();
        let rate = project.settings.frame_rate;
        let from = project.marker(anchor)?.time;
        let on = if snapping { self.snap(to, &Self::snap_points(&project, st.cursor, ids)) } else { None };
        let to = if still { from } else { snap_to_frame(Time::from_seconds(on.unwrap_or(to).max(0.0)), rate) };
        let by = rveg_engine::markers::shift(&mut project, ids, to - from);
        let sign = if by < Time::ZERO { "−" } else { "+" };
        Some((project, format!("{}  ({sign}{})", rate.timecode(from + by), rate.timecode(Time(by.0.abs())))))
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
