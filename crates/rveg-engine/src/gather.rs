//! A project and everything it needs, copied in one folder: to keep it, or to go on with it on another
//! computer. Its videos, sounds and pictures, its LUTs and the fonts of its titles; the copy names
//! them from its own folder, which can then be moved anywhere. The project itself does not change.
//!
//! [`look`] finds the files, [`Found::plan`] says what a choice would copy and what it would weigh,
//! [`gather`] does it. A long recording can give only the parts that are shown: they stay at the same
//! times in their copy ([`rveg_media::copies`]), so nothing else of the project has to change.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use rveg_core::i18n::{n_, tr};
use rveg_core::{ParamKind, Time, tr};
use rveg_media::Series;
use rveg_media::copies::{self, Failed};
use rveg_video::font;

use crate::document::{self, View};
use crate::model::{AudioEvent, Id, MediaSource, Project};
use crate::registry::Registry;
use crate::render_video::source_span;
use crate::runtime::Runtime;
use crate::template::{clean, grades};
use crate::{takes, timelines};

/// Said when the user stopped it.
pub const STOPPED: &str = n_("stopped: nothing was kept");

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Kind {
    Video,
    Sound,
    Picture,
    Lut,
    Font,
}

impl Kind {
    pub const ALL: [Kind; 5] = [Kind::Video, Kind::Sound, Kind::Picture, Kind::Lut, Kind::Font];

    /// Its folder in that of the project.
    fn folder(self) -> &'static str {
        match self {
            Kind::Video | Kind::Sound | Kind::Picture => "Media",
            Kind::Lut => "LUTs",
            Kind::Font => font::FOLDER,
        }
    }
}

/// A file the project needs.
#[derive(Clone, Debug, PartialEq)]
pub struct Source {
    pub path: PathBuf,
    pub kind: Kind,
    pub bytes: u64,
    /// It is the first of numbered pictures, that go with it.
    pub series: Option<Series>,
    /// The media that are this file.
    media: Vec<Id>,
    /// What the timelines show of it, and its pieces kept aside, in its own time.
    shown: Vec<(Time, Time)>,
    /// A timeline shows it, or plays it.
    used: bool,
    duration: Option<Time>,
}

/// Something the project needs that is not on this computer.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Missing {
    /// A media, by its name, and whether a timeline uses it.
    Media(String, bool),
    Lut(String),
    /// A font, by the name of its family.
    Font(String),
}

/// What a project needs.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Found {
    pub sources: Vec<Source>,
    pub missing: Vec<Missing>,
}

/// What to copy.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Wish {
    /// The media that no timeline uses, too.
    pub unused: bool,
    /// Of the long videos, only what is shown, and this much around it.
    pub around: Option<Time>,
}

impl Default for Wish {
    fn default() -> Wish {
        Wish { unused: true, around: None }
    }
}

/// A file to copy.
#[derive(Clone, Debug, PartialEq)]
pub struct Item<'a> {
    pub source: &'a Source,
    /// The parts of it to keep; `None`: all of it.
    pub parts: Option<Vec<(Time, Time)>>,
    /// What the copy will weigh, about.
    pub bytes: u64,
}

/// A smaller file is copied whole: there is nothing to gain.
const SMALL: u64 = 20 << 20;
/// So is one of which most is shown.
const MOST: f64 = 0.7;

impl Found {
    /// What `wish` copies.
    pub fn plan(&self, wish: &Wish) -> Vec<Item<'_>> {
        let wanted = self.sources.iter().filter(|s| wish.unused || s.used);
        wanted.map(|source| {
            let parts = wish.around.and_then(|around| source.parts(around));
            let share = parts.as_ref().zip(source.duration).map_or(1.0, |(parts, d)| length(parts).seconds() / d.seconds().max(1e-3));
            Item { source, parts, bytes: (source.bytes as f64 * share) as u64 }
        }).collect()
    }

    /// The media left out of `wish`.
    pub fn unused(&self) -> usize {
        self.sources.iter().filter(|s| !s.used).map(|s| s.media.len()).sum()
    }

    /// What is missing in what `wish` copies.
    pub fn missing_of(&self, wish: &Wish) -> impl Iterator<Item = &Missing> {
        self.missing.iter().filter(move |m| wish.unused || !matches!(m, Missing::Media(_, false)))
    }
}

fn length(parts: &[(Time, Time)]) -> Time {
    parts.iter().fold(Time::ZERO, |all, (a, b)| all + (*b - *a))
}

impl Source {
    /// What to keep of a long video, with `around` on each side; `None`: all of it.
    fn parts(&self, around: Time) -> Option<Vec<(Time, Time)>> {
        // A video that nothing shows is there for later: whole.
        let duration = self.duration.filter(|_| self.kind == Kind::Video && self.series.is_none() && self.bytes >= SMALL && !self.shown.is_empty())?;
        let wide: Vec<(Time, Time)> = self.shown.iter().map(|(a, b)| (*a - around, *b + around)).collect();
        Some(copies::kept_parts(&wide, duration)).filter(|parts| length(parts) < duration.scale(MOST))
    }
}

/// Finds what `p` needs. It may take a moment: every file is looked at.
pub fn look(p: &Project, rt: &Runtime) -> Found {
    let mut found = Found::default();
    let shown = shown(p, rt);
    // The same file under several names is copied once.
    let mut known: HashMap<(PathBuf, &'static str, bool), usize> = HashMap::new();
    let mut add = |found: &mut Found, path: PathBuf, kind: Kind, series: Option<Series>| -> Option<usize> {
        let bytes = match &series {
            Some(series) => series.stamp().0,
            None => fs::metadata(&path).ok().filter(|m| m.is_file())?.len(),
        };
        let own = fs::canonicalize(&path).unwrap_or_else(|_| path.clone());
        Some(*known.entry((own, kind.folder(), series.is_some())).or_insert_with(|| {
            found.sources.push(Source { path, kind, bytes, series, media: Vec::new(), shown: Vec::new(), used: true, duration: None });
            found.sources.len() - 1
        }))
    };
    let used: HashSet<Id> = p.each_timeline().flat_map(|t| t.plays()).collect();
    for m in &p.media {
        let MediaSource::File { path } = &m.source else { continue };
        let kind = match rt.has_video(m.id) {
            true if rt.is_still(m.id) => Kind::Picture,
            true => Kind::Video,
            false => Kind::Sound,
        };
        let Some(n) = add(&mut found, rt.resolve(path), kind, m.series(rt)) else {
            found.missing.push(Missing::Media(m.name.clone(), used.contains(&m.id)));
            continue;
        };
        let s = &mut found.sources[n];
        s.used = used.contains(&m.id) || s.used && !s.media.is_empty();
        s.media.push(m.id);
        s.duration = s.duration.max(rt.duration(m.id));
        s.shown.extend(shown.get(&m.id).into_iter().flatten().copied().chain(m.parts.iter().map(|part| (part.start, part.end))));
        for a in &m.apart {
            let (path, used) = (rt.resolve(&a.path), used.contains(&m.id));
            let name = name_of(&path);
            match add(&mut found, path, Kind::Sound, None) {
                Some(n) => found.sources[n].used = used,
                None => found.missing.push(Missing::Media(name, used)),
            }
        }
    }
    let mut luts: Vec<String> = grades(&mut p.clone()).filter_map(|g| g.lut.as_ref().map(|l| l.path.clone())).collect();
    luts.sort();
    luts.dedup();
    for lut in luts {
        if add(&mut found, rt.resolve(Path::new(&lut)), Kind::Lut, None).is_none() {
            found.missing.push(Missing::Lut(name_of(Path::new(&lut))));
        }
    }
    for name in fonts(p, &rt.registry) {
        // That of the windows of Windows is everywhere, and so it is the one of every title at first.
        if name.eq_ignore_ascii_case("Segoe UI") {
            continue;
        }
        match font::family(&name) {
            Some(f) => {
                for face in &f.faces {
                    add(&mut found, face.path.clone(), Kind::Font, None);
                }
            }
            None => found.missing.push(Missing::Font(name)),
        }
    }
    found.missing.sort();
    found.missing.dedup();
    found
}

/// What the clips of every timeline show of each media, in its own time.
fn shown(p: &Project, rt: &Runtime) -> HashMap<Id, Vec<(Time, Time)>> {
    let rate = p.settings.frame_rate;
    let mut all: HashMap<Id, Vec<(Time, Time)>> = HashMap::new();
    for t in p.each_timeline() {
        for e in t.video.iter().flat_map(|t| &t.events) {
            let waiting = e.takes.iter().flat_map(|t| t.others()).map(|t| takes::as_played(e, t.id));
            for e in std::iter::once(e.clone()).chain(waiting) {
                let src = rt.shown(&e);
                if let Some((first, last)) = source_span(src.as_ref(), &e, rate) {
                    let own = src.frame_rate();
                    all.entry(e.media).or_default().push((own.time_of_frame(first), own.time_of_frame(last + 1)));
                }
            }
        }
        for e in t.audio.iter().flat_map(|t| &t.events) {
            let waiting = e.takes.iter().flat_map(|t| t.others()).map(|t| AudioEvent { media: t.media, take_offset: e.take_offset + t.later, ..e.clone() });
            for e in std::iter::once(e.clone()).chain(waiting) {
                all.entry(e.media).or_default().push(e.played());
            }
        }
    }
    all
}

/// The families of the fonts that the titles of `p` use, sorted.
fn fonts(p: &Project, registry: &Registry) -> Vec<String> {
    let mut all = BTreeMap::new();
    let project = serde_json::to_value(p).unwrap_or_default();
    let mut todo = vec![&project];
    while let Some(v) = todo.pop() {
        match v {
            serde_json::Value::Array(inside) => todo.extend(inside),
            serde_json::Value::Object(inside) => {
                // Whatever has a plug-in and settings, wherever it is.
                let info = inside.get("plugin").and_then(|id| registry.info(id.as_str()?));
                for spec in info.iter().flat_map(|i| i.params) {
                    if let ParamKind::Font { default } = spec.kind {
                        let name = inside.get("params").and_then(|p| p.get(spec.id)?.get("text")?.as_str()).unwrap_or(default);
                        all.entry(name.to_lowercase()).or_insert_with(|| name.to_owned());
                    }
                }
                todo.extend(inside.values());
            }
            _ => {}
        }
    }
    all.into_values().filter(|n| !n.is_empty()).collect()
}

fn name_of(path: &Path) -> String {
    path.file_name().map_or_else(|| path.to_string_lossy().into_owned(), |n| n.to_string_lossy().into_owned())
}

/// How far it is.
#[derive(Debug, Default)]
pub struct Progress {
    /// In bytes.
    pub done: AtomicU64,
    pub total: AtomicU64,
    /// The file being copied.
    pub file: Mutex<String>,
    pub stop: AtomicBool,
}

/// A project gathered.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Gathered {
    /// The copy of the project.
    pub project: PathBuf,
    pub files: usize,
    pub bytes: u64,
    /// The videos of which only some parts were copied.
    pub shortened: usize,
    /// Those that could not be shortened without changing anything: copied whole.
    pub whole: Vec<String>,
    /// The files that could not be copied, and why: the project still looks for them where they are.
    pub left: Vec<(String, String)>,
    /// The plug-ins of others that it needs, which are not copied.
    pub plugins: Vec<String>,
}

/// What was written, taken away if it does not get to its end.
struct Written {
    folders: Vec<PathBuf>,
    files: Vec<PathBuf>,
    kept: bool,
}

impl Drop for Written {
    fn drop(&mut self) {
        if !self.kept {
            self.files.iter().for_each(|f| drop(fs::remove_file(f)));
            // Only if nothing else is in them.
            self.folders.iter().rev().for_each(|f| drop(fs::remove_dir(f)));
        }
    }
}

/// Copies `p` and what it needs in `folder`, which is made for it: stopped or with a disk that is
/// full, nothing is left of it. The project takes the name of its folder.
pub fn gather(p: &Project, view: &View, rt: &Runtime, found: &Found, wish: &Wish, folder: &Path, progress: &Progress) -> Result<Gathered, String> {
    let failed = |e: std::io::Error| tr!("cannot write in {folder}: {error}", folder = folder.display(), error = e);
    fs::create_dir(folder).map_err(failed)?;
    let mut written = Written { folders: vec![folder.to_owned()], files: Vec::new(), kept: false };
    let items = found.plan(wish);
    let mut total: u64 = items.iter().map(|i| i.bytes).sum();
    progress.total.store(total, Ordering::Relaxed);
    let mut names: HashSet<String> = HashSet::new();
    // Where each file is from the folder of the project.
    let mut places: Places = HashMap::new();
    let mut report = Gathered::default();
    let mut before = 0u64;
    for item in &items {
        let source = item.source;
        let name = clean(&name_of(&source.path));
        *progress.file.lock().unwrap_or_else(|e| e.into_inner()) = name_of(&source.path);
        let inside = folder.join(source.kind.folder());
        if !written.folders.contains(&inside) {
            fs::create_dir(&inside).map_err(failed)?;
            written.folders.push(inside.clone());
        }
        let mut place = |name: &str| {
            let free = copies::free_name(name, |n| names.contains(&format!("{}/{n}", source.kind.folder()).to_lowercase()));
            names.insert(format!("{}/{free}", source.kind.folder()).to_lowercase());
            free
        };
        let step = |bytes: u64| {
            let progress = &progress;
            move |f: f32| {
                progress.done.store(before + (bytes as f64 * f64::from(f)) as u64, Ordering::Relaxed);
                !progress.stop.load(Ordering::Relaxed)
            }
        };
        let mut result = Err(Failed::Other(String::new()));
        let mut to = PathBuf::new();
        if item.parts.is_some() {
            to = inside.join(place(&with_ending(&name, "mkv")));
            result = shorten(source, wish.around.unwrap_or(Time::ZERO), &to, &mut step(item.bytes));
            if let Err(Failed::Other(_)) = result {
                // The room it takes, now.
                total += source.bytes.saturating_sub(item.bytes);
                progress.total.store(total, Ordering::Relaxed);
                report.whole.push(name_of(&source.path));
            } else if result.is_ok() {
                report.shortened += 1;
            }
        }
        // Numbered pictures keep their names, in a folder of their own.
        let mut of_series = Vec::new();
        if let Some(series) = &source.series {
            let own = place(&clean(Path::new(&series.name()).file_stem().map_or("pictures".into(), |s| s.to_string_lossy()).as_ref()));
            to = inside.join(&own).join(name_of(&source.path));
            result = copy_series(series, &inside.join(&own), &mut step(source.bytes)).map(|files| of_series = files);
            if result.is_ok() {
                written.folders.push(inside.join(&own));
                places.insert((&source.path, true), format!("{}/{own}/{}", source.kind.folder(), name_of(&source.path)));
            }
        } else if let Err(Failed::Other(_)) = result {
            to = inside.join(place(&name));
            result = copies::copy(&source.path, &to, &mut step(source.bytes));
        }
        match result {
            Ok(()) => {
                if source.series.is_none() {
                    places.insert((&source.path, false), format!("{}/{}", source.kind.folder(), name_of(&to)));
                    of_series.push(to);
                }
                let weight: u64 = of_series.iter().filter_map(|f| fs::metadata(f).ok()).map(|m| m.len()).sum();
                (report.files, report.bytes) = (report.files + of_series.len(), report.bytes + weight);
                written.files.append(&mut of_series);
            }
            Err(Failed::Stopped) => return Err(tr(STOPPED).into()),
            Err(Failed::Full) => return Err(tr!("the disk is full: nothing was kept").into()),
            Err(Failed::Other(why)) => report.left.push((name_of(&source.path), why)),
        }
        before = progress.done.load(Ordering::Relaxed);
    }
    let copy = moved_in(p, rt, found, wish, &places);
    let name = folder.file_name().map_or_else(|| "project".into(), |n| n.to_string_lossy().into_owned());
    let path = folder.join(format!("{name}.{}", document::EXTENSION));
    written.files.push(path.clone());
    document::save_with_view(&copy, view, &path)?;
    progress.done.store(total, Ordering::Relaxed);
    written.kept = true;
    // A folder made for files that could not be copied.
    written.folders.iter().rev().for_each(|f| drop(fs::remove_dir(f)));
    let plugins = crate::plugins::used(p).into_iter().map(|fx| crate::plugins::called(fx).to_owned()).collect();
    Ok(Gathered { project: path, plugins, ..report })
}

/// Where each file is from the folder of the project; and whether it is said for the numbered pictures it is
/// the first of, or for it alone.
type Places<'a> = HashMap<(&'a Path, bool), String>;

/// Copies numbered pictures in the folder `to`, which is made for them. Unless they are all copied, nothing
/// is left of it.
fn copy_series(series: &Series, to: &Path, tell: copies::Tell) -> Result<Vec<PathBuf>, Failed> {
    fs::create_dir(to)?;
    let mut written = Written { folders: vec![to.to_owned()], files: Vec::new(), kept: false };
    let total = series.stamp().0.max(1) as f32;
    let mut before = 0u64;
    for from in series.files() {
        let own = fs::metadata(&from)?.len();
        let copy = to.join(name_of(&from));
        copies::copy(&from, &copy, &mut |f| tell((before as f32 + own as f32 * f) / total))?;
        written.files.push(copy);
        before += own;
    }
    written.kept = true;
    Ok(std::mem::take(&mut written.files))
}

/// `film.mp4` → `film.mkv`.
fn with_ending(name: &str, ending: &str) -> String {
    let stem = Path::new(name).file_stem().map_or_else(|| name.into(), |s| s.to_string_lossy());
    format!("{stem}.{ending}")
}

fn shorten(source: &Source, around: Time, to: &Path, tell: copies::Tell) -> Result<(), Failed> {
    let info = rveg_media::probe(&source.path).map_err(Failed::Other)?;
    // By the length that the file says, to the last picture.
    let parts = Source { duration: info.duration, ..source.clone() }.parts(around).ok_or_else(|| Failed::Other(String::new()))?;
    copies::copy_parts(&source.path, &info, to, &parts, tell)
}

/// The project with its files at `places`, seen from its new folder. What was not copied is said
/// where it is on this computer.
fn moved_in(p: &Project, rt: &Runtime, found: &Found, wish: &Wish, places: &Places) -> Project {
    let mut copy = p.clone();
    if !wish.unused {
        let used: HashSet<Id> = p.each_timeline().flat_map(|t| t.plays()).collect();
        let gone: Vec<Id> = p.media.iter().filter(|m| matches!(m.source, MediaSource::File { .. }) && !used.contains(&m.id)).map(|m| m.id).collect();
        timelines::remove_media(&mut copy, &gone);
    }
    let of_media: HashMap<Id, &String> = found.sources.iter().flat_map(|s| s.media.iter().filter_map(|m| Some((*m, places.get(&(s.path.as_path(), s.series.is_some()))?)))).collect();
    // The place in `folder` of the file `there`.
    let place_of = |there: &Path, folder: &str| {
        let own = fs::canonicalize(there).ok();
        // Two ways to write the same file.
        let place = places.iter().find(|((from, all), place)| !all && place.starts_with(folder) && (*from == there || own.is_some() && fs::canonicalize(from).ok() == own));
        place.map(|(_, place)| place.clone())
    };
    for m in &mut copy.media {
        if let MediaSource::File { path } = &mut m.source {
            *path = of_media.get(&m.id).map_or_else(|| rt.resolve(path), PathBuf::from);
        }
        for a in &mut m.apart {
            let there = rt.resolve(&a.path);
            a.path = place_of(&there, Kind::Sound.folder()).map_or(there, PathBuf::from);
        }
    }
    for g in grades(&mut copy) {
        if let Some(lut) = &mut g.lut {
            let there = rt.resolve(Path::new(&lut.path));
            lut.path = place_of(&there, Kind::Lut.folder()).unwrap_or_else(|| there.to_string_lossy().into_owned());
        }
    }
    copy
}

/// `p`, saved until now in the folder `from`, goes in the folder `to`: the files it names from its
/// folder stay the same ones. `None`: in no folder yet.
pub(crate) fn rebase(p: &mut Project, from: &Path, to: Option<&Path>) {
    let moved = |path: &Path| -> Option<PathBuf> {
        let there = std::path::absolute(from.join(path)).ok().filter(|_| path.is_relative() && !path.as_os_str().is_empty())?;
        let to = to.and_then(|to| std::path::absolute(to).ok());
        Some(to.and_then(|to| there.strip_prefix(to).ok()).map(Path::to_owned).unwrap_or(there))
    };
    for path in p.media.iter_mut().flat_map(|m| m.files_mut()) {
        if let Some(new) = moved(path) {
            *path = new;
        }
    }
    let written = p.each_timeline().flat_map(|t| t.video).any(|t| t.grade.iter().chain(t.events.iter().filter_map(|e| e.grade.as_ref())).any(|g| g.lut.is_some())) || p.video_output_grade.is_some() || p.timelines.iter().any(|t| t.video_output_grade.is_some());
    // Timelines are shared by the states of the history: only those that have a LUT are written.
    if written {
        for lut in grades(p).filter_map(|g| g.lut.as_mut()) {
            if let Some(new) = moved(Path::new(&lut.path)) {
                lut.path = new.to_string_lossy().into_owned();
            }
        }
    }
}

/// How a project saved in the folder `base` writes the file `path`: from its folder if the file is in
/// it and that is how it writes the others (it was gathered), otherwise where it is.
pub fn as_written(p: &Project, base: Option<&Path>, path: PathBuf) -> PathBuf {
    let gathered = p.media.iter().any(|m| matches!(&m.source, MediaSource::File { path } if path.is_relative() && !path.as_os_str().is_empty()));
    match base.filter(|_| gathered).and_then(|b| path.strip_prefix(b).ok()) {
        Some(inside) => inside.to_owned(),
        None => path,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::archive::tests::folder;
    use crate::model::{Take, Takes, VideoEvent};
    use crate::{Document, Quality};
    use rveg_core::{Curve, Envelope, Keyframe, PluginRef};
    use rveg_video::color::{Grade, LutRef};

    fn s(t: f64) -> Time {
        Time::from_seconds(t)
    }

    fn look_of(path: &Path) -> Grade {
        Grade { lut: Some(LutRef { path: path.to_string_lossy().into_owned(), intensity: Envelope::constant(1.0), stage: Default::default() }), ..Default::default() }
    }

    fn text_of(p: &Path) -> String {
        fs::read_to_string(p).unwrap()
    }

    /// Everything in a folder, from it.
    fn inside(dir: &Path) -> Vec<String> {
        let mut all = Vec::new();
        let mut todo = vec![dir.to_owned()];
        while let Some(d) = todo.pop() {
            for e in fs::read_dir(d).unwrap().flatten() {
                match e.path() {
                    p if p.is_dir() => todo.push(p),
                    p => all.push(p.strip_prefix(dir).unwrap().to_string_lossy().replace('\\', "/")),
                }
            }
        }
        all.sort();
        all
    }

    /// Four media in two folders, two of them of the same name, one that nothing uses and one that is
    /// not there; a LUT; two titles.
    fn project(dir: &Path) -> (Project, [Id; 5]) {
        for (file, text) in [("a/shot.mp4", "first"), ("b/shot.mp4", "second"), ("a/Été 1.wav", "voice"), ("b/spare.png", "spare"), ("look.cube", "LUT_3D_SIZE 2")] {
            let path = dir.join(file);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        }
        let mut p = Project::default();
        let file = |f: &str| MediaSource::File { path: dir.join(f) };
        let ids = [("One", "a/shot.mp4"), ("Two", "b/shot.mp4"), ("Voice", "a/Été 1.wav"), ("Spare", "b/spare.png"), ("Lost", "gone.mp4")].map(|(name, f)| p.add_media(name, file(f)));
        let track = p.new_id();
        let mut track = crate::model::VideoTrack::new(track, "V");
        for (n, media) in [ids[0], ids[1], ids[4]].into_iter().enumerate() {
            let mut e = VideoEvent::new(p.new_id(), media, s(n as f64), s(1.0));
            e.grade = (n == 0).then(|| look_of(&dir.join("look.cube")));
            for font in ["Arial", "No such font"] {
                e.fx.push(PluginRef::new(crate::subtitles::TITLE, [("font".to_owned(), font.into())].into()));
            }
            track.add(e);
        }
        p.video_tracks.push(track);
        let id = p.new_id();
        p.add_audio_track("A").add(AudioEvent::new(id, ids[2], Time::ZERO, s(1.0)));
        (p, ids)
    }

    #[test]
    fn a_project_and_its_files_go_in_one_folder() {
        let dir = folder("gather");
        let (p, ids) = project(&dir);
        let rt = Runtime::for_project(&p);
        let found = look(&p, &rt);
        let missing = |m: &Missing| found.missing.contains(m);
        assert!(missing(&Missing::Media("Lost".into(), true)) && missing(&Missing::Font("No such font".into())), "{:?}", found.missing);
        assert_eq!(found.unused(), 1);
        let arial = font::family("Arial").map_or(0, |f| f.faces.iter().map(|f| &f.path).collect::<HashSet<_>>().len());
        let (all, used) = (Wish::default(), Wish { unused: false, around: Some(s(1.0)) });
        assert_eq!((found.plan(&all).len(), found.plan(&used).len()), (5 + arial, 4 + arial));

        let progress = Progress::default();
        let to = dir.join("My project");
        let made = gather(&p, &View::default(), &rt, &found, &all, &to, &progress).unwrap();
        assert_eq!((made.project.clone(), made.files, made.left.len(), made.shortened), (to.join("My project.rveg"), 5 + arial, 0, 0));
        assert_eq!(made.bytes, found.plan(&all).iter().map(|i| i.bytes).sum::<u64>());
        assert_eq!(progress.done.load(Ordering::Relaxed), progress.total.load(Ordering::Relaxed));
        let files: Vec<String> = inside(&to).into_iter().filter(|f| !f.starts_with("Fonts/")).collect();
        assert_eq!(files, ["LUTs/look.cube", "Media/shot (2).mp4", "Media/shot.mp4", "Media/spare.png", "Media/Été 1.wav", "My project.rveg"]);

        // Moved elsewhere, without the files it comes from: it finds its own.
        let away = dir.join("elsewhere");
        fs::rename(&to, &away).unwrap();
        for d in ["a", "b", "look.cube"] {
            fs::rename(dir.join(d), dir.join(format!("was {d}"))).unwrap();
        }
        let mut d = Document::open(&away.join("My project.rveg")).unwrap();
        assert!(d.damage.is_none() && d.history.is_empty());
        let mut rt = Runtime::new(Default::default());
        rt.settle_in(Some(away.clone()));
        let read = |d: &Document, rt: &Runtime, id: Id| match &d.project.media_item(id).unwrap().source {
            MediaSource::File { path } => fs::read_to_string(rt.resolve(path)).ok(),
            _ => None,
        };
        let texts: Vec<Option<String>> = ids.iter().map(|id| read(&d, &rt, *id)).collect();
        assert_eq!(texts.iter().map(|t| t.as_deref()).collect::<Vec<_>>(), [Some("first"), Some("second"), Some("voice"), Some("spare"), None]);
        let lut = |d: &Document| d.project.video_tracks[0].events[0].grade.as_ref().unwrap().lut.as_ref().unwrap().path.clone();
        assert_eq!(text_of(&rt.resolve(Path::new(&lut(&d)))), "LUT_3D_SIZE 2");
        // It is the same project, but for where its files are.
        let mut same = d.project.clone();
        same.media.clone_from(&p.media);
        same.video_tracks[0].events[0].grade.clone_from(&p.video_tracks[0].events[0].grade);
        assert_eq!(same, p);

        // A file put in its folder is written as the others are.
        assert_eq!(as_written(&d.project, Some(&away), away.join("Media/new.mp4")), Path::new("Media/new.mp4"));
        assert_eq!(as_written(&d.project, Some(&away), dir.join("new.mp4")), dir.join("new.mp4"));
        assert_eq!(as_written(&p, Some(&away), away.join("Media/new.mp4")), away.join("Media/new.mp4"));

        // Saved elsewhere, it still finds them, and so does what Ctrl+Z gives back.
        d.edit("Shorter", |p| p.video_tracks[0].events[0].length = s(0.5));
        let other = dir.join("other");
        fs::create_dir_all(&other).unwrap();
        d.save_as(&other.join("copy.rveg")).unwrap();
        assert!(!d.is_live() && !d.is_dirty());
        rt.settle_in(Some(other.clone()));
        d.undo();
        for d in [&d, &Document::open(&other.join("copy.rveg")).unwrap()] {
            assert_eq!((read(d, &rt, ids[1]).as_deref(), text_of(&rt.resolve(Path::new(&lut(d)))).as_str()), (Some("second"), "LUT_3D_SIZE 2"));
        }
        // A folder that is not there: nothing has changed.
        d.save_as(&away.join("again.rveg")).unwrap();
        let before = d.project.clone();
        assert!(d.save_as(&dir.join("nowhere/x.rveg")).is_err());
        assert_eq!(d.project, before);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn without_the_media_that_nothing_uses() {
        let dir = folder("gather-used");
        let (p, ids) = project(&dir);
        let rt = Runtime::for_project(&p);
        let found = look(&p, &rt);
        let to = dir.join("used");
        let made = gather(&p, &View::default(), &rt, &found, &Wish { unused: false, around: None }, &to, &Progress::default()).unwrap();
        let q = document::load(&made.project).unwrap();
        assert_eq!(q.media.iter().map(|m| m.id).collect::<Vec<_>>(), [ids[0], ids[1], ids[2], ids[4]]);
        assert!(!to.join("Media/spare.png").exists());
        // The one that is not there is still looked for where it was.
        assert_eq!(q.media[3].source, p.media[4].source);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn nothing_is_left_of_a_gathering_that_was_stopped() {
        let dir = folder("gather-stop");
        let (p, _) = project(&dir);
        let rt = Runtime::for_project(&p);
        let found = look(&p, &rt);
        let (to, progress) = (dir.join("half"), Progress::default());
        progress.stop.store(true, Ordering::Relaxed);
        let run = |to: &Path, progress: &Progress| gather(&p, &View::default(), &rt, &found, &Wish::default(), to, progress);
        assert_eq!(run(&to, &progress), Err(tr(STOPPED).to_owned()));
        assert!(!to.exists());
        // Never in a folder that is there: what it holds is not ours.
        fs::create_dir_all(&to).unwrap();
        fs::write(to.join("mine.txt"), "mine").unwrap();
        assert!(run(&to, &Progress::default()).is_err());
        assert_eq!(inside(&to), ["mine.txt"]);
        // A file that goes away meanwhile does not stop the others.
        fs::remove_file(dir.join("a/shot.mp4")).unwrap();
        let made = run(&dir.join("rest"), &Progress::default()).unwrap();
        assert_eq!(made.left.iter().map(|l| l.0.as_str()).collect::<Vec<_>>(), ["shot.mp4"]);
        assert!(dir.join("rest/Media/Été 1.wav").exists());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_long_recording_gives_only_what_is_shown() {
        let Some(tools) = rveg_media::tools() else { return };
        let dir = folder("gather-parts");
        let film = dir.join("long.mp4");
        let made = rveg_media::command(&tools.ffmpeg)
            .args(["-v", "error", "-y", "-f", "lavfi", "-i", "testsrc2=s=320x180:r=30:d=240", "-f", "lavfi", "-i", "aevalsrc=0.3*sin(2*PI*(200+t*7)*t):s=48000:d=240"])
            .args(["-c:v", "libx264", "-preset", "ultrafast", "-g", "60", "-pix_fmt", "yuv420p", "-c:a", "aac"])
            .arg(&film)
            .status();
        assert!(made.is_ok_and(|s| s.success()));
        let mut p = Project::default();
        (p.settings.width, p.settings.height) = (320, 180);
        let media = p.add_media("long.mp4", MediaSource::File { path: film });
        let mut track = crate::model::VideoTrack::new(p.new_id(), "V");
        // One slowed down then faster, one backwards, one with another take, that waits.
        let mut one = VideoEvent::new(p.new_id(), media, s(0.0), s(2.0));
        one.take_offset = s(40.0);
        one.velocity = Some(Envelope::from_keys([Keyframe::at(0.0, 0.3, Curve::Smooth), Keyframe::at(2.0, 4.0, Curve::Smooth)]));
        let mut two = VideoEvent::new(p.new_id(), media, s(2.0), s(1.0));
        two.take_offset = s(100.0);
        two.velocity = Some(Envelope::constant(-1.0));
        let mut three = VideoEvent::new(p.new_id(), media, s(3.0), s(1.0));
        three.take_offset = s(42.0);
        let (a, b) = (p.new_id(), p.new_id());
        three.takes = Some(Takes { playing: a, all: vec![Take::new(a, media), Take { later: s(130.0), ..Take::new(b, media) }] });
        for e in [one, two, three.clone()] {
            track.add(e);
        }
        p.video_tracks.push(track);
        let id = p.new_id();
        let mut sound = AudioEvent::new(id, media, Time::ZERO, s(3.0));
        sound.take_offset = s(150.0);
        p.add_audio_track("A").add(sound);
        let rt = Runtime::for_project(&p);
        let mut found = look(&p, &rt);
        // Large enough to be worth it, for the test.
        found.sources[0].bytes = SMALL;
        let wish = Wish { unused: true, around: Some(s(1.0)) };
        let parts = found.plan(&wish)[0].parts.clone().unwrap();
        let shows = |t: f64| parts.iter().any(|(a, b)| *a <= s(t) && s(t) <= *b);
        assert!([0.5, 40.0, 43.0, 99.2, 100.0, 150.0, 153.0, 172.0, 173.0, 239.5].into_iter().all(shows), "{parts:?}");
        assert!(![20.0, 70.0, 125.0, 210.0].into_iter().any(shows), "{parts:?}");
        assert!(found.plan(&wish)[0].bytes < SMALL / 2);
        // Almost all of it: whole.
        assert_eq!(found.plan(&Wish { around: Some(s(60.0)), ..wish })[0].parts, None);

        let to = dir.join("short");
        let made = gather(&p, &View::default(), &rt, &found, &wish, &to, &Progress::default()).unwrap();
        assert_eq!((made.shortened, made.whole.len(), made.left.len()), (1, 0, 0));
        assert_eq!(inside(&to), ["Media/long.mkv", "short.rveg"]);
        assert!(made.bytes < fs::metadata(dir.join("long.mp4")).unwrap().len() / 2);
        let q = document::load(&made.project).unwrap();
        let mut there = Runtime::new(Default::default());
        there.settle_in(Some(to));
        there.sync(&q);
        assert_eq!(there.duration(media).map(|d| (d.seconds() * 10.0).round()), Some(2400.0));
        // The same pictures, and those of the take that waits.
        let take = |p: &Project, rt: &Runtime| {
            let mut p = p.clone();
            assert!(takes::play(&mut p, rt, three.id, b).changed);
            p
        };
        for (p, q) in [(p.clone(), q.clone()), (take(&p, &rt), take(&q, &there))] {
            for f in [0, 25, 59, 60, 75, 89, 90, 105, 119] {
                let [a, b] = [(&p, &rt), (&q, &there)].map(|(p, rt)| crate::render_frame(p, rt, f, Quality::FULL));
                assert!(a == b, "frame {f}");
            }
        }
        // The same sound.
        let [a, b] = [(&p, &rt), (&q, &there)].map(|(p, rt)| crate::render_audio(p, rt, Time::ZERO, s(3.0)));
        let far = |shift: usize| a.channel(0).iter().skip(9600).take(48_000).zip(b.channel(0).iter().skip(9600 - 100 + shift)).map(|(a, b)| (a - b).abs()).sum::<f32>() / 48_000.0;
        assert!((0..200).map(far).fold(f32::MAX, f32::min) < 0.02);
        // Its files are closed.
        drop((rt, there));
        fs::remove_dir_all(dir).unwrap();
    }
}
