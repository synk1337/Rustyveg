//! The "Templates" panel: montages whose clips are replaced, and whose rhythm stays
//! ([`rveg_engine::template`]).
//!
//! A first page has the templates: those that come with the editor ([`rveg_engine::starters`]) and
//! those of the user, files of `%APPDATA%\Rustyveg\templates` that can be given to anyone. The second
//! one is the montage being filled ([`crate::spots_ui`]); it can become a template in turn.
//!
//! The files are read, written and copied in the background, and so are the covers.

use std::collections::HashMap;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::Duration;

use eframe::egui::{self, Align2, Color32, Rect, Sense, pos2, vec2};
use rveg_core::i18n::{self, Lang, decimal};
use rveg_core::{Time, tr, trn};
use rveg_engine::order::Order;
use rveg_engine::starters::STARTERS;
use rveg_engine::template::{self, About, Cover, EXTENSION};
use rveg_engine::{Id, Project, Runtime, remusic, slots};

use crate::app::State;
use crate::dock::Tab;
use crate::sound_library::length_text;
use crate::spots_ui::{self, Ask, Spots};
use crate::{gpu, icons, outside, theme, user_file};

/// The pictures of a cover: how many, how many lines each, and how many are seen in a second.
const PICTURES: usize = 20;
const LINES: u32 = 90;
const PER_SECOND: f64 = 5.0;

#[derive(Clone, Copy, PartialEq, Eq, Default, Debug)]
enum Page {
    #[default]
    Library,
    Montage,
}

/// What names a template: the number of one that comes with the editor, or the name of a file.
#[derive(Clone, PartialEq, Eq, Hash, Debug)]
enum Key {
    Starter(usize),
    Own(String),
}

/// A template as it is shown.
struct Card {
    about: About,
    cover: Pictures,
}

/// The pictures of a cover, on their way to the screen.
struct Pictures {
    cover: Cover,
    textures: Vec<Option<egui::TextureHandle>>,
    /// The one that shows the most, seen at rest.
    first: usize,
}

impl Pictures {
    fn new(cover: Cover) -> Pictures {
        // The sum of its contrasts: neither a fade, nor an empty picture.
        let detail = |p: &Vec<u8>| p.chunks_exact(3).zip(p.chunks_exact(3).skip(1)).map(|(a, b)| u64::from(a[1].abs_diff(b[1]))).sum::<u64>();
        let first = (0..cover.pictures.len()).max_by_key(|i| detail(&cover.pictures[*i])).unwrap_or(0);
        Pictures { textures: vec![None; cover.pictures.len()], cover, first }
    }

    /// Paints one of them, whole, in the middle of `rect`. `time`: seconds since it is watched; none:
    /// at rest.
    fn paint(&mut self, painter: &egui::Painter, rect: Rect, time: Option<f64>) {
        let n = self.textures.len();
        if n == 0 {
            return;
        }
        let i = time.map_or(self.first, |t| (t * PER_SECOND) as usize) % n;
        let (w, h) = (self.cover.width, self.cover.height);
        let texture = self.textures[i].get_or_insert_with(|| {
            let image = egui::ColorImage::from_rgb([w as usize, h as usize], &self.cover.pictures[i]);
            painter.ctx().load_texture("template cover", image, egui::TextureOptions::LINEAR)
        });
        let k = (rect.width() / w as f32).min(rect.height() / h as f32);
        painter.image(texture.id(), Rect::from_center_size(rect.center(), vec2(w as f32 * k, h as f32 * k)), Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), Color32::WHITE);
        if time.is_some() {
            painter.ctx().request_repaint_after(Duration::from_secs_f64(1.0 / PER_SECOND));
        }
    }
}

/// What comes back from the background.
enum Said {
    Starter(usize, Lang, About, Cover),
    Own(Vec<(String, About, Cover)>),
    Opened(Result<(String, Box<Project>), String>),
    /// Saved or added, under this name.
    Kept(Result<String, String>),
    Copied(Result<PathBuf, String>),
    /// The cover of the template being saved, with the clips of the user or not.
    Preview(u64, bool, Cover),
}

/// A template being made of the montage.
struct Saving {
    name: String,
    /// The files that go with it: whether each does, and what it weighs.
    files: Vec<(Id, String, u64, bool)>,
    music: Option<Id>,
    /// The cover shows the clips of the user.
    own_clips: bool,
    covers: [Option<Pictures>; 2],
    asked: [bool; 2],
    /// The montage it is made of.
    of: u64,
    focused: bool,
}

#[derive(Default)]
pub struct Templates {
    page: Page,
    /// What draws the covers.
    pub gpu: Option<gpu::Shared>,
    /// Where those of the user are; none: nothing is read nor kept.
    folder: Option<PathBuf>,
    loaded: bool,
    cards: HashMap<Key, Card>,
    own: Vec<String>,
    /// The language the included ones are written in.
    lang: Option<Lang>,
    chosen: Option<Key>,
    /// The one under the mouse, and since when.
    watched: Option<(Key, f64)>,
    channel: Option<(Sender<Said>, Receiver<Said>)>,
    /// Jobs in the background, and what the one the user waits for is.
    jobs: usize,
    working: Option<&'static str>,
    saving: Option<Saving>,
    /// A template to be opened by the application, with its name.
    pub ready: Option<(String, Project)>,
    /// The name being typed for a file.
    renaming: Option<(String, String, bool)>,
    /// What automated checks ask for.
    asked: Vec<String>,
    /// Last frame the page of the templates was shown in.
    frame: u64,
    pub spots: Spots,
    /// The state of the project whose empty places are numbered.
    pub numbered: Option<u64>,
}

/// A template file, by its extension.
pub fn is_template(path: &Path) -> bool {
    path.extension().and_then(|e| e.to_str()).is_some_and(|e| e.eq_ignore_ascii_case(EXTENSION))
}

/// Shows the templates to choose from.
pub fn browse(st: &mut State) {
    st.templates.page = Page::Library;
    st.show_tab(Tab::Templates);
}

/// Shows what a template of the montage would be, ready to be saved.
pub fn save_as(st: &mut State) {
    let mut t = std::mem::take(&mut st.templates);
    t.begin(st);
    st.templates = t;
    st.show_tab(Tab::Templates);
}

/// A template file joins those of the user.
pub fn add(st: &mut State, path: PathBuf) {
    let t = &mut st.templates;
    t.load();
    t.page = Page::Library;
    let folder = t.folder.clone();
    t.job(st.window.as_ref(), Some(tr!("Adding the template…")), move || Said::Kept(folder.ok_or_else(String::new).and_then(|f| keep(&f, &path))));
    st.show_tab(Tab::Templates);
}

/// The template is in the project: its places are to be filled.
pub fn arrived(st: &mut State, name: &str) {
    st.templates.page = Page::Montage;
    st.templates.saving = None;
    st.show_tab(Tab::Templates);
    let places = slots::all(&st.doc.project, &st.rt);
    // Its first clip in the preview, rather than the black it may come out of.
    if let Some(s) = places.first() {
        st.set_cursor(s.start + (s.end - s.start).scale(0.6));
    }
    let n = places.iter().filter(|s| s.empty && !s.stays).count();
    st.status = trn!("“{name}”: {n} clip to choose, here or by dropping it on the timeline", "“{name}”: {n} clips to choose, here or by dropping them on the timeline", n, name = name);
}

/// Automated checks: words separated by commas. `library`, `montage`, `pick=N`, `use=N` (among all of
/// them, those of the user first), `form` (what is to be saved), `without=N` (its N-th file), `save=NAME`,
/// and those of [`spots_ui::automate`].
pub fn automate(st: &mut State, text: &str) {
    st.show_tab(Tab::Templates);
    st.templates.asked.extend(text.split(',').map(|w| w.trim().to_owned()));
    run(st);
}

fn run(st: &mut State) {
    while !st.templates.asked.is_empty() && !busy(st) && st.placing.is_none() && st.opening_progress().is_none() {
        let word = st.templates.asked.remove(0);
        let (name, value) = word.split_once('=').unwrap_or((&word, ""));
        let n = value.parse::<usize>().unwrap_or(0);
        if spots_ui::automate(st, name, value) {
            continue;
        }
        let mut t = std::mem::take(&mut st.templates);
        t.load();
        let key = t.keys().get(n).cloned();
        match name {
            "library" => t.page = Page::Library,
            "montage" => t.page = Page::Montage,
            "pick" => t.chosen = key,
            "use" => t.take_up(st, key),
            "form" => t.begin(st),
            "without" => {
                if let Some(f) = t.saving.as_mut().and_then(|s| s.files.get_mut(n)) {
                    f.3 = false;
                }
            }
            "save" => {
                t.begin(st);
                if let Some(s) = &mut t.saving {
                    s.name = value.replace('_', " ");
                }
                t.save(st);
            }
            _ => {}
        }
        st.templates = t;
    }
}

/// Something is on its way.
pub fn busy(st: &State) -> bool {
    st.templates.jobs > 0 || st.templates.ready.is_some() || st.templates.spots.busy()
}

/// Automated checks: what was asked for is not done yet.
pub fn waits(st: &State) -> bool {
    !st.templates.asked.is_empty() || busy(st) || st.opening_progress().is_some()
}

/// Follows what goes on in the background. Called at every frame.
pub fn poll(st: &mut State, ctx: &egui::Context) {
    let mut t = std::mem::take(&mut st.templates);
    t.receive(st);
    st.templates = t;
    spots_ui::poll(st, ctx);
    run(st);
}

pub fn show(ui: &mut egui::Ui, st: &mut State) {
    let mut t = std::mem::take(&mut st.templates);
    t.load();
    t.show(ui, st);
    st.templates = t;
}

// ---- Files ---------------------------------------------------------------------------------------

fn file_of(folder: &Path, name: &str) -> PathBuf {
    folder.join(format!("{name}.{EXTENSION}"))
}

/// The name of a template file, as a file can be named.
fn file_name(name: &str) -> String {
    let name = template::clean(name.trim());
    if name == "_" { tr!("Template").to_owned() } else { name }
}

fn same_contents(a: &Path, b: &Path) -> bool {
    let length = |p: &Path| std::fs::metadata(p).map(|m| m.len()).ok();
    if length(a).is_none() || length(a) != length(b) {
        return false;
    }
    let (Ok(a), Ok(b)) = (std::fs::File::open(a), std::fs::File::open(b)) else { return false };
    let (mut a, mut b) = (std::io::BufReader::new(a).bytes(), std::io::BufReader::new(b).bytes());
    loop {
        match (a.next(), b.next()) {
            (None, None) => return true,
            (Some(Ok(x)), Some(Ok(y))) if x == y => {}
            _ => return false,
        }
    }
}

/// Copies a template file in the folder, unless it is there already. Returns its name there.
fn keep(folder: &Path, path: &Path) -> Result<String, String> {
    template::peek(path)?;
    let stem = path.file_stem().map_or_else(String::new, |s| s.to_string_lossy().into_owned());
    let stem = file_name(&stem);
    let mut names = std::iter::once(stem.clone()).chain((2..).map(|n| format!("{stem} ({n})")));
    let name = names.find(|n| !file_of(folder, n).exists() || same_contents(path, &file_of(folder, n))).unwrap_or(stem);
    let to = file_of(folder, &name);
    if !to.exists() {
        std::fs::create_dir_all(folder).map_err(|e| e.to_string())?;
        copy(path, &to)?;
    }
    Ok(name)
}

/// A copy that is there whole, or not at all.
fn copy(from: &Path, to: &Path) -> Result<(), String> {
    let beside = to.with_extension("tmp");
    let done = std::fs::copy(from, &beside).and_then(|_| std::fs::rename(&beside, to));
    if done.is_err() {
        let _ = std::fs::remove_file(&beside);
    }
    done.map_err(|e| e.to_string())
}

/// The templates of the folder that can be read, in the order of their names.
fn list(folder: &Path) -> Vec<(String, About, Cover)> {
    let Ok(entries) = std::fs::read_dir(folder) else { return Vec::new() };
    let files = entries.flatten().map(|e| e.path()).filter(|p| is_template(p));
    let mut all: Vec<_> = files.filter_map(|p| {
        let (about, cover) = template::peek(&p).ok()?;
        Some((p.file_stem()?.to_string_lossy().into_owned(), about, cover.unwrap_or_default()))
    }).collect();
    all.sort_by_key(|(name, ..)| name.to_lowercase());
    all
}

/// Pictures of a montage, from its first second to its last.
fn cover_of(gpu: Option<&gpu::Shared>, p: &Project, rt: &Runtime) -> Cover {
    while gpu.is_some_and(gpu::Shared::opening) {
        std::thread::sleep(Duration::from_millis(50));
    }
    let end = template::montage_end(p, rt);
    let order = Order { hdr: true, ..Order::default() };
    let mut cover = Cover::default();
    for i in 0..PICTURES {
        let t = end.scale((i as f64 + 0.5) / PICTURES as f64);
        let plan = || order.glimpse(p, rt, t, LINES);
        let hdr = p.settings.hdr.as_ref();
        let image = match gpu {
            Some(g) => g.picture(&plan, hdr),
            None => crate::preview::display_image(&rveg_engine::run(plan()), hdr),
        };
        (cover.width, cover.height) = (image.width() as u32, image.height() as u32);
        cover.pictures.push(image.pixels().iter().flat_map(|c| [c.r(), c.g(), c.b()]).collect());
    }
    cover
}

/// The montage with empty places instead of its clips.
fn emptied(p: &Project, rt: &Runtime) -> (Project, Runtime) {
    let mut p = p.clone();
    for s in slots::all(&p, rt).into_iter().filter(|s| !s.stays && !s.empty) {
        slots::empty(&mut p, rt, &s.clips);
    }
    slots::number_cards(&mut p, rt);
    let mut rt = rt.clone();
    rt.sync_but_files(&p);
    (p, rt)
}

/// "13 clips · 0:32".
fn summary(a: &About) -> String {
    trn!("{n} clip · {length}", "{n} clips · {length}", a.places, length = length_text(Time::from_seconds(a.seconds)))
}

fn shape(a: &About) -> String {
    let tempo = a.bpm.map(|b| format!("  ·  {} BPM", decimal(b, if (b - b.round()).abs() < 0.05 { 0 } else { 1 })));
    format!("{} × {}{}", a.width, a.height, tempo.unwrap_or_default())
}

fn size_text(bytes: u64) -> String {
    let mb = bytes as f64 / 1e6;
    tr!("{n} MB", n = decimal(mb, if mb < 10.0 { 1 } else { 0 }))
}

impl Templates {
    fn load(&mut self) {
        if !std::mem::replace(&mut self.loaded, true) && self.folder.is_none() {
            // Automated checks have theirs, if they say where.
            self.folder = if user_file::kept() { Some(user_file::folder("templates")) } else { std::env::var_os("RUSTYVEG_TEMPLATES").map(PathBuf::from) };
        }
    }

    /// The panel as it goes on in another project.
    pub fn elsewhere(self) -> Templates {
        Templates { saving: None, ready: None, spots: Spots::default(), numbered: None, ..self }
    }

    /// Does something away from the interface. `waited`: what the user waits for.
    fn job(&mut self, ctx: Option<&egui::Context>, waited: Option<&'static str>, work: impl FnOnce() -> Said + Send + 'static) {
        self.working = waited.or(self.working);
        let mut work = Some(work);
        self.jobs_of(ctx, 1, move |_| work.take().expect("done once")());
    }

    /// Does `n` things there, one after another.
    fn jobs_of(&mut self, ctx: Option<&egui::Context>, n: usize, mut work: impl FnMut(usize) -> Said + Send + 'static) {
        let tx = self.channel.get_or_insert_with(channel).0.clone();
        let ctx = ctx.cloned();
        self.jobs += n;
        std::thread::spawn(move || {
            for i in 0..n {
                let _ = tx.send(work(i));
                if let Some(ctx) = &ctx {
                    ctx.request_repaint();
                }
            }
        });
    }

    fn receive(&mut self, st: &mut State) {
        while let Some(said) = self.channel.as_ref().and_then(|c| c.1.try_recv().ok()) {
            self.jobs = self.jobs.saturating_sub(1);
            let waited = !matches!(said, Said::Starter(..) | Said::Own(_) | Said::Preview(..));
            if waited {
                self.working = None;
            }
            match said {
                Said::Starter(i, lang, about, cover) if lang == i18n::language() => drop(self.cards.insert(Key::Starter(i), Card { about, cover: Pictures::new(cover) })),
                Said::Starter(..) => {}
                Said::Own(all) => {
                    self.own = all.iter().map(|a| a.0.clone()).collect();
                    self.cards.retain(|k, _| matches!(k, Key::Starter(_)));
                    self.cards.extend(all.into_iter().map(|(name, about, cover)| (Key::Own(name), Card { about, cover: Pictures::new(cover) })));
                    if let Some(Key::Own(name)) = &self.chosen
                        && !self.own.contains(name)
                    {
                        self.chosen = None;
                    }
                }
                Said::Opened(Ok((name, p))) => self.ready = Some((name, *p)),
                Said::Opened(Err(e)) => st.status = tr!("The template could not be opened: {error}", error = e),
                Said::Kept(Ok(name)) => {
                    st.status = tr!("“{name}” is in your templates", name = name);
                    self.saving = None;
                    self.page = Page::Library;
                    self.chosen = Some(Key::Own(name));
                    self.read(st.window.as_ref());
                }
                Said::Kept(Err(e)) => st.status = tr!("The template could not be saved: {error}", error = e),
                Said::Copied(Ok(path)) => st.status = tr!("Saved: {path}", path = path.display()),
                Said::Copied(Err(e)) => st.status = tr!("Save failed: {error}", error = e),
                Said::Preview(of, own, cover) => {
                    if let Some(s) = self.saving.as_mut().filter(|s| s.of == of) {
                        s.covers[usize::from(own)] = Some(Pictures::new(cover));
                    }
                }
            }
        }
    }

    /// Reads the folder of the user again.
    fn read(&mut self, ctx: Option<&egui::Context>) {
        if let Some(folder) = self.folder.clone() {
            self.job(ctx, None, move || Said::Own(list(&folder)));
        }
    }

    /// The included ones, in the language of the interface.
    fn draw_starters(&mut self, ctx: &egui::Context) {
        let lang = i18n::language();
        if self.lang == Some(lang) {
            return;
        }
        self.lang = Some(lang);
        self.cards.retain(|k, _| matches!(k, Key::Own(_)));
        let gpu = self.gpu.clone();
        // One after another: they are not worth more memory, nor more of the graphics card.
        self.jobs_of(Some(ctx), STARTERS.len(), move |i| {
            let p = STARTERS[i].build();
            let mut rt = Runtime::new(std::sync::Arc::new(rveg_engine::Registry::builtin()));
            rt.sync(&p);
            Said::Starter(i, lang, About::of(&p, &rt, i18n::tr(STARTERS[i].name)), cover_of(gpu.as_ref(), &p, &rt))
        });
    }

    /// All of them, those of the user first.
    fn keys(&self) -> Vec<Key> {
        self.own.iter().cloned().map(Key::Own).chain((0..STARTERS.len()).map(Key::Starter)).collect()
    }

    fn name(&self, key: &Key) -> String {
        match key {
            Key::Starter(i) => i18n::tr(STARTERS[*i].name).to_owned(),
            Key::Own(name) => name.clone(),
        }
    }

    /// Opens a template: the application then puts it in the project, or in a new one.
    fn take_up(&mut self, st: &State, key: Option<Key>) {
        match key {
            Some(Key::Starter(i)) => self.ready = Some((self.name(&Key::Starter(i)), STARTERS[i].build())),
            Some(Key::Own(name)) => {
                let Some(folder) = self.folder.clone() else { return };
                self.job(st.window.as_ref(), Some(tr!("Opening the template…")), move || Said::Opened(template::open(&file_of(&folder, &name), &folder.join("media")).map(|(_, p)| (name, Box::new(p)))));
            }
            None => {}
        }
    }

    // ---- Saving ----------------------------------------------------------------------------------

    fn begin(&mut self, st: &State) {
        self.load();
        self.page = Page::Montage;
        let (p, rt) = (&st.doc.project, &st.rt);
        if slots::all(p, rt).is_empty() && template::texts(p).is_empty() {
            return;
        }
        let weight = |path: &Path| std::fs::metadata(path).map(|m| m.len()).ok();
        // What was taken apart of its sounds goes with a media.
        let mut files: Vec<(Id, String, u64, bool)> = Vec::new();
        for (id, path) in template::brings(p, rt) {
            let Some(w) = weight(&path) else { continue };
            match files.iter_mut().find(|f| f.0 == id) {
                Some(f) => f.2 += w,
                None => files.push((id, p.media_item(id).map_or_else(String::new, |m| m.name.clone()), w, true)),
            }
        }
        let title = st.doc.path.as_ref().and_then(|p| p.file_stem()).map(|s| s.to_string_lossy().into_owned());
        self.saving = Some(Saving {
            name: title.unwrap_or_else(|| tr!("My template").to_owned()),
            files,
            music: remusic::music(p, rt),
            own_clips: true,
            covers: [None, None],
            asked: [false, false],
            of: st.content(),
            focused: false,
        });
        self.preview(st);
    }

    /// Asks for the cover as it is chosen, if it was not made yet.
    fn preview(&mut self, st: &State) {
        let Some(s) = &mut self.saving else { return };
        let (own, of) = (s.own_clips, s.of);
        if std::mem::replace(&mut s.asked[usize::from(own)], true) {
            return;
        }
        let (gpu, p, rt) = (self.gpu.clone(), st.doc.project.clone(), st.rt.clone());
        self.job(st.window.as_ref(), None, move || {
            let cover = if own { cover_of(gpu.as_ref(), &p, &rt) } else {
                let (p, rt) = emptied(&p, &rt);
                cover_of(gpu.as_ref(), &p, &rt)
            };
            Said::Preview(of, own, cover)
        });
    }

    fn save(&mut self, st: &State) {
        let (Some(s), Some(folder)) = (&self.saving, self.folder.clone()) else { return };
        let (own, name) = (s.own_clips, file_name(&s.name));
        let known = s.covers[usize::from(own)].as_ref().map(|c| c.cover.clone());
        let without = s.files.iter().filter(|f| !f.3).map(|f| f.0).collect();
        let (gpu, p, rt) = (self.gpu.clone(), st.doc.project.clone(), st.rt.clone());
        self.job(st.window.as_ref(), Some(tr!("Saving the template…")), move || {
            let cover = known.unwrap_or_else(|| {
                let (p, rt) = if own { (p.clone(), (*rt).clone()) } else { emptied(&p, &rt) };
                cover_of(gpu.as_ref(), &p, &rt)
            });
            let about = About::of(&p, &rt, &name);
            let made = template::make(&p, &rt, &without);
            let done = std::fs::create_dir_all(&folder).map_err(|e| e.to_string());
            Said::Kept(done.and_then(|()| template::write(&file_of(&folder, &name), &about, &made, Some(&cover))).map(|()| name))
        });
    }

    // ---- The panel -------------------------------------------------------------------------------

    fn show(&mut self, ui: &mut egui::Ui, st: &mut State) {
        self.draw_starters(ui.ctx());
        if let Some(text) = self.working {
            ui.horizontal(|ui| {
                ui.spinner();
                theme::line(ui, theme::note(text));
            });
        }
        if self.saving.is_some() {
            self.form(ui, st);
            return;
        }
        ui.horizontal(|ui| {
            theme::choice(ui, &mut self.page, &[(Page::Library, tr!("Templates"), ""), (Page::Montage, tr!("This montage"), "")]);
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                theme::help(ui, match self.page {
                    Page::Library => tr!("A template is a montage without its clips: choose one, give it your clips, and it is done.\nDouble-click: use it"),
                    Page::Montage => tr!("Click: go there · double-click: choose its file · drag a line onto another: swap their clips\nOn the timeline too: drop a clip on an empty place, or with Alt on any clip, to replace it and keep the montage"),
                });
            });
        });
        ui.add_space(4.0);
        match self.page {
            Page::Library => self.library(ui, st),
            Page::Montage => {
                let ask = self.spots.show(ui, st);
                self.spots.drawn_in(crate::windows::frame(ui.ctx()));
                match ask {
                    Some(Ask::Library) => self.page = Page::Library,
                    Some(Ask::Save) => self.begin(st),
                    None => {}
                }
            }
        }
    }

    fn library(&mut self, ui: &mut egui::Ui, st: &mut State) {
        let frame = crate::windows::frame(ui.ctx());
        if self.frame + 1 < frame {
            // Files may have been put there, or taken away.
            self.read(Some(ui.ctx()));
        }
        self.frame = frame;
        let mut used = None;
        let (low, height) = spots_ui::room(ui);
        ui.allocate_ui(vec2(ui.available_width(), height), |ui| {
            theme::scroll(ui, "templates", |ui| {
                if !self.own.is_empty() {
                    theme::section(ui, tr!("Yours"));
                    let own: Vec<Key> = self.own.iter().cloned().map(Key::Own).collect();
                    self.tiles(ui, st, own, &mut used);
                    theme::section(ui, tr!("To begin with"));
                }
                self.tiles(ui, st, (0..STARTERS.len()).map(Key::Starter).collect(), &mut used);
                if low {
                    self.library_foot(ui, st, &mut used);
                }
            });
        });
        if !low {
            self.library_foot(ui, st, &mut used);
        }
        if used.is_some() {
            self.take_up(st, used);
        }
    }

    fn library_foot(&mut self, ui: &mut egui::Ui, st: &mut State, used: &mut Option<Key>) {
        theme::buttons(ui, |ui| {
            let more = ui.add(egui::Button::new(icons::CHEVRON_DOWN).min_size(vec2(24.0, 26.0))).on_hover_text(tr!("Other ways"));
            egui::Popup::menu(&more).show(|ui| {
                if ui.button(tr!("Open a template file…")).on_hover_text(tr!("One that was given to you: it joins yours")).clicked()
                    && let Some(path) = outside::pick_file(rfd::FileDialog::new().add_filter(tr!("Rustyveg template"), &[EXTENSION]))
                {
                    st.import = Some(vec![path]);
                }
                if ui.button(tr!("Make a template of this montage…")).clicked() {
                    self.begin(st);
                }
            });
            let tip = tr!("In this project if its timeline is empty, otherwise in a new one");
            if theme::main_button(ui, self.chosen.is_some() && self.working.is_none(), tr!("Use this template")).on_hover_text(tip).clicked() {
                *used = self.chosen.clone();
            }
        });
    }

    fn tiles(&mut self, ui: &mut egui::Ui, st: &mut State, keys: Vec<Key>, used: &mut Option<Key>) {
        const UNDER: f32 = 34.0;
        ui.add_space(4.0);
        let (columns, width) = theme::columns(ui, 118.0, 210.0);
        let height = (width * 9.0 / 16.0).round();
        let now = ui.input(|i| i.time);
        for row in keys.chunks(columns) {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = theme::TILE_GAP;
                for key in row {
                    let (rect, resp) = ui.allocate_exact_size(vec2(width, height + UNDER), Sense::click());
                    if !ui.is_rect_visible(rect) {
                        continue;
                    }
                    let picture = Rect::from_min_size(rect.min, vec2(width, height));
                    let painter = ui.painter_at(rect);
                    painter.rect_filled(picture, 2.0, theme::STAGE);
                    let chosen = self.chosen.as_ref() == Some(key);
                    if resp.hovered() && self.watched.as_ref().is_none_or(|w| w.0 != *key) {
                        self.watched = Some((key.clone(), now));
                    }
                    let since = self.watched.as_ref().filter(|w| resp.hovered() && w.0 == *key).map(|w| now - w.1);
                    let name = self.name(key);
                    let card = self.cards.get_mut(key);
                    let color = if chosen || resp.hovered() { theme::BRIGHT } else { theme::TEXT };
                    let title = theme::cut(&painter, &name, theme::font(theme::SMALL), color, width - 2.0);
                    painter.galley(pos2(rect.left() + 1.0, picture.bottom() + 2.0), title, color);
                    let mut tip = name.clone();
                    if let Some(card) = card {
                        card.cover.paint(&painter.with_clip_rect(picture), picture, since);
                        let under = theme::cut(&painter, &summary(&card.about), theme::font(theme::TINY), theme::DIM, width - 2.0);
                        painter.galley(pos2(rect.left() + 1.0, picture.bottom() + 17.0), under, theme::DIM);
                        if card.about.height > card.about.width {
                            theme::badge(&painter, picture.right_top() + vec2(-3.0, 3.0), Align2::RIGHT_TOP, icons::PHONE, theme::BRIGHT);
                        }
                        if let Key::Starter(i) = key {
                            tip = format!("{tip}\n{}", i18n::tr(STARTERS[*i].about));
                        }
                        tip = format!("{tip}\n{}", shape(&card.about));
                    }
                    theme::tile_outline(&painter, picture, resp.hovered(), chosen);
                    if self.renaming.as_ref().is_some_and(|r| Key::Own(r.0.clone()) == *key) {
                        self.rename_box(ui, st, Rect::from_min_size(pos2(rect.left(), picture.bottom() + 1.0), vec2(width, 20.0)));
                        continue;
                    }
                    let resp = resp.on_hover_text(tip);
                    if resp.clicked() {
                        self.chosen = Some(key.clone());
                    }
                    if resp.double_clicked() && self.working.is_none() {
                        *used = Some(key.clone());
                    }
                    if resp.secondary_clicked() {
                        self.chosen = Some(key.clone());
                    }
                    resp.context_menu(|ui| self.menu(ui, st, key, used));
                }
            });
            ui.add_space(4.0);
        }
    }

    fn menu(&mut self, ui: &mut egui::Ui, st: &mut State, key: &Key, used: &mut Option<Key>) {
        if ui.button(tr!("Use this template")).clicked() {
            *used = Some(key.clone());
            ui.close();
        }
        let (Key::Own(name), Some(folder)) = (key, self.folder.clone()) else { return };
        let path = file_of(&folder, name);
        if ui.button(tr!("Rename")).clicked() {
            self.renaming = Some((name.clone(), name.clone(), false));
            ui.close();
        }
        ui.separator();
        if ui.button(tr!("Save a copy…")).on_hover_text(tr!("A single file, to give to someone: everything it needs is in it")).clicked() {
            let dialog = rfd::FileDialog::new().add_filter(tr!("Rustyveg template"), &[EXTENSION]).set_file_name(format!("{name}.{EXTENSION}"));
            if let Some(to) = outside::save_file(dialog, EXTENSION).filter(|to| *to != path) {
                self.job(Some(ui.ctx()), Some(tr!("Saving the template…")), move || Said::Copied(copy(&path, &to).map(|()| to)));
            }
            ui.close();
        } else if ui.button(tr!("Show in File Explorer")).clicked() {
            outside::show_in_explorer(&path);
            ui.close();
        }
        ui.separator();
        ui.menu_button(tr!("Delete"), |ui| {
            ui.label(theme::note(tr!("For good. The projects made with it stay as they are.")));
            if ui.button(tr!("Delete “{name}”", name = name)).clicked() {
                st.status = match std::fs::remove_file(file_of(&folder, name)) {
                    Ok(()) => tr!("Template deleted: {name}", name = name),
                    Err(e) => tr!("The template could not be deleted: {error}", error = e),
                };
                self.read(Some(ui.ctx()));
                ui.close();
            }
        });
    }

    fn rename_box(&mut self, ui: &mut egui::Ui, st: &mut State, rect: Rect) {
        let (Some((old, typed, focused)), Some(folder)) = (&mut self.renaming, self.folder.clone()) else { return };
        let resp = ui.put(rect, egui::TextEdit::singleline(typed).margin(egui::Margin::symmetric(3, 1)));
        if !std::mem::replace(focused, true) {
            resp.request_focus();
        }
        if !resp.lost_focus() {
            return;
        }
        let (old, new) = (old.clone(), file_name(typed));
        self.renaming = None;
        if ui.input(|i| i.key_pressed(egui::Key::Escape)) || new == old {
            return;
        }
        let to = file_of(&folder, &new);
        // Only its capitals may change.
        if to.exists() && new.to_lowercase() != old.to_lowercase() {
            st.status = tr!("“{name}” is the name of another template", name = new);
            return;
        }
        match std::fs::rename(file_of(&folder, &old), to) {
            Ok(()) => {
                self.chosen = Some(Key::Own(new));
                self.read(Some(ui.ctx()));
            }
            Err(e) => st.status = tr!("The template could not be renamed: {error}", error = e),
        }
    }

    /// What is to be saved: its name, its cover, the files that go with it.
    fn form(&mut self, ui: &mut egui::Ui, st: &mut State) {
        let Some(s) = &mut self.saving else { return };
        let working = self.working.is_some();
        // To be saved, to be left.
        let (mut save, mut cancel) = (false, false);
        let mut foot = |ui: &mut egui::Ui, name: &str, entered: bool| {
            let named = !name.trim().is_empty();
            theme::buttons(ui, |ui| {
                save = theme::main_button(ui, named && !working, tr!("Save")).clicked() || entered && named && !working;
                cancel = theme::other_button(ui, tr!("Cancel")).clicked();
            });
        };
        let taken = self.folder.as_ref().is_some_and(|f| !s.name.trim().is_empty() && file_of(f, &file_name(&s.name)).exists());
        let (low, height) = spots_ui::room(ui);
        let (before, mut entered) = (s.own_clips, false);
        ui.allocate_ui(vec2(ui.available_width(), height), |ui| {
            theme::scroll(ui, "template form", |ui| {
                theme::section(ui, tr!("A template of this montage"));
                ui.add_space(4.0);
                let width = ui.available_width().min(300.0);
                let (room, _) = ui.allocate_exact_size(vec2(ui.available_width(), (width * 9.0 / 16.0).round()), Sense::hover());
                let picture = Rect::from_center_size(room.center(), vec2(width, room.height()));
                ui.painter().rect_filled(picture, theme::ROUND, theme::STAGE);
                match &mut s.covers[usize::from(s.own_clips)] {
                    Some(c) => c.paint(&ui.painter_at(picture), picture, Some(ui.input(|i| i.time))),
                    None => ui.put(Rect::from_center_size(picture.center(), vec2(24.0, 24.0)), egui::Spinner::new()).surrender_focus(),
                }
                ui.add_space(6.0);
                ui.label(theme::note(tr!("Name")));
                let field = ui.add(egui::TextEdit::singleline(&mut s.name).desired_width(ui.available_width()).margin(egui::Margin::symmetric(6, 3)));
                if !std::mem::replace(&mut s.focused, true) {
                    field.request_focus();
                }
                entered = field.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                if taken {
                    ui.label(theme::warning(tr!("A template of this name exists: it will be replaced")));
                }
                ui.checkbox(&mut s.own_clips, tr!("My clips on its cover")).on_hover_text(tr!("Small pictures of this montage. Otherwise, its empty places"));
                ui.add_space(2.0);
                ui.label(theme::note(tr!("Your clips are not in it: only their places, with the cuts, speed, effects and transitions.")));
                if !s.files.is_empty() {
                    ui.add_space(4.0);
                    theme::section(ui, tr!("Files that go with it"));
                    for (id, name, weight, on) in &mut s.files {
                        ui.horizontal(|ui| {
                            ui.checkbox(on, "");
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                ui.label(theme::note(size_text(*weight)));
                                ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                                    let icon = if s.music == Some(*id) { icons::MUSIC } else { icons::FILM };
                                    theme::line(ui, egui::RichText::new(icons::with(icon, &*name)).color(if *on { theme::TEXT } else { theme::FAINT }));
                                });
                            });
                        });
                    }
                    if s.files.iter().any(|f| Some(f.0) == s.music) {
                        let with = s.files.iter().any(|f| Some(f.0) == s.music && f.3);
                        ui.label(theme::note(if with { tr!("Before you give it to someone, make sure you have the right to share the music.") } else { tr!("A metronome keeps the tempo of the music, for the one that takes its place.") }));
                    }
                    let total: u64 = s.files.iter().filter(|f| f.3).map(|f| f.2).sum();
                    ui.label(theme::note(tr!("In all: {size}", size = size_text(total))));
                }
                if low {
                    foot(ui, &s.name, entered);
                }
            });
        });
        if !low {
            foot(ui, &s.name, entered);
        }
        if before != s.own_clips {
            self.preview(st);
        }
        if save {
            self.save(st);
        } else if cancel {
            self.saving = None;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rveg_engine::Document;

    /// A folder of its own for a test.
    fn folder(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("rustyveg-templates-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    fn wait(st: &mut State) {
        let ctx = egui::Context::default();
        for _ in 0..12_000 {
            poll(st, &ctx);
            if !busy(st) {
                return;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        panic!("still busy: {}", st.status);
    }

    /// A template of the editor in an open project, where the places are filled with colors.
    fn montage(which: usize) -> State {
        let mut st = State::new(Document::new(STARTERS[which].build()));
        st.sync_runtime();
        st
    }

    #[test]
    fn a_montage_is_saved_and_used_again() {
        let dir = folder("saved");
        let mut st = montage(1);
        st.templates.folder = Some(dir.clone());
        automate(&mut st, "save=Mon_short");
        wait(&mut st);
        assert_eq!((st.templates.own.clone(), st.templates.chosen.clone()), (vec!["Mon short".to_owned()], Some(Key::Own("Mon short".into()))), "{}", st.status);
        let card = &st.templates.cards[&Key::Own("Mon short".into())];
        let places = slots::all(&st.doc.project, &st.rt).len();
        assert_eq!((card.about.places, card.cover.cover.pictures.len(), card.about.height), (places, PICTURES, 1920));
        // Used: handed to the application, whole.
        automate(&mut st, "use=0");
        while st.templates.ready.is_none() {
            let mut t = std::mem::take(&mut st.templates);
            t.receive(&mut st);
            st.templates = t;
        }
        let (name, p) = st.templates.ready.take().expect("opened");
        assert_eq!((name.as_str(), slots::all(&p, &st.rt).len()), ("Mon short", places));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_file_joins_the_others_once() {
        let (dir, other) = (folder("kept"), folder("given"));
        std::fs::create_dir_all(&other).unwrap();
        let p = STARTERS[3].build();
        let rt = Runtime::new(Default::default());
        let made = template::make(&p, &rt, &Default::default());
        let write = |name: &str, about: &str| {
            let path = other.join(name);
            template::write(&path, &About::of(&p, &rt, about), &made, None).unwrap();
            path
        };
        let (a, b) = (write("Beats.rvegt", "one"), write("beats2.rvegt", "another one"));
        assert_eq!(keep(&dir, &a).unwrap(), "Beats");
        assert_eq!(keep(&dir, &a).unwrap(), "Beats", "the same file");
        std::fs::rename(&b, &a).unwrap();
        assert_eq!(keep(&dir, &a).unwrap(), "Beats (2)", "another one of the same name");
        assert_eq!(list(&dir).iter().map(|l| l.0.as_str()).collect::<Vec<_>>(), ["Beats", "Beats (2)"]);
        // Something else, renamed.
        std::fs::write(&a, "not a template").unwrap();
        assert!(keep(&dir, &a).is_err() && list(&dir).len() == 2);
        assert!(is_template(Path::new("x/Y.RVEGT")) && !is_template(Path::new("x/y.rveg")));
        std::fs::remove_dir_all(dir).unwrap();
        std::fs::remove_dir_all(other).unwrap();
    }

    #[test]
    fn places_are_emptied_swapped_and_moved() {
        let Some(tools) = rveg_media::tools() else { return };
        let dir = folder("films");
        std::fs::create_dir_all(&dir).unwrap();
        let mut st = montage(3);
        let film = |st: &mut State, name: &str, seconds: &str| {
            let path = dir.join(name);
            let made = rveg_media::command(&tools.ffmpeg).args(["-v", "error", "-y", "-f", "lavfi", "-i", "color=red:s=64x36:r=30", "-t", seconds]).arg(&path).status();
            assert!(made.is_ok_and(|s| s.success()));
            let id = st.doc.project.add_media(name, rveg_engine::MediaSource::File { path });
            st.doc.touch();
            st.sync_runtime();
            id
        };
        let (a, b) = (film(&mut st, "a.mp4", "3"), film(&mut st, "b.mp4", "0.3"));
        let shows = |st: &State, n: usize| slots::all(&st.doc.project, &st.rt)[n].media;
        let first = slots::all(&st.doc.project, &st.rt)[0].clips[0];
        assert!(spots_ui::is_card(&st.doc.project, first));
        assert!(spots_ui::replace(&mut st, first, &[rveg_engine::pieces::Piece::whole(a), rveg_engine::pieces::Piece::whole(b)]));
        // The second one took the next empty place.
        assert_eq!((shows(&st, 0), shows(&st, 1)), (a, b), "{}", st.status);
        assert_eq!(st.doc.undo().as_deref(), Some("Fill the montage"), "one step");
        assert!(spots_ui::is_card(&st.doc.project, first));
        st.doc.redo();
        // Swapped with an empty one, then taken out.
        spots_ui::automate(&mut st, "swap", "0-3");
        assert_eq!((shows(&st, 1), shows(&st, 3)), (b, a), "{:?}", st.status);
        assert!(spots_ui::is_card(&st.doc.project, first) && slots::all(&st.doc.project, &st.rt)[0].empty);
        spots_ui::automate(&mut st, "empty", "1");
        let filled = |st: &State| slots::all(&st.doc.project, &st.rt).iter().filter(|s| !s.empty).map(|s| s.media).collect::<Vec<_>>();
        assert_eq!(filled(&st), [a]);
        // Files that arrive: the first one where it was dropped, the next ones in the empty places.
        let last = slots::all(&st.doc.project, &st.rt)[3].clips.clone();
        spots_ui::receive(&mut st, &[b, a], &spots_ui::To::Place(last));
        assert_eq!((shows(&st, 3), shows(&st, 0)), (b, a));
        // Part of the template from now on: no longer among those to be replaced.
        spots_ui::automate(&mut st, "keep", "0");
        assert!(slots::all(&st.doc.project, &st.rt)[0].stays);
        std::fs::remove_dir_all(dir).unwrap();
    }
}
