//! Rustyveg — video editor.
//!
//! `rustyveg [PROJECT.rveg]`: opens a project, otherwise an empty one;
//! `rustyveg --demo` (or `RUSTYVEG_DEMO=1`): starts from the demo project, for development and
//! automated checks;
//! `rustyveg --version`: prints the version.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;
mod color_ui;
mod crash;
mod dock;
mod export_ui;
mod file_drop;
mod gallery;
mod gpu;
mod inspector;
mod keys;
mod lang;
mod library;
mod layers_ui;
mod looks_ui;
mod mixer;
mod pancrop_ui;
mod panels;
mod playback;
mod preview;
mod scopes;
mod thumbs;
mod timeline;
mod tools;
mod tracker;
mod update;

use eframe::egui;

fn main() -> eframe::Result {
    if std::env::args().nth(1).as_deref() == Some("--version") {
        println!("Rustyveg {}", env!("CARGO_PKG_VERSION"));
        return Ok(());
    }
    let args: Vec<std::ffi::OsString> = std::env::args_os().skip(1).collect();
    let demo = args.iter().any(|a| a == "--demo") || std::env::var_os("RUSTYVEG_DEMO").is_some();
    let path = args.into_iter().find(|a| !a.to_string_lossy().starts_with("--")).map(std::path::PathBuf::from);
    // The language first: the message of a crash speaks it.
    lang::pick();
    crash::offer_last_report();
    crash::install();
    // Numeric keypad told apart from the keyboard's digit row (Vegas shortcuts).
    keys::install();
    let icon = egui::IconData { rgba: include_bytes!("../assets/icone-64.rgba").to_vec(), width: 64, height: 64 };
    // Automated check: forced window size (`RUSTYVEG_WINDOW=2560x1360`).
    let size = std::env::var("RUSTYVEG_WINDOW")
        .ok()
        .filter(|_| std::env::var_os("RUSTYVEG_CAPTURE").is_some())
        .and_then(|v| v.split_once('x').and_then(|(w, h)| Some([w.parse().ok()?, h.parse().ok()?])))
        .unwrap_or([1500.0, 920.0]);
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default().with_title("Rustyveg").with_icon(icon).with_inner_size(size).with_min_inner_size([900.0, 600.0]),
        ..Default::default()
    };
    crash::step("opening the window");
    let run = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| eframe::run_native("Rustyveg", options, Box::new(move |cc| Ok(Box::new(app::App::new(cc, path, demo)))))));
    match run {
        Ok(Ok(())) => Ok(()),
        Ok(Err(e)) => {
            crash::fatal(crash::Fatal::NoWindow(e.to_string()));
            Err(e)
        }
        // The panic is in the report already (crash::install).
        Err(_) => {
            crash::fatal(crash::Fatal::Crashed);
            std::process::exit(101)
        }
    }
}
