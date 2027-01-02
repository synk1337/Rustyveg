//! Main window: menus, preview and transport, timeline; around them, the dockable panels
//! (see `dock`).

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use rveg_core::Time;
use rveg_core::i18n::{self, n_};
use rveg_core::{tr, trn};
use rveg_engine::edit::{self, Kind};
use rveg_engine::pace::{Pace, picture_among};
use rveg_engine::pieces::{self, Piece};
use rveg_engine::document::Damage;
use rveg_engine::{Document, Id, Project, Quality, Runtime, document};
use rveg_video::Reading;
use eframe::egui::{self, Color32, Key, Modifiers};

use crate::autosave::Autosaves;
use crate::close_view::{CloseView, Stage};
use crate::color_ui::{self, ColorPanel, Pick};
use crate::dock::{Dock, Tab};
use crate::export_ui::ExportDialog;
use crate::file_drop::{self, Files};
use crate::full_screen::{Ask, FullScreen, Place, Seen};
use crate::gpu;
use crate::gallery::{CompareRef, Gallery, GalleryRequest};
use crate::media_ui;
use crate::mixer::Mixer;
use crate::pancrop_ui::PanCropEditor;
use crate::photo::{self, Photos, Shot};
use crate::playback::Playback;
use crate::edge_view::{self, Side};
use crate::memory::{Budget, Memory};
use crate::preview::{Cut, Finer, Preview};
use crate::robot::{Robot, Wish};
use crate::scopes::{self, Scopes};
use crate::source_viewer::Viewer;
use crate::spots_ui::To;
use crate::theme;
use crate::timeline::{DropSpot, Timeline, snap_to_frame};
use crate::tools::{self, Mode, Tool};
use crate::keys::{Choice, Cmd, Profile};
use crate::keys_ui::KeysWindow;
use crate::update::{self, Updater};
use crate::{exchange_ui, icons, inspector, keys, outside, panels, user_file};

mod commands;
pub(crate) use commands::parse_time;
pub use commands::{claim_clipboard, event_name};

/// What can be dragged from the panels onto the timeline.
#[derive(Clone, Debug)]
pub enum Payload {
    /// Media or pieces of media, with their names: placed one after another.
    Media(Vec<(String, Piece)>),
    VideoFx(crate::fx_library::Pick),
    AudioFx(crate::audio_library::Pick),
    Sound(crate::sound_library::Pick),
    Transition(crate::library::Pick),
}

/// Effect chain shown in the "Effects" panel.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum FxTarget {
    /// A video event.
    Event(Id),
    /// An audio event.
    AudioEvent(Id),
    VideoTrack(Id),
    AudioTrack(Id),
    /// An audio bus.
    Bus(Id),
    /// The project's video output.
    VideoOutput,
    /// Audio master bus.
    Master,
}

impl FxTarget {
    /// Audio effects.
    pub fn is_sound(self) -> bool {
        matches!(self, FxTarget::AudioEvent(_) | FxTarget::AudioTrack(_) | FxTarget::Bus(_) | FxTarget::Master)
    }
}

/// State shared by all the panels.
pub struct State {
    pub doc: Document,
    pub rt: Arc<Runtime>,
    pub(crate) rt_revision: u64,
    /// Files on their way ([`crate::opening`]), and how many times some have arrived.
    pub(crate) opening: Vec<crate::opening::Opening>,
    pub(crate) arrivals: u64,
    /// What to refresh when they arrive (`None`: they are waited for).
    pub(crate) window: Option<egui::Context>,
    pub cursor: Time,
    /// The cursor was moved by the user (playback restarts from there).
    pub cursor_moved: bool,
    pub selection: Vec<Id>,
    pub selected_track: Option<(Kind, usize)>,
    /// The tracks chosen along with it ([`State::picked_tracks`]).
    pub tracks: Vec<Id>,
    /// The audio bus chosen in the mixer, if nothing else is; and the one whose name is to be typed there.
    pub selected_bus: Option<Id>,
    /// The master bus is chosen there, and nothing else is.
    pub selected_master: bool,
    pub name_bus: Option<Id>,
    /// The buses that have envelopes are not on the timeline for now.
    pub hide_buses: bool,
    /// The track last clicked among the clips: what is copied goes there.
    pub aimed: Option<Aimed>,
    /// Clips are copied (Ctrl+C), ready to be pasted.
    pub clips_copied: bool,
    pub selected_media: Option<Id>,
    /// In and out points of the media: what is placed of them (saved with the view).
    pub marks: BTreeMap<Id, (Time, Time)>,
    /// The markers of the timeline that are chosen, and their list.
    pub markers: crate::markers_ui::Markers,
    /// The "Project media" panel, and the media opened in the source viewer.
    pub media: crate::media_ui::MediaPanel,
    pub source: crate::source_viewer::Source,
    /// Light copies of the heavy videos.
    pub proxies: crate::proxies::Proxies,
    /// The project is playing.
    pub playing: bool,
    /// The voice being recorded, seen on its track.
    pub live: Option<crate::record_ui::Live>,
    /// Time that the timeline must bring into view.
    pub show_time: Option<Time>,
    /// The timeline is to show the whole project.
    pub show_all: bool,
    pub snapping: bool,
    /// The points of the speed and of the frame (Pan/Crop) follow the edges of a clip that is
    /// trimmed (see [`State::trim`]).
    pub points_follow: bool,
    /// Ripple editing (Ctrl+L): what follows an edit shifts along with it.
    pub ripple: edit::Ripple,
    /// Scope chosen for rippling, restored when it is turned back on.
    pub ripple_scope: edit::Ripple,
    pub status: String,
    /// "Live" change in progress (slider of a setting…): recorded in the history when the mouse
    /// is released.
    pub live_label: Option<&'static str>,
    /// Event shown in the Pan/Crop panel (otherwise: the selected event).
    pub pancrop: Option<Id>,
    /// Chain shown in the "Effects" panel (otherwise: the selection).
    pub fx_target: Option<FxTarget>,
    /// Panels to show (or to toggle, `true`) at the end of the frame.
    pub tab_requests: Vec<(Tab, bool)>,
    /// Files chosen in a panel, imported by the application on the next frame.
    pub import: Option<Vec<PathBuf>>,
    /// Render region (start < end), drawn in the band above the ruler: export can be limited to
    /// it, and looped playback repeats it.
    pub region: Option<(Time, Time)>,
    /// The region has just been drawn (or chosen): the playhead is at its start and playback
    /// stops at its end. Placing the cursor elsewhere turns this mode off.
    pub region_play: bool,
    /// The region was made by double-clicking this clip: like a selection, it goes away when
    /// the cursor is placed outside it or the clip is no longer selected (unless it was changed).
    pub region_of_clip: Option<Id>,
    /// A panel asks to play from the cursor (done on the next frame).
    pub play: bool,
    /// A panel asks for this command (the same).
    pub asked: Option<Cmd>,
    /// Clips whose words are to be written, asked for in their menu.
    pub caption: Option<Vec<Id>>,
    /// Clips to be framed again by themselves, asked for in their menu.
    pub upright: Option<Vec<Id>>,
    /// Listening to the voices of the project, and its transcript.
    pub speech: crate::listening::Listener,
    pub ai: crate::ai_ui::Ai,
    /// The audio plug-ins of the computer.
    pub plugins: crate::plugins_ui::Plugins,
    /// Those of their windows that are open.
    pub windows: crate::plugin_windows::Windows,
    /// The edit of another program the project was made of: it is saved beside it.
    pub from_edit: Option<PathBuf>,
    pub text: crate::text_ui::TextPanel,
    /// The best moments of the recordings.
    pub highlights: crate::highlights_ui::Highlights,
    /// Clips and media being put in time by their sound.
    pub aligning: crate::align_ui::Aligning,
    pub separating: crate::separate_ui::Separating,
    /// The templates, and the places of the montage.
    pub templates: crate::templates_ui::Templates,
    /// Files chosen for the montage, imported by the application on the next frame.
    pub placing: Option<(Vec<PathBuf>, To)>,
    /// The RAM preview, shown in the band of the region.
    pub ram: Option<crate::preview::RamBand>,
    /// Target of the Color panel chosen by hand (track, output); otherwise the clip.
    pub color_target: Option<FxTarget>,
    /// The tabs of the timelines, and whether another one was just opened.
    pub timelines: crate::timelines_ui::Tabs,
    pub takes: crate::takes_ui::Lists,
    /// What is looked for on the timelines.
    pub search: crate::search_ui::Search,
    pub turned: bool,
    /// Before / after comparison: position of the curtain in the preview (0..1).
    pub compare: Option<f32>,
    /// Gallery frame shown to the left of the curtain (in place of the "before").
    pub compare_ref: Option<CompareRef>,
    /// Requests to the gallery (capture, matching), handled at the end of the frame.
    pub gallery_requests: Vec<GalleryRequest>,
    /// Zebras on the clipped highlights of the preview.
    pub zebra: bool,
    /// Eyedropper active: the next click in the preview measures a color.
    pub pick: Option<Pick>,
    /// Copied color grade ("Paste" in the Color panel or a clip's menu).
    pub grade_clipboard: Option<rveg_video::color::Grade>,
    /// Layer adjusted in the Color panel: 0 = primary correction, n = n-th layer.
    pub color_layer: usize,
    /// Window of that adjusted layer (handles in the preview).
    pub color_window: Option<usize>,
    /// Mask of the layer shown in the preview.
    pub mask_style: Option<rveg_video::secondary::MaskStyle>,
    /// Effect mask adjusted in the preview: (chain, effect, window).
    pub fx_mask: Option<(FxTarget, usize, usize)>,
    /// The keyframes of the Effects panel ([`crate::fx_keys`]), and the height of their buttons as
    /// last laid out (one or two rows).
    pub fx_keys: crate::keys_view::KeysView<Vec<rveg_core::PluginRef>>,
    pub fx_keys_row: f32,
    /// The Curves panel ([`crate::curves_ui`]).
    pub curves: crate::curves_ui::Curves,
    /// Analysis of a clip's camera, for its stabilization.
    pub stabilizing: crate::stabilize_ui::Stabilizing,
    /// The beat of the music, and the speed ramps.
    pub rhythm: crate::rhythm::Rhythm,
    /// What goes down while someone speaks, and the voices found for it.
    pub ducking: crate::duck_ui::Ducking,
    pub loudness: crate::loud_ui::Listening,
    pub own_ramps: crate::ramps::OwnRamps,
    pub attributes: crate::attributes_ui::Settings,
    pub own_moves: crate::own_moves_ui::OwnMoves,
    /// The shapes of a curve the user keeps, and the one copied.
    pub shapes: crate::shapes::Shapes,
    /// Keyframes copied.
    pub keys_clip: crate::keys_clip::KeysClip,
    /// The camera moves given to clips, and their options.
    pub moves: crate::moves_ui::Moves,
    /// Reframing in the preview.
    pub reframe: crate::reframe::Reframe,
    /// Several cameras side by side in the preview.
    pub cameras: crate::cameras_ui::Cameras,
    /// Drawing masks in the preview.
    pub masks: crate::masks::Masks,
    /// The objects cut out of the pictures.
    pub cutouts: crate::cutouts::Cutouts,
    /// The crosses put on objects, to follow them.
    pub crosses: crate::crosses::Crosses,
    /// What is put in the place a clip was filmed in.
    pub scene: crate::in_scene::InScene,
    /// Keyboard trimming (numpad 7 / 9, [ / ]): the event and its edge (`true`: the start).
    pub trim_edge: Option<(Id, bool)>,
    /// Where the playhead was when that edge was chosen: the preview shows the edge until it leaves.
    pub trim_from: Option<Time>,
    /// The ends of clips held in the timeline: the preview shows their frames.
    pub edges: Vec<crate::edge_view::Held>,
    /// The transitions picked on the timeline, and the one copied.
    pub transitions: crate::transition_ui::Picked,
    /// Transitions library: favorites, presets, thumbnails (kept from one project to the next).
    pub library: crate::library::Library,
    /// Video FX library: favorites, presets, thumbnails, the effect shown in the preview.
    pub fx_library: crate::fx_library::FxLibrary,
    /// The Open Flare panel: its favorites, the user's own flares.
    pub flares: crate::flare_ui::Flares,
    pub audio_library: crate::audio_library::AudioLibrary,
    /// Sound effects library: favorites, folders (kept from one project to the next).
    pub sounds: crate::sound_library::SoundLibrary,
        /// What the Audio FX library's ▶ asked to hear (the app plays it on a second output).
    pub audition: Option<crate::audio_library::Audition>,
    /// Effects copied in the Effects panel (kept from one project to the next).
    pub fx_clipboard: Vec<rveg_core::PluginRef>,
    /// The same for audio effects.
    pub audio_fx_clipboard: Vec<rveg_core::PluginRef>,
    /// Blend mode hovered in a menu, shown by the preview.
    pub blend_hover: crate::compositing_ui::BlendHover,
    /// Edit tool of the timeline (toolbar, D / Shift+D / Ctrl+D), and the Normal tool's mode.
    pub tool: Tool,
    pub mode: Mode,
}

impl State {
    /// With its files open.
    #[cfg(test)]
    pub(crate) fn new(doc: Document) -> State {
        State::open(doc, None)
    }

    /// The files are opened in the background and `window` is refreshed when they arrive.
    pub(crate) fn open(doc: Document, window: Option<egui::Context>) -> State {
        let mut rt = Runtime::new(Arc::new(rveg_engine::Registry::builtin()));
        rt.settle_in(doc.path.as_ref().and_then(|p| p.parent().map(|d| d.to_path_buf())));
        // Render region and cursor restored as saved with the project.
        let view = doc.view.clone();
        let mut st = State {
            rt_revision: !doc.revision(),
            doc,
            rt: Arc::new(rt),
            opening: Vec::new(),
            arrivals: 0,
            window,
            cursor: view.cursor,
            cursor_moved: true,
            selection: Vec::new(),
            selected_track: None,
            tracks: Vec::new(),
            selected_bus: None,
            selected_master: false,
            name_bus: None,
            hide_buses: false,
            aimed: None,
            clips_copied: false,
            selected_media: None,
            marks: view.marks,
            markers: Default::default(),
            media: Default::default(),
            source: Default::default(),
            proxies: Default::default(),
            playing: false,
            live: None,
            show_time: None,
            show_all: false,
            snapping: true,
            points_follow: true,
            ripple: edit::Ripple::Off,
            ripple_scope: edit::Ripple::Tracks,
            status: String::new(),
            live_label: None,
            pancrop: None,
            fx_target: None,
            blend_hover: None,
            tab_requests: Vec::new(),
            import: None,
            region: view.region,
            region_play: false,
            region_of_clip: None,
            play: false,
            asked: None,
            caption: None,
            upright: None,
            speech: Default::default(),
            ai: Default::default(),
            plugins: Default::default(),
            windows: Default::default(),
            from_edit: None,
            text: Default::default(),
            highlights: Default::default(),
            aligning: Default::default(),
            separating: Default::default(),
            templates: Default::default(),
            placing: None,
            ram: None,
            color_target: None,
            timelines: Default::default(),
            takes: Default::default(),
            search: Default::default(),
            turned: false,
            compare: None,
            compare_ref: None,
            gallery_requests: Vec::new(),
            zebra: false,
            pick: None,
            grade_clipboard: None,
            color_layer: 0,
            color_window: None,
            fx_mask: None,
            fx_keys: Default::default(),
            fx_keys_row: 0.0,
            curves: Default::default(),
            mask_style: None,
            stabilizing: Default::default(),
            rhythm: Default::default(),
            ducking: Default::default(),
            loudness: Default::default(),
            own_ramps: Default::default(),
            attributes: Default::default(),
            own_moves: Default::default(),
            shapes: Default::default(),
            keys_clip: Default::default(),
            moves: Default::default(),
            masks: Default::default(),
            crosses: Default::default(),
            scene: Default::default(),
            cutouts: Default::default(),
            reframe: Default::default(),
            cameras: Default::default(),
            trim_edge: None,
            trim_from: None,
            edges: Vec::new(),
            library: Default::default(),
            fx_library: Default::default(),
            flares: Default::default(),
            audio_library: Default::default(),
            sounds: Default::default(),
            audition: None,
            transitions: Default::default(),
            fx_clipboard: Vec::new(),
            audio_fx_clipboard: Vec::new(),
            tool: Tool::Normal,
            mode: Mode::Normal,
        };
        st.sync_runtime();
        st
    }

    /// What is saved beside the project.
    pub fn view(&self) -> document::View {
        document::View { region: self.region, cursor: self.cursor, marks: self.marks.clone(), ..self.doc.view.clone() }
    }

    /// Something that may open another timeline (its tab, the history): one is then where one was on
    /// it, and nothing of the one before stays aimed at.
    pub fn keeping_place<R>(&mut self, act: impl FnOnce(&mut Document) -> R) -> R {
        let turns = self.doc.turns();
        self.doc.view = self.view();
        let out = act(&mut self.doc);
        if self.doc.turns() == turns {
            return out;
        }
        (self.cursor, self.region) = (self.doc.view.cursor, self.doc.view.region);
        (self.cursor_moved, self.turned) = (true, true);
        (self.region_play, self.region_of_clip) = (false, None);
        self.selection.clear();
        (self.selected_track, self.selected_bus, self.selected_master, self.aimed, self.trim_edge, self.trim_from) = (None, None, false, None, None, None);
        (self.pancrop, self.fx_target, self.color_target, self.fx_mask) = (None, None, None, None);
        self.transitions.ids.clear();
        out
    }

    /// Chooses the timeline's edit tool (and the Normal tool's mode); the status bar says what
    /// it does.
    pub fn set_tool(&mut self, tool: Tool, mode: Mode) {
        self.tool = tool;
        self.mode = mode;
        self.status = tr!("{tool}: {help}", tool = tools::active_name(tool, mode), help = tools::active_help(tool, mode));
    }

    /// Shows a panel (in front in its group, or as a window if it was closed).
    pub fn show_tab(&mut self, tab: Tab) {
        self.tab_requests.push((tab, false));
    }

    /// Places the cursor (user gesture: playback limited to the region stops).
    pub fn set_cursor(&mut self, t: Time) {
        self.cursor = t.max(Time::ZERO);
        self.cursor_moved = true;
        self.region_play = false;
        if self.region_of_clip.is_some() && self.region.is_some_and(|(a, b)| self.cursor < a || self.cursor > b) {
            self.region = None;
            self.region_of_clip = None;
        }
    }

    /// The region made by double-clicking a clip goes away once that clip is no longer selected;
    /// changed by hand (or the clip moved), it stays as an ordinary region.
    pub fn settle_clip_region(&mut self) {
        let Some(id) = self.region_of_clip else { return };
        if self.region != edit::span(&self.doc.project, id).map(|(a, b, _)| (a, b)) {
            self.region_of_clip = None;
        } else if !self.selection.contains(&id) {
            self.region = None;
            self.region_of_clip = None;
            self.region_play = false;
        }
    }

    /// Render region drawn or chosen: the playhead goes to its start, and playback will stop at
    /// its end (to return to its start), as long as the cursor is not moved.
    pub fn use_region(&mut self) {
        if let Some((a, _)) = self.region {
            self.set_cursor(a);
            self.region_play = true;
        }
    }

    /// Replaces the project during a gesture (drag), only if it changed: otherwise the preview
    /// would restart its render every frame without ever displaying it.
    pub fn set_live_project(&mut self, mut project: Project) {
        rveg_engine::edit::follow_pictures(&mut project);
        if project != self.doc.project {
            self.doc.project = project;
            self.doc.touch();
        }
    }

    /// During a gesture that moves the edges of clips: their points follow, if asked for.
    pub fn follow_edges(&self, project: &mut Project) {
        if self.points_follow {
            edit::points_follow_edges(self.doc.baseline(), project);
        }
    }

    /// A step of the history that moves the edges of clips; see [`State::follow_edges`].
    pub fn trim(&mut self, label: &str, f: impl FnOnce(&mut Project)) -> bool {
        let follow = self.points_follow;
        self.doc.edit(label, |p| {
            let before = follow.then(|| p.clone());
            f(p);
            if let Some(before) = before {
                edit::points_follow_edges(&before, p);
            }
        })
    }

    /// Signals a live change (see `live_label`).
    pub fn live(&mut self, label: &'static str) {
        self.doc.touch();
        self.live_label = Some(label);
    }

    /// Splits at the cursor (S): the selected events, or failing that all those under the cursor.
    pub fn split_selection(&mut self) {
        self.split_at_cursor(false);
    }

    /// Splits everything at the cursor, whatever is selected.
    pub fn split_all_tracks(&mut self) {
        self.split_at_cursor(true);
    }

    /// The time of the cursor for these clips, cut or brought there: on a frame if there is a picture
    /// among them, right there for sounds alone.
    pub fn cursor_for(&self, ids: &[Id]) -> Time {
        let p = &self.doc.project;
        self.cursor_at(if ids.is_empty() || picture_among(p, ids).is_some() { Pace::Frames(Time::ZERO) } else { Pace::Free })
    }

    pub fn cursor_at(&self, pace: Pace) -> Time {
        // At rest, a sound is cut where the cursor is; during playback it runs between two samples.
        pace.land(&self.doc.project.settings, Time::ZERO, self.cursor, !self.playing)
    }

    fn split_at_cursor(&mut self, all: bool) {
        let under = |p: &Project, id: Id, t: Time| edit::span(p, id).is_some_and(|(s, e, _)| s < t && t < e);
        let p = &self.doc.project;
        let mut t = self.cursor_for(&self.selection);
        let mut targets: Vec<Id> = self.selection.iter().copied().filter(|id| !all && under(p, *id, t)).collect();
        if targets.is_empty() {
            let clips = || p.video_tracks.iter().flat_map(|tr| tr.events.iter().map(|e| e.id)).chain(p.audio_tracks.iter().flat_map(|tr| tr.events.iter().map(|e| e.id)));
            t = self.cursor_at(Pace::Frames(Time::ZERO));
            targets = clips().filter(|id| under(p, *id, t)).collect();
            // Nothing but sounds there.
            if picture_among(p, &targets).is_none() {
                t = self.cursor_at(Pace::Free);
                targets = clips().filter(|id| edit::audio_event(p, *id).is_some() && under(p, *id, t)).collect();
            }
        }
        if targets.is_empty() {
            self.status = tr!("Nothing to split under the cursor").into();
            return;
        }
        let mut right = Vec::new();
        self.doc.edit(n_("Split"), |p| {
            for id in &targets {
                // A group member may have been cut along with the previous one.
                if under(p, *id, t) {
                    right.extend(edit::split(p, *id, t));
                }
            }
        });
        self.selection = right;
    }

    pub fn delete_selection(&mut self) {
        if self.selection.is_empty() {
            return;
        }
        let ids = std::mem::take(&mut self.selection);
        let ripple = self.ripple;
        self.doc.edit(if ripple.is_on() { n_("Ripple delete") } else { n_("Delete") }, |p| edit::delete_ripple(p, &ids, ripple));
        if self.pancrop.is_some_and(|id| ids.contains(&id)) {
            self.pancrop = None;
        }
    }

    /// Turns the clips `ids` off, or back on once they all are; a picture with its sounds.
    pub fn turn_clips(&mut self, ids: &[Id]) {
        let p = &self.doc.project;
        let (n, off) = (rveg_engine::attributes::count(p, ids), !edit::are_off(p, ids));
        self.doc.edit(if off { n_("Turn off") } else { n_("Turn back on") }, |p| edit::turn(p, ids, off));
        self.status = if off { trn!("{n} clip turned off: it stays there, neither seen nor heard", "{n} clips turned off: they stay there, neither seen nor heard", n) } else { trn!("{n} clip turned back on", "{n} clips turned back on", n) };
    }

    /// Ctrl+L: turns ripple editing on or off (with the last chosen scope).
    pub fn toggle_ripple(&mut self) {
        self.set_ripple(if self.ripple.is_on() { edit::Ripple::Off } else { self.ripple_scope });
    }

    pub fn set_ripple(&mut self, mode: edit::Ripple) {
        self.ripple = mode;
        if mode.is_on() {
            self.ripple_scope = mode;
        }
        self.status = match mode {
            edit::Ripple::Off => tr!("Ripple editing off").into(),
            m => keys::with_key(&tr!("Ripple editing: {mode}  ·  deleting closes the gap, trimming or moving pulls what follows, dropping media inserts it", mode = m.label().to_lowercase()), Cmd::Ripple),
        };
    }

    pub fn group_selection(&mut self) {
        let ids = self.selection.clone();
        self.doc.edit(n_("Group"), |p| {
            let g = p.new_id();
            for id in &ids {
                set_group(p, *id, Some(g));
            }
        });
    }

    pub fn ungroup_selection(&mut self) {
        let ids: Vec<Id> = self.selection.iter().flat_map(|id| edit::with_group(&self.doc.project, *id)).collect();
        self.doc.edit(n_("Ungroup"), |p| {
            for id in &ids {
                set_group(p, *id, None);
            }
        });
    }
}

fn set_group(p: &mut Project, id: Id, g: Option<Id>) {
    if let Some(e) = edit::video_event_mut(p, id) {
        e.group = g;
    } else if let Some(e) = edit::audio_event_mut(p, id) {
        e.group = g;
    }
}

/// With those of camcorders (mts, mod, tod, dv), of DVDs (vob) and of television (ts, m2t).
pub(crate) const VIDEO_EXT: [&str; 23] = ["mp4", "mov", "m4v", "mkv", "avi", "webm", "mts", "m2ts", "m2t", "ts", "mxf", "wmv", "flv", "f4v", "mpg", "mpeg", "m2v", "vob", "mod", "tod", "dv", "ogv", "3gp"];
pub(crate) const IMAGE_EXT: [&str; 13] = ["png", "jpg", "jpeg", "bmp", "tif", "tiff", "webp", "tga", "gif", "exr", "hdr", "dpx", "jp2"];
pub(crate) const AUDIO_EXT: [&str; 10] = ["wav", "mp3", "flac", "ogg", "opus", "m4a", "aac", "aif", "aiff", "wma"];

/// A sound file, by its extension.
pub fn is_audio_file(path: &std::path::Path) -> bool {
    path.extension().and_then(|e| e.to_str()).is_some_and(|e| AUDIO_EXT.iter().any(|a| e.eq_ignore_ascii_case(a)))
}

/// A picture that does not move, by its extension.
pub fn is_photo(path: &std::path::Path) -> bool {
    path.extension().and_then(|e| e.to_str()).is_some_and(|e| IMAGE_EXT.iter().any(|a| e.eq_ignore_ascii_case(a)) && !["gif", "webp"].iter().any(|a| e.eq_ignore_ascii_case(a)))
}

/// A video, image or sound file, by its extension.
pub fn is_media_file(path: &std::path::Path) -> bool {
    is_audio_file(path) || path.extension().and_then(|e| e.to_str()).is_some_and(|e| VIDEO_EXT.iter().chain(&IMAGE_EXT).any(|a| e.eq_ignore_ascii_case(a)))
}

/// Frames per second that the preview computes at most during playback (the screen shows no more).
const PREVIEW_MAX_FPS: f64 = 120.0;

/// During playback at `speed`, the preview only computes one frame out of `preview_step` (on a
/// fixed grid, so that the cache and the RAM preview serve from one frame to the next).
pub(crate) fn preview_step(rate: rveg_core::FrameRate, speed: f64) -> i64 {
    (rate.fps() * speed.abs().max(1.0) / PREVIEW_MAX_FPS).ceil().max(1.0) as i64
}
/// Shuttle: maximum speed (repeated L or J) and slow motion (K + J or L).
pub(crate) const MAX_SHUTTLE: f64 = 8.0;
pub(crate) const SLOW_SHUTTLE: f64 = 0.25;

/// Displayed shuttle speed: "×¼", "×2"…
pub(crate) fn speed_label(speed: f64) -> String {
    let s = speed.abs();
    if (s - 0.25).abs() < 1e-9 { "×¼".to_owned() } else if (s - 0.5).abs() < 1e-9 { "×½".to_owned() } else { format!("×{s}") }
}

/// Import dialog: videos, images and sounds.
pub fn pick_media() -> Option<Vec<PathBuf>> {
    let all: Vec<&str> = VIDEO_EXT.iter().chain(&IMAGE_EXT).chain(&AUDIO_EXT).copied().collect();
    let dialog = rfd::FileDialog::new()
        .set_title(tr!("Import media"))
        .add_filter(tr!("Media files"), &all)
        .add_filter(tr!("Video files"), &VIDEO_EXT)
        .add_filter(tr!("Image files"), &IMAGE_EXT)
        .add_filter(tr!("Audio files"), &AUDIO_EXT)
        .add_filter(tr!("All files"), &["*"]);
    outside::pick_files(dialog)
}

/// What playback at `speed` asks of the preview: at a normal pace or slower, the decoders follow.
pub fn preview_use(rate: rveg_core::FrameRate, speed: f64) -> crate::preview::Use {
    let each = preview_step(rate, speed) as f64 / rate.fps() / speed.abs().max(0.01) * 1000.0;
    crate::preview::Use::Playing { any_copy: speed < 0.0 || speed > 1.5, each: each as f32 }
}

/// "29.97", "25"… (the decimal separator follows the language).
pub fn fps_label(rate: rveg_core::FrameRate) -> String {
    let fps = rate.fps();
    if (fps - fps.round()).abs() < 1e-6 { format!("{}", fps.round()) } else { i18n::decimal(fps, 3).trim_end_matches('0').to_owned() }
}

#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub enum QualityMode {
    Draft,
    Preview,
    Good,
    Best,
}

impl QualityMode {
    const ALL: [QualityMode; 4] = [QualityMode::Draft, QualityMode::Preview, QualityMode::Good, QualityMode::Best];

    fn label(self) -> &'static str {
        i18n::tr(self.name())
    }

    /// English name (capture report).
    fn name(self) -> &'static str {
        match self {
            QualityMode::Draft => n_("Draft (¼)"),
            QualityMode::Preview => n_("Preview (½)"),
            QualityMode::Good => n_("Good (full)"),
            QualityMode::Best => n_("Best (full + blur)"),
        }
    }

    fn quality(self) -> Quality {
        match self {
            QualityMode::Draft => Quality::preview(0.25),
            QualityMode::Preview => Quality::preview(0.5),
            QualityMode::Good => Quality::preview(1.0),
            QualityMode::Best => Quality::FULL,
        }
    }
}

/// A track clicked in the timeline, beside its header.
#[derive(Clone, Copy, Debug)]
pub struct Aimed {
    pub kind: Kind,
    pub track: Id,
    /// Clicked since the last copy: a paste goes there. Otherwise it goes where the copy comes from.
    pub since_copy: bool,
}

/// Action waiting for an answer to "Save changes?".
enum Pending {
    /// New project; `properties`: then open its properties (Ctrl+N, like Vegas).
    New { properties: bool },
    Open(Option<PathBuf>),
    Demo,
    Quit,
    /// Run the verified installer of a new version, then close.
    Update(PathBuf),
    /// A version of a project, back in it.
    Recover(PathBuf, Option<PathBuf>),
    /// A new project made of a template, with its name.
    Template(String, Box<Project>),
    /// An edit of another program.
    Edit(Box<exchange_ui::Arrival>),
}

pub struct App {
    st: State,
    timeline: Timeline,
    preview: Preview,
    /// The ends of clips the preview shows in place of the frame of the playhead, while they are
    /// trimmed; the second one has a preview of its own.
    sides: Vec<Side>,
    second: Option<Preview>,
    /// How close the preview is looked at, its frame with the pixels this takes, and how wide it is
    /// on screen (in project widths) when it is closer.
    close: CloseView,
    finer: Finer,
    /// The cameras of a clip side by side, in place of the preview.
    wall: crate::cameras_ui::Wall,
    wide: Option<f32>,
    playback: Playback,
        /// Second output for the Audio FX library's ▶ (opened the first time), and the project
        /// it is playing.
    listener: Option<(Playback, Arc<Project>)>,
    /// Renders and plays the media opened in the source viewer.
    viewer: Viewer,
    /// Files being opened in the background, before they join the project.
    imports: Vec<Import>,
    pancrop: PanCropEditor,
    dock: Dock,
    mixer: Mixer,
    color: ColorPanel,
    scopes: Scopes,
    gallery: Gallery,
    /// The picture alone, on whole screens.
    full: FullScreen,
    photos: Photos,
    /// The computer was asked to stay awake: something plays.
    awake: bool,
    updater: Updater,
    quality: QualityMode,
    /// GPU (rendering of the preview and the export), opened in the background.
    gpu: gpu::Shared,
    snapshot: (u64, Arc<Project>),
    autosaves: Autosaves,
    versions: crate::versions_ui::Versions,
    pending: Option<Pending>,
    allow_close: bool,
    /// The window is minimized, and the interface has been asked for all the same: see `logic`.
    unseen: bool,
    /// The title the window was given.
    title: String,
    /// What was to close the editor while there are exports: asked about.
    leaving: Option<Pending>,
    /// Edits of other programs, being opened.
    exchange: exchange_ui::Exchange,
    send: crate::send_ui::Send,
    gather: crate::gather_ui::Gather,
    fit: bool,
    loop_playback: bool,
    /// Playback started inside the render region: looping repeats it (started outside, it plays
    /// on, the region does not pull the cursor back).
    loop_region: bool,
    /// Slow motion in progress (K held with J or L): releasing pauses.
    slow_shuttle: bool,
    export: ExportDialog,
    captions: crate::captions_ui::Captions,
    vertical: crate::vertical_ui::Vertical,
    /// A voice recorded on the timeline, and what waits for it to be there.
    recorder: crate::record_ui::Recorder,
    after_voice: Option<Pending>,
    /// Automated check: PNG screenshot then close (`RUSTYVEG_CAPTURE`).
    capture: Option<Capture>,
    /// The bench: gestures at random (`RUSTYVEG_ROBOT`).
    robot: Option<Robot>,
    /// Shortcuts window (F1), and the question of the first start.
    keys: KeysWindow,
    /// "Go to" (Ctrl+G): typed text, and whether the field has already received focus.
    goto: Option<(String, bool)>,
    /// Alt+D typed at this moment: the next key chooses a layout.
    layout_chord: Option<f64>,
    /// Copied events (Ctrl+C), kept from one project to the next.
    clipboard: Option<commands::EventClip>,
    /// Previous regions (Backspace), the most recent at the end.
    regions: Vec<(Time, Time)>,
    /// Region known at the end of the last gesture.
    settled_region: Option<(Time, Time)>,
    /// Cursor preview (numpad 0): playback stops at that time.
    preview_until: Option<Time>,
    /// RAM preview (Shift+B) being computed: the span to play once ready.
    ram_play: Option<commands::RamPlay>,
    /// Files dragged from Explorer (ghost on the timeline).
    files: Files,
    /// First media of a new project: offer to match the project to it.
    match_offer: Option<MatchOffer>,
    /// Numbered pictures were brought, for these places: one video, or photos?
    sequences: Option<(crate::series_ui::Question, Aim)>,
}

/// Settings that a new project could take from its first media.
struct MatchOffer {
    name: String,
    width: u32,
    height: u32,
    /// Video frame rate (`None`: still image, the project's rate does not change).
    rate: Option<rveg_core::FrameRate>,
}

/// Files being opened: they join the project together, in order, once all are ready.
/// Where the files that are imported go.
#[derive(Default)]
struct Aim {
    spot: Option<DropSpot>,
    to: Option<To>,
    onto: Option<crate::media_places::Place>,
}

struct Import {
    paths: Vec<(PathBuf, Reading)>,
    /// Where they go on the timeline (files dropped on the tracks).
    spot: Option<DropSpot>,
    /// Those that go in the montage, without changing it.
    to: Option<To>,
    /// The folders of the disk that lead to each, the folder of the project one was in, and the one they
    /// were dropped on.
    names: Vec<Vec<String>>,
    home: Option<crate::media_places::Place>,
    onto: Option<crate::media_places::Place>,
    /// Those opened so far; the ones already in the project are not opened again.
    ready: Vec<Option<rveg_engine::runtime::Ahead>>,
    left: usize,
    rx: std::sync::mpsc::Receiver<(usize, rveg_engine::runtime::Ahead)>,
}

struct Capture {
    /// Simulated inputs (`RUSTYVEG_SCRIPT`, or `@FILE` where they are), one step per frame.
    script: std::collections::VecDeque<String>,
    film: Option<crate::film::Film>,
    modifiers: Modifiers,
    shot: Option<(egui::ViewportId, PathBuf)>,
    path: PathBuf,
    frames: u32,
    min_frames: u32,
    requested: bool,
    /// The other windows were taken.
    others: bool,
    /// Since when the preview has been ready.
    ready: Option<Instant>,
    /// Files "dragged from Explorer" (`hoverfile`), and the mouse position.
    files: Vec<PathBuf>,
    file_pos: Option<egui::Pos2>,
}

/// The media that is already this file: a photo is not the video of those numbered after it.
fn media_of_file(st: &State, path: &std::path::Path, reading: Reading) -> Option<Id> {
    st.doc.project.media.iter().find(|m| m.reading.pictures.is_some() == reading.pictures.is_some() && matches!(&m.source, rveg_engine::MediaSource::File { path: p } if p == path || st.rt.resolve(p) == path)).map(|m| m.id)
}

/// File "dropped" by an automated check (`dropfile`).
#[derive(Debug)]
pub(crate) struct ScriptedFile(pub PathBuf);

impl egui::DroppedFile for ScriptedFile {
    fn path(&self) -> &std::path::Path {
        &self.0
    }

    fn bytes(&self) -> Result<Vec<u8>, String> {
        std::fs::read(&self.0).map_err(|e| e.to_string())
    }
}

impl App {
    /// `path`: project to open; otherwise an empty project, or the demo one if `demo`
    /// (development: `--demo`).
    pub fn new(cc: &eframe::CreationContext<'_>, path: Option<PathBuf>, demo: bool) -> App {
        crate::font_picker::warm_up();
        crate::crash::step("window and graphics ready");
        // The fonts of the language (chosen in main) first: everything built below speaks it.
        crate::lang::init(&cc.egui_ctx);
        crate::crash::step("fonts installed");
        if let Some(render) = cc.wgpu_render_state.as_ref() {
            let i = render.adapter.get_info();
            crate::crash::note("Display", format!("{} ({:?}, driver {} {})", i.name, i.backend, i.driver, i.driver_info));
        }
        crate::theme::apply(&cc.egui_ctx);
        // The bench of the interface stays within one window.
        cc.egui_ctx.set_embed_viewports(crate::robot::is_on());
        if std::env::var_os("RUSTYVEG_CAPTURE").is_some() {
            cc.egui_ctx.add_plugin(crate::windows::Acted::default());
        }
        // Asked before anything is written; and the shortcuts before anything names one.
        let first = user_file::nothing_yet();
        let updater = Updater::new(user_file::kept());
        crate::grip::install(&cc.egui_ctx, updater.prefs().hold);
        keys::activate(&updater.prefs().keys.clone().unwrap_or_default());
        let empty = || Document::new(Project::new(Default::default()));
        // A template joins those of the user, and an edit of another program is read, once the window is there.
        let (template, path) = if path.as_ref().is_some_and(|p| crate::templates_ui::is_template(p) || exchange_ui::is_edit(p)) { (path, None) } else { (None, path) };
        let (doc, status) = match path {
            Some(p) => match Document::open(&p) {
                Ok(d) => {
                    let status = opened_status(&p, &d);
                    (d, status)
                }
                Err(e) => (empty(), tr!("Could not open {path}: {error}", path = p.display(), error = e)),
            },
            None if demo => (demo_doc(), tr!("Demo project: Space to play, {split} to split, Ctrl+Z to undo, F1 for shortcuts", split = keys::said(Cmd::Split))),
            None => (empty(), tr!(
                "New project: import media ({import}, or drag it from File Explorer) · {open}: open a project · F1: shortcuts",
                import = keys::said(Cmd::Import),
                open = keys::said(Cmd::Open)
            )),
        };
        crate::crash::step("project ready");
        let mut st = State::open(doc, Some(cc.egui_ctx.clone()));
        st.plugins.start(&cc.egui_ctx);
        st.plugins.arrived();
        st.status = status;
        let snapshot = Arc::new(st.doc.project.clone());
        let playback = Playback::new(snapshot.clone(), st.rt.clone());
        let audio = playback.device.clone();
        crate::crash::step("audio output opened");
        crate::crash::note("Audio", audio.clone());
        st.status = tr!("{status}   ·   Audio: {device}", status = st.status, device = audio);
        st.reframe.on = updater.prefs().reframe;
        st.points_follow = updater.prefs().points_follow;
        let wheel_frame = updater.prefs().wheel_frame;
        rveg_media::decode_on_card(updater.prefs().card_reads);
        let gpu = gpu::Shared::open(&cc.egui_ctx, cc.wgpu_render_state.clone(), updater.prefs().gpu);
        st.templates.gpu = Some(gpu.clone());
        st.import = template.map(|p| vec![p]);
        crate::crash::step("GPU opening started, in the background");
        let autosaves = Autosaves::new(&st.doc);
        let mut app = App {
            snapshot: (st.doc.revision(), snapshot),
            st,
            timeline: Timeline::default(),
            preview: Preview::new(&cc.egui_ctx, gpu.clone()),
            sides: Vec::new(),
            second: None,
            close: CloseView::default(),
            finer: Finer::default(),
            wall: Default::default(),
            wide: None,
            playback,
            listener: None,
            viewer: Viewer::default(),
            imports: Vec::new(),
            pancrop: PanCropEditor::new(wheel_frame),
            // Automated checks always start from the default layout.
            dock: Dock::load(user_file::kept()),
            mixer: Mixer::default(),
            color: ColorPanel::new(),
            scopes: Scopes::new(),
            gallery: Gallery::new(&cc.egui_ctx, user_file::kept()),
            full: FullScreen::new(updater.prefs().screen),
            photos: Photos::new(updater.prefs().photo),
            awake: false,
            export: ExportDialog::new(gpu.clone(), &updater.prefs().export),
            captions: Default::default(),
            vertical: Default::default(),
            recorder: crate::record_ui::Recorder::new(updater.prefs().voice.clone(), std::env::var_os("RUSTYVEG_CAPTURE").is_some()),
            after_voice: None,
            updater,
            quality: QualityMode::Preview,
            gpu: gpu.clone(),
            autosaves,
            versions: Default::default(),
            pending: None,
            allow_close: false,
            unseen: false,
            title: String::new(),
            leaving: None,
            exchange: Default::default(),
            send: crate::send_ui::Send::new(gpu.clone()),
            gather: Default::default(),
            fit: true,
            loop_playback: false,
            loop_region: false,
            slow_shuttle: false,
            keys: KeysWindow::new(first),
            goto: None,
            layout_chord: None,
            clipboard: None,
            regions: Vec::new(),
            settled_region: None,
            preview_until: None,
            ram_play: None,
            files: Files::default(),
            match_offer: None,
            sequences: None,
            robot: Robot::new(),
            capture: std::env::var_os("RUSTYVEG_CAPTURE").map(|p| Capture {
                film: crate::film::Film::asked(),
                script: std::env::var("RUSTYVEG_SCRIPT").map(|s| s.strip_prefix('@').and_then(|f| std::fs::read_to_string(f).ok()).unwrap_or(s)).unwrap_or_default().split([';', '\n']).map(|s| s.trim().to_owned()).filter(|s| !s.is_empty()).collect(),
                modifiers: Modifiers::NONE,
                shot: None,
                path: p.into(),
                frames: 0,
                min_frames: 20,
                requested: false, others: false,
                ready: None,
                files: Vec::new(),
                file_pos: None,
            }),
        }
        .with_setup(&cc.egui_ctx, std::env::var("RUSTYVEG_SETUP").unwrap_or_default());
        let capture = app.capture.is_some();
        app.updater.start(&cc.egui_ctx, capture);
        crate::crash::step("interface built");
        crate::crash::test_from_env();
        app
    }

    /// Starting state for automated checks: `select:N` (N-th video event),
    /// `audio:N`, `track:N`, `media:N`, `cursor:SECONDS`, `pancrop`, `play`, `quality:N`,
    /// `new` (empty project), `import:FILE`, `adapt` / `keep` (answer to "Match project settings to
    /// this media?"), `place` (selected media at the cursor),
    /// `export:FILE`, `wait:N`; color: `color`, `scopes:N`, `compare:F`, `zebra`, `output`,
    /// `hdr:PEAK` (HDR10 PQ output, 1000 cd/m² by default), `hlg:PEAK` (HLG output),
    /// `layout:N` (ready-made layout), `looks` (looks section open), `look:N` (the N-th look on the
    /// selected event), `grade:exposure=1,saturation=1.2` (`layer=sec|ellipse|…`: see
    /// `color_ui::apply_text`),
    /// `pick` (eyedropper), `qpick` (qualifier eyedropper), `clayer:N` (adjusted layer), `cwin:N`
    /// (adjusted window), `wtrack` (it goes with what it surrounds), `mask`,
    /// `matte` (mask view), `curve:N`; transitions: `transitions` (library tab), `tsearch:TEXT`,
    /// `tfav:KEY` (favorite), `split` (the selection at the cursor), `tapply:KEY` (a library tile
    /// at the cursor), `tdefault:KEY` (the default transition), `tadd` (what T does), `tdraw:`, `tpick:`; video FX:
    /// `effects` (library tab), `fxsearch:TEXT`, `fxfav:KEY`, `fxsample` (thumbnails on the sample
    /// picture), `fxhover:KEY` (the preview shows a tile), `fxapply:KEY` (what a double-click on
    /// it does), `fxgen:KEY` (a generator dropped on the selected video track at the cursor);
    /// compositing: `blend:MODE` (the selected clip, else the selected video track, in
    /// that blend mode, e.g. `blend:screen`), `blendhover:MODE` (the preview shows it, as if
    /// hovered), `trackmatte:N` (video track N, counted from 1, as the selected track's matte;
    /// `trackmatte:Nluma`, `!` at the end inverts it), `adjust` (an adjustment clip over the
    /// region, above the selected track, selected); audio: `audio:N` (the Nth audio clip
    /// selected), `audiofx` (the Audio FX tab), `afind:TEXT` (its search, `_` for spaces),
    /// `apreset:ID` (an audio preset or effect applied as a double-click would); rhythm: `beat`
    /// (finds the beat of the music), `captions:open,few,karaoke,go` (automatic subtitles, see
    /// [`crate::captions_ui::Captions::automate`]), `vertical:open,above,go` (see
    /// [`crate::vertical_ui::Vertical::automate`]), `ramp:ID` (a speed ramp on the selected clips), `cutbeat:N`
    /// (cuts them on the N-th kind of beat), `laybeat:N` (lays them on it), `selecttrack:N` (all
    /// the clips of a video track). Paths must not contain spaces.
    fn with_setup(mut self, ctx: &egui::Context, setup: String) -> App {
        if !setup.trim().is_empty() {
            self.st.receive_media(true);
        }
        for token in setup.split_whitespace() {
            let (k, v) = token.split_once(':').unwrap_or((token, ""));
            let n: usize = v.parse().unwrap_or(0);
            let p = &self.st.doc.project;
            match k {
                "scale" => ctx.set_zoom_factor(v.parse().unwrap_or(1.0)),
                "welcome" => self.keys = KeysWindow::new(true),
                "keys" => self.updater.set_keys(Choice::of(Profile::from_id(v).unwrap_or_default())),
                "new" => self.replace_document(Document::new(Project::new(Default::default()))),
                // The window that gathers the project; "gather:used": what is shown only; "into:C:/Films": where.
                "gather" => {
                    self.gather_project(ctx);
                    self.gather.wish(v == "used");
                }
                "into" => self.gather.put_in(PathBuf::from(v)),
                "exchange" => {
                    self.st.sync_runtime();
                    let project = self.project_arc();
                    self.send.write(PathBuf::from(v), project, self.st.rt.clone(), ctx);
                    self.edit_sent(true);
                }
                // The window for another program: "send:resolve", or "send:capcut:C:/Projects".
                "send" => {
                    let (program, into) = v.split_once(':').map_or((v, None), |(p, f)| (p, Some(PathBuf::from(f))));
                    self.send_edit();
                    self.send.choose_for(program, into);
                }
                "import" => {
                    self.import_files(vec![PathBuf::from(v)], ctx, None);
                    self.poll_imports(true, true);
                    self.receive_edit(true, ctx);
                }
                // The media panel: its look, its filter, its search; the source viewer: opens the
                // N-th media, moves in it, sets its points, keeps a part, finds the shots.
                "mlook" => self.st.media.set_look(n),
                "msearch" => self.st.media.set_search(v),
                // The folders and labels of the media.
                "mplace" | "mlabels" | "mlist" | "mrules" | "mcolumn" => crate::media_places::setup(&mut self.st, k, v),
                "open" => {
                    if let Some(id) = p.media.get(n).map(|m| m.id) {
                        crate::source_viewer::open(&mut self.st, media_ui::Item::Media(id));
                    }
                }
                "openpart" => {
                    if let Some(id) = p.media.iter().flat_map(|m| &m.parts).nth(n).map(|q| q.id) {
                        crate::source_viewer::open(&mut self.st, media_ui::Item::Part(id));
                    }
                }
                "openclip" => {
                    if let Some(id) = self.st.selection.first().copied() {
                        crate::source_viewer::open_clip(&mut self.st, id);
                    }
                }
                "marks" => {
                    let (a, b) = v.split_once('-').unwrap_or(("0", "1"));
                    let time = |t: &str| Time::from_seconds(t.parse().unwrap_or(0.0));
                    if let Some(media_ui::Item::Media(id)) = self.st.source.item {
                        self.st.marks.insert(id, (time(a), time(b)));
                        self.st.source.at = time(a);
                    }
                }
                "keep_part" => crate::source_viewer::keep(&mut self.st),
                "shots" => {
                    if let Some(id) = p.media.get(n).map(|m| m.id) {
                        media_ui::capture_shots(&mut self.st, ctx, id);
                    }
                }
                // nest: the selected clips in a timeline of their own; opentl:N, the N-th timeline.
                "nest" => {
                    let ids = self.st.selection.clone();
                    crate::timelines_ui::nest(&mut self.st, &ids);
                    self.st.sync_runtime();
                }
                // align: the selected clips by their sound; multicam: every media with a sound.
                "align" => {
                    let ids = self.st.selection.clone();
                    crate::align_ui::align(&mut self.st, &ids, None);
                }
                // separate:video, song, band or whole: the sound of the selected clips.
                "separate" => crate::separate_ui::automate(&mut self.st, v),
                "multicam" => {
                    let media: Vec<_> = p.media.iter().map(|m| m.id).filter(|id| self.st.rt.has_audio(*id)).collect();
                    crate::align_ui::multicam(&mut self.st, &media);
                }
                // cameras: side by side in the preview; result: with the picture of the project; camera:N,
                // the clip under the cursor cuts to it.
                "cameras" => self.st.cameras.on = true,
                "result" => self.st.cameras.result = true,
                "camera" => drop(crate::cameras_ui::key(&mut self.st, n)),
                "opentl" => {
                    if let Some(id) = p.timeline_names().get(n).map(|t| t.0) {
                        crate::timelines_ui::open(&mut self.st, id);
                    }
                }
                // Answer to "Match project settings to this media?".
                "adapt" => self.answer_match(true),
                "keep" => self.answer_match(false),
                // Numbered pictures: `sequence:FILE` as the menu does, then `asvideo` or `asphotos`.
                "sequence" => self.import_sequence(std::path::Path::new(v)),
                "asvideo" | "asphotos" => {
                    self.answer_sequences(if k == "asvideo" { crate::series_ui::Answer::Video } else { crate::series_ui::Answer::Photos }, ctx);
                    self.poll_imports(true, true);
                }
                "place" => {
                    if let Some(m) = self.st.selected_media {
                        let (rt, at) = (self.st.rt.clone(), self.st.cursor);
                        self.st.doc.edit(n_("Place"), |p| {
                            pieces::place(p, &rt, &Piece::whole(m), at, 0, 0);
                        });
                        self.fit = true;
                    }
                }
                "select" => self.st.selection = p.video_tracks.iter().flat_map(|t| &t.events).nth(n).map(|e| e.id).into_iter().collect(),
                "audio" => self.st.selection = p.audio_tracks.iter().flat_map(|t| &t.events).nth(n).map(|e| e.id).into_iter().collect(),
                "track" => self.st.selected_track = Some((Kind::Video, n)),
                "atrack" => self.st.selected_track = Some((Kind::Audio, n)),
                // buses:NAME=FIRST-LAST,…: buses, and the audio tracks that go to them; bus:N, that one chosen.
                "buses" => {
                    for (name, tracks) in v.split(',').filter_map(|b| b.split_once('=')) {
                        let (a, b) = tracks.split_once('-').unwrap_or((tracks, tracks));
                        let (a, b) = (a.parse().unwrap_or(0), b.parse().unwrap_or(0));
                        self.st.doc.edit(n_("New bus"), |p| {
                            let ids: Vec<Id> = p.audio_tracks.iter().take(b + 1).skip(a).map(|t| t.id).collect();
                            rveg_engine::buses::make(p, &ids, &name.replace('_', " "));
                        });
                    }
                }
                // sends:FROM=BUS@LEVEL,…: what the audio track FROM sends to that bus (dB, a p after it: before its
                // volume); a FROM that starts with b: a bus, with no level: where all of it goes.
                "sends" => {
                    for (from, to) in v.split(',').filter_map(|b| b.split_once('=')) {
                        let p = &self.st.doc.project;
                        let (to, level) = to.split_once('@').map_or((to, None), |(to, level)| (to, Some(level)));
                        let id = |x: &str| match x.strip_prefix('b') {
                            Some(b) => p.buses.get(b.parse::<usize>().ok()?).map(|b| b.id),
                            None => p.audio_tracks.get(x.parse::<usize>().ok()?).map(|t| t.id),
                        };
                        let (Some(from), Some(to)) = (id(from), p.buses.get(to.parse().unwrap_or(0)).map(|b| b.id)) else { continue };
                        self.st.doc.edit(n_("Send a part to a bus"), |p| match level {
                            None => rveg_engine::buses::route(p, &[from], Some(to)),
                            Some(level) => {
                                rveg_engine::buses::send(p, &[from], to);
                                if let Some(s) = crate::buses_ui::sent_mut(p, from, to) {
                                    (s.before, s.level_db) = (level.ends_with('p'), level.trim_end_matches('p').parse().unwrap_or(0.0).into());
                                }
                            }
                        });
                    }
                }
                // duck:N, that audio track goes down while someone speaks on the others.
                "duck" => {
                    if let Some(id) = p.audio_tracks.get(n).map(|t| t.id) {
                        crate::duck_ui::turn(&mut self.st, &[id], true);
                    }
                }
                // master, the master bus chosen; master:LUFS, brought to that loudness.
                "master" => {
                    if let Ok(target) = v.parse() {
                        self.st.doc.edit(crate::loud_ui::LABEL, |p| p.loudness = Some(rveg_engine::loud::Loudness { target, ..Default::default() }));
                    }
                    self.st.select_master();
                }
                "bus" => {
                    if let Some(id) = p.buses.get(n).map(|b| b.id) {
                        self.st.select_bus(id);
                    }
                }
                // find:TEXT, what is looked for on the timeline; findall:TEXT, with the list of the answers;
                // vfolder:FIRST-LAST-NAME, those video tracks in a folder (afolder: sound tracks),
                // closed if the name ends with a minus sign; takes:N, N takes of the first media
                // in the selected clip.
                "find" | "findall" => crate::search_ui::capture(&mut self.st, &v.replace('_', " "), k == "findall"),
                "vfolder" | "afolder" => {
                    let mut parts = v.splitn(3, '-');
                    let (a, b) = (parts.next().and_then(|x| x.parse().ok()).unwrap_or(0), parts.next().and_then(|x| x.parse().ok()).unwrap_or(0));
                    let name = parts.next().unwrap_or("").replace('_', " ");
                    let kind = if k == "vfolder" { Kind::Video } else { Kind::Audio };
                    let ids: Vec<Id> = rveg_engine::folders::lanes(&self.st.doc.project, kind).iter().map(|l| l.0).skip(a).take(b + 1 - a.min(b)).collect();
                    let made = rveg_engine::folders::make(&mut self.st.doc.project, &ids, name.trim_end_matches('-'));
                    self.st.doc.view.closed.extend(made.filter(|_| name.ends_with('-')));
                }
                "takes" => {
                    let Some(id) = self.st.selection.first().copied() else { continue };
                    let media: Vec<Id> = self.st.doc.project.media.iter().filter(|m| self.st.rt.has_video(m.id)).map(|m| m.id).take(n).collect();
                    for m in media {
                        crate::takes_ui::add(&mut self.st, id, &[rveg_engine::pieces::Piece::whole(m)]);
                    }
                }
                "media" => self.st.selected_media = p.media.get(n).map(|m| m.id),
                "cursor" => self.st.set_cursor(Time::from_seconds(v.parse().unwrap_or(0.0))),
                "pancrop" => {
                    self.st.pancrop = self.st.selection.first().copied();
                    self.st.show_tab(Tab::PanCrop);
                }
                // pckeys: every keyframe of the Pan/Crop panel selected; pczoom:F, its keyframes zoomed in.
                // fxkeys:ID, a setting of the selected clip's first effect animated over it (its value from
                // its least to its most and back), all keyframes selected; fxzoom:F, zoomed in.
                "pckeys" => self.pancrop.keys.capture.0 = true,
                "fxpick" => self.st.fx_keys.capture.0 = true,
                // A setting of the clip selected, in the Curves panel; "+": its keyframes selected.
                "curves" => {
                    if let Some(id) = self.st.selection.first() {
                        use crate::curves::{What, Which};
                        let (name, all) = v.strip_suffix('+').map_or((v, false), |n| (n, true));
                        let of = if edit::video_event(&self.st.doc.project, *id).is_some() { FxTarget::Event(*id) } else { FxTarget::AudioEvent(*id) };
                        let what = match name {
                            "speed" => What::Speed,
                            "frame" => What::Frame,
                            "opacity" => What::Opacity,
                            "volume" => What::Volume,
                            name if name.starts_with("color.") => crate::color_keys::called(&name[6..]).unwrap_or(What::Opacity),
                            name => What::Setting { fx: 0, name: name.to_owned() },
                        };
                        crate::curves_ui::automate(&mut self.st, Which { of, what }, all);
                    }
                }
                // colorkeys:SETTING, a setting of its colors goes there and back over the clip; shapekeep:NAME=x1,y1,x2,y2,
                // a shape of the user's own; pace: how fast the line goes, in the Curves panel.
                "colorkeys" => {
                    if let (Some(id), Some(what)) = (self.st.selection.first().copied(), crate::color_keys::called(v)) {
                        self.st.doc.edit(n_("Keyframes"), |p| crate::color_keys::automate(p, id, &what));
                    }
                }
                "shapekeep" => {
                    if let Some((name, way)) = v.split_once('=')
                        && let Ok(way) = <[f64; 4]>::try_from(way.split(',').filter_map(|n| n.parse().ok()).collect::<Vec<f64>>())
                    {
                        self.st.shapes.keep(&name.replace('_', " "), crate::shapes::Shape::Way(way));
                    }
                }
                "pace" => self.st.shapes.show_pace(true),
                "fxzoom" => self.st.fx_keys.capture.1 = v.parse().unwrap_or(1.0),
                "fxkeys" => {
                    let sel = self.st.selection.clone();
                    self.st.doc.edit(n_("Keyframes"), |p| {
                        for id in &sel {
                            crate::fx_keys::automate(p, *id, v);
                        }
                    });
                }
                // resample:N: the selected clips resampled with the N-th mode.
                "resample" => {
                    let (sel, mode) = (self.st.selection.clone(), crate::inspector::RESAMPLES[n.min(3)].0);
                    self.st.doc.edit(n_("Resample"), |p| {
                        for id in &sel {
                            if let Some(e) = edit::video_event_mut(p, *id) {
                                e.resample = mode;
                            }
                        }
                    });
                }
                "pczoom" => self.pancrop.keys.capture.1 = v.parse().unwrap_or(1.0),
                // pcmode:moves (frame, follow, options): what the Pan/Crop panel shows; move:ID, a
                // camera move on the selected clips; bars, blurred bars for the selected clip.
                // pckey:T,X,Y,ZOOM,ANGLE: a keyframe of the selected clip's frame (its center, 0 to 1
                // of the picture; zoom 1, the whole of it); glide:1, a smooth path.
                "pcmode" => self.pancrop.set_mode(v),
                "pckey" | "glide" => {
                    let Some(id) = self.st.selection.first().copied() else { continue };
                    let v: Vec<f64> = v.split(',').filter_map(|x| x.parse().ok()).collect();
                    crate::path_ui::automate(&mut self.st, id, &v);
                }
                "move" => {
                    let ids = self.st.selection.clone();
                    crate::moves_ui::move_selection(&mut self.st, &ids, rveg_engine::moves::camera_move(&format!("move.{v}")).map(crate::moves_ui::Move::Ready));
                }
                "msave" | "mgive" | "pccopy" | "pcpaste" => crate::own_moves_ui::automate(&mut self.st, k, v),
                "settings" => crate::attributes_ui::automate(&mut self.st, v),
                "turn" => {
                    let ids = self.st.selection.clone();
                    self.st.turn_clips(&ids);
                }
                "bars" => {
                    let Some(id) = self.st.selection.first().copied() else { continue };
                    crate::pancrop_ui::automate(&mut self.st, id);
                }
                // audiofx: the Audio FX tab; afind:TEXT, its search; afav:ID, a favorite; apreset:ID,
                // that preset (or effect) applied as a double-click would, its chain shown in the
                // Effects panel; asave:NAME, the effects of the selected sound as a preset; pitch:3 or
                // pitch:-5n, its pitch (n: natural voice).
                "audiofx" => self.st.show_tab(Tab::AudioFx),
                "afind" => self.st.audio_library.set_search(v),
                "afav" => self.st.audio_library.shelf.favorite(v),
                "apreset" => crate::audio_library::apply_key(&mut self.st, v),
                "asave" => {
                    let chain = self.st.selection.iter().find_map(|id| edit::audio_event(&self.st.doc.project, *id)).map(|e| e.fx.clone()).unwrap_or_default();
                    self.st.audio_library.shelf.add_preset(&v.replace('_', " "), &chain);
                }
                "pitch" => {
                    crate::pitch::nudge(&mut self.st, v.trim_end_matches('n').parse().unwrap_or(0.0));
                    for id in edit::sounds_of(&self.st.doc.project, &self.st.selection) {
                        if let Some(e) = edit::audio_event_mut(&mut self.st.doc.project, id) {
                            e.natural = v.ends_with('n');
                        }
                    }
                }
                // sounds: the Sound effects tab; sfind:TEXT, its search; scat:N|fav|mine, what it
                // shows; sfav:ID, a favorite; salign:0, sounds placed by their start; sfolder:PATH, a folder of sounds; sound:ID places
                // that sound at the cursor.
                "sounds" => self.st.show_tab(Tab::Sounds),
                "sfind" => self.st.sounds.set_search(v),
                "scat" => self.st.sounds.set_filter(v),
                "sfav" => self.st.sounds.favorite(v),
                "salign" => self.st.sounds.set_align(v != "0"),
                "sfolder" => self.st.sounds.add_folder(PathBuf::from(v)),
                "sound" => {
                    if let Some(pick) = crate::sound_library::pick_of(v) {
                        let at = self.st.cursor;
                        crate::sound_library::place(&mut self.st, &pick, at, None);
                    }
                }
                "props" => self.st.show_tab(Tab::Project),
                // markers:N: their list, with the N-th one chosen.
                "markers" => {
                    self.st.show_tab(Tab::Markers);
                    if let Some(id) = n.checked_sub(1).and_then(|i| self.st.doc.project.markers.get(i)).map(|m| m.id) {
                        self.st.click_marker(id, Default::default());
                    }
                }
                "inspector" => self.st.show_tab(Tab::Properties),
                "fx" => self.st.show_tab(Tab::Fx),
                "color" => self.st.show_tab(Tab::Color),
                "scopes" => {
                    self.scopes.mode = scopes::ScopeMode::ALL[n.min(4)];
                    self.st.show_tab(Tab::Scopes);
                }
                "compare" => self.st.compare = Some(v.replace(',', ".").parse().unwrap_or(0.5)),
                "gallery" => self.st.show_tab(Tab::Gallery),
                // full:here, full:there: the picture alone, over the editor or on another screen.
                "full" if v == "there" => drop(self.full.toggle_other(ctx)),
                "full" => self.full.toggle(ctx, Place::Here),
                // photo:FILE, saved there.
                "photo" => {
                    if let Some(shot) = self.shot() {
                        self.photos.take(shot, Some(v.into()), &self.gpu, ctx);
                    }
                }
                "looks" => self.color.looks.open = true,
                "look" => {
                    // look:N: the N-th look on the selected event.
                    if let Some(id) = self.st.selection.first().copied() {
                        self.st.doc.edit(n_("Apply look"), |p| {
                            if let Some(e) = edit::video_event_mut(p, id) {
                                rveg_video::looks::apply(e.grade.get_or_insert_with(Default::default), &rveg_video::looks::LOOKS[n.min(rveg_video::looks::LOOKS.len() - 1)]);
                            }
                        });
                    }
                }
                // window:pancrop, a panel in a window of its own; window:pancrop,1, on the first of the other screens.
                "window" => self.dock.auto(v, ctx),
                "layout" => self.dock.apply(crate::dock::Preset::ALL[n.min(crate::dock::Preset::ALL.len() - 1)]),
                "still" => self.st.gallery_requests.push(GalleryRequest::Capture),
                "refimg" => self.gallery.import(PathBuf::from(v), &self.st, ctx),
                "stillcmp" => self.gallery.auto.push(crate::gallery::Auto::Compare),
                "stillmatch" => self.gallery.auto.push(crate::gallery::Auto::Match),
                "matchto" => {
                    // matchto:N: match the selection to the N-th video event.
                    if let Some(reference) = p.video_tracks.iter().flat_map(|t| &t.events).nth(n).map(|e| e.id) {
                        let targets = self.st.selection.iter().copied().filter(|id| *id != reference).collect();
                        self.st.gallery_requests.push(GalleryRequest::MatchToEvent { reference, targets });
                    }
                }
                "zebra" => self.st.zebra = true,
                "hdr" | "hlg" => {
                    let transfer = if k == "hlg" { rveg_video::color::HdrTransfer::Hlg } else { rveg_video::color::HdrTransfer::Pq };
                    let peak = v.parse().unwrap_or(1000.0);
                    let mut s = self.st.doc.project.settings.clone();
                    s.hdr = Some(rveg_video::color::Hdr { transfer, peak });
                    self.st.doc.edit(n_("HDR output"), |p| p.settings = s);
                }
                "output" => self.st.color_target = Some(FxTarget::VideoOutput),
                "grade" => color_ui::apply_text(&mut self.st, v),
                "pick" => self.st.pick = Some(Pick::WhiteBalance),
                "qpick" => self.st.pick = Some(Pick::Qualifier { extend: false }),
                "clayer" => self.st.color_layer = n,
                "cwin" => self.st.color_window = Some(n),
                // The adjusted window of the adjusted layer goes with what it surrounds.
                "wtrack" => {
                    if let (Some(host), Some(layer)) = (color_ui::color_target(&self.st).and_then(crate::crosses::host), self.st.color_layer.checked_sub(1)) {
                        let window = self.st.color_window.unwrap_or(0);
                        self.st.crosses.ask(crate::crosses::Request::Surrounded(rveg_engine::attaching::Thing::Window { host, layer, window }));
                    }
                }
                "maj" => self.updater.window = true,
                "mask" => self.st.mask_style = Some(rveg_video::secondary::MaskStyle::Highlight),
                "matte" => self.st.mask_style = Some(rveg_video::secondary::MaskStyle::Matte),
                "curve" => self.color.curve = rveg_video::color::CurveKind::ALL[n.min(8)],
                "transitions" => self.st.show_tab(Tab::Transitions),
                "tsearch" => self.st.library.search_for(v),
                "tfav" => self.st.library.favorite(v),
                "tcut" => self.st.library.preview_on_cut(),
                "split" => self.st.split_selection(),
                "tapply" => crate::library::apply_key(&mut self.st, v),
                "tdefault" => self.st.library.set_default(v),
                "tadd" => crate::library::add_default(&mut self.st),
                // tdraw:FAMILY, a different transition on each cut; tpick:N, the N-th of the first
                // video track (tpick:all, every one); tcopy, tpaste.
                "tdraw" => crate::library::draw_key(&mut self.st, v),
                "tpick" => {
                    let p = &self.st.doc.project;
                    let all: Vec<Id> = p.video_tracks.iter().flat_map(|t| &t.events).map(|e| e.id).filter(|id| rveg_engine::transitions::overlap_of(p, *id).is_some()).collect();
                    self.st.pick_transitions(if v == "all" { all } else { all.get(n).copied().into_iter().collect() });
                }
                "tcopy" => {
                    if let Some(o) = self.st.picked_transitions().first() {
                        crate::transition_ui::copy(&mut self.st, ctx, o);
                    }
                }
                "tpaste" => crate::transition_ui::paste(&mut self.st),
                "effects" => self.st.show_tab(Tab::Effects),
                "fxsearch" => self.st.fx_library.search_for(v),
                "fxfav" => self.st.fx_library.shelf.favorite(v),
                "fxsample" => self.st.fx_library.preview_on_sample(),
                "fxhover" => crate::fx_library::audition_key(&mut self.st, v),
                "fxapply" => crate::fx_library::apply_key(&mut self.st, v),
                "fxgen" => crate::fx_library::generate_key(&mut self.st, v),
                "blend" | "blendhover" => crate::compositing_ui::automate(&mut self.st, k, v),
                "trackmatte" => crate::compositing_ui::automate_matte(&mut self.st, v),
                "adjust" => self.insert_adjustment(),
                "title" => self.insert_title(),
                "subs" => self.import_subtitles(Some(PathBuf::from(v))),
                // text:TRACK then words, see `text_ui::automate`.
                "text" => crate::text_ui::automate(&mut self.st, ctx, v),
                // highlights:WORDS, see `highlights_ui::automate`.
                "highlights" => crate::highlights_ui::automate(&mut self.st, v),
                // templates:WORDS, see `templates_ui::automate`.
                "templates" => crate::templates_ui::automate(&mut self.st, v),
                "flare" => crate::flare_ui::automate(&mut self.st, v),
                "captions" => self.captions.automate(&mut self.st, ctx, v),
                "vertical" => self.vertical.automate(&self.st, v),
                // versions:WORDS, see `versions_ui::Versions::automate`.
                "versions" => self.versions.automate(&mut self.st, &mut self.autosaves, v),
                // titleedit:TEXT, its words typed in the box under the title in the preview.
                "titleedit" => ctx.data_mut(|d| {
                    d.insert_temp(egui::Id::unique(crate::fx_library::TITLE_EDIT), v.replace('|', "\n"));
                }),
                "beat" => crate::rhythm::find_now(&mut self.st),
                "ramp" => {
                    if let Some(preset) = rveg_engine::speed::preset(v) {
                        let ids = self.st.selection.clone();
                        crate::rhythm::ramp_selection(&mut self.st, &ids, preset);
                    } else {
                        // Its own points: ramp:0=2,0.4=0.5… (seconds in the clip, speed).
                        let point = |x: &str| x.split_once('=').and_then(|(t, v)| Some((t.parse().ok()?, v.parse().ok()?)));
                        let keys: Vec<(f64, f64)> = v.split(',').filter_map(point).collect();
                        let curve = rveg_core::Envelope::from_keys(keys.into_iter().map(|(t, v)| rveg_core::Keyframe::at(t, v, rveg_core::Curve::Smooth)));
                        for id in self.st.selection.clone() {
                            self.st.doc.edit("Velocity", |p| {
                                if let Some(v) = edit::velocity_mut(p, id) {
                                    *v = Some(curve.clone());
                                }
                            });
                        }
                    }
                }
                // rampsave:NAME, the selected clip's curve kept in "My ramps" (_ for a space);
                // rampgive:NAME, given to the selected clips; rampplace:N, where they go; speedcopy,
                // speedpaste, as in a clip's menu.
                "rampsave" | "rampgive" => crate::ramps::automate(&mut self.st, k == "rampsave", v),
                "rampplace" => self.st.own_ramps.place = [rveg_engine::speed::Place::Start, rveg_engine::speed::Place::Cursor, rveg_engine::speed::Place::Whole][n.min(2)],
                "speedcopy" | "speedpaste" => {
                    let ids = self.st.selection.clone();
                    match ids.first() {
                        Some(id) if k == "speedcopy" => crate::ramps::copy(&mut self.st, *id),
                        _ => crate::ramps::paste(&mut self.st, &ids),
                    }
                }
                "cutbeat" | "laybeat" => {
                    let (ids, every) = (self.st.selection.clone(), rveg_engine::Every::ALL[n.min(3)]);
                    if k == "cutbeat" {
                        crate::rhythm::cut_selection(&mut self.st, &ids, every);
                    } else {
                        crate::rhythm::lay_selection(&mut self.st, &ids, every, rveg_engine::beats::Lengths::Same);
                    }
                }
                // selecttrack:N: every clip of the N-th video track.
                "selecttrack" => self.st.selection = p.video_tracks.get(n).map(|t| t.events.iter().map(|e| e.id).collect()).unwrap_or_default(),
                "stab" => self.st.stabilizing.request = self.st.selection.first().copied(),
                "stabmode" => {
                    // stabmode:tripod (smooth), on the selected clip once analyzed.
                    if let Some(id) = self.st.selection.first().copied() {
                        let mode = if v == "tripod" { rveg_video::stabilize::StabilizeMode::Tripod } else { rveg_video::stabilize::StabilizeMode::Smooth };
                        self.st.doc.edit(n_("Stabilization"), |p| {
                            if let Some(s) = edit::video_event_mut(p, id).and_then(|e| e.stabilize.as_mut()) {
                                s.mode = mode;
                                s.refresh();
                            }
                        });
                    }
                }
                // attach:clip,0.4,0.5 (frame, fx, mask, second, cross, wait): goes with the object there in the
                // preview.
                "attach" => {
                    let (what, at) = v.split_once(',').unwrap_or((v, "0.5,0.5"));
                    let (x, y) = at.split_once(',').unwrap_or((at, "0.5"));
                    crate::crosses::automate(&mut self.st, what, [x, y].map(|n| n.parse().unwrap_or(0.5)));
                }
                // scene:standing,0.4,0.7,1.5 (flat, facing, wait): the selected clip goes in the scene there, 1.5 times as
                // large as usual. The camera must be known: with it, worked out first, in the script.
                "scene" => {
                    let (what, at) = v.split_once(',').unwrap_or((v, ""));
                    let at: Vec<f32> = at.split(',').filter_map(|n| n.parse().ok()).collect();
                    let or = |k: usize, v: f32| at.get(k).copied().unwrap_or(v);
                    crate::in_scene::automate(&mut self.st, what, [or(0, 0.5), or(1, 0.7)], or(2, 1.0), ctx);
                }
                // follow:clip,0.4,0.5 (the same words): a whole object there, found by the AI engine; followhover: it is
                // only pointed at. Two more numbers: the other corner of a frame drawn around it.
                "follow" | "followhover" => {
                    let (what, at) = v.split_once(',').unwrap_or((v, ""));
                    let at: Vec<f32> = at.split(',').filter_map(|n| n.parse().ok()).collect();
                    let point = |k: usize| Some([*at.get(k)?, *at.get(k + 1)?]);
                    crate::cutouts::automate_followed(&mut self.st, what, point(0), point(2), k == "follow");
                }
                // cutout:0.4,0.5: the object there in the preview is cut out of the selected clip; cutouthover: it is
                // only pointed at. Two more numbers: the other corner of a frame drawn around it. cutoutpart and
                // cutoutparthover: a part of the object of that clip, added to it or taken away (without a place: the
                // mouse is waited for).
                "cutout" | "cutouthover" | "cutoutpart" | "cutoutparthover" => {
                    let at: Vec<f32> = v.split(',').filter_map(|n| n.parse().ok()).collect();
                    let point = |k: usize| Some([*at.get(k)?, *at.get(k + 1)?]);
                    crate::cutouts::automate(&mut self.st, point(0), point(2), !k.ends_with("hover"), k.starts_with("cutoutpart"), ctx);
                }
                // maskshape:star: a ready shape cuts the selected clip out; maskdraw:pen,X,Y,X,Y… (or
                // freehand): a shape being drawn on it, with these points (X, Y, and where the
                // curve leaves), closed if it ends with "done"; maskjoin:subtract: how
                // the last window is combined; maskpoints:0,2: the points chosen on the shape shown.
                "maskshape" => {
                    let ids = self.st.selection.clone();
                    if let Some(shape) = crate::masks::Shape::all().find(|s| s.id() == v) {
                        let seen = ids.first().map_or(crate::window_overlay::Seen::ALL, |id| crate::window_overlay::Seen::of(&self.st, FxTarget::Event(*id)));
                        crate::masks::cut_out(&mut self.st, &ids, seen.place(shape.window(true)));
                    }
                }
                "maskdraw" => {
                    if let Some(id) = self.st.selection.first().copied() {
                        let (tool, points) = v.split_once(',').unwrap_or((v, ""));
                        let xy: Vec<f32> = points.split(',').filter_map(|x| x.parse().ok()).collect();
                        let points = xy.chunks_exact(4).map(|p| rveg_core::path::PathPoint { at: [p[0], p[1]], before: [-p[2], -p[3]], after: [p[2], p[3]] }).collect();
                        let tool = if tool == "pen" { crate::masks::Tool::Pen } else { crate::masks::Tool::Freehand };
                        crate::masks::start(&mut self.st, tool, crate::masks::Goal::Clip(id));
                        self.st.masks.drawing = self.st.masks.drawing.take().map(|d| d.with_points(points));
                        if tool == crate::masks::Tool::Pen && xy.len() >= 12 && self.st.masks.drawing.is_some() && v.ends_with(",done") {
                            crate::masks::finish(&mut self.st, 0.005);
                        }
                    }
                }
                // fxset:edge=30: a number of the effect whose mask is shown.
                "fxset" => {
                    if let (Some((target, index, _)), Some((name, value))) = (self.st.fx_mask, v.split_once('=')) {
                        let value: f32 = value.parse().unwrap_or(0.0);
                        self.st.doc.edit(n_("Effects"), |p| {
                            if let Some(f) = crate::fx_library::chain_of_mut(p, target).and_then(|c| c.get_mut(index)) {
                                f.params.insert(name.to_owned(), value.into());
                            }
                        });
                    }
                }
                "maskjoin" | "maskpoints" => {
                    if let Some((target, index, window)) = self.st.fx_mask {
                        if k == "maskjoin" {
                            let join = rveg_core::window::Join::ALL.into_iter().find(|j| format!("{j:?}").eq_ignore_ascii_case(v)).unwrap_or_default();
                            self.st.doc.edit(n_("Combine windows"), |p| {
                                if let Some(w) = crate::fx_library::chain_of_mut(p, target).and_then(|c| c.get_mut(index)).and_then(|f| f.mask.get_mut(window)) {
                                    w.join = join;
                                }
                            });
                        } else {
                            let of = crate::window_overlay::mask_id(target, index).with(Some(window));
                            self.st.masks.points.choose(of, v.split(',').filter_map(|x| x.parse().ok()).collect());
                        }
                    }
                }
                "fxmask" | "fxtrack" => {
                    // fxmask:ellipse (rectangle, polygon, gradient): a window in the mask of the
                    // Effects panel's last effect, adjusted in the preview; fxtrack: it goes with
                    // what it surrounds.
                    if let Some(target) = crate::inspector::fx_target(&self.st) {
                        let kind = rveg_video::secondary::WindowKind::ALL.into_iter().find(|k| format!("{k:?}").eq_ignore_ascii_case(v));
                        let mut added = None;
                        self.st.doc.edit(n_("Add window"), |p| {
                            if let Some(fx) = crate::fx_library::chain_of_mut(p, target).and_then(|c| {
                                let n = c.len();
                                c.last_mut().map(|f| (n - 1, f))
                            }) {
                                if let Some(kind) = kind {
                                    fx.1.mask.push(rveg_video::secondary::Window::new(kind));
                                }
                                added = Some((fx.0, fx.1.mask.len().saturating_sub(1)));
                            }
                        });
                        if let Some((index, window)) = added {
                            self.st.fx_mask = Some((target, index, window));
                            if let (true, Some(host)) = (k == "fxtrack", crate::crosses::host(target)) {
                                self.st.crosses.ask(crate::crosses::Request::Surrounded(rveg_engine::attaching::Thing::Mask { host, fx: index, window }));
                            }
                        }
                    }
                }
                "solo" => {
                    self.st.doc.edit(n_("Solo"), |p| p.audio_tracks.get_mut(n).into_iter().for_each(|t| t.solo = true));
                }
                "vsolo" => {
                    self.st.doc.edit(n_("Solo"), |p| p.video_tracks.get_mut(n).into_iter().for_each(|t| t.solo = true));
                }
                "region" => {
                    let (a, b) = v.split_once('-').unwrap_or((v, v));
                    let (a, b) = (a.replace(',', ".").parse().unwrap_or(0.0), b.replace(',', ".").parse().unwrap_or(0.0));
                    self.st.region = Some((Time::from_seconds(a), Time::from_seconds(b))).filter(|(a, b)| a < b);
                }
                "loop" => self.loop_playback = true,
                "ripple" => self.st.set_ripple(if n >= 2 { edit::Ripple::All } else { edit::Ripple::Tracks }),
                "play" => self.start_play(self.st.cursor, 1.0),
                "quality" => self.quality = QualityMode::ALL[n.min(3)],
                "export" => {
                    let project = self.project_arc();
                    self.export.open = true;
                    self.export.start(PathBuf::from(v), project, self.st.rt.clone(), self.st.region);
                }
                "exportas" => self.export.choose(v),
                "wait" => {
                    if let Some(c) = &mut self.capture {
                        c.min_frames = n as u32;
                    }
                }
                _ => {}
            }
        }
        self
    }

    fn project_arc(&mut self) -> Arc<Project> {
        if self.snapshot.0 != self.st.doc.revision() {
            self.snapshot = (self.st.doc.revision(), Arc::new(self.st.doc.project.clone()));
        }
        self.snapshot.1.clone()
    }

    /// What draws the picture of a version.
    fn eye(&self) -> crate::versions::Eye {
        crate::versions::Eye { rt: self.st.rt.clone(), gpu: self.gpu.clone() }
    }

    fn replace_document(&mut self, doc: Document) {
        self.playback.stop();
        self.recorder.elsewhere();
        self.viewer.stop();
        self.preview.clear_ram();
        self.ram_play = None;
        self.imports.clear();
        self.captions.elsewhere();
        self.vertical.elsewhere();
        self.st.speech.elsewhere();
        let (speech, text) = (std::mem::take(&mut self.st.speech), std::mem::take(&mut self.st.text).elsewhere());
        let library = std::mem::take(&mut self.st.library);
        let media = std::mem::take(&mut self.st.media).renewed();
        let (ai, plugins) = (std::mem::take(&mut self.st.ai), std::mem::take(&mut self.st.plugins));
        let separating = std::mem::take(&mut self.st.separating).elsewhere();
        let highlights = std::mem::take(&mut self.st.highlights).elsewhere();
        let templates = std::mem::take(&mut self.st.templates).elsewhere();
        let fx_library = std::mem::take(&mut self.st.fx_library);
        let flares = std::mem::take(&mut self.st.flares);
        let sounds = std::mem::take(&mut self.st.sounds);
        let (own_ramps, own_moves, shapes) = (std::mem::take(&mut self.st.own_ramps), std::mem::take(&mut self.st.own_moves), std::mem::take(&mut self.st.shapes));
        let attributes = std::mem::take(&mut self.st.attributes);
        let keys_clip = std::mem::take(&mut self.st.keys_clip).elsewhere();
        let audio_library = std::mem::take(&mut self.st.audio_library);
        let (fx_clipboard, audio_fx_clipboard) = (std::mem::take(&mut self.st.fx_clipboard), std::mem::take(&mut self.st.audio_fx_clipboard));
        let (tool, mode, reframe, moves) = (self.st.tool, self.st.mode, self.st.reframe.on, self.st.moves.options);
        let (points_follow, detail, by_hand) = (self.st.points_follow, self.st.crosses.detail, self.st.crosses.by_hand);
        self.autosaves.opened(&doc);
        let window = self.st.window.take();
        self.st = State::open(doc, window);
        self.st.library = library;
        (self.st.ai, self.st.plugins) = (ai, plugins);
        self.st.plugins.arrived();
        self.st.separating = separating;
        self.st.highlights = highlights;
        self.st.templates = templates;
        self.st.media = media;
        self.st.fx_library = fx_library;
        self.st.flares = flares;
        self.st.sounds = sounds;
        (self.st.own_ramps, self.st.own_moves, self.st.shapes) = (own_ramps, own_moves, shapes);
        self.st.attributes = attributes;
        self.st.keys_clip = keys_clip;
        (self.st.speech, self.st.text) = (speech, text);
        self.st.audio_library = audio_library;
        (self.st.fx_clipboard, self.st.audio_fx_clipboard) = (fx_clipboard, audio_fx_clipboard);
        (self.st.tool, self.st.mode, self.st.reframe.on, self.st.moves.options) = (tool, mode, reframe, moves);
        (self.st.points_follow, self.st.crosses.detail, self.st.crosses.by_hand) = (points_follow, detail, by_hand);
        (self.match_offer, self.sequences) = (None, None);
        self.export.forget_file();
        self.regions.clear();
        self.settled_region = self.st.region;
        self.fit = true;
        self.pancrop = PanCropEditor::new(self.pancrop.wheel_frame);
        self.close = CloseView::default();
        self.snapshot = (u64::MAX, self.snapshot.1.clone());
        let p = self.project_arc();
        self.playback.update(p, self.st.rt.clone());
    }

    /// Runs an action that closes the current project (after confirmation if needed).
    fn run(&mut self, action: Pending, ctx: &egui::Context) {
        if matches!(action, Pending::Quit | Pending::Update(_)) && (self.export.is_running() || self.gather.is_running() || self.send.is_running()) {
            self.leaving = Some(action);
            return;
        }
        match action {
            Pending::New { properties } => {
                self.replace_document(Document::new(Project::new(Default::default())));
                self.st.status = tr!("New project: import media or add a generator (left panel)").into();
                if properties {
                    self.st.show_tab(Tab::Project);
                }
            }
            Pending::Demo => {
                self.replace_document(demo_doc());
                self.st.status = tr!("Demo project").into();
            }
            Pending::Open(path) => {
                let path = path.or_else(|| outside::pick_file(rfd::FileDialog::new().add_filter(tr!("Rustyveg project"), &[document::EXTENSION])));
                if let Some(path) = path {
                    match Document::open(&path) {
                        Ok(d) => {
                            let status = opened_status(&path, &d);
                            self.replace_document(d);
                            self.st.status = status;
                        }
                        Err(e) => self.st.status = tr!("Could not open: {error}", error = e),
                    }
                }
            }
            // The robot goes on.
            Pending::Quit | Pending::Update(_) if self.robot.is_some() => {}
            Pending::Quit => {
                self.allow_close = true;
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }
            Pending::Update(setup) => match update::launch_installer(&setup, self.st.doc.path.as_deref()) {
                Ok(()) => {
                    self.allow_close = true;
                    ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                }
                Err(e) => self.updater.failed(tr!("Could not start the installer: {error}", error = e)),
            },
            Pending::Recover(file, of) => {
                self.recover(&file, of.as_deref());
            }
            Pending::Template(name, montage) => {
                self.replace_document(Document::new(*montage));
                crate::templates_ui::arrived(&mut self.st, &name);
            }
            Pending::Edit(arrival) => {
                let exchange_ui::Arrival { from, opened } = *arrival;
                self.replace_document(Document::new(opened.project));
                self.st.from_edit = Some(from.path.clone());
                self.st.status = tr!("Opened: {path}", path = from.path.display());
                self.exchange.tell(from, opened.report);
            }
        }
    }

    /// Opens an autosave, or a version, back in its project (`of`; otherwise the one it says).
    /// `false`: it could not be.
    fn recover(&mut self, file: &std::path::Path, of: Option<&std::path::Path>) -> bool {
        match Document::recover_into(file, of) {
            Ok(d) => {
                self.replace_document(d);
                self.st.status = tr!("Recovered: save it to keep it").into();
                true
            }
            Err(e) => {
                self.st.status = tr!("Could not open: {error}", error = e);
                false
            }
        }
    }

    fn autosave_windows(&mut self, ctx: &egui::Context) {
        if let Some(lost) = self.autosaves.lost_dialog(ctx) {
            if self.recover(&lost.file, None) {
                self.autosaves.adopt(lost);
            } else {
                self.autosaves.give_back(lost);
            }
        }
        let (minutes, was) = (self.updater.prefs().copy_minutes, self.st.doc.revision());
        let asked = self.versions.show(ctx, &mut self.st, &mut self.autosaves, &self.gpu, minutes);
        if self.st.doc.revision() != was {
            self.clean_selection();
        }
        match asked {
            Some(crate::versions_ui::Ask::Open(file, of)) => self.request(Pending::Recover(file, of), ctx),
            Some(crate::versions_ui::Ask::Every(minutes)) => self.updater.set_copy_minutes(minutes),
            None => {}
        }
    }

    fn request(&mut self, action: Pending, ctx: &egui::Context) {
        if self.recorder.is_busy() {
            // What was being said is put on the timeline first.
            self.recorder.stop(&mut self.st, &mut self.playback);
            self.after_voice = Some(action);
        } else if self.st.doc.is_dirty() {
            self.pending = Some(action);
        } else {
            self.run(action, ctx);
        }
    }

    /// A template was chosen: it goes in the project if its timeline is empty, otherwise in a new one.
    fn use_template(&mut self, name: String, montage: Project, ctx: &egui::Context) {
        let p = &self.st.doc.project;
        let empty = p.video_tracks.iter().all(|t| t.events.is_empty()) && p.audio_tracks.iter().all(|t| t.events.is_empty());
        if !empty {
            self.request(Pending::Template(name, Box::new(montage)), ctx);
            return;
        }
        self.st.doc.edit(n_("Use a template"), |p| rveg_engine::template::pour(p, montage));
        self.st.sync_runtime();
        self.st.selection.clear();
        self.st.selected_track = None;
        self.fit = true;
        crate::templates_ui::arrived(&mut self.st, &name);
    }

    /// The edit of another program that was being read, once it is (`wait`: now, for captures).
    fn receive_edit(&mut self, wait: bool, ctx: &egui::Context) {
        match self.exchange.arrived(wait) {
            Some(Ok(arrival)) => self.request(Pending::Edit(Box::new(arrival)), ctx),
            Some(Err(e)) => self.st.status = tr!("Could not open: {error}", error = e),
            None => {}
        }
    }

    /// The project and its files, to be copied in one folder.
    fn gather_project(&mut self, ctx: &egui::Context) {
        self.st.doc.checkpoint(n_("Change"));
        self.st.sync_runtime();
        let project = self.project_arc();
        self.gather.start(&self.st, project, ctx);
    }

    /// The window that exports the edit to another program.
    fn send_edit(&mut self) {
        self.st.sync_runtime();
        let project = self.project_arc();
        self.send.start(&self.st, project);
    }

    /// The edit that was going to another program, once it is there (`wait`: now, for captures).
    fn edit_sent(&mut self, wait: bool) {
        if let Some(said) = self.send.poll(wait) {
            crate::robot::note(&format!("  {said}"));
            self.st.status = said;
        }
    }

    /// What is saved beside the project.
    fn view(&self) -> document::View {
        self.st.view()
    }

    fn save(&mut self, save_as: bool) -> bool {
        let path = match (&self.st.doc.path, save_as) {
            (Some(p), false) => Some(p.clone()),
            _ => {
                let mut dialog = rfd::FileDialog::new().add_filter(tr!("Rustyveg project"), &[document::EXTENSION]).set_file_name(format!("{}.{}", i18n::trc("file name", "project"), document::EXTENSION));
                // Beside the edit it comes from, and with its name.
                if let Some(edit) = self.st.from_edit.as_ref().filter(|_| self.st.doc.path.is_none()) {
                    dialog = dialog.set_file_name(exchange_ui::name(&edit.with_extension(document::EXTENSION)));
                    if let Some(folder) = edit.parent() {
                        dialog = dialog.set_directory(folder);
                    }
                }
                outside::save_file(dialog, document::EXTENSION)
            }
        };
        let Some(path) = path else { return false };
        self.save_to(path)
    }

    fn save_to(&mut self, mut path: PathBuf) -> bool {
        if path.extension().is_none() {
            path.set_extension(document::EXTENSION);
        }
        self.st.doc.view = self.view();
        match self.st.doc.save_as(&path) {
            Ok(()) => {
                self.st.settle_in(&path);
                let (project, eye) = (self.project_arc(), self.eye());
                self.autosaves.saved(&self.st.doc, project, Some(eye));
                self.st.status = tr!("Saved: {path}", path = path.display());
                true
            }
            Err(e) => {
                self.st.status = tr!("Save failed: {error}", error = e);
                false
            }
        }
    }

    /// Imports files, and those of folders, into the project's media; `spot`: also place them on
    /// the timeline, one after another (files dropped on the tracks). A `.rveg` project is opened.
    /// The files are opened in the background: see [`App::poll_imports`].
    fn import_files(&mut self, paths: Vec<PathBuf>, ctx: &egui::Context, spot: Option<DropSpot>) {
        self.import_for(paths, ctx, spot, None, None);
    }

    /// The same, for the places of the montage (`to`), or dropped on a folder of media (`onto`).
    fn import_for(&mut self, paths: Vec<PathBuf>, ctx: &egui::Context, spot: Option<DropSpot>, to: Option<To>, onto: Option<crate::media_places::Place>) {
        let (templates, paths): (Vec<PathBuf>, Vec<PathBuf>) = paths.into_iter().partition(|p| crate::templates_ui::is_template(p));
        for path in templates {
            crate::templates_ui::add(&mut self.st, path);
        }
        let (flares, paths): (Vec<PathBuf>, Vec<PathBuf>) = paths.into_iter().partition(|p| crate::flare_ui::is_flares(p));
        for path in flares {
            crate::flare_ui::bring(&mut self.st, &path);
        }
        if let Some(project) = paths.iter().find(|p| file_drop::is_project(p)) {
            self.request(Pending::Open(Some(project.clone())), ctx);
            return;
        }
        if let Some(edit) = paths.iter().find(|p| exchange_ui::is_edit(p)) {
            self.exchange.open(edit.clone(), ctx);
            return;
        }
        // Subtitles: title clips on a track of their own.
        let (subs, paths): (Vec<PathBuf>, Vec<PathBuf>) = paths.into_iter().partition(|p| rveg_engine::subtitles::is_subtitles(p));
        for path in subs {
            self.import_subtitles(Some(path));
        }
        let mut found = media_ui::with_folders(paths);
        let mut seen = std::collections::HashSet::new();
        found.retain(|(p, _)| seen.insert(p.clone()));
        let aim = Aim { spot, to, onto };
        match crate::series_ui::Question::about(&found, self.st.doc.project.settings.frame_rate) {
            Some(question) => self.sequences = Some((question, aim)),
            None => {
                found.truncate(media_ui::MOST_FILES);
                self.import_read(found.into_iter().map(|(p, names)| (p, Reading::default(), names)).collect(), aim, ctx);
            }
        }
        ctx.request_repaint();
    }

    /// The pictures numbered like this one, as a video.
    fn import_sequence(&mut self, path: &std::path::Path) {
        match crate::series_ui::Question::of_one(path, self.st.doc.project.settings.frame_rate) {
            Some(question) => self.sequences = Some((question, Aim::default())),
            None => self.st.status = crate::series_ui::alone(path),
        }
    }

    /// What was brought: one video, or photos?
    fn sequences_dialog(&mut self, ctx: &egui::Context) {
        let Some((question, _)) = self.sequences.as_mut().filter(|_| self.pending.is_none()) else { return };
        if let Some(answer) = question.window(ctx) {
            self.answer_sequences(answer, ctx);
        }
    }

    fn answer_sequences(&mut self, answer: crate::series_ui::Answer, ctx: &egui::Context) {
        if let Some((question, aim)) = self.sequences.take() {
            self.import_read(question.files(answer), aim, ctx);
        }
    }

    /// Opens these files, read as they are to be.
    fn import_read(&mut self, files: Vec<crate::series_ui::Wanted>, Aim { spot, to, onto }: Aim, ctx: &egui::Context) {
        if files.is_empty() {
            return;
        }
        let (paths, names): (Vec<(PathBuf, Reading)>, Vec<Vec<String>>) = files.into_iter().map(|(p, reading, names)| ((p, reading), names)).unzip();
        // Reading the headers and decoding the sound, a few files at a time.
        let todo: Vec<(usize, (PathBuf, Reading))> = paths.iter().cloned().enumerate().filter(|(_, (p, reading))| media_of_file(&self.st, p, *reading).is_none()).collect();
        let (tx, rx) = std::sync::mpsc::channel();
        let left = todo.len();
        let (todo, next) = (Arc::new(todo), Arc::new(std::sync::atomic::AtomicUsize::new(0)));
        for _ in 0..left.min(6) {
            let (todo, next, tx, ctx) = (todo.clone(), next.clone(), tx.clone(), ctx.clone());
            let (rt, settings) = (self.st.rt.clone(), self.st.doc.project.settings.clone());
            std::thread::spawn(move || {
                while let Some((i, (path, reading))) = todo.get(next.fetch_add(1, std::sync::atomic::Ordering::Relaxed)) {
                    let media = rt.open_ahead(&rveg_engine::MediaSource::File { path: path.clone() }, *reading, &settings);
                    // Nobody waits any more: canceled.
                    if tx.send((*i, media)).is_err() {
                        return;
                    }
                    ctx.request_repaint();
                }
            });
        }
        let placed = to.is_some();
        let home = crate::media_places::home(&self.st);
        self.imports.push(Import { ready: paths.iter().map(|_| None).collect(), paths, spot, to, names, home, onto, left, rx });
        if left > 0 && !placed {
            self.st.show_tab(Tab::Media);
        }
        ctx.request_repaint();
    }

    /// Files opened since: once all those of an import are ready, they join the project (`wait`:
    /// now, for captures).
    fn poll_imports(&mut self, wait: bool, idle: bool) {
        if std::mem::take(&mut self.st.media.cancel_opening) {
            self.imports.clear();
        }
        while let Some(import) = self.imports.first_mut() {
            while import.left > 0 {
                let next = if wait { import.rx.recv().ok() } else { import.rx.try_recv().ok() };
                let Some((i, media)) = next else { break };
                import.ready[i] = Some(media);
                import.left -= 1;
            }
            // Not in the middle of a gesture: it is a step of the history of its own.
            if (import.left > 0 && !wait) || !(idle || wait) || self.st.doc.is_live() {
                break;
            }
            let import = self.imports.remove(0);
            self.finish_import(import);
        }
        let total: usize = self.imports.iter().map(|i| i.paths.len()).sum();
        let imported = (total - self.imports.iter().map(|i| i.left).sum::<usize>(), total);
        let of_project = self.st.opening_progress().unwrap_or((0, 0));
        self.st.media.opening = (total + of_project.1 > 0).then_some((imported.0 + of_project.0, total + of_project.1));
        self.st.media.can_cancel = total > 0;
    }

    /// Files all opened: they join the project, and the timeline if they were dropped there.
    fn finish_import(&mut self, import: Import) {
        let Import { paths, spot, to, names, home, onto, ready, .. } = import;
        // New project (no media or events): offer to match it to its first media.
        let p = &self.st.doc.project;
        let fresh = p.media.is_empty() && p.video_tracks.iter().all(|t| t.events.is_empty()) && p.audio_tracks.iter().all(|t| t.events.is_empty());
        let label = match (spot.is_some(), paths.len()) {
            _ if matches!(to, Some(To::Take(_))) => n_("Add takes"),
            _ if to.as_ref().is_some_and(|t| *t != To::Music) => n_("Fill the montage"),
            (true, 1) => n_("Add media file"),
            (true, _) => n_("Add media files"),
            (false, 1) => n_("Import media file"),
            (false, _) => n_("Import media files"),
        };
        // A single undo step: import, opening the files, placement.
        self.st.doc.checkpoint(n_("Change"));
        let before = self.st.doc.project.clone();
        let mut ids = Vec::new();
        let mut opened = (*self.st.rt).clone();
        for ((path, reading), media) in paths.iter().zip(ready) {
            let name = crate::series_ui::name_of(path, *reading);
            let id = media_of_file(&self.st, path, *reading).unwrap_or_else(|| {
                let id = self.st.doc.project.add_media(&name, rveg_engine::MediaSource::File { path: self.st.as_written(path.to_path_buf()) });
                self.st.doc.project.media.iter_mut().filter(|m| m.id == id).for_each(|m| m.reading = *reading);
                if let Some(media) = media {
                    opened.adopt(id, media);
                }
                id
            });
            ids.push((id, name));
        }
        let known = self.st.doc.project.media.len() == before.media.len();
        let named: Vec<(Id, Vec<String>)> = ids.iter().map(|(id, _)| *id).zip(names).collect();
        crate::media_places::settle_new(&mut self.st.doc.project, &named, home.as_ref(), onto.as_ref());
        self.st.rt = Arc::new(opened);
        self.st.doc.touch();
        self.st.sync_runtime();
        let rt = self.st.rt.clone();
        let mut placed = Vec::new();
        if let Some(spot) = spot {
            let mut at = spot.at;
            // One that the project has already may still be on its way.
            for (id, _) in ids.iter().filter(|(id, _)| rt.error(*id).is_none() && !rt.is_opening(*id)) {
                let (created, length) = pieces::insert(&mut self.st.doc.project, &rt, &Piece::whole(*id), at, (spot.video_track, spot.audio_track), self.st.ripple);
                at += length;
                placed.extend(created);
            }
        }
        let filled = to.as_ref().filter(|t| **t != To::Music).map(|to| crate::spots_ui::receive(&mut self.st, &ids.iter().map(|(id, _)| *id).collect::<Vec<_>>(), to));
        self.st.doc.commit(label, before);
        let errors: Vec<String> = ids.iter().filter_map(|(id, name)| rt.error(*id).map(|e| tr!("{name}: {error}", name = name, error = e))).collect();
        self.st.selected_media = ids.last().map(|(id, _)| *id);
        media_ui::show_new(&mut self.st, &ids.iter().map(|(id, _)| *id).collect::<Vec<_>>());
        if !placed.is_empty() {
            self.st.selection = placed.clone();
        }
        self.st.status = if let Some(e) = errors.first() {
            if errors.len() > 1 { trn!("{error} (and {n} other problem)", "{error} (and {n} other problems)", errors.len() - 1, error = e) } else { e.clone() }
        } else {
            let n = ids.len();
            match (placed.is_empty(), self.st.ripple.is_on()) {
                (true, _) if known && n == 1 => tr!("“{name}” is already in the project", name = ids[0].1),
                (true, _) if known => tr!("These files are already in the project").into(),
                (true, _) if n == 1 => tr!("“{name}” imported: drag it onto the timeline", name = ids[0].1),
                (true, _) => trn!("{n} media file imported: drag it onto the timeline", "{n} media files imported: drag them onto the timeline", n),
                (false, false) if n == 1 => tr!("“{name}” added to the timeline", name = ids[0].1),
                (false, false) => trn!("{n} media file added to the timeline", "{n} media files added to the timeline", n),
                (false, true) if n == 1 => tr!("“{name}” inserted: what follows shifted to make room (ripple editing)", name = ids[0].1),
                (false, true) => trn!("{n} media file inserted: what follows shifted to make room (ripple editing)", "{n} media files inserted: what follows shifted to make room (ripple editing)", n),
            }
        };
        let status = std::mem::take(&mut self.st.status);
        self.st.status = crate::clip_sounds::with_note(&self.st, status, &placed);
        if errors.is_empty() {
            self.st.status = filled.unwrap_or_else(|| std::mem::take(&mut self.st.status));
            if to == Some(To::Music) {
                match ids.iter().find(|(id, _)| rt.has_audio(*id)) {
                    Some((id, _)) => crate::spots_ui::set_music(&mut self.st, *id),
                    None => self.st.status = tr!("“{name}” has no sound", name = ids[0].1),
                }
            }
        }
        // Like Vegas: the first media of a new project offers its settings (size, frame rate).
        if fresh {
            let settings = &self.st.doc.project.settings;
            self.match_offer = ids
                .iter()
                .find_map(|(id, name)| rt.video_format(*id).map(|(w, h, r)| (name, project_side(w), project_side(h), rt.duration(*id).map(|_| r))))
                .filter(|(_, w, h, rate)| (*w, *h) != (settings.width, settings.height) || rate.is_some_and(|r| r != settings.frame_rate))
                .map(|(name, width, height, rate)| MatchOffer { name: name.clone(), width, height, rate });
        }
    }

    fn toggle_play(&mut self) {
        if self.end_recording() {
            return;
        }
        if self.playback.is_playing() {
            self.playback.stop();
            // Like Vegas: Space stops and returns the cursor to the starting point (the start of the
            // region, if it was playing: it stays active).
            let region_play = self.st.region_play;
            self.st.set_cursor(self.playback.started_at);
            self.st.region_play = region_play;
        } else {
            self.start_play(self.st.cursor, 1.0);
        }
    }

    /// Whatever plays or stops ends the recording of a voice under way, and nothing else.
    fn end_recording(&mut self) -> bool {
        let on = self.recorder.is_on();
        self.recorder.stop(&mut self.st, &mut self.playback);
        on
    }

    fn play_pause(&mut self) {
        if self.end_recording() {
            return;
        }
        if self.playback.is_playing() {
            self.pause_here();
        } else {
            self.start_play(self.st.cursor, 1.0);
        }
    }

    /// Plays or stops as Space does ([`keys::play`]).
    fn play_like_space(&mut self) {
        if keys::play() == Cmd::PlayPause { self.play_pause() } else { self.toggle_play() }
    }

    /// Space pauses in place, or goes back to where playback started: the other one, from now on.
    fn switch_pause(&mut self) {
        let mut choice = self.updater.prefs().keys.clone().unwrap_or_default();
        let stays = keys::play() != Cmd::PlayPause;
        choice.set_pause(stays);
        self.updater.set_keys(choice);
        self.st.status = if stays { tr!("Space pauses where playback is, then goes on from there") } else { tr!("Space goes back to where playback started") }.into();
    }

    /// Playback from `from` at `speed` (1 = normal, negative = reverse). At the end of the
    /// project, forward restarts from the start; at the start, reverse restarts from the end.
    fn start_play(&mut self, from: Time, speed: f64) {
        if self.end_recording() {
            return;
        }
        let end = self.st.doc.project.duration();
        let from = if speed > 0.0 && from >= end {
            Time::ZERO
        } else if speed < 0.0 && from <= Time::ZERO {
            end
        } else {
            from
        };
        let p = self.project_arc();
        self.playback.update(p, self.st.rt.clone());
        if speed == 1.0 && !self.playback.is_playing() {
            self.playback.play(from);
        } else {
            self.playback.shuttle(from, speed);
        }
        self.st.cursor = from;
        self.st.cursor_moved = false;
        self.loop_region = self.st.region.is_some_and(|(a, b)| from >= a && from <= b);
    }

    /// Plays what the Audio FX library's ▶ asked for on the second output, stopping the
    /// timeline's playback; stops it after its few seconds, when ▶ is clicked again, or when the
    /// timeline plays.
    fn listen(&mut self, ctx: &egui::Context) {
        let started = self.listener.as_ref().is_some_and(|(_, p)| self.st.audition.as_ref().is_some_and(|a| Arc::ptr_eq(p, &a.project)));
        let asked = self.st.audition.as_ref().filter(|_| !started).map(|a| (a.project.clone(), a.rt.clone(), a.from));
        if let Some((asked, rt, from)) = asked {
            if self.playback.is_playing() {
                self.toggle_play();
            }
            let rt = rt.unwrap_or_else(|| self.st.rt.clone());
            match &mut self.listener {
                Some((player, project)) => {
                    player.update(asked.clone(), rt);
                    *project = asked;
                }
                None => self.listener = Some((Playback::new(asked.clone(), rt), asked)),
            }
            if let Some((player, _)) = &mut self.listener {
                player.play(from);
            }
            ctx.request_repaint();
            return;
        }
        // Playing: until its end, or until the timeline plays.
        if let (Some(a), Some((player, _))) = (&self.st.audition, &self.listener) {
            self.st.sounds.heard = player.position().seconds();
            if self.playback.is_playing() || !player.is_playing() || player.position() >= a.until {
                self.st.audition = None;
            }
            ctx.request_repaint();
        }
        if self.st.audition.is_none() {
            if let Some((player, _)) = &mut self.listener {
                if player.is_playing() {
                    player.stop();
                }
            }
        }
    }

    /// J / L: starts in that direction, or speeds up if already going that way (×1, ×2, ×4, ×8).
    fn shuttle(&mut self, direction: f64) {
        let current = if self.playback.is_playing() { self.playback.speed() } else { 0.0 };
        let speed = if current * direction > 0.0 && current.abs() >= 1.0 { (current.abs() * 2.0).min(MAX_SHUTTLE) * direction } else { direction };
        self.shuttle_at(speed);
    }

    /// Shuttle at `speed`, from the current position.
    fn shuttle_at(&mut self, speed: f64) {
        let from = if self.playback.is_playing() { self.playback.position() } else { self.st.cursor };
        self.start_play(from, speed);
        self.st.status = tr!(
            "Shuttle {direction} {speed}{muted}  ·  L: forward / faster · J: reverse · K: pause · hold K + J or L: slow motion",
            direction = if speed < 0.0 { i18n::trc("shuttle", "reverse") } else { i18n::trc("shuttle", "forward") },
            speed = speed_label(speed),
            muted = if speed.abs() > crate::playback::MAX_AUDIBLE_SPEED { tr!(" (no sound)") } else { "" }
        );
    }

    /// K / Enter: pause, the cursor stays where playback is.
    fn pause_here(&mut self) {
        if self.end_recording() {
            return;
        }
        let rate = self.st.doc.project.settings.frame_rate;
        self.playback.stop();
        let t = self.playback.position().clamp(Time::ZERO, self.st.doc.project.duration());
        // Paused inside the region that was playing: it goes on to its end afterwards.
        let region_play = self.st.region_play;
        self.st.set_cursor(snap_to_frame(t, rate));
        self.st.region_play = region_play && self.st.region.is_some_and(|(a, b)| a <= self.st.cursor && self.st.cursor < b);
    }

    fn timeline_idle(&self) -> bool {
        !self.st.doc.is_live()
    }

    fn undo(&mut self) {
        crate::crosses::cancel(&mut self.st);
        crate::in_scene::cancel(&mut self.st);
        crate::cutouts::cancel(&mut self.st);
        match self.st.keeping_place(Document::undo) {
            Some(l) => self.st.status = tr!("Undone: {action}", action = i18n::tr(&l)),
            None => self.st.status = tr!("Nothing to undo").into(),
        }
        self.clean_selection();
    }

    fn redo(&mut self) {
        crate::crosses::cancel(&mut self.st);
        crate::in_scene::cancel(&mut self.st);
        crate::cutouts::cancel(&mut self.st);
        match self.st.keeping_place(Document::redo) {
            Some(l) => self.st.status = tr!("Redone: {action}", action = i18n::tr(&l)),
            None => self.st.status = tr!("Nothing to redo").into(),
        }
        self.clean_selection();
    }

    fn clean_selection(&mut self) {
        let p = &self.st.doc.project;
        self.st.selection.retain(|id| edit::locate(p, *id).is_some());
        if self.st.trim_edge.is_some_and(|(id, _)| edit::locate(p, id).is_none()) {
            self.st.trim_edge = None;
        }
        self.st.settle_bus();
        // Transitions or markers chosen, or keyframes in a panel: Delete acts on one or the other.
        let keys = self.pancrop.any_key_selected() || self.st.fx_keys.any_selected() || self.st.curves.any_selected();
        if self.st.settle_transitions(keys) | self.st.settle_markers(keys) {
            self.pancrop.select_no_key();
            self.st.fx_keys.select_none();
            self.st.curves.select_none();
        }
        let p = &self.st.doc.project;
        if self.st.pancrop.is_some_and(|id| edit::video_event(p, id).is_none()) {
            self.st.pancrop = None;
        }
        if let Some((k, t)) = self.st.selected_track {
            let n = match k {
                Kind::Video => p.video_tracks.len(),
                Kind::Audio => p.audio_tracks.len(),
            };
            if t >= n {
                self.st.selected_track = None;
            }
        }
    }

    fn menu_bar(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        // A menu entry: its text, the command's key, and the command itself.
        let item = |ui: &mut egui::Ui, text: &str, cmd: Cmd| ui.add(egui::Button::new(text).shortcut_text(keys::key_of(cmd))).clicked();
        let mut run: Option<Cmd> = None;
        egui::MenuBar::new().ui(ui, |ui| {
            ui.menu_button(i18n::trc("menu", "File"), |ui| {
                for (text, cmd) in [(tr!("New…"), Cmd::NewProject), (tr!("New from a template…"), Cmd::NewFromTemplate), (tr!("Open…"), Cmd::Open), (tr!("Open an edit from another program…"), Cmd::OpenEdit)] {
                    if item(ui, text, cmd) {
                        run = Some(cmd);
                    }
                }
                if ui.button(tr!("Demo project")).clicked() {
                    self.request(Pending::Demo, &ctx);
                }
                if item(ui, tr!("Close project"), Cmd::CloseProject) {
                    run = Some(Cmd::CloseProject);
                }
                ui.separator();
                for (text, cmd) in [(tr!("Save"), Cmd::Save), (tr!("Save as…"), Cmd::SaveAs), (tr!("Save new version"), Cmd::SaveVersion), (tr!("Gather the project in a folder…"), Cmd::GatherProject)] {
                    if item(ui, text, cmd) {
                        run = Some(cmd);
                    }
                }
                if item(ui, tr!("Earlier versions…"), Cmd::EarlierVersions) {
                    run = Some(Cmd::EarlierVersions);
                }
                ui.separator();
                for (text, cmd) in [(tr!("Import media…"), Cmd::Import), (tr!("Import an image sequence…"), Cmd::ImportSequence), (tr!("Import subtitles…"), Cmd::ImportSubtitles), (tr!("Export…"), Cmd::Export), (tr!("Export the edit to another program…"), Cmd::ExportEdit), (tr!("Export subtitles…"), Cmd::ExportSubtitles), (tr!("Best moments…"), Cmd::FindHighlights), (tr!("Vertical version…"), Cmd::VerticalVersion), (tr!("Save as a template…"), Cmd::SaveTemplate)] {
                    if item(ui, text, cmd) {
                        run = Some(cmd);
                    }
                }
                ui.separator();
                if item(ui, tr!("Project properties…"), Cmd::ProjectProperties) {
                    self.st.show_tab(Tab::Project);
                }
                ui.separator();
                if ui.button(theme::entry(&format!("{}\tAlt+F4", tr!("Exit")))).clicked() {
                    self.request(Pending::Quit, &ctx);
                }
            });
            ui.menu_button(i18n::trc("menu", "Edit"), |ui| {
                let undo = self.st.doc.history.undo_label().map(|l| format!("{}\tCtrl+Z", tr!("Undo “{action}”", action = i18n::tr(l))));
                if ui.add_enabled(undo.is_some(), egui::Button::new(theme::entry(&undo.unwrap_or_else(|| format!("{}\tCtrl+Z", tr!("Undo")))))).clicked() {
                    self.undo();
                }
                let redo = self.st.doc.history.redo_label().map(|l| format!("{}\t{}", tr!("Redo “{action}”", action = i18n::tr(l)), keys::key_of(Cmd::Redo)));
                if ui.add_enabled(redo.is_some(), egui::Button::new(theme::entry(&redo.unwrap_or_else(|| format!("{}\t{}", tr!("Redo"), keys::key_of(Cmd::Redo)))))).clicked() {
                    self.redo();
                }
                ui.separator();
                for (text, cmd) in [(tr!("Cut"), Cmd::Cut), (tr!("Copy"), Cmd::Copy), (tr!("Paste"), Cmd::Paste), (tr!("Paste insert"), Cmd::PasteInsert), (tr!("Paste settings…"), Cmd::PasteSettings), (tr!("Delete"), Cmd::Delete)] {
                    if item(ui, text, cmd) {
                        run = Some(cmd);
                    }
                }
                ui.separator();
                let off = edit::are_off(&self.st.doc.project, &self.st.selection);
                for (text, cmd) in [(if off { tr!("Turn back on") } else { tr!("Turn off") }, Cmd::TurnOff), (tr!("Remove settings…"), Cmd::RemoveSettings)] {
                    if item(ui, text, cmd) {
                        run = Some(cmd);
                    }
                }
                ui.separator();
                for (text, cmd) in [(tr!("Select all"), Cmd::SelectAll), (tr!("Select none"), Cmd::SelectNone), (tr!("Find on the timeline…"), Cmd::Find)] {
                    if item(ui, text, cmd) {
                        run = Some(cmd);
                    }
                }
                ui.separator();
                for (text, cmd) in [(tr!("Split at cursor"), Cmd::Split), (tr!("Trim to region"), Cmd::TrimToRegion), (tr!("Group"), Cmd::Group), (tr!("Remove from group"), Cmd::Ungroup), (tr!("Clear group"), Cmd::ClearGroup), (tr!("Nest in a new timeline"), Cmd::Nest), (tr!("Align by sound"), Cmd::AlignSounds), (tr!("Cameras side by side"), Cmd::Cameras)] {
                    if item(ui, text, cmd) {
                        run = Some(cmd);
                    }
                }
                ui.separator();
                ui.menu_button(theme::entry(&format!("{}\t{}", tr!("Ripple editing"), keys::key_of(Cmd::Ripple))), |ui| self.ripple_menu(ui));
                ui.checkbox(&mut self.st.snapping, theme::entry(&format!("{}\t{}", tr!("Snapping (Shift to ignore)"), keys::key_of(Cmd::Snapping))));
                let mut hold = self.updater.prefs().hold;
                if ui.checkbox(&mut hold, tr!("Hold before moving")).on_hover_text(tr!("Off: what you take with the mouse follows it at once, even by one pixel. On: it stays in place until the mouse has clearly moved, against moves by accident.")).changed() {
                    self.updater.set_hold(ui.ctx(), hold);
                }
                inspector::points_follow_box(ui, tr!("Velocity and Pan/Crop points follow the clip's edges"), &mut self.st.points_follow);
                ui.separator();
                ui.menu_button(theme::entry(&format!("{}\t{}", tr!("Edit tool"), tools::active_name(self.st.tool, self.st.mode))), |ui| tools::tool_menu(ui, &mut self.st));
            });
            ui.menu_button(i18n::trc("menu", "Insert"), |ui| {
                for (text, cmd) in [(tr!("Video track"), Cmd::InsertVideoTrack), (tr!("Audio track"), Cmd::InsertAudioTrack), (tr!("Audio bus"), Cmd::InsertBus), (tr!("Title"), Cmd::InsertTitle), (tr!("Automatic subtitles…"), Cmd::AutoSubtitles), (tr!("Voice, from the microphone…"), Cmd::Record), (tr!("Adjustment clip"), Cmd::InsertAdjustment), (tr!("Marker"), Cmd::Marker), (tr!("Folder for the chosen tracks"), Cmd::FolderTracks), (tr!("New timeline"), Cmd::NewTimeline)] {
                    if item(ui, text, cmd) {
                        run = Some(cmd);
                    }
                }
            });
            ui.menu_button(i18n::trc("menu", "View"), |ui| {
                for (text, cmd) in [(tr!("Whole project"), Cmd::ZoomAll), (tr!("Zoom in"), Cmd::ZoomIn), (tr!("Zoom out"), Cmd::ZoomOut), (tr!("Center on cursor"), Cmd::CenterCursor), (tr!("Go to…"), Cmd::GoTo)] {
                    if item(ui, text, cmd) {
                        run = Some(cmd);
                    }
                }
                ui.separator();
                ui.checkbox(&mut self.timeline.show_buttons, theme::entry(&format!("{}\t{}", tr!("Event buttons"), keys::key_of(Cmd::ToggleEventButtons))));
                ui.checkbox(&mut self.timeline.show_waves, theme::entry(&format!("{}\t{}", tr!("Waveforms"), keys::key_of(Cmd::ToggleWaveforms))));
                ui.checkbox(&mut self.timeline.show_envs, theme::entry(&format!("{}\t{}", tr!("Envelopes"), keys::key_of(Cmd::ToggleEnvelopes))));
                let mut on = self.timeline.show_envs && crate::timeline::buses_shown(&self.st);
                if ui.checkbox(&mut on, theme::entry(&format!("{}\t{}", tr!("Buses under the tracks"), keys::key_of(Cmd::ToggleBuses)))).clicked() {
                    run = Some(Cmd::ToggleBuses);
                }
                ui.separator();
                if item(ui, tr!("Color"), Cmd::ShowColor) {
                    self.st.show_tab(Tab::Color);
                    ui.close();
                }
                if item(ui, tr!("Scopes"), Cmd::ShowScopes) {
                    self.st.show_tab(Tab::Scopes);
                    ui.close();
                }
                theme::settings_menu(ui, tr!("Picture in full screen"), |ui| {
                    if let Some(place) = self.full.menu(ui) {
                        self.full.toggle(&ctx, place);
                    }
                });
                theme::settings_menu(ui, tr!("Photo of the picture"), |ui| run = run.or(self.photo_menu(ui)));
                ui.separator();
                if item(ui, tr!("Capture preview to gallery"), Cmd::GalleryCapture) {
                    run = Some(Cmd::GalleryCapture);
                    ui.close();
                }
                if item(ui, tr!("RAM preview (region, or 10 s from the cursor)"), Cmd::RamPreview) {
                    run = Some(Cmd::RamPreview);
                    ui.close();
                }
                if ui.add_enabled(self.preview.ram_status().is_some(), egui::Button::new(theme::entry(&format!("{}\t{}", tr!("Remove the RAM preview"), keys::key_of(Cmd::ClearRamPreview))))).clicked() {
                    run = Some(Cmd::ClearRamPreview);
                    ui.close();
                }
                theme::settings_menu(ui, tr!("RAM preview memory"), |ui| self.ram_memory_menu(ui));
                theme::settings_menu(ui, tr!("Proxies"), |ui| self.st.proxies.menu(ui, &mut self.updater));
                let mut card = self.updater.prefs().card_reads;
                let about = tr!("The videos that are the hardest to read (4:2:2 from cameras, HEVC, AV1 and VP9 in 4K) are read by the graphics card when it knows them: jumps are faster, and the processor is left for the rest. The pictures are exactly the same");
                if ui.checkbox(&mut card, tr!("Read videos with the graphics card")).on_hover_text(about).changed() {
                    self.updater.set_card_reads(card);
                }
                theme::settings_menu(ui, tr!("AI engine"), |ui| self.st.ai.menu(ui));
                theme::settings_menu(ui, tr!("Audio plug-ins"), |ui| self.st.plugins.menu(ui));
                let mut compare = self.st.compare.is_some() && self.st.compare_ref.is_none();
                if ui.checkbox(&mut compare, tr!("Compare before / after")).changed() {
                    self.st.compare_ref = None;
                    self.st.compare = compare.then_some(self.st.compare.unwrap_or(0.5));
                }
                ui.checkbox(&mut self.st.zebra, tr!("Zebras (clipped highlights)"));
            });
            ui.menu_button(i18n::trc("menu", "Window"), |ui| {
                self.dock.windows_menu(ui);
            });
            ui.menu_button(i18n::trc("menu", "Help"), |ui| {
                if item(ui, tr!("Keyboard and mouse shortcuts"), Cmd::Help) {
                    self.keys.open = true;
                    ui.close();
                }
                ui.separator();
                self.updater.help_menu(ui);
            });
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                // Language, at the far right under its own name: findable whatever the language shown.
                ui.menu_button(icons::with(icons::GLOBE, i18n::language().native_name()), crate::lang::menu).response.on_hover_text("Language · Langue · Idioma · Sprache · Lingua · Język · Dil · Язык · 言語 · 언어 · 语言");
                self.edit_buttons(ui);
                self.updater.badge(ui);
            });
        });
        if let Some(cmd) = run {
            self.run_cmd(cmd, &ctx);
        }
    }

    /// Bar under the preview: playback, time, quality, and on the right the render info.
    fn transport(&mut self, ui: &mut egui::Ui, frame: i64) {
        let rate = self.st.doc.project.settings.frame_rate;
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 4.0;
            let playing = self.playback.is_playing();
            if theme::transport(ui, icons::TO_START, false, &keys::with_key(tr!("Start of project"), Cmd::ProjectStart)).clicked() {
                self.st.set_cursor(Time::ZERO);
            }
            if theme::transport(ui, if playing { icons::PAUSE } else { icons::PLAY }, false, &keys::with_key(tr!("Play / stop"), keys::play())).clicked() {
                self.play_like_space();
            }
            if theme::transport(ui, icons::STOP, false, tr!("Stop and return to where playback started (Esc)")).clicked() && playing {
                self.toggle_play();
            }
            if theme::transport(ui, icons::TO_END, false, &keys::with_key(tr!("End of project"), Cmd::ProjectEnd)).clicked() {
                self.st.set_cursor(self.st.doc.project.duration());
            }
            if theme::transport(ui, icons::LOOP, self.loop_playback, &tr!("Loop playback ({key}): of the render region, if there is one", key = keys::said(Cmd::Loop))).clicked() {
                self.loop_playback ^= true;
            }
            if theme::transport(ui, icons::PLAY_PAUSE, keys::play() == Cmd::PlayPause, &tr!("Pause in place ({key}): Space stops playback where it is, then goes on from there. Off: Space goes back to where playback started, as Esc always does.", key = keys::said(Cmd::SpacePauses))).clicked() {
                self.switch_pause();
            }
            if theme::transport(ui, icons::REFRAME, self.st.reframe.on, tr!("Reframe in the preview: drag the selected clip to move it, its corners to size it, its handle to turn it (Shift: no snapping, 15° steps). Right-click: more.")).clicked() {
                self.st.reframe.on ^= true;
                self.updater.set_reframe(self.st.reframe.on);
            }
            if theme::transport(ui, icons::MICROPHONE, self.recorder.open, &keys::with_key(tr!("Record your voice on the timeline: the microphone, its level, the countdown"), Cmd::Record)).clicked() {
                self.recorder.switch(&mut self.st, &mut self.playback);
            }
            if (self.st.cameras.on || crate::cameras_ui::any(&self.st.doc.project, &self.st.rt)) && theme::transport(ui, icons::CAMERAS, self.st.cameras.on, &tr!("The cameras side by side ({key}): click one, or press 1 to 9, to cut to it while it plays", key = keys::key_of(Cmd::Cameras))).clicked() {
                crate::cameras_ui::toggle(&mut self.st);
            }
            ui.add_space(8.0);
            ui.label(egui::RichText::new(rate.timecode(self.st.cursor)).font(theme::digits(19.0)).color(theme::CURSOR));
            // The length of the project, unless the choices on the right need its place.
            let length = format!("/ {}", rate.timecode(self.st.doc.project.duration()));
            let width = |text: &str, font| ui.painter().layout_no_wrap(text.to_owned(), font, theme::DIM).size().x;
            // The long names without what is in brackets: the list has it.
            let quality = self.quality.label();
            let quality = if theme::button_width(ui, quality) <= 100.0 { quality } else { quality.split(['(', '（']).next().unwrap_or(quality).trim_end() };
            // In a narrow window, what is found elsewhere gives its place up, never the time: the photo
            // (it is in the menus), then the engine (it goes in the list of the quality).
            let gap = ui.spacing().item_spacing.x;
            let engine = (theme::button_width(ui, self.engine_name()) + 20.0).max(66.0) + gap;
            let mut choices = (theme::button_width(ui, quality) + 20.0).max(98.0) + engine + 2.0 * (30.0 + gap) + 4.0;
            let photo = choices <= ui.available_width();
            choices -= if photo { 0.0 } else { 30.0 + gap };
            let engine_apart = choices <= ui.available_width();
            if width(&length, theme::digits(theme::BODY)) + choices + 24.0 + gap <= ui.available_width() {
                ui.label(egui::RichText::new(length).monospace().color(theme::DIM));
            }
            let speed = self.playback.speed();
            if playing && speed != 1.0 {
                let arrows = if speed < 0.0 { icons::BACKWARD } else { icons::FORWARD };
                ui.label(egui::RichText::new(icons::with(arrows, speed_label(speed))).color(theme::ACCENT)).on_hover_text(tr!("Shuttle (J / K / L)"));
            }
            let s = &self.st.doc.project.settings;
            let info = tr!(
                "{width}×{height} · {fps} fps · frame {frame}{state} · {ms} ms/frame ({engine})",
                width = s.width,
                height = s.height,
                fps = fps_label(rate),
                frame = frame,
                state = if self.preview.in_ram(frame) {
                    " (RAM)"
                } else if self.preview.shows_copies() {
                    tr!(" (quick preview)")
                } else if self.preview.is_ready(frame) {
                    ""
                } else {
                    tr!(" (rendering…)")
                },
                ms = format!("{:.0}", self.preview.last_ms),
                engine = if self.preview.last_gpu { "GPU" } else { "CPU" }
            );
            let size = format!("{}×{} · {}", s.width, s.height, tr!("{fps} fps", fps = fps_label(rate)));
            let hdr = s.hdr;
            let ram = self.preview.ram_status();
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                self.picture_buttons(ui, photo);
                if engine_apart {
                    let (name, about) = (self.engine_name(), self.about_engine());
                    theme::combo("moteur").width(66.0).selected_text(name).show_ui(ui, |ui| self.engine_choice(ui)).response.on_hover_text(about);
                }
                theme::combo("qualite").width(98.0).selected_text(quality).show_ui(ui, |ui| {
                    for q in QualityMode::ALL {
                        ui.selectable_value(&mut self.quality, q, q.label());
                    }
                    if !engine_apart {
                        ui.separator();
                        self.engine_choice(ui);
                    }
                })
                .response
                .on_hover_text(tr!("Quality of the preview"));
                if let Some(r) = ram {
                    let text = if r.ready < r.total { tr!("RAM {percent}%", percent = r.ready * 100 / r.total.max(1)) } else { trn!("RAM: {n} frame", "RAM: {n} frames", r.ready) };
                    // Shorter where there is no room, the rest on hover.
                    let wide = |text: &str| ui.painter().layout_no_wrap(text.to_owned(), theme::font(theme::SMALL), theme::GOOD).size().x + 8.0;
                    let text = if wide(&text) <= ui.available_width() { text } else { "RAM".to_owned() };
                    if wide(&text) <= ui.available_width() {
                        ui.label(egui::RichText::new(text).size(theme::SMALL).color(theme::GOOD)).on_hover_text(about_ram(&r));
                    }
                }
                if let Some(h) = hdr {
                    ui.label(egui::RichText::new(h.label()).size(theme::SMALL).color(theme::MARK))
                        .on_hover_text(tr!("HDR project: on this SDR display, highlights above white are softened in the preview.\nScopes and export keep the full image.\nSetting: project properties ({key}).", key = keys::said(Cmd::ProjectProperties)));
                }
                // The picture's size and rate; the rest (frame, time it took, engine) on hover. Under
                // an "i" where there is no room: never cut.
                let wide = ui.painter().layout_no_wrap(size.clone(), theme::font(theme::SMALL), theme::DIM).size().x;
                if wide + 12.0 <= ui.available_width() {
                    ui.add_space(4.0);
                    ui.label(theme::note(size)).on_hover_text(info);
                } else if ui.available_width() > 24.0 {
                    theme::help(ui, &info);
                }
            });
        });
    }

    /// At the end of the bar: a photo of the picture (`photo`: there is room for it), and the picture
    /// alone on a whole screen.
    fn picture_buttons(&mut self, ui: &mut egui::Ui, photo: bool) {
        let ctx = ui.ctx().clone();
        let resp = theme::transport(ui, icons::LARGER, self.full.is_on(), &tr!("The picture alone, in full screen ({key})\nRight-click: on another screen, while you edit on this one", key = keys::said(Cmd::FullScreen)));
        if resp.clicked() {
            self.full.toggle(&ctx, Place::Here);
        }
        resp.context_menu(|ui| {
            if let Some(place) = self.full.menu(ui) {
                self.full.toggle(&ctx, place);
            }
        });
        if !photo {
            return;
        }
        let resp = theme::transport(ui, icons::CAMERA, false, &tr!("Save the picture shown as a photo, in full quality ({key})\nRight-click: copy it, and other choices", key = keys::said(Cmd::SavePhoto)));
        let mut run = resp.clicked().then_some(Cmd::SavePhoto);
        resp.context_menu(|ui| run = run.or(self.photo_menu(ui)));
        if let Some(cmd) = run {
            self.run_cmd(cmd, &ctx);
        }
    }

    /// What can be done with a photo; returns the command clicked.
    fn photo_menu(&mut self, ui: &mut egui::Ui) -> Option<Cmd> {
        let mut run = None;
        for (text, cmd) in [(tr!("Save the picture as a photo…"), Cmd::SavePhoto), (tr!("Copy the picture"), Cmd::CopyPhoto)] {
            if ui.add(egui::Button::new(text).shortcut_text(keys::key_of(cmd))).clicked() {
                run = Some(cmd);
                ui.close();
            }
        }
        ui.separator();
        let options = &mut self.photos.options;
        ui.checkbox(&mut options.keep, tr!("Also add it to the project's media")).on_hover_text(tr!("Each photo saved joins the media of the project, ready to be placed on the timeline: to stop on a picture, for instance."));
        ui.checkbox(&mut options.clear, tr!("Keep what is transparent (PNG)")).on_hover_text(tr!("Where no clip covers the frame, the photo is transparent instead of black: for a title alone, or someone cut out."));
        run
    }

    /// Name of the chosen render engine. While the graphics card opens (a moment at startup), its
    /// hover text says so: a longer name would push the bar around.
    fn engine_name(&self) -> &'static str {
        match (self.gpu.enabled.load(std::sync::atomic::Ordering::Relaxed), self.gpu.status().0) {
            (false, _) => "CPU",
            (true, false) if !self.gpu.opening() => tr!("GPU (unavailable)"),
            (true, _) => "GPU",
        }
    }

    fn about_engine(&self) -> String {
        tr!(
            "Render engine for the preview and export.\nGraphics card: {about}\n\nBoth engines give the same image; the graphics card is much faster.\nWhat it cannot compute yet (correction layers, timecode) goes through the CPU.",
            about = self.gpu.status().1
        )
    }

    /// Render engine choice, in a list: GPU or CPU.
    fn engine_choice(&mut self, ui: &mut egui::Ui) {
        let on = self.gpu.enabled.load(std::sync::atomic::Ordering::Relaxed);
        let mut choice = on;
        ui.selectable_value(&mut choice, true, tr!("Graphics card (GPU)"));
        ui.selectable_value(&mut choice, false, tr!("Processor (CPU)"));
        if choice != on {
            self.gpu.enabled.store(choice, std::sync::atomic::Ordering::Relaxed);
            self.updater.set_gpu(choice);
            // Same frame: only the speed changes, recompute to show it.
            self.preview.invalidate();
            self.finer.invalidate();
            self.wall.invalidate();
        }
    }

    /// View → RAM preview memory: the most it takes, automatic (half of the free memory) or chosen,
    /// kept for the next startups, with how much of the project it holds at the preview quality.
    fn ram_memory_menu(&mut self, ui: &mut egui::Ui) {
        const GB: f64 = (1u64 << 30) as f64;
        let memory = Memory::now();
        if let Some(m) = memory {
            ui.label(egui::RichText::new(tr!("Free memory: {free} GB of {total} GB", free = gigabytes(m.free), total = format!("{:.0}", m.total as f64 / GB))).color(theme::DIM))
                .on_hover_text(tr!("What the programs have reserved is not free, even where they do not use it yet."));
        }
        let held = self.preview.ram_status().map_or(0, |r| r.bytes);
        let automatic = Budget::of(0, held, memory).most;
        let chosen = self.updater.prefs().ram_mb;
        let mut auto = chosen == 0;
        let tip = memory.map(|m| tr!("The most it takes. It always leaves {spare} GB of memory free, and gives some back when another program needs it.", spare = gigabytes(m.spare))).unwrap_or_default();
        if ui.checkbox(&mut auto, tr!("Automatic: half of the free memory ({size} GB now)", size = gigabytes(automatic))).on_hover_text(&tip).changed() {
            let mb = if auto { 0 } else { (automatic >> 20) as u32 };
            self.updater.set_ram_mb(mb, true);
        }
        let most = memory.map_or(64.0, |m| (m.total as f64 / GB * 0.9 * 2.0).floor() / 2.0).max(0.5);
        let mut gb = if auto { automatic as f64 / GB } else { f64::from(chosen) / 1024.0 };
        let slider = crate::grip::slider_if(ui, !auto, &mut gb, 0.5..=most, |s| s.step_by(0.5).suffix(format!(" {}", tr!("GB")))).on_hover_text(tip);
        // Automatic, it only shows the size, which the slider rounds: that is not a choice.
        if !auto && (slider.changed() || slider.drag_stopped()) {
            self.updater.set_ram_mb((gb * 1024.0).round() as u32, !slider.dragged());
        }
        // What it holds: frames of the project at the preview quality, on the playback grid.
        let s = &self.st.doc.project.settings;
        let scale = f64::from(self.quality.quality().scale);
        let frame = (f64::from(s.width) * scale).ceil() * (f64::from(s.height) * scale).ceil() * 4.0;
        let budget = Budget::of(self.updater.prefs().ram_mb, held, memory);
        let per_second = s.frame_rate.fps() / preview_step(s.frame_rate, 1.0) as f64;
        let seconds = budget.now as f64 / frame.max(1.0) / per_second.max(1.0);
        ui.label(egui::RichText::new(tr!("About {seconds} s of the project at the preview quality ({quality})", seconds = format!("{seconds:.0}"), quality = self.quality.label())).color(theme::DIM));
        if budget.now < budget.most {
            ui.label(egui::RichText::new(tr!("{size} GB for now: the rest is left to the other programs", size = gigabytes(budget.now))).color(theme::DIM));
        }
    }

    /// Snapping, undo and redo: on the right of the menu bar.
    fn edit_buttons(&mut self, ui: &mut egui::Ui) {
        let redo = self.st.doc.history.redo_label().map(|l| keys::with_key(&tr!("Redo “{action}”", action = i18n::tr(l)), Cmd::Redo)).unwrap_or_else(|| tr!("Nothing to redo").into());
        if theme::tool_if(ui, self.st.doc.history.redo_label().is_some(), icons::REDO, false, redo).clicked() {
            self.redo();
        }
        let undo = self.st.doc.history.undo_label().map(|l| keys::with_key(&tr!("Undo “{action}”", action = i18n::tr(l)), Cmd::Undo)).unwrap_or_else(|| tr!("Nothing to undo").into());
        if theme::tool_if(ui, self.st.doc.history.undo_label().is_some(), icons::UNDO, false, undo).clicked() {
            self.undo();
        }
        ui.add_space(6.0);
        if theme::switch(ui, icons::MAGNET, tr!("Snapping"), self.st.snapping).on_hover_text(tr!("Snaps to edges, the cursor, markers and beats (Shift to ignore)")).clicked() {
            self.st.snapping ^= true;
        }
        let on = self.st.ripple.is_on();
        let resp = theme::switch(ui, icons::RIPPLE, tr!("Ripple"), on)
            .on_hover_text(tr!("Ripple editing ({key}): {mode}\nDeleting closes the gap, trimming or moving pulls what follows, dropping media inserts it.\nRight-click: scope", mode = self.st.ripple.label(), key = keys::said(Cmd::Ripple)));
        if resp.clicked() {
            self.st.toggle_ripple();
        }
        resp.context_menu(|ui| self.ripple_menu(ui));
    }

    /// Choice of the ripple editing scope.
    fn ripple_menu(&mut self, ui: &mut egui::Ui) {
        for mode in [edit::Ripple::Off, edit::Ripple::Tracks, edit::Ripple::All] {
            if ui.radio(self.st.ripple == mode, mode.label()).clicked() {
                self.st.set_ripple(mode);
                ui.close();
            }
        }
    }

    fn preview_panel(&mut self, ui: &mut egui::Ui) {
        crate::source_viewer::tabs(ui, &mut self.st);
        // An edge being trimmed comes first: its picture, in place of the media looked at.
        if self.st.source.shown && self.sides.is_empty() {
            let gpu = self.gpu.clone();
            // At rest on a whole screen, with all its pixels.
            let whole = self.full.is_on() && !self.viewer.is_playing();
            let quality = if whole { Quality { scale: 1.0, ..self.quality.quality() } } else { self.quality.quality() };
            self.viewer.show(ui, &mut self.st, &gpu, quality);
            return;
        }
        let rate = self.st.doc.project.settings.frame_rate;
        let s = &self.st.doc.project.settings;
        let (w, h) = (s.width as f32, s.height as f32);
        let frame = rate.frame_at(snap_to_frame(self.st.cursor, rate));
        let avail = ui.available_rect_before_wrap();
        // Under the frame: the transport bar (playback, time, quality).
        let bar_h = 36.0;
        let (area, _) = ui.allocate_exact_size(egui::vec2(avail.width(), (avail.height() - bar_h).max(40.0)), egui::Sense::hover());
        ui.painter().rect_filled(area, 0.0, theme::STAGE);
        let k = (area.width() / w).min(area.height() / h);
        let whole = egui::Rect::from_center_size(area.center(), egui::vec2(w * k, h * k));
        let ctx = ui.ctx().clone();
        let bar = egui::Rect::from_min_max(egui::pos2(area.left() + 8.0, area.bottom()), egui::pos2(area.right() - 8.0, avail.bottom()));
        if !self.sides.is_empty() {
            for (i, (side, img)) in self.sides.iter().zip(edge_view::places(area, self.sides.len(), (w, h))).enumerate() {
                let preview = if i == 0 { Some(&mut self.preview) } else { self.second.as_mut() };
                edge_view::paint(ui.painter(), preview.and_then(|p| p.texture(&ctx, side.frame)), img);
                side.caption(ui, &self.st.doc.project, img);
            }
            return self.transport(&mut ui.new_child(egui::UiBuilder::new().max_rect(bar).layout(egui::Layout::left_to_right(egui::Align::Center))), frame);
        }
        if self.wall.is_on() {
            let result = if self.st.cameras.result { self.preview.texture(&ctx, frame).map(|tex| tex.id()) } else { None };
            self.wide = None;
            self.wall.show(ui, &mut self.st, area, result);
            return self.transport(&mut ui.new_child(egui::UiBuilder::new().max_rect(bar).layout(egui::Layout::left_to_right(egui::Align::Center))), frame);
        }
        // Looked at from closer; not in the middle of a gesture, which counts from where it started.
        let over = ctx.input(|i| i.pointer.hover_pos()).filter(|_| ui.rect_contains_pointer(area));
        let busy = ctx.input(|i| i.pointer.primary_down() || i.pointer.secondary_down());
        // About to be placed in the scene, something has the wheel: the view has it with Ctrl.
        let taken = self.st.scene.has_wheel(&ctx);
        let turned = self.close.steer(ui, over, Stage { area, whole, reach: [0.5; 2] }, busy, taken.then_some(true));
        let img = self.close.place(whole);
        let seen = img.intersect(area);
        self.wide = (self.close.zoom() > 1.0 && !self.playback.is_playing()).then(|| img.width() * ctx.pixels_per_point() / w);
        let mut stage = ui.new_child(egui::UiBuilder::new().id_salt("stage").max_rect(area));
        stage.shrink_clip_rect(area);
        let shown = self.preview.texture(&ctx, frame).map(|tex| tex.id());
        let shown = self.finer.over(&self.preview, frame).and_then(|p| p.texture(&ctx, frame)).map(|tex| tex.id()).or(shown);
        self.on_stage(&mut stage, frame, (img, seen, area), shown, turned);
        self.close.button(&mut stage, area);
        self.transport(&mut ui.new_child(egui::UiBuilder::new().max_rect(bar).layout(egui::Layout::left_to_right(egui::Align::Center))), frame);
    }

    /// What the preview shows, for the windows where the picture is alone.
    fn seen(&mut self, ctx: &egui::Context) -> Seen {
        if self.st.source.shown && self.sides.is_empty() && let Some(seen) = self.viewer.seen(ctx, &self.st) {
            return seen;
        }
        let s = &self.st.doc.project.settings;
        let (rate, size) = (s.frame_rate, egui::vec2(s.width as f32, s.height as f32));
        let pictures = if self.sides.is_empty() {
            let frame = rate.frame_at(snap_to_frame(self.st.cursor, rate));
            let shown = self.preview.picture(ctx, frame);
            vec![self.finer.over(&self.preview, frame).and_then(|p| p.picture(ctx, frame)).or(shown)]
        } else {
            let previews = [Some(&mut self.preview), self.second.as_mut()];
            self.sides.iter().zip(previews).map(|(side, preview)| preview.and_then(|p| p.picture(ctx, side.frame))).collect()
        };
        Seen { pictures, size, at: self.st.cursor, length: self.st.doc.project.duration(), rate, playing: self.playback.is_playing() }
    }

    /// What was clicked in the windows where the picture is alone.
    fn full_screen_asks(&mut self, ctx: &egui::Context) {
        let source = self.st.source.shown;
        for ask in self.full.asks(ctx) {
            match ask {
                Ask::Play if source => self.viewer.toggle(&mut self.st),
                Ask::Play => self.play_like_space(),
                Ask::Go(t) if source => crate::source_viewer::move_to(&mut self.st, t),
                Ask::Go(t) => self.st.set_cursor(t),
                Ask::Photo => self.take_photo(false, ctx),
                Ask::Copy => self.take_photo(true, ctx),
            }
            ctx.request_repaint();
        }
    }

    /// The picture shown, for a photo: that of the media looked at, else that of the project.
    fn shot(&mut self) -> Option<Shot> {
        if self.st.source.shown {
            return self.viewer.shot(&self.st);
        }
        self.st.sync_runtime();
        let (project, rt) = (self.project_arc(), self.st.rt.clone());
        let rate = project.settings.frame_rate;
        let at = snap_to_frame(self.st.cursor, rate);
        Some(Shot { frame: rate.frame_at(at), name: photo::name(self.st.doc.title().trim_end_matches(" *"), rate, at), project, rt })
    }

    /// A photo of the picture: `copy`, for another program to paste; otherwise in a file, asked for.
    fn take_photo(&mut self, copy: bool, ctx: &egui::Context) {
        let Some(shot) = self.shot() else {
            self.st.status = tr!("There is no picture here to take").into();
            return self.full.say(ctx, &self.st.status);
        };
        if copy {
            self.st.status = tr!("Copying the picture…").into();
            return self.photos.take(shot, None, &self.gpu, ctx);
        }
        let jpeg = self.photos.options.jpeg;
        let kinds = [(tr!("PNG picture"), &["png"][..]), (tr!("JPEG picture"), &["jpg", "jpeg"][..])];
        let mut dialog = rfd::FileDialog::new().set_file_name(format!("{}.{}", shot.name, if jpeg { "jpg" } else { "png" }));
        // The first one is the one offered.
        for (name, extensions) in if jpeg { [kinds[1], kinds[0]] } else { kinds } {
            dialog = dialog.add_filter(name, extensions);
        }
        let folder = self.photos.folder.clone().or_else(|| Some(self.st.doc.path.as_ref()?.parent()?.to_owned()));
        if let Some(folder) = folder {
            dialog = dialog.set_directory(folder);
        }
        let Some(mut to) = outside::save_file(dialog, "png") else { return };
        if to.extension().is_none() {
            to.set_extension(if jpeg { "jpg" } else { "png" });
        }
        self.photos.options.jpeg = photo::kind_of(&to) == rveg_media::convert::PhotoKind::Jpeg;
        self.photos.folder = to.parent().map(PathBuf::from);
        self.st.status = tr!("Saving the photo…").into();
        self.photos.take(shot, Some(to), &self.gpu, ctx);
    }

    /// The photos made since the last frame.
    fn photos_done(&mut self, wait: bool, ctx: &egui::Context) {
        for done in self.photos.poll(wait) {
            self.st.status = match done {
                photo::Done::Saved(path) => {
                    let said = tr!("Photo saved: {path}", path = path.display());
                    self.full.say(ctx, &tr!("Photo saved: {path}", path = path.file_name().unwrap_or_default().to_string_lossy()));
                    if self.photos.options.keep {
                        self.import_files(vec![path], ctx, None);
                    }
                    said
                }
                photo::Done::Copied(picture) => {
                    // Not over what the user copied, during an automated check.
                    if !crate::robot::unseen() {
                        ctx.copy_image(picture);
                    }
                    let said = tr!("Picture copied: paste it in another program");
                    self.full.say(ctx, said);
                    said.into()
                }
                photo::Done::Failed(e) => {
                    let said = tr!("Could not save the photo: {error}", error = e);
                    self.full.say(ctx, &said);
                    said
                }
            };
        }
    }

    /// The frame, at `img`, and what is set on it with the mouse; `seen`: its part within `area`. `turned`: the wheel was, by
    /// that much, for something else than how close the view is.
    fn on_stage(&mut self, ui: &mut egui::Ui, frame: i64, (img, seen, area): (egui::Rect, egui::Rect, egui::Rect), shown: Option<egui::TextureId>, turned: f32) {
        if let Some(tex) = shown {
            ui.painter().image(tex, img, egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)), Color32::WHITE);
        }
        // The selected clip, moved and sized by hand: beneath everything else that takes the mouse.
        // A shape being drawn has the mouse for itself, so does the object about to be followed.
        let drawing = crate::masks::overlay(ui, &mut self.st, img, area) || crate::cutouts::overlay(ui, &mut self.st, img, area) || crate::crosses::pick_overlay(ui, &mut self.st, img, area, shown) || crate::in_scene::pick_overlay(ui, &mut self.st, img, area, turned);
        if !self.playback.is_playing() && self.st.pick.is_none() && !drawing {
            crate::reframe::overlay(ui, &mut self.st, img, area);
        }
        // The windows of the adjusted color layer, otherwise the mask of the adjusted effect.
        if !drawing {
            let windows = self.dock.is_visible(Tab::Color) && crate::window_overlay::layer_overlay(ui, &mut self.st, img, area);
            if !windows && self.dock.is_visible(Tab::Fx) {
                crate::window_overlay::mask_overlay(ui, &mut self.st, img, area);
            }
        }
        self.color_overlays(ui, frame, img, seen);
        if !self.playback.is_playing() && self.st.pick.is_none() && !drawing {
            crate::library::center_overlay(ui, &mut self.st, img);
            let effects = self.dock.is_visible(Tab::Fx) || self.dock.is_visible(Tab::Flare);
            if effects {
                crate::fx_library::center_overlay(ui, &mut self.st, img);
            }
            let panels = (effects, self.dock.is_visible(Tab::Color));
            crate::crosses::overlay(ui, &mut self.st, img, area, shown, panels);
            crate::in_scene::overlay(ui, &mut self.st, img, area);
        }
        crate::fx_library::audition_overlay(ui, &self.st, seen);
        crate::compositing_ui::hover_overlay(ui, &self.st, seen);
        crate::fx_library::eyedropper_overlay(ui, &mut self.st, seen);
    }

    /// Over the preview: zebras, before / after curtain, eyedropper.
    fn color_overlays(&mut self, ui: &mut egui::Ui, frame: i64, img: egui::Rect, seen: egui::Rect) {
        let ctx = ui.ctx().clone();
        let uv = egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0));
        // What is on screen, and its number among those of both.
        let (front, of) = match self.finer.over(&self.preview, frame) {
            Some(p) => (&*p, 1 << 63),
            None => (&self.preview, 0),
        };
        if self.st.zebra {
            if let Some((stamp, picture)) = front.shown() {
                // In HDR, zebras read the frame's signal (what touches the peak).
                let hdr = self.st.doc.project.settings.hdr;
                if let Some(tex) = self.scopes.zebra(&ctx, stamp | of, picture, scopes::zebra_threshold(hdr.as_ref())) {
                    ui.painter().image(tex.id(), img, uv, Color32::WHITE);
                }
            }
        }
        if let Some(f) = self.st.compare {
            let x = img.left() + f * img.width();
            if let Some(r) = &self.st.compare_ref {
                // Gallery frame to the left of the curtain, at its proportions.
                let left = egui::Rect::from_min_max(img.min, egui::pos2(x, img.max.y));
                let painter = ui.painter().with_clip_rect(left.intersect(ui.clip_rect()));
                painter.rect_filled(left, 0.0, Color32::BLACK);
                let (w, h) = (r.size[0] as f32, r.size[1] as f32);
                let k = (img.width() / w).min(img.height() / h);
                painter.image(r.texture.id(), egui::Rect::from_center_size(img.center(), egui::vec2(w * k, h * k)), uv, Color32::WHITE);
            }
            let grip = egui::Rect::from_center_size(egui::pos2(x, img.center().y), egui::vec2(16.0, img.height()));
            let resp = ui.interact(grip, ui.scope_id().with("rideau avant-apres"), egui::Sense::drag());
            if resp.hovered() || resp.dragged() {
                ctx.set_cursor_icon(egui::CursorIcon::ResizeHorizontal);
            }
            if resp.dragged() {
                if let Some(p) = crate::grip::handle(&resp, egui::pos2(x, img.center().y)) {
                    self.st.compare = Some(((p.x - img.left()) / img.width()).clamp(0.0, 1.0));
                }
            }
            let painter = ui.painter();
            painter.line_segment([egui::pos2(x, img.top()), egui::pos2(x, img.bottom())], egui::Stroke::new(2.0, Color32::from_white_alpha(230)));
            painter.circle(egui::pos2(x, seen.center().y), 7.0, theme::POPUP, egui::Stroke::new(2.0, Color32::WHITE));
            let (left, right) = if self.st.compare_ref.is_some() { (tr!("Reference"), tr!("Shot")) } else { (tr!("Before"), tr!("After")) };
            // Under the button of the view, in the same corner.
            let under = if self.close.is_whole() { 8.0 } else { theme::ROW + 14.0 };
            for (text, pos, align) in [(left, seen.left_top() + egui::vec2(8.0, 8.0), egui::Align2::LEFT_TOP), (right, seen.right_top() + egui::vec2(-8.0, under), egui::Align2::RIGHT_TOP)] {
                theme::badge(painter, pos, align, text, theme::BRIGHT);
            }
        }
        if let Some(pick) = self.st.pick {
            let resp = ui.interact(img, ui.scope_id().with("pipette"), egui::Sense::click());
            if resp.hovered() {
                ctx.set_cursor_icon(egui::CursorIcon::Crosshair);
            }
            if resp.clicked() {
                if let (Some(p), Some((image, _))) = (resp.interact_pointer_pos(), front.shown().and_then(|(_, picture)| picture.pixels())) {
                    let rgb = scopes::sample(image, (p.x - img.left()) / img.width(), (p.y - img.top()) / img.height());
                    // In HDR, the preview is softened: the frame's color is restored.
                    let rgb = self.st.doc.project.settings.hdr.map_or(rgb, |h| h.from_sdr(rgb));
                    color_ui::picked(&mut self.st, pick, rgb);
                }
                self.st.pick = None;
            }
        }
    }

    /// First media of a new project (like Vegas): match the project to it? Enter: yes;
    /// Esc or click elsewhere: keep the settings.
    fn match_dialog(&mut self, ctx: &egui::Context) {
        let Some(offer) = &self.match_offer else { return };
        if self.pending.is_some() {
            return;
        }
        let s = &self.st.doc.project.settings;
        let mut choice = None;
        let modal = egui::Modal::new(egui::Id::unique("adapter-projet")).show(ctx, |ui| {
            ui.set_width(420.0);
            theme::title(ui, icons::PROJECT, tr!("Match project settings to this media?"), "");
            let what = match offer.rate {
                Some(r) => tr!("“{name}”: {width}×{height} video at {fps} fps.", name = offer.name, width = offer.width, height = offer.height, fps = fps_label(r)),
                None => tr!("“{name}”: {width}×{height} image.", name = offer.name, width = offer.width, height = offer.height),
            };
            ui.label(what);
            ui.label(theme::note(tr!("Current project: {width}×{height} at {fps} fps.", width = s.width, height = s.height, fps = fps_label(s.frame_rate))));
            theme::buttons(ui, |ui| {
                if theme::main_button(ui, true, tr!("Match project")).clicked() {
                    choice = Some(true);
                }
                if theme::other_button(ui, tr!("Keep settings")).clicked() {
                    choice = Some(false);
                }
            });
        });
        if ctx.input(|i| i.key_pressed(Key::Enter)) {
            choice = Some(true);
        } else if modal.should_close() {
            choice = Some(false);
        }
        if let Some(accept) = choice {
            self.answer_match(accept);
        }
    }

    /// Answer to the offer to match the project to its first media.
    fn answer_match(&mut self, accept: bool) {
        let Some(offer) = self.match_offer.take() else { return };
        if !accept {
            self.st.status = tr!("Project settings kept ({key} to change them)", key = keys::said(Cmd::ProjectProperties));
            return;
        }
        let rate = offer.rate.unwrap_or(self.st.doc.project.settings.frame_rate);
        self.st.doc.edit(n_("Match project to media"), |p| {
            p.settings.width = offer.width;
            p.settings.height = offer.height;
            p.settings.frame_rate = rate;
        });
        self.st.status = tr!("Project set to {width}×{height} at {fps} fps, like “{name}”", width = offer.width, height = offer.height, fps = fps_label(rate), name = offer.name);
    }

    /// The editor is about to close, and exports are not finished.
    fn leaving_dialog(&mut self, ctx: &egui::Context) {
        if self.leaving.is_none() {
            return;
        }
        let (left, gathering) = (self.export.queue.left() + usize::from(self.send.is_running()), self.gather.is_running());
        // The last one has just ended: nothing holds it back any more.
        let mut choice = (left == 0 && !gathering).then_some(true);
        egui::Modal::new(egui::Id::unique("exports left?")).show(ctx, |ui| {
            ui.set_width(400.0);
            if left > 0 {
                theme::title(ui, icons::EXPORT, tr!("Stop exporting?"), "");
                ui.label(trn!("{n} export is not finished: closing Rustyveg gives it up.", "{n} exports are not finished: closing Rustyveg gives them up.", left));
            } else {
                theme::title(ui, icons::PROJECT, tr!("Stop gathering the project?"), "");
            }
            if gathering {
                ui.label(tr!("The project is still being copied in its folder: closing Rustyveg gives it up."));
            }
            theme::buttons(ui, |ui| {
                if theme::main_button(ui, true, if left > 0 { tr!("Keep exporting") } else { tr!("Go on") }).clicked() {
                    choice = Some(false);
                }
                if theme::other_button(ui, tr!("Close anyway")).clicked() {
                    choice = Some(true);
                }
            });
        });
        if let Some(leave) = choice {
            let action = self.leaving.take();
            if leave && let Some(action) = action {
                self.export.queue.stop();
                self.gather.stop();
                self.send.stop();
                self.run(action, ctx);
            }
        }
    }

    fn close_dialog(&mut self, ctx: &egui::Context) {
        let Some(_) = &self.pending else { return };
        let mut choice = None;
        egui::Modal::new(egui::Id::unique("enregistrer?")).show(ctx, |ui| {
            ui.set_width(380.0);
            theme::title(ui, icons::WARNING, tr!("Save changes?"), "");
            ui.label(tr!("“{name}” has been modified.", name = self.st.doc.title().trim_end_matches(" *")));
            theme::buttons(ui, |ui| {
                if theme::main_button(ui, true, tr!("Save")).clicked() {
                    choice = Some(0);
                }
                if theme::other_button(ui, tr!("Don't save")).clicked() {
                    choice = Some(1);
                }
                if theme::other_button(ui, tr!("Cancel")).clicked() {
                    choice = Some(2);
                }
            });
        });
        match choice {
            Some(0) => {
                if self.save(false) {
                    let a = self.pending.take().expect("action");
                    self.run(a, ctx);
                }
            }
            Some(1) => {
                let a = self.pending.take().expect("action");
                // What is given up stays among the versions.
                self.autosaves.given_up(&self.st.doc);
                self.run(a, ctx);
            }
            Some(2) => self.pending = None,
            _ => {}
        }
    }
}

impl App {
    /// Automated checks: the gestures of the script, or of the robot, instead of the mouse's.
    fn act(&mut self, ctx: &egui::Context, raw: &mut egui::RawInput) {
        let Some(c) = &mut self.capture else { return };
        // Only the script's gestures count: the real mouse (and keyboard) of whoever is using the
        // PC during the check must not move the simulated pointer.
        raw.events.retain(|e| !crate::windows::by_hand(e));
        if let Some(mut robot) = self.robot.take() {
            if let Some(wish) = robot.play(ctx, raw, &self.st.doc.project) {
                self.grant(wish, ctx);
            }
            if robot.elsewhere && let Some(window) = self.full.viewports().pop() {
                crate::windows::Acted::add(ctx, window, std::mem::take(&mut raw.events));
            }
            self.robot = Some(robot);
            return;
        }
        // Files "dragged from Explorer": they hover over the window on every frame.
        raw.hovered_files = c.files.iter().map(|p| egui::HoveredFile { path: Some(p.clone()), ..Default::default() }).collect();
        if c.frames < 20 || c.film.as_mut().is_some_and(|f| !f.next(raw)) {
            return;
        }
        let Some(step) = c.script.pop_front() else { return };
        // `1:move X Y`: in the first of the other windows.
        let (window, step) = match step.split_once(':').and_then(|(n, s)| Some((n.parse::<usize>().ok()?, s))) {
            Some((n, s)) => (n, s.to_owned()),
            None => (0, step),
        };
        let there = window.checked_sub(1).and_then(|k| self.dock.viewports().into_iter().chain(self.full.viewports()).nth(k)).unwrap_or(egui::ViewportId::ROOT);
        let already = raw.events.len();
        let w: Vec<&str> = step.split_whitespace().collect();
        let num = |i: usize| w.get(i).and_then(|s| s.parse::<f32>().ok()).unwrap_or(0.0);
        let pos = egui::pos2(num(1), num(2));
        match w.first().copied() {
            Some("move") => raw.events.push(egui::Event::PointerMoved(pos)),
            Some("down" | "up" | "rdown" | "rup" | "mdown" | "mup") => {
                let button = match w[0].as_bytes()[0] {
                    b'r' => egui::PointerButton::Secondary,
                    b'm' => egui::PointerButton::Middle,
                    _ => egui::PointerButton::Primary,
                };
                raw.events.push(egui::Event::PointerMoved(pos));
                raw.events.push(egui::Event::PointerButton { pos, button, pressed: w[0].ends_with("down"), modifiers: c.modifiers });
            }
            Some("drag") => {
                // drag X0 Y0 X1 Y1 N: press, N moves, release (over N+2 frames).
                let (x1, y1, n) = (num(3), num(4), num(5).max(1.0) as usize);
                let mut steps = vec![format!("down {} {}", pos.x, pos.y)];
                for k in 1..=n {
                    let t = k as f32 / n as f32;
                    steps.push(format!("move {} {}", pos.x + (x1 - pos.x) * t, pos.y + (y1 - pos.y) * t));
                }
                steps.push(format!("up {x1} {y1}"));
                for s in steps.into_iter().rev() {
                    c.script.push_front(format!("{window}:{s}"));
                }
            }
            Some("mods") => {
                c.modifiers = Modifiers { ctrl: w.contains(&"ctrl"), command: w.contains(&"ctrl"), shift: w.contains(&"shift"), alt: w.contains(&"alt"), ..Modifiers::NONE };
                raw.events.push(egui::Event::ModifiersChanged(c.modifiers));
            }
            // numpad N: numpad digit N; key N: the main keyboard's.
            Some(step @ ("key" | "numpad")) => {
                if let Some(d) = w.get(1).and_then(|k| k.parse::<u8>().ok()).filter(|d| *d <= 9) {
                    keys::simulate_pad(d, step == "numpad");
                }
                if let Some(key) = w.get(1).and_then(|k| Key::from_name(k)) {
                    for pressed in [true, false] {
                        raw.events.push(egui::Event::Key { key, physical_key: None, pressed, repeat: false, modifiers: c.modifiers });
                    }
                }
            }
            // keydown / keyup NAME: key held then released (K + L…).
            Some(step @ ("keydown" | "keyup")) => {
                if let Some(key) = w.get(1).and_then(|k| Key::from_name(k)) {
                    raw.events.push(egui::Event::Key { key, physical_key: None, pressed: step == "keydown", repeat: false, modifiers: c.modifiers });
                }
            }
            Some("text") => raw.events.push(egui::Event::Text(w[1..].join(" "))),
            // What Windows makes of Ctrl+X, and of Shift+Delete.
            Some("cut") => raw.events.push(egui::Event::Cut),
            Some("wheel") => {
                // wheel X Y NOTCHES: wheel (with the current modifiers) at point X Y.
                raw.events.push(egui::Event::PointerMoved(pos));
                raw.events.push(egui::Event::MouseWheel { unit: egui::MouseWheelUnit::Line, delta: egui::vec2(0.0, num(3)), modifiers: c.modifiers, phase: egui::TouchPhase::Move, source: egui::MouseWheelSource::Wheel });
            }
            Some("wait") => {
                for _ in 1..num(1) as usize {
                    c.script.push_front("noop".into());
                }
            }
            // sleep MILLISECONDS: what is made in the background gets on, before a film.
            Some("sleep") => std::thread::sleep(std::time::Duration::from_millis(num(1) as u64)),
            // ready: once the templates have done what the setup asked of them, and the voice is written down.
            Some("ready") if crate::templates_ui::waits(&self.st) || self.st.crosses.busy() || self.st.scene.busy() || self.st.cutouts.busy() || self.st.speech.busy() => c.script.push_front(step),
            // cursor SECONDS: the cursor placed there.
            Some("cursor") => {
                self.st.cursor = Time::from_seconds(f64::from(num(1)));
                self.st.cursor_moved = true;
            }
            // roll … wrap: what is in between is filmed.
            Some("roll") => {
                // What was said when the project opened names its folders.
                self.st.status.clear();
                c.film.iter_mut().for_each(|f| f.roll(raw));
            }
            Some("wrap") => {
                if c.film.as_mut().is_some_and(|f| !f.wrap()) {
                    c.script.push_front(step);
                }
            }
            Some("shot") => c.shot = w.get(1).map(|p| (there, PathBuf::from(p))),
            Some("crash") => panic!("crash asked by the script"),
            // hoverfile X Y PATH…: files from Explorer hover over the window at X Y;
            // dropfile: they are dropped there.
            Some("hoverfile") => {
                c.files = w.iter().skip(3).map(PathBuf::from).collect();
                c.file_pos = Some(pos);
                raw.hovered_files = c.files.iter().map(|p| egui::HoveredFile { path: Some(p.clone()), ..Default::default() }).collect();
            }
            Some("dropfile") => {
                raw.hovered_files.clear();
                raw.dropped_files = std::mem::take(&mut c.files).into_iter().map(|p| Arc::new(ScriptedFile(p)) as egui::DroppedFileHandle).collect();
            }
            _ => {}
        }
        if let Some(f) = &mut c.film {
            f.follow(&raw.events[already..]);
        }
        if there != egui::ViewportId::ROOT {
            crate::windows::Acted::add(ctx, there, raw.events.split_off(already));
        }
    }
}

impl eframe::App for App {
    fn raw_input_hook(&mut self, ctx: &egui::Context, raw: &mut egui::RawInput) {
        // Also called for the windows drawn on their own.
        if raw.viewport_id != egui::ViewportId::ROOT {
            return;
        }
        self.act(ctx, raw);
        self.full.listen(&mut self.dock.relay, &mut self.dock.asked);
        self.dock.deliver(ctx, raw);
    }

    /// Before each frame, and alone while the window is minimized: `eframe` then draws none.
    fn logic(&mut self, ctx: &egui::Context, _: &mut eframe::Frame) {
        let hidden = ctx.input(|i| i.viewport().visible()) == Some(false);
        // Window closing: ask whether to save, and about the exports that are not finished. Here, for
        // the task bar closes a minimized window too: it comes back to ask.
        if ctx.input(|i| i.viewport().close_requested()) && !self.allow_close && (self.st.doc.is_dirty() || self.recorder.is_busy() || self.export.is_running() || self.gather.is_running() || self.send.is_running()) {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            if hidden {
                ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
                ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
            }
            self.request(Pending::Quit, ctx);
        }
        // Whatever wakes a minimized editor up is followed by the interface (the autosaves, the next
        // export, the proxies, the end of the region that plays, the memory to give back): it is
        // drawn once all the same, which `eframe` paces.
        self.unseen = hidden && !self.unseen;
        if self.unseen {
            ctx.send_viewport_cmd(egui::ViewportCommand::RequestPaintWhileHidden);
            ctx.request_repaint();
        }
    }

    fn ui(&mut self, ui: &mut egui::Ui, frame: &mut eframe::Frame) {
        let _frame_done = crate::crash::frame();
        let ctx = ui.ctx().clone();
        self.dock.relay.begin(&ctx);

        // Files dragged from Explorer: their ghost on the timeline while hovering;
        // dropped on the tracks, they are placed there (elsewhere, they join the project's media).
        let scripted = self.capture.as_ref().and_then(|c| c.file_pos).or(self.robot.as_ref().and_then(Robot::pointer));
        let (project, rt) = (&self.st.doc.project, &self.st.rt);
        let open = |path: &std::path::Path| media_of_file(&self.st, path, Reading::default()).filter(|id| !rt.is_offline(*id) && !rt.is_opening(*id)).map(|id| pieces::footprint(project, rt, &Piece::whole(id)).1);
        self.timeline.file_drag = self.files.hover(&ctx, open).map(|d| file_drop::FileDrag { pos: scripted.or(d.pos), ..d });
        let dropped: Vec<PathBuf> = ctx.input(|i| i.raw.dropped_files.iter().map(|f| f.path().to_path_buf()).filter(|p| !p.as_os_str().is_empty()).collect());
        if !dropped.is_empty() {
            let at = scripted.or_else(|| file_drop::pointer(&ctx));
            // On a place of the montage: in its line, or on its clip.
            let frame = crate::windows::frame(&ctx);
            let seen = dropped.iter().any(|p| !is_audio_file(p));
            let keys = ctx.input(|i| i.modifiers);
            let place = at.filter(|_| seen).and_then(|p| self.st.templates.spots.place_at(frame, p)).map(To::Place);
            let place = place.or_else(|| Some(self.timeline.onto(&self.st, at?, keys, seen)?.into()));
            let folder = at.filter(|_| place.is_none()).and_then(|p| self.st.media.places.under(&self.st.doc.project, frame, p));
            let spot = at.filter(|_| place.is_none() && folder.is_none()).and_then(|p| self.timeline.drop_spot(&self.st, p, self.st.snapping != ctx.input(|i| i.modifiers.shift), !seen));
            self.import_for(dropped, &ctx, spot, place, folder);
        }
        if let Some(paths) = self.st.import.take() {
            self.import_files(paths, &ctx, None);
        }
        if let Some((paths, to)) = self.st.placing.take() {
            self.import_for(paths, &ctx, None, Some(to), None);
        }
        if let Some((name, montage)) = self.st.templates.ready.take() {
            self.use_template(name, montage, &ctx);
        }
        self.receive_edit(false, &ctx);
        self.edit_sent(false);
        if let Some(choice) = self.keys.listen(&ctx, &self.updater.prefs().keys.clone().unwrap_or_default()) {
            self.updater.set_keys(choice);
        }
        let asking = self.keys.asks() || self.exchange.asking() || self.send.asking() || self.gather.asking() || self.st.plugins.asking() || self.pending.is_some() || self.leaving.is_some() || self.match_offer.is_some() || self.sequences.is_some() || self.autosaves.asking() || self.versions.is_open();
        self.full_screen_asks(&ctx);
        if asking {
            // What it asks is under the picture.
            self.full.leave();
        }
        if self.full.is_here() && !ctx.egui_wants_keyboard_input() && ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Escape)) {
            self.full.leave();
        }
        if !asking {
            crate::highlights_ui::keys(&ctx, &mut self.st);
            if self.viewer.keys(&ctx, &mut self.st) {
                // Its J, K and L are not the project's.
                self.slow_shuttle = false;
            }
            self.shortcuts(&ctx);
        }

        // Playback: the position comes from the audio clock.
        if self.recorder.is_on() {
            let (project, revision) = (self.project_arc(), self.st.doc.revision());
            self.recorder.tick(&mut self.st, &mut self.playback, self.loop_playback, project, revision);
            self.preview_until = None;
            self.timeline.follow(self.st.cursor, false);
        } else if self.playback.is_playing() {
            if self.st.cursor_moved {
                // The user clicked elsewhere during playback: restart from there, same speed.
                self.start_play(self.st.cursor, self.playback.speed());
            }
            let t = self.playback.position();
            let speed = self.playback.speed();
            // When looping, a render region repeats; a region that has just been drawn plays
            // to its end; otherwise the whole project.
            let region = self.st.region.filter(|_| (self.loop_playback && self.loop_region) || self.st.region_play);
            let (loop_start, end) = region.unwrap_or((Time::ZERO, self.st.doc.project.duration()));
            if speed < 0.0 && t <= loop_start {
                // Reverse: at the start (of the region), stop, or loop around from the end.
                if self.loop_playback {
                    self.start_play(end, speed);
                } else {
                    self.playback.stop();
                    self.st.cursor = loop_start;
                }
            } else if speed > 0.0 && t >= end {
                if self.loop_playback {
                    self.start_play(loop_start, speed);
                } else if region.is_some() {
                    // End of the region: back to its start, ready to be replayed.
                    self.playback.stop();
                    self.st.cursor = loop_start;
                } else {
                    self.playback.stop();
                    self.st.cursor = end;
                }
            } else {
                self.st.cursor = t;
            }
            self.timeline.follow(self.st.cursor, speed < 0.0);
            ctx.request_repaint();
        }
        self.st.cursor_moved = false;
        self.st.settle_clip_region();

        // ---- Panels ----------------------------------------------------------------------------
        // Panels are plain blocks on a darker background, with the same gap between all of them.
        let strip = |y: i8| egui::Frame::new().fill(theme::BG).inner_margin(egui::Margin::symmetric(6, y));
        egui::Panel::top("menus").frame(strip(3)).show_separator_line(false).show(ui, |ui| {
            self.menu_bar(ui);
        });
        egui::Panel::bottom("etat").frame(strip(1)).show_separator_line(false).show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    self.export.progress(ui);
                    self.gather.progress(ui);
                    self.send.progress(ui);
                    self.captions.progress(ui, &self.st);
                    self.vertical.progress(ui);
                    crate::text_ui::progress(ui, &mut self.st);
                    crate::highlights_ui::progress(ui, &mut self.st);
                    crate::align_ui::progress(ui, &mut self.st);
                    crate::separate_ui::progress(ui, &mut self.st);
                    crate::duck_ui::progress(ui, &self.st);
                    crate::loud_ui::progress(ui, &self.st);
                    let n = self.st.doc.history.len();
                    ui.label(theme::note(trn!("{n} history step", "{n} history steps", n)));
                    ui.separator();
                    // The active edit tool, always in view.
                    let (tool, mode) = (self.st.tool, self.st.mode);
                    ui.label(theme::note(tr!("Tool: {tool}", tool = tools::active_name(tool, mode))).color(if tool == Tool::Normal && mode == Mode::Normal { theme::DIM } else { theme::MARK }))
                        .on_hover_text(tools::active_help(tool, mode));
                    // What was just done, in the room that is left.
                    ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| theme::line(ui, theme::note(&self.st.status)));
                });
            });
        });
        egui::Panel::bottom("timeline").frame(egui::Frame::new().fill(theme::BG).inner_margin(egui::Margin { left: 4, right: 4, top: 4, bottom: 0 })).show_separator_line(false).resizable(true).default_size(330.0).min_size(160.0).show(ui, |ui| {
            if std::mem::take(&mut self.st.show_all) || self.fit {
                self.timeline.zoom_to_fit(&self.st.doc.project);
                self.fit = false;
            }
            self.st.ram = self.preview.ram_band();
            self.st.clips_copied = self.clipboard.is_some() && !self.st.transitions.paste && !self.st.keys_clip.paste;
            crate::timelines_ui::strip(ui, &mut self.st);
            crate::search_ui::bar(ui, &mut self.st);
            self.recorder.bar(ui, &mut self.st, &mut self.playback);
            self.st.live = self.recorder.live();
            if self.st.turned {
                self.timeline.turn(&self.st.doc.project);
            }
            self.timeline.show(ui, &mut self.st);
        });
        if std::mem::take(&mut self.st.turned) {
            self.recorder.stop(&mut self.st, &mut self.playback);
            self.playback.stop();
            self.ram_play = None;
            ctx.request_repaint();
        }
        self.st.playing = self.playback.is_playing();
        crate::hand::playing(&ctx, self.st.playing);
        let awake = self.st.playing || self.viewer.is_playing() || self.recorder.is_on();
        if awake != self.awake && !crate::robot::unseen() {
            self.awake = awake;
            crate::windows::stay_awake(awake);
        }
        // The timeline takes over from the source viewer: a click there, playback, an eyedropper.
        let clicked = ctx.input(|i| i.pointer.primary_pressed().then(|| i.pointer.interact_pos()).flatten()).is_some_and(|p| self.timeline.on_lanes(p) && ctx.layer_id_at(p).is_none_or(|l| l.order == egui::Order::Background));
        if self.st.source.shown && (clicked || self.st.playing || self.st.play || self.st.pick.is_some()) {
            self.st.source.shown = false;
        }
        let busy = self.st.playing || self.st.play || self.st.audition.is_some();
        self.viewer.tick(&ctx, &mut self.st, busy);
        // VU meters: peaks of the sound played since the previous frame. And how loud it is since playback started.
        let levels = self.playback.take_levels();
        self.st.loudness.live = levels.loud.or(self.st.loudness.live);
        if self.mixer.update(&levels) {
            ctx.request_repaint_after(Duration::from_millis(16));
        }
        {
            let mut panels = Panels { st: &mut self.st, pancrop: &mut self.pancrop, mixer: &mut self.mixer, color: &mut self.color, scopes: &mut self.scopes, gallery: &mut self.gallery, preview: &mut self.preview };
            let mut show = |ui: &mut egui::Ui, tab: Tab| panels.show(ui, tab);
            self.dock.side_panels(ui, &mut show);
        }
        self.wide = None;
        let center = egui::CentralPanel::default().frame(egui::Frame::new().fill(theme::PANEL)).show(ui, |ui| {
            let area = ui.available_rect_before_wrap();
            self.preview_panel(ui);
            self.recorder.overlay(ui, area.with_max_y(area.bottom() - 36.0), &self.playback);
        }).response.rect;
        // On a whole screen, the picture at rest gets the pixels that screen has.
        if !self.playback.is_playing() && self.sides.is_empty() && let Some(wide) = self.full.wide() {
            self.wide = Some(self.wide.map_or(wide, |w| w.max(wide)));
        }
        self.dock.center_targets(center);
        {
            let mut panels = Panels { st: &mut self.st, pancrop: &mut self.pancrop, mixer: &mut self.mixer, color: &mut self.color, scopes: &mut self.scopes, gallery: &mut self.gallery, preview: &mut self.preview };
            let mut show = |ui: &mut egui::Ui, tab: Tab| panels.show(ui, tab);
            self.dock.show_windows(&ctx, crate::windows::Handle::of(frame), asking, &mut show);
        }
        // Even with none: the editor takes the keyboard back from the last one.
        let seen = if self.full.is_on() { self.seen(&ctx) } else { Seen::nothing() };
        self.full.show(&ctx, crate::windows::Handle::of(frame), asking, &seen);
        for cmd in std::mem::take(&mut self.dock.asked) {
            self.run_cmd(cmd, &ctx);
        }
        let files = std::mem::take(&mut self.dock.files);
        if !files.is_empty() {
            self.import_files(files, &ctx, None);
        }
        self.listen(&ctx);
        // Playback asked by a panel (preview of a transition).
        if let Some(cmd) = self.st.asked.take() {
            self.run_cmd(cmd, &ctx);
        }
        if std::mem::take(&mut self.st.play) && !self.end_recording() {
            self.playback.stop();
            self.start_play(self.st.cursor, 1.0);
        }
        // Panels requested during the frame (clip icons, Ctrl+K…), drop of a dragged tab.
        for (tab, toggle) in std::mem::take(&mut self.st.tab_requests) {
            if toggle {
                self.dock.toggle_tab(tab);
            } else {
                self.dock.show_tab(tab);
            }
            ctx.request_repaint();
        }
        self.dock.finish(&ctx);

        // End of gesture: record the live change in the history.
        let held = crate::windows::any_down(&ctx);
        let idle = !held && !ctx.egui_wants_keyboard_input() && !self.dock.typing;
        if idle {
            if let Some(label) = self.st.live_label.take() {
                self.st.doc.checkpoint(label);
            }
            self.remember_region();
        }
        self.cursor_preview();
        self.clean_selection();
        self.dock.save_if_changed(&ctx, idle);

        self.st.speech.poll(&mut self.st.doc, &ctx);
        self.st.ai.poll(&ctx, self.playback.is_playing());
        crate::plugins_ui::poll(&mut self.st, &ctx);
        for cmd in crate::plugin_windows::take(&mut self.st, &ctx) {
            self.run_cmd(cmd, &ctx);
        }
        crate::plugin_windows::follow(&mut self.st, crate::windows::Handle::of(frame));
        crate::text_ui::poll(&mut self.st);
        if let Some(track) = self.captions.poll(&mut self.st) {
            self.timeline.reveal_track(&self.st.doc.project, Kind::Video, track);
        }
        if let Some(track) = self.recorder.poll(&mut self.st, &ctx) {
            self.timeline.reveal_track(&self.st.doc.project, Kind::Audio, track);
        }
        self.updater.set_voice(&self.recorder.settings);
        if let Some(action) = self.after_voice.take_if(|_| !self.recorder.is_busy()) {
            self.request(action, &ctx);
        }
        // Content modified → runtime, preview and audio up to date (motion tracking reads the
        // runtime's media, and its tracked frames enter the project).
        self.st.sync_runtime();
        self.st.receive_media(false);
        crate::stabilize_ui::poll(&mut self.st, &ctx);
        crate::crosses::poll(&mut self.st, &ctx);
        crate::in_scene::poll(&mut self.st, &ctx);
        crate::cutouts::poll(&mut self.st, &ctx);
        crate::rhythm::poll(&mut self.st, &ctx);
        self.updater.set_points_follow(self.st.points_follow);
        self.updater.set_wheel_frame(self.pancrop.wheel_frame);
        crate::sound_library::poll(&mut self.st, &ctx);
        media_ui::poll(&mut self.st, &ctx);
        crate::highlights_ui::poll(&mut self.st, &ctx);
        crate::align_ui::poll(&mut self.st, &ctx);
        crate::separate_ui::poll(&mut self.st, &ctx);
        crate::duck_ui::poll(&mut self.st, &ctx);
        crate::templates_ui::poll(&mut self.st, &ctx);
        self.poll_imports(false, idle);
        let (wanted, gb) = (self.updater.prefs().proxies, self.updater.prefs().proxy_gb);
        self.st.proxies.give_way(self.playback.is_playing());
        self.st.proxies.tick(&ctx, &self.st.doc.project, &self.st.rt, wanted, gb);
        let revision = self.st.content();
        let project = self.project_arc();
        crate::loud_ui::poll(&mut self.st, &ctx, &project);
        let rt = self.st.rt.clone();
        for r in std::mem::take(&mut self.st.gallery_requests) {
            self.gallery.request(r, &mut self.st, project.clone(), rt.clone(), &ctx);
        }
        self.gallery.poll(&mut self.st, &ctx);
        self.photos_done(false, &ctx);
        self.updater.set_picture(self.photos.options, self.full.last);
        if self.st.compare.is_none() {
            self.st.compare_ref = None;
        }
        self.export.show(&ctx, &mut self.st, || (project.clone(), rt.clone()));
        self.captions.show(&ctx, &mut self.st);
        crate::attributes_ui::show(&mut self.st, &ctx);
        crate::media_places::window(&mut self.st, &ctx);
        crate::labels_ui::window(&mut self.st, &ctx);
        self.vertical.poll(&mut self.st, &ctx);
        self.vertical.show(&ctx, &mut self.st, &self.gpu);
        if self.playback.is_playing() && !self.recorder.is_on() {
            self.playback.update(project.clone(), rt.clone());
        }
        // An object whose parts are clicked: its whole picture, where its outline is drawn.
        let adjusted = self.st.cutouts.adjusted().filter(|_| !self.playback.is_playing());
        let mask_view = crate::layers_ui::mask_view(&self.st, self.dock.is_visible(Tab::Color)).filter(|_| adjusted.is_none());
        // Comparison with a gallery frame: the render is whole, the frame is placed on top of it.
        let compare = self.st.compare.filter(|_| self.st.compare_ref.is_none());
        let quality = Quality { compare, mask_view, ..self.quality.quality() };
        // A tile of the Video FX library hovered a moment: the preview shows its effects. During
        // an effect's eyedropper, it shows the picture entering that effect (the green screen
        // before the key).
        let entering = match self.st.pick {
            Some(Pick::FxColor { target, index, .. }) => Some((target, index)),
            _ => None,
        };
        // A blend mode hovered in a menu: the preview shows it.
        let blend = crate::compositing_ui::hovered(&self.st, crate::windows::frame(&ctx));
        let audition = crate::fx_library::audition(&self.st, crate::windows::frame(&ctx));
        // A flare of the Open Flare panel, likewise.
        let flare = crate::flare_ui::tried(&self.st, crate::windows::frame(&ctx));
        // An animation auditioned: the preview plays it again and again.
        let looped = match (&entering, &blend, &audition) {
            (None, None, Some((_, target, pick))) if !self.playback.is_playing() => crate::fx_library::audition_time(&self.st, target, pick, ctx.input(|i| i.time)),
            _ => None,
        };
        // The edge of a clip being trimmed, instead of the frame under the playhead.
        let sides = if self.playback.is_playing() || entering.is_some() || blend.is_some() || audition.is_some() || flare.is_some() { Vec::new() } else { edge_view::held(&self.st) };
        self.preview.chase(!sides.is_empty());
        let mut aside = self.st.crosses.set_aside();
        aside.extend(self.st.scene.set_aside());
        let tried = self.st.pick.is_some() || self.st.masks.drawing.is_some() || self.st.crosses.is_waiting() || self.st.scene.is_waiting() || self.st.cutouts.is_waiting() || blend.is_some() || audition.is_some() || flare.is_some();
        match (entering, blend, audition) {
            _ if !sides.is_empty() => {
                let quality = Quality { compare: None, mask_view: None, ..quality };
                let (p, gpu) = (&self.st.doc.project, &self.gpu);
                for (i, side) in sides.iter().take(2).enumerate() {
                    let preview = if i == 0 { &mut self.preview } else { self.second.get_or_insert_with(|| Preview::new(&ctx, gpu.clone())) };
                    preview.chase(true);
                    let key = side.key(p);
                    preview.set_content(revision ^ key, quality, key == 0, || (if key == 0 { project.clone() } else { Arc::new(side.project(p, &rt)) }, rt.clone()));
                    if i > 0 {
                        preview.request(&ctx, &[side.frame], crate::preview::Use::Still);
                    }
                }
            }
            (None, Some((key, target, mode)), _) => {
                let base = &self.st.doc.project;
                self.preview.set_content(revision ^ key, quality, false, || {
                    let mut p = base.clone();
                    crate::compositing_ui::set_mode(&mut p, target, mode);
                    (Arc::new(p), rt)
                });
            }
            (Some((target, index)), _, _) => {
                use std::hash::{Hash, Hasher};
                let mut h = std::collections::hash_map::DefaultHasher::new();
                (target, index, "entering").hash(&mut h);
                let base = &self.st.doc.project;
                self.preview.set_content(revision ^ (h.finish() | 1 << 63), quality, false, || {
                    let mut p = base.clone();
                    crate::fx_library::bypassed_from(&mut p, target, index);
                    (Arc::new(p), rt)
                });
            }
            (None, None, Some((key, target, pick))) => {
                let base = &self.st.doc.project;
                self.preview.set_content(revision ^ key, quality, false, || {
                    let mut p = base.clone();
                    crate::fx_library::add_to(&mut p, &target, &pick.chain);
                    (Arc::new(p), rt)
                });
            }
            (None, None, None) => match flare {
                Some((key, tried)) => {
                    let base = &self.st.doc.project;
                    self.preview.set_content(revision ^ key, quality, false, || {
                        let mut p = base.clone();
                        tried.put(&mut p);
                        (Arc::new(p), rt)
                    });
                }
                None => match adjusted {
                    Some(object) => {
                        let base = &self.st.doc.project;
                        self.preview.set_content(revision ^ (object.cutout.0 << 8 | 1 << 62), quality, false, || {
                            let mut p = base.clone();
                            let laid = crate::cutouts::laid_there(&p, object);
                            p.video_tracks.iter_mut().flat_map(|t| &mut t.events).filter(|e| laid.contains(&e.id)).for_each(|e| e.off = true);
                            p.media.iter_mut().filter(|m| m.id == object.media).for_each(|m| m.cutouts.retain(|c| c.id != object.cutout));
                            (Arc::new(p), rt)
                        });
                    }
                    // What is about to be laid on a surface, or placed in the scene, would hide it.
                    None if !aside.is_empty() => {
                        let base = &self.st.doc.project;
                        let key = aside.iter().fold(1 << 61, |k, id| (k ^ id.0).rotate_left(7));
                        self.preview.set_content(revision ^ key, quality, false, || {
                            let mut p = base.clone();
                            p.video_tracks.iter_mut().flat_map(|t| &mut t.events).filter(|e| aside.contains(&e.id)).for_each(|e| e.off = true);
                            (Arc::new(p), rt)
                        });
                    }
                    None => self.preview.set_content(revision, quality, true, || (project, rt)),
                },
            },
        }
        if let Some(second) = self.second.as_mut().filter(|_| sides.len() < 2) {
            second.clear();
        }
        let rate = self.st.doc.project.settings.frame_rate;
        if looped.is_some() {
            ctx.request_repaint();
        }
        let current = sides.first().map_or_else(|| rate.frame_at(snap_to_frame(looped.unwrap_or(self.st.cursor), rate)), |s| s.frame);
        self.sides = sides;
        let frames: Vec<i64> = if self.playback.is_playing() {
            // The screen shows no more than ~120 frames per second: at 1000 fps, only one frame out
            // of 9 is computed, on a fixed grid so the cache serves from one frame to the next. In
            // fast shuttle, even more frames are skipped; in reverse, the earlier ones are
            // prepared.
            let speed = self.playback.speed();
            let step = preview_step(rate, speed);
            let base = current.div_euclid(step) * step;
            let dir = if speed < 0.0 { -1 } else { 1 };
            (0..24).map(|k| base + dir * k * step).filter(|f| *f >= 0).collect()
        } else {
            vec![current]
        };
        let used = if self.playback.is_playing() { preview_use(rate, self.playback.speed()) } else { crate::preview::Use::Still };
        // The cameras, unless the preview shows something else for a moment.
        let frames = if self.st.cameras.on && self.sides.is_empty() && !tried && looped.is_none() && !self.st.source.shown {
            let scale = if self.quality == QualityMode::Draft { 0.5 } else { 1.0 };
            let left = self.wall.follow(&ctx, &self.gpu, &self.st, &frames, used, scale);
            // Alone on another screen, the picture is that of the project.
            if self.full.is_on() { frames } else { left }
        } else {
            self.wall.rest();
            frames
        };
        self.preview.set_scopes(if self.dock.is_visible(Tab::Scopes) { self.scopes.mode.wanted() } else { 0 });
        self.preview.request(&ctx, &frames, used);
        self.finer.follow(&ctx, &self.gpu, &self.preview, current, self.wide);
        self.ram_preview_poll();

        // Region and cursor leave with the project; a changed region marks it "modified".
        self.st.doc.view = self.view();
        // Only when it changes: any command to a window draws it once more, and the interface would never
        // be at rest.
        let title = format!("{} — Rustyveg", self.st.doc.title());
        if title != self.title {
            ctx.send_viewport_cmd(egui::ViewportCommand::Title(title.clone()));
            self.title = title;
        }
        let (project, eye, minutes) = (self.project_arc(), self.eye(), self.updater.prefs().copy_minutes);
        if let Some(e) = self.autosaves.tick(&ctx, &self.st.doc, || project, || Some(eye), held, minutes) {
            self.st.status = tr!("Autosave failed: {error}", error = e);
        }

        self.keys_windows(&ctx);
        self.goto_window(&ctx);
        self.close_dialog(&ctx);
        self.leaving_dialog(&ctx);
        self.match_dialog(&ctx);
        self.sequences_dialog(&ctx);
        if self.pending.is_none() {
            self.exchange.windows(&ctx);
            self.send.windows(&ctx);
            // One window at a time.
            if !(self.keys.asks() || self.exchange.asking() || self.send.asking() || self.gather.asking() || self.autosaves.asking() || self.versions.is_open() || self.match_offer.is_some() || self.sequences.is_some() || self.leaving.is_some()) {
                crate::plugins_ui::window(&mut self.st, &ctx);
            }
            if let Some(copy) = self.gather.windows(&ctx, &self.st) {
                self.request(Pending::Open(Some(copy)), &ctx);
            }
        }
        self.autosave_windows(&ctx);
        if let Some(update::Action::Install(setup)) = self.updater.show(&ctx) {
            self.request(Pending::Update(setup), &ctx);
        }
        self.capture_step(&ctx, current);
        crate::robot::keep_in(&ctx);
    }
}

impl Drop for App {
    /// The editor closes, or a panic is unwinding: what was not saved stays for the next start.
    fn drop(&mut self) {
        let unsaved = self.st.doc.is_dirty() && !self.allow_close;
        self.dock.save();
        // What is under way may take a moment to stop. Not in a panic: Windows would call back into what it broke.
        if !std::thread::panicking() {
            crate::crash::leaving();
            crate::windows::leave();
        }
        // Those of the plug-ins too.
        drop(std::mem::take(&mut self.st.windows));
        let (autosaves, doc) = (&mut self.autosaves, &self.st.doc);
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| autosaves.end(doc, unsaved)));
        self.gather.stop();
        self.send.stop();
        self.st.separating.leave();
    }
}

/// An amount of memory, in gigabytes.
fn gigabytes(bytes: usize) -> String {
    i18n::decimal(bytes as f64 / (1u64 << 30) as f64, 1)
}

/// What the RAM preview holds, and what becomes of it.
pub fn about_ram(r: &crate::preview::RamStatus) -> String {
    let held = trn!("RAM preview: {ready} of {total} frame in memory, {mb} MB", "RAM preview: {ready} of {total} frames in memory, {mb} MB", r.total, ready = r.ready, total = r.total, mb = r.bytes >> 20);
    let held = match r.cut {
        Some(Cut::Most) => format!("{held}\n{}", tr!("Shortened: it has all the memory you allow (View > RAM preview memory).")),
        Some(Cut::Free) => format!("{held}\n{}", tr!("Shortened, to leave memory to the other programs. {key} computes the rest once some is free.", key = keys::said(Cmd::RamPreview))),
        Some(Cut::Stopped) | None => held,
    };
    format!("{held}\n{}", tr!("It stays until you remove it ({key}) or make another one. What an edit changes is computed again by itself.", key = keys::key_of(Cmd::ClearRamPreview)))
}

/// What the dockable panels need.
struct Panels<'a> {
    st: &'a mut State,
    pancrop: &'a mut PanCropEditor,
    mixer: &'a mut Mixer,
    color: &'a mut ColorPanel,
    scopes: &'a mut Scopes,
    gallery: &'a mut Gallery,
    preview: &'a mut Preview,
}

impl Panels<'_> {
    /// Content of a dockable panel.
    fn show(&mut self, ui: &mut egui::Ui, tab: Tab) {
        let st = &mut *self.st;
        match tab {
            Tab::Media | Tab::Effects | Tab::Transitions | Tab::AudioFx | Tab::Sounds => panels::show(ui, st, tab),
            Tab::Properties => inspector::show(ui, st),
            Tab::Mixer => self.mixer.show(ui, st),
            Tab::PanCrop => self.pancrop.panel(ui, st),
            Tab::Fx => inspector::fx_panel(ui, st),
            Tab::Project => inspector::project_panel(ui, st),
            Tab::Color => self.color.show(ui, st),
            Tab::Scopes => self.scopes.show(ui, st, self.preview.measured()),
            Tab::Gallery => self.gallery.show(ui, st),
            Tab::Text => crate::text_ui::show(ui, st),
            Tab::Highlights => crate::highlights_ui::show(ui, st),
            Tab::Templates => crate::templates_ui::show(ui, st),
            Tab::Flare => crate::flare_ui::show(ui, st),
            Tab::Markers => crate::markers_ui::show(ui, st),
            Tab::Curves => crate::curves_ui::show(ui, st),
        }
    }
}

/// Message when opening a project (with the recovered history, if there is one).
/// The side of a project made for a picture of this side: even, and within what a project can be.
fn project_side(side: u32) -> u32 {
    side.next_multiple_of(2).clamp(*inspector::FRAME_SIDES.start(), *inspector::FRAME_SIDES.end())
}

fn opened_status(path: &std::path::Path, d: &Document) -> String {
    match d.damage {
        Some(Damage::Repaired(n)) => return trn!("Opened: {path}  ·  its file is damaged: {n} thing put right, check the project before saving it", "Opened: {path}  ·  its file is damaged: {n} things put right, check the project before saving it", n, path = path.display()),
        Some(Damage::Former) => return tr!("{path} is damaged: opened as it was at the save before  ·  earlier versions: File > Earlier versions", path = path.display()),
        None => {}
    }
    match d.history.len() {
        0 => tr!("Opened: {path}", path = path.display()),
        n => trn!("Opened: {path}  ·  history restored: {n} step, Ctrl+Z to go back", "Opened: {path}  ·  history restored: {n} steps, Ctrl+Z to go back", n, path = path.display()),
    }
}

fn demo_doc() -> Document {
    Document::new(rveg_engine::demo::build())
}

/// The mouse, in the help (F1), one line after the other.
fn mouse_help() -> Vec<String> {
    let keys = [
        ("in", Cmd::RegionIn),
        ("out", Cmd::RegionOut),
        ("keep", Cmd::SourceKeep),
        ("place", Cmd::SourcePlace),
        ("insert", Cmd::SourceInsert),
        ("end", Cmd::SourceEnd),
        ("ram", Cmd::RamPreview),
        ("unram", Cmd::ClearRamPreview),
        ("volume", Cmd::VolumeEnvelope),
        ("balance", Cmd::BalanceEnvelope),
        ("showbuses", Cmd::ToggleBuses),
        ("folder", Cmd::FolderTracks),
        ("take", Cmd::NextTake),
        ("find", Cmd::Find),
        ("templates", Cmd::ShowTemplates),
    ]
    .map(|(name, cmd)| (name, keys::said(cmd)));
    let named: Vec<(&str, &dyn std::fmt::Display)> = keys.iter().map(|(name, key)| (*name, key as &dyn std::fmt::Display)).collect();
    let line = |(k, line): (usize, &&str)| format!("{}{}", if k > 0 { "  " } else { "" }, i18n::format(i18n::tr(line), &named));
    MOUSE_HELP.iter().flat_map(|item| item.iter().enumerate().map(line)).collect()
}

/// The mouse, in the help (F1); the keyboard shortcuts come from `keys::bindings`.
const MOUSE_HELP: &[&[&str]] = &[
    &[n_("Cursor: click in the ruler or the timeline; drag the playhead (over the edge or the fade of a clip, the clip comes first)")],
    &[n_("Selection: click; Ctrl + click = add / remove; Shift + click = range (the tracks and times in between)")],
    &[n_("Move: drag the event (Shift: without snapping), also to another track")],
    &[n_("Trim: drag an edge (in an overlap, the end of the covered clip comes to the front)   ·   Playback rate (slow/fast motion): Ctrl + drag the right edge")],
    &[n_("Fades: pull the top corner of an event, then drag the yellow bar; right-click it: its curve")],
    &[
        n_("Media: move the mouse over a thumbnail to skim through it; click it to open it in the source viewer; Ctrl or Shift + click: several"),
        n_("source viewer: {in} and {out} choose what is taken, {keep} keeps that part aside, {place} places it at the cursor ({insert} inserts it, {end} adds it at the end), Shift+Space plays it, Esc goes back to the project"),
    ],
    &[
        n_("Transition: overlap two events (crossfade); another effect: drag it from the panel onto them"),
        n_("its handle, at the bottom of the overlap: drag = move it, its ends = longer or shorter, Delete = a cut again, Ctrl+C / Ctrl+V = the same on other cuts"),
    ],
    &[
        n_("Fade or transition curve: right-click inside it (linear, fast, slow, smooth, sharp)"),
        n_("by default, like Vegas: smooth for video; audio: fast for fade-in, slow for fade-out, fast crossfade"),
        n_("(constant power between two different sounds; smooth keeps the level across a cut in the same sound)"),
    ],
    &[n_("Drag toward an edge of the timeline: it scrolls (faster the further you go)")],
    &[
        n_("Media: drag them from the “Project media” panel or from Windows File Explorer onto the timeline;"),
        n_("their ghost shows the space they will take (video, audio, length), on the target track or on new tracks;"),
        n_("the first media file of a new project offers to match the project to it (size, frame rate)"),
    ],
    &[n_("RAM preview ({ram}): the region (otherwise 10 s from the cursor) is computed in memory, then played smoothly. It stays, in green above the ruler, until you remove it ({unram})")],
    &[
        n_("Render region: drag in the empty part of the tracks, the top strip, or Ctrl + Shift + drag over an event;"),
        n_("double-click a clip: region over the whole clip;"),
        n_("blue dots = adjust; double-click in the top strip = remove;"),
        n_("once drawn, the playhead is at its start and Space plays it to its end (“▶”); click elsewhere: normal playback"),
    ],
    &[
        n_("Velocity: right-click the event → envelope; on its line, double-click: point; right-click: curve between two points;"),
        n_("on a point, hover: its speed; double-click: back to 100%; right-click: type the speed (Enter), preset speeds, delete, curve"),
    ],
    &[
        n_("Volume of a sound: drag up or down the line over it; double-click the line: point"),
        n_("between two points, only that part of the line moves (Ctrl: all of it); Shift: finer"),
    ],
    &[
        n_("Drag a clip past the last track: a new track; a video above the first one: the same"),
        n_("from a track to another, a clip holds on to the moment it was at: move further aside, or Shift, to let go"),
    ],
    &[
        n_("Preview and Pan/Crop panel: mouse wheel: zooms the view   ·   middle button held: moves it;"),
        n_("Pan/Crop panel: Ctrl + wheel: size of the frame"),
    ],
    &[n_("Keyframes of Pan/Crop and effects: select them, Ctrl+C, then Ctrl+V on another clip")],
    &[
        n_("Track envelopes ({volume}, {balance} or right-click the header): drag the line = raise / lower; double-click = point;"),
        n_("drag a point; right-click = curve, delete, hide"),
    ],
    &[n_("A clip's Pan/Crop, effects and color grading: its icons at the top right (“Pan/Crop”, “Effects”, “Color” panels)")],
    &[
        n_("Color: the clip under the cursor (or selected), its track or the output; wheels (Ctrl: fine adjustment), curves, LUT,"),
        n_("secondary layers and windows (placed in the preview), windows that follow an object; before / after"),
    ],
    &[n_("Gallery: “Import image…” for a reference; double-click = compare it in the preview; Match")],
    &[n_("Tracks: M = mute, S = solo, FX = track effects; height: drag the bottom edge of the header (double-click: normal)")],
    &[
        n_("Track headers: Ctrl or Shift + click = several tracks; drag = another place, or into a folder; double-click = name;"),
        n_("{folder} = the chosen tracks in a folder; its arrow opens and closes it, its M and S are for all its tracks"),
    ],
    &[
        n_("Takes: Ctrl + drop a media on a clip adds a version to it; {take} = the next one; the mark 1/2 on the clip lists them;"),
        n_("several clips selected, right-click: “Stack as takes”"),
    ],
    &[n_("{find}: finds a clip, a title, an effect, a marker or words that are said; Enter: the next one")],
    &[
        n_("Templates ({templates}): a montage whose clips are replaced; its cuts, speed, effects and music stay. Drop a clip on an empty place"),
        n_("of the timeline to fill it, or with Alt on any clip to replace it; right-click a clip: “Replace the clip…”"),
    ],
    &[
        n_("Panels: drag a tab by its title to put it elsewhere, or out of the window, onto another screen; “Window” menu to reopen them"),
        n_("the arrow at the end of the tabs does the same for the one in front, and puts it back"),
    ],
    &[n_("Mixer: faders in dB (double-click: 0 dB; Ctrl: fine adjustment), meters, clipping indicator (click: reset)")],
    &[n_("Render engine (below the preview, next to the quality): GPU = graphics card, CPU = processor; same image, choice remembered")],
    &[
        n_("Mouse wheel: zoom   ·   Ctrl, or over the track headers: up and down   ·   Shift: sideways   ·   middle button held: moves the view;"),
        n_("Ctrl + Shift: cursor (or edge in keyboard trimming), with Alt as well: frame by frame   ·   scroll bar: double-click = whole project"),
    ],
    &[n_("Esc during a drag: cancels the gesture")],
    &[n_("Undo: 300 steps, kept with the project when saving")],
];

impl App {
    /// What the robot of the bench cannot do with a mouse.
    fn grant(&mut self, wish: Wish, ctx: &egui::Context) {
        match wish {
            Wish::Demo => self.run(Pending::Demo, ctx),
            Wish::Empty => self.run(Pending::New { properties: false }, ctx),
            Wish::Open(path) => self.run(Pending::Open(Some(path)), ctx),
            Wish::StopExports { all } => {
                self.export.queue.stop();
                if all {
                    self.send.give_up();
                }
            }
            Wish::Gather => self.gather_project(ctx),
            Wish::Versions { keep } => self.versions.automate(&mut self.st, &mut self.autosaves, if keep { "open,keep" } else { "open" }),
            Wish::Labels(n) => crate::media_places::anything(&mut self.st, n),
            Wish::Scene(n) => crate::in_scene::anything(&mut self.st, n, ctx),
            Wish::Plugin(n) => {
                let all = rveg_plugins::all();
                if let Some(f) = n.checked_rem(all.len()).map(|i| all[i]) {
                    crate::audio_library::apply_key(&mut self.st, f.info.id);
                    self.st.show_tab(Tab::Fx);
                }
            }
            Wish::Send(program) => {
                self.send_edit();
                self.send.choose_for(program.key(), None);
            }
            Wish::Picture(path) => ctx.send_viewport_cmd(egui::ViewportCommand::Screenshot(egui::ScreenshotCallback::new(move |img| save_png(&path, &img)))),
            Wish::Close => {
                self.export.queue.stop();
                self.allow_close = true;
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }
        }
    }

    /// Check mode: waits for the preview to be ready, saves a screenshot, then quits.
    fn capture_step(&mut self, ctx: &egui::Context, frame: i64) {
        let Some(c) = &mut self.capture else { return };
        c.frames += 1;
        ctx.request_repaint();
        if self.robot.is_some() {
            return;
        }
        if let Some((window, path)) = c.shot.take() {
            ctx.send_viewport_cmd_to(window, egui::ViewportCommand::Screenshot(egui::ScreenshotCallback::new(move |img| save_png(&path, &img))));
        }
        if let Some(f) = &mut c.film {
            f.take(ctx, self.preview.is_ready(frame));
        }
        if !c.script.is_empty() {
            return;
        }
        // Files or shots on their way.
        if !self.imports.is_empty() || self.exchange.is_reading() || self.send.is_running() || self.gather.busy() || self.recorder.is_busy() || self.st.opening_progress().is_some() || self.st.media.busy() || self.st.proxies.busy() || crate::waves::are_waited_for() {
            c.frames = 0;
        }
        // A tracking in progress: wait for its end, then for the preview of its last frame.
        if self.photos.is_busy() || self.st.crosses.busy() || self.st.scene.busy() || self.st.cutouts.busy() || self.st.speech.busy() || self.st.ai.busy() || self.st.plugins.busy() || self.st.highlights.busy() || self.st.aligning.busy() || self.st.separating.busy() || crate::templates_ui::busy(&self.st) {
            c.frames = 0;
            return;
        }
        if c.requested || c.frames < c.min_frames || (!self.preview.is_ready(frame) && c.frames < 600) || self.export.is_running() {
            return;
        }
        // The picture alone is drawn after the preview, then once more with all its pixels.
        if self.full.is_on() && c.ready.get_or_insert_with(Instant::now).elapsed().as_millis() < 700 {
            return;
        }
        // The other windows first: NAME-1.png and the like.
        if !std::mem::replace(&mut c.others, true) {
            let stem = c.path.file_stem().unwrap_or_default().to_string_lossy().into_owned();
            for (k, window) in self.dock.viewports().into_iter().chain(self.full.viewports()).enumerate() {
                let path = c.path.with_file_name(format!("{stem}-{}.png", k + 1));
                ctx.send_viewport_cmd_to(window, egui::ViewportCommand::Screenshot(egui::ScreenshotCallback::new(move |img| save_png(&path, &img))));
                c.frames = c.min_frames.saturating_sub(8);
            }
            if c.frames < c.min_frames {
                return;
            }
        }
        c.requested = true;
        self.allow_close = true;
        let path = c.path.clone();
        // Final state of the project and of the history, to check the simulated gestures.
        let report = format!("{}\n// history: {:?}\n// selection: {:?}\n// cursor: {:.3} s\n// playback: {}\n// region: {}\n// preview: {:.1} ms/frame ({})\n// RAM preview: {}\n// frames in time: {}/{}\n// waits: {:?}\n// status: {}\n", document::to_json(&self.st.doc.project), self.st.doc.history.labels().collect::<Vec<_>>(), self.st.selection, self.st.cursor.seconds(), if self.playback.is_playing() { format!("playing ×{}", self.playback.speed()) } else { "stopped".to_owned() }, self.st.region.map_or("none".to_owned(), |(a, b)| format!("{:.3} → {:.3} s", a.seconds(), b.seconds())), self.preview.last_ms, self.quality.name(), self.preview.ram_status().map_or("none".to_owned(), |r| format!("{}/{} frames ({}…{}){}{}", r.ready, r.total, r.first, r.last, if r.building { ", computing" } else { "" }, r.cut.map_or(String::new(), |c| format!(", {c:?}")))), self.wall.preview().unwrap_or(&self.preview).pace.in_time, self.wall.preview().unwrap_or(&self.preview).pace.played, self.preview.pace.waits, self.st.status);
        let _ = std::fs::write(path.with_extension("txt"), report);
        let ctx2 = ctx.clone();
        ctx.send_viewport_cmd(egui::ViewportCommand::Screenshot(egui::ScreenshotCallback::new(move |img| {
            save_png(&path, &img);
            // From another thread, while any window may be the one being drawn.
            ctx2.send_viewport_cmd_to(egui::ViewportId::ROOT, egui::ViewportCommand::Close);
            ctx2.request_repaint();
        })));
    }
}

fn save_png(path: &std::path::Path, img: &egui::ColorImage) {
    let [w, h] = img.resolution();
    let rgb: Vec<u8> = img.pixels().iter().flat_map(|p| [p.r(), p.g(), p.b()]).collect();
    if let Err(e) = std::fs::write(path, rveg_video::png::encode_rgb8(w as u32, h as u32, &rgb)) {
        eprintln!("capture: {e}");
    }
}
