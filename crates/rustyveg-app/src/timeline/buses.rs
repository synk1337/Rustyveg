//! The buses on the timeline: under the tracks and always in sight, one row for each of those that have an
//! envelope to show, then the master bus. A row has no clips: its volume and its pan along the project, and what it
//! sends to other buses. The same points, the same gestures and the same menus as the envelopes of the tracks,
//! which find the row of a bus by its number ([`super::track_env`]).

use super::*;
use crate::audio_library;
use crate::buses_ui;

/// The number that stands for the master bus: nothing in a project has it.
pub(super) const MASTER: Id = Id(0);
/// Height of a row that has not been changed.
const BUS_H: f32 = 46.0;
/// The line between the tracks and the buses.
const EDGE: f32 = 3.0;
const LANE: Color32 = Color32::from_rgb(34, 31, 42);
/// Where a volume changes nothing.
const LEVEL: Color32 = Color32::from_rgb(48, 45, 57);

/// The rows of the buses, laid out for this frame.
#[derive(Default)]
pub(super) struct Pane {
    rows: Vec<Row>,
    /// All of it, headers included. `None`: nothing to show.
    area: Option<Rect>,
    scroll: f32,
    /// The bus whose lane was right-clicked.
    pub menu: Option<Id>,
}

impl Pane {
    /// Whether `p` is over the buses.
    pub fn holds(&self, p: Pos2) -> bool {
        self.area.is_some_and(|a| a.contains(p))
    }

    pub fn rows(&self) -> &[Row] {
        &self.rows
    }

    pub fn row_at(&self, y: f32) -> Option<&Row> {
        self.rows.iter().find(|r| y >= r.top && y < r.top + r.height)
    }

    /// The lanes of the tracks and of the buses together.
    pub fn foot(&self, lanes: Rect) -> Rect {
        lanes.with_max_y(self.area.map_or(lanes.bottom(), |a| a.bottom()))
    }

    pub fn wheel(&mut self, by: f32) {
        self.scroll -= by;
    }

    /// The part of them in sight, from their top (0 to 1); `None`: all of them.
    fn in_sight(&self, room: f32) -> Option<(f32, f32)> {
        let all: f32 = self.rows.iter().map(|r| r.height).sum();
        (all > room + 0.5).then(|| (self.scroll / all, (self.scroll + room) / all))
    }
}

impl Row {
    /// One of the buses under the tracks: no track of the project, no clips.
    pub(super) fn is_bus(&self) -> bool {
        self.track == usize::MAX
    }
}

/// The bus chosen, the master bus included.
pub(super) fn chosen(st: &State) -> Option<Id> {
    st.selected_bus.filter(|id| st.doc.project.bus(*id).is_some()).or(st.selected_master.then_some(MASTER))
}

pub(super) fn choose(st: &mut State, id: Id) {
    if id == MASTER { st.select_master() } else { st.select_bus(id) }
}

fn target(id: Id) -> audio_library::Target {
    if id == MASTER { audio_library::Target::Master } else { audio_library::Target::Bus(id) }
}

/// The buses that have an envelope to show, in the order of the mixer.
fn with_envelopes(p: &Project) -> Vec<Id> {
    p.buses.iter().map(|b| b.id).chain([MASTER]).filter(|id| !env_shown(p, Kind::Audio, *id).is_empty()).collect()
}

/// The lines of a menu that show the envelopes of a bus on the timeline; without an `id`, those of the master bus.
pub fn envelopes_menu(ui: &mut egui::Ui, st: &mut State, id: Option<Id>) {
    let id = id.unwrap_or(MASTER);
    if let Some((env, on)) = env_entries(ui, &st.doc.project, Kind::Audio, id) {
        set_env_shown(st, Kind::Audio, id, env, on);
        st.status = said_shown(env, on);
    }
}

/// Whether some of the buses are on the timeline.
pub fn buses_shown(st: &State) -> bool {
    !st.hide_buses && !with_envelopes(&st.doc.project).is_empty()
}

/// The buses are on the timeline, or no longer are; the envelopes each shows are kept for the next time. The first
/// time, the volume of all of them.
pub fn show_buses(st: &mut State, on: bool) {
    st.hide_buses = !on;
    if on && with_envelopes(&st.doc.project).is_empty() {
        st.doc.edit(n_("Show the buses on the timeline"), |p| {
            p.buses.iter_mut().for_each(|b| b.show_volume = true);
            p.show_master = true;
        });
    }
    st.status = if on { tr!("The buses are under the tracks: drag a line up or down, double-click it to add a point") } else { tr!("Buses hidden on the timeline (their envelopes still apply)") }.into();
}

impl Timeline {
    /// The rows of the buses, from the top of theirs down; returns the height that they take in `room`.
    pub(super) fn lay_buses(&mut self, st: &State, room: f32) -> f32 {
        self.buses.rows.clear();
        self.buses.area = None;
        if st.hide_buses || !self.show_envs {
            return 0.0;
        }
        let mut y = 0.0;
        for id in with_envelopes(&st.doc.project) {
            let height = self.heights.get(&id).copied().unwrap_or(BUS_H);
            self.buses.rows.push(Row { kind: Kind::Audio, track: usize::MAX, id, top: y, height });
            y += height;
        }
        if y == 0.0 {
            return 0.0;
        }
        // The tracks keep half of the room.
        let height = (y + EDGE).min((room * 0.5).max(MIN_TRACK_H)).round();
        self.buses.scroll = self.buses.scroll.clamp(0.0, y + EDGE - height);
        height
    }

    /// Where they are on the screen, in `area`.
    pub(super) fn place_buses(&mut self, area: Rect) {
        if self.buses.rows.is_empty() {
            return;
        }
        self.buses.area = Some(area);
        let top = area.top() + EDGE - self.buses.scroll;
        self.buses.rows.iter_mut().for_each(|r| r.top += top);
    }

    /// The row an envelope is drawn on: that of a track, or of a bus.
    pub(super) fn env_row(&self, p: &Project, rows: &[Row], env: TrackEnv, track: Id) -> Option<Row> {
        let track = if env == TrackEnv::Clip { edit::locate(p, track).map(|l| track_id(p, l.kind, l.track))? } else { track };
        rows.iter().chain(&self.buses.rows).find(|r| r.id == track).copied()
    }

    /// The rows of the buses, headers and envelopes. `hover`: what is under the mouse.
    pub(super) fn show_buses(&mut self, ui: &mut egui::Ui, st: &mut State, painter: &egui::Painter, lane_left: f32, hover: Option<Hit>) {
        let Some(area) = self.buses.area else { return };
        let inside = area.with_min_y(area.top() + EDGE);
        let lanes = inside.with_min_x(lane_left);
        painter.rect_filled(area, 0.0, theme::BG);
        painter.hline(area.x_range(), area.top() + 1.0, Stroke::new(1.0, theme::faded(theme::BUS, 0.6)));
        let lane_painter = painter.with_clip_rect(lanes);
        let head_painter = painter.with_clip_rect(inside.with_max_x(lane_left));
        let rows = self.buses.rows.clone();
        let clip = ui.clip_rect();
        ui.set_clip_rect(clip.intersect(inside));
        for row in rows.iter().filter(|r| r.top + r.height > inside.top() && r.top < inside.bottom()) {
            self.bus_header(ui, st, row, &head_painter, area.left(), lane_left);
        }
        ui.set_clip_rect(clip);
        let (step, _) = ruler_steps(st.doc.project.settings.frame_rate, self.px_per_sec);
        let heard = st.doc.project.heard_buses();
        for row in &rows {
            let r = Rect::from_min_max(pos2(lane_left, row.top), pos2(area.right(), row.top + row.height - 1.0));
            if r.bottom() < inside.top() || r.top() > inside.bottom() {
                continue;
            }
            lane_painter.rect_filled(r, 0.0, LANE);
            for k in (self.scroll / step).ceil() as i64..=((self.scroll + r.width() as f64 / self.px_per_sec as f64) / step).floor() as i64 {
                theme::vline(&lane_painter, self.x_of(lane_left, k as f64 * step), r.y_range(), 1.0, Color32::from_white_alpha(9));
            }
            let p = &st.doc.project;
            let (top, bottom) = env_band(row);
            if env_shown(p, row.kind, row.id).iter().any(|e| !matches!(e, TrackEnv::Pan | TrackEnv::Depth)) {
                lane_painter.hline(r.x_range(), env_y(TrackEnv::Volume, 0.0, top, bottom).round(), Stroke::new(1.0, LEVEL));
            }
            // How much lower it is while someone speaks.
            if let (Some(b), Some(lowered)) = (p.bus(row.id).filter(|b| b.show_volume), st.ducking.lowered.of(row.id)) {
                self.paint_fall(&lane_painter, (top, bottom), (r.left().max(self.x_of(lane_left, 0.0)), r.right()), lane_left, &|t| b.volume_db.value_at(t), &[lowered]);
            }
            self.paint_track_envs(&lane_painter, p, row, lane_left, hover);
            if row.id != MASTER && !heard.contains(&row.id) {
                let muted = routes::path(&p.buses, Some(row.id)).any(|b| b.muted);
                lane_painter.rect_filled(r, 0.0, Color32::from_black_alpha(120));
                lane_painter.text(pos2(lane_left + 8.0, r.bottom() - 7.0), Align2::LEFT_BOTTOM, if muted { tr!("Muted") } else { tr!("Not soloed") }, theme::font(theme::SMALL), theme::WARN);
            }
        }
        // Some are out of sight: the wheel over the headers brings them.
        if let Some((from, to)) = self.buses.in_sight(inside.height()) {
            let bar = Rect::from_min_max(pos2(area.right() - 5.0, inside.top() + from * inside.height()), pos2(area.right() - 2.0, inside.top() + to * inside.height()));
            painter.rect_filled(bar, 1.5, theme::PRESSED);
        }
        // An effect held over a bus: where it would go.
        if let Some(p) = ui.ctx().pointer_hover_pos().filter(|p| inside.contains(*p))
            && egui::DragAndDrop::payload::<Payload>(ui.ctx()).is_some_and(|b| matches!(*b, Payload::AudioFx(_)))
            && let Some(row) = self.buses.row_at(p.y)
        {
            let r = Rect::from_min_max(pos2(area.left(), row.top), pos2(area.right(), row.top + row.height - 1.0));
            painter.with_clip_rect(inside).rect_stroke(r, 0.0, Stroke::new(1.0, theme::MARK), StrokeKind::Inside);
        }
    }

    /// The header of a bus: as that of a track.
    fn bus_header(&mut self, ui: &mut egui::Ui, st: &mut State, row: &Row, painter: &egui::Painter, left: f32, lane_left: f32) {
        let id = row.id;
        let r = Rect::from_min_max(pos2(left, row.top), pos2(lane_left - 1.0, row.top + row.height - 1.0));
        let painter = &painter.with_clip_rect(r.intersect(painter.clip_rect()));
        let selected = chosen(st) == Some(id);
        let p = &st.doc.project;
        let bus = p.bus(id);
        let name = track_name(p, Kind::Audio, id);
        let (muted, solo) = bus.map_or((false, false), |b| (b.muted, b.solo));
        let fx = bus.map_or(p.master_fx.len(), |b| b.fx.len());
        let (volume, pan) = bus.map_or((&p.master_volume_db, 0.0), |b| (&b.volume_db, b.pan.value_at(st.cursor)));
        let volume = format!("{:+.1}", volume.value_at(st.cursor));
        let detail = if pan.abs() < 0.005 { tr!("{volume} dB", volume = volume) } else { tr!("{volume} dB   {pan}", volume = volume, pan = crate::mixer::balance_text(pan)) };
        let to = bus.and_then(|b| p.bus(b.bus?)).map(|b| (b.id, b.name.clone()));

        painter.rect_filled(r, 0.0, if selected { HEADER_SEL } else { HEADER_BG });
        painter.rect_filled(Rect::from_min_size(r.min, vec2(3.0, r.height())), 0.0, if selected { theme::BUS } else { theme::faded(theme::BUS, 0.75) });
        let column = r.left() + 29.0;
        painter.text(pos2(r.left() + 16.0, r.top() + 15.0), Align2::CENTER_CENTER, icons::SPEAKER, theme::font(12.0), if selected { TEXT } else { DIM });
        let uid = ui.scope_id().with(("bus row", id));
        // The whole header first: what is on it comes in front of it.
        let resp = ui.interact(r, uid, Sense::click());

        let solo_btn = Rect::from_min_size(pos2(r.right() - 30.0, r.top() + 6.0), vec2(24.0, 18.0));
        let mute_btn = solo_btn.translate(vec2(-28.0, 0.0));
        // The master bus has neither.
        let fx_btn = if bus.is_some() { mute_btn.translate(vec2(-28.0, 0.0)) } else { solo_btn };
        let mut flag = None;
        if bus.is_some() {
            let sresp = ui.interact(solo_btn, uid.with("s"), Sense::click()).on_hover_text(tr!("Solo: only the tracks of this bus play"));
            theme::small_key(painter, solo_btn, "S", solo.then_some(theme::SOLO), sresp.hovered());
            let mresp = ui.interact(mute_btn, uid.with("m"), Sense::click()).on_hover_text(tr!("Mute: nothing of what goes to the bus is heard"));
            theme::small_key(painter, mute_btn, "M", muted.then_some(theme::MUTE), mresp.hovered());
            flag = if sresp.clicked() { Some(true) } else { mresp.clicked().then_some(false) };
        }
        let fresp = ui.interact(fx_btn, uid.with("fx"), Sense::click()).on_hover_text(tr!("Effects of the bus (opens the Effects panel)"));
        theme::small_key(painter, fx_btn, "FX", (fx > 0).then_some(theme::FX), fresp.hovered());

        let room = fx_btn.left() - 4.0 - column;
        let named = Rect::from_min_max(pos2(column - 5.0, r.top() + 5.0), pos2(column + room, r.top() + 26.0));
        if self.naming.as_ref().is_none_or(|n| n.0 != id) {
            let title = theme::cut(painter, &name, theme::bold(13.0), if selected { theme::BRIGHT } else { TEXT }, room);
            painter.galley(pos2(column, r.top() + 15.0 - title.size().y / 2.0), title, TEXT);
        } else if let Some(Some(new)) = tracks::name_field(ui, &mut self.naming, id, named) {
            st.doc.edit(n_("Rename a bus"), |p| p.bus_mut(id).into_iter().for_each(|b| b.name.clone_from(&new)));
        }
        if r.height() >= 43.0 {
            let y = r.top() + 35.0;
            let detail = theme::cut(painter, &detail, theme::font(theme::SMALL), DIM, r.right() - 6.0 - column);
            painter.galley(pos2(column, y - detail.size().y / 2.0), detail.clone(), DIM);
            let mut end = column + detail.size().x;
            if let Some(tip) = crate::duck_ui::mark(&st.doc.project, id) {
                let place = Rect::from_center_size(pos2(end + 13.0, y), vec2(16.0, 16.0));
                let resp = ui.interact(place, uid.with("lowered"), Sense::click()).on_hover_cursor(CursorIcon::PointingHand);
                painter.text(place.center(), Align2::CENTER_CENTER, icons::LOWERED, theme::font(12.0), if resp.hovered() { theme::BRIGHT } else { theme::BUS });
                if resp.on_hover_text(tip).clicked() {
                    crate::duck_ui::show(st, id);
                }
                end += 18.0;
            }
            if let Some((to, name)) = to.filter(|_| r.right() - end > 40.0) {
                let text = theme::cut(painter, &icons::with(icons::ARROW_RIGHT, &name), theme::font(theme::SMALL), theme::BUS, r.right() - 16.0 - end);
                let place = Rect::from_min_size(pos2(r.right() - 6.0 - text.size().x, y - text.size().y / 2.0), text.size());
                painter.galley(place.min, text, theme::BUS);
                let resp = ui.interact(place.expand(2.0), uid.with("to"), Sense::click()).on_hover_cursor(CursorIcon::PointingHand);
                if resp.on_hover_text(tr!("Goes to the bus “{name}”: click to see it in the mixer", name = name)).clicked() {
                    st.select_bus(to);
                    st.show_tab(Tab::Mixer);
                }
            }
        }

        // The buses hold on to the foot of the timeline: the edge that changes the height of one is above it.
        let grip = Rect::from_min_max(pos2(r.left(), r.top() - 3.0), pos2(r.right(), r.top() + 4.0));
        let gresp = ui.interact(grip, uid.with("height"), Sense::click_and_drag()).on_hover_cursor(CursorIcon::ResizeVertical);
        if gresp.hovered() || gresp.dragged() {
            painter.hline(r.x_range(), r.top() + 1.0, Stroke::new(2.0, theme::ACCENT));
        }
        crate::grip::point(&gresp);
        if gresp.drag_started() {
            let y0 = ui.input(|i| i.pointer.press_origin()).map_or(r.top(), |p| p.y);
            self.resizing = Some((id, row.height, y0));
        }
        if gresp.dragged()
            && let (Some((held, h0, y0)), Some(p)) = (self.resizing, gresp.interact_pointer_pos())
            && held == id
        {
            self.heights.insert(id, (h0 + y0 - p.y).clamp(MIN_TRACK_H, MAX_TRACK_H).round());
        }
        if gresp.drag_stopped() {
            self.resizing = None;
        }
        if gresp.double_clicked() {
            self.heights.remove(&id);
        }

        if let Some(solo) = flag {
            buses_ui::toggle(st, id, solo, false);
        } else if fresp.clicked() {
            choose(st, id);
            st.fx_target = Some(if id == MASTER { FxTarget::Master } else { FxTarget::Bus(id) });
            st.show_tab(Tab::Fx);
        } else if resp.double_clicked() && id != MASTER {
            self.naming = Some((id, name.clone(), false));
        } else if resp.clicked() {
            choose(st, id);
        }
        resp.context_menu(|ui| self.bus_menu(ui, st, id));
        if resp.hovered() && self.naming.is_none() {
            resp.on_hover_ui(|ui| {
                ui.label(theme::strong(&name));
                ui.label(buses_ui::coming(&st.doc.project, id).unwrap_or_else(|| if id == MASTER { tr!("All that is heard goes through it").to_owned() } else { tr!("Nothing goes to it yet").to_owned() }));
            });
        }
    }

    /// The menu of a bus on the timeline.
    pub(super) fn bus_menu(&mut self, ui: &mut egui::Ui, st: &mut State, id: Id) {
        envelopes_menu(ui, st, Some(id));
        ui.separator();
        if st.doc.project.bus(id).is_some() {
            if ui.button(tr!("Rename")).clicked() {
                self.naming = Some((id, track_name(&st.doc.project, Kind::Audio, id), false));
                ui.close();
            }
            buses_ui::ways_menu(ui, st, id, &[id], true);
            ui.separator();
        }
        if ui.button(tr!("Show in the mixer")).clicked() {
            choose(st, id);
            st.show_tab(Tab::Mixer);
            ui.close();
        }
        if ui.button(theme::entry(&format!("{}\t{}", tr!("Hide the buses"), keys::key_of(Cmd::ToggleBuses)))).on_hover_text(tr!("Their envelopes still apply")).clicked() {
            show_buses(st, false);
            ui.close();
        }
    }

    /// Something dropped on a bus: an audio effect goes through it, nothing else has its place there.
    pub(super) fn drop_on_bus(&mut self, st: &mut State, p: Pos2, payload: &Payload) {
        let Some(id) = self.buses.row_at(p.y).map(|r| r.id) else { return };
        if let Payload::AudioFx(pick) = payload {
            choose(st, id);
            audio_library::apply(st, &target(id), pick);
        } else {
            st.status = tr!("A bus has no clips: only audio effects are dropped on it").into();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::Hand;
    use super::*;
    use rveg_core::ParamValue;
    use rveg_engine::buses::{make, send};

    /// The demo project with a bus for its first sounds and one that gets a part of the others, both shown.
    fn hand() -> (Hand, [Id; 2]) {
        let mut h = Hand::new();
        let mut ids = [MASTER; 2];
        h.st.doc.edit("Buses", |p| {
            let tracks: Vec<Id> = p.audio_tracks.iter().map(|t| t.id).collect();
            ids = [make(p, &tracks[..1], "Voices"), make(p, &[], "Reverb")];
            send(p, &tracks[1..], ids[1]);
        });
        show_buses(&mut h.st, true);
        h.frame(vec![]);
        (h, ids)
    }

    impl Hand {
        fn bus(&self, id: Id) -> Row {
            *self.t.buses.rows().iter().find(|r| r.id == id).expect("in sight")
        }

        /// On the line of `env` of a bus, at `t` seconds.
        fn on_line(&self, id: Id, env: TrackEnv, t: f64) -> Pos2 {
            let (top, bottom) = env_band(&self.bus(id));
            let v = track_env(&self.st.doc.project, Kind::Audio, id, env).unwrap().value_at(Time::from_seconds(t));
            pos2(self.t.x_of(self.t.geom.as_ref().unwrap().lane_left, t), env_y(env, v, top, bottom))
        }

        fn drag(&mut self, from: Pos2, by: Vec2) {
            self.time += 1.0;
            self.press(from);
            self.to(from + by / 2.0);
            self.to(from + by);
            self.button(from + by, false);
            self.frame(vec![]);
        }
    }

    #[test]
    fn the_line_of_a_bus_is_dragged_as_that_of_a_track() {
        let (mut h, [voices, reverb]) = hand();
        assert_eq!(h.t.buses.rows().iter().map(|r| r.id).collect::<Vec<_>>(), [voices, reverb, MASTER]);
        let at = h.on_line(voices, TrackEnv::Volume, 1.0);
        h.drag(at, vec2(0.0, 12.0));
        let volume = |h: &Hand, id: Id| track_env(&h.st.doc.project, Kind::Audio, id, TrackEnv::Volume).unwrap().clone();
        let v = volume(&h, voices);
        assert!(v.is_constant() && v.keys()[0].value < -6.0, "{:?}", v.keys());
        assert_eq!(h.st.doc.history.undo_label(), Some(TrackEnv::Volume.undo_label()));
        // The master bus too, and nothing else moved.
        let at = h.on_line(MASTER, TrackEnv::Volume, 1.0);
        h.drag(at, vec2(0.0, -4.0));
        assert!(volume(&h, MASTER).keys()[0].value > -1.0 && volume(&h, reverb).keys()[0].value == 0.0);
        h.st.doc.undo();
        h.st.doc.undo();
        assert_eq!(volume(&h, voices).keys()[0].value, 0.0);
    }

    #[test]
    fn a_double_click_adds_a_point_and_a_click_chooses_the_bus() {
        let (mut h, [voices, reverb]) = hand();
        for t in [1.0, 2.0] {
            let at = h.on_line(voices, TrackEnv::Volume, t);
            h.click(at);
            h.button(at, true);
            h.button(at, false);
            h.frame(vec![]);
        }
        let keys: Vec<f64> = h.st.doc.project.buses[0].volume_db.keys().iter().map(|k| secs(k.time)).collect();
        assert!(keys.len() == 3 && keys[0] == 0.0 && (keys[1] - 1.0).abs() < 0.02 && (keys[2] - 2.0).abs() < 0.02, "{keys:?}");
        assert!(h.st.selection.is_empty(), "a bus is no clip");
        // Between its two points, that part only.
        h.t.env_sel.clear();
        let at = h.on_line(voices, TrackEnv::Volume, 2.5);
        h.drag(at, vec2(0.0, 10.0));
        let v = &h.st.doc.project.buses[0].volume_db;
        assert!(v.value_at(Time::from_seconds(0.5)) == 0.0 && v.value_at(Time::from_seconds(3.0)) < -4.0, "{:?}", v.keys());
        // Beside the line: the bus, and the cursor goes there.
        let row = h.bus(reverb);
        let at = pos2(h.on_line(reverb, TrackEnv::Volume, 1.5).x, row.top + row.height - 4.0);
        h.click(at);
        assert_eq!(h.st.selected_bus, Some(reverb));
        assert!((secs(h.st.cursor) - 1.5).abs() < 0.02);
    }

    #[test]
    fn the_keys_of_a_track_act_on_the_bus_chosen() {
        let (mut h, [voices, _]) = hand();
        choose(&mut h.st, voices);
        let shown = |h: &Hand| env_shown(&h.st.doc.project, Kind::Audio, voices);
        toggle_envelope(&mut h.st, true);
        assert_eq!(shown(&h), [TrackEnv::Volume, TrackEnv::Pan]);
        toggle_envelope(&mut h.st, false);
        assert_eq!(shown(&h), [TrackEnv::Pan]);
        h.st.doc.edit("Pan", |p| p.buses[0].pan = Envelope::from_keys([(0.0, 0.5), (2.0, -0.5)].map(|k| Keyframe::at(k.0, k.1, Curve::Linear))));
        remove_envelope(&mut h.st, true);
        assert!(shown(&h).is_empty() && h.st.doc.project.buses[0].pan.is_constant());
        // The master bus has a volume only.
        choose(&mut h.st, MASTER);
        toggle_envelope(&mut h.st, true);
        assert!(h.st.doc.project.show_master);
        toggle_envelope(&mut h.st, false);
        assert!(!h.st.doc.project.show_master);
    }

    #[test]
    fn they_are_put_away_and_come_back_as_they_were() {
        let (mut h, [voices, reverb]) = hand();
        choose(&mut h.st, reverb);
        toggle_envelope(&mut h.st, true);
        h.st.doc.edit("Hide", |p| p.buses[0].show_volume = false);
        let rows = |h: &mut Hand| {
            h.frame(vec![]);
            h.t.buses.rows().iter().map(|r| r.id).collect::<Vec<_>>()
        };
        assert_eq!(rows(&mut h), [reverb, MASTER]);
        let tracks = h.t.geom.as_ref().unwrap().lanes.height();
        let before = h.st.doc.history.len();
        show_buses(&mut h.st, false);
        assert!(rows(&mut h).is_empty() && !buses_shown(&h.st));
        assert!(h.t.geom.as_ref().unwrap().lanes.height() > tracks + 80.0, "the tracks take their room");
        show_buses(&mut h.st, true);
        assert_eq!((rows(&mut h), h.st.doc.history.len()), (vec![reverb, MASTER], before));
        assert_eq!(env_shown(&h.st.doc.project, Kind::Audio, reverb), [TrackEnv::Volume, TrackEnv::Pan]);
        // An envelope asked for brings them back.
        show_buses(&mut h.st, false);
        choose(&mut h.st, voices);
        toggle_envelope(&mut h.st, false);
        assert_eq!(rows(&mut h), [voices, reverb, MASTER]);
    }

    #[test]
    fn what_is_sent_has_its_line_on_the_track_and_its_points_are_taken_with_the_others() {
        let (mut h, [_, reverb]) = hand();
        let track = h.st.doc.project.audio_tracks[1].id;
        let env = TrackEnv::Send(reverb);
        assert!(!env_shown(&h.st.doc.project, Kind::Audio, track).contains(&env));
        set_env_shown(&mut h.st, Kind::Audio, track, env, true);
        assert_eq!(env_shown(&h.st.doc.project, Kind::Audio, track), [env]);
        h.st.doc.edit("Points", |p| {
            for (id, env) in [(track, env), (reverb, TrackEnv::Volume)] {
                let e = track_env_mut(p, Kind::Audio, id, env).unwrap();
                edit::add_key_keeping_value(e, Time::from_seconds(1.0));
                edit::add_key_keeping_value(e, Time::from_seconds(2.0));
            }
        });
        h.t.select_all_env_points(&mut h.st);
        // Each with the one it starts with, that of the two other buses included.
        assert_eq!(h.t.env_sel.len(), 8);
        h.t.delete_env_points(&mut h.st);
        let p = &h.st.doc.project;
        assert!(buses_ui::sent(p, track, reverb).unwrap().level_db.is_constant() && p.buses[1].volume_db.is_constant());
        assert_eq!(p.audio_tracks[1].sends[0].level_db.value_at(Time::ZERO), rveg_engine::buses::FIRST_DB);
    }

    #[test]
    fn an_effect_dropped_on_a_bus_that_gets_parts_gives_only_what_it_adds() {
        let (mut h, [voices, reverb]) = hand();
        let pick = || Payload::AudioFx(audio_library::Pick { chain: vec![rveg_core::PluginRef::new("rveg.reverb", Default::default())], name: "Reverb".into() });
        for id in [voices, reverb, MASTER] {
            let row = h.bus(id);
            h.t.drop_on_bus(&mut h.st, pos2(300.0, row.top + 5.0), &pick());
        }
        let p = &h.st.doc.project;
        let dry = |fx: &rveg_core::PluginRef| match fx.params.get("dry") {
            Some(ParamValue::Float(e)) => Some(e.value_at(Time::ZERO)),
            _ => None,
        };
        assert_eq!((p.buses[0].fx.len(), dry(&p.buses[0].fx[0])), (1, None));
        assert_eq!((p.buses[1].fx.len(), dry(&p.buses[1].fx[0])), (1, Some(0.0)));
        assert_eq!(p.master_fx.last().map(dry), Some(None));
        assert_eq!(h.st.fx_target, Some(FxTarget::Master));
    }

    #[test]
    fn the_edge_above_a_bus_changes_its_height_and_the_others_stay_where_they_are() {
        let (mut h, [_, reverb]) = hand();
        let (row, master) = (h.bus(reverb), h.bus(MASTER));
        h.drag(pos2(60.0, row.top), vec2(0.0, -20.0));
        assert_eq!((h.bus(reverb).height, h.bus(MASTER).top), (row.height + 20.0, master.top));
        assert_eq!(h.bus(reverb).top, row.top - 20.0);
    }
}
