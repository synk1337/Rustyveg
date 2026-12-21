//! The font menu of a title: the families of the computer, each name followed by a sample in its
//! own letters (so that a symbol font still shows its name), filtered as one types. The samples
//! are drawn by the title engine (`rveg_video::title::sample`) a few per frame, then kept.

use std::cell::RefCell;
use std::collections::HashMap;
use std::hash::Hash;

use eframe::egui;
use egui::{Color32, TextureHandle, vec2};
use rveg_core::{tr, trn};
use rveg_video::font;

/// Height of a sample (pixels of the interface).
const SAMPLE: f32 = 17.0;

thread_local! {
    /// The samples drawn so far, by family (`None`: the family draws nothing).
    static SAMPLES: RefCell<HashMap<String, Option<TextureHandle>>> = RefCell::new(HashMap::new());
}

/// The sample of `family`, drawn now if `budget` allows it.
fn sample(ctx: &egui::Context, family: &str, budget: &mut u32) -> Option<TextureHandle> {
    if let Some(s) = SAMPLES.with(|m| m.borrow().get(family).cloned()) {
        return s;
    }
    if *budget == 0 {
        ctx.request_repaint();
        return None;
    }
    *budget -= 1;
    let ppp = ctx.pixels_per_point();
    let tex = rveg_video::title::sample(family, family, SAMPLE * ppp).map(|(w, h, cov)| {
        let pixels: Vec<Color32> = cov.iter().map(|c| Color32::from_white_alpha((c.clamp(0.0, 1.0) * 255.0).round() as u8)).collect();
        ctx.load_texture(format!("font sample {family}"), egui::ColorImage::new([w as usize, h as usize], pixels), egui::TextureOptions::LINEAR)
    });
    SAMPLES.with(|m| m.borrow_mut().insert(family.to_owned(), tex.clone()));
    tex
}

/// The family name `current` picked from the menu; `true` when it changed.
pub fn pick(ui: &mut egui::Ui, salt: impl Hash + std::fmt::Debug, current: &mut String) -> bool {
    let id = ui.make_persistent_id(("font picker", salt));
    let installed = font::family(current).is_some();
    let shown = if installed || font::families().is_empty() { current.clone() } else { tr!("{name} (not installed)", name = current.as_str()) };
    let mut changed = false;
    egui::ComboBox::from_id_salt(id).selected_text(shown).width(180.0).height(360.0).show_ui(ui, |ui| {
        let search_id = id.with("search");
        let mut search: String = ui.data(|d| d.get_temp(search_id)).unwrap_or_default();
        let field = ui.add(egui::TextEdit::singleline(&mut search).hint_text(tr!("Search a font")).desired_width(260.0));
        if field.changed() {
            ui.data_mut(|d| d.insert_temp(search_id, search.clone()));
        }
        if !field.has_focus() && ui.memory(|m| m.focused().is_none()) {
            field.request_focus();
        }
        let needle = search.to_lowercase();
        let families: Vec<&font::Family> = font::families().iter().filter(|f| needle.is_empty() || f.name.to_lowercase().contains(&needle)).collect();
        if families.is_empty() {
            ui.weak(tr!("No font found"));
            return;
        }
        let mut budget = 6;
        let row = SAMPLE + 8.0;
        egui::ScrollArea::vertical().max_height(320.0).auto_shrink([false, true]).show_rows(ui, row, families.len(), |ui, range| {
            for fam in &families[range] {
                let selected = fam.name.eq_ignore_ascii_case(current);
                ui.horizontal(|ui| {
                    ui.set_min_height(row);
                    let resp = ui.add_sized(vec2(130.0, row), egui::Button::selectable(selected, fam.name.as_str()).truncate());
                    let resp = match sample(ui.ctx(), &fam.name, &mut budget) {
                        Some(tex) => {
                            let size = tex.resolution_vec2() / ui.ctx().pixels_per_point();
                            let size = if size.x > 150.0 { size * (150.0 / size.x) } else { size };
                            let color = if selected { ui.visuals().selection.stroke.color } else { ui.visuals().text_color() };
                            resp | ui.add(egui::Image::from_texture(egui::load::SizedTexture::new(tex.id(), size)).tint(color).sense(egui::Sense::click()))
                        }
                        None => resp,
                    };
                    let faces = fam.faces.len();
                    let resp = resp.on_hover_text(trn!("{n} style", "{n} styles", faces));
                    if resp.clicked() && !selected {
                        *current = fam.name.clone();
                        changed = true;
                        ui.close();
                    }
                });
            }
        });
    });
    changed
}

/// Lists the fonts of the computer in the background, so that the menu opens at once.
pub fn warm_up() {
    std::thread::spawn(|| {
        font::families();
    });
}
