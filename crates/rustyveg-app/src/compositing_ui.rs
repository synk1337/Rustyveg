//! Compositing in the Properties panel: the blend modes of tracks and clips, the opacity of a
//! clip, the matte of a track.
//!
//! The 26 modes come in a menu grouped as in every editor (darken, lighten, contrast,
//! compare, components), each group explained in a tooltip. Hovering a mode shows it in the
//! preview at once, as Photoshop does and as video editors don't: no more trying the modes one by
//! one to find the one that works.

use std::hash::{Hash, Hasher};

use eframe::egui::{self, Color32, CornerRadius, FontId, Rect, RichText, Stroke, StrokeKind, vec2};
use rveg_core::i18n::n_;
use rveg_core::tr;
use rveg_engine::edit;
use rveg_engine::model::{Matte, MatteKind};
use rveg_engine::{BlendMode, Id, Project};

use crate::app::State;

/// What a blend mode belongs to.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub enum BlendTarget {
    Track(Id),
    Event(Id),
}

/// The mode hovered in a blend menu, shown by the preview: where, which one, and the frame of the
/// interface that last asked for it (`u64::MAX`: until another is hovered, for automated checks).
pub type BlendHover = Option<(BlendTarget, BlendMode, u64)>;

/// The blend mode menu, grouped; the mode hovered goes into `hover` for the preview.
pub fn blend_menu(ui: &mut egui::Ui, id_salt: &str, value: &mut BlendMode, target: BlendTarget, hover: &mut BlendHover) -> bool {
    let mut changed = false;
    let frame = ui.ctx().cumulative_frame_nr();
    egui::ComboBox::from_id_salt(id_salt).selected_text(value.label()).height(720.0).show_ui(ui, |ui| {
        for (i, group) in BlendMode::GROUPS.iter().enumerate() {
            if i > 0 {
                ui.separator();
            }
            for &m in group.iter() {
                let r = ui.selectable_value(value, m, m.label()).on_hover_text(m.hint());
                changed |= r.changed();
                if r.hovered() {
                    *hover = Some((target, m, frame));
                }
            }
        }
    });
    changed
}

/// The current mode of `target`.
fn mode_of(p: &Project, target: BlendTarget) -> Option<BlendMode> {
    match target {
        BlendTarget::Track(id) => p.video_tracks.iter().find(|t| t.id == id).map(|t| t.blend),
        BlendTarget::Event(id) => edit::video_event(p, id).map(|e| e.blend),
    }
}

/// Gives `target` the mode `mode`.
pub fn set_mode(p: &mut Project, target: BlendTarget, mode: BlendMode) {
    match target {
        BlendTarget::Track(id) => {
            if let Some(t) = p.video_tracks.iter_mut().find(|t| t.id == id) {
                t.blend = mode;
            }
        }
        BlendTarget::Event(id) => {
            if let Some(e) = edit::video_event_mut(p, id) {
                e.blend = mode;
            }
        }
    }
}

/// The mode the preview shows in place of the project's (a mode hovered in a menu): where, which
/// one, and a key that changes with them. `frame`: the frame of the interface being drawn.
pub fn hovered(st: &State, frame: u64) -> Option<(u64, BlendTarget, BlendMode)> {
    let (target, mode, asked) = st.blend_hover?;
    if asked != u64::MAX && asked + 1 < frame {
        return None;
    }
    if mode_of(&st.doc.project, target)? == mode {
        return None;
    }
    let mut h = std::collections::hash_map::DefaultHasher::new();
    ("blend", target, mode).hash(&mut h);
    // Distinct from every revision of the project (they never reach the top bit).
    Some((h.finish() | 1 << 63, target, mode))
}

/// Over the preview `img`, while a mode is hovered: its name.
pub fn hover_overlay(ui: &mut egui::Ui, st: &State, img: Rect) {
    let Some((_, _, mode)) = hovered(st, ui.ctx().cumulative_frame_nr()) else { return };
    let text = tr!("Preview of the blend mode “{name}” · click it to apply it", name = mode.label());
    let painter = ui.painter_at(img);
    let galley = painter.layout_no_wrap(text, FontId::proportional(12.5), Color32::WHITE);
    let rect = Rect::from_min_size(img.left_top() + vec2(8.0, 8.0), galley.size() + vec2(14.0, 8.0));
    painter.rect(rect, CornerRadius::same(4), Color32::from_rgba_unmultiplied(20, 18, 12, 215), Stroke::new(1.0, Color32::from_rgb(255, 196, 90)), StrokeKind::Inside);
    painter.galley(rect.min + vec2(7.0, 4.0), galley, Color32::WHITE);
}

/// Automated checks: `blend:screen` gives the mode to the selected clip (otherwise the selected
/// video track); `blendhover:screen` shows it in the preview as if hovered.
pub fn automate(st: &mut State, key: &str, v: &str) {
    let Some(mode) = BlendMode::all().find(|m| serde_json::to_string(m).is_ok_and(|s| s.trim_matches('"') == v)) else { return };
    let target = match (st.selection.first(), st.selected_track) {
        (Some(id), _) => BlendTarget::Event(*id),
        (None, Some((edit::Kind::Video, i))) => match st.doc.project.video_tracks.get(i) {
            Some(t) => BlendTarget::Track(t.id),
            None => return,
        },
        _ => return,
    };
    if key == "blendhover" {
        st.blend_hover = Some((target, mode, u64::MAX));
    } else {
        st.doc.edit(n_("Compositing mode"), |p| set_mode(p, target, mode));
    }
}

/// Automated checks: `matte:1` makes video track 1 (counted from 1) the matte of the selected
/// track; `matte:1luma`, `matte:1luma!` (inverted), `matte:` takes it off.
pub fn automate_matte(st: &mut State, v: &str) {
    let Some((edit::Kind::Video, track)) = st.selected_track else { return };
    let digits: String = v.chars().take_while(char::is_ascii_digit).collect();
    let matte = digits.parse::<usize>().ok().and_then(|n| st.doc.project.video_tracks.get(n.wrapping_sub(1))).map(|t| Matte {
        track: t.id,
        kind: if v.contains("luma") { MatteKind::Luma } else { MatteKind::Alpha },
        invert: v.ends_with('!'),
    });
    st.doc.edit(n_("Track matte"), |p| {
        if let Some(t) = p.video_tracks.get_mut(track) {
            t.matte = matte;
        }
    });
}

/// Name of video track `i` (its number if it has none).
pub fn track_name(p: &Project, i: usize) -> String {
    match p.video_tracks.get(i) {
        Some(t) if !t.name.trim().is_empty() => format!("{}  {}", i + 1, t.name),
        _ => tr!("Video track {number}", number = i + 1),
    }
}

/// The matte rows of the Properties of video track `track` (in its grid), or the note of a matte
/// track. Returns the label of the change made.
pub fn matte_rows(ui: &mut egui::Ui, p: &mut Project, track: usize) -> Option<&'static str> {
    let id = p.video_tracks.get(track)?.id;
    // A track that is another's matte has none itself (no matte of a matte).
    if let Some(fill) = p.video_tracks.iter().position(|t| t.id != id && t.matte.is_some_and(|m| m.track == id)) {
        ui.label(tr!("Matte"));
        ui.label(RichText::new(tr!("Matte of {track}: hidden. Mute it to show {track} whole.", track = track_name(p, fill))).size(11.5).color(Color32::from_rgb(230, 200, 120)));
        ui.end_row();
        return None;
    }
    let candidates: Vec<(usize, Id)> = p.video_tracks.iter().enumerate().filter(|(_, t)| t.id != id && t.matte.is_none()).map(|(i, t)| (i, t.id)).collect();
    let names: Vec<(Id, String)> = candidates.iter().map(|&(i, tid)| (tid, track_name(p, i))).collect();
    let t = &mut p.video_tracks[track];
    let mut changed = None;
    ui.label(tr!("Matte")).on_hover_text(tr!("Shows this track only where another track's picture says: a title, a shape, a keyed subject. That track is hidden"));
    let current = t.matte.and_then(|m| names.iter().find(|(tid, _)| *tid == m.track)).map(|(_, n)| n.clone());
    egui::ComboBox::from_id_salt("matte").selected_text(current.unwrap_or_else(|| tr!("None").to_owned())).show_ui(ui, |ui| {
        if ui.selectable_label(t.matte.is_none(), tr!("None")).clicked() && t.matte.is_some() {
            t.matte = None;
            changed = Some(n_("Track matte"));
        }
        for (tid, name) in &names {
            let on = t.matte.is_some_and(|m| m.track == *tid);
            if ui.selectable_label(on, name).clicked() && !on {
                t.matte = Some(Matte { track: *tid, kind: t.matte.map_or(MatteKind::Alpha, |m| m.kind), invert: t.matte.is_some_and(|m| m.invert) });
                changed = Some(n_("Track matte"));
            }
        }
    });
    ui.end_row();
    if let Some(m) = t.matte.as_mut() {
        ui.label("");
        ui.horizontal(|ui| {
            let alpha = ui.selectable_value(&mut m.kind, MatteKind::Alpha, tr!("Alpha")).on_hover_text(tr!("Its transparency: where it has a picture"));
            let luma = ui.selectable_value(&mut m.kind, MatteKind::Luma, tr!("Brightness")).on_hover_text(tr!("Its brightness: white shows, black hides"));
            if alpha.changed() || luma.changed() {
                changed = Some(n_("Track matte"));
            }
            if ui.checkbox(&mut m.invert, tr!("Invert")).changed() {
                changed = Some(n_("Track matte"));
            }
        });
        ui.end_row();
    }
    changed
}

/// The badge of a video track's header: ◩ on a matte track, ◩ and the matte's number on the
/// track it cuts out. (text, tooltip, whether it is the matte track).
pub fn badge(p: &Project, track: usize) -> Option<(String, String, bool)> {
    let t = p.video_tracks.get(track)?;
    if let Some(fill) = p.video_tracks.iter().position(|o| o.id != t.id && o.matte.is_some_and(|m| m.track == t.id)) {
        let name = track_name(p, fill);
        let tip = if t.muted { tr!("Matte of {track}, muted: {track} shows whole", track = name) } else { tr!("Matte of {track}: hidden. Mute it to show {track} whole.", track = name) };
        return Some(("◩".to_owned(), tip, true));
    }
    let m = t.matte?;
    let i = p.video_tracks.iter().position(|o| o.id == m.track)?;
    let kind = match (m.kind, m.invert) {
        (MatteKind::Alpha, false) => tr!("alpha"),
        (MatteKind::Alpha, true) => tr!("inverted alpha"),
        (MatteKind::Luma, false) => tr!("brightness"),
        (MatteKind::Luma, true) => tr!("inverted brightness"),
    };
    Some((format!("◩{}", i + 1), tr!("Shown through the matte of {track} ({kind})", track = track_name(p, i), kind = kind), false))
}
