//! The plug-ins of the computer: where they are, and what each one is.
//!
//! A library is asked once, in a program of its own, and what it says is kept until its file changes: the
//! editor opens as fast with a hundred of them. One that falls is remembered too, with its reason.

use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, UNIX_EPOCH};

use rveg_core::tr;
use serde::{Deserialize, Serialize};

use crate::client::{Program, Trouble};
use crate::serve::lock;
use crate::wire::{Answer, Ask, Card, Format};

/// The way the catalogue is written: of another one, only the folders are read. 2: the windows.
const VERSION: u32 = 2;

/// What is known of the libraries of the computer.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Known {
    version: u32,
    /// Where the user has some besides the usual places.
    #[serde(default)]
    pub folders: Vec<PathBuf>,
    #[serde(deserialize_with = "if_known")]
    pub libraries: Vec<Library>,
}

/// Those that another version wrote are asked again.
fn if_known<'de, D: serde::Deserializer<'de>>(from: D) -> Result<Vec<Library>, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Read {
        Known(Vec<Library>),
        Other(serde::de::IgnoredAny),
    }
    Ok(match Read::deserialize(from)? {
        Read::Known(all) => all,
        Read::Other(_) => Vec::new(),
    })
}

/// A file with plug-ins in it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Library {
    pub path: PathBuf,
    /// Its size and its date: with others, it is another file.
    stamp: (u64, u64),
    /// Its effects.
    pub cards: Vec<Card>,
    /// What went wrong: the plug-in (`None`: the whole library), and why.
    pub troubles: Vec<(Option<String>, String)>,
}

impl Known {
    pub fn read(file: &Path) -> Known {
        let read = std::fs::read(file).ok().and_then(|b| serde_json::from_slice::<Known>(&b).ok());
        let mut known = read.unwrap_or_default();
        if known.version != VERSION {
            known.libraries.clear();
        }
        known
    }

    /// Where to look: the usual places, and those of the user.
    pub fn places(&self) -> Vec<PathBuf> {
        usual_folders().into_iter().chain(self.folders.iter().cloned()).collect()
    }

    /// Written beside, then put in its place: it is never found half written.
    pub fn write(&self, file: &Path) -> std::io::Result<()> {
        if let Some(folder) = file.parent() {
            std::fs::create_dir_all(folder)?;
        }
        let beside = file.with_extension("new");
        std::fs::write(&beside, serde_json::to_vec(&Known { version: VERSION, ..self.clone() })?)?;
        std::fs::rename(&beside, file)
    }
}

/// Where the installers put them.
pub fn usual_folders() -> Vec<PathBuf> {
    let mut all = Vec::new();
    let var = |name: &str| std::env::var_os(name).map(PathBuf::from).filter(|p| p.is_absolute());
    for name in ["CLAP", "VST3"] {
        all.extend(var("CommonProgramFiles").map(|p| p.join(name)));
        all.extend(var("LOCALAPPDATA").map(|p| p.join("Programs").join("Common").join(name)));
    }
    all.extend(std::env::var_os("CLAP_PATH").iter().flat_map(std::env::split_paths).filter(|p| p.is_absolute()));
    all
}

pub fn format_of(path: &Path) -> Option<Format> {
    let is = |e: &str| path.extension().is_some_and(|x| x.eq_ignore_ascii_case(e));
    if is("clap") { Some(Format::Clap) } else { is("vst3").then_some(Format::Vst3) }
}

/// The library inside a VST 3 folder, for this computer.
fn inside(bundle: &Path) -> Option<PathBuf> {
    let machine = if cfg!(target_arch = "aarch64") { "arm64-win" } else { "x86_64-win" };
    let file = bundle.join("Contents").join(machine).join(bundle.file_name()?);
    file.is_file().then_some(file)
}

/// The libraries in these folders and those within, each one once.
pub fn find(folders: &[PathBuf]) -> Vec<PathBuf> {
    fn look(folder: &Path, depth: usize, all: &mut Vec<PathBuf>) {
        let mut entries: Vec<PathBuf> = std::fs::read_dir(folder).into_iter().flatten().flatten().map(|e| e.path()).collect();
        entries.sort();
        for path in entries {
            match (format_of(&path), path.is_dir()) {
                (Some(_), false) => all.push(path),
                (Some(Format::Vst3), true) if path.join("Contents").is_dir() => all.extend(inside(&path)),
                (_, true) if depth > 0 => look(&path, depth - 1, all),
                _ => {}
            }
        }
    }
    let mut all = Vec::new();
    folders.iter().for_each(|f| look(f, 6, &mut all));
    let mut seen = std::collections::HashSet::new();
    all.retain(|p| seen.insert(p.to_string_lossy().to_lowercase()));
    all
}

fn stamp(path: &Path) -> (u64, u64) {
    let Ok(m) = std::fs::metadata(path) else { return (0, 0) };
    let date = m.modified().ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map_or(0, |d| d.as_secs());
    (m.len(), date)
}

/// Where a search is.
#[derive(Default)]
pub struct Progress {
    pub done: AtomicUsize,
    pub all: AtomicUsize,
    /// The one being asked, among others.
    pub now: Mutex<String>,
    pub stop: AtomicBool,
}

/// Asks the libraries of these folders what they are; what was known of a file that did not change is kept.
/// `again`: those that had trouble are asked once more.
pub fn search(folders: &[PathBuf], known: &Known, again: bool, progress: &Progress) -> Known {
    let found = find(folders);
    progress.all.store(found.len(), Ordering::Relaxed);
    let next = AtomicUsize::new(0);
    let results: Vec<Mutex<Option<Library>>> = found.iter().map(|_| Mutex::new(None)).collect();
    let work = || {
        while let Some((i, path)) = Some(next.fetch_add(1, Ordering::Relaxed)).and_then(|i| found.get(i).map(|p| (i, p))) {
            if progress.stop.load(Ordering::Relaxed) {
                break;
            }
            let stamp = stamp(path);
            let old = known.libraries.iter().find(|l| l.path == *path && l.stamp == stamp && !(again && !l.troubles.is_empty()));
            let library = old.cloned().unwrap_or_else(|| {
                *lock(&progress.now) = path.file_stem().unwrap_or_default().to_string_lossy().into_owned();
                let (cards, troubles) = ask(path, &progress.stop);
                Library { path: path.clone(), stamp, cards, troubles }
            });
            *lock(&results[i]) = Some(library);
            progress.done.fetch_add(1, Ordering::Relaxed);
        }
    };
    // Some of them take seconds, and they mostly wait.
    std::thread::scope(|s| (0..4).for_each(|_| drop(s.spawn(work))));
    // Stopped, it still knows what it knew of the others.
    let kept = |i: usize| known.libraries.iter().find(|l| l.path == found[i]).cloned();
    let libraries = results.into_iter().enumerate().filter_map(|(i, r)| r.into_inner().unwrap_or_else(|e| e.into_inner()).or_else(|| kept(i))).collect();
    Known { version: VERSION, folders: known.folders.clone(), libraries }
}

type Troubles = Vec<(Option<String>, String)>;

/// Whether it works on a sound, by the words it presents itself with.
fn is_effect(card: &Card) -> bool {
    let says = |w: &str| card.kinds.iter().any(|k| k.eq_ignore_ascii_case(w));
    says("audio-effect") || says("Fx") || !(says("instrument") || says("note-effect") || says("note-detector"))
}

/// Everything a library has to say: its effects, and what went wrong.
fn ask(path: &Path, stop: &AtomicBool) -> (Vec<Card>, Troubles) {
    const LOAD: Duration = Duration::from_secs(60);
    const ANSWER: Duration = Duration::from_secs(30);
    let (mut cards, mut troubles): (Vec<Card>, Troubles) = Default::default();
    let start = || {
        let program = Program::start(path, LOAD)?;
        match program.ask(&Ask::List, ANSWER)? {
            Answer::Listed(all) => Ok((program, all)),
            _ => Err(Trouble::Fallen(tr!("an unexpected answer").into())),
        }
    };
    let (mut program, list) = match start() {
        Ok((p, all)) => (Some(p), all),
        Err(why) => return (cards, vec![(None, why.to_string())]),
    };
    for card in list.into_iter().filter(is_effect) {
        if stop.load(Ordering::Relaxed) {
            break;
        }
        // One fell: the others are asked in another program.
        if program.is_none() {
            program = start().ok().map(|s| s.0);
        }
        let Some(p) = &program else { break };
        match p.ask(&Ask::Describe { key: card.key.clone() }, ANSWER) {
            Ok(Answer::Described(whole)) => cards.push(Card { settings: whole.settings, window: whole.window, ..card }),
            Ok(_) => {}
            Err(why) => {
                if matches!(why, Trouble::Fallen(_)) {
                    program = None;
                }
                troubles.push((Some(card.name), why.to_string()));
            }
        }
    }
    (cards, troubles)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_catalogue_of_another_version_keeps_the_folders() {
        let at = std::env::temp_dir().join(format!("rustyveg-catalogue-{}", std::process::id()));
        let folder = PathBuf::from("mine");
        // Cards that say nothing of the windows, and ones that are not even cards.
        for libraries in [r#"[{"path":"a.clap","size":1,"date":2,"cards":[{"key":"a","name":"A"}],"trouble":null}]"#, r#"{"later":true}"#] {
            for version in [1, VERSION + 1] {
                std::fs::write(&at, format!(r#"{{"version":{version},"folders":["mine"],"libraries":{libraries}}}"#)).unwrap();
                let known = Known::read(&at);
                assert!(known.libraries.is_empty() && known.folders == [folder.clone()], "{version}: {known:?}");
            }
        }
        std::fs::write(&at, serde_json::to_vec(&Known { version: VERSION, folders: vec![folder.clone()], libraries: Vec::new() }).unwrap()).unwrap();
        assert_eq!(Known::read(&at), Known { version: VERSION, folders: vec![folder], libraries: Vec::new() });
        std::fs::write(&at, "nothing").unwrap();
        assert_eq!(Known::read(&at), Known::default());
        let _ = std::fs::remove_file(&at);
    }
}
