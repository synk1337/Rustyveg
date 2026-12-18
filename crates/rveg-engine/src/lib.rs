//! # rveg-engine
//!
//! Le projet (modèle sérialisable), le registre des plug-ins, les médias ouverts, l'historique,
//! et les moteurs de rendu qui assemblent vélocité, Pan/Crop, transitions, effets vidéo et
//! chaîne audio.
//!
//! Ordre de traitement d'un événement vidéo :
//!
//! ```text
//! média ─▶ vélocité/rééchantillonnage ─▶ FX d'événement ─▶ Pan/Crop ─▶ fondu / transition
//!       ─▶ FX de piste ─▶ opacité + mode de fusion ─▶ composition ─▶ FX de sortie
//! ```

pub mod demo;
pub mod document;
pub mod edit;
pub mod export;
pub mod model;
pub mod registry;
pub mod render_audio;
pub mod render_video;
pub mod runtime;
pub mod track;

pub use document::{Document, History};
pub use model::*;
pub use registry::Registry;
pub use render_audio::{AudioRenderer, Levels, render_audio};
pub use render_video::{GradeSlot, Node, Quality, event_graded, event_source, grade_op, match_event, output_size, plan_at, plan_frame, render_at, render_frame, render_frames, render_frames_with, run};
pub use runtime::Runtime;
pub use track::{TrackEnd, event_frames, track_window};
