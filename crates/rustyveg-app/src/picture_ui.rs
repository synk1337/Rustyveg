//! A setting that holds a picture of the user ([`rveg_core::ParamKind::Picture`]): the picture, small,
//! and what chooses it. It is made small when chosen, and goes with the project
//! ([`rveg_core::pictures`]): the file it came from is no longer needed.

use std::cell::RefCell;
use std::collections::HashMap;
use std::hash::Hash;
use std::path::Path;

use eframe::egui::{self, Rect, TextureHandle, vec2};
use rveg_core::{pictures, tr};
use rveg_video::flare_matter::LONGEST;
use rveg_video::png;

use crate::{icons, outside, theme};

/// Largest side of a picture as shown (pixels of the interface).
const SHOWN: f32 = 64.0;

thread_local! {
    /// The pictures shown so far, by name (`None`: one that is not there, or damaged).
    static SHELF: RefCell<HashMap<String, Option<TextureHandle>>> = RefCell::new(HashMap::new());
}

fn texture(ctx: &egui::Context, name: &str) -> Option<TextureHandle> {
    if let Some(t) = SHELF.with(|s| s.borrow().get(name).cloned()) {
        return t;
    }
    let made = pictures::get(name).and_then(|file| png::decode_rgb8(&file, (LONGEST * LONGEST) as usize)).map(|(w, h, rgb)| ctx.load_texture(format!("setting {name}"), egui::ColorImage::from_rgb([w as usize, h as usize], &rgb), egui::TextureOptions::LINEAR));
    SHELF.with(|s| s.borrow_mut().insert(name.to_owned(), made.clone()));
    made
}

/// The picture `path`, kept: its name.
pub fn keep(path: &Path) -> Result<String, String> {
    rveg_media::texture(path, LONGEST).map(pictures::keep)
}

/// Asks for a picture and keeps it; `None`: cancelled.
pub fn choose() -> Option<Result<String, String>> {
    let dialog = rfd::FileDialog::new().set_title(tr!("Choose a picture")).add_filter(tr!("Image files"), &crate::app::IMAGE_EXT).add_filter(tr!("All files"), &["*"]);
    outside::pick_file(dialog).map(|p| keep(&p))
}

/// The picture `current` and the button that changes it; `true` when it changed.
pub fn pick(ui: &mut egui::Ui, salt: impl Hash + std::fmt::Debug, current: &mut String) -> bool {
    let id = ui.make_persistent_id(("picture", salt));
    let mut changed = false;
    ui.horizontal(|ui| {
        let there = !current.is_empty();
        if there {
            match texture(ui.ctx(), current) {
                Some(t) => {
                    let size = t.resolution_vec2();
                    let (rect, _) = ui.allocate_exact_size(size * (SHOWN / size.max_elem()), egui::Sense::hover());
                    ui.painter().rect_filled(rect, theme::ROUND, theme::STAGE);
                    ui.painter().image(t.id(), rect, Rect::from_min_size(egui::Pos2::ZERO, vec2(1.0, 1.0)), egui::Color32::WHITE);
                    theme::tile_outline(ui.painter(), rect, false, false);
                }
                None => {
                    ui.label(theme::warning(tr!("Missing picture")));
                }
            }
        }
        ui.vertical(|ui| {
            let text = if there { tr!("Replace…") } else { tr!("Choose a picture…") };
            let tip = tr!("A picture on a black background: only its light is added. It is copied into the project, the file is no longer needed.");
            if ui.button(icons::with(icons::IMAGE, text)).on_hover_text(tip).clicked()
                && let Some(chosen) = choose()
            {
                let error = match chosen {
                    Ok(name) => {
                        changed = *current != name;
                        *current = name;
                        String::new()
                    }
                    Err(e) => e,
                };
                ui.data_mut(|d| d.insert_temp(id, error));
            }
            if let Some(e) = ui.data(|d| d.get_temp::<String>(id)).filter(|e| !e.is_empty()) {
                ui.label(theme::warning(e));
            }
        });
    });
    changed
}
