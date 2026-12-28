//! Audio buses in the interface: the one chosen (a click on its strip of the mixer, [`crate::mixer`]), its
//! settings in the Properties panel, and the menu that says where the sound of tracks goes, the same from
//! the mixer, the header of a track and that of a folder.

use eframe::egui::{self, RichText};
use rveg_core::i18n::n_;
use rveg_core::{Time, tr, trn};
use rveg_engine::{Bus, Id, Project, buses};

use crate::app::{FxTarget, State};
use crate::dock::Tab;
use crate::inspector::{float_env, fx_section, mute_solo};
use crate::{icons, theme};

/// Where the sound of tracks is sent.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum To {
    Master,
    Bus(Id),
    /// A bus made for them.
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

/// The lines of a menu: where the sound of the audio tracks among `ids` goes.
pub fn menu(ui: &mut egui::Ui, p: &Project, ids: &[Id]) -> Option<To> {
    let mut now = p.audio_tracks.iter().filter(|t| ids.contains(&t.id)).map(|t| buses::of(&p.buses, t).map(|b| b.id));
    let first = now.next()?;
    // Several tracks that do not go to the same place: none is ticked.
    let same = now.all(|b| b == first);
    let mut to = None;
    for (id, name) in std::iter::once((None, tr!("Master").to_owned())).chain(p.buses.iter().map(|b| (Some(b.id), b.name.clone()))) {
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

/// Sends the sound of the audio tracks among `ids` there, as one undo step. A new bus is chosen, in the
/// mixer, its name ready to be typed.
pub fn send(st: &mut State, ids: &[Id], to: To) {
    let n = st.doc.project.audio_tracks.iter().filter(|t| ids.contains(&t.id)).count();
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
        st.doc.edit(n_("Send to a bus"), |p| buses::send(p, ids, bus));
    }
    st.status = match bus.and_then(|id| st.doc.project.bus(id)) {
        Some(b) if n > 0 => trn!("{n} track goes to the bus “{name}”", "{n} tracks go to the bus “{name}”", n, name = b.name),
        Some(b) => tr!("Bus “{name}” added: choose what goes to it with the arrow of a track, in the mixer", name = b.name),
        None => trn!("{n} track goes straight to the master bus", "{n} tracks go straight to the master bus", n),
    };
}

/// A new bus, for the audio tracks chosen if there are some.
pub fn create(st: &mut State) {
    let ids = st.picked_tracks();
    send(st, &ids, To::New);
}

/// The bus goes, its tracks stay.
pub fn remove(st: &mut State, id: Id) {
    let Some(name) = st.doc.project.bus(id).map(|b| b.name.clone()) else { return };
    st.doc.edit(n_("Delete a bus"), |p| buses::remove(p, id));
    st.selected_bus = None;
    st.status = tr!("Bus “{name}” deleted: its tracks go to the master bus", name = name);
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

/// The choice of where a track goes, in its settings.
pub fn choice(ui: &mut egui::Ui, p: &Project, track: Id) -> Option<To> {
    let bus = p.audio_tracks.iter().find(|t| t.id == track).and_then(|t| buses::of(&p.buses, t));
    let name = bus.map_or_else(|| tr!("Master").to_owned(), |b| b.name.clone());
    theme::combo("track bus").selected_text(name).width(ui.available_width().clamp(80.0, 220.0)).truncate().show_ui(ui, |ui| menu(ui, p, &[track])).inner.flatten()
}

/// The settings of the bus chosen, in the Properties panel.
pub fn settings(ui: &mut egui::Ui, st: &mut State, id: Id) -> Option<&'static str> {
    let (rt, rate, t): (_, _, Time) = (st.rt.clone(), st.doc.project.settings.frame_rate, st.cursor);
    let mut changed = None;
    let bus = st.doc.project.bus_mut(id)?;
    theme::title(ui, icons::SPEAKER, &bus.name, tr!("Audio bus"));
    theme::grid(ui, "bus", |ui| {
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
    });

    changed = crate::duck_ui::settings(ui, st, id).or(changed);
    let p = &mut st.doc.project;
    let mine = buses::tracks(p, id).len();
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
        if let Some((track, to)) = sent {
            buses::send(p, &[track], to);
            changed = Some(n_("Send to a bus"));
        }
    }
    let open_fx = fx_section(ui, "bus effects", tr!("Bus FX (audio)"), &rt.registry, &st.doc.project.bus(id)?.fx);
    ui.add_space(6.0);
    if ui.button(icons::with(icons::TRASH, tr!("Delete the bus"))).on_hover_text(tr!("Its tracks stay: they go to the master bus")).clicked() {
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
