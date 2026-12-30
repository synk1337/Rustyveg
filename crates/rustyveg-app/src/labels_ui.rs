//! What one writes on the media of the project to find them again: a color, tags, a note, and the folder
//! they are in. From the menu of their tiles, or in Properties; on all those picked at once.

use eframe::egui::{self, Align2, Color32, Rect, RichText, Sense, Stroke, StrokeKind, pos2, vec2};
use rveg_core::i18n::{n_, trc};
use rveg_core::{tr, trn};
use rveg_engine::markers::MarkerColor;
use rveg_engine::media_folders as folders;
use rveg_engine::{Id, MediaItem, Project};

use crate::app::State;
use crate::media_ui::Item;
use crate::{icons, markers_ui, theme};

/// What is to be done to some media.
#[derive(Clone, PartialEq, Debug)]
pub enum Label {
    Color(Option<MarkerColor>),
    /// Those typed, separated by commas; or taken away.
    Tag(String, bool),
    Folder(Option<Id>),
    /// One made for them, to be named.
    NewFolder,
    /// Opens the window where their note is written.
    Note,
}

/// What is being typed.
#[derive(Default)]
pub struct Drafts {
    /// In the menu, and in Properties.
    tag: [String; 2],
    note: Option<Note>,
}

struct Note {
    media: Vec<Id>,
    text: String,
    /// They do not all have the same one: it is left alone as long as nothing is typed.
    several: bool,
    focused: bool,
}

pub fn paint(p: &mut Project, media: &[Id], color: Option<MarkerColor>) {
    p.media.iter_mut().filter(|m| media.contains(&m.id)).for_each(|m| m.color = color);
}

/// Does it, as a step of the history.
pub fn apply(st: &mut State, media: &[Id], label: Label) {
    match label {
        Label::Color(color) => drop(st.doc.edit(n_("Color media"), |p| paint(p, media, color))),
        Label::Tag(text, on) => {
            let tags = if on { folders::typed(&text) } else { vec![text] };
            if !tags.is_empty() {
                st.doc.edit(if on { n_("Tag media") } else { n_("Take a tag off") }, |p| tags.iter().for_each(|t| folders::set_tag(p, media, t, on)));
            }
        }
        Label::Folder(folder) => drop(st.doc.edit(n_("Put media in a folder"), |p| folders::put(p, media, folder))),
        Label::NewFolder => crate::media_places::create(st, None, media),
        Label::Note => {
            let mut notes = media.iter().filter_map(|id| st.doc.project.media_item(*id)).map(|m| m.note.clone());
            let first = notes.next().unwrap_or_default();
            let several = notes.any(|n| n != first);
            st.media.drafts.note = Some(Note { media: media.to_vec(), text: if several { String::new() } else { first }, several, focused: false });
        }
    }
}

/// A small square to choose a color, crossed out for none. Returns whether it was clicked.
pub fn square(ui: &mut egui::Ui, color: Option<MarkerColor>, on: bool) -> bool {
    let (rect, resp) = ui.allocate_exact_size(vec2(19.0, theme::ROW), Sense::click());
    let square = Rect::from_center_size(rect.center(), vec2(15.0, 15.0));
    let painter = ui.painter();
    match color {
        Some(color) => drop(painter.rect_filled(square, 2.0, markers_ui::color_of(color))),
        None => {
            painter.rect(square, 2.0, theme::FIELD, Stroke::new(1.0, theme::FAINT), StrokeKind::Inside);
            painter.line_segment([square.left_bottom() + vec2(3.0, -3.0), square.right_top() + vec2(-3.0, 3.0)], Stroke::new(1.5, theme::DIM));
        }
    }
    let edge = if on { Some(Color32::WHITE) } else { resp.hovered().then_some(theme::DIM) };
    if let Some(edge) = edge {
        painter.rect_stroke(square, 2.0, Stroke::new(1.5, edge), StrokeKind::Outside);
    }
    resp.on_hover_text(color.map_or(tr!("No color"), MarkerColor::name)).clicked()
}

/// All of them, and none; `now`: the one it is, if it is the same everywhere.
pub fn colors(ui: &mut egui::Ui, now: Option<Option<MarkerColor>>) -> Option<Option<MarkerColor>> {
    let mut picked = None;
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing = vec2(3.0, 1.0);
        for color in std::iter::once(None).chain(MarkerColor::ALL.map(Some)) {
            if square(ui, color, now == Some(color)) {
                picked = Some(color);
            }
        }
    });
    picked
}

/// The value they all have.
fn common<T: PartialEq>(all: &[&MediaItem], of: impl Fn(&MediaItem) -> T) -> Option<T> {
    let first = of(all.first()?);
    all.iter().all(|m| of(m) == first).then_some(first)
}

fn those<'a>(p: &'a Project, media: &[Id]) -> Vec<&'a MediaItem> {
    p.media.iter().filter(|m| media.contains(&m.id)).collect()
}

/// In the menu of a tile: what to do to these media.
pub fn menu(ui: &mut egui::Ui, p: &Project, drafts: &mut Drafts, media: &[Id]) -> Option<Label> {
    let all = those(p, media);
    let mut out = None;
    egui::Frame::NONE.inner_margin(egui::Margin::symmetric(4, 2)).show(ui, |ui| {
        if let Some(color) = colors(ui, common(&all, |m| m.color)) {
            out = Some(Label::Color(color));
            ui.close();
        }
    });
    theme::settings_menu(ui, &icons::with(icons::TAG, tr!("Tags")), |ui| {
        let typed = tag_field(ui, &mut drafts.tag[0], 190.0);
        let known = folders::tags(p);
        egui::ScrollArea::vertical().max_height(300.0).show(ui, |ui| {
            for (tag, _) in known {
                let n = all.iter().filter(|m| has(m, &tag)).count();
                let mut on = n == all.len();
                if ui.add(egui::Checkbox::new(&mut on, &tag).indeterminate(n > 0 && n < all.len())).changed() {
                    out = Some(Label::Tag(tag, on));
                }
            }
        });
        out = typed.map(|t| Label::Tag(t, true)).or(out.take());
    });
    ui.menu_button(icons::with(icons::FOLDER, tr!("Put in a folder")), |ui| {
        if let Some(label) = folder_list(ui, p, common(&all, |m| m.folder)) {
            out = Some(label);
            ui.close();
        }
    });
    let noted = all.iter().any(|m| !m.note.trim().is_empty());
    if ui.button(icons::with(icons::NOTE, if noted { tr!("Change the note…") } else { tr!("Write a note…") })).clicked() {
        out = Some(Label::Note);
        ui.close();
    }
    out
}

fn has(m: &MediaItem, tag: &str) -> bool {
    let tag = rveg_engine::search::folded(tag);
    m.tags.iter().any(|t| rveg_engine::search::folded(t) == tag)
}

/// Where a new tag is typed; what was, once Enter is pressed.
fn tag_field(ui: &mut egui::Ui, draft: &mut String, width: f32) -> Option<String> {
    let hint = RichText::new(tr!("New tag")).color(theme::FAINT);
    let field = ui.add(egui::TextEdit::singleline(draft).hint_text(hint).desired_width(width)).on_hover_text(tr!("Then Enter. Several at once: a comma between two"));
    if field.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
        // The next one can follow.
        field.request_focus();
        return Some(std::mem::take(draft)).filter(|t| !t.trim().is_empty());
    }
    None
}

/// The folders to put something in; `now`: where it is, if it is the same everywhere.
fn folder_list(ui: &mut egui::Ui, p: &Project, now: Option<Option<Id>>) -> Option<Label> {
    let mut out = None;
    let tree = folders::tree(p);
    if !tree.is_empty() {
        egui::ScrollArea::vertical().max_height(320.0).show(ui, |ui| {
            for (depth, f) in tree {
                if ui.selectable_label(now == Some(Some(f.id)), format!("{}{}", "    ".repeat(depth), f.name)).clicked() {
                    out = Some(Label::Folder(Some(f.id)));
                }
            }
            if ui.selectable_label(now == Some(None), tr!("No folder")).clicked() {
                out = Some(Label::Folder(None));
            }
        });
        ui.separator();
    }
    if ui.button(icons::with(icons::PLUS, tr!("New folder"))).clicked() {
        out = Some(Label::NewFolder);
    }
    out
}

/// In Properties: the labels of `media`, and of those picked with it. Returns the name of what
/// changed at every key typed.
pub fn section(ui: &mut egui::Ui, st: &mut State, media: Id) -> Option<&'static str> {
    let picked: Vec<Id> = st.media.picked.iter().filter_map(|i| if let Item::Media(id) = i { Some(*id) } else { None }).collect();
    let media = if picked.contains(&media) { picked } else { vec![media] };
    let mut out = None;
    let mut changed = None;
    theme::section(ui, tr!("Organization"));
    if media.len() > 1 {
        ui.label(theme::note(trn!("For the {n} selected media", "For the {n} selected media", media.len())));
    }
    let p = &st.doc.project;
    let all = those(p, &media);
    theme::row(ui, trc("media", "Color"), tr!("Shown on its tile and on its clips"), |ui| {
        out = colors(ui, common(&all, |m| m.color)).map(Label::Color);
    });
    theme::row(ui, tr!("Folder"), "", |ui| {
        let now = common(&all, |m| m.folder);
        let name = match now {
            None => tr!("Several").to_owned(),
            Some(None) => trc("folder", "None").to_owned(),
            Some(Some(id)) => folders::get(p, id).map_or(String::new(), |f| f.name.clone()),
        };
        theme::combo("folder of a media").width(ui.available_width()).height(420.0).selected_text(name).show_ui(ui, |ui| out = folder_list(ui, p, now).or(out.take()));
    });
    theme::row(ui, tr!("Tags"), "", |ui| {
        let known = folders::tags(p);
        let width = theme::beside(ui, usize::from(!known.is_empty()));
        if let Some(typed) = tag_field(ui, &mut st.media.drafts.tag[1], width) {
            out = Some(Label::Tag(typed, true));
        }
        if !known.is_empty() {
            theme::menu(ui, icons::TAG, tr!("The tags in use"), |ui| {
                for (tag, _) in known.into_iter().filter(|(t, _)| !all.iter().all(|m| has(m, t))) {
                    if ui.button(&tag).clicked() {
                        out = Some(Label::Tag(tag, true));
                        ui.close();
                    }
                }
            });
        }
    });
    let on: Vec<(String, bool)> = folders::tags(p).into_iter().map(|(t, _)| t).filter(|t| all.iter().any(|m| has(m, t))).map(|t| (t.clone(), all.iter().all(|m| has(m, &t)))).collect();
    if !on.is_empty() {
        theme::row_with(ui, |_| {}, |ui| {
            theme::flow(ui, |ui| {
                ui.spacing_mut().item_spacing = vec2(4.0, 4.0);
                for (tag, everywhere) in on {
                    if chip(ui, &tag, everywhere) {
                        out = Some(Label::Tag(tag, false));
                    }
                }
            });
        });
    }
    if let [id] = media[..] {
        if let Some(m) = st.doc.project.media.iter_mut().find(|m| m.id == id) {
            let hint = RichText::new(tr!("A note: what there is in it, what to do with it…")).color(theme::FAINT);
            if ui.add(egui::TextEdit::multiline(&mut m.note).hint_text(hint).desired_rows(2).desired_width(ui.available_width())).changed() {
                changed = Some(n_("Note of a media"));
            }
        }
    } else if ui.button(icons::with(icons::NOTE, tr!("A note for all of them…"))).clicked() {
        out = Some(Label::Note);
    }
    if let Some(label) = out {
        apply(st, &media, label);
    }
    changed
}

/// A tag with a cross to take it off; set back when only some of the media have it.
fn chip(ui: &mut egui::Ui, tag: &str, everywhere: bool) -> bool {
    let color = if everywhere { theme::TEXT } else { theme::DIM };
    let text = theme::cut(ui.painter(), tag, theme::font(theme::SMALL), color, (ui.max_rect().width() - 30.0).max(40.0));
    let (rect, resp) = ui.allocate_exact_size(vec2(text.size().x + 25.0, 19.0), Sense::click());
    let painter = ui.painter();
    painter.rect(rect, theme::ROUND, if resp.hovered() { theme::HOVER } else { theme::RAISED }, Stroke::new(1.0, theme::EDGE), StrokeKind::Inside);
    painter.galley(pos2(rect.left() + 6.0, rect.center().y - text.size().y / 2.0), text, color);
    painter.text(pos2(rect.right() - 10.0, rect.center().y), Align2::CENTER_CENTER, icons::CLOSE, theme::font(9.0), if resp.hovered() { theme::BRIGHT } else { theme::FAINT });
    resp.on_hover_text(if everywhere { tr!("Take this tag off").to_owned() } else { tr!("Only some of them have it. Take this tag off").to_owned() }).clicked()
}

/// The window where the note of some media is written.
pub fn window(st: &mut State, ctx: &egui::Context) {
    let Some(mut n) = st.media.drafts.note.take() else { return };
    n.media.retain(|id| st.doc.project.media_item(*id).is_some());
    let name = match n.media[..] {
        [] => return,
        [id] => st.doc.project.media_item(id).map_or(String::new(), |m| m.name.clone()),
        _ => trn!("{n} media", "{n} media", n.media.len()),
    };
    let (mut closed, mut ready) = (false, false);
    let place = ctx.viewport_rect().lerp_inside(vec2(0.5, 0.4));
    egui::Window::new("note").id(egui::Id::unique("note of a media")).title_bar(false).resizable(false).pivot(Align2::CENTER_CENTER).default_pos(place).show(ctx, |ui| {
        ui.set_width(380.0);
        closed = theme::window_head(ui, icons::NOTE, &tr!("Note: {name}", name = name), true);
        let hint = if n.several { tr!("They have different notes: this one will take their place") } else { tr!("What there is in it, what to do with it…") };
        let field = ui.add(egui::TextEdit::multiline(&mut n.text).hint_text(RichText::new(hint).color(theme::FAINT)).desired_rows(5).desired_width(ui.available_width()));
        if !std::mem::replace(&mut n.focused, true) {
            field.request_focus();
        }
        // Enter begins another line.
        ready = ui.input(|i| i.modifiers.command && i.key_pressed(egui::Key::Enter));
        closed |= ui.input(|i| i.key_pressed(egui::Key::Escape));
        theme::buttons(ui, |ui| {
            ready |= theme::main_button(ui, true, tr!("OK")).on_hover_text("Ctrl+Enter").clicked();
            closed |= theme::other_button(ui, tr!("Cancel")).clicked();
        });
    });
    if ready {
        let text = n.text.trim().to_owned();
        let same = n.several && text.is_empty() || those(&st.doc.project, &n.media).iter().all(|m| m.note == text);
        if !same {
            st.doc.edit(n_("Note of a media"), |p| p.media.iter_mut().filter(|m| n.media.contains(&m.id)).for_each(|m| m.note = text.clone()));
        }
    } else if !closed {
        st.media.drafts.note = Some(n);
    }
}
