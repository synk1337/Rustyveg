//! Registre des plug-ins : résout les identifiants écrits dans les projets (`"rveg.gaussian_blur"`)
//! en implémentations. Les plug-ins externes (étape 8) s'y ajouteront au démarrage.

use std::sync::Arc;

use rveg_audio::{AudioFx, AudioGenerator};
use rveg_core::PluginInfo;
use rveg_video::{TransitionFx, VideoFx, VideoGenerator};

#[derive(Clone, Debug, Default)]
pub struct Registry {
    pub video_fx: Vec<Arc<dyn VideoFx>>,
    pub transitions: Vec<Arc<dyn TransitionFx>>,
    pub video_generators: Vec<Arc<dyn VideoGenerator>>,
    pub audio_fx: Vec<Arc<dyn AudioFx>>,
    pub audio_generators: Vec<Arc<dyn AudioGenerator>>,
}

impl Registry {
    /// Tous les plug-ins intégrés à Rustyveg.
    pub fn builtin() -> Registry {
        Registry {
            video_fx: rveg_video::fx::builtin(),
            transitions: rveg_video::transition::builtin(),
            video_generators: rveg_video::generator::builtin(),
            audio_fx: rveg_audio::fx::builtin(),
            audio_generators: rveg_audio::source::builtin(),
        }
    }

    pub fn video_fx(&self, id: &str) -> Option<&Arc<dyn VideoFx>> {
        self.video_fx.iter().find(|p| p.info().id == id)
    }

    pub fn transition(&self, id: &str) -> Option<&Arc<dyn TransitionFx>> {
        self.transitions.iter().find(|p| p.info().id == id)
    }

    pub fn video_generator(&self, id: &str) -> Option<&Arc<dyn VideoGenerator>> {
        self.video_generators.iter().find(|p| p.info().id == id)
    }

    pub fn audio_fx(&self, id: &str) -> Option<&Arc<dyn AudioFx>> {
        self.audio_fx.iter().find(|p| p.info().id == id)
    }

    pub fn audio_generator(&self, id: &str) -> Option<&Arc<dyn AudioGenerator>> {
        self.audio_generators.iter().find(|p| p.info().id == id)
    }

    /// Fiche d'un plug-in, quel que soit son type.
    pub fn info(&self, id: &str) -> Option<&'static PluginInfo> {
        None.or_else(|| self.video_fx(id).map(|p| p.info()))
            .or_else(|| self.transition(id).map(|p| p.info()))
            .or_else(|| self.video_generator(id).map(|p| p.info()))
            .or_else(|| self.audio_fx(id).map(|p| p.info()))
            .or_else(|| self.audio_generator(id).map(|p| p.info()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identifiers_are_globally_unique() {
        let r = Registry::builtin();
        let mut ids: Vec<&str> = r
            .video_fx
            .iter()
            .map(|p| p.info().id)
            .chain(r.transitions.iter().map(|p| p.info().id))
            .chain(r.video_generators.iter().map(|p| p.info().id))
            .chain(r.audio_fx.iter().map(|p| p.info().id))
            .chain(r.audio_generators.iter().map(|p| p.info().id))
            .collect();
        let n = ids.len();
        ids.sort();
        ids.dedup();
        assert_eq!(ids.len(), n, "identifiant en double");
        assert!(ids.iter().all(|id| id.starts_with("rveg.")));
        // Chaque paramètre d'un plug-in a un identifiant unique.
        for id in ids {
            let info = r.info(id).unwrap();
            let mut p: Vec<_> = info.params.iter().map(|s| s.id).collect();
            let m = p.len();
            p.sort();
            p.dedup();
            assert_eq!(p.len(), m, "paramètre en double dans {id}");
        }
    }
}
