//! # rveg-engine
//!
//! The project (serializable model), the plug-in registry, the open media, the history,
//! and the render engines that assemble velocity, Pan/Crop, transitions, video effects and the
//! audio chain.
//!
//! Processing order of a video event:
//!
//! ```text
//! media ─▶ velocity/resampling ─▶ event FX ─▶ Pan/Crop ─▶ fade / transition
//!       ─▶ track FX ─▶ opacity + blend mode ─▶ compositing ─▶ output FX
//! ```

pub mod apart;
pub mod archive;
pub mod attached;
pub mod attributes;
pub mod attaching;
pub mod beats;
pub mod between;
pub mod buses;
pub mod by_text;
pub mod cameras;
pub mod changes;
pub mod chapters;
pub mod cross;
pub mod cutout;
pub mod demo;
pub mod document;
pub mod duck;
pub mod edit;
pub mod exchange;
pub mod export;
pub mod facecam;
pub mod filming;
pub mod folders;
pub mod gather;
pub mod highlights;
pub mod loud;
mod lost;
#[cfg(test)]
mod series_tests;
pub mod markers;
pub mod media_folders;
pub mod model;
pub mod moves;
pub mod nested;
pub mod object;
pub mod operator;
pub mod order;
pub mod own_moves;
pub mod pace;
pub mod parts;
pub mod pieces;
pub mod plugins;
pub mod prints;
pub mod registry;
mod repair;
pub mod remusic;
pub mod render_audio;
pub mod render_video;
pub mod runtime;
pub mod same_moment;
pub mod search;
pub mod slots;
pub mod sounds;
pub mod speech;
pub mod speed;
pub mod starters;
pub mod streams;
pub mod subtitles;
pub mod surface;
pub mod takes;
pub mod template;
pub mod timelines;
pub mod track;
pub mod transitions;
pub mod vertical;
pub mod voice_over;
pub mod watch;

pub use beats::{Beat, Beats, Every};
pub use document::{Document, History};
pub use model::*;
pub use prints::frame_prints;
pub use registry::Registry;
pub use render_audio::{AudioRenderer, Levels, render_audio};
pub use render_video::{Copies, FlowKey, GradeSlot, Node, Quality, Reading, cached_flow, forget_flows, event_graded, event_source, framed_from, grade_op, is_matte, match_event, output_size, plan_at, plan_frame, reading, render_at, render_beneath, render_event, render_frame, render_frames, render_frames_with, repeats_frames, run};
pub use runtime::Runtime;
pub use speech::Transcript;
pub use track::{analyze_camera, event_frames};

/// What holds a project together after any change, and does nothing where nothing changed: the sounds
/// go at the speed of their pictures, the folders hold tracks that follow one another, the takes have
/// their media, what goes down while someone speaks knows the tracks that are there, what is seen of a surface
/// goes with it.
pub(crate) fn settle(p: &mut Project) {
    edit::follow_pictures(p);
    folders::tidy(p);
    takes::tidy(p);
    duck::tidy(p);
    cutout::sweep(p);
    filming::link(p);
}
