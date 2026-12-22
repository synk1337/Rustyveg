//! Language of the interface: choice, memory, Windows language, fonts.
//!
//! At the first start the language is the one of Windows (if Rustyveg speaks it, else English);
//! after that, the one chosen in the menu, kept in `%APPDATA%\Rustyveg\language.txt`.
//! `RUSTYVEG_LANG=ja` forces a language (automated checks).
//!
//! The font of Windows covers Latin, Greek and Cyrillic (`theme::fonts`). Japanese, Chinese and
//! Korean come from the fonts every Windows has too (Yu Gothic, Microsoft YaHei, Malgun Gothic):
//! nothing to ship. They are loaded as fallbacks whatever the language, so that names of media in those scripts show too,
//! the current language's font first (the same Han character is drawn differently in Japanese
//! and Chinese).

use std::path::PathBuf;
use std::sync::Arc;

use eframe::egui;
use rveg_core::i18n::{self, Lang};

/// Where the translations are, for people who want to correct them.
pub const TRANSLATIONS_URL: &str = "https://github.com/synk1337/Rustyveg/tree/main/translations";

fn saved_path() -> PathBuf {
    let base = std::env::var_os("APPDATA").map(PathBuf::from).unwrap_or_else(std::env::temp_dir);
    base.join("Rustyveg").join("language.txt")
}

/// Chooses the language at start-up, before the window opens: a message about a window that
/// cannot open speaks it too.
pub fn pick() {
    let forced = std::env::var("RUSTYVEG_LANG").ok().and_then(|c| Lang::from_code(&c));
    let saved = || std::fs::read_to_string(saved_path()).ok().and_then(|c| Lang::from_code(&c));
    i18n::set_language(forced.or_else(saved).or_else(windows_language).unwrap_or_default());
}

/// Installs the fonts of the language chosen by [`pick`].
pub fn init(ctx: &egui::Context) {
    install_fonts(ctx, i18n::language());
}

/// Switches the interface to `lang` now, and remembers it.
pub fn choose(ctx: &egui::Context, lang: Lang) {
    if lang == i18n::language() {
        return;
    }
    i18n::set_language(lang);
    install_fonts(ctx, lang);
    let path = saved_path();
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let _ = std::fs::write(path, lang.code());
    ctx.request_repaint();
}

/// Items of the language menu: every language under its own name.
pub fn menu(ui: &mut egui::Ui) {
    let current = i18n::language();
    for lang in Lang::ALL {
        if ui.selectable_label(lang == current, lang.native_name()).clicked() {
            choose(ui.ctx(), lang);
            ui.close();
        }
    }
    ui.separator();
    if ui.button(rveg_core::tr!("Help translate…")).on_hover_text(rveg_core::tr!("Correct or complete a translation on GitHub")).clicked() {
        ui.ctx().open_url(egui::OpenUrl::new_tab(TRANSLATIONS_URL));
        ui.close();
    }
}

/// The fonts of the interface (`theme`), plus the Windows fonts for Japanese, Chinese and Korean.
fn install_fonts(ctx: &egui::Context, lang: Lang) {
    let mut fonts = egui::FontDefinitions::default();
    // (language, candidate (file, face) pairs: the first file found is used). The "UI" faces of
    // the collections: proportional kana, where the document faces give each one a full square.
    type Faces = &'static [(&'static str, u32)];
    let mut cjk: Vec<(Lang, Faces)> = vec![
        (Lang::Ja, &[("YuGothM.ttc", 1), ("meiryo.ttc", 2), ("msgothic.ttc", 1)]), // Yu Gothic UI, Meiryo UI, MS UI Gothic
        (Lang::ZhCn, &[("msyh.ttc", 1), ("simsun.ttc", 0)]),                       // Microsoft YaHei UI, SimSun
        (Lang::Ko, &[("malgun.ttf", 0)]),                                           // Malgun Gothic
    ];
    cjk.sort_by_key(|(l, _)| *l != lang);
    let dir = std::env::var_os("WINDIR").map_or_else(|| PathBuf::from(r"C:\Windows"), PathBuf::from).join("Fonts");
    crate::theme::fonts(&mut fonts, &dir);
    for (l, faces) in cjk {
        let Some((bytes, face)) = faces.iter().find_map(|(f, face)| std::fs::read(dir.join(f)).ok().map(|b| (b, *face))) else { continue };
        let name = format!("windows-{}", l.code());
        fonts.font_data.insert(name.clone(), Arc::new(egui::FontData::from_blob(Arc::new(bytes), face)));
        for family in fonts.families.values_mut() {
            family.push(name.clone());
        }
    }
    ctx.set_fonts(fonts);
}

/// First language of the Windows display languages that Rustyveg speaks.
#[cfg(windows)]
fn windows_language() -> Option<Lang> {
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetUserPreferredUILanguages(flags: u32, count: *mut u32, buffer: *mut u16, len: *mut u32) -> i32;
    }
    const MUI_LANGUAGE_NAME: u32 = 0x8;
    let (mut count, mut len) = (0u32, 0u32);
    // SAFETY: first call with no buffer, to learn its length; second call with a buffer of that length.
    unsafe {
        if GetUserPreferredUILanguages(MUI_LANGUAGE_NAME, &mut count, std::ptr::null_mut(), &mut len) == 0 || len == 0 {
            return None;
        }
        let mut buffer = vec![0u16; len as usize];
        if GetUserPreferredUILanguages(MUI_LANGUAGE_NAME, &mut count, buffer.as_mut_ptr(), &mut len) == 0 {
            return None;
        }
        // Names separated by NUL, ended by two NULs: "fr-FR\0en-US\0\0".
        String::from_utf16_lossy(&buffer).split('\0').filter(|s| !s.is_empty()).find_map(Lang::from_code)
    }
}

#[cfg(not(windows))]
fn windows_language() -> Option<Lang> {
    std::env::var("LANG").ok().and_then(|l| Lang::from_code(l.split('.').next().unwrap_or("")))
}
