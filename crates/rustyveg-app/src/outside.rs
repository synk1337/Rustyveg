//! What leaves the editor's window: the file dialogs of the system, its file explorer, its sound
//! output. Everything goes through here, so that the bench ([`crate::robot`]) has none of it: a
//! robot that clicks at random must not open a page, write in a folder of the user or play a sound.

use std::path::{Path, PathBuf};

use rfd::FileDialog;

use crate::robot;

/// Asks for a file; `None`: cancelled.
pub fn pick_file(dialog: FileDialog) -> Option<PathBuf> {
    if robot::is_on() { robot::some_file() } else { dialog.pick_file() }
}

/// Asks for one or more files.
pub fn pick_files(dialog: FileDialog) -> Option<Vec<PathBuf>> {
    if robot::is_on() { robot::some_file().map(|f| vec![f]) } else { dialog.pick_files() }
}

/// Asks for a folder.
pub fn pick_folder(dialog: FileDialog) -> Option<PathBuf> {
    if robot::is_on() { robot::folder() } else { dialog.pick_folder() }
}

/// Where a folder goes when nobody chose a place for it: beside `path`, else in the documents.
pub fn folder_for(path: Option<&Path>) -> PathBuf {
    if robot::is_on() {
        return robot::folder().unwrap_or_else(std::env::temp_dir);
    }
    let documents = || std::env::var_os("USERPROFILE").map_or_else(std::env::temp_dir, |h| PathBuf::from(h).join("Documents"));
    path.and_then(Path::parent).filter(|p| !p.as_os_str().is_empty()).map_or_else(documents, Path::to_owned)
}

/// Asks where to write a file, whose name usually ends in `extension`.
pub fn save_file(dialog: FileDialog, extension: &str) -> Option<PathBuf> {
    if robot::is_on() { robot::new_file(extension) } else { dialog.save_file() }
}

/// Opens the page of the system's settings that lets programs use the microphone.
pub fn microphone_settings() {
    if robot::is_on() {
        return;
    }
    #[cfg(windows)]
    let _ = std::process::Command::new("explorer").arg("ms-settings:privacy-microphone").spawn();
    #[cfg(target_os = "macos")]
    let _ = std::process::Command::new("open").arg("x-apple.systempreferences:com.apple.preference.security?Privacy_Microphone").spawn();
}

/// Opens the folder of a file, the file selected.
pub fn show_in_explorer(path: &Path) {
    if robot::is_on() {
        return;
    }
    let mut explorer = std::process::Command::new("explorer");
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        // The path alone in quotes: with the whole option in quotes, a path with spaces is lost.
        explorer.raw_arg(format!("/select,\"{}\"", path.display()));
    }
    #[cfg(not(windows))]
    explorer.arg(path);
    let _ = explorer.spawn();
}
