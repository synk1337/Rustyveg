//! The user's own speed ramps: curves saved from a clip, to be given to others. They are kept in
//! `%APPDATA%\Rustyveg\ramps.json` (not in capture mode: automated checks do not touch the user's
//! files). Also the speed curve copied from a clip's menu.

use std::path::{Path, PathBuf};

use eframe::egui::{self, vec2};
use rveg_core::i18n::n_;
use rveg_core::{Envelope, Time, tr, trn};
use rveg_engine::Id;
use rveg_engine::edit;
use rveg_engine::speed::{self, Place, SpeedCurve};

use crate::app::State;
use crate::rhythm;
use crate::theme;

const PLACES: [Place; 3] = [Place::Start, Place::Cursor, Place::Whole];

fn place_label(place: Place) -> (&'static str, &'static str) {
    match place {
        Place::Start => (tr!("At the start of the clip"), tr!("The points keep the times they had in the clip they come from")),
        Place::Cursor => (tr!("At the cursor"), tr!("The first change of speed falls on the cursor; the clip keeps its speed before the ramp and after it")),
        Place::Whole => (tr!("Over the whole clip"), tr!("The ramp gets shorter or longer to last as long as the clip")),
    }
}

/// One of the user's ramps.
#[derive(Clone, Debug, PartialEq)]
struct OwnRamp {
    name: String,
    curve: SpeedCurve,
}

#[derive(Default)]
pub struct OwnRamps {
    loaded: bool,
    persist: bool,
    list: Vec<OwnRamp>,
    /// Where they go in a clip.
    pub place: Place,
    copied: Option<SpeedCurve>,
    /// Name typed in "Save this curve…", and the last frame that menu was shown.
    draft: String,
    menu_frame: u64,
}

fn saved_path() -> PathBuf {
    let base = std::env::var_os("APPDATA").map(PathBuf::from).unwrap_or_else(std::env::temp_dir);
    base.join("Rustyveg").join("ramps.json")
}

impl OwnRamps {
    fn load(&mut self) {
        if std::mem::replace(&mut self.loaded, true) {
            return;
        }
        self.persist = !cfg!(test) && std::env::var_os("RUSTYVEG_CAPTURE").is_none();
        if self.persist
            && let Ok(text) = std::fs::read_to_string(saved_path())
        {
            self.read(&text);
        }
    }

    /// What is not a ramp is left out.
    fn read(&mut self, text: &str) {
        let Ok(json) = serde_json::from_str::<serde_json::Value>(text) else { return };
        let ramp = |v: &serde_json::Value| Some(OwnRamp { name: v["name"].as_str()?.to_owned(), curve: serde_json::from_value(v["curve"].clone()).ok()? });
        self.list = json["ramps"].as_array().map(|l| l.iter().filter_map(ramp).filter(|r| r.curve.length > Time::ZERO).collect()).unwrap_or_default();
        self.place = PLACES[(json["place"].as_u64().unwrap_or(0) as usize).min(2)];
    }

    fn text(&self) -> String {
        let ramps: Vec<serde_json::Value> = self.list.iter().map(|r| serde_json::json!({ "name": r.name, "curve": r.curve })).collect();
        let place = PLACES.iter().position(|p| *p == self.place);
        serde_json::to_string_pretty(&serde_json::json!({ "ramps": ramps, "place": place })).unwrap_or_default()
    }

    fn save(&self) {
        if self.persist {
            let _ = self.write(&saved_path());
        }
    }

    /// Written beside, then put in place: a crash in between loses nothing.
    fn write(&self, path: &Path) -> std::io::Result<()> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let beside = path.with_extension("json.tmp");
        std::fs::write(&beside, self.text())?;
        std::fs::rename(beside, path)
    }

    /// Keeps `curve` as `name` (instead of the one of this name, in its place).
    pub fn add(&mut self, name: &str, curve: SpeedCurve) {
        self.load();
        let ramp = OwnRamp { name: name.trim().to_owned(), curve };
        match self.list.iter_mut().find(|r| r.name == ramp.name) {
            Some(r) => *r = ramp,
            None => self.list.push(ramp),
        }
        self.save();
    }

    fn remove(&mut self, name: &str) {
        self.list.retain(|r| r.name != name);
        self.save();
    }

    /// A name not taken yet.
    fn suggestion(&self) -> String {
        (1..).map(|n| tr!("Ramp {n}", n = n)).find(|name| self.list.iter().all(|r| r.name != *name)).unwrap_or_default()
    }
}

/// What [`section`] asks for, done once the clip is no longer borrowed.
#[derive(Default)]
pub struct Ask {
    give: Option<SpeedCurve>,
    status: Option<String>,
}

/// The user's ramps, above the ready-made ones, for a clip that lasts `length` with the curve
/// `velocity`. `None`: nothing to show.
pub fn section(ui: &mut egui::Ui, own: &mut OwnRamps, velocity: Option<&Envelope<f64>>, length: Time) -> Option<Ask> {
    own.load();
    if own.list.is_empty() && velocity.is_none() {
        return None;
    }
    let mut ask = Ask::default();
    ui.horizontal(|ui| {
        ui.label(theme::strong(tr!("My ramps")));
        let Some(points) = velocity else { return };
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            let save = ui.button(tr!("Save this curve…")).on_hover_text(tr!("The speed curve of this clip becomes a ramp, kept for every project"));
            egui::Popup::menu(&save).close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside).show(|ui| {
                let suggestion = own.suggestion();
                let list = &own.list;
                if let Some(name) = theme::name_menu(ui, &mut own.draft, &mut own.menu_frame, &suggestion, |name| list.iter().any(|r| r.name == name)) {
                    own.add(&name, SpeedCurve::new(points, length));
                    ask.status = Some(tr!("Ramp “{name}” saved in “My ramps”", name = name));
                }
            });
        });
    });
    if own.list.is_empty() {
        ui.add_space(4.0);
        return Some(ask);
    }
    let mut delete = None;
    ui.scope(|ui| {
        ui.spacing_mut().item_spacing = vec2(5.0, 5.0);
        let (n, size) = rhythm::card_size(ui);
        for row in own.list.chunks(n) {
            ui.horizontal(|ui| {
                for ramp in row {
                    let curve = &ramp.curve;
                    let on = velocity.is_some_and(|v| *v == curve.points || own.place == Place::Whole && *v == curve.placed(None, length, Place::Whole, Time::ZERO));
                    // As long as the speed changes, and a little of the steady speed after it.
                    let busy = curve.busy();
                    let shown = if busy > Time::ZERO { busy.scale(1.15).min(curve.length) } else { curve.length };
                    let points = curve.points.keys().len();
                    let about = format!("{}\n{}", ramp.name, trn!("{n} point. Right-click to delete it.", "{n} points. Right-click to delete it.", points));
                    let resp = rhythm::card(ui, size, &rhythm::Card { name: &ramp.name, about: &about, outline: curve.points.stretched(1.0 / shown.seconds()), beats: false, on, enabled: true });
                    if resp.clicked() {
                        ask.give = Some(curve.clone());
                    }
                    resp.context_menu(|ui| {
                        if ui.button(tr!("Delete this ramp")).clicked() {
                            delete = Some(ramp.name.clone());
                            ui.close();
                        }
                    });
                }
            });
        }
    });
    if let Some(name) = delete {
        own.remove(&name);
        ask.status = Some(tr!("Ramp “{name}” deleted", name = name));
    }
    ui.add_space(2.0);
    let before = own.place;
    theme::grid(ui, "own ramps", |ui| {
        theme::name(ui, tr!("Where it goes"));
        theme::combo("ramp_place").selected_text(place_label(own.place).0).show_ui(ui, |ui| {
            for place in PLACES {
                let (label, hint) = place_label(place);
                ui.selectable_value(&mut own.place, place, label).on_hover_text(hint);
            }
        });
        ui.end_row();
    });
    if own.place != before {
        own.save();
    }
    ui.add_space(4.0);
    Some(ask)
}

/// Does what [`section`] asked for on the clip `id`. Returns the history step.
pub fn done(st: &mut State, id: Id, ask: Ask) -> Option<&'static str> {
    if let Some(status) = ask.status {
        st.status = status;
    }
    let given = speed::give(&mut st.doc.project, id, &ask.give?, st.own_ramps.place, st.cursor);
    if !given {
        st.status = tr!("Put the cursor over the clip first: the ramp goes there").into();
    }
    given.then_some(n_("Speed ramp"))
}

/// The user's ramps, in the menu of the clips `ids`. `true`: one was given.
pub fn menu(ui: &mut egui::Ui, st: &mut State, ids: &[Id]) -> bool {
    st.own_ramps.load();
    if st.own_ramps.list.is_empty() {
        return false;
    }
    let mut chosen = None;
    ui.menu_button(tr!("My ramps"), |ui| {
        ui.label(theme::note(place_label(st.own_ramps.place).0));
        egui::ScrollArea::vertical().max_height(420.0).show(ui, |ui| {
            for ramp in &st.own_ramps.list {
                if ui.button(&ramp.name).clicked() {
                    chosen = Some(ramp.clone());
                }
            }
        });
    });
    ui.separator();
    let Some(ramp) = chosen else { return false };
    let place = st.own_ramps.place;
    let n = give_all(st, ids, &ramp.curve, place, n_("Speed ramp"));
    if n > 0 {
        st.status = trn!("“{name}” on {n} clip", "“{name}” on {n} clips", n, name = ramp.name);
    }
    true
}

/// Gives a curve to the clips `ids`, in one step of the history; returns how many took it.
fn give_all(st: &mut State, ids: &[Id], curve: &SpeedCurve, place: Place, step: &'static str) -> usize {
    let (ids, cursor) = (rhythm::ramped(&st.doc.project, ids), st.cursor);
    let mut n = 0;
    st.doc.edit(step, |p| n = ids.iter().filter(|id| speed::give(p, **id, curve, place, cursor)).count());
    if n == 0 {
        st.status = tr!("Put the cursor over the clip first: the ramp goes there").into();
    }
    n
}

/// Keeps the speed curve of the clip `id` for [`paste`].
pub fn copy(st: &mut State, id: Id) {
    let owner = edit::speed_owner(&st.doc.project, id);
    if let Some(curve) = SpeedCurve::of(&st.doc.project, owner) {
        st.own_ramps.copied = Some(curve);
        st.status = tr!("Speed curve copied: right-click other clips to paste it").into();
    }
}

/// Gives the clips `ids` the curve copied, exactly.
pub fn paste(st: &mut State, ids: &[Id]) {
    let Some(curve) = st.own_ramps.copied.clone() else { return };
    let n = give_all(st, ids, &curve, Place::Start, n_("Paste the speed curve"));
    if n > 0 {
        st.status = trn!("Speed curve pasted on {n} clip", "Speed curve pasted on {n} clips", n);
    }
}

/// The entries of a clip's menu to copy its speed curve, and to paste one on the clips `ids`.
/// `true`: done.
pub fn copy_menu(ui: &mut egui::Ui, st: &mut State, id: Id, ids: &[Id]) -> bool {
    let owner = edit::speed_owner(&st.doc.project, id);
    if edit::velocity(&st.doc.project, owner).is_some() && ui.button(tr!("Copy the speed curve")).clicked() {
        copy(st, id);
        return true;
    }
    if st.own_ramps.copied.is_some() && ui.button(tr!("Paste the speed curve")).on_hover_text(tr!("The same points, at the same times from the start of the clip")).clicked() {
        paste(st, ids);
        return true;
    }
    false
}

/// Automatic captures: `save`, the curve of the selected clip kept as `name`; otherwise that ramp
/// given to the selected clips.
pub fn automate(st: &mut State, save: bool, name: &str) {
    st.own_ramps.load();
    let (name, ids) = (name.replace('_', " "), st.selection.clone());
    if save {
        if let Some(curve) = ids.first().and_then(|id| SpeedCurve::of(&st.doc.project, *id)) {
            st.own_ramps.add(&name, curve);
        }
    } else if let Some(ramp) = st.own_ramps.list.iter().find(|r| r.name == name).cloned() {
        let place = st.own_ramps.place;
        give_all(st, &ids, &ramp.curve, place, n_("Speed ramp"));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rveg_core::{Curve, Keyframe};
    use rveg_engine::Document;

    fn curve(points: &[(f64, f64)]) -> Envelope<f64> {
        Envelope::from_keys(points.iter().map(|(t, v)| Keyframe::at(*t, *v, Curve::Smooth)))
    }

    #[test]
    fn own_ramps_are_kept_replaced_and_deleted() {
        let length = Time::from_seconds(4.0);
        let one = |v: f64| SpeedCurve::new(&curve(&[(0.0, v), (1.0, 1.0)]), length);
        let mut own = OwnRamps::default();
        let first = own.suggestion();
        own.add(&format!(" {first} "), one(2.0));
        assert_ne!(own.suggestion(), first, "a name that is free");
        own.add("Drop", one(3.0));
        own.add(&first, one(4.0));
        assert_eq!(own.list.iter().map(|r| (r.name.as_str(), r.curve.points.keys()[0].value)).collect::<Vec<_>>(), [(first.as_str(), 4.0), ("Drop", 3.0)]);
        own.place = Place::Whole;
        // Written and read back; what is not a ramp is left out.
        let mut again = OwnRamps::default();
        again.read(&own.text());
        assert!(again.list == own.list && again.place == Place::Whole);
        again.read(r#"{"ramps": [{"name": "No curve"}, {"name": "Empty", "curve": {"points": [], "length": 5}}, 3], "place": 9}"#);
        assert!(again.list.is_empty());
        again.read("not json");
        own.remove("Drop");
        assert_eq!(own.list.len(), 1);
        // On the disk, over what was there.
        let dir = std::env::temp_dir().join(format!("rustyveg-ramps-{}", std::process::id()));
        let path = dir.join("Rustyveg").join("ramps.json");
        again.write(&path).unwrap();
        own.write(&path).unwrap();
        again.read(&std::fs::read_to_string(&path).unwrap());
        let files = std::fs::read_dir(path.parent().unwrap()).unwrap().count();
        std::fs::remove_dir_all(&dir).unwrap();
        assert!(again.list == own.list && files == 1);
    }

    #[test]
    fn a_curve_goes_from_a_clip_to_others() {
        let mut st = State::new(Document::new(rveg_engine::demo::build()));
        let ids: Vec<Id> = st.doc.project.video_tracks[1].events.iter().map(|e| e.id).take(3).collect();
        let points = curve(&[(0.0, 2.0), (0.2, 0.5), (0.5, 1.0)]);
        paste(&mut st, &ids);
        assert_eq!(edit::velocity(&st.doc.project, ids[1]), None, "nothing copied yet");
        st.doc.edit("Velocity", |p| *edit::velocity_mut(p, ids[0]).unwrap() = Some(points.clone()));
        copy(&mut st, ids[0]);
        paste(&mut st, &ids[1..]);
        assert!(ids.iter().all(|id| edit::velocity(&st.doc.project, *id) == Some(&points)));
        st.doc.undo();
        assert_eq!((edit::velocity(&st.doc.project, ids[1]), edit::velocity(&st.doc.project, ids[2])), (None, None), "one step");
        // At the cursor: only the clip under it.
        st.selection = ids.clone();
        automate(&mut st, true, "My_drop");
        st.own_ramps.place = Place::Cursor;
        let (start, end) = (edit::span(&st.doc.project, ids[1]).unwrap().0, edit::span(&st.doc.project, ids[0]).unwrap().1);
        st.cursor = start.max(end) + Time::from_seconds(0.25);
        let at = st.cursor - start;
        automate(&mut st, false, "My_drop");
        let there = edit::velocity(&st.doc.project, ids[1]).unwrap();
        assert!(there.keys().iter().any(|k| k.time == at && k.value == 2.0));
        assert_eq!(edit::velocity(&st.doc.project, ids[0]), Some(&points));
        assert!(st.doc.project.validate().is_ok());
    }
}
