//! The bar that finds something on the timelines (Ctrl+F, [`rveg_engine::search`]): a clip by its
//! name, its title, its effects or what is said in it, a marker, a track. What answers is lit on the
//! timeline, the rest steps back; Enter goes from one to the next, on the other timelines too.

use std::collections::HashSet;

use eframe::egui::{self, Align2, Color32, Key, Rect, RichText, Sense, pos2, vec2};
use rveg_core::{PluginRef, Time, tr, trn};
use rveg_engine::edit::{self, Kind};
use rveg_engine::registry::Registry;
use rveg_engine::search::{self, Found, What};
use rveg_engine::{Id, folders};

use crate::app::State;
use crate::{icons, theme};

/// Height of the bar.
const HEIGHT: f32 = 30.0;
/// Width of the list of all that was found.
const LIST_W: f32 = 460.0;

#[derive(Default)]
pub struct Search {
    open: bool,
    text: String,
    /// The field is to have the keyboard.
    focus: bool,
    /// The list is shown.
    pub list: bool,
    found: Vec<Found>,
    /// The one shown, and whether one went to it.
    at: usize,
    there: bool,
    /// What `found` was made for: the text, and the state of the project.
    made: Option<(String, u64)>,
    /// The clips found.
    clips: HashSet<Id>,
    /// Which one the list has in sight, and how far it is scrolled.
    listed: (Option<usize>, f32),
    /// A track to bring into view, on the timeline that is open.
    pub reveal: Option<(Kind, usize)>,
}

impl Search {
    /// Whether something is looked for: what does not answer steps back.
    pub fn on(&self) -> bool {
        self.open && !self.text.trim().is_empty()
    }

    /// Whether clip `id` answers.
    pub fn finds(&self, id: Id) -> bool {
        self.clips.contains(&id)
    }

    fn current(&self) -> Option<&Found> {
        self.found.get(self.at)
    }
}

/// What an effect or a transition is called, in the language of the interface and in English.
fn names(registry: &Registry, r: &PluginRef) -> Vec<String> {
    registry.info(&r.plugin).map_or_else(|| vec![r.name.clone()], |i| vec![rveg_engine::plugins::name_of(i).to_owned(), i.name.to_owned()])
}

/// Opens the bar, or gives it the keyboard back.
pub fn open(st: &mut State) {
    st.search.open = true;
    st.search.focus = true;
    st.search.made = None;
}

fn close(st: &mut State) {
    st.search.open = false;
    st.search.clips.clear();
}

/// Looks again when the text or the project changed. A new text shows the first answer from the
/// cursor on, without moving it.
fn refresh(st: &mut State) {
    let now = (st.search.text.clone(), st.doc.revision());
    if st.search.made.as_ref() == Some(&now) {
        return;
    }
    let asked = st.search.made.as_ref().is_none_or(|m| m.0 != now.0);
    let before = st.search.current().cloned();
    let found = search::find(&st.doc.project, &now.0, &|r| names(&st.rt.registry, r));
    st.search.clips = found.iter().flat_map(|f| f.clips.iter().copied()).collect();
    if asked {
        st.search.at = nearest(&found, open_timeline(st), st.cursor);
        st.search.there = false;
    } else {
        // The same one as before, wherever it is now.
        let same = before.and_then(|b| found.iter().position(|f| (f.what, &f.clips, &f.text, f.at) == (b.what, &b.clips, &b.text, b.at)).or_else(|| found.iter().position(|f| f.at >= b.at && f.timeline == b.timeline)));
        st.search.at = same.unwrap_or(st.search.at).min(found.len().saturating_sub(1));
    }
    st.search.found = found;
    st.search.made = Some(now);
    if asked {
        show(st);
    }
}

fn open_timeline(st: &State) -> Option<Id> {
    st.doc.project.open_timeline.filter(|_| !st.doc.project.timelines.is_empty())
}

/// The first one from time `t` on, on the timeline `on`; otherwise the first of all.
fn nearest(found: &[Found], on: Option<Id>, t: Time) -> usize {
    found.iter().position(|f| f.timeline == on && f.at >= t && !matches!(f.what, What::Track | What::Folder)).unwrap_or(0)
}

/// Brings the one shown into view, if it is on the timeline that is open.
fn show(st: &mut State) {
    let open = open_timeline(st);
    let Some(f) = st.search.current().filter(|f| f.timeline == open) else { return };
    let (at, track, still) = (f.at, f.track, matches!(f.what, What::Track | What::Folder));
    if !still {
        st.show_time = Some(at);
    }
    st.search.reveal = track;
}

/// Goes to the answer number `i`: its timeline opens, the cursor is on it, it is selected.
pub fn go(st: &mut State, i: usize) {
    let Some(f) = st.search.found.get(i).cloned() else { return };
    if let Some(timeline) = f.timeline.filter(|t| st.doc.project.open_timeline != Some(*t)) {
        crate::timelines_ui::open(st, timeline);
        // The answers are the same, the timeline that is open first: this one is elsewhere now.
        refresh(st);
        st.search.at = st.search.found.iter().position(|g| *g == f).unwrap_or(0);
    } else {
        st.search.at = i;
    }
    st.search.there = true;
    st.source.shown = false;
    match (f.what, f.track) {
        (What::Track, Some((kind, i))) => {
            if let Some(lane) = folders::lanes(&st.doc.project, kind).get(i) {
                st.pick_tracks(lane.0, vec![lane.0]);
            }
        }
        (What::Folder, Some((kind, i))) => {
            if let Some((id, Some(folder))) = folders::lanes(&st.doc.project, kind).get(i).copied() {
                let all = folders::tracks(&st.doc.project, folder);
                st.pick_tracks(id, all);
            }
        }
        (What::Marker, _) => {
            st.set_cursor(f.at);
            let found = st.doc.project.markers.iter().find(|m| m.time == f.at && m.label == f.text).map(|m| m.id);
            st.choose_markers(found.into_iter().collect());
        }
        _ => {
            st.set_cursor(f.at);
            st.selection = f.clips;
            st.selected_track = None;
            st.selected_media = None;
        }
    }
    show(st);
}

/// The next one, or the one before; the one shown first, if one is not there yet.
pub fn step(st: &mut State, back: bool) {
    refresh(st);
    let n = st.search.found.len();
    if n == 0 {
        return;
    }
    let at = st.search.at;
    let to = match (st.search.there, back) {
        (false, false) => at,
        (_, true) => (at + n - 1) % n,
        (true, false) => (at + 1) % n,
    };
    go(st, to);
}

/// Selects the clips found on the timeline that is open.
fn select_all(st: &mut State) {
    let p = &st.doc.project;
    let mut ids: Vec<Id> = Vec::new();
    for id in st.search.found.iter().flat_map(|f| &f.clips) {
        if edit::locate(p, *id).is_some() && !ids.contains(id) {
            ids.push(*id);
        }
    }
    if ids.is_empty() {
        st.status = tr!("No clip to select on this timeline").into();
        return;
    }
    st.status = trn!("{n} clip selected", "{n} clips selected", ids.len());
    st.selection = ids;
    (st.selected_track, st.selected_media) = (None, None);
}

/// The icon of an answer, what it is, and its color.
fn kind_of(what: What) -> (&'static str, &'static str, Color32) {
    match what {
        What::Picture => (icons::FILM, tr!("Clip"), theme::VIDEO),
        What::Sound => (icons::MUSIC, tr!("Sound"), theme::AUDIO),
        What::Title => (icons::PENCIL, tr!("Title"), theme::MARK),
        What::Take => (icons::TAKES, tr!("Take"), theme::VIDEO),
        What::Effect => (icons::WAND, tr!("Effect"), theme::GOOD),
        What::Tag => (icons::TAG, tr!("Tag or note"), theme::ACCENT),
        What::Speech => (icons::CHAT, tr!("Speech"), theme::AUDIO),
        What::Marker => (icons::FLAG, tr!("Marker"), theme::MARK),
        What::Track => (icons::TRACKS, tr!("Track"), theme::DIM),
        What::Folder => (icons::FOLDER, tr!("Folder of tracks"), theme::DIM),
    }
}

/// What an answer says, and where it is.
fn told(st: &State, f: &Found) -> (String, String) {
    let text = if f.name.is_empty() { f.text.clone() } else { format!("{} · {}", f.text, f.name) };
    let mut place = match f.what {
        What::Track | What::Folder => String::new(),
        _ => st.doc.project.settings.frame_rate.timecode(f.at),
    };
    if let Some(name) = f.timeline.filter(|t| st.doc.project.open_timeline != Some(*t)).and_then(|t| st.doc.project.media_item(t)).map(|m| &m.name) {
        place = format!("{place}  {}", icons::with(icons::TIMELINE, name));
    }
    (text, place.trim().to_owned())
}

/// The bar, above the tracks, while it is open.
pub fn bar(ui: &mut egui::Ui, st: &mut State) {
    if !st.search.open {
        return;
    }
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), HEIGHT), Sense::hover());
    ui.painter().rect_filled(rect, 0.0, theme::BAR);
    ui.painter().rect_filled(Rect::from_min_max(pos2(rect.left(), rect.bottom() - 1.0), rect.max), 0.0, theme::BG);
    let mut inner = ui.new_child(egui::UiBuilder::new().max_rect(rect.shrink2(vec2(6.0, 3.0))).layout(egui::Layout::left_to_right(egui::Align::Center)));
    let ui = &mut inner;
    ui.spacing_mut().item_spacing.x = 4.0;

    let id = egui::Id::unique("find on the timeline");
    let mut text = std::mem::take(&mut st.search.text);
    let field = theme::search_as(ui, id, &mut text, tr!("Name, title, effect, words said…"), (rect.width() * 0.28).clamp(140.0, 300.0));
    st.search.text = text;
    if std::mem::take(&mut st.search.focus) {
        field.request_focus();
        theme::choose_all(ui, id, &st.search.text);
    }
    let field = field.on_hover_text(tr!("Finds clips by their name, the words of their title, their effects, their takes and what is said in them (once their text was heard), markers, tracks and folders, on all the timelines"));
    let (enter, escape, shift) = ui.input(|i| (i.key_pressed(Key::Enter), i.key_pressed(Key::Escape), i.modifiers.shift));
    if field.lost_focus() && escape {
        close(st);
        return;
    }
    refresh(st);
    if field.lost_focus() && enter {
        step(st, shift);
        // The keyboard stays there: again Enter, again the next one.
        field.request_focus();
    }

    let n = st.search.found.len();
    let looking = st.search.on();
    if theme::tool_if(ui, n > 0, icons::ARROW_UP, false, tr!("The one before (Shift+Enter)")).clicked() {
        step(st, true);
    }
    if theme::tool_if(ui, n > 0, icons::ARROW_DOWN, false, tr!("Next one (Enter)")).clicked() {
        step(st, false);
    }
    let count = if !looking {
        String::new()
    } else if n == 0 {
        tr!("Nothing").to_owned()
    } else {
        format!("{} / {}{}", st.search.at + 1, n, if n >= search::MOST { "+" } else { "" })
    };
    ui.label(RichText::new(count).font(theme::digits(theme::SMALL)).color(if looking && n == 0 { theme::WARN } else { theme::BRIGHT }));

    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
        if theme::tool(ui, icons::CLOSE, tr!("Close (Esc)")).clicked() {
            close(st);
            return;
        }
        let mut list = st.search.list;
        let button = theme::tool_if(ui, n > 0, icons::LIST, list && n > 0, tr!("The list of all that was found"));
        if button.clicked() {
            list = !list;
        }
        st.search.list = list;
        egui::Popup::from_response(&button).align(egui::RectAlign::TOP_END).kind(egui::PopupKind::Popup).close_behavior(egui::PopupCloseBehavior::IgnoreClicks).width(LIST_W).open(list && n > 0).show(|ui| all(ui, st));
        if theme::tool_if(ui, !st.search.clips.is_empty(), icons::LASSO, false, tr!("Select all the clips found on this timeline")).clicked() {
            select_all(st);
        }
        // The one shown, in the room that is left.
        if let Some(f) = st.search.current().filter(|_| looking) {
            let ((icon, what, color), (text, place)) = (kind_of(f.what), told(st, f));
            ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                ui.add_space(8.0);
                ui.label(RichText::new(icon).color(color)).on_hover_text(what);
                if !place.is_empty() {
                    ui.label(RichText::new(place).font(theme::digits(theme::SMALL)).color(theme::DIM));
                }
                theme::line(ui, RichText::new(text).color(theme::TEXT));
            });
        }
    });
}

/// All that was found, one line each: a click goes there.
fn all(ui: &mut egui::Ui, st: &mut State) {
    ui.set_width(LIST_W);
    let n = st.search.found.len();
    let row = theme::ROW + 1.0;
    let tall = (ui.ctx().content_rect().height() * 0.42).clamp(120.0, 460.0).min(row * n as f32);
    let mut to = None;
    ui.spacing_mut().item_spacing.y = 0.0;
    // The one shown stays in sight.
    let mut area = egui::ScrollArea::vertical().max_height(tall).auto_shrink([false, true]);
    let (listed, offset) = st.search.listed;
    if listed != Some(st.search.at) {
        let y = st.search.at as f32 * row;
        if y < offset || y + row > offset + tall {
            area = area.vertical_scroll_offset((y - tall / 2.0).max(0.0));
        }
    }
    let out = area.show_rows(ui, row, n, |ui, range| {
        for i in range {
            let f = &st.search.found[i];
            let ((icon, what, color), (text, place)) = (kind_of(f.what), told(st, f));
            let (r, resp) = ui.allocate_exact_size(vec2(ui.available_width(), row), Sense::click());
            let p = ui.painter_at(r);
            let here = i == st.search.at;
            if here || resp.hovered() {
                p.rect_filled(r, theme::ROUND, if here { theme::CHOSEN } else { theme::HOVER });
            }
            p.text(pos2(r.left() + 14.0, r.center().y), Align2::CENTER_CENTER, icon, theme::font(13.0), if here { theme::BRIGHT } else { color });
            let place = theme::cut(&p, &place, theme::digits(theme::SMALL), if here { theme::BRIGHT } else { theme::DIM }, r.width() * 0.5);
            let text = theme::cut(&p, &text, theme::font(theme::BODY), if here { theme::BRIGHT } else { theme::TEXT }, r.width() - place.size().x - 44.0);
            p.galley(pos2(r.left() + 28.0, r.center().y - text.size().y / 2.0), text, theme::TEXT);
            p.galley(pos2(r.right() - 8.0 - place.size().x, r.center().y - place.size().y / 2.0), place, theme::DIM);
            if resp.on_hover_text(what).clicked() {
                to = Some(i);
            }
        }
    });
    st.search.listed = (Some(st.search.at), out.state.clamped_offset().y);
    if let Some(i) = to {
        go(st, i);
    }
}

/// For captures: looks for `text`, `list`: with the list of the answers.
pub fn capture(st: &mut State, text: &str, list: bool) {
    open(st);
    (st.search.text, st.search.list) = (text.to_owned(), list);
}

#[cfg(test)]
mod tests {
    use super::*;
    use rveg_engine::Document;

    fn s(x: f64) -> Time {
        Time::from_seconds(x)
    }

    fn look(st: &mut State, text: &str) -> usize {
        st.search.text = text.into();
        refresh(st);
        st.search.found.len()
    }

    #[test]
    fn enter_goes_from_one_answer_to_the_next() {
        let mut st = State::new(Document::new(rveg_engine::demo::build()));
        open(&mut st);
        let name = st.doc.project.media[0].name.clone();
        let clips: Vec<(Time, Id)> = st.doc.project.video_tracks.iter().flat_map(|t| &t.events).map(|e| (e.start, e.id)).collect();
        assert!(look(&mut st, "zzz") == 0 && !clips.iter().any(|c| st.search.finds(c.1)));
        step(&mut st, false);
        let n = look(&mut st, &name);
        assert!(n > 0 && st.search.on());
        assert!(st.selection.is_empty() && st.cursor == Time::ZERO, "typing moves nothing");
        step(&mut st, false);
        assert_eq!(st.cursor, st.search.current().unwrap().at);
        assert!(!st.selection.is_empty());
        let first = st.search.at;
        for _ in 0..n {
            step(&mut st, false);
        }
        assert_eq!(st.search.at, first, "round and round");
        step(&mut st, true);
        assert_eq!(st.search.at, (first + n - 1) % n);
        select_all(&mut st);
        assert!(st.selection.iter().all(|id| st.search.finds(*id)));
        close(&mut st);
        assert!(!st.search.on());
    }

    #[test]
    fn a_track_is_chosen_and_another_timeline_opens() {
        let mut st = State::new(Document::new(rveg_engine::demo::build()));
        let first = st.doc.project.video_tracks.last().unwrap().events[0].id;
        st.doc.edit("test", |p| p.video_tracks[0].name = "Overlay zone".into());
        crate::timelines_ui::nest(&mut st, &[first]);
        let inner = crate::timelines_ui::timeline_of(&st.doc.project, st.selection[0]).unwrap();
        let main = st.doc.project.open_timeline;
        open(&mut st);
        assert!(look(&mut st, "overlay") > 0);
        step(&mut st, false);
        assert_eq!((st.selected_track, st.picked_tracks().len()), (Some((Kind::Video, 0)), 1));
        // From the other timeline, it is found too, and one goes there.
        crate::timelines_ui::open(&mut st, inner);
        st.set_cursor(s(0.5));
        look(&mut st, "overlay");
        step(&mut st, false);
        assert_eq!((st.doc.project.open_timeline, st.selected_track), (main, Some((Kind::Video, 0))));
        assert_eq!(st.search.current().unwrap().what, What::Track);
    }
}
