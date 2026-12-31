//! Audio buses in the interface: the one chosen (a click on its strip of the mixer, [`crate::mixer`]), its
//! settings in the Properties panel, and the menus that say where the sound of tracks and buses goes, and which
//! buses get a part of it besides, the same from the mixer, the header of a track and that of a folder.
//!
//! A bus that only gets parts is there for its effects: the sounds themselves are heard already, where they go.
//! What gives a mix of both then gives only what it makes ([`only_made`]).

use eframe::egui::{self, RichText};
use rveg_core::i18n::n_;
use rveg_core::{ParamValue, PluginRef, Time, tr, trn};
use rveg_engine::{Bus, Id, Project, Registry, Sent, buses};

use crate::app::{FxTarget, State};
use crate::dock::Tab;
use crate::duck_ui::{able, name_of};
use crate::inspector::{float_env, fx_section, mute_solo};
use crate::{icons, theme};

/// Where the sound of tracks and buses goes.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum To {
    Master,
    Bus(Id),
    /// A bus made for them.
    New,
}

/// Which bus gets a part of it besides.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Part {
    To(Id),
    /// No longer.
    Not(Id),
    /// A bus made for it.
    New,
}

impl State {
    /// This bus is chosen, and nothing else.
    pub fn select_bus(&mut self, id: Id) {
        self.selection.clear();
        self.transitions.ids.clear();
        (self.selected_track, self.selected_media, self.selected_bus, self.selected_master) = (None, None, Some(id), false);
    }

    /// Once a frame: the bus is no longer chosen when it is gone, or when something else is; nor the master bus.
    pub fn settle_bus(&mut self) {
        let other = !self.selection.is_empty() || !self.transitions.ids.is_empty() || self.selected_track.is_some() || self.selected_media.is_some();
        if other || self.selected_bus.is_some_and(|id| self.doc.project.bus(id).is_none()) {
            self.selected_bus = None;
        }
        self.selected_master &= !other && self.selected_bus.is_none();
        if self.name_bus.is_some() && self.name_bus != self.selected_bus {
            self.name_bus = None;
        }
    }
}

/// Where each of the audio tracks and of the buses among `ids` goes; `None`: to the master bus.
fn outputs(p: &Project, ids: &[Id]) -> impl Iterator<Item = Option<Id>> {
    let tracks = p.audio_tracks.iter().map(|t| (t.id, t.bus));
    tracks.chain(p.buses.iter().map(|b| (b.id, b.bus))).filter(|(id, _)| ids.contains(id)).map(|(_, bus)| bus.filter(|b| p.bus(*b).is_some()))
}

/// Whether all of `ids` can go to this bus, or send it something.
fn open_to(p: &Project, ids: &[Id], bus: &Bus) -> bool {
    ids.iter().all(|id| buses::can_go(&p.buses, *id, bus.id))
}

/// The lines of a menu: where the sound of the audio tracks and the buses among `ids` goes. Not to a bus whose sound
/// comes back to them.
pub fn menu(ui: &mut egui::Ui, p: &Project, ids: &[Id]) -> Option<To> {
    let mut now = outputs(p, ids);
    let first = now.next()?;
    // Several tracks that do not go to the same place: none is ticked.
    let same = now.all(|b| b == first);
    let mut to = None;
    for (id, name) in std::iter::once((None, tr!("Master").to_owned())).chain(p.buses.iter().filter(|b| open_to(p, ids, b)).map(|b| (Some(b.id), b.name.clone()))) {
        if ui.radio(same && first == id, name).clicked() {
            to = Some(id.map_or(To::Master, To::Bus));
        }
    }
    ui.separator();
    if ui.button(icons::with(icons::PLUS, tr!("New bus"))).on_hover_text(tr!("One volume and the same effects for all the tracks that go to it")).clicked() {
        to = Some(To::New);
    }
    if to.is_some() {
        ui.close();
    }
    to
}

/// The lines of a menu: the buses that get a part of the audio tracks and the buses among `ids`.
pub fn parts_menu(ui: &mut egui::Ui, p: &Project, ids: &[Id]) -> Option<Part> {
    let ids = able(p, ids);
    let mut part = None;
    for b in p.buses.iter().filter(|b| open_to(p, &ids, b)) {
        let whole = outputs(p, &ids).all(|to| to == Some(b.id));
        let mut on = !whole && ids.iter().all(|id| p.sends(*id).is_some_and(|s| s.iter().any(|s| s.to == b.id)));
        let line = ui.add_enabled(!whole, egui::Checkbox::new(&mut on, b.name.as_str())).on_disabled_hover_text(tr!("All of it goes there already"));
        if line.clicked() {
            part = Some(if on { Part::To(b.id) } else { Part::Not(b.id) });
        }
    }
    ui.separator();
    if ui.button(icons::with(icons::PLUS, tr!("New bus"))).on_hover_text(tr!("For effects that several tracks share: one reverb for all the voices, each with as much of it as you like")).clicked() {
        part = Some(Part::New);
    }
    if part.is_some() {
        ui.close();
    }
    part
}

/// What makes a mix of the sound it gets and of what it makes of it gives only the latter. Returns whether that
/// changed something.
pub fn only_made(chain: &mut [PluginRef], registry: &Registry) -> bool {
    let mut changed = false;
    for fx in chain {
        let Some(info) = registry.info(&fx.plugin) else { continue };
        for (name, all) in [("mix", 1.0), ("wet", 1.0), ("dry", 0.0)] {
            let Some(spec) = info.params.iter().find(|s| s.id == name) else { continue };
            let now = fx.params.get(name).cloned().unwrap_or_else(|| spec.default_value());
            // What was animated stays.
            if matches!(&now, ParamValue::Float(e) if e.is_constant() && e.keys()[0].value != all) {
                fx.params.insert(name.to_owned(), all.into());
                changed = true;
            }
        }
    }
    changed
}

/// A part of the sound of the audio tracks and the buses among `ids` goes to a bus besides, or no longer does, as one
/// undo step. A new bus is chosen, in the mixer, its name ready to be typed.
pub fn part(st: &mut State, ids: &[Id], part: Part) {
    let ids = able(&st.doc.project, ids);
    let from = match ids[..] {
        [id] => tr!("“{name}”", name = name_of(&st.doc.project, id)),
        _ => trn!("{n} track", "{n} tracks", ids.len()),
    };
    if let Part::Not(id) = part {
        st.doc.edit(n_("Stop sending a part"), |p| ids.iter().for_each(|from| buses::unsend(p, *from, id)));
        let name = st.doc.project.bus(id).map_or("", |b| b.name.as_str());
        st.status = tr!("The bus “{name}” no longer gets a part of {from}", name = name, from = from);
        return;
    }
    let (rt, name) = (st.rt.clone(), buses::free_name(&st.doc.project, &[]));
    let (mut bus, mut made) = (Id(0), false);
    st.doc.edit(n_("Send a part to a bus"), |p| {
        bus = if let Part::To(id) = part { id } else { buses::make(p, &[], &name) };
        // Its effects were there first: they are what it is for.
        let empty = coming(p, bus).is_none();
        if buses::send(p, &ids, bus) > 0
            && empty
            && let Some(b) = p.bus_mut(bus)
        {
            made = only_made(&mut b.fx, &rt.registry);
        }
    });
    if part == Part::New {
        st.select_bus(bus);
        st.name_bus = Some(bus);
        st.show_tab(Tab::Mixer);
    }
    let name = st.doc.project.bus(bus).map_or("", |b| b.name.as_str());
    st.status = match part {
        Part::New => tr!("The new bus “{name}” gets a part of {from}: drop a reverb or an echo on it", name = name, from = from),
        _ if made => tr!("The bus “{name}” gets a part of {from}: its effects now give only what they add", name = name, from = from),
        _ => tr!("The bus “{name}” gets a part of {from}: its level is in the mixer", name = name, from = from),
    };
}

/// What comes to a bus, in words: what goes to it, then what it gets a part of. `None`: nothing.
pub fn coming(p: &Project, bus: Id) -> Option<String> {
    let names = |ids: Vec<Id>| ids.iter().map(|id| name_of(p, *id)).collect::<Vec<_>>().join(", ");
    let whole = names([buses::tracks(p, bus), buses::inputs(p, bus)].concat());
    let parts = names(buses::senders(p, bus));
    let mut lines = Vec::new();
    if !whole.is_empty() {
        lines.push(tr!("Goes to it: {names}", names = whole));
    }
    if !parts.is_empty() {
        lines.push(tr!("It gets a part of: {names}", names = parts));
    }
    (!lines.is_empty()).then(|| lines.join("\n"))
}

/// What a track or a bus sends to a bus.
pub fn sent(p: &Project, from: Id, to: Id) -> Option<&Sent> {
    p.sends(from)?.iter().find(|s| s.to == to)
}

pub fn sent_mut(p: &mut Project, from: Id, to: Id) -> Option<&mut Sent> {
    p.sends_mut(from)?.iter_mut().find(|s| s.to == to)
}

/// The menu of what `from` sends to the bus `to`.
pub fn part_menu(ui: &mut egui::Ui, st: &mut State, from: Id, to: Id) {
    let (Some(s), Some(bus)) = (sent(&st.doc.project, from, to).cloned(), st.doc.project.bus(to)) else {
        ui.close();
        return;
    };
    ui.label(theme::strong(tr!("Part sent to “{name}”", name = bus.name)));
    ui.separator();
    let mut change: Option<(&'static str, Sent)> = None;
    let (mut on, mut before, mut show) = (!s.off, s.before, s.show);
    if ui.checkbox(&mut on, tr!("On")).clicked() {
        change = Some((n_("Turn a send on or off"), Sent { off: !on, ..s.clone() }));
    }
    if ui.checkbox(&mut before, tr!("Before the volume")).on_hover_text(tr!("The part sent stays the same whatever the volume and the pan of what it comes from: turned all the way down, only its reverb is left")).clicked() {
        change = Some((n_("Send before the volume"), Sent { before, ..s.clone() }));
    }
    if ui.checkbox(&mut show, tr!("Level on the timeline")).on_hover_text(tr!("Its line, to raise it on one word only")).clicked() {
        change = Some((if show { n_("Show envelope") } else { n_("Hide envelope") }, Sent { show, ..s }));
    }
    ui.separator();
    if ui.button(tr!("Show the bus")).clicked() {
        st.select_bus(to);
        st.show_tab(Tab::Properties);
        ui.close();
    }
    if ui.button(icons::with(icons::TRASH, tr!("Remove"))).clicked() {
        part(st, &[from], Part::Not(to));
        ui.close();
    }
    if let Some((label, new)) = change {
        st.doc.edit(label, |p| sent_mut(p, from, to).into_iter().for_each(|s| *s = new.clone()));
        ui.close();
    }
}

/// The lines of a menu about where the sound of `all` goes and, if `id` is a bus, its place and its end. `upright`:
/// the buses are one under the other there.
pub fn ways_menu(ui: &mut egui::Ui, st: &mut State, id: Id, all: &[Id], upright: bool) {
    if let Some(on) = crate::duck_ui::entry(ui, &st.doc.project, all) {
        crate::duck_ui::turn(st, all, on);
    }
    let to = ui.menu_button(tr!("Send to a bus"), |ui| menu(ui, &st.doc.project, all)).inner.flatten();
    let asked = ui.menu_button(tr!("Send a part to a bus"), |ui| parts_menu(ui, &st.doc.project, all)).inner.flatten();
    if let Some(to) = to {
        send(st, all, to);
    }
    if let Some(asked) = asked {
        part(st, all, asked);
    }
    let Some(at) = st.doc.project.buses.iter().position(|b| b.id == id) else { return };
    ui.separator();
    let texts = if upright { [tr!("Move up"), tr!("Move down")] } else { [tr!("Move to the left"), tr!("Move to the right")] };
    for (text, to) in texts.into_iter().zip([at.checked_sub(1), Some(at + 1).filter(|to| *to < st.doc.project.buses.len())]) {
        if ui.add_enabled(to.is_some(), egui::Button::new(text)).clicked() {
            place(st, id, to.unwrap_or(at));
            ui.close();
        }
    }
    if ui.button(icons::with(icons::TRASH, tr!("Delete the bus"))).on_hover_text(tr!("Its tracks stay: they go where it went")).clicked() {
        remove(st, id);
        ui.close();
    }
}

/// The effects of a bus after the first `before` are new: if it only gets parts, they give only what they add.
pub fn settle_added(p: &mut Project, bus: Id, before: usize, registry: &Registry) -> bool {
    buses::is_aside(p, bus) && p.bus_mut(bus).is_some_and(|b| b.fx.get_mut(before..).is_some_and(|new| only_made(new, registry)))
}

/// The sound of the audio tracks and the buses among `ids` goes there, as one undo step. A new bus is chosen, in the
/// mixer, its name ready to be typed.
pub fn send(st: &mut State, ids: &[Id], to: To) {
    let n = st.doc.project.audio_tracks.iter().filter(|t| ids.contains(&t.id)).count();
    let group = ids.iter().find(|_| n == 0).and_then(|id| st.doc.project.bus(*id)).map(|b| b.name.clone());
    let bus = match to {
        To::New => {
            let name = buses::free_name(&st.doc.project, ids);
            let mut made = Id(0);
            st.doc.edit(n_("New bus"), |p| made = buses::make(p, ids, &name));
            st.select_bus(made);
            st.name_bus = Some(made);
            st.show_tab(Tab::Mixer);
            Some(made)
        }
        To::Bus(id) => Some(id),
        To::Master => None,
    };
    if to != To::New {
        st.doc.edit(n_("Send to a bus"), |p| buses::route(p, ids, bus));
    }
    st.status = match bus.and_then(|id| st.doc.project.bus(id)) {
        Some(b) if group.is_some() => tr!("The bus “{group}” goes to the bus “{name}”", group = group.unwrap_or_default(), name = b.name),
        Some(b) if n > 0 => trn!("{n} track goes to the bus “{name}”", "{n} tracks go to the bus “{name}”", n, name = b.name),
        Some(b) => tr!("Bus “{name}” added: choose what goes to it with the arrow of a track, in the mixer", name = b.name),
        None if group.is_some() => tr!("The bus “{group}” goes straight to the master bus", group = group.unwrap_or_default()),
        None => trn!("{n} track goes straight to the master bus", "{n} tracks go straight to the master bus", n),
    };
}

/// A new bus, for the audio tracks chosen if there are some.
pub fn create(st: &mut State) {
    let ids = st.picked_tracks();
    send(st, &ids, To::New);
}

/// The bus goes, what came to it stays.
pub fn remove(st: &mut State, id: Id) {
    let Some((name, next)) = st.doc.project.bus(id).map(|b| (b.name.clone(), b.bus)) else { return };
    st.doc.edit(n_("Delete a bus"), |p| buses::remove(p, id));
    st.selected_bus = None;
    st.status = match next.and_then(|id| st.doc.project.bus(id)) {
        Some(b) => tr!("Bus “{name}” deleted: its tracks go to the bus “{next}”", name = name, next = b.name),
        None => tr!("Bus “{name}” deleted: its tracks go to the master bus", name = name),
    };
}

/// The bus takes the place `at` among the others, in the mixer and on the timeline.
pub fn place(st: &mut State, id: Id, at: usize) {
    if st.doc.project.buses.iter().position(|b| b.id == id).is_some_and(|now| now != at.min(st.doc.project.buses.len() - 1)) {
        st.doc.edit(n_("Move a bus"), |p| buses::place(p, id, at));
    }
}

/// Mutes or solos the bus; `exclusive`: the others, and the tracks, no longer are.
pub fn toggle(st: &mut State, id: Id, solo: bool, exclusive: bool) {
    let flag = |b: &mut Bus| if solo { std::mem::replace(&mut b.solo, false) } else { std::mem::replace(&mut b.muted, false) };
    let mut on = false;
    st.doc.edit(if solo { n_("Solo") } else { n_("Mute a bus") }, |p| {
        let mut others = false;
        if exclusive {
            for t in &mut p.audio_tracks {
                others |= std::mem::replace(if solo { &mut t.solo } else { &mut t.muted }, false);
            }
            p.buses.iter_mut().filter(|b| b.id != id).for_each(|b| others |= flag(b));
        }
        if let Some(b) = p.bus_mut(id) {
            on = !flag(b) || others;
            *(if solo { &mut b.solo } else { &mut b.muted }) = on;
        }
    });
    let Some(name) = st.doc.project.bus(id).map(|b| b.name.as_str()) else { return };
    st.status = match (solo, on) {
        (true, true) => tr!("Bus “{name}” soloed", name = name),
        (true, false) => tr!("Bus “{name}” unsoloed", name = name),
        (false, true) => tr!("Bus “{name}” muted", name = name),
        (false, false) => tr!("Bus “{name}” unmuted", name = name),
    };
}

/// The choice of where a track or a bus goes, in its settings.
pub fn choice(ui: &mut egui::Ui, p: &Project, id: Id) -> Option<To> {
    let bus = outputs(p, &[id]).next().flatten().and_then(|to| p.bus(to));
    let name = bus.map_or_else(|| tr!("Master").to_owned(), |b| b.name.clone());
    theme::combo("track bus").selected_text(name).width(ui.available_width().clamp(80.0, 220.0)).truncate().show_ui(ui, |ui| menu(ui, p, &[id])).inner.flatten()
}

/// One of the parts sent, `from` one to another: whether it is, how much, and its menu.
fn part_row(ui: &mut egui::Ui, st: &mut State, (from, to): (Id, Id), name: &str) -> Option<&'static str> {
    let (rate, t) = (st.doc.project.settings.frame_rate, st.cursor);
    theme::name(ui, name);
    let mut changed = None;
    ui.horizontal(|ui| {
        ui.spacing_mut().slider_width = (ui.spacing().slider_width - 46.0).max(40.0);
        if let Some(s) = sent_mut(&mut st.doc.project, from, to) {
            let mut on = !s.off;
            if ui.checkbox(&mut on, "").on_hover_text(tr!("Off, nothing is sent: its level is kept")).changed() {
                s.off = !on;
                changed = Some(n_("Turn a send on or off"));
            }
            if float_env(ui, &mut s.level_db, (-60.0, 12.0, 0.0), "dB", t, rate) {
                changed = Some(n_("Level of a send"));
            }
        }
        theme::menu(ui, icons::CHEVRON_DOWN, tr!("More about this send"), |ui| part_menu(ui, st, from, to));
    });
    ui.end_row();
    changed
}

/// The parts that a track or a bus sends, in its settings.
pub fn parts(ui: &mut egui::Ui, st: &mut State, id: Id) -> Option<&'static str> {
    let p = &st.doc.project;
    let all: Vec<(Id, String)> = p.sends(id)?.iter().map(|s| (s.to, name_of(p, s.to))).collect();
    if !theme::fold(ui, "sends", tr!("Parts sent to buses"), (!all.is_empty()).then(|| all.len().to_string()).as_deref(), true) {
        return None;
    }
    let mut changed = None;
    if !all.is_empty() {
        theme::grid(ui, "sends", |ui| {
            for (to, name) in &all {
                changed = part_row(ui, st, (id, *to), name).or(changed);
            }
        });
    }
    let resp = ui.button(icons::with(icons::PLUS, tr!("Send a part to a bus"))).on_hover_text(tr!("The sound still goes where it goes; the bus gets some of it besides, for its effects: a reverb, an echo"));
    let asked = egui::Popup::menu(&resp).show(|ui| parts_menu(ui, &st.doc.project, &[id])).and_then(|r| r.inner);
    if let Some(asked) = asked {
        part(st, &[id], asked);
        return None;
    }
    changed
}

/// The parts that a bus gets, in its settings: how much of each sound there is in its reverb, one under the other.
fn got(ui: &mut egui::Ui, st: &mut State, id: Id) -> Option<&'static str> {
    let p = &st.doc.project;
    let all: Vec<(Id, String)> = buses::senders(p, id).into_iter().map(|from| (from, name_of(p, from))).collect();
    if all.is_empty() || !theme::fold(ui, "bus gets", tr!("Parts it gets"), Some(&all.len().to_string()), true) {
        return None;
    }
    let mut changed = None;
    theme::grid(ui, "bus gets", |ui| {
        for (from, name) in &all {
            changed = part_row(ui, st, (*from, id), name).or(changed);
        }
    });
    changed
}

/// The settings of the bus chosen, in the Properties panel.
pub fn settings(ui: &mut egui::Ui, st: &mut State, id: Id) -> Option<&'static str> {
    let (rt, rate, t): (_, _, Time) = (st.rt.clone(), st.doc.project.settings.frame_rate, st.cursor);
    let mut changed = None;
    let mut to = None;
    let p = &mut st.doc.project;
    theme::title(ui, icons::SPEAKER, &p.bus(id)?.name, tr!("Audio bus"));
    theme::grid(ui, "bus", |ui| {
        let around = p.settings.is_around();
        let Some(bus) = p.bus_mut(id) else { return };
        theme::name(ui, tr!("Name"));
        if ui.text_edit_singleline(&mut bus.name).changed() {
            changed = Some(n_("Rename a bus"));
        }
        ui.end_row();
        if mute_solo(ui, &mut bus.muted, &mut bus.solo, tr!("Solo: only the tracks of this bus play")) {
            changed = Some(n_("Mute / solo"));
        }
        theme::name(ui, tr!("Volume"));
        if float_env(ui, &mut bus.volume_db, (-60.0, 12.0, 0.0), "dB", t, rate) {
            changed = Some(n_("Volume"));
        }
        ui.end_row();
        theme::name(ui, tr!("Pan")).on_hover_text(tr!("−1: full left · 0: center · 1: full right"));
        if float_env(ui, &mut bus.pan, (-1.0, 1.0, 0.0), "", t, rate) {
            changed = Some(n_("Pan"));
        }
        ui.end_row();
        if around {
            changed = crate::around_ui::rows(ui, &mut bus.around, t, rate).or(changed);
        }
        theme::name(ui, tr!("Goes to")).on_hover_text(tr!("Another bus takes it with others under one more volume: footsteps and shots in “Game”, then “Game” and the music together"));
        to = choice(ui, p, id);
        ui.end_row();
    });
    if let Some(to) = to {
        send(st, &[id], to);
        return None;
    }
    changed = got(ui, st, id).or(changed);
    changed = parts(ui, st, id).or(changed);
    changed = crate::duck_ui::settings(ui, st, id).or(changed);
    let p = &mut st.doc.project;
    let mine = buses::tracks(p, id).len() + buses::inputs(p, id).len();
    if theme::fold(ui, "bus tracks", tr!("Tracks that go to it"), (mine > 0).then(|| mine.to_string()).as_deref(), true) {
        let mut sent = None;
        for (i, t) in p.audio_tracks.iter().enumerate() {
            let elsewhere = buses::of(&p.buses, t).filter(|b| b.id != id).map(|b| b.name.clone());
            let text = format!("{}  {}", i + 1, t.name);
            let (mut on, text) = (t.bus == Some(id), if elsewhere.is_some() { RichText::new(text).color(theme::DIM) } else { RichText::new(text) });
            let mut resp = ui.checkbox(&mut on, text);
            if let Some(name) = elsewhere {
                resp = resp.on_hover_text(tr!("It goes to the bus “{name}” for now", name = name));
            }
            if resp.changed() {
                sent = Some((t.id, on.then_some(id)));
            }
        }
        for b in p.buses.iter().filter(|b| open_to(p, &[b.id], p.bus(id).unwrap_or(b))) {
            let mut on = b.bus == Some(id);
            if ui.checkbox(&mut on, icons::with(icons::SPEAKER, &b.name)).on_hover_text(tr!("The bus “{name}”, with all that goes to it", name = b.name)).changed() {
                sent = Some((b.id, on.then_some(id)));
            }
        }
        if let Some((one, to)) = sent {
            buses::route(p, &[one], to);
            changed = Some(n_("Send to a bus"));
        }
    }
    let open_fx = fx_section(ui, "bus effects", tr!("Bus FX (audio)"), &rt.registry, &st.doc.project.bus(id)?.fx);
    ui.add_space(6.0);
    if ui.button(icons::with(icons::TRASH, tr!("Delete the bus"))).on_hover_text(tr!("Its tracks stay: they go where it went")).clicked() {
        remove(st, id);
        return None;
    }
    if open_fx {
        st.fx_target = Some(FxTarget::Bus(id));
        st.show_tab(Tab::Fx);
    }
    changed
}

#[cfg(test)]
mod tests {
    use super::*;
    use rveg_engine::edit::Kind;
    use rveg_engine::{Document, ProjectSettings};

    fn three() -> (State, [Id; 3]) {
        let mut p = Project::new(ProjectSettings::default());
        let ids = ["Mic", "Friend", "Music"].map(|n| p.add_audio_track(n).id);
        (State::new(Document::new(p)), ids)
    }

    fn dry(b: &Bus) -> Option<f32> {
        match b.fx.first()?.params.get("dry") {
            Some(ParamValue::Float(e)) => Some(e.value_at(Time::ZERO)),
            _ => None,
        }
    }

    #[test]
    fn a_part_goes_to_a_new_bus_which_is_the_one_chosen() {
        let (mut st, [mic, friend, music]) = three();
        part(&mut st, &[mic, friend], Part::New);
        let bus = st.doc.project.buses[0].id;
        assert_eq!((st.selected_bus, st.name_bus, st.doc.history.len()), (Some(bus), Some(bus), 1));
        assert_eq!(buses::senders(&st.doc.project, bus), [mic, friend]);
        assert!(st.doc.project.audio_tracks.iter().all(|t| t.bus.is_none()), "they go where they went");
        assert_eq!(coming(&st.doc.project, bus).as_deref(), Some("It gets a part of: Mic, Friend"));
        // One more, one less; then all of one of them.
        part(&mut st, &[music], Part::To(bus));
        part(&mut st, &[friend], Part::Not(bus));
        send(&mut st, &[music], To::Bus(bus));
        assert_eq!(coming(&st.doc.project, bus).as_deref(), Some("Goes to it: Music\nIt gets a part of: Mic"));
        assert!(sent(&st.doc.project, music, bus).is_none());
        for _ in 0..4 {
            st.doc.undo();
        }
        assert!(st.doc.project.buses.is_empty());
    }

    #[test]
    fn the_effects_of_a_bus_that_gets_only_parts_give_what_they_add() {
        let (mut st, [mic, friend, _]) = three();
        let bus = {
            send(&mut st, &[], To::New);
            st.selected_bus.unwrap()
        };
        st.doc.edit("Effect", |p| p.buses[0].fx = vec![PluginRef::new("rveg.reverb", Default::default()), PluginRef::new("rveg.eq3", Default::default())]);
        let eq = st.doc.project.buses[0].fx[1].clone();
        part(&mut st, &[mic], Part::To(bus));
        assert_eq!((dry(&st.doc.project.buses[0]), &st.doc.project.buses[0].fx[1]), (Some(0.0), &eq));
        // Set by hand since: the next one does not change it back.
        st.doc.edit("Dry", |p| drop(p.buses[0].fx[0].params.insert("dry".into(), 0.4.into())));
        part(&mut st, &[friend], Part::To(bus));
        assert_eq!(dry(&st.doc.project.buses[0]), Some(0.4));
        // A bus that whole tracks go to keeps the sounds themselves.
        send(&mut st, &[mic], To::Bus(bus));
        let rt = st.rt.clone();
        st.doc.edit("Effect", |p| {
            p.buses[0].fx = vec![PluginRef::new("rveg.reverb", Default::default())];
            assert!(!settle_added(p, bus, 0, &rt.registry));
        });
        assert_eq!(dry(&st.doc.project.buses[0]), None);
    }

    #[test]
    fn a_bus_goes_in_another_and_changes_places() {
        let (mut st, [mic, ..]) = three();
        for _ in 0..3 {
            send(&mut st, &[], To::New);
        }
        let ids: Vec<Id> = st.doc.project.buses.iter().map(|b| b.id).collect();
        send(&mut st, &[mic], To::Bus(ids[0]));
        send(&mut st, &[ids[0]], To::Bus(ids[1]));
        assert_eq!(st.doc.project.buses[0].bus, Some(ids[1]));
        assert!(!open_to(&st.doc.project, &[ids[1]], &st.doc.project.buses[0]), "round in circles");
        assert!(open_to(&st.doc.project, &[ids[1]], &st.doc.project.buses[2]));
        place(&mut st, ids[0], 2);
        assert_eq!(st.doc.project.buses.iter().map(|b| b.id).collect::<Vec<_>>(), [ids[1], ids[2], ids[0]]);
        let steps = st.doc.history.len();
        place(&mut st, ids[0], 7);
        assert_eq!(st.doc.history.len(), steps, "it was the last one");
        // The one in the middle goes: what came to it goes where it went.
        send(&mut st, &[ids[1]], To::Bus(ids[2]));
        remove(&mut st, ids[1]);
        assert_eq!(st.doc.project.bus(ids[0]).unwrap().bus, Some(ids[2]));
    }

    #[test]
    fn a_new_bus_takes_the_chosen_tracks_and_is_the_one_chosen() {
        let (mut st, [mic, friend, music]) = three();
        st.pick_tracks(mic, vec![mic, friend]);
        create(&mut st);
        let bus = st.doc.project.buses[0].id;
        assert_eq!((st.selected_bus, st.name_bus, st.selected_track), (Some(bus), Some(bus), None));
        assert_eq!(buses::tracks(&st.doc.project, bus), [mic, friend]);
        assert!(st.tab_requests.contains(&(Tab::Mixer, false)));
        st.settle_bus();
        assert_eq!(st.selected_bus, Some(bus));
        // One undo step, the bus and its tracks together.
        send(&mut st, &[music], To::Bus(bus));
        send(&mut st, &[mic], To::Master);
        assert_eq!(buses::tracks(&st.doc.project, bus), [friend, music]);
        for _ in 0..3 {
            st.doc.undo();
        }
        assert!(st.doc.project.buses.is_empty() && st.doc.project.audio_tracks.iter().all(|t| t.bus.is_none()));
        st.settle_bus();
        assert_eq!((st.selected_bus, st.name_bus), (None, None));
    }

    #[test]
    fn a_bus_is_no_longer_chosen_when_something_else_is_or_when_it_goes() {
        let (mut st, [mic, ..]) = three();
        send(&mut st, &[mic], To::New);
        let bus = st.selected_bus.unwrap();
        st.selected_track = Some((Kind::Audio, 1));
        st.settle_bus();
        assert_eq!(st.selected_bus, None);
        st.select_bus(bus);
        assert_eq!(st.selected_track, None);
        assert_eq!(crate::inspector::fx_target(&st), Some(FxTarget::Bus(bus)));
        remove(&mut st, bus);
        assert_eq!((st.selected_bus, st.doc.project.audio_tracks[0].bus), (None, None));
    }

    #[test]
    fn mute_and_solo_of_a_bus_alone_put_the_others_out() {
        let (mut st, [mic, friend, _]) = three();
        send(&mut st, &[mic], To::New);
        send(&mut st, &[friend], To::New);
        let [a, b] = [0, 1].map(|i| st.doc.project.buses[i].id);
        let state = |st: &State| (st.doc.project.buses.iter().map(|b| b.solo).collect::<Vec<_>>(), st.doc.project.audio_tracks[2].solo);
        toggle(&mut st, a, true, false);
        st.doc.edit("Solo", |p| p.audio_tracks[2].solo = true);
        toggle(&mut st, b, true, false);
        assert_eq!(state(&st), (vec![true, true], true));
        toggle(&mut st, b, true, true);
        assert_eq!(state(&st), (vec![false, true], false));
        toggle(&mut st, b, true, true);
        assert_eq!(state(&st), (vec![false, false], false));
    }
}
