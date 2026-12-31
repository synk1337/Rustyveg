//! Audio mixer: one strip per audio track, one per bus, and the master bus.
//!
//! Each strip has a volume fader (in dB, at the cursor instant if the volume is animated;
//! double-click: 0 dB), a stereo VU meter with peak hold and a clipping indicator
//! (click to clear it), pan, mute / solo and access to its effects. The levels
//! come from the mix actually played (see `Playback::take_levels`).
//!
//! The buses stay in sight beside the master bus while the tracks scroll. As soon as there is one,
//! each track and each bus shows where it goes, and a click there sends it elsewhere; the + beside it
//! sends a part of it to a bus besides ([`crate::buses_ui`]). Each part has its level under it, a bar
//! that is dragged. A strip is held by its name: a bus takes another place among the others, a track
//! goes to the bus it is dropped on. An audio effect dropped on a strip goes into its chain.

use std::time::Instant;

use rveg_core::i18n::n_;
use rveg_core::tr;
use rveg_core::Envelope;
use rveg_engine::edit::Kind;
use rveg_engine::{Id, Levels, Project};
use eframe::egui::{self, Align2, Color32, CursorIcon, Rect, Sense, Stroke, StrokeKind, pos2, vec2};

use crate::app::{FxTarget, Payload, State};
use crate::audio_library::{self, Target};
use crate::buses_ui::{self, Part, To};
use crate::dock::Tab;
use crate::hand::{self, Grip};
use crate::inspector::half_frame;
use crate::timeline::tracks::{Naming, name_field};
use crate::{icons, theme};

/// Silence shown (below it: VU meter off).
pub(crate) const FLOOR_DB: f32 = -60.0;
pub(crate) const TOP_DB: f32 = 12.0;
/// Needle fall, in dB per second.
const DECAY_DB_S: f32 = 24.0;
/// Peak hold duration.
const HOLD_S: f32 = 1.5;

/// Scale shared by the fader and the VU meter: (dB, position 0 bottom .. 1 top). Finer
/// around 0 dB, as on a console.
const SCALE: [(f32, f32); 9] = [(-60.0, 0.0), (-40.0, 0.15), (-30.0, 0.26), (-20.0, 0.40), (-12.0, 0.54), (-6.0, 0.66), (0.0, 0.78), (6.0, 0.9), (12.0, 1.0)];

/// Pan in short form: "Center", "L 74" (left), "R 30" (right).
pub(crate) fn balance_text(pan: f32) -> String {
    if pan.abs() < 0.005 {
        tr!("Center").to_owned()
    } else if pan < 0.0 {
        tr!("L {value}", value = format!("{:.0}", -pan * 100.0))
    } else {
        tr!("R {value}", value = format!("{:.0}", pan * 100.0))
    }
}

/// Position (0..1) of a level in dB (also used by the timeline's volume envelope).
pub(crate) fn pos_of(db: f32) -> f32 {
    if db <= FLOOR_DB {
        return 0.0;
    }
    for w in SCALE.windows(2) {
        let ((d0, p0), (d1, p1)) = (w[0], w[1]);
        if db <= d1 {
            return p0 + (db - d0) / (d1 - d0) * (p1 - p0);
        }
    }
    1.0
}

/// Level in dB of a position (0..1).
pub(crate) fn db_of(pos: f32) -> f32 {
    let pos = pos.clamp(0.0, 1.0);
    for w in SCALE.windows(2) {
        let ((d0, p0), (d1, p1)) = (w[0], w[1]);
        if pos <= p1 {
            return d0 + (pos - p0) / (p1 - p0) * (d1 - d0);
        }
    }
    TOP_DB
}

fn to_db(peak: f32) -> f32 {
    if peak <= 1e-6 { -120.0 } else { 20.0 * peak.log10() }
}

fn db_text(db: f32) -> String {
    if db <= FLOOR_DB - 0.05 { "−∞".into() } else { format!("{db:+.1}").replace('-', "−") }
}

/// Needle of a channel: displayed level, held peak.
#[derive(Clone, Copy)]
struct Needle {
    level: f32,
    hold: f32,
    held_at: Instant,
}

struct Meter {
    key: Option<Id>,
    /// Of its two sides, or of the six speakers.
    needles: Vec<Needle>,
    clip: bool,
}

impl Meter {
    fn new(key: Option<Id>) -> Meter {
        Meter { key, needles: vec![Needle { level: -120.0, hold: -120.0, held_at: Instant::now() }; 2], clip: false }
    }

    fn feed(&mut self, peak: &[f32], dt: f32, now: Instant) {
        self.needles.resize(peak.len(), Needle { level: -120.0, hold: -120.0, held_at: now });
        for (n, p) in self.needles.iter_mut().zip(peak) {
            let db = to_db(*p);
            n.level = if db >= n.level { db } else { (n.level - DECAY_DB_S * dt).max(db) };
            if db >= n.hold || now.duration_since(n.held_at).as_secs_f32() > HOLD_S {
                n.hold = db.max(n.level);
                n.held_at = now;
            }
            // Beyond 0 dBFS, the output clips (it is clipped at the sound card).
            self.clip |= *p > 1.0;
        }
    }

    fn active(&self) -> bool {
        self.needles.iter().any(|n| n.level > FLOOR_DB - 10.0 || n.hold > FLOOR_DB - 10.0)
    }

    fn hold_db(&self) -> f32 {
        self.needles.iter().fold(-120.0, |m, n| m.max(n.hold))
    }
}

pub struct Mixer {
    meters: Vec<Meter>,
    last: Instant,
    /// The name of a track or of a bus being typed.
    naming: Naming,
    /// The strip held by its name.
    held: Option<Strip>,
    /// Where the strips of the buses are, at the last picture.
    places: Vec<(Id, Rect)>,
    /// Lines kept in each strip for the parts it sends: as many everywhere, so that the faders are side by side.
    lines: usize,
}

impl Default for Mixer {
    fn default() -> Self {
        Mixer { meters: vec![Meter::new(None)], last: Instant::now(), naming: None, held: None, places: Vec::new(), lines: 0 }
    }
}

/// What a strip changes.
#[derive(Clone, Copy, PartialEq)]
enum Strip {
    Track(usize, Id),
    Bus(Id),
    Master,
}

impl Strip {
    fn id(self) -> Option<Id> {
        match self {
            Strip::Track(_, id) | Strip::Bus(id) => Some(id),
            Strip::Master => None,
        }
    }

    fn fx(self) -> FxTarget {
        match self {
            Strip::Track(_, id) => FxTarget::AudioTrack(id),
            Strip::Bus(id) => FxTarget::Bus(id),
            Strip::Master => FxTarget::Master,
        }
    }

    fn target(self) -> Target {
        match self {
            Strip::Track(_, id) => Target::Track(id),
            Strip::Bus(id) => Target::Bus(id),
            Strip::Master => Target::Master,
        }
    }

    fn volume(self, p: &mut Project) -> Option<&mut Envelope<f32>> {
        match self {
            Strip::Track(i, _) => p.audio_tracks.get_mut(i).map(|t| &mut t.volume_db),
            Strip::Bus(id) => p.bus_mut(id).map(|b| &mut b.volume_db),
            Strip::Master => Some(&mut p.master_volume_db),
        }
    }

    fn pan(self, p: &mut Project) -> Option<&mut Envelope<f32>> {
        match self {
            Strip::Track(i, _) => p.audio_tracks.get_mut(i).map(|t| &mut t.pan),
            Strip::Bus(id) => p.bus_mut(id).map(|b| &mut b.pan),
            Strip::Master => None,
        }
    }
}

/// Height of the square that places a sound around who listens.
const SQUARE_H: f32 = 54.0;

/// Height of the line of a part that is sent.
const PART_H: f32 = 15.0;

/// Width of a strip, and the least one when that makes them all fit; the space after it.
const STRIP_W: f32 = 84.0;
const LEAST_W: f32 = 74.0;
const GAP: f32 = 4.0;

impl Mixer {
    /// New peaks (every frame, even with the mixer hidden); `true` if a VU meter is still moving.
    pub fn update(&mut self, levels: &Levels) -> bool {
        let now = Instant::now();
        let dt = now.duration_since(self.last).as_secs_f32().min(0.25);
        self.last = now;
        for m in &mut self.meters {
            match m.key {
                // The six of a home cinema: they go down too once nothing is heard.
                None if levels.around.is_some() || m.needles.len() == 6 => m.feed(&levels.around.unwrap_or_default(), dt, now),
                None => m.feed(&levels.master, dt, now),
                Some(id) => m.feed(&levels.track(id), dt, now),
            }
        }
        for (id, peak) in &levels.tracks {
            if !self.meters.iter().any(|m| m.key == Some(*id)) {
                let mut m = Meter::new(Some(*id));
                m.feed(peak, dt, now);
                self.meters.push(m);
            }
        }
        self.meters.iter().any(Meter::active)
    }

    fn meter(&mut self, key: Option<Id>) -> &mut Meter {
        if let Some(i) = self.meters.iter().position(|m| m.key == key) {
            &mut self.meters[i]
        } else {
            self.meters.push(Meter::new(key));
            self.meters.last_mut().expect("just added")
        }
    }

    pub fn show(&mut self, ui: &mut egui::Ui, st: &mut State) {
        let area = ui.available_rect_before_wrap();
        ui.allocate_rect(area, Sense::hover());
        if area.height() < 120.0 || area.width() < 90.0 {
            ui.painter().text(area.center(), Align2::CENTER_CENTER, tr!("Enlarge the panel"), theme::font(12.0), theme::DIM);
            return;
        }
        let master_w = 104.0;
        let master = Rect::from_min_max(pos2(area.right() - master_w, area.top()), area.max);
        // A bus just made: its name is typed at once.
        if let Some(id) = st.name_bus.take() {
            self.rename(&st.doc.project, id);
        }
        // The parts sent take the room that the faders can spare.
        let p = &st.doc.project;
        let most = p.audio_tracks.iter().map(|t| t.sends.len()).chain(p.buses.iter().map(|b| b.sends.len())).max().unwrap_or(0);
        self.lines = most.min(((area.height() - 230.0) / PART_H).max(0.0) as usize);
        self.places.clear();
        // The buses beside the master bus, on half the panel at most; before them, the key that adds one.
        let all: Vec<Id> = st.doc.project.buses.iter().map(|b| b.id).collect();
        let adder_w = if area.width() > 220.0 { 24.0 } else { 0.0 };
        let room = master.left() - area.left() - adder_w - 2.0;
        let step = (room / (all.len() + st.doc.project.audio_tracks.len()).max(1) as f32).floor();
        let step = if step >= LEAST_W + GAP { step.min(STRIP_W + GAP) } else { STRIP_W + GAP };
        let wanted = all.len() as f32 * step;
        let fits = wanted + st.doc.project.audio_tracks.len() as f32 * step <= room;
        let buses_w = if fits { wanted } else { wanted.min((room / 2.0).max(step).min(room)) };
        let buses = Rect::from_min_max(pos2(master.left() - buses_w, area.top()), pos2(master.left(), area.bottom()));
        let adder = Rect::from_min_max(pos2(buses.left() - adder_w, area.top()), pos2(buses.left(), area.bottom()));
        let tracks = Rect::from_min_max(area.min, pos2(adder.left() - 2.0, area.bottom()));
        if adder_w > 0.0 {
            let key = Rect::from_min_size(pos2(adder.left(), adder.top() + 1.0), vec2(20.0, 20.0));
            let resp = ui.interact(key, egui::Id::unique("rveg_mixer_new_bus"), Sense::click());
            theme::small_key(ui.painter(), key, icons::PLUS, None, resp.hovered());
            if resp.on_hover_text(tr!("New bus: one volume and the same effects for several tracks. The audio tracks chosen go to it at once")).clicked() {
                buses_ui::create(st);
            }
            ui.painter().vline(adder.left() + 9.5, (key.bottom() + 5.0)..=adder.bottom(), Stroke::new(1.0, theme::LINE));
        }
        if buses_w > 0.0 {
            let mut child = ui.new_child(egui::UiBuilder::new().max_rect(buses).id_salt("rveg_mixer_buses"));
            egui::ScrollArea::horizontal().id_salt("rveg_mixer_buses_scroll").auto_shrink(false).show(&mut child, |ui| {
                let h = ui.available_height();
                let (row, _) = ui.allocate_exact_size(vec2(step * all.len() as f32, h), Sense::hover());
                for (i, id) in all.iter().enumerate() {
                    let r = Rect::from_min_size(pos2(row.left() + i as f32 * step, row.top()), vec2(step - GAP, h));
                    if self.naming.as_ref().is_some_and(|n| n.0 == *id && !n.2) {
                        ui.scroll_to_rect(r, None);
                    }
                    self.places.push((*id, r.intersect(buses)));
                    self.strip(ui, st, r, Strip::Bus(*id));
                }
            });
        }
        // Track strips: horizontal scrolling if there are many.
        let n = st.doc.project.audio_tracks.len();
        let mut child = ui.new_child(egui::UiBuilder::new().max_rect(tracks).id_salt("rveg_mixer_pistes"));
        egui::ScrollArea::horizontal().id_salt("rveg_mixer_scroll").auto_shrink(false).show(&mut child, |ui| {
            let h = ui.available_height();
            let (row, _) = ui.allocate_exact_size(vec2(step * n as f32, h), Sense::hover());
            for i in 0..n {
                // One less, if a strip before this one took it away.
                let Some(id) = st.doc.project.audio_tracks.get(i).map(|t| t.id) else { break };
                let r = Rect::from_min_size(pos2(row.left() + i as f32 * step, row.top()), vec2(step - GAP, h));
                self.strip(ui, st, r, Strip::Track(i, id));
            }
            if n == 0 {
                ui.painter().text(tracks.center(), Align2::CENTER_CENTER, tr!("No audio tracks"), theme::font(12.0), theme::DIM);
            }
        });
        self.strip(ui, st, master, Strip::Master);
        self.carry(ui, st);
    }

    /// The strip held by its name follows the mouse, and goes where it is let go.
    fn carry(&mut self, ui: &egui::Ui, st: &mut State) {
        let Some(held) = self.held else { return };
        let (pointer, down, escape, part) = ui.input(|i| (i.pointer.latest_pos(), i.pointer.primary_down(), i.key_pressed(egui::Key::Escape), i.modifiers.ctrl || i.modifiers.command));
        let (Some(p), Some(id), false) = (pointer, held.id(), escape) else {
            self.held = None;
            return;
        };
        let painter = ui.ctx().layer_painter(egui::LayerId::new(egui::Order::Tooltip, egui::Id::unique("rveg_mixer_held")));
        let picked = st.picked_tracks();
        let ids = if picked.contains(&id) { picked } else { vec![id] };
        let mut text = crate::duck_ui::name_of(&st.doc.project, id);
        // What happens once it is let go here.
        type Act = Box<dyn FnOnce(&mut State)>;
        let mut drop: Option<Act> = None;
        match held {
            // Among the other buses, where the line is.
            Strip::Bus(_) => {
                let others: Vec<Rect> = self.places.iter().filter(|b| b.0 != id && b.1.is_positive()).map(|b| b.1).collect();
                let hidden = self.places.iter().filter(|b| b.0 != id).take_while(|b| !b.1.is_positive()).count();
                let at = others.iter().filter(|r| r.center().x < p.x).count();
                if let Some(x) = others.get(at).map(|r| r.left() - GAP / 2.0).or_else(|| others.last().map(|r| r.right() + GAP / 2.0)) {
                    painter.vline(x, others[0].y_range(), Stroke::new(2.0, theme::MARK));
                    drop = Some(Box::new(move |st| buses_ui::place(st, id, hidden + at)));
                }
            }
            // To the bus under it.
            _ => {
                if let Some((bus, r)) = self.places.iter().find(|b| b.1.contains(p)).copied() {
                    let name = st.doc.project.bus(bus).map_or("", |b| b.name.as_str());
                    text = if part { tr!("A part of it to “{name}”", name = name) } else { tr!("To “{name}”  ·  Ctrl: only a part of it", name = name) };
                    painter.rect_stroke(r, theme::ROUND, Stroke::new(1.0, theme::MARK), StrokeKind::Inside);
                    drop = Some(Box::new(move |st| if part { buses_ui::part(st, &ids, Part::To(bus)) } else { buses_ui::send(st, &ids, To::Bus(bus)) }));
                }
            }
        }
        if down {
            ui.ctx().set_cursor_icon(CursorIcon::Grabbing);
            theme::dragged_at(&painter, p + vec2(14.0, 10.0), &icons::with(if matches!(held, Strip::Bus(_)) { icons::SPEAKER } else { icons::TRACKS }, text));
            return;
        }
        self.held = None;
        if let Some(drop) = drop {
            drop(st);
        }
    }

    /// The name of a track or of a bus is to be typed.
    fn rename(&mut self, p: &Project, id: Id) {
        let track = p.audio_tracks.iter().find(|t| t.id == id).map(|t| &t.name);
        self.naming = track.or(p.bus(id).map(|b| &b.name)).map(|name| (id, name.clone(), false));
    }

    /// The menu of a track, of a bus or of the master bus.
    fn strip_menu(&mut self, resp: &egui::Response, st: &mut State, which: Strip, ids: &[Id]) {
        // A track with those chosen with it, or the bus.
        let all = if ids.is_empty() { which.id().into_iter().collect() } else { ids.to_vec() };
        resp.context_menu(|ui| {
            if let Some(id) = which.id()
                && ui.button(tr!("Rename")).clicked()
            {
                self.rename(&st.doc.project, id);
                ui.close();
            }
            if ui.button(tr!("FX…")).clicked() {
                st.fx_target = Some(which.fx());
                st.show_tab(Tab::Fx);
                ui.close();
            }
            ui.separator();
            if !matches!(which, Strip::Track(..)) {
                crate::timeline::envelopes_menu(ui, st, which.id());
            }
            if let Some(id) = which.id() {
                if let Strip::Bus(_) = which {
                    ui.separator();
                }
                buses_ui::ways_menu(ui, st, id, &all, false);
            }
        });
    }

    fn strip(&mut self, ui: &mut egui::Ui, st: &mut State, r: Rect, which: Strip) {
        let painter = ui.painter().with_clip_rect(r.intersect(ui.clip_rect()));
        let salt = match which {
            Strip::Track(_, id) => ("piste", id.0),
            Strip::Bus(id) => ("bus", id.0),
            Strip::Master => ("maitre", 0),
        };
        let uid = egui::Id::unique(("rveg_mixer", salt));
        // Those it acts with: all the tracks chosen, if it is one of them.
        let picked = st.picked_tracks();
        let selected = match which {
            Strip::Track(_, id) => picked.contains(&id),
            Strip::Bus(id) => st.selected_bus == Some(id),
            Strip::Master => st.selected_master,
        };
        // The whole strip first: what is on it comes in front of it.
        let back = ui.interact(r, uid.with("strip"), Sense::click());
        let brought = back.dnd_hover_payload::<Payload>().is_some_and(|p| matches!(*p, Payload::AudioFx(_)));
        painter.rect_filled(r, theme::ROUND, theme::BAR);
        if selected || brought {
            painter.rect_stroke(r, theme::ROUND, Stroke::new(1.0, if brought { theme::MARK } else { theme::ACCENT }), StrokeKind::Inside);
        }
        if brought
            && let Some(payload) = back.dnd_release_payload::<Payload>()
            && let Payload::AudioFx(pick) = &*payload
        {
            audio_library::apply(st, &which.target(), pick);
        }
        let ids: Vec<Id> = match which {
            Strip::Track(_, id) if !picked.contains(&id) => vec![id],
            Strip::Track(..) => picked,
            Strip::Bus(id) => vec![id],
            Strip::Master => Vec::new(),
        };

        let cursor = st.cursor;
        let rate = st.doc.project.settings.frame_rate;
        let p = &st.doc.project;
        let (name, accent, volume, pan, muted, solo, fx) = match which {
            Strip::Track(i, _) => {
                let t = &p.audio_tracks[i];
                (format!("{}  {}", i + 1, t.name), theme::AUDIO, t.volume_db.value_at(cursor), Some(t.pan.value_at(cursor)), t.muted, t.solo, !t.fx.is_empty())
            }
            Strip::Bus(id) => {
                let Some(b) = p.bus(id) else { return };
                (b.name.clone(), theme::BUS, b.volume_db.value_at(cursor), Some(b.pan.value_at(cursor)), b.muted, b.solo, !b.fx.is_empty())
            }
            Strip::Master => (tr!("Master").to_owned(), theme::MARK, p.master_volume_db.value_at(cursor), None, false, false, !p.master_fx.is_empty()),
        };
        // Held while the project plays: where the hand has them.
        let (volume, pan) = (hand::value(ui, uid.with("fader")).unwrap_or(volume), pan.map(|pan| hand::value(ui, uid.with("pan")).unwrap_or(pan)));

        // ---- Header: name (click: chosen; double-click: another name) ----
        let head = Rect::from_min_size(r.min, vec2(r.width(), 20.0));
        painter.rect_filled(Rect::from_min_size(r.min, vec2(r.width(), 2.0)), egui::CornerRadius { nw: 3, ne: 3, sw: 0, se: 0 }, accent);
        if let Some(id) = which.id().filter(|id| self.naming.as_ref().is_some_and(|n| n.0 == *id)) {
            if let Some(Some(name)) = name_field(ui, &mut self.naming, id, head.shrink2(vec2(2.0, 0.0)).translate(vec2(0.0, 2.0))) {
                st.doc.edit(n_("Rename"), |p| match which {
                    Strip::Track(i, _) => p.audio_tracks[i].name = name,
                    _ => p.bus_mut(id).into_iter().for_each(|b| b.name.clone_from(&name)),
                });
            }
        } else {
            // What goes down while someone speaks has its mark, before the name.
            let mark = which.id().and_then(|id| Some((id, crate::duck_ui::mark(&st.doc.project, id)?)));
            let room = head.with_min_x(head.left() + if mark.is_some() { 16.0 } else { 0.0 });
            let shown = theme::cut(&painter, &name, theme::bold(12.0), theme::BRIGHT, room.width() - 8.0);
            painter.galley(room.center() + vec2(0.0, 2.0) - shown.size() / 2.0, shown, theme::BRIGHT);
            if let Some(id) = which.id() {
                let tip = match which {
                    Strip::Bus(id) => format!("{name}\n{}\n{}", buses_ui::coming(&st.doc.project, id).unwrap_or_else(|| tr!("Nothing comes to it yet: the arrow of a track sends it there, the + beside it only a part").to_owned()), tr!("Drag: another place")),
                    _ if st.doc.project.buses.is_empty() => name.clone(),
                    _ => format!("{name}\n{}", tr!("Drag it onto a bus: it goes there (Ctrl: only a part of it)")),
                };
                let resp = ui.interact(head, uid.with("nom"), Sense::click_and_drag()).on_hover_text(tip);
                if resp.drag_started_by(egui::PointerButton::Primary) {
                    self.held = Some(which);
                }
                if resp.double_clicked() {
                    self.rename(&st.doc.project, id);
                } else if resp.clicked() || back.clicked() {
                    match which {
                        Strip::Track(i, _) => {
                            st.selected_track = Some((Kind::Audio, i));
                            st.selection.clear();
                            st.selected_media = None;
                        }
                        _ => st.select_bus(id),
                    }
                }
                self.strip_menu(&resp.union(back), st, which, &ids);
                if let Some((id, tip)) = mark {
                    let place = Rect::from_center_size(pos2(head.left() + 11.0, head.center().y + 2.0), vec2(16.0, 16.0));
                    let resp = ui.interact(place, uid.with("lowered"), Sense::click()).on_hover_cursor(CursorIcon::PointingHand);
                    painter.text(place.center(), Align2::CENTER_CENTER, icons::LOWERED, theme::font(12.0), if resp.hovered() { theme::BRIGHT } else { theme::BUS });
                    if resp.on_hover_text(tip).clicked() {
                        crate::duck_ui::show(st, id);
                    }
                }
            } else {
                let resp = ui.interact(head, uid.with("nom"), Sense::click()).on_hover_text(tr!("Everything goes through it last. Click for its settings"));
                if resp.clicked() || back.clicked() {
                    st.select_master();
                }
            }
        }

        // ---- Buttons: FX, M, S ----
        let mut y = head.bottom() + 3.0;
        let bw = 22.0;
        let buttons: &[(&str, bool, Color32)] = match which {
            Strip::Track(..) | Strip::Bus(_) => &[("FX", fx, theme::FX), ("M", muted, theme::MUTE), ("S", solo, theme::SOLO)],
            Strip::Master => &[("FX", fx, theme::FX)],
        };
        let total = buttons.len() as f32 * bw + (buttons.len() as f32 - 1.0) * 3.0;
        let mut x = r.center().x - total / 2.0;
        for &(label, on, color) in buttons {
            let b = Rect::from_min_size(pos2(x, y), vec2(bw, 17.0));
            let tip = match label {
                "FX" => tr!("FX (opens the Effects panel)"),
                "M" => tr!("Mute"),
                _ if matches!(which, Strip::Bus(_)) => tr!("Solo: only the tracks of this bus play"),
                _ => tr!("Solo: only soloed audio tracks play"),
            };
            let resp = ui.interact(b, uid.with(label), Sense::click()).on_hover_text(tip);
            theme::small_key(&painter, b, label, on.then_some(color), resp.hovered());
            if resp.clicked() {
                match (label, which) {
                    ("FX", _) => {
                        st.fx_target = Some(which.fx());
                        st.show_tab(Tab::Fx);
                    }
                    (_, Strip::Bus(id)) => buses_ui::toggle(st, id, label == "S", false),
                    ("M", Strip::Track(i, _)) => {
                        st.doc.edit(n_("Mute track"), |p| p.audio_tracks[i].muted ^= true);
                    }
                    ("S", Strip::Track(i, _)) => {
                        st.doc.edit(n_("Solo"), |p| p.audio_tracks[i].solo ^= true);
                    }
                    _ => {}
                }
            }
            x += bw + 3.0;
        }
        y += 21.0;

        // ---- The level the whole comes out at ----
        if which == Strip::Master && r.height() >= 150.0 {
            let row = Rect::from_min_size(pos2(r.left() + 6.0, y - 1.0), vec2(r.width() - 12.0, 15.0));
            let tall = r.height() >= 230.0;
            if crate::loud_ui::chip(ui, st, row, !tall, uid.with("loudness")) {
                crate::loud_ui::show(st);
            }
            y += if r.height() < 170.0 { 16.0 } else { 19.0 };
            // How loud it is while it plays, where the other strips have their pan and what they send.
            if tall {
                if crate::loud_ui::live(ui, st, row.translate(vec2(0.0, 17.0)).with_max_y(row.top() + 17.0 + 2.0 * PART_H), PART_H, uid.with("live")) {
                    crate::loud_ui::show(st);
                }
                y += 2.0 * PART_H + 2.0;
            }
        }

        // In a low panel the fader comes first: no name under the pan, and only the levels that have
        // their name.
        let low = r.height() < 170.0;

        // ---- Where it goes, once there is a bus, and what buses get a part of ----
        if let Some(id) = which.id().filter(|_| !st.doc.project.buses.is_empty() && r.height() >= 150.0) {
            let p = &st.doc.project;
            let row = Rect::from_min_size(pos2(r.left() + 6.0, y - 1.0), vec2(r.width() - 12.0, 15.0));
            let (row, plus) = (row.with_max_x(row.right() - 17.0), row.with_min_x(row.right() - 15.0));
            let first = p.audio_tracks.iter().find(|t| t.id == id).map_or_else(|| p.bus(id).and_then(|b| b.bus), |t| t.bus);
            let bus = first.and_then(|to| p.bus(to)).map(|b| b.name.as_str());
            let resp = ui.interact(row, uid.with("to"), Sense::click());
            let color = if resp.hovered() { theme::BRIGHT } else if bus.is_some() { theme::BUS } else { theme::DIM };
            painter.rect_filled(row, theme::ROUND, if resp.hovered() { theme::HOVER } else { theme::FIELD });
            let text = theme::cut(&painter, &icons::with(icons::ARROW_RIGHT, bus.unwrap_or(tr!("Master"))), theme::font(theme::TINY), color, row.width() - 6.0);
            painter.galley(row.center() - text.size() / 2.0, text, color);
            let resp = resp.on_hover_text(tr!("Where its sound goes: {name}. Click to send it to a bus", name = bus.unwrap_or(tr!("the master bus"))));
            let to = egui::Popup::menu(&resp).show(|ui| buses_ui::menu(ui, p, &ids)).and_then(|r| r.inner);
            // The parts it sends; where there is no room for all, how many are left.
            let sends: Vec<(Id, String)> = p.sends(id).unwrap_or_default().iter().map(|s| (s.to, crate::duck_ui::name_of(p, s.to))).collect();
            let shown = sends.len().min(self.lines);
            let left = sends.len() - shown;
            let resp = ui.interact(plus, uid.with("part"), Sense::click());
            let label = if left > 0 { left.to_string() } else { icons::PLUS.to_owned() };
            theme::small_key(&painter, plus, &label, (left > 0).then_some(theme::BUS), resp.hovered());
            let mut tip = tr!("Send a part of it to a bus besides: for a reverb or an echo that several tracks share").to_owned();
            if left > 0 {
                let names: Vec<&str> = sends[shown..].iter().map(|s| s.1.as_str()).collect();
                tip = format!("{tip}\n{}", tr!("No room here for: {names}. A higher panel shows them, so do its settings", names = names.join(", ")));
            }
            let part = egui::Popup::menu(&resp.on_hover_text(tip)).show(|ui| buses_ui::parts_menu(ui, p, &ids)).and_then(|r| r.inner);
            if let Some(to) = to {
                buses_ui::send(st, &ids, to);
            } else if let Some(part) = part {
                buses_ui::part(st, &ids, part);
            }
            y += if low { 16.0 } else { 17.0 };
            for (k, (to, name)) in sends.iter().take(shown).enumerate() {
                let bar = Rect::from_min_size(pos2(r.left() + 6.0, y + k as f32 * PART_H), vec2(r.width() - 12.0, PART_H - 2.0));
                part_bar(ui, st, bar, uid.with(("part", to.0)), (id, *to), name);
            }
            y += self.lines as f32 * PART_H + if low { 0.0 } else { 2.0 };
        }

        // ---- Around who listens, on six speakers, where there is room for it ----
        let square = pan.is_some() && r.height() - self.lines as f32 * PART_H >= 230.0 && st.doc.project.settings.is_around();
        if let Some(id) = which.id().filter(|_| square) {
            let area = Rect::from_min_size(pos2(r.left() + 6.0, y + 1.0), vec2(r.width() - 12.0, SQUARE_H));
            if let Some(what) = crate::around_ui::square(ui, &mut st.doc.project, id, area, uid, cursor, accent) {
                st.live(what);
            }
            y += SQUARE_H + 6.0;
        }

        // ---- Pan ----
        if let Some(pan) = pan.filter(|_| !square) {
            let bar = Rect::from_min_size(pos2(r.left() + 8.0, y + 2.0), vec2(r.width() - 16.0, 10.0));
            let resp = ui.interact(bar.expand2(vec2(0.0, 3.0)), uid.with("pan"), Sense::click_and_drag()).on_hover_cursor(CursorIcon::ResizeHorizontal);
            let label = balance_text(pan);
            let resp = resp.on_hover_text(tr!("Pan: {pan} (double-click: center)\nThe side you leave folds into the other one, at the same perceived loudness", pan = label));
            painter.rect_filled(bar, 2.0, theme::FIELD);
            let cx = bar.center().x + pan * bar.width() / 2.0;
            painter.rect_filled(Rect::from_x_y_ranges(cx.min(bar.center().x)..=cx.max(bar.center().x), bar.y_range()), 2.0, theme::CHOSEN);
            painter.vline(bar.center().x, bar.y_range(), Stroke::new(1.0, theme::FAINT));
            painter.vline(cx, bar.expand(2.0).y_range(), Stroke::new(2.0, theme::BRIGHT));
            let mut new_pan = None;
            crate::grip::point(&resp);
            if resp.double_clicked() {
                new_pan = Some(0.0);
            } else if resp.dragged() {
                // Fine adjustment: Ctrl (as in Vegas) or Shift.
                let fine = if ui.input(|i| i.modifiers.ctrl || i.modifiers.shift) { 0.2 } else { 1.0 };
                new_pan = Some((pan + crate::grip::by(&resp).x / (bar.width() / 2.0) * fine).clamp(-1.0, 1.0));
            }
            let grip = Grip { id: uid.with("pan"), t: cursor, near: half_frame(rate), held: resp.dragged(), at: &hand::along(-1.0, 1.0) };
            if which.pan(&mut st.doc.project).is_some_and(|e| hand::set(ui, e, new_pan, grip)) {
                st.live(n_("Pan"));
            }
            if low {
                y += 11.0;
            } else {
                painter.text(pos2(r.center().x, bar.bottom() + 7.0), Align2::CENTER_CENTER, label, theme::font(theme::TINY), theme::DIM);
                y += 26.0;
            }
        }

        // ---- Fader, scale, VU meter ----
        let bottom_h = if low { 28.0 } else { 34.0 };
        let zone = Rect::from_min_max(pos2(r.left() + 6.0, y + 6.0), pos2(r.right() - 6.0, r.bottom() - bottom_h));
        if zone.height() < 20.0 {
            return;
        }
        let y_of = |db: f32| zone.bottom() - pos_of(db) * zone.height();
        let fader_x = zone.left() + 11.0;
        // Two of them, or the six of a home cinema.
        let six = which == Strip::Master && st.doc.project.settings.is_around();
        let (meter_w, apart) = if six { (4.0, 1.0) } else { (7.0, 2.0) };
        let wide = if six { 6.0 * (meter_w + apart) - apart } else { 2.0 * meter_w + apart };
        let meter_left = zone.right() - wide;
        let scale_x = meter_left - 3.0;
        // Scale.
        // The levels whose name fits: 0 dB first, then the others where there is room left.
        let mut named = vec![y_of(0.0)];
        for (db, _) in SCALE {
            let yy = y_of(db);
            if db != 0.0 && named.iter().all(|y| (y - yy).abs() >= 11.0) {
                named.push(yy);
            }
        }
        for (db, _) in SCALE {
            let yy = y_of(db);
            let strong = db == 0.0;
            if low && !named.contains(&yy) {
                continue;
            }
            painter.hline((fader_x + 8.0)..=(scale_x - 22.0).max(fader_x + 13.0), yy, Stroke::new(1.0, if strong { theme::DIM } else { theme::PRESSED }));
            if !named.contains(&yy) {
                continue;
            }
            let txt = if db == FLOOR_DB {
                "−∞".to_owned()
            } else if db > 0.0 {
                format!("+{}", db as i32)
            } else if db < 0.0 {
                format!("−{}", -db as i32)
            } else {
                "0".to_owned()
            };
            painter.text(pos2(scale_x, yy), Align2::RIGHT_CENTER, txt, theme::digits(9.5), if strong { theme::TEXT } else { theme::DIM });
        }
        // Stereo VU meter.
        let meter = self.meter(which.id());
        // The first time, or once the project has other speakers.
        if six && meter.needles.len() != 6 {
            meter.feed(&[0.0; 6], 0.0, Instant::now());
        } else if !six && meter.needles.len() != 2 {
            meter.feed(&[0.0; 2], 0.0, Instant::now());
        }
        for (c, n) in meter.needles.iter().enumerate() {
            let left = meter_left + c as f32 * (meter_w + apart);
            let bar = Rect::from_min_max(pos2(left, zone.top()), pos2(left + meter_w, zone.bottom()));
            if six {
                ui.interact(bar.expand2(vec2(apart / 2.0, 0.0)), uid.with(("speaker", c)), Sense::hover()).on_hover_text(tr!("Speaker: {name}", name = crate::around_ui::speakers()[c]));
            }
            painter.rect_filled(bar, 1.0, theme::FIELD);
            let level = n.level.min(TOP_DB);
            if level > FLOOR_DB {
                // Green, then yellow above −12 dB, red above 0 dB.
                for (from, to, color) in [(FLOOR_DB, -12.0, Color32::from_rgb(70, 200, 110)), (-12.0, 0.0, Color32::from_rgb(230, 200, 60)), (0.0, TOP_DB, Color32::from_rgb(235, 70, 60))] {
                    if level > from {
                        let seg = Rect::from_x_y_ranges(bar.x_range(), y_of(level.min(to))..=y_of(from));
                        painter.rect_filled(seg, 0.0, color);
                    }
                }
            }
            if n.hold > FLOOR_DB {
                let color = if n.hold > 0.0 { theme::BAD } else { theme::BRIGHT };
                painter.hline(bar.x_range(), y_of(n.hold.min(TOP_DB)), Stroke::new(2.0, color));
            }
        }
        // Clipping indicator (click: clears it).
        let clip_r = Rect::from_min_size(pos2(meter_left, zone.top() - 8.0), vec2(wide, 5.0));
        let clip_resp = ui.interact(clip_r.expand(2.0), uid.with("clip"), Sense::click()).on_hover_text(tr!("Clipping (above 0 dB): click to clear"));
        painter.rect_filled(clip_r, 1.0, if meter.clip { Color32::from_rgb(240, 50, 40) } else { Color32::from_rgb(60, 30, 30) });
        if clip_resp.clicked() {
            meter.clip = false;
        }
        let hold = meter.hold_db();
        // Fader.
        let track = Rect::from_center_size(pos2(fader_x, zone.center().y), vec2(4.0, zone.height()));
        painter.rect_filled(track, 2.0, theme::FIELD);
        let cap = Rect::from_center_size(pos2(fader_x, y_of(volume)), vec2(20.0, 11.0));
        let fresp = ui.interact(Rect::from_x_y_ranges((fader_x - 11.0)..=(fader_x + 11.0), (zone.top() - 6.0)..=(zone.bottom() + 6.0)), uid.with("fader"), Sense::click_and_drag()).on_hover_cursor(CursorIcon::ResizeVertical);
        let hot = fresp.hovered() || fresp.dragged();
        painter.rect_filled(cap, 2.0, if hot { theme::BRIGHT } else { theme::TEXT });
        painter.hline(cap.shrink2(vec2(3.0, 0.0)).x_range(), cap.center().y, Stroke::new(1.5, theme::FIELD));
        let what = match which {
            Strip::Track(..) => tr!("Track volume"),
            Strip::Bus(_) => tr!("Bus volume"),
            Strip::Master => tr!("Master volume"),
        };
        let fresp = fresp.on_hover_text(tr!("{what}: {value} dB (double-click: 0 dB; Ctrl: fine adjustment)", what = what, value = db_text(volume)));
        let mut new_volume = None;
        crate::grip::point(&fresp);
        if fresp.double_clicked() {
            new_volume = Some(0.0);
        } else if fresp.dragged() {
            // Fine adjustment: Ctrl (as in Vegas) or Shift.
            let fine = if ui.input(|i| i.modifiers.ctrl || i.modifiers.shift) { 0.2 } else { 1.0 };
            new_volume = Some(db_of(pos_of(volume) - crate::grip::by(&fresp).y / zone.height() * fine).clamp(FLOOR_DB, TOP_DB));
        }
        let grip = Grip { id: uid.with("fader"), t: cursor, near: half_frame(rate), held: fresp.dragged(), at: &pos_of };
        if which.volume(&mut st.doc.project).is_some_and(|e| hand::set(ui, e, new_volume, grip)) {
            st.live(if which == Strip::Master { n_("Master volume") } else { n_("Volume") });
        }

        // ---- Values: volume (left) and peak (right) ----
        let ty = r.bottom() - bottom_h / 2.0 + 2.0;
        let vol_box = Rect::from_center_size(pos2(r.left() + r.width() * 0.27, ty), vec2(r.width() * 0.46 - 4.0, 18.0));
        let peak_box = Rect::from_center_size(pos2(r.left() + r.width() * 0.73, ty), vec2(r.width() * 0.46 - 4.0, 18.0));
        for (b, text, color) in [(vol_box, db_text(volume), theme::TEXT), (peak_box, db_text(hold.max(FLOOR_DB - 1.0)), if hold > 0.0 { theme::BAD } else { theme::GOOD })] {
            painter.rect_filled(b, theme::ROUND, theme::FIELD);
            painter.text(b.center(), Align2::CENTER_CENTER, text, theme::digits(11.0), color);
        }
        ui.interact(vol_box, uid.with("vol_txt"), Sense::hover()).on_hover_text(tr!("Volume (dB)"));
        ui.interact(peak_box, uid.with("pk_txt"), Sense::hover()).on_hover_text(tr!("Recent peak (dB)"));
    }
}

/// The part that one sends to another, as a bar as long as its level is high: dragged sideways, it is set.
fn part_bar(ui: &egui::Ui, st: &mut State, bar: Rect, id: egui::Id, (from, to): (Id, Id), name: &str) {
    let (cursor, near) = (st.cursor, half_frame(st.doc.project.settings.frame_rate));
    let Some(s) = buses_ui::sent(&st.doc.project, from, to) else { return };
    let (off, before) = (s.off, s.before);
    let level = hand::value(ui, id).unwrap_or_else(|| s.level_db.value_at(cursor));
    let painter = ui.painter().with_clip_rect(bar.intersect(ui.clip_rect()));
    let resp = ui.interact(bar, id, Sense::click_and_drag()).on_hover_cursor(CursorIcon::ResizeHorizontal);
    crate::grip::point(&resp);
    let hot = resp.hovered() || resp.dragged();
    painter.rect_filled(bar, 2.0, theme::FIELD);
    if !off {
        painter.rect_filled(bar.with_max_x(bar.left() + pos_of(level) * bar.width()), 2.0, theme::faded(theme::BUS, if hot { 0.55 } else { 0.38 }));
    }
    // Where nothing is taken away.
    painter.vline(bar.left() + pos_of(0.0) * bar.width(), bar.y_range(), Stroke::new(1.0, theme::FAINT));
    if before {
        painter.rect_filled(bar.with_max_x(bar.left() + 2.0), 0.0, theme::MARK);
    }
    let color = if off { theme::FAINT } else if hot { theme::BRIGHT } else { theme::TEXT };
    let mut room = bar.width() - 8.0;
    if hot && !off {
        let number = painter.layout_no_wrap(db_text(level), theme::digits(9.5), theme::BRIGHT);
        room -= number.size().x + 3.0;
        painter.galley(pos2(bar.right() - 3.0 - number.size().x, bar.center().y - number.size().y / 2.0), number, theme::BRIGHT);
    }
    let text = theme::cut(&painter, name, theme::font(theme::TINY), color, room);
    painter.galley(pos2(bar.left() + 5.0, bar.center().y - text.size().y / 2.0), text, color);

    let mut new = None;
    if resp.double_clicked() {
        new = Some(0.0);
    } else if resp.dragged() {
        // Fine adjustment, as for the faders.
        let fine = if ui.input(|i| i.modifiers.ctrl || i.modifiers.shift) { 0.2 } else { 1.0 };
        new = Some(db_of(pos_of(level) + crate::grip::by(&resp).x / bar.width() * fine).clamp(FLOOR_DB, TOP_DB));
    }
    let grip = Grip { id, t: cursor, near, held: resp.dragged(), at: &pos_of };
    if buses_ui::sent_mut(&mut st.doc.project, from, to).is_some_and(|s| hand::set(ui, &mut s.level_db, new, grip)) {
        st.live(n_("Level of a send"));
    }
    let how = if off { tr!("Off: nothing is sent. Right-click to turn it on") } else { tr!("Drag: more or less · double-click: 0 dB · right-click: more") };
    let resp = resp.on_hover_text(format!("{}\n{how}", tr!("Part sent to “{name}”: {value} dB", name = name, value = db_text(level))));
    resp.context_menu(|ui| buses_ui::part_menu(ui, st, from, to));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fader_scale_is_monotonic_and_invertible() {
        let mut last = -1.0;
        for db in (-60..=12).map(|d| d as f32) {
            let p = pos_of(db);
            assert!(p > last || db == -60.0, "increasing at {db} dB");
            assert!((db_of(p) - db).abs() < 1e-3, "round trip at {db} dB");
            last = p;
        }
        assert_eq!(pos_of(-200.0), 0.0);
        assert_eq!(pos_of(40.0), 1.0);
        assert!((pos_of(0.0) - 0.78).abs() < 1e-6);
    }

    #[test]
    fn meter_falls_holds_and_clips() {
        let mut m = Meter::new(None);
        let t0 = Instant::now();
        m.feed(&[0.5, 1.2], 0.016, t0);
        assert!((m.needles[0].level - to_db(0.5)).abs() < 1e-4);
        assert!(m.clip, "above 1.0: clipping");
        // Silence: the needle falls at 24 dB/s, the peak stays.
        m.feed(&[0.0, 0.0], 0.5, t0);
        assert!((m.needles[0].level - (to_db(0.5) - 12.0)).abs() < 1e-3);
        assert!((m.needles[0].hold - to_db(0.5)).abs() < 1e-4);
        assert!(m.hold_db() > 1.0);
    }

    /// The mixer of three tracks and two buses, one of which gets a part of the first track, and the mouse on it.
    struct Hand {
        ctx: egui::Context,
        mixer: Mixer,
        st: State,
        time: f64,
        keys: egui::Modifiers,
    }

    impl Hand {
        fn new() -> (Hand, [Id; 5]) {
            let ctx = egui::Context::default();
            crate::grip::install(&ctx, false);
            let mut p = Project::new(Default::default());
            let [a, b, c] = ["Mic", "Friend", "Music"].map(|n| p.add_audio_track(n).id);
            let voices = rveg_engine::buses::make(&mut p, &[a, b], "Voices");
            let reverb = rveg_engine::buses::make(&mut p, &[], "Reverb");
            rveg_engine::buses::send(&mut p, &[a], reverb);
            let mut h = Hand { ctx, mixer: Mixer::default(), st: State::new(rveg_engine::Document::new(p)), time: 0.0, keys: Default::default() };
            h.frame(vec![]);
            h.frame(vec![]);
            (h, [a, b, c, voices, reverb])
        }

        fn frame(&mut self, mut events: Vec<egui::Event>) {
            self.time += 0.016;
            events.insert(0, egui::Event::ModifiersChanged(self.keys));
            let input = egui::RawInput { screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(900.0, 500.0))), time: Some(self.time), events, ..Default::default() };
            let (mixer, st) = (&mut self.mixer, &mut self.st);
            let _ = self.ctx.clone().run_ui(input, |ui| mixer.show(ui, st));
        }

        /// From one place to another, slowly enough for a drag.
        fn drag(&mut self, from: egui::Pos2, to: egui::Pos2) {
            let press = |pos, pressed, modifiers| egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers };
            self.time += 1.0;
            self.frame(vec![egui::Event::PointerMoved(from)]);
            self.frame(vec![]);
            self.frame(vec![press(from, true, self.keys)]);
            for i in 1..=4 {
                self.frame(vec![egui::Event::PointerMoved(from + (to - from) * i as f32 / 4.0)]);
            }
            self.frame(vec![press(to, false, self.keys)]);
            self.frame(vec![]);
        }

        fn place(&self, id: Id) -> Rect {
            self.mixer.places.iter().find(|p| p.0 == id).expect("in sight").1
        }
    }

    /// The name at the top of the strip of the track `i`.
    fn name_of_track(i: usize) -> egui::Pos2 {
        pos2(i as f32 * (STRIP_W + GAP) + 40.0, 12.0)
    }

    #[test]
    fn a_strip_held_by_its_name_goes_to_a_bus_or_takes_another_place() {
        let (mut h, [_, _, music, voices, reverb]) = Hand::new();
        let to = h.place(voices).center();
        h.drag(name_of_track(2), to);
        assert_eq!(h.st.doc.project.audio_tracks[2].bus, Some(voices));
        // With Ctrl, only a part of it.
        h.keys = egui::Modifiers::CTRL;
        let to = h.place(reverb).center();
        h.drag(name_of_track(2), to);
        assert_eq!((h.st.doc.project.audio_tracks[2].bus, buses_ui::sent(&h.st.doc.project, music, reverb).is_some()), (Some(voices), true));
        // A bus, among the others.
        h.keys = Default::default();
        let (from, first) = (h.place(reverb), h.place(voices));
        h.drag(pos2(from.center().x, from.top() + 12.0), pos2(first.left() + 5.0, first.center().y));
        assert_eq!(h.st.doc.project.buses.iter().map(|b| b.id).collect::<Vec<_>>(), [reverb, voices]);
        // Let go away from the buses: nothing.
        let steps = h.st.doc.history.len();
        h.drag(name_of_track(0), pos2(40.0, 300.0));
        assert_eq!(h.st.doc.history.len(), steps);
    }

    #[test]
    fn the_bar_of_a_part_follows_the_mouse_and_a_double_click_brings_it_to_0_db() {
        let (mut h, [mic, .., reverb]) = Hand::new();
        let level = |h: &Hand| buses_ui::sent(&h.st.doc.project, mic, reverb).unwrap().level_db.value_at(h.st.cursor);
        assert_eq!(level(&h), rveg_engine::buses::FIRST_DB);
        let id = egui::Id::unique(("rveg_mixer", ("piste", mic.0))).with(("part", reverb.0));
        let bar = h.ctx.read_response(id).expect("in sight").rect;
        h.drag(bar.center(), bar.center() + vec2(10.0, 0.0));
        let moved = pos_of(level(&h)) - pos_of(rveg_engine::buses::FIRST_DB);
        assert!((moved * bar.width() - 10.0).abs() < 0.5, "10 px, it went by {}", moved * bar.width());
        h.time += 1.0;
        for pressed in [true, false, true, false] {
            h.frame(vec![egui::Event::PointerButton { pos: bar.center(), button: egui::PointerButton::Primary, pressed, modifiers: Default::default() }]);
        }
        h.frame(vec![]);
        assert_eq!(level(&h), 0.0);
    }
}
