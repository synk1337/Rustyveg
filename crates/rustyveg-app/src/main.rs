//! Rustyveg — video editor.
//!
//! `rustyveg [PROJECT.rveg]`: opens a project, otherwise an empty one;
//! `rustyveg --demo` (or `RUSTYVEG_DEMO=1`): starts from the demo project, for development and
//! automated checks;
//! `rustyveg --version`: prints the version.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod ai_ui;
mod align_ui;
mod attributes_ui;
mod app;
mod around_ui;
mod audio_library;
mod autosave;
mod buses_ui;
mod cameras_ui;
mod captions_ui;
mod changes_ui;
mod clip_sounds;
mod close_view;
mod color_keys;
mod color_ui;
mod compositing_ui;
mod crash;
mod crosses;
mod curves;
mod curves_ui;
mod cutout_work;
mod cutouts;
mod direct;
mod dock;
mod duck_ui;
mod edge_view;
mod exchange_ui;
mod export_file;
mod export_names;
mod export_presets;
mod export_queue;
mod export_ui;
mod export_words;
mod file_drop;
mod film;
mod flare_ui;
mod followed;
mod font_picker;
mod full_screen;
mod fx_keys;
mod fx_library;
mod gallery;
mod gather_ui;
mod gpu;
mod grip;
mod hand;
mod highlights_ui;
mod icons;
mod in_scene;
mod inspector;
mod keys;
mod keys_clip;
mod keys_ui;
mod keys_view;
mod lang;
mod library;
mod listening;
mod labels_ui;
mod layers_ui;
mod looks_ui;
mod loud_ui;
mod markers_ui;
mod masks;
mod media_places;
mod media_ui;
mod memory;
mod microphone;
mod mixer;
mod moves_ui;
mod opening;
mod outside;
mod own_moves_ui;
mod pancrop_ui;
mod path_ui;
mod photo;
mod panels;
mod picture_ui;
mod plugin_windows;
mod plugins_ui;
mod pitch;
mod playback;
mod preview;
mod proxies;
mod ramps;
mod record_ui;
mod reframe;
mod rhythm;
mod robot;
mod scopes;
mod send_ui;
mod series_ui;
mod separate_ui;
mod shelf;
mod sound_library;
mod spots_ui;
mod source_viewer;
mod stabilize_ui;
mod surface_watch;
mod surfaces;
mod search_ui;
mod shapes;
mod takes_ui;
mod templates_ui;
mod text_ui;
mod theme;
mod thumbs;
mod time_view;
mod timeline;
mod timelines_ui;
mod tools;
mod transition_ui;
mod update;
mod versions;
mod versions_ui;
mod vertical_ui;
mod voice_ui;
mod user_file;
mod waves;
mod window_overlay;
mod windows;

use eframe::egui;

fn main() -> eframe::Result {
    // Started by another editor to run a plug-in, or its AI models: nothing else.
    rveg_plugins::serve_if_asked();
    rveg_ai::serve_if_asked();
    if std::env::args().nth(1).as_deref() == Some("--version") {
        println!("Rustyveg {}", env!("CARGO_PKG_VERSION"));
        return Ok(());
    }
    if std::env::args().nth(1).as_deref() == Some("--try-ai") {
        std::process::exit(ai_ui::try_from_command_line());
    }
    robot::prepare();
    let args: Vec<std::ffi::OsString> = std::env::args_os().skip(1).collect();
    let demo = args.iter().any(|a| a == "--demo") || std::env::var_os("RUSTYVEG_DEMO").is_some();
    let path = args.into_iter().find(|a| !a.to_string_lossy().starts_with("--")).map(std::path::PathBuf::from);
    // The language first: the message of a crash speaks it.
    lang::pick();
    crash::offer_last_report();
    crash::install();
    proxies::keep_sounds();
    // Numeric keypad told apart from the keyboard's digit row (Vegas shortcuts).
    keys::install();
    let icon = std::sync::Arc::new(egui::IconData { rgba: include_bytes!("../assets/icone-64.rgba").to_vec(), width: 64, height: 64 });
    // Automated check: forced window size (`RUSTYVEG_WINDOW=2560x1360`).
    let size = std::env::var("RUSTYVEG_WINDOW")
        .ok()
        .filter(|_| std::env::var_os("RUSTYVEG_CAPTURE").is_some())
        .and_then(|v| v.split_once('x').and_then(|(w, h)| Some([w.parse().ok()?, h.parse().ok()?])))
        .unwrap_or(robot::size().map_or([1500.0, 920.0], Into::into));
    // The window, on the graphics APIs `apis`.
    let window = |apis: eframe::wgpu::Backends| {
        let mut options = eframe::NativeOptions {
            viewport: robot::hidden(egui::ViewportBuilder::default().with_title("Rustyveg").with_icon(icon.clone()).with_inner_size(size).with_min_inner_size([900.0, 600.0])),
            ..Default::default()
        };
        if let eframe::egui_wgpu::WgpuSetup::CreateNew(setup) = &mut options.wgpu_options.wgpu_setup {
            setup.instance_descriptor.backends = apis;
        }
        let path = path.clone();
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| eframe::run_native("Rustyveg", options, Box::new(move |cc| Ok(Box::new(app::App::new(cc, path, demo)))))))
    };
    crash::step("opening the window");
    let mut tries = gpu::backends(true).into_iter();
    let mut run = window(tries.next().expect("a graphics API"));
    // No graphics card for these APIs (DirectX 12 on an old one): the next ones.
    for apis in tries {
        if !matches!(run, Ok(Err(eframe::Error::Wgpu(_)))) {
            break;
        }
        crash::step("no graphics card for this API, trying the others");
        run = window(apis);
    }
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
