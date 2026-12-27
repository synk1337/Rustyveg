//! Takes: several versions of a shot in one clip ([`rveg_engine::takes`]). The mark of a clip that has
//! some opens their list, with a picture of each at the cursor; a key goes from one to the next.

use eframe::egui::{self, Align2, Color32, Rect, Sense, Stroke, StrokeKind, pos2, vec2};
use rveg_core::i18n::n_;
use rveg_core::{Time, tr, trn};
use rveg_engine::pieces::Piece;
use rveg_engine::takes::{self, Played, Refusal, Shown};
use rveg_engine::{Id, Project, edit};

use crate::app::State;
use crate::keys::{Cmd, key_of};
use crate::thumbs::Thumbs;
use crate::{icons, media_ui, spots_ui, theme};

/// What the lists keep from one frame to the next.
#[derive(Default)]
pub struct Lists {
    /// The list opened from the mark of a clip, and that mark: the list goes under it or above it.
    open: Option<(Id, egui::Rect)>,
    /// The name being typed, and whether its field has the focus yet.
    renaming: Option<(Id, String, bool)>,
}

/// What is asked of a take.
enum Asked {
    Play(Id),
    Remove(Id),
    Rename(Id, String),
}

/// Can this clip have takes: anything but a title, an adjustment or an empty place.
pub fn can(st: &State, clip: Id) -> bool {
    let p = &st.doc.project;
    let titled = |e: &rveg_engine::VideoEvent| p.is_adjustment(e.media) || rveg_engine::subtitles::is_title_clip(p, e);
    !spots_ui::is_card(p, clip) && takes::family(p, clip).first().is_some_and(|id| edit::video_event(p, *id).is_none_or(|e| !titled(e)))
}

// ---- What is done with them ----------------------------------------------------------------------

fn told(st: &mut State, clip: Id, done: Played) {
    if let (Some(i), all) = playing(&st.doc.project, clip) {
        st.status = tr!("Take {n} of {count}: “{name}”", n = i + 1, count = all.len(), name = all[i].name);
    }
    spots_ui::analyze(st, done.analyze);
}

fn playing(p: &Project, clip: Id) -> (Option<usize>, Vec<Shown>) {
    let all = takes::list(p, clip);
    (all.iter().position(|t| t.playing), all)
}

pub fn play(st: &mut State, clip: Id, take: Id) {
    let rt = st.rt.clone();
    let mut done = Played::default();
    st.doc.edit(n_("Change takes"), |p| done = takes::play(p, &rt, clip, take));
    told(st, clip, done);
}

/// The clips that change takes with those of `ids`, once each: the first of each family.
fn several(p: &Project, ids: &[Id]) -> Vec<Id> {
    let mut seen: Vec<Id> = Vec::new();
    for id in ids {
        if let Some(first) = takes::family(p, *id).first().filter(|f| !seen.contains(f)) {
            seen.push(*first);
        }
    }
    seen
}

/// The next take of the selected clips, otherwise of the one under the cursor (`here`).
pub fn next(st: &mut State, here: Option<Id>, back: bool) {
    let aimed = if st.selection.is_empty() { here.into_iter().collect() } else { st.selection.clone() };
    let clips: Vec<Id> = several(&st.doc.project, &aimed).into_iter().filter(|id| !takes::list(&st.doc.project, *id).is_empty()).collect();
    let Some(first) = clips.first().copied() else {
        st.status = tr!("This clip has only one take. Drop a media on it while holding Ctrl to add one").into();
        return;
    };
    let rt = st.rt.clone();
    let mut done = Played::default();
    st.doc.edit(n_("Change takes"), |p| {
        for id in &clips {
            done.analyze.extend(takes::next(p, &rt, *id, back).analyze);
        }
    });
    told(st, first, done);
}

/// Adds these to the takes of a clip; the first of them plays. Part of a step of the history.
fn put(p: &mut Project, rt: &rveg_engine::Runtime, clip: Id, pieces: &[Piece]) -> (Option<Played>, Option<Refusal>) {
    let (mut first, mut refused) = (None, None);
    for piece in pieces {
        match takes::add(p, rt, clip, piece, "") {
            Ok(id) => first = first.or(Some(id)),
            Err(why) => refused = Some(why),
        }
    }
    (first.map(|id| takes::play(p, rt, clip, id)), refused)
}

fn why(refused: Refusal) -> &'static str {
    match refused {
        Refusal::NotReady => tr!("This media cannot be used here"),
        Refusal::NoPicture => tr!("This clip has only a picture: its takes need one"),
        Refusal::NoSound => tr!("This clip is a sound: its takes need one"),
    }
}

/// These pieces become takes of a clip.
pub fn add(st: &mut State, clip: Id, pieces: &[Piece]) {
    if st.not_ready(pieces.iter().map(|p| p.media)) {
        return;
    }
    let rt = st.rt.clone();
    let mut done = (None, None);
    st.doc.edit(n_("Add takes"), |p| done = put(p, &rt, clip, pieces));
    match done {
        (Some(played), _) => {
            st.selection = vec![clip];
            told(st, clip, played);
        }
        (None, Some(refused)) => st.status = why(refused).into(),
        (None, None) => {}
    }
}

/// Files that have just joined the project become takes of a clip: part of the same step. Returns
/// what to say of it.
pub fn receive(st: &mut State, clip: Id, media: &[Id]) -> String {
    let rt = st.rt.clone();
    let pieces: Vec<Piece> = media.iter().filter(|m| rt.error(**m).is_none()).map(|m| Piece::of(*m, st.marks.get(m).copied())).collect();
    match put(&mut st.doc.project, &rt, clip, &pieces) {
        (Some(played), _) => {
            told(st, clip, played);
            std::mem::take(&mut st.status)
        }
        (None, refused) => why(refused.unwrap_or(Refusal::NotReady)).to_owned(),
    }
}

/// The selected clips become the takes of the first of them.
pub fn stack(st: &mut State, ids: &[Id]) {
    let rt = st.rt.clone();
    let mut base = None;
    st.doc.edit(n_("Stack as takes"), |p| base = takes::stack(p, &rt, ids));
    let Some(base) = base else {
        st.status = tr!("Select several clips to make them the takes of one").into();
        return;
    };
    st.selection = vec![base];
    let n = takes::list(&st.doc.project, base).len();
    st.status = trn!("One clip with {n} take: {key} plays the next one", "One clip with {n} takes: {key} plays the next one", n, key = crate::keys::said(Cmd::NextTake));
}

fn spread(st: &mut State, clip: Id) {
    let rt = st.rt.clone();
    let mut made = Vec::new();
    st.doc.edit(n_("Takes on tracks"), |p| made = takes::spread(p, &rt, clip));
    st.selection = std::iter::once(clip).chain(made).collect();
    st.status = tr!("Each take has its own track: the one that was playing stays on top").into();
}

fn keep_only(st: &mut State, clips: &[Id]) {
    st.doc.edit(n_("Keep this take only"), |p| clips.iter().for_each(|id| takes::keep_playing(p, *id)));
    st.status = tr!("Only the take that was playing is left").into();
}

fn apply(st: &mut State, clip: Id, asked: Asked) {
    match asked {
        Asked::Play(take) => play(st, clip, take),
        Asked::Remove(take) => {
            let rt = st.rt.clone();
            let mut done = Played::default();
            st.doc.edit(n_("Remove a take"), |p| done = takes::remove(p, &rt, clip, take));
            told(st, clip, done);
        }
        Asked::Rename(take, name) => drop(st.doc.edit(n_("Rename a take"), |p| takes::rename(p, clip, take, &name))),
    }
}

// ---- Their list ----------------------------------------------------------------------------------

/// Size of the picture of a take.
const PICTURE: egui::Vec2 = vec2(80.0, 45.0);

/// The takes of a clip, one under the other: a click plays one. `thumbs`: with their pictures.
fn list(ui: &mut egui::Ui, st: &mut State, clip: Id, mut thumbs: Option<&mut Thumbs>) {
    let all = takes::list(&st.doc.project, clip);
    let rate = st.doc.project.settings.frame_rate;
    let filmed = takes::family(&st.doc.project, clip).first().and_then(|id| edit::video_event(&st.doc.project, *id)).cloned();
    if filmed.is_none() {
        thumbs = None;
    }
    let height = if thumbs.is_some() { PICTURE.y + 8.0 } else { theme::ROW + 2.0 };
    let mut asked = None;
    for (i, t) in all.iter().enumerate() {
        let (r, resp) = ui.allocate_exact_size(vec2(ui.available_width(), height), Sense::click());
        let painter = ui.painter_at(r);
        let hot = resp.contains_pointer();
        painter.rect_filled(r, theme::ROUND, if t.playing { theme::CHOSEN } else if hot { theme::HOVER } else { theme::RAISED });
        let color = if t.playing { theme::BRIGHT } else { theme::TEXT };
        painter.text(pos2(r.left() + 13.0, r.center().y), Align2::CENTER_CENTER, i + 1, theme::font(theme::SMALL), if t.playing { theme::BRIGHT } else { theme::DIM });
        let mut x = r.left() + 26.0;
        if let (Some(thumbs), Some(e)) = (thumbs.as_deref_mut(), &filmed) {
            let seen = takes::as_played(e, t.id);
            let src = st.rt.shown(&seen);
            let local = (st.cursor - e.start).max(Time::ZERO).min(e.length);
            let at = Time::from_seconds(crate::timeline::seconds_shown(&seen, src.as_ref(), local));
            let place = Rect::from_min_size(pos2(x, r.top() + 4.0), PICTURE);
            painter.rect_filled(place, 2.0, theme::STAGE);
            media_ui::paint_frame(ui.ctx(), thumbs, &painter, place, &src, at);
            if t.playing {
                painter.rect_stroke(place, 2.0, Stroke::new(1.0, theme::ACCENT), StrokeKind::Inside);
            }
            x = place.right() + 8.0;
        }
        let cross = Rect::from_center_size(pos2(r.right() - 14.0, r.center().y), vec2(20.0, 20.0));
        if let Some((_, text, focused)) = st.takes.renaming.as_mut().filter(|n| n.0 == t.id) {
            let field = Rect::from_min_max(pos2(x - 2.0, r.center().y - 10.0), pos2(r.right() - 6.0, r.center().y + 10.0));
            let field = ui.put(field, egui::TextEdit::singleline(text).font(theme::font(theme::BODY)).margin(vec2(4.0, 1.0)));
            if !*focused {
                *focused = true;
                field.request_focus();
            } else if field.lost_focus() {
                let text = text.trim().to_owned();
                if !ui.input(|i| i.key_pressed(egui::Key::Escape)) && !text.is_empty() && text != t.name {
                    asked = Some(Asked::Rename(t.id, text));
                }
                st.takes.renaming = None;
            }
            continue;
        }
        let from = painter.layout_no_wrap(rate.timecode(t.from), theme::digits(theme::TINY), if t.playing { theme::faded(theme::BRIGHT, 0.8) } else { theme::DIM });
        let room = cross.left() - 4.0 - x;
        if thumbs.is_some() {
            let name = theme::cut(&painter, &t.name, theme::font(theme::BODY), color, room);
            painter.galley(pos2(x, r.center().y - 8.0 - name.size().y / 2.0), name, color);
            painter.galley(pos2(x, r.center().y + 9.0 - from.size().y / 2.0), from, color);
        } else {
            let beside = from.size().x + 8.0;
            let shown = room > beside + 40.0;
            let name = theme::cut(&painter, &t.name, theme::font(theme::BODY), color, if shown { room - beside } else { room });
            painter.galley(pos2(x, r.center().y - name.size().y / 2.0), name, color);
            if shown {
                painter.galley(pos2(cross.left() - 4.0 - from.size().x, r.center().y - from.size().y / 2.0), from, color);
            }
        }
        if hot {
            let on = ui.interact(cross, resp.id.with("remove"), Sense::click()).on_hover_text(tr!("Remove this take. Its media stays in the project"));
            painter.text(cross.center(), Align2::CENTER_CENTER, icons::CLOSE, theme::font(12.0), if on.hovered() { theme::BRIGHT } else { theme::DIM });
            if on.clicked() {
                asked = Some(Asked::Remove(t.id));
            }
        }
        if resp.double_clicked() {
            st.takes.renaming = Some((t.id, t.name.clone(), false));
        } else if resp.clicked() && !t.playing && asked.is_none() {
            asked = Some(Asked::Play(t.id));
        }
        resp.on_hover_text(tr!("Click: play this take · double-click: rename it"));
    }
    if let Some(asked) = asked {
        apply(st, clip, asked);
    }
}

/// The section of the properties of a clip: nothing for one that has a single take.
pub fn section(ui: &mut egui::Ui, st: &mut State, clip: Id) {
    let all = takes::list(&st.doc.project, clip);
    let Some(i) = all.iter().position(|t| t.playing) else { return };
    let mut step = None;
    let open = theme::fold_with(ui, "takes", &icons::with(icons::TAKES, tr!("Takes  {n}/{count}", n = i + 1, count = all.len())), true, 54.0, |ui| {
        if theme::tool(ui, icons::ARROW_UP, crate::keys::with_key(tr!("Previous take"), Cmd::PrevTake)).clicked() {
            step = Some(true);
        }
        if theme::tool(ui, icons::ARROW_DOWN, crate::keys::with_key(tr!("Next take"), Cmd::NextTake)).clicked() {
            step = Some(false);
        }
    });
    if open {
        list(ui, st, clip, None);
    }
    if let Some(back) = step {
        let rt = st.rt.clone();
        let mut done = Played::default();
        st.doc.edit(n_("Change takes"), |p| done = takes::next(p, &rt, clip, back));
        told(st, clip, done);
    }
}

/// The list opened from the mark of a clip, over the timeline.
pub fn popup(ui: &egui::Ui, st: &mut State, thumbs: &mut Thumbs) {
    let Some((clip, at)) = st.takes.open.filter(|(id, _)| !takes::list(&st.doc.project, *id).is_empty()) else {
        st.takes.open = None;
        return;
    };
    let mut open = true;
    egui::Popup::new(egui::Id::unique("takes of a clip"), ui.ctx().clone(), at, ui.layer_id())
        .kind(egui::PopupKind::Menu)
        .align(egui::RectAlign::BOTTOM_START)
        .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
        .open_bool(&mut open)
        .width(320.0)
        .show(|ui| {
            ui.spacing_mut().item_spacing.y = 3.0;
            ui.set_width(320.0);
            let tall = (ui.ctx().content_rect().height() * 0.6).max(160.0);
            egui::ScrollArea::vertical().max_height(tall).show(ui, |ui| list(ui, st, clip, Some(thumbs)));
            ui.separator();
            commands(ui, st, clip, &[clip]);
        });
    if !open {
        st.takes.open = None;
    }
}

/// Opens the list of the takes of a clip, or closes it.
pub fn toggle(st: &mut State, clip: Id, at: egui::Rect) {
    st.takes.open = if st.takes.open.is_some_and(|o| o.0 == clip) { None } else { Some((clip, at)) };
}

/// The commands that concern all the takes of these clips.
fn commands(ui: &mut egui::Ui, st: &mut State, clip: Id, clips: &[Id]) {
    if ui.button(tr!("Keep only the one that plays")).on_hover_text(tr!("The clip becomes a clip like any other. The media of the other takes stay in the project")).clicked() {
        keep_only(st, clips);
        ui.close();
    }
    if clips.len() == 1 && ui.button(tr!("Put each take on its own track")).on_hover_text(tr!("They become clips again, one under the other, at the same time")).clicked() {
        spread(st, clip);
        ui.close();
    }
}

/// The lines about takes in the menu of a clip; `true`: something was done.
pub fn menu(ui: &mut egui::Ui, st: &mut State, clip: Id, targets: &[Id]) -> bool {
    let mut done = false;
    let clips = several(&st.doc.project, targets);
    let with: Vec<Id> = clips.iter().copied().filter(|id| !takes::list(&st.doc.project, *id).is_empty()).collect();
    if clips.len() > 1 {
        let button = egui::Button::new(icons::with(icons::TAKES, tr!("Stack as takes")));
        done = ui.add(button).on_hover_text(tr!("They become a single clip that plays the first of them. The others wait in it, to be compared in place: each keeps its passage and its framing")).clicked();
        if done {
            stack(st, targets);
        }
    }
    let all = takes::list(&st.doc.project, clip);
    if let Some(i) = all.iter().position(|t| t.playing) {
        ui.menu_button(icons::with(icons::TAKES, tr!("Takes  {n}/{count}", n = i + 1, count = all.len())), |ui| {
            for t in &all {
                if ui.radio(t.playing, &t.name).clicked() {
                    play(st, clip, t.id);
                    done = true;
                }
            }
            ui.separator();
            for (text, cmd) in [(tr!("Next take"), Cmd::NextTake), (tr!("Previous take"), Cmd::PrevTake)] {
                if ui.add(egui::Button::new(text).shortcut_text(key_of(cmd))).clicked() {
                    let picked = std::mem::replace(&mut st.selection, targets.to_vec());
                    next(st, None, cmd == Cmd::PrevTake);
                    st.selection = picked;
                    done = true;
                }
            }
            ui.separator();
            commands(ui, st, clip, &with);
        });
    }
    done
}

// ---- Their mark on a clip ------------------------------------------------------------------------

/// Where the mark of a clip goes: at the left end of its strip, whose visible part starts at `left`.
/// `None`: no room for it before `right`.
pub fn mark_rect(left: f32, right: f32, top: f32, height: f32, (n, count): (usize, usize)) -> Option<Rect> {
    let digits = [n, count].iter().map(|n| n.max(&1).ilog10() + 1).sum::<u32>();
    let r = Rect::from_min_size(pos2(left, top + 1.5), vec2(14.0 + 6.0 * digits as f32, height - 3.0));
    (r.right() + 4.0 <= right).then_some(r)
}

pub fn paint_mark(painter: &egui::Painter, r: Rect, (n, count): (usize, usize), hot: bool) {
    painter.rect_filled(r, 2.0, if hot { theme::BRIGHT } else { Color32::from_black_alpha(130) });
    painter.text(r.center(), Align2::CENTER_CENTER, format!("{n}/{count}"), theme::font(theme::TINY), if hot { theme::FIELD } else { theme::BRIGHT });
}

#[cfg(test)]
mod tests {
    use super::*;
    use rveg_engine::pieces;

    #[test]
    fn the_takes_of_the_selection_change_together() {
        let mut st = State::new(rveg_engine::Document::new(rveg_engine::demo::build()));
        let clips: Vec<Id> = st.doc.project.video_tracks.iter().flat_map(|t| &t.events).map(|e| e.id).filter(|id| can(&st, *id)).take(2).collect();
        let media = edit::video_event(&st.doc.project, clips[0]).unwrap().media;
        next(&mut st, Some(clips[0]), false);
        assert!(!st.doc.is_dirty(), "only one take: nothing happens");
        for id in &clips {
            add(&mut st, *id, &[Piece::whole(media)]);
            assert_eq!(playing(&st.doc.project, *id).0, Some(1), "the new one plays");
        }
        st.selection = clips.clone();
        next(&mut st, None, false);
        assert!(clips.iter().all(|id| playing(&st.doc.project, *id).0 == Some(0)));
        st.doc.undo();
        assert!(clips.iter().all(|id| playing(&st.doc.project, *id).0 == Some(1)), "one step");
        keep_only(&mut st, &clips);
        assert!(clips.iter().all(|id| takes::list(&st.doc.project, *id).is_empty()));
    }

    #[test]
    fn stacked_clips_leave_one_selected() {
        let mut st = State::new(rveg_engine::Document::new(rveg_engine::demo::build()));
        let media = st.doc.project.video_tracks.iter().flat_map(|t| &t.events).find(|e| can(&st, e.id)).unwrap().media;
        let end = st.doc.project.duration();
        let rt = st.rt.clone();
        let mut ids = Vec::new();
        st.doc.edit("test", |p| {
            for k in 0..3 {
                ids.extend(pieces::place(p, &rt, &Piece::of(media, Some((Time::ZERO, Time::from_seconds(1.0)))), end + Time::from_seconds(k as f64), 0, 0));
            }
        });
        stack(&mut st, &ids);
        assert_eq!(st.selection.len(), 1);
        assert_eq!(takes::list(&st.doc.project, st.selection[0]).len(), 3);
        let base = st.selection[0];
        spread(&mut st, base);
        assert!(st.selection.len() >= 3);
    }

    #[test]
    fn the_mark_has_room_or_is_not_there() {
        assert_eq!(mark_rect(10.0, 30.0, 0.0, 16.0, (1, 3)), None);
        assert_eq!(mark_rect(10.0, 60.0, 0.0, 16.0, (1, 3)).unwrap().width(), 26.0);
        assert_eq!(mark_rect(10.0, 60.0, 0.0, 16.0, (9, 12)).unwrap().width(), 32.0);
    }
}
