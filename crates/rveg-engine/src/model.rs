//! Modèle de projet : **exactement** ce qui est écrit dans un fichier `.rveg`.
//!
//! Le modèle ne contient que des données (pas de décodeur, pas de processeur DSP) : il se clone,
//! se compare et se sérialise. Les médias ouverts vivent à côté, dans le [`Runtime`](crate::Runtime).
//!
//! Les pistes vidéo sont rangées de haut en bas : la piste 0 est au premier plan. Sur une piste,
//! deux événements qui se chevauchent forment une transition (fondu enchaîné par défaut) : c'est
//! le « chevauchement automatique » qui rend le montage si rapide.

use std::path::PathBuf;

use rveg_core::{Curve, Envelope, FrameRate, Param, PluginRef, Time, VelocityMap};
use rveg_video::PanCrop;
use rveg_video::color::{Grade, Hdr};
use serde::{Deserialize, Serialize};

/// Identifiant stable (média, piste, événement). Ne change jamais, même après déplacement ou
/// réordonnancement : l'interface et l'historique s'y réfèrent.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Id(pub u64);

#[derive(Copy, Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct MotionBlur {
    /// Sous-images moyennées par image (suréchantillonnage temporel).
    pub samples: u32,
    /// Ouverture de l'obturateur en fraction de durée d'image (0,5 = 180°).
    pub shutter: f32,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ProjectSettings {
    pub width: u32,
    pub height: u32,
    pub frame_rate: FrameRate,
    pub sample_rate: u32,
    pub channels: usize,
    /// Flou de mouvement (`None` = désactivé).
    #[serde(default)]
    pub motion_blur: Option<MotionBlur>,
    /// Sortie HDR (Rec.2020 PQ ou HLG) ; `None` : SDR Rec.709.
    #[serde(default)]
    pub hdr: Option<Hdr>,
}

impl Default for ProjectSettings {
    fn default() -> Self {
        ProjectSettings { width: 1920, height: 1080, frame_rate: FrameRate::FPS_30, sample_rate: 48_000, channels: 2, motion_blur: None, hdr: None }
    }
}

/// Fondu d'entrée ou de sortie d'un événement (la « poignée » de coin dans la timeline).
#[derive(Copy, Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Fade {
    pub length: Time,
    pub curve: Curve,
}

impl Default for Fade {
    fn default() -> Self {
        Fade::NONE
    }
}

impl Fade {
    pub const NONE: Fade = Fade { length: Time::ZERO, curve: Curve::Smooth };

    pub fn new(length: Time, curve: Curve) -> Fade {
        Fade { length, curve }
    }

    pub fn is_none(&self) -> bool {
        self.length <= Time::ZERO
    }

    /// Courbe d'un fondu tiré d'un bord d'événement, comme Vegas Pro 2026 (mesuré) : douce pour
    /// la vidéo ; pour le son, rapide à l'entrée et lente à la sortie, la paire qui garde la
    /// puissance à peu près constante dans un fondu enchaîné (le « +3 dB » de Premiere ou
    /// Resolve).
    pub fn default_curve(audio: bool, fade_in: bool) -> Curve {
        match (audio, fade_in) {
            (false, _) => Curve::Smooth,
            (true, true) => Curve::Fast,
            (true, false) => Curve::Slow,
        }
    }

    /// Courbe que prendra ce fondu : la sienne, ou celle par défaut s'il est encore nul et
    /// qu'aucune autre n'a été choisie.
    pub fn curve_or_default(&self, audio: bool, fade_in: bool) -> Curve {
        if self.is_none() && self.curve == Fade::NONE.curve { Fade::default_curve(audio, fade_in) } else { self.curve }
    }

    /// Gain d'un fondu d'entrée à `x` du début.
    pub fn gain_in(&self, x: Time) -> f32 {
        if self.length <= Time::ZERO || x >= self.length {
            1.0
        } else {
            self.curve.shape(x.seconds() / self.length.seconds()) as f32
        }
    }

    /// Gain d'un fondu de sortie à `remaining` de la fin.
    pub fn gain_out(&self, remaining: Time) -> f32 {
        if self.length <= Time::ZERO || remaining >= self.length {
            1.0
        } else {
            1.0 - self.curve.shape(1.0 - remaining.seconds() / self.length.seconds()) as f32
        }
    }
}

/// Choix de l'image source quand la vélocité tombe entre deux images.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Resample {
    /// Image la plus proche : saccadé au ralenti mais net.
    Nearest,
    /// Mélange des deux images voisines.
    #[default]
    Blend,
}

fn one() -> f64 {
    1.0
}

fn yes() -> bool {
    true
}

fn is_one(v: &f64) -> bool {
    *v == 1.0
}

fn is_false(b: &bool) -> bool {
    !*b
}

fn is_zero_time(t: &Time) -> bool {
    *t == Time::ZERO
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct VideoEvent {
    pub id: Id,
    pub media: Id,
    pub start: Time,
    pub length: Time,
    /// Événements liés (vidéo + audio d'un même fichier) : déplacés et coupés ensemble.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group: Option<Id>,
    /// Position dans le média au début de l'événement.
    #[serde(default, skip_serializing_if = "is_zero_time")]
    pub take_offset: Time,
    /// Débit de lecture (Ctrl + glisser le bord), multiplie la vélocité.
    #[serde(default = "one", skip_serializing_if = "is_one")]
    pub playback_rate: f64,
    /// Enveloppe de vélocité (−100 % .. 1000 %).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub velocity: Option<Envelope<f64>>,
    /// Boucler le média s'il est plus court que ce que l'événement consomme.
    #[serde(default = "yes")]
    pub loop_media: bool,
    #[serde(default)]
    pub resample: Resample,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub fx: Vec<PluginRef>,
    /// `None` = réglage par défaut (source entière au ratio de la sortie).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pan_crop: Option<PanCrop>,
    #[serde(default, skip_serializing_if = "Fade::is_none")]
    pub fade_in: Fade,
    #[serde(default, skip_serializing_if = "Fade::is_none")]
    pub fade_out: Fade,
    /// Transition utilisée quand cet événement chevauche le précédent (`None` = fondu enchaîné).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transition: Option<PluginRef>,
    /// Forme de la progression de la transition (douce pour un nouvel événement, comme Vegas).
    #[serde(default)]
    pub transition_curve: Curve,
    /// Étalonnage (panneau Couleur), appliqué à la source avant les effets.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub grade: Option<Grade>,
}

impl VideoEvent {
    pub fn new(id: Id, media: Id, start: Time, length: Time) -> VideoEvent {
        VideoEvent {
            id,
            media,
            start,
            length,
            group: None,
            take_offset: Time::ZERO,
            playback_rate: 1.0,
            velocity: None,
            loop_media: true,
            resample: Resample::Blend,
            fx: Vec::new(),
            pan_crop: None,
            fade_in: Fade::NONE,
            fade_out: Fade::NONE,
            transition: None,
            transition_curve: Curve::Smooth,
            grade: None,
        }
    }

    pub fn end(&self) -> Time {
        self.start + self.length
    }

    pub fn with_velocity(mut self, envelope: Envelope<f64>) -> Self {
        self.velocity = Some(envelope);
        self
    }

    pub fn with_pan_crop(mut self, pan_crop: PanCrop) -> Self {
        self.pan_crop = Some(pan_crop);
        self
    }

    pub fn with_fx(mut self, fx: PluginRef) -> Self {
        self.fx.push(fx);
        self
    }

    pub fn with_transition(mut self, transition: PluginRef, curve: Curve) -> Self {
        self.transition = Some(transition);
        self.transition_curve = curve;
        self
    }

    pub fn with_fades(mut self, fade_in: Fade, fade_out: Fade) -> Self {
        self.fade_in = fade_in;
        self.fade_out = fade_out;
        self
    }

    pub fn with_take_offset(mut self, offset: Time) -> Self {
        self.take_offset = offset;
        self
    }

    pub fn with_resample(mut self, resample: Resample) -> Self {
        self.resample = resample;
        self
    }

    /// Position dans le média (secondes, avant bouclage) à l'instant local `local`.
    pub fn source_seconds(&self, local: Time) -> f64 {
        let advance = match &self.velocity {
            Some(env) => VelocityMap::new(env.clone()).source_offset(local),
            None => local.seconds(),
        };
        self.take_offset.seconds() + self.playback_rate * advance
    }
}

#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BlendMode {
    /// Alpha de la source (mode normal).
    #[default]
    SourceAlpha,
    Add,
    Multiply,
    Screen,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct VideoTrack {
    pub id: Id,
    pub name: String,
    /// Triés par début.
    pub events: Vec<VideoEvent>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub fx: Vec<PluginRef>,
    /// Niveau de composition 0..1.
    pub opacity: Param,
    #[serde(default)]
    pub blend: BlendMode,
    #[serde(default)]
    pub muted: bool,
    /// Solo : s'il y a au moins une piste vidéo en solo, seules celles-là sont rendues.
    #[serde(default, skip_serializing_if = "is_false")]
    pub solo: bool,
    /// Enveloppe d'opacité dessinée sur la timeline (affichage seulement : masquée, elle agit
    /// toujours).
    #[serde(default, skip_serializing_if = "is_false")]
    pub show_opacity: bool,
    /// Étalonnage de toute la piste, avant ses effets.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub grade: Option<Grade>,
}

impl VideoTrack {
    pub fn new(id: Id, name: &str) -> VideoTrack {
        VideoTrack { id, name: name.to_owned(), events: Vec::new(), fx: Vec::new(), opacity: 1.0.into(), blend: BlendMode::SourceAlpha, muted: false, solo: false, show_opacity: false, grade: None }
    }

    /// La piste est-elle rendue ? `any_solo` : une piste vidéo au moins est en solo.
    /// Une piste muette reste muette, même en solo.
    pub fn plays(&self, any_solo: bool) -> bool {
        !self.muted && (self.solo || !any_solo)
    }

    /// Ajoute un événement en gardant l'ordre chronologique.
    pub fn add(&mut self, event: VideoEvent) -> &mut Self {
        let i = self.events.partition_point(|e| e.start <= event.start);
        self.events.insert(i, event);
        self
    }

    pub fn sort(&mut self) {
        self.events.sort_by_key(|e| e.start);
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AudioEvent {
    pub id: Id,
    pub media: Id,
    pub start: Time,
    pub length: Time,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group: Option<Id>,
    #[serde(default, skip_serializing_if = "is_zero_time")]
    pub take_offset: Time,
    #[serde(default)]
    pub gain_db: f32,
    #[serde(default, skip_serializing_if = "Fade::is_none")]
    pub fade_in: Fade,
    #[serde(default, skip_serializing_if = "Fade::is_none")]
    pub fade_out: Fade,
    /// Forme du fondu enchaîné quand cet événement chevauche le précédent : le son qui entre
    /// suit cette courbe, celui qui sort sa réciproque ([`Curve::reciprocal`]), comme Vegas.
    /// Rapide pour un nouvel événement : puissance à peu près constante, pour enchaîner deux
    /// sons différents ; douce (ou linéaire) garde le niveau d'un même son raccordé. Absente du
    /// fichier, elle vaut « douce » (projets d'avant ce réglage).
    #[serde(default = "smooth_curve", skip_serializing_if = "is_smooth_curve")]
    pub transition_curve: Curve,
}

fn smooth_curve() -> Curve {
    Curve::Smooth
}

fn is_smooth_curve(c: &Curve) -> bool {
    *c == Curve::Smooth
}

impl AudioEvent {
    pub fn new(id: Id, media: Id, start: Time, length: Time) -> AudioEvent {
        AudioEvent { id, media, start, length, group: None, take_offset: Time::ZERO, gain_db: 0.0, fade_in: Fade::NONE, fade_out: Fade::NONE, transition_curve: Curve::Fast }
    }

    pub fn end(&self) -> Time {
        self.start + self.length
    }

    pub fn with_gain(mut self, db: f32) -> Self {
        self.gain_db = db;
        self
    }

    pub fn with_fades(mut self, fade_in: Fade, fade_out: Fade) -> Self {
        self.fade_in = fade_in;
        self.fade_out = fade_out;
        self
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AudioTrack {
    pub id: Id,
    pub name: String,
    /// Triés par début.
    pub events: Vec<AudioEvent>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub fx: Vec<PluginRef>,
    pub volume_db: Param,
    /// −1 (gauche) .. 1 (droite).
    pub pan: Param,
    #[serde(default)]
    pub muted: bool,
    /// Solo : s'il y a au moins une piste audio en solo, seules celles-là s'entendent.
    #[serde(default, skip_serializing_if = "is_false")]
    pub solo: bool,
    /// Enveloppes de volume et de balance dessinées sur la timeline (affichage seulement).
    #[serde(default, skip_serializing_if = "is_false")]
    pub show_volume: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub show_pan: bool,
}

impl AudioTrack {
    pub fn new(id: Id, name: &str) -> AudioTrack {
        AudioTrack { id, name: name.to_owned(), events: Vec::new(), fx: Vec::new(), volume_db: 0.0.into(), pan: 0.0.into(), muted: false, solo: false, show_volume: false, show_pan: false }
    }

    /// La piste s'entend-elle ? `any_solo` : une piste audio au moins est en solo.
    /// Une piste muette reste muette, même en solo.
    pub fn plays(&self, any_solo: bool) -> bool {
        !self.muted && (self.solo || !any_solo)
    }

    pub fn add(&mut self, event: AudioEvent) -> &mut Self {
        let i = self.events.partition_point(|e| e.start <= event.start);
        self.events.insert(i, event);
        self
    }

    pub fn sort(&mut self) {
        self.events.sort_by_key(|e| e.start);
    }
}

/// D'où vient un média.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum MediaSource {
    /// Fichier sur disque. Le chemin est stocké tel quel (absolu ou relatif au projet).
    File { path: PathBuf },
    /// Générateur vidéo (couleur unie, texte, mire…) à une taille donnée.
    VideoGenerator { generator: PluginRef, width: u32, height: u32 },
    /// Générateur audio (bruitage, tonalité…).
    AudioGenerator { generator: PluginRef },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct MediaItem {
    pub id: Id,
    pub name: String,
    pub source: MediaSource,
}

/// Repère de la timeline (touche M).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Marker {
    pub time: Time,
    #[serde(default)]
    pub label: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Project {
    pub settings: ProjectSettings,
    #[serde(default)]
    pub media: Vec<MediaItem>,
    /// Piste 0 = premier plan.
    #[serde(default)]
    pub video_tracks: Vec<VideoTrack>,
    #[serde(default)]
    pub audio_tracks: Vec<AudioTrack>,
    /// Effets du bus de sortie vidéo.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub video_output_fx: Vec<PluginRef>,
    /// Étalonnage de l'image finale, avant les effets de sortie.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub video_output_grade: Option<Grade>,
    /// Effets du bus maître audio.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub master_fx: Vec<PluginRef>,
    pub master_volume_db: Param,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub markers: Vec<Marker>,
    /// Prochain identifiant libre.
    pub next_id: u64,
}

impl Default for Project {
    fn default() -> Self {
        Project::new(ProjectSettings::default())
    }
}

impl Project {
    pub fn new(settings: ProjectSettings) -> Project {
        Project {
            settings,
            media: Vec::new(),
            video_tracks: Vec::new(),
            audio_tracks: Vec::new(),
            video_output_fx: Vec::new(),
            video_output_grade: None,
            master_fx: Vec::new(),
            master_volume_db: 0.0.into(),
            markers: Vec::new(),
            next_id: 1,
        }
    }

    pub fn new_id(&mut self) -> Id {
        let id = Id(self.next_id);
        self.next_id += 1;
        id
    }

    /// Ajoute un média et renvoie son identifiant.
    pub fn add_media(&mut self, name: &str, source: MediaSource) -> Id {
        let id = self.new_id();
        self.media.push(MediaItem { id, name: name.to_owned(), source });
        id
    }

    pub fn media_item(&self, id: Id) -> Option<&MediaItem> {
        self.media.iter().find(|m| m.id == id)
    }

    pub fn add_video_track(&mut self, name: &str) -> &mut VideoTrack {
        let id = self.new_id();
        self.video_tracks.push(VideoTrack::new(id, name));
        self.video_tracks.last_mut().expect("piste ajoutée")
    }

    pub fn add_audio_track(&mut self, name: &str) -> &mut AudioTrack {
        let id = self.new_id();
        self.audio_tracks.push(AudioTrack::new(id, name));
        self.audio_tracks.last_mut().expect("piste ajoutée")
    }

    /// Fin du dernier événement.
    pub fn duration(&self) -> Time {
        let v = self.video_tracks.iter().flat_map(|t| t.events.iter().map(|e| e.end()));
        let a = self.audio_tracks.iter().flat_map(|t| t.events.iter().map(|e| e.end()));
        v.chain(a).max().unwrap_or(Time::ZERO)
    }

    /// Nombre d'images à rendre pour couvrir tout le projet.
    pub fn frame_count(&self) -> i64 {
        let rate = self.settings.frame_rate;
        let end = self.duration();
        let n = rate.frame_at(end);
        if rate.time_of_frame(n) < end { n + 1 } else { n }
    }

    /// Vérifie la cohérence du projet **avant** le rendu : un projet invalide est refusé avec
    /// la liste des problèmes, au lieu de planter au milieu d'un export.
    pub fn validate(&self) -> Result<(), Vec<String>> {
        let mut errors = Vec::new();
        let s = &self.settings;
        if s.width == 0 || s.height == 0 || s.width % 2 == 1 || s.height % 2 == 1 || s.width > 16384 || s.height > 16384 {
            errors.push(format!("taille de sortie invalide : {}×{} (dimensions paires requises)", s.width, s.height));
        }
        if FrameRate::reduced(s.frame_rate.num as u64, s.frame_rate.den as u64).is_none() {
            errors.push(format!("cadence d'images invalide : {}/{} (1 à {} im/s)", s.frame_rate.num, s.frame_rate.den, FrameRate::MAX_FPS));
        }
        if !(8_000..=384_000).contains(&s.sample_rate) || !(1..=8).contains(&s.channels) {
            errors.push(format!("format audio invalide : {} Hz, {} canaux", s.sample_rate, s.channels));
        }
        let mut ids = std::collections::HashSet::new();
        let mut check_id = |id: Id, errors: &mut Vec<String>| {
            if !ids.insert(id) || id.0 >= self.next_id {
                errors.push(format!("identifiant {} en double ou hors plage", id.0));
            }
        };
        for m in &self.media {
            check_id(m.id, &mut errors);
        }
        for track in &self.video_tracks {
            check_id(track.id, &mut errors);
            for (i, e) in track.events.iter().enumerate() {
                check_id(e.id, &mut errors);
                let at = format!("piste vidéo « {} », événement {}", track.name, i + 1);
                if self.media_item(e.media).is_none() {
                    errors.push(format!("{at} : média {} introuvable", e.media.0));
                }
                if e.length <= Time::ZERO {
                    errors.push(format!("{at} : durée nulle ou négative"));
                }
                if !(e.playback_rate.is_finite() && e.playback_rate > 0.0) {
                    errors.push(format!("{at} : débit de lecture invalide ({})", e.playback_rate));
                }
                if let Some(prev) = i.checked_sub(1).map(|p| &track.events[p]) {
                    if prev.start > e.start {
                        errors.push(format!("{at} : événements dans le désordre"));
                    }
                    if i >= 2 && track.events[i - 2].end() > e.start {
                        errors.push(format!("{at} : plus de deux événements se chevauchent"));
                    }
                    if prev.end() >= e.end() {
                        errors.push(format!("{at} : entièrement recouvert par l'événement précédent"));
                    }
                }
            }
        }
        for track in &self.audio_tracks {
            check_id(track.id, &mut errors);
            for (i, e) in track.events.iter().enumerate() {
                check_id(e.id, &mut errors);
                let at = format!("piste audio « {} », événement {}", track.name, i + 1);
                if self.media_item(e.media).is_none() {
                    errors.push(format!("{at} : média {} introuvable", e.media.0));
                }
                if e.length <= Time::ZERO {
                    errors.push(format!("{at} : durée nulle ou négative"));
                }
                if i > 0 && track.events[i - 1].start > e.start {
                    errors.push(format!("{at} : événements dans le désordre"));
                }
            }
        }
        if errors.is_empty() { Ok(()) } else { Err(errors) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Courbes par défaut des fondus et fondus enchaînés, relevées dans Vegas Pro 2026.
    #[test]
    fn default_fade_curves_follow_vegas() {
        assert_eq!(Fade::NONE.curve_or_default(false, true), Curve::Smooth);
        assert_eq!(Fade::NONE.curve_or_default(true, true), Curve::Fast);
        assert_eq!(Fade::NONE.curve_or_default(true, false), Curve::Slow);
        // Une courbe déjà choisie, ou un fondu déjà tiré, garde la sienne.
        assert_eq!(Fade { curve: Curve::Linear, ..Fade::NONE }.curve_or_default(true, true), Curve::Linear);
        assert_eq!(Fade::new(Time::from_seconds(1.0), Curve::Smooth).curve_or_default(true, true), Curve::Smooth);
        assert_eq!(AudioEvent::new(Id(1), Id(2), Time::ZERO, Time::from_seconds(1.0)).transition_curve, Curve::Fast);
        assert_eq!(VideoEvent::new(Id(1), Id(2), Time::ZERO, Time::from_seconds(1.0)).transition_curve, Curve::Smooth);
    }

    /// Un fichier d'avant ce réglage (fondu enchaîné audio absent) garde sa courbe douce.
    #[test]
    fn old_audio_crossfades_stay_smooth() {
        let json = r#"{"id":1,"media":2,"start":0,"length":705600000}"#;
        let e: AudioEvent = serde_json::from_str(json).unwrap();
        assert_eq!(e.transition_curve, Curve::Smooth);
        let saved = serde_json::to_string(&AudioEvent::new(Id(1), Id(2), Time::ZERO, Time::from_seconds(1.0))).unwrap();
        assert!(saved.contains("\"transition_curve\":\"fast\""), "{saved}");
    }
}
