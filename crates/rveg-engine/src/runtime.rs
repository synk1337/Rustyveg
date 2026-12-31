//! Open media and available plug-ins: everything needed for rendering that isn't saved.
//!
//! The [`Runtime`] is synchronized with the project ([`Runtime::sync`]): a media is only reopened
//! when its source changed. A missing or unreadable media never blocks rendering: it is
//! replaced by an "offline media" test pattern and the error can be inspected.
//!
//! Files are read by FFmpeg out of process (crate `rveg-media`); WAV is read directly,
//! which keeps audio available without FFmpeg.

use std::collections::HashMap;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::SystemTime;

use rveg_audio::AudioSource;
use rveg_audio::wav::{decode_wav, resample};
use rveg_core::{FrameRate, Params, Time, tr};
use rveg_media::{FfmpegVideo, Series, Sound};
use rveg_video::{Reading, VideoSource};
use rveg_video::generator::OfflineMedia;

use crate::apart::Apart;
use crate::cameras::Camera;
use crate::model::{Id, MediaSource, Project, ProjectSettings, VideoEvent};
use crate::nested::Nested;
use crate::registry::Registry;

#[derive(Clone, Debug, PartialEq)]
struct Key {
    source: MediaSource,
    reading: Reading,
    apart: Vec<Apart>,
    sample_rate: u32,
    channels: usize,
    frame_rate: FrameRate,
    base_dir: Option<PathBuf>,
}

#[derive(Clone, Debug)]
struct Entry {
    key: Key,
    video: Option<Arc<dyn VideoSource>>,
    decoder: Option<Arc<FfmpegVideo>>,
    /// All its sounds, in the order of the file, then those taken apart.
    sounds: Vec<Sound>,
    /// How many are in the file.
    own: usize,
    /// Those the project chose to place ([`MediaItem::sounds`](crate::MediaItem)).
    chosen: Option<Vec<usize>>,
    /// Those placed, heard together.
    audio: Option<Arc<dyn AudioSource>>,
    error: Option<String>,
        /// Non-blocking problem (unreadable audio track of a readable video…).
    warning: Option<String>,
    /// What was taken apart of its sounds and cannot be read: the number of its first part, and why.
    unread: Vec<(usize, String)>,
    /// Still being opened: what is missing is on its way.
    opening: bool,
    /// Its file when it was opened: size and date.
    stamp: Option<(u64, Option<SystemTime>)>,
    /// A timeline of the project, as it was when it was last put away.
    nested: Option<Arc<Nested>>,
    /// Its cameras, each one as the picture of a media.
    cameras: Vec<(Id, Arc<dyn VideoSource>)>,
}

impl Entry {
    fn empty(key: Key) -> Entry {
        Entry { key, video: None, decoder: None, sounds: Vec::new(), own: 0, chosen: None, audio: None, error: None, warning: None, unread: Vec::new(), opening: false, stamp: None, nested: None, cameras: Vec::new() }
    }

    /// Until the file of `key` is open. If it is the one there was `before`, for a project whose
    /// format has changed, its picture stays meanwhile, and its sounds if they are still right.
    fn waiting(key: Key, before: Option<Entry>) -> Entry {
        let same = before.filter(|e| e.error.is_none() && (&e.key.source, e.key.reading, &e.key.base_dir) == (&key.source, key.reading, &key.base_dir));
        let mut entry = same.unwrap_or_else(|| Entry::empty(key.clone()));
        if (entry.key.sample_rate, entry.key.channels) != (key.sample_rate, key.channels) {
            (entry.sounds, entry.audio, entry.own) = (Vec::new(), None, 0);
        }
        Entry { key, opening: true, ..entry }
    }

    /// The sounds to place: those chosen, otherwise all but those left aside.
    fn placed(&self) -> Vec<usize> {
        match &self.chosen {
            Some(chosen) => chosen.iter().copied().filter(|i| *i < self.sounds.len()).collect(),
            None => (0..self.sounds.len()).filter(|i| self.sounds[*i].aside.is_none()).collect(),
        }
    }

    /// Whether both show and play the very same thing.
    fn same(&self, other: &Entry) -> bool {
        fn is<T: ?Sized>(a: &Option<Arc<T>>, b: &Option<Arc<T>>) -> bool {
            match (a, b) {
                (Some(a), Some(b)) => std::ptr::addr_eq(Arc::as_ptr(a), Arc::as_ptr(b)),
                (a, b) => a.is_none() && b.is_none(),
            }
        }
        let sounds = self.sounds.len() == other.sounds.len() && self.sounds.iter().zip(&other.sounds).all(|(a, b)| std::ptr::addr_eq(Arc::as_ptr(&a.audio), Arc::as_ptr(&b.audio)));
        sounds && is(&self.video, &other.video) && is(&self.nested, &other.nested) && (&self.error, self.opening, self.stamp) == (&other.error, other.opening, other.stamp)
    }

    fn choose(&mut self, chosen: Option<Vec<usize>>) {
        self.chosen = chosen;
        self.audio = rveg_media::heard(&self.sounds, &self.placed());
    }
}

/// A media opened before it enters the project: see [`Runtime::open_ahead`].
#[derive(Clone, Debug)]
pub struct Ahead(Entry);

impl Ahead {
    pub fn error(&self) -> Option<&str> {
        self.0.error.as_deref()
    }

    /// Its sounds are still to come.
    pub fn is_opening(&self) -> bool {
        self.0.opening
    }
}

/// A file of the project that is not open yet: see [`Runtime::sync_but_files`].
#[derive(Clone, Debug)]
pub struct Unopened {
    pub id: Id,
    key: Key,
    settings: ProjectSettings,
    /// It is open but for what was taken apart of its sounds.
    before: Option<Box<Entry>>,
}

/// The picture of a media that could not be opened: as large as the project, and why.
fn in_its_place(error: &str, s: &ProjectSettings) -> Arc<dyn VideoSource> {
    let reason: String = error.chars().rev().take(48).collect::<Vec<_>>().into_iter().rev().collect();
    Arc::new(OfflineMedia::new(s.width.max(2), s.height.max(2), &reason))
}

/// Files opened at the same time: each one runs FFmpeg and decodes a whole sound track.
const OPENERS: usize = 6;

#[derive(Clone, Debug)]
pub struct Runtime {
    pub registry: Arc<Registry>,
        /// Project folder, for relative paths.
    pub base_dir: Option<PathBuf>,
    entries: HashMap<Id, Entry>,
    offline: Arc<dyn VideoSource>,
    waiting: Arc<dyn VideoSource>,
}

impl Runtime {
    pub fn new(registry: Arc<Registry>) -> Runtime {
        Runtime { registry, base_dir: None, entries: HashMap::new(), offline: Arc::new(OfflineMedia::new(320, 180, "")), waiting: Arc::new(OfflineMedia::waiting()) }
    }

        /// Runtime ready for `project`, with the built-in plug-ins.
    pub fn for_project(project: &Project) -> Runtime {
        let mut rt = Runtime::new(Arc::new(Registry::builtin()));
        rt.sync(project);
        rt
    }

        /// Opens new media, reopens those that changed, forgets those that disappeared.
        /// Returns `true` if anything changed.
    pub fn sync(&mut self, project: &Project) -> bool {
        let (changed, files) = self.sync_but_files(project);
        let some = !files.is_empty();
        for (id, media) in self.in_parallel(&files, |file| (file.id, self.open_file(file, &mut |_| ()))) {
            self.arrive(id, media);
        }
        changed | some
    }

    /// The same, without waiting for the files: those to open are returned. Meanwhile their media
    /// are [waited for](Runtime::is_opening), with neither picture nor sound, then each one
    /// [arrives](Runtime::arrive) once [open](Runtime::open_file). The project can be edited at
    /// once, whatever the length of its recordings.
    pub fn sync_but_files(&mut self, project: &Project) -> (bool, Vec<Unopened>) {
        let s = &project.settings;
        let mut changed = false;
        let before = self.entries.len();
        self.entries.retain(|id, _| project.media.iter().any(|m| m.id == *id));
        changed |= before != self.entries.len();
        let todo = project.media.iter().map(|item| Unopened { id: item.id, key: self.key(&item.source, item.reading, &item.apart, s), settings: s.clone(), before: None });
        let todo = todo.filter(|t| self.entries.get(&t.id).is_none_or(|e| e.key != t.key));
        let (mut files, made): (Vec<_>, Vec<_>) = todo.partition(|t| matches!(t.key.source, MediaSource::File { .. }));
        changed |= !files.is_empty() || !made.is_empty();
        let made = self.in_parallel(&made, |t| (t.id, self.open(t.key.clone(), s, None, &mut |_| ())));
        self.entries.extend(made);
        for file in &mut files {
            let before = self.entries.remove(&file.id);
            let same = |e: &&Entry| !e.opening && e.error.is_none() && Key { apart: file.key.apart.clone(), ..e.key.clone() } == file.key;
            file.before = before.as_ref().filter(same).cloned().map(Box::new);
            self.entries.insert(file.id, Entry::waiting(file.key.clone(), before));
        }
        for item in &project.media {
            if let Some(e) = self.entries.get_mut(&item.id).filter(|e| e.chosen != item.sounds) {
                e.choose(item.sounds.clone());
                changed = true;
            }
        }
        // Another timeline may be open, or this one now be of another size.
        for e in self.entries.values_mut().filter(|e| !e.opening) {
            if let (Some(error), Some(video)) = (&e.error, &e.video)
                && video.size() != (s.width.max(2), s.height.max(2))
            {
                e.video = Some(in_its_place(error, s));
                changed = true;
            }
        }
        if changed || self.offline.size() != (s.width.max(2), s.height.max(2)) {
            self.offline = Arc::new(OfflineMedia::new(s.width.max(2), s.height.max(2), tr!("MEDIA NOT FOUND")));
        }
        changed |= self.sync_timelines(project);
        (changed, files)
    }

    /// The timelines of the project that are not open are ready to be shown and heard in another
    /// one. The one that is open stays as it was when it was last put away: nothing on it shows it.
    fn sync_timelines(&mut self, project: &Project) -> bool {
        let mut changed = false;
        for (id, _) in project.timeline_names() {
            let old = self.entries.get(&id).and_then(|e| e.nested.clone());
            if old.is_some() && project.open_timeline == Some(id) {
                continue;
            }
            let Some(content) = project.content_of(id) else { continue };
            if old.is_some_and(|n| n.still(project, &content)) {
                continue;
            }
            let beneath = self.beneath((content.width, content.height), None);
            let nested = Nested::new(project, content, beneath);
            self.show_timeline(id, nested);
            changed = true;
        }
        self.settle_timelines() | changed
    }

    /// For the media of a timeline of this size: a runtime of its own, without any media yet. `last`:
    /// the one it had.
    fn beneath(&self, (w, h): (u32, u32), last: Option<&Runtime>) -> Runtime {
        let size = (w.max(2), h.max(2));
        let known = [Some(self), last].into_iter().flatten().map(|rt| &rt.offline).find(|o| o.size() == size);
        let offline = known.cloned().unwrap_or_else(|| Arc::new(OfflineMedia::new(size.0, size.1, tr!("MEDIA NOT FOUND"))));
        Runtime { registry: self.registry.clone(), base_dir: self.base_dir.clone(), entries: HashMap::new(), offline, waiting: self.waiting.clone() }
    }

    fn show_timeline(&mut self, id: Id, nested: Nested) {
        let Some(e) = self.entries.get_mut(&id) else { return };
        let nested = Arc::new(nested);
        let shown = !nested.is_too_deep();
        e.video = nested.picture().filter(|_| shown);
        e.sounds = nested.sound().filter(|_| shown).into_iter().map(Sound::alone).collect();
        e.own = e.sounds.len();
        e.cameras = if shown { nested.cameras().iter().map(|c| (c.track, nested.seen_by(Some(c.track)))).collect() } else { Vec::new() };
        e.error = nested.is_too_deep().then(|| tr!("too many timelines inside one another").into());
        e.nested = Some(nested);
        e.choose(e.chosen.clone());
    }

    /// Each timeline shows its media as they are now, those inside others first. `true`: one of them
    /// changed.
    fn settle_timelines(&mut self) -> bool {
        let mut changed = false;
        // One more turn for each timeline above another; those going round in circles stop there.
        for _ in 0..=crate::timelines::DEEPEST {
            let late = |n: &Nested| n.media().any(|id| match (self.entries.get(&id), n.rt().entries.get(&id)) {
                (Some(now), Some(then)) => !now.same(then),
                (now, then) => now.is_some() != then.is_some(),
            });
            let late: Vec<(Id, Arc<Nested>)> = self.entries.iter().filter_map(|(id, e)| e.nested.as_ref().filter(|n| late(n)).map(|n| (*id, n.clone()))).collect();
            if late.is_empty() {
                break;
            }
            for (id, nested) in late {
                let s = &nested.project().settings;
                let mut rt = self.beneath((s.width, s.height), Some(nested.rt()));
                rt.entries = nested.media().filter_map(|m| Some((m, self.entries.get(&m)?.clone()))).collect();
                self.show_timeline(id, nested.with(rt));
            }
            changed = true;
        }
        changed
    }

    /// The timeline that media `id` is.
    pub fn nested(&self, id: Id) -> Option<&Arc<Nested>> {
        self.entries.get(&id).and_then(|e| e.nested.as_ref()).filter(|n| !n.is_too_deep())
    }

    /// The cameras of the timeline that media `id` is.
    pub fn cameras(&self, id: Id) -> &[Camera] {
        self.nested(id).map_or(&[], |n| n.cameras())
    }

    /// The picture clip `e` shows: that of its media, or of the camera of it that is chosen.
    pub fn shown(&self, e: &VideoEvent) -> Arc<dyn VideoSource> {
        let camera = e.camera.and_then(|id| self.entries.get(&e.media)?.cameras.iter().find(|c| c.0 == id));
        camera.map_or_else(|| self.video(e.media), |c| c.1.clone())
    }

    /// How many timelines there are one inside another from media `id`, if it is one.
    pub(crate) fn nested_depth(&self, id: Id) -> Option<usize> {
        self.entries.get(&id)?.nested.as_ref().map(|n| n.depth())
    }

    /// The media it knows.
    pub(crate) fn known(&self) -> impl Iterator<Item = Id> + '_ {
        self.entries.keys().copied()
    }

    /// Opens a few of them at the same time.
    fn in_parallel<T: Sync, R: Send>(&self, todo: &[T], open: impl Fn(&T) -> R + Sync) -> Vec<R> {
        if todo.len() < 2 {
            return todo.iter().map(open).collect();
        }
        let next = std::sync::atomic::AtomicUsize::new(0);
        let some = || {
            let mut opened = Vec::new();
            while let Some(t) = todo.get(next.fetch_add(1, std::sync::atomic::Ordering::Relaxed)) {
                opened.push(open(t));
            }
            opened
        };
        std::thread::scope(|scope| {
            let handles: Vec<_> = (0..todo.len().min(OPENERS)).map(|_| scope.spawn(some)).collect();
            handles.into_iter().filter_map(|h| h.join().ok()).flatten().collect()
        })
    }

    /// Opens a file of the project, away from the interface. `picture` is given the media as soon
    /// as its picture can be shown, before its sounds are ready.
    pub fn open_file(&self, file: &Unopened, picture: &mut dyn FnMut(Ahead)) -> Ahead {
        Ahead(self.open(file.key.clone(), &file.settings, file.before.as_deref(), &mut |entry| picture(Ahead(entry))))
    }

    /// Media `id` that was waited for is there, or its picture. `false`: it is not waited for any
    /// more, the project has changed since.
    pub fn arrive(&mut self, id: Id, media: Ahead) -> bool {
        let Some(e) = self.entries.get_mut(&id).filter(|e| e.opening && e.key == media.0.key) else { return false };
        if media.0.opening {
            (e.video, e.decoder, e.stamp) = (media.0.video, media.0.decoder, media.0.stamp);
        } else {
            let chosen = e.chosen.take();
            *e = media.0;
            e.choose(chosen);
        }
        self.settle_timelines();
        true
    }

    /// Those still waited for will not come: they could not be opened.
    pub fn give_up_opening(&mut self) {
        for e in self.entries.values_mut().filter(|e| e.opening) {
            (e.opening, e.error) = (false, Some(tr!("unknown error").into()));
        }
        self.settle_timelines();
    }

    /// The media is still being opened: its sounds are missing, and maybe its picture.
    pub fn is_opening(&self, id: Id) -> bool {
        self.entries.get(&id).is_some_and(|e| e.opening)
    }

    /// The media is still being opened and its picture is not there: its size is not known, nothing
    /// that depends on it (a frame, a camera move) can be made yet.
    pub fn awaits_picture(&self, id: Id) -> bool {
        self.is_opening(id) && !self.has_video(id)
    }

    /// How many media are still being opened.
    pub fn opening(&self) -> usize {
        self.entries.values().filter(|e| e.opening).count()
    }

    fn key(&self, source: &MediaSource, reading: Reading, apart: &[Apart], s: &ProjectSettings) -> Key {
        // The folder of the project only counts for what is found from it.
        let relative = matches!(source, MediaSource::File { path } if path.is_relative()) || apart.iter().any(|a| a.path.is_relative());
        Key { source: source.clone(), reading, apart: apart.to_vec(), sample_rate: s.sample_rate, channels: s.channels, frame_rate: s.frame_rate, base_dir: self.base_dir.clone().filter(|_| relative) }
    }

    /// Opens a media without touching the project, away from the interface: a long recording
    /// takes a few seconds. It is then given to the project's media by [`Runtime::adopt`].
    pub fn open_ahead(&self, source: &MediaSource, reading: Reading, settings: &ProjectSettings) -> Ahead {
        Ahead(self.open(self.key(source, reading, &[], settings), settings, None, &mut |_| ()))
    }

    /// Forgets the media that could not be opened: they are tried again at the next
    /// [`Runtime::sync`].
    pub fn forget_offline(&mut self) {
        self.entries.retain(|_, e| e.error.is_none());
    }

    /// The file of what was taken apart of the sounds of media `id` was written again: it is read again at the next
    /// [`Runtime::sync`].
    pub fn forget_apart(&mut self, id: Id) {
        if let Some(e) = self.entries.get_mut(&id) {
            e.key.apart.clear();
        }
    }

    /// For the tests: media `id` has this picture.
    #[cfg(test)]
    pub(crate) fn set_video(&mut self, id: Id, video: Arc<dyn VideoSource>) {
        let e = self.entries.get_mut(&id).expect("known media");
        (e.video, e.error) = (Some(video), None);
    }

    /// For the tests: media `id` has no picture, not even the one of a file that is not found.
    #[cfg(test)]
    pub(crate) fn no_video(&mut self, id: Id) {
        self.entries.get_mut(&id).expect("known media").video = None;
    }

    /// For the tests: media `id` has these sounds.
    #[cfg(test)]
    pub(crate) fn set_sounds(&mut self, id: Id, sounds: Vec<Sound>) {
        let e = self.entries.get_mut(&id).expect("open media");
        e.own = sounds.len();
        e.sounds = sounds;
        e.error = None;
        e.choose(e.chosen.clone());
    }

    /// Media `id`, which has just joined the project, is this one: it is already open.
    pub fn adopt(&mut self, id: Id, ahead: Ahead) {
        self.entries.insert(id, ahead.0);
        self.settle_timelines();
    }

    /// `picture`: see [`Runtime::open_file`]. `before`: the same one, but for what was taken apart of its sounds.
    fn open(&self, key: Key, s: &ProjectSettings, before: Option<&Entry>, picture: &mut dyn FnMut(Entry)) -> Entry {
        let mut entry = match before {
            Some(before) => Entry { key: key.clone(), ..before.clone() },
            None => Entry::empty(key.clone()),
        };
        entry.sounds.truncate(entry.own);
        match &key.source {
            _ if before.is_some() => {}
            MediaSource::VideoGenerator { generator, width, height } => match self.registry.video_generator(&generator.plugin) {
                Some(g) => {
                    let p = Params::new(g.info().params, &generator.params);
                    entry.video = Some(g.create(&p, (*width).clamp(2, 16384), (*height).clamp(2, 16384), s.frame_rate));
                }
                None => entry.error = Some(tr!("unknown generator “{id}”", id = generator.plugin)),
            },
            MediaSource::AudioGenerator { generator } => match self.registry.audio_generator(&generator.plugin) {
                Some(g) => {
                    let p = Params::new(g.info().params, &generator.params);
                    entry.sounds = vec![Sound::alone(g.create(&p, s.sample_rate))];
                }
                None => entry.error = Some(tr!("unknown generator “{id}”", id = generator.plugin)),
            },
            // Shown once its content is known: `sync_timelines`.
            MediaSource::Timeline => {}
            MediaSource::File { path } => {
                let path = self.resolve(path);
                let series = key.reading.pictures.and_then(|_| Series::from(&path));
                entry.stamp = match &series {
                    Some(series) => Some(series.stamp()),
                    None => std::fs::metadata(&path).ok().map(|m| (m.len(), m.modified().ok())),
                };
                let stamp = entry.stamp;
                let mut open = || {
                    open_file(&path, key.reading, s.sample_rate, s.channels, s.frame_rate, &mut |f| {
                        picture(Entry { video: f.video, decoder: f.decoder, opening: true, stamp, ..Entry::empty(key.clone()) });
                    })
                };
                // A file just written may be held for a moment (an antivirus, the program that
                // records it): a second try before giving it up.
                let opened = open().or_else(|e| {
                    if series.is_none() && !path.is_file() {
                        return Err(e);
                    }
                    std::thread::sleep(std::time::Duration::from_millis(300));
                    open()
                });
                match opened {
                    Ok(f) => {
                        entry.video = f.video;
                        entry.decoder = f.decoder;
                        entry.sounds = f.sounds;
                        entry.own = entry.sounds.len();
                        entry.warning = f.warning;
                    }
                    Err(e) => entry.error = Some(format!("{}: {e}", path.display())),
                }
            }
        }
        if let (Some(err), true) = (&entry.error, entry.video.is_none()) {
            entry.video = Some(in_its_place(err, s));
        }
        self.take_apart(&mut entry, s);
        entry.choose(None);
        entry
    }

    /// Adds to a media what was taken apart of its sounds, under the numbers the project gave it.
    fn take_apart(&self, entry: &mut Entry, s: &ProjectSettings) {
        entry.unread.clear();
        for a in &entry.key.apart {
            let (sounds, problem) = crate::apart::open(a, &self.resolve(&a.path), s.sample_rate, s.channels, entry.sounds.get(a.of).and_then(|s| s.audio.duration()));
            // Another recording took the place of this one: it may have more sounds, or fewer.
            entry.sounds.truncate(a.first);
            let nothing = Sound { audio: crate::apart::silence(s.sample_rate), name: String::new(), aside: Some(rveg_audio::Aside::Silent) };
            entry.sounds.resize_with(a.first, || nothing.clone());
            entry.sounds.extend(sounds);
            entry.unread.extend(problem.map(|why| (a.first, why)));
        }
    }

    /// The project is saved in the folder `dir`: its relative paths start there, and the fonts that
    /// came with it are there.
    pub fn settle_in(&mut self, dir: Option<PathBuf>) {
        if let Some(dir) = &dir {
            rveg_video::font::come_with(dir);
        }
        self.base_dir = dir;
    }

        /// Path of a project file (relative to the `.rveg` folder).
    pub fn resolve(&self, path: &Path) -> PathBuf {
        match &self.base_dir {
            Some(dir) if path.is_relative() => dir.join(path),
            _ => path.to_path_buf(),
        }
    }

    /// Video stream of a media (offline test pattern if it is missing, nothing while it is being
    /// opened).
    pub fn video(&self, id: Id) -> Arc<dyn VideoSource> {
        match self.entries.get(&id) {
            Some(Entry { video: Some(video), .. }) => video.clone(),
            Some(Entry { opening: true, .. }) => self.waiting.clone(),
            _ => self.offline.clone(),
        }
    }

    /// What the picture of a media depends on, beside its source in the project: whether it is
    /// there, and its file as it was when it was opened. The same number: the same pictures.
    pub(crate) fn picture_print(&self, id: Id) -> u64 {
        let mut h = DefaultHasher::new();
        if let Some(e) = self.entries.get(&id) {
            (e.video.is_some(), &e.error, e.stamp, e.nested.as_ref().map(|n| n.print())).hash(&mut h);
        }
        h.finish()
    }

    /// The video of a media read by FFmpeg, which can be given a proxy.
    pub fn decoder(&self, id: Id) -> Option<&Arc<FfmpegVideo>> {
        self.entries.get(&id)?.decoder.as_ref()
    }

    /// What is heard of a media: its sound, or all those it places together (`None`: silence).
    pub fn audio(&self, id: Id) -> Option<Arc<dyn AudioSource>> {
        self.entries.get(&id).and_then(|e| e.audio.clone())
    }

    /// The sounds of a media, in the order of its file: one, or those of a recording that keeps
    /// the game, the microphone and the chat apart.
    pub fn sounds(&self, id: Id) -> &[Sound] {
        self.entries.get(&id).map_or(&[], |e| &e.sounds)
    }

    /// The sound number `stream` of a media.
    pub fn sound(&self, id: Id, stream: usize) -> Option<Arc<dyn AudioSource>> {
        self.sounds(id).get(stream).map(|s| s.audio.clone())
    }

    /// On how many channels it is.
    pub fn sound_channels(&self, id: Id, stream: usize) -> usize {
        self.sounds(id).get(stream).map_or(0, |s| s.audio.channels())
    }

    /// The numbers of the sounds a media brings on the timeline.
    pub fn placed_sounds(&self, id: Id) -> Vec<usize> {
        self.entries.get(&id).map_or(Vec::new(), Entry::placed)
    }

    pub fn has_video(&self, id: Id) -> bool {
        self.entries.get(&id).is_some_and(|e| e.video.is_some() && e.error.is_none())
    }

    pub fn has_audio(&self, id: Id) -> bool {
        self.entries.get(&id).is_some_and(|e| e.audio.is_some())
    }

        /// Natural duration of a media (`None`: endless generator or still image). For a video,
        /// it is the picture's (the audio track may be slightly longer or shorter).
    pub fn duration(&self, id: Id) -> Option<Time> {
        let e = self.entries.get(&id)?;
        let video = e.video.as_ref().filter(|_| e.error.is_none()).and_then(|v| v.duration());
        video.or_else(|| e.audio.as_ref().and_then(|a| a.duration()))
    }

    /// Whether the media is the same picture at every instant (photo, title, plain color).
    pub fn is_still(&self, id: Id) -> bool {
        self.entries.get(&id).filter(|e| e.error.is_none()).and_then(|e| e.video.as_ref()).is_some_and(|v| v.is_still())
    }

        /// Native size and frame rate of a media's picture (file or generator).
    pub fn video_format(&self, id: Id) -> Option<(u32, u32, FrameRate)> {
        let e = self.entries.get(&id).filter(|e| e.error.is_none())?;
        let v = e.video.as_ref()?;
        let (w, h) = v.size();
        Some((w, h, v.frame_rate()))
    }

        /// Problem opening a media (or a warning if it is still usable).
    pub fn error(&self, id: Id) -> Option<&str> {
        self.entries.get(&id).and_then(|e| e.error.as_deref().or(e.warning.as_deref()).or(e.unread.first().map(|u| u.1.as_str())))
    }

    /// The file of the parts from the number `first` of the sounds of a media cannot be read.
    pub fn lacks_apart(&self, id: Id, first: usize) -> bool {
        self.entries.get(&id).is_some_and(|e| e.unread.iter().any(|u| u.0 == first))
    }

    /// How many sounds the file of a media has: those taken apart come after.
    pub fn own_sounds(&self, id: Id) -> usize {
        self.entries.get(&id).map_or(0, |e| e.own)
    }

    /// When its file was last written.
    pub fn file_date(&self, id: Id) -> Option<std::time::SystemTime> {
        self.entries.get(&id)?.stamp?.1
    }

        /// The media is unusable (missing or unreadable file…).
    pub fn is_offline(&self, id: Id) -> bool {
        self.entries.get(&id).is_none_or(|e| e.error.is_some())
    }
}

pub(crate) struct OpenedFile {
    pub video: Option<Arc<dyn VideoSource>>,
    pub decoder: Option<Arc<FfmpegVideo>>,
    pub sounds: Vec<Sound>,
    pub warning: Option<String>,
}

/// Size of a WAV that is long (bytes): about twenty seconds.
const LONG_WAV: u64 = 4 << 20;

/// Opens a file: WAV read directly, everything else (video, image, MP3…) through FFmpeg.
/// `picture` is given a video before its sounds are ready.
pub(crate) fn open_file(path: &Path, reading: Reading, sample_rate: u32, channels: usize, frame_rate: FrameRate, picture: &mut dyn FnMut(OpenedFile)) -> Result<OpenedFile, String> {
    let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
    if matches!(ext.as_str(), "wav" | "wave") {
        // A long one goes through FFmpeg if it is there: the disk keeps it, not the memory.
        let long = std::fs::metadata(path).is_ok_and(|m| m.len() > LONG_WAV);
        if let Some(f) = long.then(|| rveg_media::open(path, sample_rate, channels, frame_rate).ok()).flatten().filter(|f| !f.sounds.is_empty()) {
            return Ok(OpenedFile { video: None, decoder: None, sounds: f.sounds, warning: f.warning });
        }
        let bytes = std::fs::read(path).map_err(|e| e.to_string())?;
        // An exotic WAV (64-bit float, ADPCM…) goes through FFmpeg; and one on more channels than two that is not on
        // the six of a home cinema, which knows where each is, if it is there.
        if let Ok(clip) = decode_wav(&bytes) {
            let known = matches!(clip.data.channels(), 1 | 2 | rveg_audio::around::AROUND) || rveg_media::tools().is_none();
            if !known && let Ok(f) = rveg_media::open(path, sample_rate, channels, frame_rate) {
                return Ok(OpenedFile { video: None, decoder: None, sounds: f.sounds, warning: f.warning });
            }
            return Ok(OpenedFile { video: None, decoder: None, sounds: vec![Sound::alone(Arc::new(resample(&clip, sample_rate)))], warning: None });
        }
    }
    let opened = |f: rveg_media::Opened| OpenedFile { video: f.video, decoder: f.decoder, sounds: f.sounds, warning: f.warning };
    rveg_media::open_with(path, reading, sample_rate, channels, frame_rate, |f| picture(opened(f))).map(opened)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::*;
    use rveg_core::PluginRef;
    use rveg_core::params::values;

    #[test]
    fn generators_open_and_missing_files_go_offline() {
        let mut p = Project::new(ProjectSettings { width: 64, height: 36, ..Default::default() });
        let solid = p.add_media(
            "Red",
            MediaSource::VideoGenerator { generator: PluginRef::new("rveg.gen.solid", values([("color", [1.0, 0.0, 0.0, 1.0].into())])), width: 64, height: 36 },
        );
        let missing = p.add_media("Missing", MediaSource::File { path: "Z:/nowhere/file.wav".into() });
        let missing_video = p.add_media("Missing video", MediaSource::File { path: "Z:/nowhere/file.mp4".into() });
        let beep = p.add_media("Beep", MediaSource::AudioGenerator { generator: PluginRef::new("rveg.gen.tone", Default::default()) });
        let mut rt = Runtime::for_project(&p);
        assert_eq!(rt.video(solid).frame(0).get(3, 3).r, 1.0);
        assert!(rt.has_audio(beep) && !rt.has_video(beep));
        assert!(rt.error(missing).is_some() && rt.is_offline(missing));
        assert!(rt.error(missing_video).is_some() && rt.is_offline(missing_video));
        assert_eq!(rt.video(missing).size(), (64, 36), "offline pattern at the project size");
        // Nothing changed → nothing is reopened.
        assert!(!rt.sync(&p));
        // The project turned upright: the pattern too, and back.
        for size in [(36, 64), (64, 36)] {
            (p.settings.width, p.settings.height) = size;
            assert!(rt.sync(&p) && !rt.sync(&p));
            assert_eq!((rt.video(missing).size(), rt.video(missing_video).size(), rt.is_offline(missing)), (size, size, true));
        }
        // Opened ahead, then added: not opened again.
        let source = p.media[3].source.clone();
        let ahead = rt.open_ahead(&source, Reading::default(), &p.settings);
        assert!(ahead.error().is_none());
        let second = p.add_media("Beep 2", source);
        rt.adopt(second, ahead);
        let sound = rt.audio(second).unwrap();
        assert!(!rt.sync(&p) && Arc::ptr_eq(&sound, &rt.audio(second).unwrap()));
        // Parameter change → reopen.
        if let MediaSource::VideoGenerator { generator, .. } = &mut p.media[0].source {
            generator.params = values([("color", [0.0, 1.0, 0.0, 1.0].into())]);
        }
        assert!(rt.sync(&p));
        assert_eq!(rt.video(solid).frame(0).get(3, 3).g, 1.0);
    }

    #[test]
    fn wav_files_are_imported_and_resampled() {
        let dir = std::env::temp_dir().join(format!("rustyveg-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("bip.wav");
        std::fs::write(&path, rveg_audio::wav::encode_wav16(&rveg_audio::fx::sine(44_100, 440.0, 0.5, 44_100), 44_100)).unwrap();
        let mut p = Project::default();
        let id = p.add_media("beep", MediaSource::File { path: path.clone() });
        let rt = Runtime::for_project(&p);
        let a = rt.audio(id).expect("audio imported");
        assert_eq!(a.sample_rate(), 48_000);
        assert!((rt.duration(id).unwrap().seconds() - 1.0).abs() < 1e-3);
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn a_long_wav_read_from_the_disk_is_the_same() {
        if rveg_media::tools().is_none() {
            return;
        }
        let dir = std::env::temp_dir().join(format!("rustyveg-long-wav-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("take.wav");
        let bytes = rveg_audio::wav::encode_wav16(&rveg_audio::fx::sine(48_000, 330.0, 0.4, 48_000 * 24), 48_000);
        assert!(bytes.len() as u64 > LONG_WAV);
        std::fs::write(&path, &bytes).unwrap();
        let whole = decode_wav(&bytes).unwrap();
        let mut p = Project::default();
        let id = p.add_media("take", MediaSource::File { path });
        let rt = Runtime::for_project(&p);
        let src = rt.audio(id).unwrap();
        assert!(src.loudness().is_some(), "on the disk");
        assert_eq!(rt.duration(id), Some(Time::from_seconds(24.0)));
        for (from, n) in [(0, 512), (100_000, 5_000), (600_001, 300_000), (48_000 * 24 - 100, 512)] {
            let (mut a, mut b) = (rveg_audio::AudioBuffer::new(2, n), rveg_audio::AudioBuffer::new(2, n));
            src.read(from, &mut a);
            whole.read(from, &mut b);
            assert!(a == b, "{n} samples from {from}");
        }
        drop((rt, src));
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn the_files_of_a_project_arrive_after_it() {
        let dir = std::env::temp_dir().join(format!("rustyveg-arrive-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("take.wav");
        std::fs::write(&path, rveg_audio::wav::encode_wav16(&rveg_audio::fx::sine(48_000, 330.0, 0.4, 48_000), 48_000)).unwrap();
        let mut p = Project::default();
        let tone = p.add_media("tone", MediaSource::AudioGenerator { generator: PluginRef::with_defaults(Registry::builtin().audio_generator("rveg.gen.tone").unwrap().info()) });
        let take = p.add_media("take", MediaSource::File { path: path.clone() });
        let lost = p.add_media("lost", MediaSource::File { path: dir.join("lost.wav") });
        let mut rt = Runtime::new(Arc::new(Registry::builtin()));
        let (changed, files) = rt.sync_but_files(&p);
        assert!(changed && files.iter().map(|f| f.id).eq([take, lost]));
        // The generators are there; the files are neither there nor lost.
        assert!(rt.has_audio(tone) && !rt.is_opening(tone) && rt.opening() == 2);
        assert!(rt.is_opening(take) && !rt.is_offline(take) && rt.error(take).is_none() && !rt.has_audio(take) && !rt.has_video(take));
        assert_eq!((rt.duration(take), rt.video(take).frame(0).get(3, 3).a), (None, 0.0));
        // Asked for once only.
        assert!(matches!(rt.sync_but_files(&p), (false, files) if files.is_empty()));
        let opened: Vec<Ahead> = files.iter().map(|f| rt.open_file(f, &mut |_| ())).collect();
        // Chosen while it was on its way.
        p.media.iter_mut().filter(|m| m.id == take).for_each(|m| m.sounds = Some(vec![]));
        rt.sync_but_files(&p);
        assert!(files.iter().zip(&opened).all(|(f, o)| rt.arrive(f.id, o.clone())));
        assert!(!rt.is_offline(take) && rt.sounds(take).len() == 1 && !rt.has_audio(take));
        assert!(rt.is_offline(lost) && rt.error(lost).is_some() && rt.opening() == 0);
        assert!(!rt.arrive(take, opened[0].clone()), "not waited for any more");
        // Another project rate: what had arrived for the former one is refused.
        p.settings.sample_rate = 44_100;
        let (_, files) = rt.sync_but_files(&p);
        assert!(files.len() == 2 && rt.is_opening(take) && rt.sounds(take).is_empty() && !rt.arrive(take, opened[0].clone()));
        rt.give_up_opening();
        assert!(rt.is_offline(take) && rt.opening() == 0);
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn the_picture_of_a_file_comes_before_its_sounds() {
        let Some(tools) = rveg_media::tools() else { return };
        let dir = std::env::temp_dir().join(format!("rustyveg-picture-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("shot.mkv");
        let made = rveg_media::command(&tools.ffmpeg).args(["-v", "error", "-y", "-f", "lavfi", "-i", "color=red:s=64x36:r=30:d=1", "-f", "lavfi", "-i", "sine=d=1", "-shortest"]).arg(&path).status().unwrap();
        assert!(made.success());
        let mut p = Project::default();
        let shot = p.add_media("shot", MediaSource::File { path });
        let mut rt = Runtime::new(Arc::new(Registry::builtin()));
        let (_, files) = rt.sync_but_files(&p);
        let mut first = None;
        let whole = rt.open_file(&files[0], &mut |picture| first = Some(picture));
        let first = first.expect("the picture first");
        assert!(first.is_opening() && !whole.is_opening() && rt.arrive(shot, first));
        assert!(rt.has_video(shot) && rt.is_opening(shot) && !rt.has_audio(shot));
        let picture = rt.video(shot);
        assert!(rt.arrive(shot, whole) && !rt.is_opening(shot) && rt.has_audio(shot));
        assert!(Arc::ptr_eq(&picture, &rt.video(shot)), "the same picture: nothing is read again");
        // Another frame rate: neither the picture nor the sound goes away meanwhile.
        p.settings.frame_rate = FrameRate::FPS_60;
        let (_, files) = rt.sync_but_files(&p);
        assert!(files.len() == 1 && rt.is_opening(shot) && rt.has_video(shot) && rt.has_audio(shot));
        std::fs::remove_dir_all(dir).ok();
    }
}
