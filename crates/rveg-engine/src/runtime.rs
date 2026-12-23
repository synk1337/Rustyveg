//! Open media and available plug-ins: everything needed for rendering that isn't saved.
//!
//! The [`Runtime`] is synchronized with the project ([`Runtime::sync`]): a media is only reopened
//! when its source changed. A missing or unreadable media never blocks rendering: it is
//! replaced by an "offline media" test pattern and the error can be inspected.
//!
//! Files are read by FFmpeg out of process (crate `rveg-media`); WAV is read directly,
//! which keeps audio available without FFmpeg.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use rveg_audio::AudioSource;
use rveg_audio::wav::{decode_wav, resample};
use rveg_core::{FrameRate, Params, Time, tr};
use rveg_media::{FfmpegVideo, Sound};
use rveg_video::VideoSource;
use rveg_video::generator::OfflineMedia;

use crate::model::{Id, MediaSource, Project, ProjectSettings};
use crate::registry::Registry;

#[derive(Clone, Debug, PartialEq)]
struct Key {
    source: MediaSource,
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
    /// All its sounds, in the order of the file.
    sounds: Vec<Sound>,
    /// Those the project chose to place ([`MediaItem::sounds`](crate::MediaItem)).
    chosen: Option<Vec<usize>>,
    /// Those placed, heard together.
    audio: Option<Arc<dyn AudioSource>>,
    error: Option<String>,
        /// Non-blocking problem (unreadable audio track of a readable video…).
    warning: Option<String>,
}

impl Entry {
    /// The sounds to place: those chosen, otherwise all but those left aside.
    fn placed(&self) -> Vec<usize> {
        match &self.chosen {
            Some(chosen) => chosen.iter().copied().filter(|i| *i < self.sounds.len()).collect(),
            None => (0..self.sounds.len()).filter(|i| self.sounds[*i].aside.is_none()).collect(),
        }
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
}

impl Runtime {
    pub fn new(registry: Arc<Registry>) -> Runtime {
        Runtime { registry, base_dir: None, entries: HashMap::new(), offline: Arc::new(OfflineMedia::new(320, 180, "")) }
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
        let s = &project.settings;
        let mut changed = false;
        let before = self.entries.len();
        self.entries.retain(|id, _| project.media.iter().any(|m| m.id == *id));
        changed |= before != self.entries.len();
        let todo: Vec<(Id, Key)> = project
            .media
            .iter()
            .map(|item| {
                let key = Key { source: item.source.clone(), sample_rate: s.sample_rate, channels: s.channels, frame_rate: s.frame_rate, base_dir: self.base_dir.clone() };
                (item.id, key)
            })
            .filter(|(id, key)| self.entries.get(id).is_none_or(|e| e.key != *key))
            .collect();
        // Files open in parallel, a few at a time.
        let opened: Vec<(Id, Entry)> = if todo.len() > 1 {
            let next = std::sync::atomic::AtomicUsize::new(0);
            let open_some = || {
                let mut opened = Vec::new();
                while let Some((id, key)) = todo.get(next.fetch_add(1, std::sync::atomic::Ordering::Relaxed)) {
                    opened.push((*id, self.open(key.clone(), &project.settings)));
                }
                opened
            };
            std::thread::scope(|scope| {
                let handles: Vec<_> = (0..todo.len().min(OPENERS)).map(|_| scope.spawn(open_some)).collect();
                handles.into_iter().filter_map(|h| h.join().ok()).flatten().collect()
            })
        } else {
            todo.into_iter().map(|(id, key)| (id, self.open(key, s))).collect()
        };
        changed |= !opened.is_empty();
        self.entries.extend(opened);
        for item in &project.media {
            if let Some(e) = self.entries.get_mut(&item.id).filter(|e| e.chosen != item.sounds) {
                e.choose(item.sounds.clone());
                changed = true;
            }
        }
        if changed {
            self.offline = Arc::new(OfflineMedia::new(s.width.max(2), s.height.max(2), tr!("MEDIA NOT FOUND")));
        }
        changed
    }

    /// Opens a media without touching the project, away from the interface: a long recording
    /// takes a few seconds. It is then given to the project's media by [`Runtime::adopt`].
    pub fn open_ahead(&self, source: &MediaSource, settings: &ProjectSettings) -> Ahead {
        let key = Key { source: source.clone(), sample_rate: settings.sample_rate, channels: settings.channels, frame_rate: settings.frame_rate, base_dir: self.base_dir.clone() };
        Ahead(self.open(key, settings))
    }

    /// Forgets the media that could not be opened: they are tried again at the next
    /// [`Runtime::sync`].
    pub fn forget_offline(&mut self) {
        self.entries.retain(|_, e| e.error.is_none());
    }

    /// For the tests: media `id` has these sounds.
    #[cfg(test)]
    pub(crate) fn set_sounds(&mut self, id: Id, sounds: Vec<Sound>) {
        let e = self.entries.get_mut(&id).expect("open media");
        e.sounds = sounds;
        e.choose(e.chosen.clone());
    }

    /// Media `id`, which has just joined the project, is this one: it is already open.
    pub fn adopt(&mut self, id: Id, ahead: Ahead) {
        self.entries.insert(id, ahead.0);
    }

    fn open(&self, key: Key, s: &ProjectSettings) -> Entry {
        let mut entry = Entry { key: key.clone(), video: None, decoder: None, sounds: Vec::new(), chosen: None, audio: None, error: None, warning: None };
        match &key.source {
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
            MediaSource::File { path } => {
                let path = self.resolve(path);
                let open = || open_file(&path, s.sample_rate, s.channels, s.frame_rate);
                // A file just written may be held for a moment (an antivirus, the program that
                // records it): a second try before giving it up.
                let opened = open().or_else(|e| {
                    if !path.is_file() {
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
                        entry.warning = f.warning;
                    }
                    Err(e) => entry.error = Some(format!("{}: {e}", path.display())),
                }
            }
        }
        if let (Some(err), true) = (&entry.error, entry.video.is_none()) {
            let reason: String = err.chars().rev().take(48).collect::<Vec<_>>().into_iter().rev().collect();
            entry.video = Some(Arc::new(OfflineMedia::new(s.width.max(2), s.height.max(2), &reason)));
        }
        entry.choose(None);
        entry
    }

        /// Path of a project file (relative to the `.rveg` folder).
    pub fn resolve(&self, path: &Path) -> PathBuf {
        match &self.base_dir {
            Some(dir) if path.is_relative() => dir.join(path),
            _ => path.to_path_buf(),
        }
    }

        /// Video stream of a media (offline test pattern if it is missing).
    pub fn video(&self, id: Id) -> Arc<dyn VideoSource> {
        self.entries.get(&id).and_then(|e| e.video.clone()).unwrap_or_else(|| self.offline.clone())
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
        self.entries.get(&id).and_then(|e| e.error.as_deref().or(e.warning.as_deref()))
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
pub(crate) fn open_file(path: &Path, sample_rate: u32, channels: usize, frame_rate: FrameRate) -> Result<OpenedFile, String> {
    let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
    if matches!(ext.as_str(), "wav" | "wave") {
        // A long one goes through FFmpeg if it is there: the disk keeps it, not the memory.
        let long = std::fs::metadata(path).is_ok_and(|m| m.len() > LONG_WAV);
        if let Some(f) = long.then(|| rveg_media::open(path, sample_rate, channels, frame_rate).ok()).flatten().filter(|f| !f.sounds.is_empty()) {
            return Ok(OpenedFile { video: None, decoder: None, sounds: f.sounds, warning: f.warning });
        }
        let bytes = std::fs::read(path).map_err(|e| e.to_string())?;
        // An exotic WAV (64-bit float, ADPCM…) goes through FFmpeg.
        if let Ok(clip) = decode_wav(&bytes) {
            return Ok(OpenedFile { video: None, decoder: None, sounds: vec![Sound::alone(Arc::new(resample(&clip, sample_rate)))], warning: None });
        }
    }
    let f = rveg_media::open(path, sample_rate, channels, frame_rate)?;
    Ok(OpenedFile { video: f.video, decoder: f.decoder, sounds: f.sounds, warning: f.warning })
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
        // Opened ahead, then added: not opened again.
        let source = p.media[3].source.clone();
        let ahead = rt.open_ahead(&source, &p.settings);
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
}
