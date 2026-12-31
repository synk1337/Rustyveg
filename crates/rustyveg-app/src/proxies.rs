//! The proxies of the project's videos: which ones to make, the thread that makes them, one at a
//! time, and their folder, `%LOCALAPPDATA%\Rustyveg\proxies` (`RUSTYVEG_PROXIES` replaces it).
//!
//! By default the heavy videos get one as soon as they join the project
//! ([`rveg_media::proxy::heavy`]). The clips on the timeline go first. A proxy already made for a
//! file is found again, whatever the project; one that was interrupted goes on where it stopped.
//! The folder keeps within the space allowed: the proxies unused for the longest go first, and
//! the disk always keeps some room.
//!
//! What a proxy is and how it is read: [`rveg_media::proxy`]. When it stands for its video:
//! [`crate::preview`]. Automated checks make none, unless `RUSTYVEG_PROXIES` is set.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Condvar, Mutex, Weak};
use std::time::{Duration, Instant, SystemTime};

use eframe::egui;
use rveg_core::i18n::{n_, tr};
use rveg_core::{tr, trn};
use rveg_engine::{Id, Project, Runtime};
use rveg_media::proxy::{self, Pace};
use rveg_media::{FfmpegVideo, Proxy};

use crate::theme;
use crate::update::Updater;

/// Room the disk always keeps.
const SPARE: u64 = 8 << 30;
/// Time between two looks at the room left while a proxy is made (and two steps of its bar).
const LOOK: Duration = Duration::from_millis(500);
/// Playback that starts has the computer for itself this long, to take its lead.
const LEAD: Duration = Duration::from_millis(1500);

/// Which videos get a proxy.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Wanted {
    #[default]
    Heavy,
    All,
    /// Those the user asks for.
    Asked,
    /// None, and those already made are not used.
    Never,
}

impl Wanted {
    pub const ALL: [Wanted; 4] = [Wanted::Heavy, Wanted::All, Wanted::Asked, Wanted::Never];

    fn label(self) -> &'static str {
        tr(match self {
            Wanted::Heavy => n_("For heavy videos"),
            Wanted::All => n_("For all videos"),
            Wanted::Asked => n_("Only when I ask"),
            Wanted::Never => n_("Never use them"),
        })
    }

    fn about(self) -> &'static str {
        tr(match self {
            Wanted::Heavy => n_("Larger than Full HD, more than 60 frames per second, HEVC, AV1, VP9 or 10 bits"),
            Wanted::All => n_("Jumps and backward playback are immediate in every video; takes more space"),
            Wanted::Asked => n_("Right-click a video in Project media, then “Make a proxy”"),
            Wanted::Never => n_("The preview always reads the original files"),
        })
    }
}

/// Where the proxy of a video stands.
#[derive(Clone, Debug)]
pub enum Status {
    /// Not looked for yet.
    Looking,
    None,
    Waiting,
    Making(Arc<Proxy>),
    Ready(Arc<Proxy>),
    Failed(String),
}

struct Known {
    video: Weak<FfmpegVideo>,
    status: Status,
    /// Asked for by hand; or refused (deleted by hand), until the project is opened again.
    asked: bool,
    refused: bool,
}

/// A proxy to make: the address of its video, which names it while it is open.
#[derive(Clone)]
struct Job {
    key: usize,
    video: Arc<FfmpegVideo>,
}

#[derive(Default)]
struct Queue {
    looks: Vec<Job>,
    makes: Vec<Job>,
    quit: bool,
}

struct Shared {
    dir: PathBuf,
    queue: Mutex<Queue>,
    cv: Condvar,
    /// Space allowed, space taken (bytes).
    limit: AtomicU64,
    used: AtomicU64,
    /// Playback is starting: the making waits.
    hold: AtomicBool,
    /// Proxies open in this editor: never thrown away.
    open: Mutex<HashSet<PathBuf>>,
}

enum News {
    /// A proxy found, complete, or none.
    Looked(usize, Option<Arc<Proxy>>),
    Started(usize, Arc<Proxy>),
    Made(usize, Result<Arc<Proxy>, String>),
}

pub struct Proxies {
    shared: Option<Arc<Shared>>,
    news: Receiver<News>,
    tx: Sender<News>,
    known: HashMap<usize, Known>,
    /// The threads are started with the first video.
    started: bool,
    /// [`Wanted::Never`].
    off: bool,
    /// Playback in progress, since when.
    playing: Option<Instant>,
}

/// Space the decoded sounds may take: about thirty hours of stereo.
const SOUNDS: u64 = 20 << 30;

/// From now on, the sounds once decoded are kept in `%LOCALAPPDATA%\Rustyveg\sounds`
/// (`RUSTYVEG_SOUNDS` replaces it): a project opens again without decoding them.
pub fn keep_sounds() {
    if let Some(dir) = folder("sounds", "RUSTYVEG_SOUNDS") {
        rveg_media::keep_sounds_in(dir, SOUNDS);
    }
}

/// Folder `name` of what can be made again, that the variable `var` replaces; `None` during
/// automated checks, unless it is set.
pub(crate) fn folder(name: &str, var: &str) -> Option<PathBuf> {
    if let Some(dir) = std::env::var_os(var).filter(|d| !d.is_empty()) {
        return Some(PathBuf::from(dir));
    }
    if !crate::user_file::kept() {
        return None;
    }
    let base = std::env::var_os("LOCALAPPDATA").map(PathBuf::from).unwrap_or_else(std::env::temp_dir);
    Some(base.join("Rustyveg").join(name))
}

/// The proxies of the folder, unfinished ones included: path, size, last use; oldest first.
fn files(dir: &Path) -> Vec<(PathBuf, u64, SystemTime)> {
    let ours = |p: &Path| p.extension().is_some_and(|e| e.to_string_lossy().starts_with(proxy::EXTENSION));
    let mut list: Vec<_> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|f| ours(&f.path()))
        .filter_map(|f| {
            let m = f.metadata().ok()?;
            Some((f.path(), m.len(), m.modified().ok()?))
        })
        .collect();
    list.sort_by_key(|f| f.2);
    list
}

/// Throws away the proxies unused for the longest until the folder takes no more than `limit`,
/// except those in `open`. Returns the space still taken.
fn trim(dir: &Path, limit: u64, open: &HashSet<PathBuf>) -> u64 {
    let list = files(dir);
    let mut used: u64 = list.iter().map(|f| f.1).sum();
    for (path, size, _) in list {
        if used <= limit {
            break;
        }
        if !open.contains(&path) && std::fs::remove_file(&path).is_ok() {
            used -= size;
        }
    }
    used
}

impl Shared {
    fn queue(&self) -> std::sync::MutexGuard<'_, Queue> {
        self.queue.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn open(&self) -> std::sync::MutexGuard<'_, HashSet<PathBuf>> {
        self.open.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn path_for(&self, video: &FfmpegVideo) -> Option<PathBuf> {
        proxy::name_for(video.path(), video.info()).map(|n| self.dir.join(n))
    }

    /// The finished proxy of a video, noted as used today.
    fn look(&self, video: &FfmpegVideo) -> Option<Arc<Proxy>> {
        let path = self.path_for(video)?;
        let found = Proxy::open(&path, video.info()).filter(Proxy::is_complete)?;
        if let Ok(f) = std::fs::File::options().write(true).open(&path) {
            let _ = f.set_modified(SystemTime::now());
        }
        self.open().insert(path);
        Some(Arc::new(found))
    }

    fn trim(&self) -> u64 {
        let open = self.open().clone();
        let used = trim(&self.dir, self.limit.load(Ordering::Relaxed), &open);
        self.used.store(used, Ordering::Relaxed);
        used
    }

    /// Makes the proxy of a video. `None`: stopped, or made by another editor meanwhile.
    fn make(&self, job: &Job, tx: &Sender<News>, ctx: &egui::Context) -> Option<Result<Arc<Proxy>, String>> {
        let failed = |e: std::io::Error| tr!("the proxy could not be written ({error})", error = e);
        if let Some(done) = self.look(&job.video) {
            return Some(Ok(done));
        }
        let to = self.path_for(&job.video)?;
        if let Err(e) = std::fs::create_dir_all(&self.dir) {
            return Some(Err(failed(e)));
        }
        // What is being made is not thrown away to make room for itself.
        let part = proxy::part_of(&to);
        self.open().insert(part.clone());
        let before = self.trim() - std::fs::metadata(&part).map_or(0, |m| m.len());
        let making = std::cell::RefCell::new(None::<Arc<Proxy>>);
        let mut looked: Option<Instant> = None;
        let mut full = false;
        let started = |p: Arc<Proxy>| {
            *making.borrow_mut() = Some(p.clone());
            let _ = tx.send(News::Started(job.key, p));
            ctx.request_repaint();
        };
        let made = proxy::make(job.video.path(), job.video.info(), &to, started, || {
            loop {
                let q = self.queue();
                if q.quit || !q.makes.iter().any(|j| j.key == job.key) {
                    return Pace::Stop;
                }
                drop(q);
                if !self.hold.load(Ordering::Relaxed) {
                    break;
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            if looked.is_none_or(|t| t.elapsed() > LOOK) {
                looked = Some(Instant::now());
                let used = before + making.borrow().as_ref().map_or(0, |p| p.bytes());
                self.used.store(used, Ordering::Relaxed);
                full = used > self.limit.load(Ordering::Relaxed) || rveg_media::free_space(&self.dir).is_some_and(|f| f < SPARE);
                ctx.request_repaint();
            }
            if full { Pace::Stop } else { Pace::Go }
        });
        self.open().remove(&part);
        let result = match made {
            Ok(Some(p)) => {
                self.open().insert(to);
                Some(Ok(p))
            }
            Ok(None) if full => {
                let _ = std::fs::remove_file(&part);
                Some(Err(tr!("no room left for proxies").to_owned()))
            }
            Ok(None) => None,
            Err(e) => Some(Err(e)),
        };
        self.trim();
        result
    }
}

/// Looks for the proxies already made; then, for `makes`, makes the missing ones.
fn work(shared: &Shared, tx: &Sender<News>, ctx: &egui::Context, makes: bool) {
    loop {
        let job = {
            let mut q = shared.queue();
            loop {
                if q.quit {
                    return;
                }
                let next = if makes { q.makes.first().cloned() } else { (!q.looks.is_empty()).then(|| q.looks.remove(0)) };
                if let Some(job) = next {
                    break job;
                }
                q = shared.cv.wait(q).unwrap_or_else(|e| e.into_inner());
            }
        };
        let news = if makes {
            match shared.make(&job, tx, ctx) {
                Some(made) => News::Made(job.key, made),
                None => {
                    // Taken by another editor: looked at again a little later.
                    std::thread::sleep(Duration::from_millis(500));
                    continue;
                }
            }
        } else {
            News::Looked(job.key, shared.look(&job.video))
        };
        // Told before the job leaves the queue: it is not asked for again meanwhile.
        if tx.send(news).is_err() {
            return;
        }
        if makes {
            shared.queue().makes.retain(|j| j.key != job.key);
        }
        ctx.request_repaint();
    }
}

impl Default for Proxies {
    fn default() -> Proxies {
        Proxies::new(folder("proxies", "RUSTYVEG_PROXIES"))
    }
}

impl Proxies {
    fn new(dir: Option<PathBuf>) -> Proxies {
        let (tx, news) = channel();
        let shared = dir.map(|dir| Arc::new(Shared { dir, queue: Mutex::default(), cv: Condvar::new(), limit: AtomicU64::new(u64::MAX), used: AtomicU64::new(0), hold: AtomicBool::new(false), open: Mutex::default() }));
        Proxies { shared, news, tx, known: HashMap::new(), started: false, off: false, playing: None }
    }

    fn start(&mut self, ctx: &egui::Context) {
        let Some(shared) = self.shared.as_ref().filter(|_| !self.started) else { return };
        self.started = true;
        for (name, makes) in [("proxies found", false), ("proxies made", true)] {
            let (shared, tx, ctx) = (shared.clone(), self.tx.clone(), ctx.clone());
            let _ = std::thread::Builder::new().name(name.into()).spawn(move || {
                if !makes {
                    shared.trim();
                }
                work(&shared, &tx, &ctx, makes);
            });
        }
    }

    /// The project plays or not; once per displayed frame.
    pub fn give_way(&mut self, playing: bool) {
        self.playing = playing.then(|| self.playing.unwrap_or_else(Instant::now));
        if let Some(s) = &self.shared {
            s.hold.store(self.playing.is_some_and(|t| t.elapsed() < LEAD), Ordering::Relaxed);
        }
    }

    /// Follows the videos of the project; once per displayed frame.
    pub fn tick(&mut self, ctx: &egui::Context, project: &Project, rt: &Runtime, wanted: Wanted, limit_gb: u32) {
        let Some(shared) = self.shared.clone() else { return };
        shared.limit.store(u64::from(limit_gb) << 30, Ordering::Relaxed);
        self.off = wanted == Wanted::Never;
        while let Ok(news) = self.news.try_recv() {
            let (key, status) = match news {
                News::Looked(key, Some(p)) => (key, Status::Ready(p)),
                News::Looked(key, None) => (key, Status::None),
                News::Started(key, p) => (key, Status::Making(p)),
                News::Made(key, Ok(p)) => (key, Status::Ready(p)),
                News::Made(key, Err(e)) => (key, Status::Failed(e)),
            };
            if let Some(k) = self.known.get_mut(&key) {
                k.status = status;
            }
        }
        self.known.retain(|_, k| k.video.strong_count() > 0);

        // The clips on the timeline first, and those of the timelines that are on it: all the cameras of
        // a multicam clip play at once.
        let mut on_timeline: HashSet<Id> = project.video_tracks.iter().flat_map(|t| &t.events).map(|e| e.media).collect();
        let mut inside: Vec<Id> = if project.timelines.is_empty() { Vec::new() } else { on_timeline.iter().copied().collect() };
        while let Some(id) = inside.pop() {
            for m in project.timeline(id).into_iter().flat_map(|t| t.video).flat_map(|t| &t.events).map(|e| e.media) {
                if on_timeline.insert(m) {
                    inside.push(m);
                }
            }
        }
        let mut videos: Vec<(bool, &Arc<FfmpegVideo>)> = project.media.iter().filter_map(|m| Some((!on_timeline.contains(&m.id), rt.decoder(m.id)?))).filter(|(_, v)| proxy::suits(v.info())).collect();
        videos.sort_by_key(|(after, _)| *after);
        let (mut looks, mut makes) = (Vec::new(), Vec::new());
        for (_, video) in videos {
            let key = Arc::as_ptr(video) as usize;
            let k = self.known.entry(key).or_insert_with(|| {
                looks.push(Job { key, video: video.clone() });
                Known { video: Arc::downgrade(video), status: Status::Looking, asked: false, refused: false }
            });
            let proxy = match &k.status {
                Status::Ready(p) | Status::Making(p) if wanted != Wanted::Never => Some(p.clone()),
                _ => None,
            };
            let given = video.proxy();
            if given.as_ref().map(Arc::as_ptr) != proxy.as_ref().map(Arc::as_ptr) {
                video.set_proxy(proxy);
            }
            let make = k.asked || match wanted {
                Wanted::Heavy => proxy::heavy(video.info()),
                Wanted::All => true,
                Wanted::Asked | Wanted::Never => false,
            };
            match k.status {
                Status::None | Status::Waiting | Status::Making(_) if make && !k.refused && wanted != Wanted::Never => {
                    if matches!(k.status, Status::None) {
                        k.status = Status::Waiting;
                    }
                    makes.push(Job { key, video: video.clone() });
                }
                Status::Waiting | Status::Making(_) => k.status = Status::None,
                _ => {}
            }
        }
        if !looks.is_empty() {
            self.start(ctx);
        }
        let mut q = shared.queue();
        let same = q.makes.iter().map(|j| j.key).eq(makes.iter().map(|j| j.key));
        if !looks.is_empty() || !same {
            q.looks.extend(looks);
            q.makes = makes;
            shared.cv.notify_all();
        }
    }

    /// Where the proxy of media `id` stands; `None`: not a video that can have one, or they are
    /// not used.
    pub fn status(&self, rt: &Runtime, id: Id) -> Option<&Status> {
        self.known.get(&(Arc::as_ptr(rt.decoder(id)?) as usize)).map(|k| &k.status).filter(|_| !self.off)
    }

    /// Makes the proxy of media `id`, whatever the setting.
    pub fn ask(&mut self, rt: &Runtime, id: Id) {
        if let Some(k) = rt.decoder(id).and_then(|v| self.known.get_mut(&(Arc::as_ptr(v) as usize))) {
            (k.asked, k.refused) = (true, false);
            if matches!(k.status, Status::Failed(_)) {
                k.status = Status::None;
            }
        }
    }

    /// Deletes the proxy of media `id`, or stops making it.
    pub fn delete(&mut self, rt: &Runtime, id: Id) {
        let (Some(video), Some(shared)) = (rt.decoder(id), &self.shared) else { return };
        let Some(k) = self.known.get_mut(&(Arc::as_ptr(video) as usize)) else { return };
        (k.asked, k.refused) = (false, true);
        k.status = Status::None;
        video.set_proxy(None);
        if let Some(path) = shared.path_for(video) {
            shared.queue().makes.retain(|j| j.key != Arc::as_ptr(video) as usize);
            shared.open().remove(&path);
            let _ = std::fs::remove_file(path);
            shared.used.store(files(&shared.dir).iter().map(|f| f.1).sum(), Ordering::Relaxed);
        }
    }

    /// Deletes every proxy of the folder; those of the project are not made again until it is
    /// opened again, or asked for.
    fn delete_all(&mut self) {
        let Some(shared) = &self.shared else { return };
        shared.queue().makes.clear();
        for k in self.known.values_mut() {
            (k.asked, k.refused) = (false, true);
            k.status = Status::None;
            if let Some(v) = k.video.upgrade() {
                v.set_proxy(None);
            }
        }
        shared.open().clear();
        for (path, ..) in files(&shared.dir) {
            let _ = std::fs::remove_file(path);
        }
        shared.used.store(files(&shared.dir).iter().map(|f| f.1).sum(), Ordering::Relaxed);
    }

    /// Proxies left to make, and how far they are together (0 to 1): each counts for the frames of
    /// its video.
    pub fn progress(&self) -> Option<(usize, f32)> {
        let (mut left, mut frames, mut done) = (0, 0.0, 0.0);
        for k in self.known.values() {
            let part = match &k.status {
                Status::Waiting => 0.0,
                Status::Making(p) => p.progress(),
                _ => continue,
            };
            let n = k.video.upgrade().map_or(0, |v| v.info().frame_count()).max(1) as f32;
            left += 1;
            frames += n;
            done += n * part;
        }
        (left > 0).then(|| (left, done / frames))
    }

    /// Automated checks: proxies are on their way.
    pub fn busy(&self) -> bool {
        self.known.values().any(|k| matches!(k.status, Status::Looking | Status::Waiting | Status::Making(_)))
    }

    /// View → Proxies: which videos get one, and the space they take.
    pub fn menu(&mut self, ui: &mut egui::Ui, prefs: &mut Updater) {
        ui.set_max_width(320.0);
        // Menus stretch their lines from edge to edge, and their buttons have no frame.
        ui.reset_style();
        ui.with_layout(egui::Layout::top_down(egui::Align::Min), |ui| self.settings(ui, prefs));
    }

    fn settings(&mut self, ui: &mut egui::Ui, prefs: &mut Updater) {
        ui.add(egui::Label::new(theme::note(tr!("Light copies of the videos: playback, jumps and backward playback are immediate. At rest and in exports, the original files are shown."))).wrap());
        ui.add_space(2.0);
        let before = prefs.prefs().proxies;
        for w in Wanted::ALL {
            if ui.radio(before == w, w.label()).on_hover_text(w.about()).clicked() && before != w {
                prefs.set_proxies(w);
            }
        }
        ui.separator();
        let mut gb = prefs.prefs().proxy_gb;
        ui.horizontal(|ui| {
            ui.label(tr!("Space at most"));
            let slider = crate::grip::slider_log(ui, true, &mut gb, 5..=1000, |s| s.suffix(format!(" {}", tr!("GB"))))
                .on_hover_text(tr!("When it is reached, the proxies unused for the longest are deleted"));
            if slider.changed() || slider.drag_stopped() {
                prefs.set_proxy_gb(gb, !slider.dragged());
            }
        });
        let used = self.shared.as_ref().map_or(0, |s| s.used.load(Ordering::Relaxed));
        ui.horizontal(|ui| {
            // The height of the button, for the text before it.
            ui.set_min_height(26.0);
            ui.label(theme::note(tr!("Used: {size} GB", size = rveg_core::i18n::decimal(used as f64 / (1u64 << 30) as f64, 1))));
            if used > 0 && theme::other_button(ui, tr!("Delete all")).on_hover_text(tr!("They can be made again at any time: no original file is touched")).clicked() {
                self.delete_all();
            }
        });
        if let Some((left, done)) = self.progress() {
            ui.label(theme::note(trn!("Making {n} proxy: {percent}%", "Making {n} proxies: {percent}%", left, percent = (done * 100.0) as u32)));
        }
        ui.separator();
        let used = rveg_media::kept_sounds();
        ui.horizontal(|ui| {
            ui.set_min_height(26.0);
            let size = rveg_core::i18n::decimal(used as f64 / (1u64 << 30) as f64, 1);
            ui.label(theme::note(tr!("Decoded sounds: {size} GB", size = size)))
                .on_hover_text(tr!("The sounds of the media, decoded once and for all: projects open faster and take little memory. {n} GB at most, those unused for the longest are deleted.", n = SOUNDS >> 30));
            if used > 0 && theme::other_button(ui, tr!("Delete")).on_hover_text(tr!("Except those of the open project. They are decoded again when needed.")).clicked() {
                rveg_media::forget_sounds();
            }
        });
    }
}

impl Drop for Proxies {
    fn drop(&mut self) {
        if let Some(s) = &self.shared {
            s.queue().quit = true;
            s.cv.notify_all();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Folder(PathBuf);

    impl Folder {
        fn new(name: &str) -> Folder {
            let dir = std::env::temp_dir().join(format!("rustyveg-proxies-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            Folder(dir)
        }
    }

    impl Drop for Folder {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn the_oldest_proxies_go_first_but_not_those_in_use() {
        let dir = Folder::new("trim");
        let put = |name: &str, age: u64| {
            let path = dir.0.join(name);
            std::fs::write(&path, [0u8; 100]).unwrap();
            std::fs::File::options().write(true).open(&path).unwrap().set_modified(SystemTime::now() - Duration::from_secs(age)).unwrap();
            path
        };
        let (old, open, recent) = (put("a.rvproxy", 300), put("b.rvproxy", 400), put("c.rvproxy", 10));
        let other = put("notes.txt", 900);
        let in_use = HashSet::from([open.clone()]);
        assert_eq!(trim(&dir.0, 1000, &in_use), 300, "within the limit: nothing goes");
        assert_eq!(trim(&dir.0, 250, &in_use), 200);
        assert!(!old.exists() && open.exists() && recent.exists());
        assert_eq!(trim(&dir.0, 0, &in_use), 100);
        assert!(open.exists() && !recent.exists() && other.exists(), "only proxies are ours");
    }

    #[test]
    fn the_folder_knows_its_free_space() {
        if cfg!(windows) {
            assert!(rveg_media::free_space(&std::env::temp_dir()).is_some_and(|f| f > 0));
        }
    }

    /// Follows the project until nothing is on its way.
    fn settle(p: &mut Proxies, project: &Project, rt: &Runtime, wanted: Wanted) {
        let ctx = egui::Context::default();
        let start = Instant::now();
        loop {
            p.tick(&ctx, project, rt, wanted, 50);
            if !p.busy() {
                return;
            }
            assert!(start.elapsed() < Duration::from_secs(60), "too long");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    fn a_video_gets_its_proxy_finds_it_again_and_loses_it_on_demand() {
        let Some(tools) = rveg_media::tools() else { return };
        let dir = Folder::new("made");
        let film = dir.0.join("film.mp4");
        let ok = rveg_media::command(&tools.ffmpeg)
            .args(["-v", "error", "-y", "-f", "lavfi", "-i", "testsrc2=s=320x180:r=120:d=0.5", "-c:v", "libx264", "-pix_fmt", "yuv420p"])
            .arg(&film)
            .status()
            .unwrap();
        assert!(ok.success());
        let mut project = Project::default();
        let id = project.add_media("film", rveg_engine::MediaSource::File { path: film });
        let rt = Runtime::for_project(&project);
        let video = rt.decoder(id).unwrap().clone();
        let folder = dir.0.join("proxies");

        // On demand only: nothing by itself.
        let mut p = Proxies::new(Some(folder.clone()));
        settle(&mut p, &project, &rt, Wanted::Asked);
        assert!(matches!(p.status(&rt, id), Some(Status::None)) && video.proxy().is_none());
        // At 120 frames per second, it is heavy.
        settle(&mut p, &project, &rt, Wanted::Heavy);
        assert!(matches!(p.status(&rt, id), Some(Status::Ready(_))), "{:?}", p.status(&rt, id));
        assert_eq!(video.proxy().map(|p| (p.is_complete(), p.frames())), Some((true, 60)));
        assert_eq!(p.progress(), None);
        // Another editor, another day: found, not made.
        let mut again = Proxies::new(Some(folder.clone()));
        settle(&mut again, &project, &rt, Wanted::Asked);
        assert!(video.proxy().is_some());
        settle(&mut again, &project, &rt, Wanted::Never);
        assert!(video.proxy().is_none(), "not used");
        settle(&mut again, &project, &rt, Wanted::Heavy);
        assert!(video.proxy().is_some());
        // Deleted: it stays so until it is asked for.
        again.delete(&rt, id);
        settle(&mut again, &project, &rt, Wanted::Heavy);
        assert!(video.proxy().is_none() && files(&folder).is_empty());
        again.ask(&rt, id);
        settle(&mut again, &project, &rt, Wanted::Asked);
        assert!(video.proxy().is_some() && files(&folder).len() == 1);
        again.delete_all();
        assert!(files(&folder).is_empty() && again.shared.as_ref().unwrap().used.load(Ordering::Relaxed) == 0);
    }
}
