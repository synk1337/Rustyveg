//! Médias ouverts et plug-ins disponibles : tout ce qui sert au rendu mais n'est pas sauvegardé.
//!
//! Le [`Runtime`] est synchronisé avec le projet ([`Runtime::sync`]) : un média n'est rouvert que
//! si sa source a changé. Un média introuvable ou illisible ne bloque jamais le rendu : il est
//! remplacé par une mire « média hors ligne » et l'erreur est consultable.
//!
//! Les fichiers sont lus par FFmpeg hors processus (crate `rveg-media`) ; le WAV est lu directement,
//! ce qui garde le son disponible sans FFmpeg.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use rveg_audio::AudioSource;
use rveg_audio::wav::{decode_wav, resample};
use rveg_core::{FrameRate, Params, Time};
use rveg_video::VideoSource;
use rveg_video::generator::OfflineMedia;

use crate::model::{Id, MediaSource, Project};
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
    audio: Option<Arc<dyn AudioSource>>,
    error: Option<String>,
    /// Problème non bloquant (piste son illisible d'une vidéo lisible…).
    warning: Option<String>,
}

#[derive(Clone, Debug)]
pub struct Runtime {
    pub registry: Arc<Registry>,
    /// Dossier du projet, pour les chemins relatifs.
    pub base_dir: Option<PathBuf>,
    entries: HashMap<Id, Entry>,
    offline: Arc<dyn VideoSource>,
}

impl Runtime {
    pub fn new(registry: Arc<Registry>) -> Runtime {
        Runtime { registry, base_dir: None, entries: HashMap::new(), offline: Arc::new(OfflineMedia::new(320, 180, "")) }
    }

    /// Runtime prêt pour `project`, avec les plug-ins intégrés.
    pub fn for_project(project: &Project) -> Runtime {
        let mut rt = Runtime::new(Arc::new(Registry::builtin()));
        rt.sync(project);
        rt
    }

    /// Ouvre les nouveaux médias, rouvre ceux qui ont changé, oublie ceux qui ont disparu.
    /// Renvoie `true` si quelque chose a changé.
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
        // Les fichiers s'ouvrent en parallèle : chacun interroge FFmpeg et décode son audio.
        let opened: Vec<(Id, Entry)> = if todo.len() > 1 {
            std::thread::scope(|scope| {
                let handles: Vec<_> = todo.into_iter().map(|(id, key)| (id, scope.spawn(|| self.open(key, project)))).collect();
                handles.into_iter().filter_map(|(id, h)| h.join().ok().map(|e| (id, e))).collect()
            })
        } else {
            todo.into_iter().map(|(id, key)| (id, self.open(key, project))).collect()
        };
        changed |= !opened.is_empty();
        self.entries.extend(opened);
        if changed {
            self.offline = Arc::new(OfflineMedia::new(s.width.max(2), s.height.max(2), "MEDIA INTROUVABLE"));
        }
        changed
    }

    fn open(&self, key: Key, project: &Project) -> Entry {
        let s = &project.settings;
        let mut entry = Entry { key: key.clone(), video: None, audio: None, error: None, warning: None };
        match &key.source {
            MediaSource::VideoGenerator { generator, width, height } => match self.registry.video_generator(&generator.plugin) {
                Some(g) => {
                    let p = Params::new(g.info().params, &generator.params);
                    entry.video = Some(g.create(&p, (*width).clamp(2, 16384), (*height).clamp(2, 16384), s.frame_rate));
                }
                None => entry.error = Some(format!("générateur inconnu « {} »", generator.plugin)),
            },
            MediaSource::AudioGenerator { generator } => match self.registry.audio_generator(&generator.plugin) {
                Some(g) => {
                    let p = Params::new(g.info().params, &generator.params);
                    entry.audio = Some(g.create(&p, s.sample_rate));
                }
                None => entry.error = Some(format!("générateur inconnu « {} »", generator.plugin)),
            },
            MediaSource::File { path } => {
                let path = self.resolve(path);
                match open_file(&path, s.sample_rate, s.channels, s.frame_rate) {
                    Ok(f) => {
                        entry.video = f.video;
                        entry.audio = f.audio;
                        entry.warning = f.warning;
                    }
                    Err(e) => entry.error = Some(format!("{} : {e}", path.display())),
                }
            }
        }
        if let (Some(err), true) = (&entry.error, entry.video.is_none()) {
            let reason: String = err.chars().rev().take(48).collect::<Vec<_>>().into_iter().rev().collect();
            entry.video = Some(Arc::new(OfflineMedia::new(s.width.max(2), s.height.max(2), &reason)));
        }
        entry
    }

    /// Chemin d'un fichier du projet (relatif au dossier du `.rveg`).
    pub fn resolve(&self, path: &Path) -> PathBuf {
        match &self.base_dir {
            Some(dir) if path.is_relative() => dir.join(path),
            _ => path.to_path_buf(),
        }
    }

    /// Flux vidéo d'un média (mire hors ligne s'il est absent).
    pub fn video(&self, id: Id) -> Arc<dyn VideoSource> {
        self.entries.get(&id).and_then(|e| e.video.clone()).unwrap_or_else(|| self.offline.clone())
    }

    /// Flux audio d'un média (`None` : silence).
    pub fn audio(&self, id: Id) -> Option<Arc<dyn AudioSource>> {
        self.entries.get(&id).and_then(|e| e.audio.clone())
    }

    pub fn has_video(&self, id: Id) -> bool {
        self.entries.get(&id).is_some_and(|e| e.video.is_some() && e.error.is_none())
    }

    pub fn has_audio(&self, id: Id) -> bool {
        self.entries.get(&id).is_some_and(|e| e.audio.is_some())
    }

    /// Durée naturelle d'un média (`None` : générateur sans fin ou image fixe). Pour une vidéo,
    /// c'est celle de l'image (la piste son peut être un peu plus longue ou plus courte).
    pub fn duration(&self, id: Id) -> Option<Time> {
        let e = self.entries.get(&id)?;
        let video = e.video.as_ref().filter(|_| e.error.is_none()).and_then(|v| v.duration());
        video.or_else(|| e.audio.as_ref().and_then(|a| a.duration()))
    }

    /// Taille et cadence natives de l'image d'un média (fichier ou générateur).
    pub fn video_format(&self, id: Id) -> Option<(u32, u32, FrameRate)> {
        let e = self.entries.get(&id).filter(|e| e.error.is_none())?;
        let v = e.video.as_ref()?;
        let (w, h) = v.size();
        Some((w, h, v.frame_rate()))
    }

    /// Problème d'ouverture d'un média (ou avertissement s'il reste utilisable).
    pub fn error(&self, id: Id) -> Option<&str> {
        self.entries.get(&id).and_then(|e| e.error.as_deref().or(e.warning.as_deref()))
    }

    /// Le média est inutilisable (fichier absent, illisible…).
    pub fn is_offline(&self, id: Id) -> bool {
        self.entries.get(&id).is_none_or(|e| e.error.is_some())
    }
}

struct OpenedFile {
    video: Option<Arc<dyn VideoSource>>,
    audio: Option<Arc<dyn AudioSource>>,
    warning: Option<String>,
}

/// Ouvre un fichier : WAV lu directement, tout le reste (vidéo, image, MP3…) par FFmpeg.
fn open_file(path: &Path, sample_rate: u32, channels: usize, frame_rate: FrameRate) -> Result<OpenedFile, String> {
    let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
    if matches!(ext.as_str(), "wav" | "wave") {
        let bytes = std::fs::read(path).map_err(|e| e.to_string())?;
        // Un WAV exotique (flottant 64 bits, ADPCM…) passe par FFmpeg.
        if let Ok(clip) = decode_wav(&bytes) {
            return Ok(OpenedFile { video: None, audio: Some(Arc::new(resample(&clip, sample_rate))), warning: None });
        }
    }
    let f = rveg_media::open(path, sample_rate, channels, frame_rate)?;
    Ok(OpenedFile { video: f.video, audio: f.audio, warning: f.warning })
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
            "Rouge",
            MediaSource::VideoGenerator { generator: PluginRef::new("rveg.gen.solid", values([("color", [1.0, 0.0, 0.0, 1.0].into())])), width: 64, height: 36 },
        );
        let missing = p.add_media("Absent", MediaSource::File { path: "Z:/nulle/part.wav".into() });
        let missing_video = p.add_media("Absente", MediaSource::File { path: "Z:/nulle/part.mp4".into() });
        let beep = p.add_media("Bip", MediaSource::AudioGenerator { generator: PluginRef::new("rveg.gen.tone", Default::default()) });
        let mut rt = Runtime::for_project(&p);
        assert_eq!(rt.video(solid).frame(0).get(3, 3).r, 1.0);
        assert!(rt.has_audio(beep) && !rt.has_video(beep));
        assert!(rt.error(missing).is_some() && rt.is_offline(missing));
        assert!(rt.error(missing_video).is_some() && rt.is_offline(missing_video));
        assert_eq!(rt.video(missing).size(), (64, 36), "mire hors ligne à la taille du projet");
        // Rien n'a changé → rien n'est rouvert.
        assert!(!rt.sync(&p));
        // Changement de paramètre → réouverture.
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
        let id = p.add_media("bip", MediaSource::File { path: path.clone() });
        let rt = Runtime::for_project(&p);
        let a = rt.audio(id).expect("audio importé");
        assert_eq!(a.sample_rate(), 48_000);
        assert!((rt.duration(id).unwrap().seconds() - 1.0).abs() < 1e-3);
        std::fs::remove_dir_all(dir).ok();
    }
}
