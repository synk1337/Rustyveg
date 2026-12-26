//! The timelines of the project ([`rveg_engine::timelines`]): their tabs above the tracks, and what
//! is done with them. Like the panels, a tab that is closed is only put away: its timeline stays in
//! the project's media.

use eframe::egui::{self, Align2, Rect, Sense, Stroke, pos2, vec2};
use rveg_core::i18n::n_;
use rveg_core::{tr, trn};
use rveg_engine::document::Place;
use rveg_engine::pieces::Piece;
use rveg_engine::timelines::{self, Kept};
use rveg_engine::{Id, Project};

use crate::app::{Payload, State};
use crate::media_ui::Item;
use crate::{dock, icons, media_ui, theme};

/// What the strip keeps from one frame to the next.
#[derive(Default)]
pub struct Tabs {
    /// The name being typed, and whether its field has the focus yet.
    renaming: Option<(Id, String, bool)>,
}

/// Widest title of a tab.
const WIDEST: f32 = 190.0;

fn name_of(p: &Project, id: Id) -> String {
    p.media_item(id).map_or_else(String::new, |m| m.name.clone())
}

/// The name of the timeline that is open, when there are others.
pub fn open_name(p: &Project) -> Option<String> {
    p.open_timeline.filter(|_| !p.timelines.is_empty()).map(|id| name_of(p, id))
}

// ---- What is done with them ----------------------------------------------------------------------

/// Opens the timeline of media `id`.
pub fn open(st: &mut State, id: Id) {
    st.source.shown = false;
    if st.keeping_place(|d| d.go_to(id)) {
        st.status = tr!("“{name}” is open", name = name_of(&st.doc.project, id));
    }
}

/// Opens `new`, made from `of`: one stays at the same moment, with the same region.
pub fn open_version(st: &mut State, of: Option<Id>, new: Id) {
    let place = match of.filter(|of| st.doc.project.open_timeline != Some(*of)) {
        Some(of) => st.doc.view.places.get(&of).copied().unwrap_or_default(),
        None => Place { region: st.region, cursor: st.cursor },
    };
    st.doc.view.places.insert(new, place);
    open(st, new);
}

/// A new one, empty, which is opened.
pub fn create(st: &mut State) {
    let mut new = None;
    st.doc.edit(n_("New timeline"), |p| {
        let name = timelines::free_name(p);
        new = Some(timelines::add(p, &name));
    });
    if let Some(id) = new {
        open(st, id);
        st.status = tr!("“{name}” is ready: place it in another timeline like any media", name = name_of(&st.doc.project, id));
    }
}

/// The selected clips become a timeline, and one clip of it takes their place.
pub fn nest(st: &mut State, ids: &[Id]) {
    if ids.is_empty() {
        st.status = tr!("Select the clips to put in a timeline of their own").into();
        return;
    }
    let mut made = None;
    st.doc.edit(n_("Nest in a new timeline"), |p| {
        let name = timelines::free_name(p);
        made = timelines::nest(p, ids, &name);
    });
    if let Some(made) = made {
        // Its tab is there, behind the one that is open.
        let mut tabs = st.doc.view.tabs_of(&st.doc.project);
        tabs.push(made.timeline);
        st.doc.view.tabs = tabs;
        st.status = tr!("Now in “{name}”: double-click its clip to open it", name = name_of(&st.doc.project, made.timeline));
        st.selection = made.clips;
        st.selected_track = None;
    }
}

/// The clips of a timeline take the place of its clips `ids`.
fn unnest(st: &mut State, ids: &[Id]) {
    let mut back = Vec::new();
    let rt = st.rt.clone();
    st.doc.edit(n_("Put the clips of a timeline back"), |p| ids.iter().for_each(|id| back.extend(timelines::unnest(p, &rt, *id))));
    if !back.is_empty() {
        st.status = trn!("{n} clip put back; the timeline stays in the project's media", "{n} clips put back; the timeline stays in the project's media", back.len());
        st.selection = back;
    }
}

fn duplicate(st: &mut State, id: Id) {
    let mut new = None;
    st.doc.edit(n_("Duplicate a timeline"), |p| {
        let name = tr!("{name} (copy)", name = name_of(p, id));
        new = timelines::duplicate(p, id, &name);
    });
    if let Some(new) = new {
        open_version(st, Some(id), new);
    }
}

fn rename(st: &mut State, id: Id, name: String) {
    st.doc.edit(n_("Rename a timeline"), |p| {
        if let Some(m) = p.media.iter_mut().find(|m| m.id == id) {
            m.name = name;
        }
    });
}

/// Puts its tab away; the one open gives way to the tab beside it.
fn close(st: &mut State, id: Id) {
    let mut tabs = st.doc.view.tabs_of(&st.doc.project);
    let Some(at) = tabs.iter().position(|t| *t == id).filter(|_| tabs.len() > 1) else { return };
    if st.doc.project.open_timeline == Some(id) {
        let beside = tabs[if at + 1 < tabs.len() { at + 1 } else { at - 1 }];
        open(st, beside);
    }
    tabs.remove(at);
    st.doc.view.tabs = tabs;
    st.status = tr!("“{name}” is put away: it stays in the project's media", name = name_of(&st.doc.project, id));
}

/// The tab after the one open, or before it.
pub fn next(st: &mut State, forward: bool) {
    let tabs = st.doc.view.tabs_of(&st.doc.project);
    let Some(at) = tabs.iter().position(|t| Some(*t) == st.doc.project.open_timeline) else { return };
    let n = tabs.len();
    if n > 1 {
        open(st, tabs[(at + if forward { 1 } else { n - 1 }) % n]);
    }
}

/// Media that would go inside themselves on the timeline that is open: `true`, and why.
pub fn refused(st: &mut State, media: impl IntoIterator<Item = Id>) -> bool {
    let p = &st.doc.project;
    let Some(id) = media.into_iter().find(|id| !p.can_place(*id)) else { return false };
    let name = name_of(p, id);
    st.status = if p.open_timeline == Some(id) {
        tr!("“{name}” is the timeline that is open: it cannot be placed inside itself", name = name)
    } else if p.open_timeline.is_some_and(|open| p.shown_in(Some(id)).contains(&open)) {
        tr!("“{name}” already shows the timeline that is open: only one of the two can be inside the other", name = name)
    } else {
        tr!("“{name}” cannot be placed here: too many timelines would be inside one another", name = name)
    };
    true
}

/// The clip of a timeline: its media.
pub fn timeline_of(p: &Project, clip: Id) -> Option<Id> {
    let media = rveg_engine::edit::video_event(p, clip).map(|e| e.media).or_else(|| rveg_engine::edit::audio_event(p, clip).map(|e| e.media))?;
    p.is_timeline(media).then_some(media)
}

/// What the menu of clip `id` has for them; `targets`: the clips it is about. `true`: done.
pub fn clip_menu(ui: &mut egui::Ui, st: &mut State, id: Id, targets: &[Id]) -> bool {
    if let Some(media) = timeline_of(&st.doc.project, id) {
        if ui.button(tr!("Open this timeline")).on_hover_text(tr!("Or double-click the clip")).clicked() {
            open(st, media);
            return true;
        }
        if crate::cameras_ui::clip_menu(ui, st, id, targets) {
            return true;
        }
        let check = timelines::unnest_check(&st.doc.project, id);
        let why = match check {
            Some(Err(Kept::OtherSize)) => tr!("Its picture does not have the size of this timeline"),
            _ => tr!("This clip has its own speed, frame, effects or volume, which would be lost"),
        };
        if ui.add_enabled(check == Some(Ok(())), egui::Button::new(tr!("Put its clips back here"))).on_hover_text(tr!("The clips of this timeline take the place of its clip")).on_disabled_hover_text(why).clicked() {
            unnest(st, if targets.contains(&id) { targets } else { std::slice::from_ref(&id) });
            return true;
        }
    }
    let nest_here = egui::Button::new(tr!("Nest in a new timeline")).shortcut_text(crate::keys::key_of(crate::keys::Cmd::Nest));
    if ui.add(nest_here).on_hover_text(tr!("They become a single clip, to be moved, slowed down, framed or given effects as one. Nothing is lost: it opens with a double-click")).clicked() {
        nest(st, targets);
        return true;
    }
    crate::align_ui::clip_menu(ui, st, id, targets)
}

// ---- The strip -----------------------------------------------------------------------------------

/// The tabs, above the tracks; nothing as long as there is only one timeline.
pub fn strip(ui: &mut egui::Ui, st: &mut State) {
    if st.doc.project.timelines.is_empty() {
        return;
    }
    let tabs = st.doc.view.tabs_of(&st.doc.project);
    let open_now = st.doc.project.open_timeline;
    let (bar, _) = ui.allocate_exact_size(vec2(ui.available_width(), theme::TABS), Sense::hover());
    let painter = ui.painter_at(bar);
    painter.rect_filled(bar, 0.0, theme::TABS_BG);
    let names: Vec<String> = tabs.iter().map(|id| icons::with(icons::TIMELINE, name_of(&st.doc.project, *id))).collect();
    let font = || theme::font(theme::TAB);
    let titles: Vec<_> = names.iter().map(|n| theme::cut(&painter, n, font(), theme::TEXT, WIDEST)).collect();
    // Room for the cross at the end of each.
    let widths: Vec<f32> = titles.iter().map(|g| g.size().x + CROSS).collect();
    let front = tabs.iter().position(|t| Some(*t) == open_now).unwrap_or(0);
    let shown = dock::fitting(&widths, front, bar.width() - 2.0 * PLUS_W);

    let mut act: Option<Done> = None;
    let mut places: Vec<(usize, Rect)> = Vec::new();
    let mut held: Option<(usize, egui::Pos2, bool)> = None;
    let mut x = bar.left();
    for &(k, w) in &shown {
        let (id, r) = (tabs[k], Rect::from_min_size(pos2(x, bar.top()), vec2(w, bar.height())));
        x += w;
        places.push((k, r));
        if let Some((_, text, focused)) = st.timelines.renaming.as_mut().filter(|n| n.0 == id) {
            let field = ui.put(r.shrink2(vec2(4.0, 3.0)), egui::TextEdit::singleline(text).font(font()).margin(vec2(4.0, 1.0)));
            if !*focused {
                *focused = true;
                field.request_focus();
            } else if field.lost_focus() {
                let text = text.trim().to_owned();
                if !ui.input(|i| i.key_pressed(egui::Key::Escape)) && !text.is_empty() {
                    act = Some(Box::new(move |st| rename(st, id, text)));
                }
                st.timelines.renaming = None;
            }
            continue;
        }
        let resp = ui.interact(r, egui::Id::unique(("timeline tab", id)), Sense::click_and_drag());
        let cross = Rect::from_center_size(pos2(r.right() - 12.0, r.center().y), vec2(16.0, 16.0));
        let on_cross = tabs.len() > 1 && resp.hover_pos().is_some_and(|p| cross.contains(p));
        let hot = resp.hovered() || resp.dragged();
        theme::tab(&painter, r, "", k == front, hot);
        let color = if k == front { theme::BRIGHT } else if hot { theme::TEXT } else { theme::DIM };
        let room = w - if tabs.len() > 1 { CROSS } else { 14.0 };
        let title = theme::cut(&painter, &names[k], font(), color, room);
        painter.galley(pos2(r.left() + 9.0, r.center().y - title.size().y / 2.0 + 0.5), title, color);
        if tabs.len() > 1 && (hot || k == front) {
            if on_cross {
                painter.rect_filled(cross, theme::ROUND, theme::HOVER);
            }
            painter.text(cross.center(), Align2::CENTER_CENTER, icons::CLOSE, theme::font(10.0), if on_cross { theme::BRIGHT } else { theme::DIM });
        }
        if resp.dragged() {
            // Onto the tracks, it is a clip; along the strip, it changes places.
            if k != front {
                let name = name_of(&st.doc.project, id);
                let marks = st.marks.get(&id).copied();
                media_ui::drag_label(ui.ctx(), &icons::with(icons::TIMELINE, &name));
                resp.dnd_set_drag_payload(Payload::Media(vec![(name, Piece::of(id, marks))]));
            }
            held = resp.interact_pointer_pos().map(|p| (k, p, false));
        } else if resp.drag_stopped() {
            held = resp.interact_pointer_pos().map(|p| (k, p, true));
        }
        if resp.middle_clicked() || (resp.clicked() && on_cross) {
            act = Some(Box::new(move |st| close(st, id)));
        } else if resp.double_clicked() {
            st.timelines.renaming = Some((id, name_of(&st.doc.project, id), false));
        } else if resp.clicked() && k != front {
            act = Some(Box::new(move |st| open(st, id)));
        }
        resp.context_menu(|ui| {
            if let Some(done) = tab_menu(ui, st, id, tabs.len() > 1) {
                act = Some(done);
                ui.close();
            }
        });
        resp.on_hover_ui(|ui| about(ui, st, id));
    }

    // Along the strip: where it would go.
    if let Some((k, p, dropped)) = held.filter(|(_, p, _)| bar.contains(*p)) {
        let to = places.iter().position(|(_, r)| p.x < r.center().x).unwrap_or(places.len());
        let edge = places.get(to).map_or(x, |(_, r)| r.left());
        let from = places.iter().position(|(i, _)| *i == k).unwrap_or(0);
        if to != from && to != from + 1 {
            painter.vline(edge.max(bar.left() + 1.0), bar.y_range(), Stroke::new(2.0, theme::ACCENT));
            if dropped {
                let before = places.get(to).map(|(i, _)| tabs[*i]);
                let mut order = tabs.clone();
                let moved = order.remove(k);
                let at = before.and_then(|b| order.iter().position(|t| *t == b)).unwrap_or(order.len());
                order.insert(at, moved);
                st.doc.view.tabs = order;
            }
        }
    }

    // A new one, and those that have no tab, or whose tab has no room.
    let r = Rect::from_min_size(pos2(x + 2.0, bar.top()), vec2(PLUS_W, bar.height()));
    let resp = ui.interact(r, egui::Id::unique("more timelines"), Sense::click());
    painter.text(r.center(), Align2::CENTER_CENTER, icons::PLUS, theme::font(13.0), if resp.hovered() { theme::BRIGHT } else { theme::DIM });
    let away: Vec<(Id, String)> = st.doc.project.timeline_names().into_iter().filter(|(id, _)| !shown.iter().any(|(k, _)| tabs[*k] == *id)).map(|(id, n)| (id, n.to_owned())).collect();
    egui::Popup::menu(&resp).show(|ui| {
        if ui.add(egui::Button::new(icons::with(icons::PLUS, tr!("New timeline"))).shortcut_text(crate::keys::key_of(crate::keys::Cmd::NewTimeline))).clicked() {
            act = Some(Box::new(create));
            ui.close();
        }
        if !away.is_empty() {
            ui.separator();
        }
        for (id, name) in away {
            if ui.button(icons::with(icons::TIMELINE, name)).clicked() {
                act = Some(Box::new(move |st| open(st, id)));
                ui.close();
            }
        }
    });
    resp.on_hover_text(tr!("New timeline, or one that was put away"));
    if let Some(act) = act {
        act(st);
    }
}

/// Room for the cross of a tab, after its title.
const CROSS: f32 = 26.0;
/// Width of the button after the tabs.
const PLUS_W: f32 = 28.0;

type Done = Box<dyn FnOnce(&mut State)>;

fn tab_menu(ui: &mut egui::Ui, st: &State, id: Id, several: bool) -> Option<Done> {
    let mut done: Option<Done> = None;
    if ui.button(tr!("Rename")).clicked() {
        let name = name_of(&st.doc.project, id);
        done = Some(Box::new(move |st| st.timelines.renaming = Some((id, name, false))));
    }
    if ui.button(tr!("Duplicate")).on_hover_text(tr!("To try something else without losing this one")).clicked() {
        done = Some(Box::new(move |st| duplicate(st, id)));
    }
    let here = st.doc.project.open_timeline == Some(id);
    if ui.add_enabled(!here && st.doc.project.can_place(id), egui::Button::new(tr!("Place at the cursor"))).on_hover_text(tr!("It becomes a clip of the timeline that is open; or drag its tab onto the tracks")).clicked() {
        done = Some(Box::new(move |st| media_ui::place(st, &[Piece::whole(id)], media_ui::Where::Cursor)));
    }
    ui.separator();
    if ui.add_enabled(several, egui::Button::new(tr!("Put its tab away"))).on_hover_text(tr!("The timeline stays in the project's media, and in the menu of the +")).clicked() {
        done = Some(Box::new(move |st| close(st, id)));
    }
    let uses = rveg_engine::pieces::uses(&st.doc.project).get(&id).copied().unwrap_or(0);
    let text = if uses == 0 { tr!("Delete").to_owned() } else { trn!("Delete, and its clip in another timeline", "Delete, and its {n} clips in other timelines", uses) };
    if ui.button(text).clicked() {
        done = Some(Box::new(move |st| delete(st, id)));
    }
    done
}

/// Takes a timeline out of the project, with its clips.
pub fn delete(st: &mut State, id: Id) {
    let name = name_of(&st.doc.project, id);
    media_ui::remove(st, &[Item::Media(id)], true);
    st.status = tr!("“{name}” deleted: Ctrl+Z brings it back", name = name);
}

/// A timeline under the mouse: its size, its length, where it is.
fn about(ui: &mut egui::Ui, st: &State, id: Id) {
    let p = &st.doc.project;
    ui.set_max_width(320.0);
    ui.label(theme::strong(name_of(p, id)));
    let (width, height) = p.timelines.iter().find(|t| t.media == id).map_or((p.settings.width, p.settings.height), |t| (t.width, t.height));
    let length = p.timeline(id).map_or(rveg_core::Time::ZERO, |t| t.end());
    ui.label(theme::note(format!("{width}×{height} · {}", crate::sound_library::length_text(length))));
    let inside: Vec<String> = p.each_timeline().filter(|t| t.plays().any(|m| m == id)).filter_map(|t| t.media).map(|m| format!("“{}”", name_of(p, m))).collect();
    if !inside.is_empty() {
        ui.label(theme::note(tr!("Placed in {names}", names = inside.join(", "))));
    }
    ui.label(theme::note(tr!("Double-click: rename · drag onto the tracks: place it")));
}

#[cfg(test)]
mod tests {
    use super::*;
    use rveg_core::Time;
    use rveg_engine::Document;

    fn s(x: f64) -> Time {
        Time::from_seconds(x)
    }

    #[test]
    fn one_works_from_a_timeline_to_another() {
        let mut st = State::new(Document::new(rveg_engine::demo::build()));
        assert_eq!(open_name(&st.doc.project), None);
        let first = st.doc.project.video_tracks.last().unwrap().events[0].id;
        (st.cursor, st.region) = (s(4.0), Some((s(3.0), s(5.0))));
        let ids = [first];
        nest(&mut st, &ids);
        let made = st.selection.clone();
        assert!(!made.is_empty() && st.status.contains("Timeline 2"));
        let inner = timeline_of(&st.doc.project, made[0]).unwrap();
        assert_eq!((st.doc.view.tabs_of(&st.doc.project).len(), st.doc.project.open_timeline != Some(inner)), (2, true), "it only opens when asked");

        open(&mut st, inner);
        assert_eq!((st.cursor, st.region, st.selection.len()), (Time::ZERO, None, 0));
        assert_eq!(open_name(&st.doc.project).as_deref(), Some("Timeline 2"));
        // Neither itself, nor the one that shows it.
        let main = st.doc.project.timeline_names()[0].0;
        assert!(refused(&mut st, [inner]) && st.status.contains("itself"));
        assert!(refused(&mut st, [main]) && st.status.contains("already"));
        st.set_cursor(s(1.0));
        next(&mut st, true);
        assert_eq!((st.doc.project.open_timeline, st.cursor, st.region), (Some(main), s(4.0), Some((s(3.0), s(5.0)))));
        next(&mut st, false);
        assert_eq!((st.doc.project.open_timeline, st.cursor), (Some(inner), s(1.0)));

        // Its tab put away, it stays; deleted, the project has only one again.
        close(&mut st, inner);
        assert_eq!((st.doc.project.open_timeline, st.doc.view.tabs_of(&st.doc.project).len()), (Some(main), 1));
        assert!(st.doc.project.is_timeline(inner));
        unnest(&mut st, &made[..1]);
        assert!(st.status.contains("put back"));
        delete(&mut st, inner);
        assert!(st.doc.project.timelines.is_empty() && st.doc.project.open_timeline.is_none());
        assert_eq!(st.cursor, s(4.0));
        while st.keeping_place(|d| d.undo()).is_some() {}
        assert_eq!(st.doc.project, rveg_engine::demo::build());
    }

    #[test]
    fn a_new_one_is_opened_and_can_be_copied() {
        let mut st = State::new(Document::new(rveg_engine::demo::build()));
        create(&mut st);
        let new = st.doc.project.open_timeline.unwrap();
        assert_eq!((st.doc.project.duration(), st.doc.view.tabs_of(&st.doc.project).len()), (Time::ZERO, 2));
        let main = st.doc.project.timeline_names()[0].0;
        st.sync_runtime();
        media_ui::place(&mut st, &[Piece::whole(main)], media_ui::Where::Cursor);
        assert_eq!(st.doc.project.duration(), rveg_engine::demo::build().duration());
        st.set_cursor(Time::from_millis(2500));
        duplicate(&mut st, new);
        assert_eq!(st.cursor, Time::from_millis(2500));
        assert_eq!(open_name(&st.doc.project).as_deref(), Some("Timeline 2 (copy)"));
        assert_eq!(st.doc.project.duration(), rveg_engine::demo::build().duration());
        rename(&mut st, new, "Intro".into());
        assert_eq!(st.doc.project.timeline_names().iter().map(|t| t.1).collect::<Vec<_>>(), ["Main timeline", "Intro", "Timeline 2 (copy)"]);
        // The main one is in the two others: it takes its clips away.
        delete(&mut st, main);
        assert_eq!((st.doc.project.timeline_names().len(), st.doc.project.duration()), (2, Time::ZERO));
        st.doc.project.validate().unwrap();
    }
}
