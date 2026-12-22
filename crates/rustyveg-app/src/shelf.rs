//! What the user adds to a library of effects, video or audio: favorites, and presets saved from
//! the Effects panel. Kept in a file of `%APPDATA%\Rustyveg` (not in capture mode nor in tests:
//! automated checks always start from the same library, and never touch the user's files).

use std::path::{Path, PathBuf};

use eframe::egui;
use rveg_core::PluginRef;
use serde_json::{Map, Value, json};

use crate::theme;

/// Preset saved by the user: one effect or a whole chain.
#[derive(Clone, Debug, PartialEq)]
pub struct UserPreset {
    pub name: String,
    pub chain: Vec<PluginRef>,
}

impl UserPreset {
    /// What names it in the library, among the effects and the built-in presets.
    pub fn key(&self) -> String {
        key_of(&self.name)
    }
}

fn key_of(name: &str) -> String {
    format!("user:{name}")
}

pub struct Shelf {
    /// Name of its file.
    file: &'static str,
    loaded: bool,
    persist: bool,
    favorites: Vec<String>,
    presets: Vec<UserPreset>,
    /// Everything else in the file.
    rest: Map<String, Value>,
    /// Name typed in "Save as preset…", and the last frame that menu was shown.
    draft: String,
    menu_frame: u64,
}

impl Shelf {
    pub fn new(file: &'static str) -> Shelf {
        Shelf { file, loaded: false, persist: false, favorites: Vec::new(), presets: Vec::new(), rest: Map::new(), draft: String::new(), menu_frame: 0 }
    }

    fn path(&self) -> PathBuf {
        let base = std::env::var_os("APPDATA").map(PathBuf::from).unwrap_or_else(std::env::temp_dir);
        base.join("Rustyveg").join(self.file)
    }

    /// Reads the file, the first time. `true`: it was that time.
    pub fn load(&mut self) -> bool {
        if std::mem::replace(&mut self.loaded, true) {
            return false;
        }
        self.persist = !cfg!(test) && std::env::var_os("RUSTYVEG_CAPTURE").is_none();
        if self.persist
            && let Ok(text) = std::fs::read_to_string(self.path())
        {
            self.read(&text);
        }
        true
    }

    /// What is neither a favorite nor a preset is left out.
    fn read(&mut self, text: &str) {
        let Ok(Value::Object(mut all)) = serde_json::from_str::<Value>(text) else { return };
        let mut list = |key: &str| match all.remove(key) {
            Some(Value::Array(list)) => list,
            _ => Vec::new(),
        };
        self.favorites = list("favorites").iter().filter_map(|v| v.as_str().map(str::to_owned)).collect();
        self.presets = list("presets").iter().filter_map(|v| Some(UserPreset { name: v["name"].as_str()?.to_owned(), chain: serde_json::from_value(v["effects"].clone()).ok()? })).collect();
        self.rest = all;
    }

    fn text(&self) -> String {
        let mut all = self.rest.clone();
        all.insert("favorites".into(), json!(self.favorites));
        all.insert("presets".into(), self.presets.iter().map(|p| json!({ "name": p.name, "effects": p.chain })).collect());
        serde_json::to_string_pretty(&all).unwrap_or_default()
    }

    fn save(&self) {
        if self.persist {
            let _ = self.write(&self.path());
        }
    }

    /// Written beside, then put in place: a crash in between loses nothing.
    fn write(&self, path: &Path) -> std::io::Result<()> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let beside = path.with_extension("json.tmp");
        std::fs::write(&beside, self.text())?;
        std::fs::rename(beside, path)
    }

    /// Another setting of the library, kept in the same file.
    pub fn setting(&self, key: &str) -> Option<&str> {
        self.rest.get(key)?.as_str()
    }

    pub fn set(&mut self, key: &str, value: &str) {
        self.rest.insert(key.to_owned(), json!(value));
        self.save();
    }

    pub fn favorites(&self) -> &[String] {
        &self.favorites
    }

    pub fn is_favorite(&self, key: &str) -> bool {
        self.favorites.iter().any(|f| f == key)
    }

    pub fn toggle_favorite(&mut self, key: &str) {
        if self.is_favorite(key) {
            self.favorites.retain(|f| f != key);
        } else {
            self.favorites.push(key.to_owned());
        }
        self.save();
    }

    /// Automated checks: adds `key` to the favorites.
    pub fn favorite(&mut self, key: &str) {
        self.load();
        if !self.is_favorite(key) {
            self.toggle_favorite(key);
        }
    }

    pub fn presets(&self) -> &[UserPreset] {
        &self.presets
    }

    /// Saves `chain` as `name` (instead of the preset of this name, in its place). Returns its key.
    pub fn add_preset(&mut self, name: &str, chain: &[PluginRef]) -> String {
        self.load();
        let preset = UserPreset { name: name.trim().to_owned(), chain: chain.to_vec() };
        let key = preset.key();
        match self.presets.iter_mut().find(|p| p.name == preset.name) {
            Some(p) => *p = preset,
            None => self.presets.push(preset),
        }
        self.save();
        key
    }

    /// Removes the preset `name`, from the favorites too. Returns its key.
    pub fn remove_preset(&mut self, name: &str) -> String {
        let key = key_of(name);
        self.presets.retain(|p| p.name != name);
        self.favorites.retain(|f| *f != key);
        self.save();
        key
    }

    /// The "Save as preset…" menu of the Effects panel: the name to save under, once chosen.
    pub fn name_menu(&mut self, ui: &mut egui::Ui, suggestion: &str) -> Option<String> {
        self.load();
        let presets = &self.presets;
        theme::name_menu(ui, &mut self.draft, &mut self.menu_frame, suggestion, |name| presets.iter().any(|p| p.name == name))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn favorites_and_presets_survive_the_file() {
        let mut a = Shelf::new("test.json");
        assert!(a.load() && !a.load() && !a.persist, "tests never touch the user's files");
        let chain = [PluginRef::new("rveg.gain", rveg_core::params::values([("gain", (-3.0).into())])), PluginRef::new("rveg.reverb", Default::default())];
        assert_eq!(a.add_preset(" My voice ", &chain), "user:My voice");
        a.add_preset("Other", &chain[..1]);
        a.favorite("rveg.reverb");
        a.favorite("user:My voice");
        a.set("preview", "sample");
        // The same name again: replaced, in its place.
        a.add_preset("My voice", &chain[1..]);
        let path = std::env::temp_dir().join(format!("rustyveg-shelf-{}.json", std::process::id()));
        a.write(&path).unwrap();
        let mut b = Shelf::new("test.json");
        b.read(&std::fs::read_to_string(&path).unwrap());
        std::fs::remove_file(&path).unwrap();
        assert_eq!(b.presets(), a.presets());
        assert_eq!(b.presets().iter().map(|p| p.name.as_str()).collect::<Vec<_>>(), ["My voice", "Other"]);
        assert_eq!((b.presets()[0].chain.len(), b.favorites()), (1, &["rveg.reverb".to_owned(), "user:My voice".to_owned()][..]));
        assert_eq!(b.setting("preview"), Some("sample"));
        // Deleted: from the favorites too.
        b.remove_preset("My voice");
        assert_eq!((b.presets().len(), b.favorites()), (1, &["rveg.reverb".to_owned()][..]));
        // A damaged file, or a preset that is not one: what can be read.
        b.read("not json");
        assert_eq!(b.presets().len(), 1);
        b.read(r#"{"favorites": [3, "x"], "presets": [{"name": "no effects"}, {"name": "ok", "effects": []}]}"#);
        assert_eq!((b.favorites(), b.presets().len()), (&["x".to_owned()][..], 1));
    }
}
