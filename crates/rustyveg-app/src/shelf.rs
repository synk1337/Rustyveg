//! What the user adds to a library of effects, video or audio: favorites, and presets saved from
//! the Effects panel. Kept in a file of `%APPDATA%\Rustyveg` (not in capture mode nor in tests:
//! automated checks always start from the same library, and never touch the user's files).

use eframe::egui;
use rveg_core::PluginRef;
use serde_json::{Map, Value, json};

use crate::{theme, user_file};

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
        Shelf { file, loaded: false, favorites: Vec::new(), presets: Vec::new(), rest: Map::new(), draft: String::new(), menu_frame: 0 }
    }

    /// Reads the file, the first time. `true`: it was that time.
    pub fn load(&mut self) -> bool {
        if std::mem::replace(&mut self.loaded, true) {
            return false;
        }
        if let Some(text) = user_file::read(self.file) {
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
        self.presets = presets_in(&list("presets"));
        // The pictures that its flares lay.
        bring_pictures(&mut all);
        self.rest = all;
    }

    fn text(&self) -> String {
        let mut all = self.rest.clone();
        all.insert("favorites".into(), json!(self.favorites));
        all.insert("presets".into(), list_of(&self.presets));
        with_pictures(all)
    }

    fn save(&self) {
        user_file::save(self.file, &self.text());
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
        let mut chain = chain.to_vec();
        for r in &mut chain {
            // The object it goes with is of this project.
            r.attach.clear();
            r.mask.iter_mut().for_each(|w| w.attach = None);
        }
        let preset = UserPreset { name: name.trim().to_owned(), chain };
        let key = preset.key();
        match self.presets.iter_mut().find(|p| p.name == preset.name) {
            Some(p) => *p = preset,
            None => self.presets.push(preset),
        }
        self.save();
        key
    }

    /// The name under which `preset`, from a shared file, can join the others: its own, or another one
    /// if it is taken by something else. `None`: it is already there.
    pub fn free_name(&self, preset: &UserPreset, same: impl Fn(&[PluginRef], &[PluginRef]) -> bool) -> Option<String> {
        let base = preset.name.trim();
        for n in 1.. {
            let name = if n == 1 { base.to_owned() } else { format!("{base} {n}") };
            match self.presets.iter().find(|p| p.name == name) {
                None => return Some(name),
                Some(p) if same(&p.chain, &preset.chain) => return None,
                Some(_) => {}
            }
        }
        None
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

/// Presets as a file holds them.
pub fn list_of(presets: &[UserPreset]) -> Value {
    presets.iter().map(|p| json!({ "name": p.name, "effects": p.chain })).collect()
}

/// The presets of a list of a file; what is not one is left out.
pub fn presets_in(list: &[Value]) -> Vec<UserPreset> {
    list.iter().filter_map(|v| Some(UserPreset { name: v["name"].as_str()?.to_owned(), chain: serde_json::from_value(v["effects"].clone()).ok()? })).collect()
}

/// Keeps the pictures that a file brings ([`with_pictures`]).
pub fn bring_pictures(all: &mut Map<String, Value>) {
    if let Some(held) = all.remove("pictures").and_then(|v| serde_json::from_value(v).ok()) {
        rveg_core::pictures::bring(&held);
    }
}

/// The text of a file, with the pictures that it names.
pub fn with_pictures(mut all: Map<String, Value>) -> String {
    let text = serde_json::to_string_pretty(&all).unwrap_or_default();
    let held = rveg_core::pictures::used(&text);
    if held.is_empty() {
        return text;
    }
    all.insert("pictures".into(), json!(held));
    serde_json::to_string_pretty(&all).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn favorites_and_presets_survive_the_file() {
        let mut a = Shelf::new("test.json");
        assert!(a.load() && !a.load());
        let chain = [PluginRef::new("rveg.gain", rveg_core::params::values([("gain", (-3.0).into())])), PluginRef::new("rveg.reverb", Default::default())];
        assert_eq!(a.add_preset(" My voice ", &chain), "user:My voice");
        a.add_preset("Other", &chain[..1]);
        a.favorite("rveg.reverb");
        a.favorite("user:My voice");
        a.set("preview", "sample");
        // The same name again: replaced, in its place.
        a.add_preset("My voice", &chain[1..]);
        let mut b = Shelf::new("test.json");
        b.read(&a.text());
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
