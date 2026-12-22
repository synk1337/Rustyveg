//! Sound effects library: the sounds of [`rveg_audio::sounds`] by category, and the user's own
//! folders of sounds, with a search field and favorites.
//!
//! Clicking a sound listens to it, double-clicking places it at the cursor, dragging it drops it
//! on the timeline. It lands by the moment it strikes (drawn on its waveform): the crack of a
//! whip, the middle of a whoosh, the end of a riser fall on the cut aimed at, without counting
//! frames. Nothing places itself: a sound is only where the user put it.
//!
//! Favorites, folders and the option are kept in `%APPDATA%\Rustyveg\sounds.json` (not in capture
//! mode). Folders are read and waveforms computed in the background.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex};

use eframe::egui::{self, Align2, Color32, CornerRadius, FontId, Rect, RichText, Sense, Stroke, StrokeKind, pos2, vec2};
use rveg_audio::{AudioBuffer, AudioSource};
use rveg_core::i18n::{self, n_, tr};
use rveg_core::params::ParamKind;
use rveg_core::{Envelope, ParamValue, ParamValues, Params, Time, tr, trn};
use rveg_engine::sounds::{self, Shape};
use rveg_engine::{AudioEvent, Id, MediaSource, Project, ProjectSettings, Registry, Runtime, edit};

use crate::app::{Payload, State};
use crate::audio_library::Audition;

/// The moment a sound strikes: on its waveform, on the clips, on the timeline while dropping.
pub const STRIKE: Color32 = Color32::from_rgb(255, 122, 92);
const HOT: Color32 = Color32::from_rgb(255, 196, 90);
const ROW_H: f32 = 26.0;
/// Number of bars of a small waveform.
const BARS: usize = 64;
/// Bigger files (bytes) are not read just to be drawn: compressed ones, then WAV.
const MOST: (u64, u64) = (4 << 20, 48 << 20);
/// How far folders are searched: files, and folders within folders.
const MOST_FILES: usize = 20_000;
const DEEPEST: usize = 12;

/// A sound picked in the library: what is dragged onto the timeline.
#[derive(Clone, Debug)]
pub struct Pick {
    pub name: String,
    pub source: MediaSource,
    /// Once it has been read.
    pub shape: Option<Shape>,
}

/// What the panel shows.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
enum Filter {
    #[default]
    All,
    Favorites,
    Category(usize),
    Mine,
}

/// What was read of a sound: its shape and its waveform (0..1). Neither for an unreadable file or
/// one too big.
#[derive(Clone, Default)]
struct Outline {
    shape: Option<Shape>,
    bars: Vec<f32>,
}

/// A sound file of the user's folders.
struct FileSound {
    key: String,
    path: PathBuf,
    name: String,
    /// Its folder, below the one the user added.
    folder: String,
}

enum Done {
    Outline(String, Outline),
    Files(u64, Vec<FileSound>),
    /// A sound ready to be heard.
    Ready(String, Result<Box<(Project, Runtime, Time)>, String>),
}

type Job = (String, MediaSource, egui::Context);

pub struct SoundLibrary {
    loaded: bool,
    persist: bool,
    search: String,
    filter: Filter,
    favorites: Vec<String>,
    folders: Vec<PathBuf>,
    /// Place sounds by their strongest moment (otherwise: by their start).
    align: bool,
    builtin: Vec<rveg_audio::sounds::Sound>,
    files: Vec<FileSound>,
    /// Number of the last reading of the folders, and whether it is over.
    scan: (u64, bool),
    outlines: HashMap<String, Outline>,
    pending: HashSet<String>,
    jobs: Option<Sender<Job>>,
    done: Option<(Sender<Done>, Receiver<Done>)>,
    /// The sound asked for, until it is ready to be heard.
    waiting: Option<String>,
    /// Where the sound being heard is (s).
    pub heard: f64,
    /// The audio track a sound was just placed on: the timeline shows it.
    pub placed: Option<usize>,
}

impl Default for SoundLibrary {
    fn default() -> Self {
        SoundLibrary {
            loaded: false,
            persist: false,
            search: String::new(),
            filter: Filter::All,
            favorites: Vec::new(),
            folders: Vec::new(),
            align: true,
            builtin: Vec::new(),
            files: Vec::new(),
            scan: (0, true),
            outlines: HashMap::new(),
            pending: HashSet::new(),
            jobs: None,
            done: None,
            waiting: None,
            heard: 0.0,
            placed: None,
        }
    }
}

fn saved_path() -> PathBuf {
    let base = std::env::var_os("APPDATA").map(PathBuf::from).unwrap_or_else(std::env::temp_dir);
    base.join("Rustyveg").join("sounds.json")
}

impl SoundLibrary {
    fn load(&mut self) {
        if self.loaded {
            return;
        }
        self.loaded = true;
        self.builtin = rveg_audio::sounds::library();
        self.persist = std::env::var_os("RUSTYVEG_CAPTURE").is_none() && !cfg!(test);
        if !self.persist {
            return;
        }
        let Some(json) = std::fs::read_to_string(saved_path()).ok().and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok()) else { return };
        let texts = |key: &str| json[key].as_array().map(|l| l.iter().filter_map(|v| v.as_str().map(str::to_owned)).collect::<Vec<_>>()).unwrap_or_default();
        self.favorites = texts("favorites");
        self.folders = texts("folders").into_iter().map(PathBuf::from).collect();
        self.align = json["strongest_moment"].as_bool().unwrap_or(true);
    }

    fn save(&self) {
        if !self.persist {
            return;
        }
        let folders: Vec<String> = self.folders.iter().map(|f| f.to_string_lossy().into_owned()).collect();
        let json = serde_json::json!({ "favorites": self.favorites, "folders": folders, "strongest_moment": self.align });
        let path = saved_path();
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let _ = std::fs::write(path, serde_json::to_string_pretty(&json).unwrap_or_default());
    }

    /// Are sounds placed, and moved, by their strongest moment?
    pub fn align(&self) -> bool {
        self.align
    }

    /// For captures: the option, the search, what is shown (a category's number, `fav`, `mine`),
    /// a folder of sounds.
    pub fn set_align(&mut self, on: bool) {
        self.align = on;
    }

    pub fn set_search(&mut self, text: &str) {
        self.search = text.replace('_', " ");
    }

    pub fn set_filter(&mut self, text: &str) {
        self.filter = match text {
            "fav" => Filter::Favorites,
            "mine" => Filter::Mine,
            _ => text.parse().map_or(Filter::All, Filter::Category),
        };
    }

    pub fn favorite(&mut self, key: &str) {
        self.toggle_favorite(key);
    }

    pub fn add_folder(&mut self, folder: PathBuf) {
        self.load();
        if !self.folders.contains(&folder) {
            self.folders.push(folder);
            self.scan.1 = false;
            self.save();
        }
    }

    fn toggle_favorite(&mut self, key: &str) {
        match self.favorites.iter().position(|k| k == key) {
            Some(i) => drop(self.favorites.remove(i)),
            None => self.favorites.push(key.to_owned()),
        }
        self.save();
    }

    fn channel(&mut self) -> Sender<Done> {
        self.done.get_or_insert_with(channel).0.clone()
    }

    /// Asks for the outline of a sound, if it is not known yet.
    fn want(&mut self, key: &str, source: &MediaSource, registry: &Arc<Registry>, ctx: &egui::Context) {
        if self.outlines.contains_key(key) || !self.pending.insert(key.to_owned()) {
            return;
        }
        let done = self.channel();
        let jobs = self.jobs.get_or_insert_with(|| {
            let (tx, rx) = channel::<Job>();
            let rx = Arc::new(Mutex::new(rx));
            for _ in 0..3 {
                let (rx, done, registry) = (rx.clone(), done.clone(), registry.clone());
                std::thread::spawn(move || {
                    loop {
                        let job = rx.lock().ok().and_then(|rx| rx.recv().ok());
                        let Some((key, source, ctx)) = job else { return };
                        if done.send(Done::Outline(key, outline(&source, &registry))).is_err() {
                            return;
                        }
                        ctx.request_repaint();
                    }
                });
            }
            tx
        });
        let _ = jobs.send((key.to_owned(), source.clone(), ctx.clone()));
    }
}

/// Reads a sound: its shape and its waveform.
fn outline(source: &MediaSource, registry: &Registry) -> Outline {
    const RATE: u32 = 48_000;
    let src: Option<Arc<dyn AudioSource>> = match source {
        MediaSource::AudioGenerator { generator } => registry.audio_generator(&generator.plugin).map(|g| g.create(&Params::new(g.info().params, &generator.params), RATE)),
        MediaSource::File { path } => {
            let wav = path.extension().is_some_and(|e| e.eq_ignore_ascii_case("wav"));
            let small = std::fs::metadata(path).is_ok_and(|m| m.len() <= if wav { MOST.1 } else { MOST.0 });
            small.then(|| sounds::open(path, RATE).ok()).flatten()
        }
        MediaSource::VideoGenerator { .. } => None,
    };
    src.map_or_else(Outline::default, |src| Outline { shape: Shape::of(src.as_ref()), bars: bars(src.as_ref()) })
}

/// The loudest of each of the [`BARS`] parts of a sound, the loudest of all being 1.
fn bars(src: &dyn AudioSource) -> Vec<f32> {
    let total = src.duration().map_or(0, |d| (d.seconds() * src.sample_rate() as f64) as usize);
    let part = total.div_ceil(BARS).max(1);
    let mut buf = AudioBuffer::new(src.channels(), part);
    let mut out: Vec<f32> = (0..BARS)
        .map(|i| {
            src.read((i * part) as i64, &mut buf);
            buf.peak()
        })
        .collect();
    let max = out.iter().fold(0.0f32, |m, v| m.max(*v)).max(1e-6);
    out.iter_mut().for_each(|v| *v /= max);
    out
}

/// The sound files under `root`, with the folder they are in.
fn files_under(root: &Path) -> Vec<FileSound> {
    let mut out = Vec::new();
    let top = root.file_name().map_or_else(|| root.display().to_string(), |n| n.to_string_lossy().into_owned());
    let mut todo = vec![(root.to_path_buf(), top, 0)];
    while let Some((dir, label, depth)) = todo.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else { continue };
        let mut entries: Vec<_> = entries.flatten().collect();
        entries.sort_by_key(|e| e.file_name().to_string_lossy().to_lowercase());
        let mut folders = Vec::new();
        for e in entries {
            let (path, name) = (e.path(), e.file_name().to_string_lossy().into_owned());
            // Not followed: a link could lead back here.
            let Ok(kind) = e.file_type() else { continue };
            if kind.is_dir() && depth < DEEPEST && !name.starts_with('.') {
                folders.push((path, format!("{label} / {name}"), depth + 1));
            } else if kind.is_file() && crate::app::is_audio_file(&path) && out.len() < MOST_FILES {
                let name = path.file_stem().map_or(name, |n| n.to_string_lossy().into_owned());
                out.push(FileSound { key: format!("file:{}", path.display()), path, name, folder: label.clone() });
            }
        }
        // The folders in order, right after the one that holds them.
        todo.extend(folders.into_iter().rev());
    }
    out
}

/// A project that plays only this sound, to listen to it.
fn alone(name: &str, source: &MediaSource) -> Result<(Project, Runtime, Time), String> {
    let mut p = Project::new(ProjectSettings::default());
    let media = p.add_media(name, source.clone());
    let rt = Runtime::for_project(&p);
    if let Some(e) = rt.error(media) {
        return Err(e.to_owned());
    }
    let length = rt.duration(media).filter(|_| rt.has_audio(media)).ok_or_else(|| tr!("no sound in this file").to_owned())?;
    let id = p.new_id();
    p.add_audio_track("A1").add(AudioEvent::new(id, media, Time::ZERO, length));
    Ok((p, rt, length))
}

/// Receives what was read in the background; reads the folders again when they changed. Called
/// at each frame.
pub fn poll(st: &mut State, ctx: &egui::Context) {
    st.sounds.load();
    if !st.sounds.scan.1 {
        st.sounds.scan = (st.sounds.scan.0 + 1, true);
        let (n, folders, done, ctx) = (st.sounds.scan.0, st.sounds.folders.clone(), st.sounds.channel(), ctx.clone());
        std::thread::spawn(move || {
            let mut seen = HashSet::new();
            let files = folders.iter().flat_map(|f| files_under(f)).filter(|f| seen.insert(f.key.clone())).collect();
            let _ = done.send(Done::Files(n, files));
            ctx.request_repaint();
        });
    }
    while let Some(done) = st.sounds.done.as_ref().and_then(|(_, rx)| rx.try_recv().ok()) {
        match done {
            Done::Outline(key, outline) => {
                st.sounds.pending.remove(&key);
                st.sounds.outlines.insert(key, outline);
            }
            Done::Files(n, files) if n == st.sounds.scan.0 => st.sounds.files = files,
            Done::Files(..) => {}
            Done::Ready(key, result) => {
                if st.sounds.waiting.as_ref() != Some(&key) {
                    continue;
                }
                st.sounds.waiting = None;
                match result {
                    Ok(ready) => {
                        let (project, rt, until) = *ready;
                        st.sounds.heard = 0.0;
                        st.audition = Some(Audition { key, project: Arc::new(project), rt: Some(Arc::new(rt)), from: Time::ZERO, until });
                    }
                    Err(e) => st.status = tr!("This sound cannot be played: {error}", error = e),
                }
            }
        }
    }
}

/// Plays a sound, or stops it if it is the one playing.
fn listen(st: &mut State, ctx: &egui::Context, key: &str, pick: &Pick) {
    let waiting = st.sounds.waiting.take();
    if st.audition.take().is_some_and(|a| a.key == key) || waiting.as_deref() == Some(key) {
        return;
    }
    st.sounds.waiting = Some(key.to_owned());
    let (done, ctx, key, pick) = (st.sounds.channel(), ctx.clone(), key.to_owned(), pick.clone());
    std::thread::spawn(move || {
        let _ = done.send(Done::Ready(key, alone(&pick.name, &pick.source).map(Box::new)));
        ctx.request_repaint();
    });
}

/// The shape by which a sound is placed: by its start when the option is off.
pub fn placed_shape(lib: &SoundLibrary, shape: Shape) -> Shape {
    if lib.align { shape } else { Shape { moment: Time::ZERO, ..shape } }
}

/// Adds the sound's media to the project (not in the history yet) and reads it. On an error, the
/// project is put back and the status bar says why.
fn bring(st: &mut State, pick: &Pick, before: &Project) -> Option<(Id, Shape)> {
    let media = sounds::media_for(&mut st.doc.project, &pick.name, &pick.source);
    st.doc.touch();
    st.sync_runtime();
    let shape = st.rt.audio(media).and_then(|s| Shape::of(s.as_ref()));
    if shape.is_none() {
        let e = st.rt.error(media).map_or_else(|| tr!("no sound in this file").to_owned(), str::to_owned);
        st.doc.project = before.clone();
        st.doc.touch();
        st.status = tr!("This sound cannot be played: {error}", error = e);
    }
    shape.map(|shape| (media, shape))
}

/// Places a sound so that its strongest moment falls at `at`, on the audio track `wanted` if it
/// is free there (see [`sounds::track_for`]). What is already on the timeline does not move.
pub fn place(st: &mut State, pick: &Pick, at: Time, wanted: Option<usize>) {
    st.doc.checkpoint(n_("Change"));
    let before = st.doc.project.clone();
    let Some((media, shape)) = bring(st, pick, &before) else { return };
    let shape = placed_shape(&st.sounds, shape);
    let rt = st.rt.clone();
    let id = sounds::place(&mut st.doc.project, &rt, media, shape, at, wanted);
    st.doc.commit(n_("Add sound effect"), before);
    st.selection = vec![id];
    st.sounds.placed = edit::locate(&st.doc.project, id).map(|l| l.track);
    st.selected_media = None;
    st.selected_track = None;
    let time = st.doc.project.settings.frame_rate.timecode(at);
    st.status = if shape.moment > Time::ZERO { tr!("“{name}” placed: it strikes at {time}", name = pick.name, time = time) } else { tr!("“{name}” placed at {time}", name = pick.name, time = time) };
}

/// The clip that "Replace the sound" changes: the only one selected, when it is a sound effect.
fn replaceable(st: &State) -> Option<Id> {
    let [id] = st.selection[..] else { return None };
    let e = edit::audio_event(&st.doc.project, id)?;
    (e.group.is_none() && sounds::is_effect(&st.doc.project, &st.rt, e.media)).then_some(id)
}

/// Another sound for the selected clip, which strikes at the same time.
fn replace(st: &mut State, pick: &Pick) {
    let Some(id) = replaceable(st) else { return };
    let Some(old) = edit::audio_event(&st.doc.project, id).and_then(|e| st.rt.audio(e.media)).and_then(|s| Shape::of(s.as_ref())) else { return };
    st.doc.checkpoint(n_("Change"));
    let before = st.doc.project.clone();
    let Some((media, new)) = bring(st, pick, &before) else { return };
    let (old, new) = (placed_shape(&st.sounds, old), placed_shape(&st.sounds, new));
    sounds::replace(&mut st.doc.project, id, media, old, new);
    st.doc.commit(n_("Replace the sound"), before);
    st.status = tr!("The clip now plays “{name}”", name = pick.name);
}

/// Changes the settings of a generated sound (not in the history yet); the clips that play it
/// follow, and strike at the same time.
pub fn change(st: &mut State, media: Id, values: ParamValues) {
    let rt = st.rt.clone();
    let effect = sounds::is_effect(&st.doc.project, &rt, media);
    let rate = st.doc.project.settings.sample_rate;
    let align = st.sounds.align;
    let Some(m) = st.doc.project.media.iter_mut().find(|m| m.id == media) else { return };
    let MediaSource::AudioGenerator { generator } = &mut m.source else { return };
    let Some(g) = rt.registry.audio_generator(&generator.plugin) else { return };
    let params = g.info().params;
    // Named after its style: it follows it.
    let style = |v: &ParamValues| {
        params.iter().find(|s| s.id == "style").and_then(|s| match s.kind {
            ParamKind::Choice { options, .. } => options.get(Params::new(params, v).choice("style") as usize).copied(),
            _ => None,
        })
    };
    if let (Some(a), Some(b)) = (style(&generator.params), style(&values)) {
        if a != b && m.name == tr(a) {
            m.name = tr(b).to_owned();
        }
    }
    generator.params = values;
    if !effect {
        return;
    }
    let new = g.create(&Params::new(params, &generator.params), rate);
    if let (Some(old), Some(new)) = (rt.audio(media).and_then(|s| Shape::of(s.as_ref())), Shape::of(new.as_ref())) {
        let by = |s: Shape| if align { s } else { Shape { moment: Time::ZERO, ..s } };
        sounds::refit(&mut st.doc.project, media, by(old), by(new));
    }
}

/// The settings with another variation of the same sound.
pub fn other_variation(values: &ParamValues) -> ParamValues {
    let mut values = values.clone();
    let seed = match values.get("seed") {
        Some(ParamValue::Float(e)) => e.value_at(Time::ZERO),
        _ => 1.0,
    };
    values.insert("seed".into(), ParamValue::Float(Envelope::constant((seed.round() + 1.0).rem_euclid(9999.0).max(1.0))));
    values
}

/// One row of the list.
struct Row {
    key: String,
    pick: Pick,
    /// Under the mouse: where it comes from.
    hover: String,
}

enum Action {
    Listen(String, Pick),
    Place(Pick),
    Replace(Pick),
    Favorite(String),
}

/// Content of the "Sound effects" tab.
pub fn show(ui: &mut egui::Ui, st: &mut State) {
    st.sounds.load();
    let lib = &mut st.sounds;
    let mut categories: Vec<&'static str> = Vec::new();
    for s in &lib.builtin {
        if !categories.contains(&s.category) {
            categories.push(s.category);
        }
    }
    let filter_name = |f: Filter| match f {
        Filter::All => i18n::trc("sounds", "All").to_owned(),
        Filter::Favorites => format!("★ {}", tr!("Favorites")),
        Filter::Category(i) => categories.get(i).map_or(String::new(), |c| tr(c).to_owned()),
        Filter::Mine => format!("📁 {}", tr!("My sounds")),
    };
    // Two lines only: the list matters more, in a panel that may be short.
    ui.horizontal(|ui| {
        let settings = 26.0;
        ui.add(egui::TextEdit::singleline(&mut lib.search).hint_text(tr!("🔍 Search a sound")).desired_width(ui.available_width() - settings - 12.0));
        ui.menu_button("⚙", |ui| {
            if ui.checkbox(&mut lib.align, tr!("Strongest moment on the cut")).on_hover_text(tr!("A sound is placed and moved by the moment it strikes, drawn on its waveform: the crack of a whip, the middle of a whoosh, the end of a riser. Unchecked: by its start.")).changed() {
                lib.save();
            }
        });
    });
    egui::ComboBox::from_id_salt("sound category").width(ui.available_width() - 8.0).height(420.0).selected_text(filter_name(lib.filter)).show_ui(ui, |ui| {
        let filters = [Filter::All, Filter::Favorites, Filter::Mine].into_iter().chain((0..categories.len()).map(Filter::Category));
        for f in filters {
            ui.selectable_value(&mut lib.filter, f, filter_name(f));
        }
    });
    ui.label(RichText::new(tr!("Click: listen · double-click: place at the cursor · or drag onto the timeline")).size(11.5).color(Color32::GRAY));
    ui.add_space(4.0);

    if lib.filter == Filter::Mine {
        folders_ui(ui, lib);
    }

    // The rows, by section.
    let query = lib.search.trim().to_lowercase();
    let words: Vec<&str> = query.split_whitespace().collect();
    let found = |text: String| {
        let text = text.to_lowercase();
        words.iter().all(|w| text.contains(w))
    };
    let mut sections: Vec<(String, Vec<Row>)> = Vec::new();
    let mut add = |title: String, row: Row| match sections.last_mut() {
        Some((t, rows)) if *t == title => rows.push(row),
        _ => sections.push((title, vec![row])),
    };
    let shape = |key: &str| lib.outlines.get(key).and_then(|o| o.shape);
    for s in &lib.builtin {
        let shown = match lib.filter {
            Filter::All => true,
            Filter::Favorites => lib.favorites.contains(&s.id),
            Filter::Category(i) => categories.get(i) == Some(&s.category),
            Filter::Mine => false,
        };
        if shown && found(format!("{} {} {}", tr(s.name), tr(s.category), s.name)) {
            let pick = Pick { name: tr(s.name).to_owned(), source: MediaSource::AudioGenerator { generator: s.generator.clone() }, shape: shape(&s.id) };
            add(tr(s.category).to_owned(), Row { key: s.id.clone(), pick, hover: tr(s.category).to_owned() });
        }
    }
    for f in &lib.files {
        let shown = match lib.filter {
            // Among all the sounds: once something is searched for.
            Filter::All => !words.is_empty(),
            Filter::Favorites => lib.favorites.contains(&f.key),
            Filter::Category(_) => false,
            Filter::Mine => true,
        };
        if shown && found(format!("{} {}", f.name, f.folder)) {
            let pick = Pick { name: f.name.clone(), source: MediaSource::File { path: f.path.clone() }, shape: shape(&f.key) };
            add(f.folder.clone(), Row { key: f.key.clone(), pick, hover: f.path.display().to_string() });
        }
    }
    if sections.is_empty() {
        let text = match lib.filter {
            Filter::Favorites if words.is_empty() => tr!("No favorite yet: click the star of a sound"),
            Filter::Mine if words.is_empty() => "",
            _ => tr!("Nothing found"),
        };
        ui.label(RichText::new(text).color(Color32::GRAY));
        return;
    }

    let playing = st.audition.as_ref().map(|a| (a.key.clone(), st.sounds.heard));
    let replaces = replaceable(st).is_some();
    let registry = st.rt.registry.clone();
    let mut action = None;
    let spacing = ui.spacing().item_spacing.y;
    for (title, rows) in &sections {
        ui.label(RichText::new(title).strong().color(Color32::from_rgb(150, 170, 220)));
        ui.spacing_mut().item_spacing.y = 0.0;
        for row in rows {
            // Rows out of sight only take their place: folders may hold thousands of sounds.
            let space = ui.available_rect_before_wrap();
            let rect = Rect::from_min_size(space.min, vec2(space.width(), ROW_H));
            if !ui.is_rect_visible(rect) {
                ui.allocate_exact_size(rect.size(), Sense::hover());
                continue;
            }
            st.sounds.want(&row.key, &row.pick.source, &registry, ui.ctx());
            let heard = playing.as_ref().filter(|(k, _)| *k == row.key).map(|(_, t)| *t);
            row_ui(ui, &st.sounds, row, heard, replaces, &mut action);
        }
        ui.spacing_mut().item_spacing.y = spacing;
        ui.add_space(4.0);
    }
    match action {
        Some(Action::Listen(key, pick)) => listen(st, ui.ctx(), &key, &pick),
        Some(Action::Place(pick)) => {
            (st.audition, st.sounds.waiting) = (None, None);
            place(st, &pick, st.cursor, None);
        }
        Some(Action::Replace(pick)) => replace(st, &pick),
        Some(Action::Favorite(key)) => st.sounds.toggle_favorite(&key),
        None => {}
    }
}

/// The user's folders: add, remove, read again.
fn folders_ui(ui: &mut egui::Ui, lib: &mut SoundLibrary) {
    let mut remove = None;
    for (i, f) in lib.folders.iter().enumerate() {
        ui.horizontal(|ui| {
            if ui.small_button("✕").on_hover_text(tr!("Remove this folder from the list (its files stay where they are)")).clicked() {
                remove = Some(i);
            }
            let name = f.file_name().map_or_else(|| f.display().to_string(), |n| n.to_string_lossy().into_owned());
            ui.add(egui::Label::new(format!("📁 {name}")).truncate()).on_hover_text(f.display().to_string());
        });
    }
    if let Some(i) = remove {
        lib.folders.remove(i);
        lib.scan.1 = false;
        lib.save();
    }
    ui.horizontal(|ui| {
        if ui.button(tr!("＋ Add a folder…")).on_hover_text(tr!("Your sounds appear here with those of its subfolders; they stay where they are")).clicked() {
            if let Some(folder) = rfd::FileDialog::new().set_title(tr!("Folder of sounds")).pick_folder() {
                lib.add_folder(folder);
            }
        }
        if !lib.folders.is_empty() && ui.button("↻").on_hover_text(tr!("Read the folders again")).clicked() {
            lib.scan.1 = false;
        }
    });
    if lib.folders.is_empty() {
        ui.label(RichText::new(tr!("Add the folders where you keep your sounds: they can be searched, heard and placed like the others.")).size(11.5).color(Color32::GRAY));
    } else {
        ui.label(RichText::new(trn!("{n} sound", "{n} sounds", lib.files.len())).size(11.5).color(Color32::GRAY));
    }
    ui.add_space(4.0);
}

/// Length of a sound, in a few characters.
pub fn length_text(t: Time) -> String {
    let s = t.seconds();
    if s >= 59.95 {
        let s = s.round() as u64;
        format!("{}:{:02}", s / 60, s % 60)
    } else {
        tr!("{n} s", n = i18n::decimal(s, if s < 0.95 { 2 } else { 1 }))
    }
}

fn row_ui(ui: &mut egui::Ui, lib: &SoundLibrary, row: &Row, heard: Option<f64>, replaces: bool, action: &mut Option<Action>) {
    let width = ui.available_width();
    let id = egui::Id::unique(("sound", &row.key));
    let dragged = ui.ctx().is_being_dragged(id);
    let favorite = lib.favorites.contains(&row.key);
    let waiting = lib.waiting.as_ref() == Some(&row.key);
    let outline = lib.outlines.get(&row.key);
    let inner = crate::panels::drag_source(ui, id, Payload::Sound(row.pick.clone()), |ui| {
        if dragged {
            // Under the mouse, only a label: the cut aimed at stays visible.
            let galley = ui.painter().layout_no_wrap(format!("🔊 {}", row.pick.name), FontId::proportional(12.0), Color32::WHITE);
            let (rect, _) = ui.allocate_exact_size(galley.size() + vec2(14.0, 8.0), Sense::hover());
            ui.painter().rect(rect, CornerRadius::same(4), Color32::from_rgba_unmultiplied(40, 26, 22, 230), Stroke::new(1.0, STRIKE), StrokeKind::Inside);
            ui.painter().galley(rect.min + vec2(7.0, 4.0), galley, Color32::WHITE);
            return Rect::NOTHING;
        }
        let (rect, _) = ui.allocate_exact_size(vec2(width, ROW_H), Sense::hover());
        let painter = ui.painter_at(rect);
        let hot = ui.rect_contains_pointer(rect);
        if heard.is_some() || hot {
            painter.rect_filled(rect.shrink2(vec2(0.0, 1.0)), CornerRadius::same(4), if heard.is_some() { Color32::from_rgb(58, 50, 38) } else { Color32::from_rgb(48, 52, 64) });
        }
        let y = rect.center().y;
        let (icon, color) = if heard.is_some() { ("■", HOT) } else if waiting { ("…", HOT) } else { ("▶", Color32::from_gray(if hot { 235 } else { 150 })) };
        painter.text(pos2(rect.left() + 11.0, y), Align2::CENTER_CENTER, icon, FontId::proportional(11.0), color);

        // From the right: length, waveform, star.
        let length = outline.and_then(|o| o.shape).map_or_else(|| if outline.is_some() { "—".to_owned() } else { String::new() }, |s| length_text(s.length));
        painter.text(pos2(rect.right() - 4.0, y), Align2::RIGHT_CENTER, length, FontId::proportional(11.0), Color32::from_gray(150));
        let wave_w = (width * 0.3).clamp(48.0, 150.0);
        let wave = Rect::from_min_max(pos2(rect.right() - 46.0 - wave_w, rect.top() + 4.0), pos2(rect.right() - 46.0, rect.bottom() - 4.0));
        if let Some((o, shape)) = outline.and_then(|o| o.shape.map(|s| (o, s))) {
            let along = |t: f64| wave.left() + wave.width() * (t / shape.length.seconds().max(1e-6)) as f32;
            let played = heard.map(along);
            let step = wave.width() / o.bars.len().max(1) as f32;
            for (i, v) in o.bars.iter().enumerate() {
                let x = wave.left() + (i as f32 + 0.5) * step;
                let h = (v * wave.height() / 2.0).max(0.5);
                let color = if played.is_some_and(|p| x <= p) { HOT } else { Color32::from_rgb(110, 176, 146) };
                painter.vline(x, wave.center().y - h..=wave.center().y + h, Stroke::new((step * 0.8).clamp(1.0, 2.0), color));
            }
            if lib.align && shape.moment > Time::ZERO {
                painter.vline(along(shape.moment.seconds()), rect.y_range().shrink(2.0), Stroke::new(1.5, STRIKE));
            }
        }
        let star = Rect::from_center_size(pos2(wave.left() - 11.0, y), vec2(18.0, ROW_H));
        if favorite || hot {
            let over = ui.rect_contains_pointer(star);
            let color = if favorite { Color32::from_rgb(255, 205, 60) } else { Color32::from_gray(if over { 235 } else { 130 }) };
            painter.text(star.center(), Align2::CENTER_CENTER, if favorite { "★" } else { "☆" }, FontId::proportional(14.0), color);
        }
        let mut job = egui::text::LayoutJob::simple_singleline(row.pick.name.clone(), FontId::proportional(13.0), if hot || heard.is_some() { Color32::WHITE } else { Color32::from_rgb(208, 213, 224) });
        job.wrap = egui::text::TextWrapping { max_width: (star.left() - rect.left() - 24.0).max(20.0), max_rows: 1, break_anywhere: true, overflow_character: Some('…') };
        let galley = painter.layout_job(job);
        painter.galley(pos2(rect.left() + 22.0, y - galley.size().y / 2.0), galley, Color32::WHITE);
        star
    });
    let (star, resp) = (inner.inner, inner.response);
    let on_star = resp.interact_pointer_pos().is_some_and(|p| star.contains(p));
    if resp.clicked() && on_star {
        *action = Some(Action::Favorite(row.key.clone()));
    } else if resp.double_clicked() && !on_star {
        *action = Some(Action::Place(row.pick.clone()));
    } else if resp.clicked() {
        *action = Some(Action::Listen(row.key.clone(), row.pick.clone()));
    }
    if dragged {
        return;
    }
    let resp = resp.on_hover_text(format!("{}\n{}", row.pick.name, row.hover));
    resp.context_menu(|ui| {
        if ui.button(tr!("Place at cursor")).clicked() {
            *action = Some(Action::Place(row.pick.clone()));
            ui.close();
        }
        if ui.add_enabled(replaces, egui::Button::new(tr!("Replace the sound of the selected clip"))).on_hover_text(tr!("The clip keeps its place: the new sound strikes at the same time")).clicked() {
            *action = Some(Action::Replace(row.pick.clone()));
            ui.close();
        }
        ui.separator();
        if ui.button(if favorite { tr!("Remove from favorites") } else { tr!("Add to favorites") }).clicked() {
            *action = Some(Action::Favorite(row.key.clone()));
            ui.close();
        }
    });
}

/// The pick of a built-in sound, by its identifier (captures).
pub fn pick_of(key: &str) -> Option<Pick> {
    let s = rveg_audio::sounds::library().into_iter().find(|s| s.id == key)?;
    Some(Pick { name: tr(s.name).to_owned(), source: MediaSource::AudioGenerator { generator: s.generator }, shape: None })
}

#[cfg(test)]
mod tests {
    use super::*;
    use rveg_engine::Document;

    fn s(x: f64) -> Time {
        Time::from_seconds(x)
    }

    fn state() -> State {
        State::new(Document::new(Project::new(ProjectSettings::default())))
    }

    fn strike_of(st: &State, id: Id) -> Time {
        let e = edit::audio_event(&st.doc.project, id).expect("clip");
        let shape = Shape::of(st.rt.audio(e.media).expect("sound").as_ref()).expect("shape");
        e.start + (shape.moment - e.take_offset)
    }

    #[test]
    fn placing_replacing_and_changing_keep_the_strike_on_the_cut() {
        let mut st = state();
        place(&mut st, &pick_of("sfx.whip").expect("whip"), s(3.0), None);
        let id = st.selection[0];
        assert!(strike_of(&st, id) == s(3.0) && edit::audio_event(&st.doc.project, id).unwrap().start < s(3.0));
        // Another one in its place.
        assert_eq!(replaceable(&st), Some(id));
        replace(&mut st, &pick_of("sfx.noise_riser").expect("riser"));
        assert_eq!(strike_of(&st, id), s(3.0));
        // Longer: it starts earlier, and still ends on the cut.
        let media = edit::audio_event(&st.doc.project, id).unwrap().media;
        let MediaSource::AudioGenerator { generator } = st.doc.project.media_item(media).unwrap().source.clone() else { panic!() };
        let mut values = generator.params;
        values.insert("length".into(), ParamValue::Float(Envelope::constant(2.0)));
        change(&mut st, media, values);
        st.doc.touch();
        st.sync_runtime();
        assert_eq!(edit::audio_event(&st.doc.project, id).unwrap().length, s(2.0));
        assert!((strike_of(&st, id) - s(3.0)).seconds().abs() < 1e-6);
        // One step each.
        st.doc.checkpoint("Sound effect");
        for _ in 0..3 {
            assert!(st.doc.undo().is_some());
        }
        assert!(st.doc.project.audio_tracks.is_empty() && st.doc.project.media.is_empty());
    }

    #[test]
    fn without_the_option_a_sound_goes_by_its_start() {
        let mut st = state();
        st.sounds.set_align(false);
        place(&mut st, &pick_of("sfx.whip").expect("whip"), s(3.0), None);
        assert_eq!(edit::audio_event(&st.doc.project, st.selection[0]).unwrap().start, s(3.0));
    }

    #[test]
    fn an_unreadable_file_leaves_the_project_alone() {
        let mut st = state();
        let pick = Pick { name: "?".into(), source: MediaSource::File { path: "Z:/nowhere/x.wav".into() }, shape: None };
        place(&mut st, &pick, s(1.0), None);
        assert!(st.doc.project.media.is_empty() && !st.status.is_empty() && !st.doc.is_live());
    }

    #[test]
    fn the_style_renames_the_sound_and_variations_follow_one_another() {
        let mut st = state();
        place(&mut st, &pick_of("sfx.whip").expect("whip"), s(3.0), None);
        let media = st.doc.project.media[0].id;
        let MediaSource::AudioGenerator { generator } = st.doc.project.media[0].source.clone() else { panic!() };
        let mut values = other_variation(&generator.params);
        assert_eq!(values.get("seed"), Some(&ParamValue::Float(Envelope::constant(8.0))));
        values.insert("style".into(), ParamValue::Choice(8));
        change(&mut st, media, values);
        assert_eq!(st.doc.project.media[0].name, tr("Inhale"));
    }

    #[test]
    fn folders_are_searched_and_files_read() {
        let dir = std::env::temp_dir().join(format!("rustyveg-sounds-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("Hits")).unwrap();
        let clip = rveg_audio::source::sfx::impact(48_000, 0.5, 3);
        let bytes = rveg_audio::wav::encode_wav16(&clip.data, clip.sample_rate);
        for f in ["b.wav", "A.WAV", "notes.txt"] {
            std::fs::write(dir.join(f), &bytes).unwrap();
        }
        std::fs::write(dir.join("Hits").join("boom.wav"), &bytes).unwrap();
        let files = files_under(&dir);
        assert_eq!(files.iter().map(|f| f.name.as_str()).collect::<Vec<_>>(), ["A", "b", "boom"]);
        assert!(files[2].folder.ends_with("/ Hits"));
        let read = outline(&MediaSource::File { path: files[2].path.clone() }, &Registry::builtin());
        assert_eq!(read.shape.map(|s| ((s.length.seconds() * 100.0).round(), s.moment)), Some((50.0, Time::ZERO)));
        assert!(read.bars.len() == BARS && read.bars[0] > 0.9 && read.bars[BARS - 1] < 0.4);
        let (p, rt, length) = alone("boom", &MediaSource::File { path: files[2].path.clone() }).expect("heard");
        assert!(rt.has_audio(p.media[0].id) && length > Time::ZERO);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
