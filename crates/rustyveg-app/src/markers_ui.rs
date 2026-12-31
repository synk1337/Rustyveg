//! The markers in hand: those that are chosen, their name typed where it is read, their color, their menu,
//! and the panel that lists them all. Their flags are on the ruler of the timeline ([`crate::timeline`]);
//! what they are is in [`rveg_engine::markers`].

use eframe::egui::{self, Align2, Color32, Rect, RichText, Sense, Stroke, StrokeKind, pos2, vec2};
use rveg_core::i18n::{self, n_};
use rveg_core::{Time, tr, trn};
use rveg_engine::markers::{self, Edge, MarkerColor};
use rveg_engine::{Id, Marker, Project};

use crate::app::State;
use crate::keys::{self, Cmd};
use crate::timeline::snap_to_frame;
use crate::{icons, theme};

/// Where the name of a marker is typed.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Place {
    /// On its flag.
    Ruler,
    List,
}

#[derive(Debug)]
struct Naming {
    id: Id,
    text: String,
    focused: bool,
    place: Place,
}

#[derive(Default)]
pub struct Markers {
    /// Those that are chosen; nothing else is then.
    pub chosen: Vec<Id>,
    /// The last one clicked: with Shift, everything from it to the next one clicked.
    last: Option<Id>,
    /// Chosen since the last frame.
    fresh: bool,
    naming: Option<Naming>,
    /// What is looked for in the list.
    search: String,
    /// The one the list was last scrolled to, and how far it is scrolled.
    listed: (Option<Id>, f32),
    /// What is being typed in the Properties for this marker: its moment (the start), or how long it lasts (the end).
    typed: Option<(Id, Edge, String)>,
}

impl State {
    /// These markers are chosen, and nothing else.
    pub fn choose_markers(&mut self, ids: Vec<Id>) {
        self.markers.chosen = ids;
        self.markers.fresh = true;
        self.selection.clear();
        self.transitions.ids.clear();
        self.trim_edge = None;
        self.masks.points = Default::default();
        (self.selected_track, self.selected_media, self.selected_bus, self.selected_master) = (None, None, None, false);
    }

    /// A marker is clicked: it alone, with the others (Ctrl), or everything from the last one (Shift).
    pub fn click_marker(&mut self, id: Id, keys: egui::Modifiers) {
        let mut ids = std::mem::take(&mut self.markers.chosen);
        let all = &self.doc.project.markers;
        let place = |id: Id| all.iter().position(|m| m.id == id);
        if keys.ctrl || keys.command {
            match ids.iter().position(|i| *i == id) {
                Some(i) => drop(ids.remove(i)),
                None => ids.push(id),
            }
        } else if let (true, Some(a), Some(b)) = (keys.shift, self.markers.last.filter(|l| ids.contains(l)).and_then(place), place(id)) {
            ids = all[a.min(b)..=a.max(b)].iter().map(|m| m.id).collect();
            return self.choose_markers(ids);
        } else {
            ids = vec![id];
        }
        self.markers.last = Some(id);
        self.choose_markers(ids);
    }

    /// Once a frame: a marker is no longer chosen when it is gone, nor when something else is (`keys`: keyframes
    /// are, in a panel). `true`: they are no longer, instead.
    pub fn settle_markers(&mut self, keys: bool) -> bool {
        let fresh = std::mem::take(&mut self.markers.fresh);
        if self.markers.naming.as_ref().is_some_and(|n| self.doc.project.marker(n.id).is_none()) {
            self.markers.naming = None;
        }
        // Another one was clicked while the moment of this one was being typed: it goes there.
        if let Some((id, edge, text)) = self.markers.typed.take_if(|t| self.markers.chosen != [t.0]) {
            retime(self, id, edge, &text);
        }
        if self.markers.chosen.is_empty() {
            return false;
        }
        let other = !self.selection.is_empty() || !self.transitions.ids.is_empty() || self.selected_track.is_some() || self.selected_media.is_some() || self.selected_bus.is_some() || self.selected_master;
        if other || (keys && !fresh) {
            self.markers.chosen.clear();
            return false;
        }
        let p = &self.doc.project;
        self.markers.chosen.retain(|id| p.marker(*id).is_some());
        keys && fresh
    }

    /// The name of this marker is to be typed there.
    pub fn name_marker(&mut self, id: Id, place: Place) {
        if let Some(m) = self.doc.project.marker(id) {
            self.markers.naming = Some(Naming { id, text: m.label.clone(), focused: false, place });
        }
    }

    /// The marker whose name is being typed there.
    pub fn naming_marker(&self, place: Place) -> Option<Id> {
        self.markers.naming.as_ref().filter(|n| n.place == place).map(|n| n.id)
    }
}

/// "Marker 3 · Intro".
pub fn name_of(p: &Project, id: Id) -> String {
    let (Some(m), Some(n)) = (p.marker(id), p.marker_number(id)) else { return String::new() };
    if m.label.is_empty() { tr!("Marker {n}", n = n) } else { format!("{} · {}", tr!("Marker {n}", n = n), m.label) }
}

pub fn color_of(color: MarkerColor) -> Color32 {
    match color {
        MarkerColor::Yellow => theme::MARK,
        MarkerColor::Orange => Color32::from_rgb(246, 150, 84),
        MarkerColor::Red => theme::BAD,
        MarkerColor::Pink => Color32::from_rgb(242, 138, 196),
        MarkerColor::Purple => theme::BUS,
        MarkerColor::Blue => Color32::from_rgb(112, 168, 255),
        MarkerColor::Green => theme::GOOD,
        MarkerColor::White => Color32::from_rgb(222, 225, 232),
    }
}

/// The tab of a flag, with its number.
pub fn paint_tab(painter: &egui::Painter, tab: Rect, n: usize, color: MarkerColor, chosen: bool) {
    painter.rect_filled(tab, 1.0, color_of(color));
    painter.text(tab.center(), Align2::CENTER_CENTER, n.to_string(), theme::digits(theme::TINY), theme::FIELD);
    if chosen {
        painter.rect_stroke(tab, 1.0, Stroke::new(1.5, Color32::WHITE), StrokeKind::Outside);
    }
}

/// Width of the tab for the number `n`.
pub fn tab_width(n: usize) -> f32 {
    7.0 + 6.0 * n.to_string().len() as f32
}

// ---- What is done to them ------------------------------------------------------------------------

/// A marker on the picture at `at`. There is one already: its name is typed, unless the project is playing.
pub fn add(st: &mut State, at: Time) {
    let at = snap_to_frame(at, st.doc.project.settings.frame_rate);
    if let Some(id) = st.doc.project.marker_at(at).map(|m| m.id) {
        if !st.playing {
            st.name_marker(id, Place::Ruler);
        }
        return;
    }
    let mut id = Id::default();
    st.doc.edit(n_("Add marker"), |p| id = p.add_marker(Marker::new(at, "")));
    let n = st.doc.project.marker_number(id).unwrap_or(1);
    st.status = tr!("Marker {n} added  ·  {key} again: give it a name", n = n, key = keys::said(Cmd::Marker));
}

/// A marker that lasts as long as `region`; the one that starts there already takes its length.
pub fn add_over(st: &mut State, (from, to): (Time, Time)) {
    let rate = st.doc.project.settings.frame_rate;
    let (from, to) = (snap_to_frame(from, rate), snap_to_frame(to, rate));
    let mut id = st.doc.project.marker_at(from).map(|m| m.id);
    st.doc.edit(n_("Add marker"), |p| {
        let own = *id.get_or_insert_with(|| p.add_marker(Marker::new(from, "")));
        markers::pull(p, own, Edge::End, to);
    });
    if let Some(id) = id {
        st.choose_markers(vec![id]);
        st.name_marker(id, Place::Ruler);
    }
}

/// Deletes the markers that are chosen.
pub fn remove(st: &mut State) {
    let ids = std::mem::take(&mut st.markers.chosen);
    if !ids.is_empty() {
        st.doc.edit(n_("Delete marker"), |p| markers::remove(p, &ids));
        st.status = trn!("{n} marker deleted", "{n} markers deleted", ids.len());
    }
}

/// Moves the markers that are chosen by about `by`: by a picture at least.
pub fn nudge(st: &mut State, by: Time) {
    let ids = st.markers.chosen.clone();
    let rate = st.doc.project.settings.frame_rate;
    let Some(from) = ids.first().and_then(|id| st.doc.project.marker(*id)).map(|m| m.time) else { return };
    let step = if by < Time::ZERO { by.min(Time::ZERO - rate.frame_duration()) } else { by.max(rate.frame_duration()) };
    let to = snap_to_frame((from + step).max(Time::ZERO), rate);
    st.doc.edit(n_("Move marker"), |p| {
        markers::shift(p, &ids, to - from);
    });
}

/// The moment typed for this marker, or how long it lasts (nothing: it marks a moment), if it is one.
fn retime(st: &mut State, id: Id, edge: Edge, text: &str) {
    let typed = crate::app::parse_time(text, st.doc.project.settings.frame_rate);
    match edge {
        Edge::Start => typed.into_iter().for_each(|to| move_to(st, id, to)),
        Edge::End => {
            let length = if text.trim().is_empty() { Some(Time::ZERO) } else { typed };
            if let (Some(length), Some(from)) = (length, st.doc.project.marker(id).map(|m| m.time)) {
                last_until(st, id, from + length.max(Time::ZERO));
            }
        }
    }
}

/// This marker lasts until `to`.
fn last_until(st: &mut State, id: Id, to: Time) {
    let to = snap_to_frame(to, st.doc.project.settings.frame_rate);
    if st.doc.project.marker(id).is_some_and(|m| m.end() != to.max(m.time)) {
        st.doc.edit(n_("Length of a marker"), |p| markers::pull(p, id, Edge::End, to));
    }
}

/// "3.5 s", "1 min 05 s".
pub fn lasts_for(length: Time) -> String {
    let s = length.seconds();
    if s < 9.95 { tr!("{n} s", n = i18n::decimal(s, 1)) } else { crate::export_queue::duration(s) }
}

fn move_to(st: &mut State, id: Id, to: Time) {
    let to = snap_to_frame(to.max(Time::ZERO), st.doc.project.settings.frame_rate);
    if let Some(from) = st.doc.project.marker(id).map(|m| m.time).filter(|t| *t != to) {
        st.doc.edit(n_("Move marker"), |p| {
            markers::shift(p, &[id], to - from);
        });
    }
}

fn paint(st: &mut State, color: MarkerColor) {
    let ids = st.markers.chosen.clone();
    st.doc.edit(n_("Color of a marker"), |p| markers::paint(p, &ids, color));
}

fn choose_all(st: &mut State) {
    let ids = st.doc.project.markers.iter().map(|m| m.id).collect();
    st.choose_markers(ids);
}

// ---- Pieces of the interface ---------------------------------------------------------------------

/// The field for the name being typed, at `rect`, on the marker it is that of.
pub fn name_field(ui: &mut egui::Ui, st: &mut State, rect: Rect) {
    let Some(n) = st.markers.naming.as_mut() else { return };
    let hint = RichText::new(tr!("Its name")).color(theme::FAINT);
    let field = ui.put(rect, egui::TextEdit::singleline(&mut n.text).hint_text(hint).font(theme::font(theme::SMALL)).margin(vec2(4.0, 1.0)));
    if !n.focused {
        n.focused = true;
        field.request_focus();
        theme::choose_all(ui, field.id, &n.text);
        return;
    }
    if !field.lost_focus() {
        return;
    }
    let Some(n) = st.markers.naming.take() else { return };
    let text = n.text.trim().to_owned();
    if !ui.input(|i| i.key_pressed(egui::Key::Escape)) && st.doc.project.marker(n.id).is_some_and(|m| m.label != text) {
        st.doc.edit(n_("Rename marker"), |p| p.markers.iter_mut().filter(|m| m.id == n.id).for_each(|m| m.label.clone_from(&text)));
    }
}

/// A square for each color; `now`: the one it is.
fn colors(ui: &mut egui::Ui, now: Option<MarkerColor>) -> Option<MarkerColor> {
    let mut picked = None;
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 3.0;
        for color in MarkerColor::ALL {
            if crate::labels_ui::square(ui, Some(color), now == Some(color)) {
                picked = Some(color);
            }
        }
    });
    picked
}

/// The color they all have.
fn common_color(st: &State) -> Option<MarkerColor> {
    let mut all = st.markers.chosen.iter().filter_map(|id| st.doc.project.marker(*id)).map(|m| m.color);
    let first = all.next()?;
    all.all(|c| c == first).then_some(first)
}

/// The menu of the markers that are chosen, opened there.
pub fn menu(ui: &mut egui::Ui, st: &mut State, place: Place) {
    let ids = st.markers.chosen.clone();
    if ids.is_empty() {
        return ui.close();
    }
    if let [id] = ids[..] {
        if ui.add(egui::Button::new(icons::with(icons::PENCIL, tr!("Rename"))).shortcut_text(tr!("double-click"))).clicked() {
            st.name_marker(id, place);
            ui.close();
        }
    }
    if let Some(color) = colors(ui, common_color(st)) {
        paint(st, color);
        ui.close();
    }
    ui.separator();
    if let [id] = ids[..] {
        if ui.button(tr!("Move it to the cursor")).clicked() {
            move_to(st, id, st.cursor);
            ui.close();
        }
    }
    lengths(ui, st, &ids);
    if ids.len() < st.doc.project.markers.len() && ui.button(tr!("Choose all the markers")).clicked() {
        choose_all(st);
        ui.close();
    }
    let delete = icons::with(icons::TRASH, trn!("Delete this marker", "Delete these {n} markers", ids.len()));
    if ui.add(egui::Button::new(delete).shortcut_text(keys::key_of(Cmd::Delete))).clicked() {
        remove(st);
        ui.close();
    }
}

/// The entries of the menu for how long they last.
fn lengths(ui: &mut egui::Ui, st: &mut State, ids: &[Id]) {
    let known: Vec<(Time, Time)> = ids.iter().filter_map(|id| st.doc.project.marker(*id)).map(|m| (m.time, m.end())).collect();
    if let ([id], [(from, to)]) = (ids, &known[..]) {
        if ui.add_enabled(st.cursor > *from && st.cursor != *to, egui::Button::new(tr!("Make it last until the cursor"))).clicked() {
            last_until(st, *id, st.cursor);
            ui.close();
        }
    }
    if ui.button(trn!("Make it last until the next marker", "Make each one last until the next marker", ids.len())).clicked() {
        st.doc.edit(n_("Length of a marker"), |p| markers::until_next(p, ids));
        ui.close();
    }
    let lasting = known.iter().any(|(from, to)| to > from);
    if ui.add_enabled(lasting, egui::Button::new(tr!("Mark a moment only"))).clicked() {
        st.doc.edit(n_("Length of a marker"), |p| markers::shorten(p, ids));
        ui.close();
    }
    let all = known.iter().copied().reduce(|a, b| (a.0.min(b.0), a.1.max(b.1))).filter(|(from, to)| to > from);
    if let Some(all) = all {
        if ui.button(tr!("Render region = this passage")).on_hover_text(tr!("To play it alone, or to export it")).clicked() {
            st.region = Some(all);
            st.use_region();
            ui.close();
        }
    }
}

/// The settings of the markers that are chosen (Properties).
pub fn settings(ui: &mut egui::Ui, st: &mut State) -> Option<&'static str> {
    let ids = st.markers.chosen.clone();
    let rate = st.doc.project.settings.frame_rate;
    let mut changed = None;
    if let [id] = ids[..] {
        let (Some(n), Some((at, length))) = (st.doc.project.marker_number(id), st.doc.project.marker(id).map(|m| (m.time, m.length))) else { return None };
        theme::title(ui, icons::FLAG, &tr!("Marker {n}", n = n), "");
        let mut done = None;
        theme::grid(ui, "marker", |ui| {
            theme::name(ui, tr!("Name"));
            if let Some(m) = st.doc.project.markers.iter_mut().find(|m| m.id == id) {
                if ui.add(egui::TextEdit::singleline(&mut m.label).desired_width(ui.available_width())).changed() {
                    changed = Some(n_("Rename marker"));
                }
            }
            ui.end_row();
            let lasting = if length > Time::ZERO { rate.timecode(length) } else { String::new() };
            for (edge, now) in [(Edge::Start, rate.timecode(at)), (Edge::End, lasting)] {
                let (name, tip) = match edge {
                    Edge::Start => (i18n::trc("moment of a marker", "At"), tr!("A timecode, or minutes and seconds: 1:30")),
                    Edge::End => (i18n::trc("how long a marker is", "Lasts"), tr!("How long what it marks goes on; empty: it marks a moment")),
                };
                theme::name(ui, name);
                let mut text = st.markers.typed.as_ref().filter(|t| (t.0, t.1) == (id, edge)).map_or(now, |t| t.2.clone());
                let hint = RichText::new(if edge == Edge::End { tr!("a moment") } else { "" }).color(theme::FAINT);
                let field = ui.add(egui::TextEdit::singleline(&mut text).hint_text(hint).font(theme::digits(theme::BODY)).desired_width(110.0)).on_hover_text(tip);
                if field.has_focus() {
                    st.markers.typed = Some((id, edge, text));
                } else if st.markers.typed.take_if(|t| (t.0, t.1) == (id, edge)).is_some() && !ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                    done = Some((edge, text));
                }
                ui.end_row();
            }
        });
        if let Some((edge, text)) = done {
            retime(st, id, edge, &text);
        }
    } else {
        theme::title(ui, icons::FLAG, &trn!("{n} marker", "{n} markers", ids.len()), "");
        ui.label(theme::note(tr!("Drag one of their flags to move them together.")));
    }
    let now = common_color(st);
    let color = theme::row(ui, tr!("Color"), "", |ui| colors(ui, now));
    if let Some(color) = color {
        paint(st, color);
    }
    ui.add_space(6.0);
    theme::flow(ui, |ui| {
        if let [id] = ids[..] {
            if ui.button(tr!("Go to marker")).clicked() {
                if let Some(t) = st.doc.project.marker(id).map(|m| m.time) {
                    st.set_cursor(t);
                }
            }
            if ui.button(tr!("Move it to the cursor")).clicked() {
                move_to(st, id, st.cursor);
            }
        }
        if ui.add(egui::Button::new(icons::with(icons::TRASH, tr!("Delete")))).on_hover_text(keys::with_key(tr!("Delete"), Cmd::Delete)).clicked() {
            remove(st);
        }
        all_of_them(ui, st);
    });
    changed
}

/// The button of the panel that lists them.
pub fn all_of_them(ui: &mut egui::Ui, st: &mut State) {
    let n = st.doc.project.markers.len();
    if ui.button(icons::with(icons::FLAG, tr!("All the markers ({n})", n = n))).on_hover_text(keys::with_key(tr!("List of the markers"), Cmd::ShowMarkers)).clicked() {
        st.show_tab(crate::dock::Tab::Markers);
    }
}

// ---- The panel -----------------------------------------------------------------------------------

/// Does the marker `m`, number `n`, answer to `looked` (in lower case)?
fn answers(m: &Marker, n: usize, looked: &str) -> bool {
    looked.is_empty() || m.label.to_lowercase().contains(looked) || n.to_string() == looked
}

/// All the markers, in their order: one is chosen and gone to with a click.
pub fn show(ui: &mut egui::Ui, st: &mut State) {
    ui.horizontal(|ui| {
        let width = theme::beside(ui, 3);
        theme::search(ui, &mut st.markers.search, tr!("Find a marker"), width);
        if theme::tool(ui, icons::PLUS, keys::with_key(tr!("Add a marker at the cursor"), Cmd::Marker)).clicked() {
            add(st, st.cursor);
        }
        if theme::tool_if(ui, !st.markers.chosen.is_empty(), icons::TRASH, false, keys::with_key(tr!("Delete the chosen markers"), Cmd::Delete)).clicked() {
            remove(st);
        }
        crate::export_words::copy_button(ui, st);
    });
    ui.add_space(4.0);
    let looked = st.markers.search.trim().to_lowercase();
    let all = &st.doc.project.markers;
    if all.is_empty() {
        return theme::empty(ui, icons::FLAG, &tr!("{key} puts a marker at the cursor, even while playing.", key = keys::said(Cmd::Marker)));
    }
    let rows: Vec<(usize, Id)> = all.iter().enumerate().filter(|(i, m)| answers(m, i + 1, &looked)).map(|(i, m)| (i + 1, m.id)).collect();
    if rows.is_empty() {
        ui.label(theme::note(tr!("No marker has this name.")));
        return;
    }
    // The one the cursor has passed last.
    let here = all.iter().rev().find(|m| m.time <= st.cursor).map(|m| m.id);
    let numbers = tab_width(all.len());
    let height = theme::ROW + 1.0;
    ui.spacing_mut().item_spacing.y = 0.0;
    let mut area = egui::ScrollArea::vertical().id_salt("markers").auto_shrink(false);
    // The one chosen elsewhere comes into sight.
    let wanted = st.markers.last.filter(|id| st.markers.chosen.contains(id));
    let (listed, offset) = st.markers.listed;
    if wanted != listed
        && let Some(i) = rows.iter().position(|r| Some(r.1) == wanted)
    {
        let (y, tall) = (i as f32 * height, ui.available_height());
        if y < offset || y + height > offset + tall {
            area = area.vertical_scroll_offset((y - tall / 2.0).max(0.0));
        }
    }
    let naming = st.naming_marker(Place::List);
    let out = area.show_rows(ui, height, rows.len(), |ui, range| {
        for &(n, id) in &rows[range] {
            let (row, resp) = ui.allocate_exact_size(vec2(ui.available_width(), height), Sense::click());
            let Some(m) = st.doc.project.marker(id) else { continue };
            let chosen = st.markers.chosen.contains(&id);
            let p = ui.painter_at(row.expand(2.0));
            if chosen || resp.hovered() || resp.context_menu_opened() {
                p.rect_filled(row, theme::ROUND, if chosen { theme::CHOSEN } else { theme::HOVER });
            }
            if here == Some(id) {
                p.rect_filled(Rect::from_min_size(row.min + vec2(0.0, 3.0), vec2(2.0, height - 6.0)), 0.0, theme::CURSOR);
            }
            let tab = Rect::from_center_size(pos2(row.left() + 8.0 + numbers / 2.0, row.center().y), vec2(numbers, 14.0));
            paint_tab(&p, tab, n, m.color, false);
            let time = p.layout_no_wrap(st.doc.project.settings.frame_rate.timecode(m.time), theme::digits(theme::SMALL), if chosen { theme::BRIGHT } else { theme::DIM });
            let x = tab.right() + 8.0;
            let mut name = Rect::from_min_max(pos2(x + time.size().x + 10.0, row.top()), pos2(row.right() - 4.0, row.bottom()));
            if m.lasts() {
                let long = p.layout_no_wrap(lasts_for(m.length), theme::digits(theme::SMALL), theme::DIM);
                name.max.x = (name.max.x - long.size().x - 8.0).max(name.left());
                p.galley(pos2(row.right() - 6.0 - long.size().x, row.center().y - long.size().y / 2.0), long, theme::DIM);
            }
            p.galley(pos2(x, row.center().y - time.size().y / 2.0), time, theme::DIM);
            if naming == Some(id) {
                name_field(ui, st, name.shrink2(vec2(0.0, 1.5)));
                continue;
            }
            let label = theme::cut(&p, &m.label, theme::font(theme::BODY), if chosen { theme::BRIGHT } else { theme::TEXT }, name.width());
            p.galley(pos2(name.left() + 4.0, row.center().y - label.size().y / 2.0), label, theme::TEXT);
            let at = m.time;
            if resp.double_clicked() {
                st.name_marker(id, Place::List);
            } else if resp.clicked() {
                st.click_marker(id, ui.input(|i| i.modifiers));
                st.set_cursor(at);
                st.show_time = Some(at);
            } else if resp.secondary_clicked() && !chosen {
                st.click_marker(id, egui::Modifiers::NONE);
            }
            resp.context_menu(|ui| menu(ui, st, Place::List));
        }
    });
    st.markers.listed = (wanted, out.state.clamped_offset().y);
}
