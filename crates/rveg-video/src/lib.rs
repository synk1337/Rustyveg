//! # rveg-video
//!
//! Rendu vidéo **de référence** sur CPU. Il est volontairement simple et déterministe : c'est la
//! « vérité » contre laquelle le futur moteur GPU (wgpu/WGSL) sera comparé image par image.
//!
//! - [`Frame`] / [`Rgba`] : images flottantes à alpha prémultiplié ;
//! - [`pancrop`] : l'outil Pan/Crop (cadre animé, rotation, suréchantillonnage) ;
//! - [`transition`] : fondu, volets, iris, horloge, poussée, zoom (plug-ins) ;
//! - [`fx`] : effets vidéo animables (plug-ins à paramètres déclarés) ;
//! - [`color`] : colorimétrie (espaces des caméras, étalonnage, courbes, LUT 3D) ;
//! - [`secondary`] : corrections secondaires (qualificateur, fenêtres) et couches de correction ;
//! - [`matching`] : égalisation de plans (statistiques de couleur, réglages qui rapprochent un plan d'une référence) ;
//! - [`tracking`] : suivi de mouvement des fenêtres de correction ;
//! - [`generator`] : sources vidéo et générateurs de médias (plug-ins) ;
//! - [`gpu`] : le portage WGSL de ce rendu, exécuté par le moteur GPU de l'application.

pub mod color;
pub mod draw;
pub mod frame;
pub mod fx;
pub mod generator;
pub mod gpu;
pub mod looks;
pub mod matching;
pub mod pancrop;
pub mod png;
pub mod secondary;
pub mod text;
pub mod tracking;
pub mod transition;

pub use frame::{Frame, Rgba};
pub use fx::{FxContext, VideoFx};
pub use generator::{VideoGenerator, VideoSource};
pub use pancrop::{CropRect, PanCrop};
pub use transition::{Direction, Transition, TransitionFx};
