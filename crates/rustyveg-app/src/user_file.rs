//! What the user keeps for every project (presets, ramps, camera moves): JSON files in
//! `%APPDATA%\Rustyveg`. Neither read nor written in capture mode and in tests: automated checks
//! always start from the same thing, and never touch the user's files.

use std::path::{Path, PathBuf};

/// A folder of the user's files.
pub fn folder(name: &str) -> PathBuf {
    path(name)
}

fn path(name: &str) -> PathBuf {
    let base = std::env::var_os("APPDATA").map(PathBuf::from).unwrap_or_else(std::env::temp_dir);
    base.join("Rustyveg").join(name)
}

/// Does the editor read and keep settings? The robot's are in its own folder.
pub fn kept() -> bool {
    !cfg!(test) && (crate::robot::is_on() || std::env::var_os("RUSTYVEG_CAPTURE").is_none())
}

/// Is it the first time the editor starts here? What it writes as it closes, or as something is
/// set, is not there.
pub fn nothing_yet() -> bool {
    kept() && ["preferences.txt", "disposition.txt", "media.json", "autosaves"].iter().all(|name| !path(name).exists())
}

pub fn read(name: &str) -> Option<String> {
    kept().then(|| std::fs::read_to_string(path(name)).ok())?
}

pub fn save(name: &str, text: &str) {
    if kept() {
        let _ = write(&path(name), text);
    }
}

/// Written beside, then put in place: a crash in between loses nothing.
fn write(path: &Path, text: &str) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let beside = path.with_extension("json.tmp");
    std::fs::write(&beside, text)?;
    std::fs::rename(beside, path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_file_is_replaced_whole() {
        let dir = std::env::temp_dir().join(format!("rustyveg-user-file-{}", std::process::id()));
        let path = dir.join("Rustyveg").join("ramps.json");
        write(&path, "a long text").unwrap();
        write(&path, "short").unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        let files = std::fs::read_dir(path.parent().unwrap()).unwrap().count();
        std::fs::remove_dir_all(&dir).unwrap();
        assert!(text == "short" && files == 1);
        // The user's own files are left alone by the tests.
        save("ramps.json", "from a test");
        assert_eq!(read("ramps.json"), None);
    }
}
