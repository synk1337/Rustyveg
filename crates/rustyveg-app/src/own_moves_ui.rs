//! The user's own camera moves ([`rveg_engine::own_moves`]): what the frame of a clip does, saved
//! to be given to others, in every project. Also the Pan/Crop copied from a clip to others.

use eframe::egui;
use rveg_core::i18n::n_;
use rveg_core::{tr, trn};
use rveg_engine::own_moves::{Copied, OwnMove};
use rveg_engine::{Id, edit};

use crate::app::State;
use crate::moves_ui::{self, Move, Sample};
use crate::{theme, user_file};

const FILE: &str = "moves.json";

/// One of the user's moves.
#[derive(Clone, Debug, PartialEq)]
pub struct Named {
    pub name: String,
    pub mv: OwnMove,
}

#[derive(Default)]
pub struct OwnMoves {
    loaded: bool,
    list: Vec<Named>,
    /// They last as long as where they come from, rather than as the clip they go to.
    pub own_pace: bool,
    copied: Option<Copied>,
    /// Name typed in "Save this move…", and the last frame that menu was shown.
    draft: String,
    menu_frame: u64,
}

fn pace_label(own: bool) -> (&'static str, &'static str) {
    if own {
        (tr!("At its own pace"), tr!("The move lasts as long as in the clip it comes from"))
    } else {
        (tr!("Over the whole clip"), tr!("The move gets faster or slower to last as long as the clip"))
    }
}

impl OwnMoves {
    fn load(&mut self) {
        if !std::mem::replace(&mut self.loaded, true)
            && let Some(text) = user_file::read(FILE)
        {
            self.read(&text);
        }
    }

    /// What is not a move is left out.
    fn read(&mut self, text: &str) {
        let Ok(json) = serde_json::from_str::<serde_json::Value>(text) else { return };
        let named = |v: &serde_json::Value| Some(Named { name: v["name"].as_str()?.to_owned(), mv: serde_json::from_value(v["move"].clone()).ok()? });
        self.list = json["moves"].as_array().map(|l| l.iter().filter_map(named).filter(|n| n.mv.is_sound()).collect()).unwrap_or_default();
        self.own_pace = json["own_pace"].as_bool().unwrap_or(false);
    }

    fn text(&self) -> String {
        let moves: Vec<serde_json::Value> = self.list.iter().map(|n| serde_json::json!({ "name": n.name, "move": n.mv })).collect();
        serde_json::to_string_pretty(&serde_json::json!({ "moves": moves, "own_pace": self.own_pace })).unwrap_or_default()
    }

    fn save(&self) {
        user_file::save(FILE, &self.text());
    }

    /// Keeps `named` (instead of the one of this name, in its place).
    fn add(&mut self, named: Named) {
        self.load();
        match self.list.iter_mut().find(|n| n.name == named.name) {
            Some(n) => *n = named,
            None => self.list.push(named),
        }
        self.save();
    }

    fn remove(&mut self, name: &str) {
        self.list.retain(|n| n.name != name);
        self.save();
    }

    /// A name not taken yet.
    fn suggestion(&self) -> String {
        (1..).map(|n| tr!("Move {n}", n = n)).find(|name| self.list.iter().all(|m| m.name != *name)).unwrap_or_default()
    }
}

/// What the Pan/Crop of the clip `id` does. `None`: its frame does not move.
fn move_of(st: &State, id: Id) -> Option<OwnMove> {
    let e = edit::video_event(&st.doc.project, id)?;
    let out = &st.doc.project.settings;
    OwnMove::of(e.pan_crop.as_ref()?, e.length, st.rt.video(e.media).size(), (out.width, out.height))
}

/// Keeps what the frame of the clip `id` does as `name`. The clip then has this move, at the
/// strength it was saved with: 100%.
fn keep(st: &mut State, id: Id, name: &str) {
    let Some(mv) = move_of(st, id) else { return };
    let named = Named { name: name.trim().to_owned(), mv };
    if let Some(e) = edit::video_event(&st.doc.project, id) {
        st.moves.saved_as(e, named.clone());
    }
    st.status = tr!("Move “{name}” saved in “My moves”", name = named.name);
    st.own_moves.add(named);
}

/// The user's moves, above the ready-made ones, for the clip `id`. Returns the one to give it.
pub fn section(ui: &mut egui::Ui, st: &mut State, id: Id, sample: Option<Sample>) -> Option<Move> {
    st.own_moves.load();
    let current = edit::video_event(&st.doc.project, id).and_then(|e| st.moves.of(e));
    // Its frame moves by a move of the user's already kept: nothing to save.
    let saved = matches!(&current, Some(Move::Own(n)) if st.own_moves.list.contains(n));
    let moving = move_of(st, id).is_some();
    if st.own_moves.list.is_empty() && !moving {
        return None;
    }
    let mut name = None;
    ui.horizontal(|ui| {
        ui.label(theme::strong(tr!("My moves")));
        if !moving || saved {
            return;
        }
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            let save = ui.button(tr!("Save this move…")).on_hover_text(tr!("What the frame of this clip does becomes a camera move, for any clip of any project"));
            let own = &mut st.own_moves;
            egui::Popup::menu(&save).close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside).show(|ui| {
                let (suggestion, list) = (own.suggestion(), &own.list);
                name = theme::name_menu(ui, &mut own.draft, &mut own.menu_frame, &suggestion, |name| list.iter().any(|n| n.name == name));
            });
        });
    });
    if let Some(name) = name {
        keep(st, id, &name);
    }
    if st.own_moves.list.is_empty() {
        ui.add_space(4.0);
        return None;
    }
    let (mut picked, mut delete) = (None, None);
    let own = &mut st.own_moves;
    let list: Vec<Move> = own.list.iter().cloned().map(Move::Own).collect();
    moves_ui::tiles(ui, &list, current.as_ref(), true, st.moves.options.strength, sample, |mv, resp| {
        if resp.clicked() {
            picked = Some(mv.clone());
        }
        resp.context_menu(|ui| {
            if ui.button(tr!("Delete this move")).clicked() {
                delete = Some(mv.name().to_owned());
                ui.close();
            }
        });
    });
    if let Some(name) = delete {
        own.remove(&name);
        st.status = tr!("Move “{name}” deleted", name = name);
    }
    ui.add_space(2.0);
    let before = own.own_pace;
    theme::grid(ui, "own moves", |ui| {
        theme::name(ui, tr!("Duration"));
        theme::combo("move_pace").selected_text(pace_label(own.own_pace).0).show_ui(ui, |ui| {
            for pace in [false, true] {
                let (label, hint) = pace_label(pace);
                ui.selectable_value(&mut own.own_pace, pace, label).on_hover_text(hint);
            }
        });
        ui.end_row();
    });
    if own.own_pace != before {
        own.save();
        // The clip that already has one follows.
        picked = picked.or(current.filter(|mv| matches!(mv, Move::Own(_))));
    }
    ui.add_space(4.0);
    picked
}

/// The user's moves, in the menu of the camera moves. Returns the one chosen.
pub fn menu(ui: &mut egui::Ui, st: &mut State) -> Option<Move> {
    st.own_moves.load();
    if st.own_moves.list.is_empty() {
        return None;
    }
    let mut chosen = None;
    ui.menu_button(tr!("My moves"), |ui| {
        ui.label(theme::note(pace_label(st.own_moves.own_pace).0));
        egui::ScrollArea::vertical().max_height(420.0).show(ui, |ui| {
            for named in &st.own_moves.list {
                if ui.button(&named.name).clicked() {
                    chosen = Some(Move::Own(named.clone()));
                }
            }
        });
    });
    ui.separator();
    chosen
}

/// Keeps the Pan/Crop of the clip `id` for [`paste`].
pub fn copy(st: &mut State, id: Id) {
    if let Some(copied) = Copied::of(&st.doc.project, &st.rt, id) {
        st.own_moves.copied = Some(copied);
        st.status = tr!("Pan/Crop copied: right-click other clips to paste it").into();
    }
}

/// Gives the video clips among `ids` the Pan/Crop copied, in one step of the history.
pub fn paste(st: &mut State, ids: &[Id]) {
    let Some(copied) = st.own_moves.copied.clone() else { return };
    let (mut n, rt) = (0, st.rt.clone());
    st.doc.edit(n_("Paste the Pan/Crop"), |p| n = ids.iter().filter(|id| copied.paste(p, &rt, **id)).count());
    if n > 0 {
        st.status = trn!("Pan/Crop pasted on {n} clip", "Pan/Crop pasted on {n} clips", n);
    }
}

/// The entries to copy the Pan/Crop of the clip `id`, and to paste one on the clips `ids`.
/// `true`: done.
pub fn copy_menu(ui: &mut egui::Ui, st: &mut State, id: Id, ids: &[Id]) -> bool {
    let own = edit::video_event(&st.doc.project, id).is_some_and(|e| e.pan_crop.is_some());
    if own && ui.button(tr!("Copy the Pan/Crop")).on_hover_text(tr!("The frame and its keyframes, the flips and the bars")).clicked() {
        copy(st, id);
        return true;
    }
    if st.own_moves.copied.is_some() && ui.button(tr!("Paste the Pan/Crop")).on_hover_text(tr!("The same keyframes, at the same times from the start of the clip")).clicked() {
        paste(st, ids);
        return true;
    }
    false
}

/// Automatic captures: `msave:NAME`, what the frame of the selected clip does kept; `mgive:NAME`,
/// that move given to the selected clips; `pccopy`, `pcpaste`.
pub fn automate(st: &mut State, what: &str, name: &str) {
    st.own_moves.load();
    let (name, ids) = (name.replace('_', " "), st.selection.clone());
    let Some(first) = ids.first().copied() else { return };
    match what {
        "msave" => keep(st, first, &name),
        "mgive" => {
            if let Some(named) = st.own_moves.list.iter().find(|n| n.name == name).cloned() {
                moves_ui::move_selection(st, &ids, Some(Move::Own(named)));
            }
        }
        "pccopy" => copy(st, first),
        _ => paste(st, &ids),
    }
}

#[cfg(test)]
mod tests {
    use rveg_core::{Curve, Envelope, Keyframe, Time};
    use rveg_engine::Document;
    use rveg_video::{CropRect, PanCrop};

    use super::*;

    fn animated(st: &State, id: Id, zoom: f64) -> PanCrop {
        let (w, h) = st.rt.video(edit::video_event(&st.doc.project, id).unwrap().media).size();
        let r = CropRect::full(w, h);
        PanCrop::new(Envelope::from_keys([Keyframe::at(0.0, r.zoom(1.5), Curve::Smooth), Keyframe::at(1.0, r.zoom(zoom).rotated(4.0), Curve::Linear)]))
    }

    fn pan_crop(st: &State, id: Id) -> Option<PanCrop> {
        edit::video_event(&st.doc.project, id).unwrap().pan_crop.clone()
    }

    #[test]
    fn own_moves_are_kept_replaced_and_deleted() {
        let mut st = State::new(Document::new(rveg_engine::demo::build()));
        let id = st.doc.project.video_tracks[1].events[1].id;
        for (name, zoom) in [(" Drop ", 3.0), ("Slow", 2.0), ("Drop", 4.0)] {
            let pc = animated(&st, id, zoom);
            edit::video_event_mut(&mut st.doc.project, id).unwrap().pan_crop = Some(pc);
            keep(&mut st, id, name);
        }
        let own = &mut st.own_moves;
        assert_eq!(own.list.iter().map(|n| n.name.as_str()).collect::<Vec<_>>(), ["Drop", "Slow"]);
        let first = own.suggestion();
        own.add(Named { name: first.clone(), mv: own.list[0].mv.clone() });
        assert_ne!(own.suggestion(), first, "a name that is free");
        own.own_pace = true;
        // Written and read back; what is not a move is left out.
        let mut again = OwnMoves::default();
        again.read(&own.text());
        assert!(again.own_pace && again.list.iter().map(|n| &n.name).eq(own.list.iter().map(|n| &n.name)));
        again.read(r#"{"moves": [{"name": "Nothing"}, {"name": "Empty", "move": {"length": 5, "fills": true, "even": true, "poses": []}}, 3]}"#);
        assert!(again.list.is_empty() && !again.own_pace);
        again.read("not json");
        own.remove("Drop");
        assert_eq!(own.list.len(), 2);
    }

    #[test]
    fn a_saved_move_is_the_one_its_clip_has() {
        let mut st = State::new(Document::new(rveg_engine::demo::build()));
        let ids: Vec<Id> = st.doc.project.video_tracks[1].events.iter().map(|e| e.id).take(3).collect();
        let made = animated(&st, ids[0], 3.0);
        edit::video_event_mut(&mut st.doc.project, ids[0]).unwrap().pan_crop = Some(made.clone());
        st.moves.options.strength = 1.5;
        st.selection = vec![ids[0]];
        automate(&mut st, "msave", "Mine");
        let current = st.moves.of(edit::video_event(&st.doc.project, ids[0]).unwrap());
        assert!(matches!(current, Some(Move::Own(n)) if n.name == "Mine"));
        assert_eq!(st.moves.options.strength, 1.0, "as it was saved");
        // Made again: nothing changes. Stronger, then as it was.
        moves_ui::renew(&mut st, ids[0]);
        let near = |a: &PanCrop, b: &PanCrop| a.frame.keys().iter().zip(b.frame.keys()).all(|(a, b)| (a.value.width - b.value.width).abs() < 1e-6 && (a.value.center_x - b.value.center_x).abs() < 1e-6 && a.time == b.time);
        assert!(near(&pan_crop(&st, ids[0]).unwrap(), &made));
        st.moves.options.strength = 2.0;
        moves_ui::renew(&mut st, ids[0]);
        assert!(pan_crop(&st, ids[0]).unwrap().frame.keys()[1].value.width < made.frame.keys()[1].value.width * 0.5);
        st.moves.options.strength = 1.0;
        // On others, in one step; a ready-made move after it starts from their own frame.
        let kept = st.doc.project.clone();
        st.selection = ids[1..].to_vec();
        automate(&mut st, "mgive", "Mine");
        assert!(ids[1..].iter().all(|id| pan_crop(&st, *id).is_some_and(|pc| pc.frame.keys().len() == 2)));
        st.doc.undo();
        assert_eq!(st.doc.project, kept);
    }

    #[test]
    fn a_pan_crop_goes_from_a_clip_to_others() {
        let mut st = State::new(Document::new(rveg_engine::demo::build()));
        let ids: Vec<Id> = st.doc.project.video_tracks[1].events.iter().map(|e| e.id).take(3).collect();
        let before = st.doc.project.clone();
        paste(&mut st, &ids);
        assert_eq!(st.doc.project, before, "nothing copied yet");
        let made = PanCrop { flip_h: true, ..animated(&st, ids[0], 2.0) };
        edit::video_event_mut(&mut st.doc.project, ids[0]).unwrap().pan_crop = Some(made.clone());
        let before = st.doc.project.clone();
        copy(&mut st, ids[0]);
        paste(&mut st, &ids[1..]);
        assert!(ids[1..].iter().all(|id| pan_crop(&st, *id).is_some_and(|pc| pc.flip_h && pc.frame.keys().iter().map(|k| k.time).eq([Time::ZERO, Time::from_seconds(1.0)]))));
        st.doc.undo();
        assert_eq!(st.doc.project, before, "one step");
    }
}
