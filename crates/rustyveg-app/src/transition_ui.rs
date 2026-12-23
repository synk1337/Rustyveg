//! Transitions in hand on the timeline: each overlap of two video clips has a handle, a band along
//! its bottom. A click picks the transition (its settings show in the Properties, Delete goes back
//! to a cut, Ctrl+C copies it), a drag moves it along the cut, its ends make it longer or shorter
//! around its middle. Several can be picked with Ctrl.
//!
//! This is what is done with them; the mouse is handled by [`crate::timeline`].

use eframe::egui::{self, Align2, Color32, Pos2, Rect, Stroke, StrokeKind, pos2, vec2};
use rveg_core::i18n::{n_, tr};
use rveg_core::{PluginRef, Time, tr, trn};
use rveg_engine::transitions::{self, Look, Overlap, overlap_of};
use rveg_engine::{Id, Registry};

use crate::app::State;
use crate::keys::{self, Cmd};
use crate::{icons, theme};

/// The transitions picked, and the one copied.
#[derive(Default)]
pub struct Picked {
    /// By the clip that carries each: the incoming one.
    pub ids: Vec<Id>,
    /// Picked since the last frame: the keyframes selected in the panels are no longer.
    fresh: bool,
    pub copied: Option<Look>,
    /// Ctrl+V pastes it rather than clips: it was copied last.
    pub paste: bool,
}

impl State {
    /// The transitions picked on the timeline.
    pub fn picked_transitions(&self) -> Vec<Overlap> {
        self.transitions.ids.iter().filter_map(|id| overlap_of(&self.doc.project, *id)).collect()
    }

    /// Picks the transitions carried by these clips; nothing else is selected any more.
    pub fn pick_transitions(&mut self, ids: Vec<Id>) {
        self.transitions.ids = ids;
        self.transitions.fresh = true;
        self.selection.clear();
        self.selected_track = None;
        self.selected_media = None;
        self.trim_edge = None;
    }

    /// Once a frame: a transition is no longer picked when it is gone or when something else is
    /// selected (`keys`: keyframes are, in a panel). `true`: they are no longer, instead.
    pub fn settle_transitions(&mut self, keys: bool) -> bool {
        let fresh = std::mem::take(&mut self.transitions.fresh);
        if self.transitions.ids.is_empty() {
            return false;
        }
        if !self.selection.is_empty() || self.selected_track.is_some() || self.selected_media.is_some() || (keys && !fresh) {
            self.transitions.ids.clear();
            return false;
        }
        let p = &self.doc.project;
        self.transitions.ids.retain(|id| overlap_of(p, *id).is_some());
        keys && fresh
    }
}

/// The name of a transition; without one, the crossfade.
pub fn name_of(registry: &Registry, transition: Option<&PluginRef>) -> &'static str {
    transition.and_then(|t| registry.transition(&t.plugin)).map_or_else(|| tr!("Crossfade"), |t| tr(t.info().name))
}

/// Back to a cut for each of `overlaps`.
pub fn remove(st: &mut State, overlaps: &[Overlap]) {
    let frame = st.doc.project.settings.frame_rate.frame_duration();
    let mut n = 0;
    st.doc.edit(n_("Delete transition"), |p| {
        for o in overlaps {
            n += transitions::remove(p, o.outgoing, o.incoming, frame).is_some() as usize;
        }
    });
    st.transitions.ids.clear();
    st.status = trn!("{n} transition deleted: a cut again", "{n} transitions deleted: cuts again", n);
}

/// Keeps what the transition of `o` is set to for [`paste`].
pub fn copy(st: &mut State, ctx: &egui::Context, o: &Overlap) {
    let Some(look) = transitions::look(&st.doc.project, o) else { return };
    let name = name_of(&st.rt.registry, look.transition.as_ref());
    st.transitions.copied = Some(look);
    st.transitions.paste = true;
    st.keys_clip.paste = false;
    crate::app::claim_clipboard(ctx);
    st.status = tr!("Transition “{name}” copied: pick others, or select clips, and press Ctrl+V", name = name);
}

/// Gives the copied transition to those picked, to the cuts of the selected clips, or to the one at
/// the cursor.
pub fn paste(st: &mut State) {
    let Some(look) = st.transitions.copied.clone() else { return };
    let (points, keep) = crate::library::points_at_hand(st);
    let name = name_of(&st.rt.registry, look.transition.as_ref());
    crate::library::put(st, n_("Paste transition"), &points, keep, name, |p, rt, _, point, frame| transitions::give(p, rt, point, &look, frame).is_some());
}

/// Plays the transition from `start` to `end`, with half a second before and after.
pub fn play(st: &mut State, start: Time, end: Time) {
    let margin = Time::from_seconds(0.5);
    st.region = Some(((start - margin).max(Time::ZERO), end + margin));
    st.use_region();
    st.play = true;
}

/// The same length for all of `overlaps`, each around its middle. Live: one step once it is done.
pub fn set_length(st: &mut State, overlaps: &[Overlap], length: Time) {
    let (rt, frame) = (st.rt.clone(), st.doc.project.settings.frame_rate.frame_duration());
    for o in overlaps {
        rveg_engine::edit::resize_overlap(&mut st.doc.project, &rt, o.outgoing, o.incoming, length, frame);
    }
    st.live(n_("Transition duration"));
}

/// In the right-click menu of a transition: play, replace, copy, paste, delete. Those picked with it
/// go along. `true`: something was done (the menu closes).
pub fn menu(ui: &mut egui::Ui, st: &mut State, incoming: Id) -> bool {
    let Some(this) = overlap_of(&st.doc.project, incoming) else { return false };
    let all = if st.transitions.ids.contains(&incoming) { st.picked_transitions() } else { vec![this] };
    let points: Vec<_> = all.iter().map(Overlap::point).collect();
    let mut done = false;
    if ui.button(icons::with(icons::PLAY, tr!("Preview"))).on_hover_text(tr!("Play the transition, with half a second before and after")).clicked() {
        play(st, this.start, this.end);
        done = true;
    }
    ui.menu_button(icons::with(icons::TRANSITION, tr!("Replace with")), |ui| {
        if let Some(pick) = crate::library::replace_menu(ui, st) {
            crate::library::apply(st, &points, &pick);
            done = true;
        }
    });
    if all.len() > 1 {
        ui.menu_button(icons::with(icons::DICE, tr!("A different one for each")), |ui| done |= crate::library::different_menu(ui, st));
    }
    if ui.add(egui::Button::new(icons::with(icons::COPY, tr!("Copy transition"))).shortcut_text(keys::key_of(Cmd::Copy))).clicked() {
        copy(st, ui.ctx(), &this);
        done = true;
    }
    if ui.add_enabled(st.transitions.copied.is_some(), egui::Button::new(icons::with(icons::PASTE, tr!("Paste transition"))).shortcut_text(keys::key_of(Cmd::Paste))).clicked() {
        paste(st);
        done = true;
    }
    if ui.add(egui::Button::new(icons::with(icons::TRASH, tr!("Delete transition"))).shortcut_text(keys::key_of(Cmd::Delete))).on_hover_text(tr!("Back to a cut, in the middle of the transition")).clicked() {
        remove(st, &all);
        done = true;
    }
    done
}

// ---- The handle on the timeline ---------------------------------------------------------------

/// Least width of a handle: a short transition keeps a small square.
pub const LEAST: f32 = 16.0;
/// Width of its two ends, which change the length.
const END: f32 = 7.0;

/// Where a handle goes in the overlap between `x0` and `x1`, above `bottom`, when there is `room`
/// (pixels) under the names of the clips; `narrowest`: the width of the shortest of the two clips.
pub fn band(x0: f32, x1: f32, bottom: f32, room: f32, narrowest: f32) -> Option<Rect> {
    let height = if room >= 36.0 { 17.0 } else { 12.0 };
    if room < height + 4.0 || (x1 - x0 < LEAST && narrowest < 3.0 * LEAST) {
        return None;
    }
    let (x0, x1) = if x1 - x0 < LEAST { ((x0 + x1 - LEAST) / 2.0, (x0 + x1 + LEAST) / 2.0) } else { (x0, x1) };
    Some(Rect::from_min_max(pos2(x0, bottom - height), pos2(x1, bottom)))
}

/// What `p` takes of the handle `r`: an end (`Some(true)`: the left one), or the whole
/// (`Some(None)`).
pub fn grip(r: Rect, p: Pos2) -> Option<Option<bool>> {
    let ends = r.width() >= 4.0 * END;
    if !r.expand2(vec2(if ends { 2.0 } else { 0.0 }, 1.0)).contains(p) {
        return None;
    }
    Some(match () {
        _ if ends && p.x < r.left() + END => Some(true),
        _ if ends && p.x > r.right() - END => Some(false),
        _ => None,
    })
}

/// Draws the handle `r`. `hot`: what the mouse takes of it.
pub fn paint_band(painter: &egui::Painter, r: Rect, name: &str, more: &str, picked: bool, hot: Option<Option<bool>>) {
    let (fill, line, text) = match (picked, hot.is_some()) {
        (true, _) => (theme::MARK, theme::BRIGHT, Color32::from_rgb(34, 24, 4)),
        (false, true) => (Color32::from_rgb(116, 84, 24), theme::BRIGHT, theme::BRIGHT),
        (false, false) => (Color32::from_rgba_unmultiplied(44, 34, 14, 235), theme::faded(theme::MARK, 0.75), Color32::from_rgb(255, 234, 164)),
    };
    painter.rect(r, 2.0, fill, Stroke::new(1.0, line), StrokeKind::Inside);
    let ends = r.width() >= 4.0 * END;
    if ends {
        for (left, x) in [(true, r.left() + 4.0), (false, r.right() - 4.0)] {
            let lit = hot == Some(Some(left));
            theme::vline(painter, x, (r.top() + 4.0..=r.bottom() - 4.0).into(), if lit { 3.0 } else { 1.5 }, if lit && !picked { theme::BRIGHT } else { text });
        }
    }
    let room = r.width() - if ends { 2.0 * END + 4.0 } else { 0.0 };
    let font = theme::font(theme::TINY);
    let whole = |s: String| painter.layout_no_wrap(s, font.clone(), text);
    // As much as fits: with the shape of its progress, its name, its name cut short, its icon.
    let galley = [icons::with(icons::TRANSITION, format!("{name} · {more}")), icons::with(icons::TRANSITION, name)].map(whole).into_iter().find(|g| g.size().x <= room);
    let galley = galley.unwrap_or_else(|| if room > 48.0 { theme::cut(painter, &icons::with(icons::TRANSITION, name), font.clone(), text, room) } else { whole(icons::TRANSITION.to_owned()) });
    let at = Align2::CENTER_CENTER.anchor_size(r.center(), galley.size());
    painter.with_clip_rect(r.intersect(painter.clip_rect())).galley(pos2(at.left().round(), at.top().round()), galley, text);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_short_transition_keeps_a_handle_as_long_as_its_clips_leave_room() {
        let wide = band(100.0, 180.0, 90.0, 55.0, 300.0).expect("band");
        assert_eq!((wide.left(), wide.right(), wide.bottom(), wide.height()), (100.0, 180.0, 90.0, 17.0));
        let short = band(100.0, 104.0, 90.0, 55.0, 300.0).expect("a square");
        assert_eq!((short.width(), short.center().x), (LEAST, 102.0));
        assert_eq!(band(100.0, 104.0, 90.0, 55.0, 30.0), None, "clips too short on screen");
        assert_eq!(band(100.0, 180.0, 90.0, 19.0, 300.0).map(|r| r.height()), Some(12.0), "the lowest track");
        assert_eq!(band(100.0, 180.0, 90.0, 10.0, 300.0), None);
    }

    #[test]
    fn the_ends_of_a_handle_are_apart_from_its_middle() {
        let r = band(100.0, 180.0, 90.0, 55.0, 300.0).unwrap();
        let at = |x: f32| grip(r, pos2(x, r.center().y));
        assert_eq!(at(101.0), Some(Some(true)));
        assert_eq!(at(99.0), Some(Some(true)), "a little outside");
        assert_eq!(at(140.0), Some(None));
        assert_eq!(at(178.0), Some(Some(false)));
        assert_eq!(at(190.0), None);
        assert_eq!(grip(r, pos2(140.0, r.top() - 5.0)), None);
        // Too short for ends: it only moves.
        let short = band(100.0, 104.0, 90.0, 55.0, 300.0).unwrap();
        assert_eq!(grip(short, pos2(short.left() + 1.0, short.center().y)), Some(None));
    }
}
