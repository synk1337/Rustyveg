//! The tracks as a whole: several of them chosen, dragged by their headers to another place, put in
//! folders ([`rveg_engine::folders`]). A folder has a line above its tracks; closed, that line shows
//! where their clips are.

use super::*;
use rveg_engine::folders;

/// Height of the line of a folder.
pub(super) const HEAD_H: f32 = 24.0;
/// How far the headers of its tracks are from the left.
pub(super) const INDENT: f32 = 9.0;

/// The line of a folder, above its tracks of a type.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Head {
    pub folder: Id,
    pub kind: Kind,
    pub top: f32,
    pub closed: bool,
    /// Its tracks: the first one, and the one after the last.
    pub tracks: (usize, usize),
}

/// Where tracks being dragged would go: before the one that is number `at`, in a folder or not; `y`:
/// where that is shown.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Landing {
    at: usize,
    folder: Option<Id>,
    y: f32,
}

/// Tracks held by a header.
#[derive(Clone, Debug)]
pub(super) struct Held {
    ids: Vec<Id>,
    kind: Kind,
    /// All those of this folder: it goes with them.
    folder: Option<Id>,
    name: String,
}

/// The name of a track or of a folder being typed, and whether its field has the focus yet.
pub(crate) type Naming = Option<(Id, String, bool)>;

/// What is asked of tracks from their headers.
#[derive(Clone, Debug)]
pub(super) enum Asked {
    Add(Kind),
    Delete(Vec<Id>),
    /// Put in a new folder, in one that exists, out of theirs.
    Folder(Vec<Id>),
    Join(Vec<Id>, Id),
    Leave(Vec<Id>),
    Dissolve(Id),
    Rename(Id, String),
    /// Opens or closes these.
    Close(Vec<Id>, bool),
    Mute(Vec<Id>, bool),
    Solo(Vec<Id>, bool),
    /// Their sound goes there.
    Send(Vec<Id>, crate::buses_ui::To),
    /// A bus gets a part of it, or no longer does.
    Part(Vec<Id>, crate::buses_ui::Part),
    /// They go down while someone speaks on the others, or no longer do.
    Lower(Vec<Id>, bool),
    MuteFolder(Id),
    SoloFolder(Id),
}

fn place_of(p: &Project, id: Id) -> Option<(Kind, usize)> {
    let at = |kind| folders::lanes(p, kind).iter().position(|l| l.0 == id).map(|i| (kind, i));
    at(Kind::Video).or_else(|| at(Kind::Audio))
}

impl State {
    /// The tracks chosen, from top to bottom: the one whose header was clicked last, and those
    /// chosen along with it.
    pub fn picked_tracks(&self) -> Vec<Id> {
        let p = &self.doc.project;
        let all = [Kind::Video, Kind::Audio].map(|k| folders::lanes(p, k));
        let one = self.selected_track.and_then(|(kind, i)| all[usize::from(kind == Kind::Audio)].get(i)).map(|l| l.0);
        let Some(one) = one else { return Vec::new() };
        if !self.tracks.contains(&one) {
            return vec![one];
        }
        all.iter().flatten().map(|l| l.0).filter(|id| self.tracks.contains(id)).collect()
    }

    /// These tracks are chosen, `main` being the one whose settings are shown.
    pub fn pick_tracks(&mut self, main: Id, all: Vec<Id>) {
        self.selected_track = place_of(&self.doc.project, main);
        self.tracks = all;
        self.selection.clear();
        self.selected_media = None;
    }

    /// Changes the tracks of the project: the one chosen is still the same afterwards.
    fn arrange(&mut self, label: &'static str, f: impl FnOnce(&mut Project)) {
        let main = self.picked_tracks().into_iter().next();
        let chosen = self.selected_track.and_then(|(kind, i)| folders::lanes(&self.doc.project, kind).get(i).map(|l| l.0)).or(main);
        self.doc.edit(label, f);
        self.selected_track = chosen.and_then(|id| place_of(&self.doc.project, id));
    }
}

/// A click on the header of a track: this one, with Ctrl one more (or one less), with Shift all
/// those from the one chosen before. `shown`: the tracks in sight, in their order.
fn picked_by(before: (Option<Id>, &[Id]), id: Id, shown: &[Id], m: egui::Modifiers) -> (Id, Vec<Id>) {
    let (main, all) = before;
    match main {
        Some(main) if m.shift => {
            let at = |id| shown.iter().position(|s| *s == id);
            match (at(main), at(id)) {
                (Some(a), Some(b)) => (main, shown[a.min(b)..=a.max(b)].to_vec()),
                _ => (id, vec![id]),
            }
        }
        Some(main) if m.ctrl || m.command => {
            let mut all: Vec<Id> = all.to_vec();
            if !all.contains(&id) {
                all.push(id);
                return (id, all);
            }
            all.retain(|x| *x != id);
            match all.last() {
                Some(last) => (if main == id { *last } else { main }, all),
                None => (id, vec![id]),
            }
        }
        _ => (id, vec![id]),
    }
}

/// Where tracks of type `kind` held at height `y` would go. `whole`: they are all those of this
/// folder, which stays around them. `None`: where they are.
fn landing(lanes: &[(Id, Option<Id>)], rows: &[Row], heads: &[Head], kind: Kind, whole: Option<Id>, y: f32) -> Option<Landing> {
    // Each line of that type: its top, its height, and where one lands above and below its middle.
    type Side = (usize, Option<Id>);
    let mut lines: Vec<(f32, f32, Side, Side)> = Vec::new();
    for h in heads.iter().filter(|h| h.kind == kind) {
        let into = if h.closed { h.tracks.1 } else { h.tracks.0 };
        lines.push((h.top, HEAD_H, (h.tracks.0, None), (into, Some(h.folder))));
    }
    for r in rows.iter().filter(|r| r.kind == kind) {
        let folder = lanes.get(r.track)?.1;
        lines.push((r.top, r.height, (r.track, folder), (r.track + 1, folder)));
    }
    lines.sort_by(|a, b| a.0.total_cmp(&b.0));
    let (first, last) = (lines.first()?, lines.last()?);
    let end = last.0 + last.1;
    let to = if y < first.0 {
        Landing { at: 0, folder: None, y: first.0 }
    } else if y >= end {
        Landing { at: lanes.len(), folder: None, y: end }
    } else {
        let (top, height, above, below) = *lines.iter().rev().find(|l| y >= l.0)?;
        let low = y >= top + height / 2.0;
        let (at, folder) = if low { below } else { above };
        Landing { at, folder, y: if low { top + height } else { top } }
    };
    let Some(whole) = whole else { return Some(to) };
    // A folder does not go into another one: before it or after it, whichever is nearer.
    match to.folder {
        Some(f) if f == whole => None,
        Some(f) => {
            let head = heads.iter().find(|h| h.kind == kind && h.folder == f)?;
            let bottom = rows.iter().filter(|r| r.kind == kind && (head.tracks.0..head.tracks.1).contains(&r.track)).map(|r| r.top + r.height).fold(head.top + HEAD_H, f32::max);
            let after = y >= (head.top + bottom) / 2.0;
            Some(Landing { at: if after { head.tracks.1 } else { head.tracks.0 }, folder: Some(whole), y: if after { bottom } else { head.top } })
        }
        None => Some(Landing { folder: Some(whole), ..to }),
    }
}

/// Where the sound of the audio tracks among `ids` goes, in the menu of a header.
fn send_menu(ui: &mut egui::Ui, p: &Project, ids: &[Id], asked: &mut Option<Asked>) {
    if p.audio_tracks.iter().any(|t| ids.contains(&t.id)) {
        ui.menu_button(tr!("Send to a bus"), |ui| {
            if let Some(to) = crate::buses_ui::menu(ui, p, ids) {
                *asked = Some(Asked::Send(ids.to_vec(), to));
            }
        });
        ui.menu_button(tr!("Send a part to a bus"), |ui| {
            if let Some(part) = crate::buses_ui::parts_menu(ui, p, ids) {
                *asked = Some(Asked::Part(ids.to_vec(), part));
            }
        });
    }
}

/// A field for a name, in place of it. `Some`: it is done, with the new name if there is one.
pub(crate) fn name_field(ui: &mut egui::Ui, naming: &mut Naming, id: Id, rect: Rect) -> Option<Option<String>> {
    let (_, text, focused) = naming.as_mut().filter(|n| n.0 == id)?;
    let field = ui.put(rect, egui::TextEdit::singleline(text).font(theme::font(theme::BODY)).margin(vec2(4.0, 1.0)));
    if !*focused {
        *focused = true;
        field.request_focus();
        theme::choose_all(ui, field.id, text);
        return None;
    }
    if !field.lost_focus() {
        return None;
    }
    let text = text.trim().to_owned();
    *naming = None;
    Some((!ui.input(|i| i.key_pressed(egui::Key::Escape)) && !text.is_empty()).then_some(text))
}

impl Timeline {
    /// The tracks in sight and the lines of the folders, from `top` down, and where they end.
    pub(super) fn layout(&self, project: &Project, top: f32) -> (Vec<Row>, Vec<Head>, f32) {
        let mut y = top - self.scroll_y;
        let (mut rows, mut heads) = (Vec::new(), Vec::new());
        for kind in [Kind::Video, Kind::Audio] {
            let lanes = folders::lanes(project, kind);
            let mut above = None;
            for (track, (id, folder)) in lanes.iter().enumerate() {
                let closed = folder.is_some_and(|f| self.closed.contains(&f));
                if let Some(folder) = folder.filter(|_| *folder != above) {
                    let count = lanes[track..].iter().take_while(|l| l.1 == Some(folder)).count();
                    heads.push(Head { folder, kind, top: y, closed, tracks: (track, track + count) });
                    y += HEAD_H;
                }
                above = *folder;
                if !closed {
                    let height = self.height_of(kind, *id);
                    rows.push(Row { kind, track, id: *id, top: y, height });
                    y += height;
                }
            }
        }
        (rows, heads, y)
    }

    /// The track at height `y`: for the line of a folder, the first of those it stands for.
    pub(super) fn track_at(&self, rows: &[Row], y: f32) -> Option<(Kind, usize)> {
        row_under(rows, y).or_else(|| self.heads.iter().find(|h| y >= h.top && y < h.top + HEAD_H).map(|h| (h.kind, h.tracks.0)))
    }

    /// Where a track is shown: its top and its height. In a closed folder, the line of the folder.
    pub(super) fn band_of(&self, rows: &[Row], kind: Kind, track: usize) -> Option<(f32, f32)> {
        let row = rows.iter().find(|r| r.kind == kind && r.track == track).map(|r| (r.top, r.height));
        row.or_else(|| self.heads.iter().find(|h| h.closed && h.kind == kind && (h.tracks.0..h.tracks.1).contains(&track)).map(|h| (h.top, HEAD_H)))
    }

    /// The folder of a track that is to be seen opens.
    pub(super) fn open_folder_of(&mut self, project: &Project, kind: Kind, track: usize) {
        if let Some(folder) = folders::lanes(project, kind).get(track).and_then(|l| l.1).filter(|f| self.closed.remove(f)) {
            self.to_open.push(folder);
        }
    }

    /// The folders closed are those of the view, but for those that were asked to open since.
    pub(super) fn follow_folders(&mut self, st: &mut State) {
        for id in self.to_open.drain(..) {
            st.doc.view.closed.remove(&id);
        }
        if self.closed != st.doc.view.closed {
            self.closed = st.doc.view.closed.clone();
        }
    }

    /// The chosen tracks, otherwise those of the chosen clips, go in a new folder, whose name is
    /// typed at once.
    pub fn put_in_folder(&mut self, st: &mut State) {
        let mut ids = st.picked_tracks();
        if ids.is_empty() {
            let p = &st.doc.project;
            ids = st.selection.iter().filter_map(|id| edit::locate(p, *id)).map(|l| track_id(p, l.kind, l.track)).collect();
        }
        if ids.is_empty() {
            st.status = tr!("Choose tracks by their headers (Ctrl or Shift + click for several) to put them in a folder").into();
            return;
        }
        self.answer(st, Asked::Folder(ids));
    }

    /// Opens all the folders, or closes them all if none is.
    pub fn toggle_folders(&mut self, st: &mut State) {
        let all: Vec<Id> = st.doc.project.folders.iter().map(|f| f.id).collect();
        if all.is_empty() {
            st.status = tr!("There is no folder of tracks yet: right-click the header of a track").into();
            return;
        }
        let close = !all.iter().any(|f| self.closed.contains(f));
        self.answer(st, Asked::Close(all, close));
    }

    pub(super) fn answer(&mut self, st: &mut State, asked: Asked) {
        match asked {
            Asked::Add(kind) => self.add_track(st, kind),
            Asked::Delete(ids) => {
                st.doc.edit(if ids.len() > 1 { n_("Delete tracks") } else { n_("Delete track") }, |p| {
                    p.video_tracks.retain(|t| !ids.contains(&t.id));
                    p.audio_tracks.retain(|t| !ids.contains(&t.id));
                });
                st.selected_track = None;
                st.selection.clear();
            }
            Asked::Folder(ids) => {
                let name = folders::free_name(&st.doc.project);
                let mut made = None;
                st.arrange(n_("Tracks in a folder"), |p| made = folders::make(p, &ids, &name));
                self.naming = made.map(|id| (id, name, false));
            }
            Asked::Join(ids, folder) => st.arrange(n_("Tracks in a folder"), |p| folders::join(p, &ids, folder)),
            Asked::Leave(ids) => st.arrange(n_("Tracks out of a folder"), |p| folders::leave(p, &ids)),
            Asked::Dissolve(folder) => st.arrange(n_("Remove a folder of tracks"), |p| folders::dissolve(p, folder)),
            Asked::Rename(id, name) => st.arrange(n_("Rename"), |p| {
                folders::get_mut(p, id).into_iter().for_each(|f| f.name.clone_from(&name));
                p.video_tracks.iter_mut().filter(|t| t.id == id).for_each(|t| t.name.clone_from(&name));
                p.audio_tracks.iter_mut().filter(|t| t.id == id).for_each(|t| t.name.clone_from(&name));
                p.bus_mut(id).into_iter().for_each(|b| b.name.clone_from(&name));
            }),
            Asked::Close(ids, close) => {
                for id in ids {
                    let _ = if close { st.doc.view.closed.insert(id) } else { st.doc.view.closed.remove(&id) };
                }
                self.closed = st.doc.view.closed.clone();
            }
            Asked::Mute(ids, on) => st.arrange(n_("Mute track"), |p| {
                p.video_tracks.iter_mut().filter(|t| ids.contains(&t.id)).for_each(|t| t.muted = on);
                p.audio_tracks.iter_mut().filter(|t| ids.contains(&t.id)).for_each(|t| t.muted = on);
            }),
            Asked::Solo(ids, on) => st.arrange(n_("Solo"), |p| {
                p.video_tracks.iter_mut().filter(|t| ids.contains(&t.id)).for_each(|t| t.solo = on);
                p.audio_tracks.iter_mut().filter(|t| ids.contains(&t.id)).for_each(|t| t.solo = on);
            }),
            Asked::Send(ids, to) => crate::buses_ui::send(st, &ids, to),
            Asked::Part(ids, part) => crate::buses_ui::part(st, &ids, part),
            Asked::Lower(ids, on) => crate::duck_ui::turn(st, &ids, on),
            Asked::MuteFolder(id) => st.arrange(n_("Mute a folder of tracks"), |p| folders::toggle_mute(p, id)),
            Asked::SoloFolder(id) => st.arrange(n_("Solo"), |p| folders::toggle_solo(p, id)),
        }
    }

    /// The header of a track was clicked.
    pub(super) fn click_header(&self, st: &mut State, rows: &[Row], row: &Row, m: egui::Modifiers) {
        let main = st.selected_track.map(|(kind, i)| track_id(&st.doc.project, kind, i));
        let shown: Vec<Id> = rows.iter().map(|r| r.id).collect();
        let (main, all) = picked_by((main, &st.picked_tracks()), row.id, &shown, m);
        st.pick_tracks(main, all);
    }

    /// The header of the track `row` is held: it takes along those chosen with it.
    pub(super) fn hold_header(&mut self, st: &State, row: &Row, name: &str) {
        let picked = st.picked_tracks();
        let ids: Vec<Id> = if picked.contains(&row.id) {
            folders::lanes(&st.doc.project, row.kind).into_iter().map(|l| l.0).filter(|id| picked.contains(id)).collect()
        } else {
            vec![row.id]
        };
        let name = if ids.len() > 1 { trn!("{n} track", "{n} tracks", ids.len()) } else { name.to_owned() };
        self.held = Some(Held { ids, kind: row.kind, folder: None, name });
    }

    /// The name of a track or a folder being typed, in `rect`; `true`: it is.
    pub(super) fn naming_field(&mut self, ui: &mut egui::Ui, id: Id, rect: Rect, asked: &mut Option<Asked>) -> bool {
        if self.naming.as_ref().is_none_or(|n| n.0 != id) {
            return false;
        }
        if let Some(Some(name)) = name_field(ui, &mut self.naming, id, rect) {
            *asked = Some(Asked::Rename(id, name));
        }
        true
    }

    /// The lines of a header's menu about several tracks and folders.
    pub(super) fn tracks_menu(&mut self, ui: &mut egui::Ui, st: &State, row: &Row, name: &str, asked: &mut Option<Asked>) {
        let p = &st.doc.project;
        let picked = st.picked_tracks();
        let ids = if picked.contains(&row.id) { picked } else { vec![row.id] };
        if ui.button(tr!("Rename")).clicked() {
            self.naming = Some((row.id, name.to_owned(), false));
            ui.close();
        }
        ui.separator();
        let new = egui::Button::new(icons::with(icons::FOLDER, trn!("Put this track in a new folder", "Put these {n} tracks in a new folder", ids.len()))).shortcut_text(keys::key_of(Cmd::FolderTracks));
        if ui.add(new).on_hover_text(tr!("A folder opens, closes, mutes and moves its tracks together. Ctrl or Shift + click on the headers chooses several tracks")).clicked() {
            *asked = Some(Asked::Folder(ids.clone()));
            ui.close();
        }
        let of: Vec<Option<Id>> = ids.iter().map(|id| folders::of(p, *id)).collect();
        let others: Vec<(Id, String)> = p.folders.iter().filter(|f| of.iter().any(|o| *o != Some(f.id))).map(|f| (f.id, f.name.clone())).collect();
        if !others.is_empty() {
            ui.menu_button(tr!("Put in a folder"), |ui| {
                for (id, name) in others {
                    if ui.button(icons::with(icons::FOLDER, name)).clicked() {
                        *asked = Some(Asked::Join(ids.clone(), id));
                        ui.close();
                    }
                }
            });
        }
        if of.iter().any(Option::is_some) && ui.button(tr!("Take out of the folder")).clicked() {
            *asked = Some(Asked::Leave(ids.clone()));
            ui.close();
        }
        send_menu(ui, p, &ids, asked);
        if let Some(on) = crate::duck_ui::entry(ui, p, &ids) {
            *asked = Some(Asked::Lower(ids.clone(), on));
        }
        ui.separator();
        for (text, kind) in [(tr!("Add video track"), Kind::Video), (tr!("Add audio track"), Kind::Audio)] {
            if ui.button(text).clicked() {
                *asked = Some(Asked::Add(kind));
                ui.close();
            }
        }
        ui.separator();
        if ui.button(trn!("Delete this track", "Delete these {n} tracks", ids.len())).clicked() {
            *asked = Some(Asked::Delete(ids));
            ui.close();
        }
    }

    /// The line of a folder in the column of the headers.
    pub(super) fn folder_header(&mut self, ui: &mut egui::Ui, st: &mut State, h: &Head, painter: &egui::Painter, left: f32, asked: &mut Option<Asked>) {
        let Some(name) = folders::get(&st.doc.project, h.folder).map(|f| f.name.clone()) else { return };
        let r = Rect::from_min_size(pos2(left, h.top), vec2(HEADER_W - 1.0, HEAD_H - 1.0));
        let ids: Vec<Id> = folders::lanes(&st.doc.project, h.kind)[h.tracks.0..h.tracks.1].iter().map(|l| l.0).collect();
        let picked = st.picked_tracks();
        let selected = ids.iter().all(|id| picked.contains(id));
        let id = ui.scope_id().with(("folder", h.folder, h.kind as u8));
        let resp = ui.interact(r, id, Sense::click_and_drag());
        painter.rect_filled(r, 0.0, if selected { HEADER_SEL } else if resp.hovered() { theme::HOVER } else { theme::BAR });
        let accent = if h.kind == Kind::Video { theme::VIDEO } else { theme::AUDIO };
        painter.rect_filled(Rect::from_min_size(r.min, vec2(3.0, r.height())), 0.0, accent);

        let arrow = Rect::from_min_size(pos2(r.left() + 5.0, r.top()), vec2(20.0, r.height()));
        let aresp = ui.interact(arrow, id.with("arrow"), Sense::click()).on_hover_text(if h.closed { tr!("Open the folder") } else { tr!("Close the folder: its tracks take a single line") });
        painter.text(arrow.center(), Align2::CENTER_CENTER, if h.closed { icons::CHEVRON_RIGHT } else { icons::CHEVRON_DOWN }, theme::font(12.0), if aresp.hovered() { theme::BRIGHT } else { TEXT });
        let solo_btn = Rect::from_center_size(pos2(r.right() - 18.0, r.center().y), vec2(24.0, 17.0));
        let mute_btn = solo_btn.translate(vec2(-28.0, 0.0));
        let (muted, solo) = folders::state(&st.doc.project, h.folder);
        let sresp = ui.interact(solo_btn, id.with("s"), Sense::click()).on_hover_text(tr!("Solo: only the tracks of this folder play"));
        theme::small_key(painter, solo_btn, "S", solo.then_some(theme::SOLO), sresp.hovered());
        let mresp = ui.interact(mute_btn, id.with("m"), Sense::click()).on_hover_text(tr!("Mute all the tracks of this folder. Again: those that were muted before stay so"));
        theme::small_key(painter, mute_btn, "M", muted.then_some(theme::MUTE), mresp.hovered());

        let text = Rect::from_min_max(pos2(arrow.right() + 2.0, r.top() + 1.0), pos2(mute_btn.left() - 6.0, r.bottom() - 1.0));
        if !self.naming_field(ui, h.folder, text, asked) {
            let count = painter.layout_no_wrap(ids.len().to_string(), theme::font(theme::TINY), DIM);
            let shown = theme::cut(painter, &name, theme::bold(12.0), if selected { theme::BRIGHT } else { TEXT }, text.width() - count.size().x - 8.0);
            let after = text.left() + shown.size().x + 8.0;
            if shown.elided {
                resp.clone().on_hover_text(&name);
            }
            painter.galley(pos2(text.left(), r.center().y - shown.size().y / 2.0), shown, TEXT);
            painter.galley(pos2(after, r.center().y - count.size().y / 2.0), count, DIM);
        }

        if aresp.clicked() {
            *asked = Some(Asked::Close(vec![h.folder], !h.closed));
        } else if mresp.clicked() {
            *asked = Some(Asked::MuteFolder(h.folder));
        } else if sresp.clicked() {
            *asked = Some(Asked::SoloFolder(h.folder));
        } else if resp.double_clicked() {
            self.naming = Some((h.folder, name.clone(), false));
        } else if resp.clicked() {
            let all = folders::tracks(&st.doc.project, h.folder);
            st.pick_tracks(ids[0], all);
        }
        if resp.drag_started_by(egui::PointerButton::Primary) {
            self.held = Some(Held { ids, kind: h.kind, folder: Some(h.folder), name: name.clone() });
        }
        resp.context_menu(|ui| {
            if ui.button(if h.closed { tr!("Open the folder") } else { tr!("Close the folder") }).clicked() {
                *asked = Some(Asked::Close(vec![h.folder], !h.closed));
                ui.close();
            }
            if st.doc.project.folders.len() > 1 {
                let all: Vec<Id> = st.doc.project.folders.iter().map(|f| f.id).collect();
                for (text, close) in [(tr!("Open all the folders"), false), (tr!("Close all the folders"), true)] {
                    if ui.button(text).clicked() {
                        *asked = Some(Asked::Close(all.clone(), close));
                        ui.close();
                    }
                }
            }
            send_menu(ui, &st.doc.project, &folders::tracks(&st.doc.project, h.folder), asked);
            ui.separator();
            if ui.button(tr!("Rename")).clicked() {
                self.naming = Some((h.folder, name.clone(), false));
                ui.close();
            }
            if ui.button(tr!("Remove the folder, keep its tracks")).clicked() {
                *asked = Some(Asked::Dissolve(h.folder));
                ui.close();
            }
            if ui.button(tr!("Delete the folder and its tracks")).clicked() {
                *asked = Some(Asked::Delete(folders::tracks(&st.doc.project, h.folder)));
                ui.close();
            }
        });
    }

    /// The line of a folder across the tracks: closed, the clips of its tracks, one line each.
    pub(super) fn folder_band(&self, painter: &egui::Painter, st: &State, h: &Head, lane_left: f32) {
        let clip = painter.clip_rect();
        let band = Rect::from_x_y_ranges(lane_left..=clip.right(), h.top..=h.top + HEAD_H - 1.0);
        painter.rect_filled(band, 0.0, theme::TABS_BG);
        painter.rect_filled(Rect::from_x_y_ranges(band.x_range(), band.bottom()..=band.bottom() + 1.0), 0.0, theme::BG);
        if !h.closed || !band.intersects(clip) {
            return;
        }
        let p = &st.doc.project;
        let n = h.tracks.1 - h.tracks.0;
        let step = ((HEAD_H - 5.0) / n as f32).max(1.0);
        let (from, to) = self.visible_span();
        for (i, track) in (h.tracks.0..h.tracks.1).enumerate() {
            let y = h.top + 2.0 + (i as f32 * step) % (HEAD_H - 5.0);
            let (muted, clips): (bool, Vec<(Id, Time, Time)>) = match h.kind {
                Kind::Video => (p.video_tracks[track].muted, p.video_tracks[track].events.iter().map(|e| (e.id, e.start, e.end())).collect()),
                Kind::Audio => (p.audio_tracks[track].muted, p.audio_tracks[track].events.iter().map(|e| (e.id, e.start, e.end())).collect()),
            };
            let color = if h.kind == Kind::Video { Color32::from_rgb(78, 96, 158) } else { Color32::from_rgb(58, 124, 104) };
            for (id, a, b) in clips.into_iter().filter(|(_, a, b)| secs(*b) > from && secs(*a) < to) {
                let (x0, x1) = (self.x_of(lane_left, secs(a)), self.x_of(lane_left, secs(b)));
                let r = Rect::from_min_max(pos2(x0, y), pos2((x1 - 1.0).max(x0 + 1.0), y + (step - 1.0).max(1.0)));
                let color = match st.search.on().then(|| st.search.finds(id)) {
                    _ if st.selection.contains(&id) => theme::BRIGHT,
                    Some(true) => theme::MARK,
                    Some(false) => theme::faded(color, 0.4),
                    None => color,
                };
                painter.rect_filled(r, 1.0, if muted { theme::faded(color, 0.35) } else { color });
            }
        }
    }

    /// Tracks held by their headers: where they would go, then there they are.
    pub(super) fn drag_headers(&mut self, ui: &mut egui::Ui, st: &mut State, rows: &[Row], (left, lanes): (f32, Rect), painter: &egui::Painter) {
        let Some(held) = self.held.clone() else { return };
        let (pos, down, escape) = ui.input(|i| (i.pointer.latest_pos(), i.pointer.primary_down(), i.key_pressed(egui::Key::Escape)));
        let Some(p) = pos.filter(|_| !escape) else {
            self.held = None;
            return;
        };
        ui.ctx().set_cursor_icon(CursorIcon::Grabbing);
        self.autoscroll_tracks(ui, lanes, p);
        let order = folders::lanes(&st.doc.project, held.kind);
        let to = landing(&order, rows, &self.heads, held.kind, held.folder, p.y);
        if down {
            if let Some(to) = to {
                let inside = to.folder.is_some() && held.folder.is_none();
                let x = left + if inside { INDENT } else { 0.0 };
                let y = to.y.clamp(lanes.top() + 1.0, lanes.bottom() - 1.0);
                painter.rect_filled(Rect::from_min_max(pos2(x, y - 1.5), pos2(lanes.right(), y + 1.5)), 0.0, theme::ACCENT);
                painter.circle_filled(pos2(x + 3.0, y), 4.0, theme::ACCENT);
                if let Some(h) = self.heads.iter().find(|h| inside && Some(h.folder) == to.folder && h.kind == held.kind) {
                    painter.rect_stroke(Rect::from_min_size(pos2(left, h.top), vec2(HEADER_W - 1.0, HEAD_H - 1.0)), 0.0, Stroke::new(1.5, theme::ACCENT), StrokeKind::Inside);
                }
            }
            let over = ui.ctx().layer_painter(egui::LayerId::new(egui::Order::Tooltip, egui::Id::unique("held tracks")));
            let icon = if held.folder.is_some() { icons::FOLDER } else { icons::TRACKS };
            theme::dragged_at(&over, p + vec2(14.0, 12.0), &icons::with(icon, &held.name));
            ui.ctx().request_repaint();
            return;
        }
        self.held = None;
        if let Some(to) = to {
            st.arrange(n_("Move tracks"), |p| folders::move_tracks(p, &held.ids, held.kind, to.at, to.folder));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rveg_engine::Document;

    /// Four tracks of pictures of which two are in a folder, and two of sound: the timeline, the
    /// project and the numbers of the tracks.
    fn bench() -> (Timeline, State, Vec<Id>, Id) {
        let mut st = State::new(Document::new(Project::new(Default::default())));
        let (mut ids, mut folder) = (Vec::new(), None);
        st.doc.edit("test", |p| {
            ids.extend((0..4).map(|n| p.add_video_track(&format!("V{n}")).id));
            ids.extend((0..2).map(|n| p.add_audio_track(&format!("A{n}")).id));
            folder = folders::make(p, &ids[1..3], "Folder");
        });
        (Timeline::default(), st, ids, folder.unwrap())
    }

    #[test]
    fn a_closed_folder_takes_one_line() {
        let (mut t, mut st, ids, folder) = bench();
        let (rows, heads, end) = t.layout(&st.doc.project, 0.0);
        assert_eq!((rows.len(), heads.len()), (6, 1));
        assert_eq!((heads[0].top, heads[0].tracks), (VIDEO_H, (1, 3)));
        assert_eq!(end, 4.0 * VIDEO_H + 2.0 * AUDIO_H + HEAD_H);
        t.answer(&mut st, Asked::Close(vec![folder], true));
        let (rows, heads, end) = t.layout(&st.doc.project, 0.0);
        assert_eq!(rows.iter().map(|r| r.id).collect::<Vec<_>>(), [ids[0], ids[3], ids[4], ids[5]]);
        assert!(heads[0].closed && !st.doc.is_live());
        assert_eq!(end, 2.0 * VIDEO_H + 2.0 * AUDIO_H + HEAD_H);
        t.heads = heads;
        assert_eq!(t.track_at(&rows, VIDEO_H + 3.0), Some((Kind::Video, 1)));
        assert_eq!(t.band_of(&rows, Kind::Video, 2), Some((VIDEO_H, HEAD_H)));
        // Going to a track that is in it opens it.
        t.reveal_track(&st.doc.project, Kind::Video, 2);
        t.follow_folders(&mut st);
        assert!(st.doc.view.closed.is_empty() && t.closed.is_empty());
    }

    #[test]
    fn a_track_is_shown_whole_wherever_the_others_are() {
        let (mut t, st, ..) = bench();
        t.view_h = VIDEO_H * 1.5;
        for (from, kind, track) in [(0.0, Kind::Audio, 1), (VIDEO_H * 1.4, Kind::Audio, 0), (VIDEO_H * 3.7, Kind::Video, 3), (VIDEO_H * 2.5, Kind::Video, 0)] {
            t.scroll_y = from;
            t.reveal_track(&st.doc.project, kind, track);
            let r = t.rows(&st.doc.project, 0.0).into_iter().find(|r| (r.kind, r.track) == (kind, track)).unwrap();
            assert!(r.top > -0.1 && r.top + r.height < t.view_h + 0.1, "{from}: {} for {}", r.top, t.view_h);
        }
    }

    #[test]
    fn a_track_lands_beside_a_folder_or_in_it() {
        let (t, st, _, folder) = bench();
        let (rows, heads, end) = t.layout(&st.doc.project, 0.0);
        let lanes = folders::lanes(&st.doc.project, Kind::Video);
        let at = |y: f32, whole| landing(&lanes, &rows, &heads, Kind::Video, whole, y).map(|l| (l.at, l.folder == Some(folder)));
        assert_eq!([at(-20.0, None), at(5.0, None), at(VIDEO_H - 5.0, None)], [Some((0, false)), Some((0, false)), Some((1, false))]);
        assert_eq!([at(VIDEO_H + 3.0, None), at(VIDEO_H + HEAD_H - 3.0, None)], [Some((1, false)), Some((1, true))], "above the folder, then in it");
        let second = VIDEO_H * 2.0 + HEAD_H;
        assert_eq!([at(second + VIDEO_H - 5.0, None), at(second + VIDEO_H + 5.0, None)], [Some((3, true)), Some((3, false))], "last of it, then after it");
        assert_eq!([at(end - 5.0, None), at(end + 50.0, None)], [Some((4, false)), Some((4, false))], "over the sounds: after the pictures");
        // The folder itself: not in itself.
        assert_eq!([at(second, Some(folder)), at(5.0, Some(folder))], [None, Some((0, true))]);
    }

    #[test]
    fn several_headers_are_chosen_with_ctrl_and_shift() {
        let ids: Vec<Id> = (1..=5).map(Id).collect();
        let (none, ctrl, shift) = (egui::Modifiers::NONE, egui::Modifiers::CTRL, egui::Modifiers::SHIFT);
        let pick = |main: u64, all: &[u64], id: u64, m| {
            let all: Vec<Id> = all.iter().map(|n| Id(*n)).collect();
            let (main, all) = picked_by((Some(Id(main)), &all), Id(id), &ids, m);
            (main.0, all.iter().map(|i| i.0).collect::<Vec<_>>())
        };
        assert_eq!(pick(1, &[1], 3, none), (3, vec![3]));
        assert_eq!(pick(1, &[1], 3, ctrl), (3, vec![1, 3]));
        assert_eq!(pick(3, &[1, 3], 3, ctrl), (1, vec![1]));
        assert_eq!(pick(3, &[3], 3, ctrl), (3, vec![3]), "one stays chosen");
        assert_eq!(pick(4, &[4], 2, shift), (4, vec![2, 3, 4]));
    }

    #[test]
    fn what_is_done_to_one_of_the_chosen_tracks_is_done_to_all() {
        let (mut t, mut st, ids, folder) = bench();
        st.pick_tracks(ids[3], vec![ids[3], ids[4]]);
        assert_eq!(st.picked_tracks(), [ids[3], ids[4]]);
        let picked = st.picked_tracks();
        t.answer(&mut st, Asked::Mute(picked, true));
        assert!(st.doc.project.video_tracks[3].muted && st.doc.project.audio_tracks[0].muted && !st.doc.project.audio_tracks[1].muted);
        // Moved: the same one is still chosen.
        t.answer(&mut st, Asked::Join(vec![ids[0]], folder));
        assert_eq!(st.selected_track, Some((Kind::Video, 3)));
        t.answer(&mut st, Asked::Leave(vec![ids[1]]));
        assert_eq!(st.picked_tracks(), [ids[3], ids[4]]);
        t.put_in_folder(&mut st);
        assert_eq!(st.doc.project.folders.len(), 2);
        assert!(t.naming.is_some(), "its name is typed at once");
        let of_it = folders::tracks(&st.doc.project, folder);
        t.answer(&mut st, Asked::Delete(of_it));
        assert_eq!((st.doc.project.video_tracks.len(), st.doc.project.folders.len(), st.selected_track), (2, 1, None));
    }
}
