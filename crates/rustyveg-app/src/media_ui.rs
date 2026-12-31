//! "Project media" panel: a tile for each media, with its picture (moving the mouse over it skims
//! through the video) or its waveform, and under it the pieces kept from it.
//!
//! Clicking a tile opens it in the source viewer ([`crate::source_viewer`]), where its in and out
//! points are chosen; double-clicking places it at the cursor, dragging it drops it on the
//! timeline: only the piece between those points. Ctrl and Shift + click pick several, which are
//! placed one after another.
//!
//! The folders, tags and colors are those of [`crate::media_places`] and [`crate::labels_ui`].
//!
//! What the panel looks like is kept in `%APPDATA%\Rustyveg\media.json` (not in capture mode).

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::mpsc::{Receiver, channel};
use std::sync::Arc;
use std::time::SystemTime;

use eframe::egui::{self, Align2, Color32, Rect, RichText, Sense, Stroke, StrokeKind, Vec2, pos2, vec2};
use rveg_audio::AudioSource;
use rveg_core::i18n::{n_, tr};
use rveg_core::{PluginInfo, PluginRef, Time, tr, trn};
use rveg_engine::edit::{self, Kind as TrackKind};
use rveg_engine::markers::MarkerColor;
use rveg_engine::media_folders::{self as folders, Facts, Kind};
use rveg_engine::pace::Pace;
use rveg_engine::pieces::{self, Piece};
use rveg_engine::search::folded;
use rveg_engine::{Id, MediaItem, MediaSource, Part, Project};
use rveg_video::VideoSource;

use crate::keys::{self, Cmd};
use crate::app::{Payload, State, fps_label};
use crate::labels_ui::{self, Label};
use crate::media_places::{self as places, Place};
use crate::proxies::Status;
use crate::sound_library::length_text;
use crate::source_viewer;
use crate::thumbs::Thumbs;
use crate::waves;
use crate::{icons, theme};

/// In and out points, and the piece between them.
pub const MARK: Color32 = theme::MARK;
const PICKED: Color32 = theme::ACCENT;
const USED: Color32 = theme::GOOD;
const BACK: Color32 = theme::FIELD;
const GAP: f32 = 6.0;
const NAME_H: f32 = 17.0;
const ROW_H: f32 = 36.0;
/// Largest thumbnail computed; the tiles and the source viewer shrink it.
const THUMB: (f32, f32) = (256.0, 160.0);
/// Pictures skimmed through under the mouse.
const SKIM: f32 = 48.0;
/// Files taken from a folder at most.
pub const MOST_FILES: usize = 1000;
/// The same, for the pictures of image sequences.
const MOST_PICTURES: usize = 200_000;

/// What the panel shows: a media, or a piece kept from one.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Item {
    Media(Id),
    Part(Id),
}

/// Where the media goes on the timeline.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Where {
    /// At the cursor, over what is there (or pushing it, in ripple editing).
    Cursor,
    /// At the cursor, pushing what follows.
    Insert,
    /// After the last clip of the track.
    End,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
enum Sort {
    #[default]
    Added,
    Name,
    Length,
    Kind,
    Date,
}

impl Sort {
    const ALL: [Sort; 5] = [Sort::Added, Sort::Name, Sort::Length, Sort::Kind, Sort::Date];

    fn label(self) -> &'static str {
        match self {
            Sort::Added => tr!("In the order they were added"),
            Sort::Name => tr!("By name"),
            Sort::Length => tr!("By length"),
            Sort::Kind => tr!("By type"),
            Sort::Date => tr!("By date of the file"),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
enum Look {
    List,
    Small,
    #[default]
    Medium,
    Large,
}

impl Look {
    const ALL: [Look; 4] = [Look::List, Look::Small, Look::Medium, Look::Large];

    fn label(self) -> &'static str {
        match self {
            Look::List => tr!("List"),
            Look::Small => tr!("Small thumbnails"),
            Look::Medium => tr!("Medium thumbnails"),
            Look::Large => tr!("Large thumbnails"),
        }
    }

    /// Width wanted for a tile (as many as fit are shown side by side).
    fn width(self) -> f32 {
        match self {
            Look::List | Look::Small => 84.0,
            Look::Medium => 124.0,
            Look::Large => 200.0,
        }
    }
}

fn icon(kind: Kind) -> &'static str {
    match kind {
        Kind::Timeline => icons::TIMELINE,
        Kind::Video => icons::FILM,
        Kind::Image => icons::IMAGE,
        Kind::Sound => icons::MUSIC,
        Kind::Picture => icons::SHAPES,
        Kind::Effect => icons::SPEAKER,
        Kind::Opening => icons::REFRESH,
        Kind::Offline => icons::WARNING,
    }
}

/// Search for the shots of a video, in the background.
struct Search {
    media: Id,
    name: String,
    /// Bits of an `f32`, 0..1.
    progress: Arc<AtomicU32>,
    stop: Arc<AtomicBool>,
    done: Receiver<Result<Option<Vec<i64>>, String>>,
}

struct Renaming {
    item: Item,
    text: String,
    focused: bool,
}

#[derive(Default)]
pub struct MediaPanel {
    loaded: bool,
    persist: bool,
    search: String,
    /// Which of them are shown.
    pub places: places::Places,
    pub drafts: labels_ui::Drafts,
    sort: Sort,
    /// The other way round.
    reversed: bool,
    look: Look,
    /// Picked tiles, in the order of the clicks; `State::selected_media` is the last media.
    pub picked: Vec<Item>,
    /// The media whose parts are hidden.
    folded: HashSet<Id>,
    renaming: Option<Renaming>,
    /// Tile to bring into view.
    reveal: Option<Item>,
    thumbs: Option<Thumbs>,
    shots: Option<Search>,
    /// Files being opened: how many are ready, of how many.
    pub opening: Option<(usize, usize)>,
    pub cancel_opening: bool,
    /// Some of them were imported: they can be given up.
    pub can_cancel: bool,
}

fn saved_path() -> PathBuf {
    let base = std::env::var_os("APPDATA").map(PathBuf::from).unwrap_or_else(std::env::temp_dir);
    base.join("Rustyveg").join("media.json")
}

impl MediaPanel {
    fn load(&mut self) {
        if self.loaded {
            return;
        }
        self.loaded = true;
        self.persist = crate::user_file::kept();
        if !self.persist {
            return;
        }
        let Some(json) = std::fs::read_to_string(saved_path()).ok().and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok()) else { return };
        let pick = |key: &str| json[key].as_u64().map(|n| n as usize);
        self.look = pick("look").and_then(|n| Look::ALL.get(n)).copied().unwrap_or_default();
        self.sort = pick("sort").and_then(|n| Sort::ALL.get(n)).copied().unwrap_or_default();
        self.reversed = json["reversed"].as_bool().unwrap_or(false);
        self.places.no_column = json["no_folders"].as_bool().unwrap_or(false);
    }

    pub fn save(&self) {
        if !self.persist {
            return;
        }
        let json = serde_json::json!({ "look": Look::ALL.iter().position(|l| *l == self.look), "sort": Sort::ALL.iter().position(|s| *s == self.sort), "reversed": self.reversed, "no_folders": self.places.no_column });
        let path = saved_path();
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let _ = std::fs::write(path, serde_json::to_string_pretty(&json).unwrap_or_default());
    }

    pub fn thumbs(&mut self) -> &mut Thumbs {
        self.thumbs.get_or_insert_with(Thumbs::default)
    }

    /// The panel as it goes on in another project: only its look is kept.
    pub fn renewed(self) -> MediaPanel {
        if let Some(s) = &self.shots {
            s.stop.store(true, Ordering::Relaxed);
        }
        MediaPanel { loaded: self.loaded, persist: self.persist, sort: self.sort, reversed: self.reversed, look: self.look, thumbs: self.thumbs, places: self.places.renewed(), ..Default::default() }
    }

    /// A video file with a length, and none being looked at.
    pub fn can_find_shots(&self, st: &State, media: Id) -> bool {
        let file = st.doc.project.media_item(media).is_some_and(|m| matches!(m.source, MediaSource::File { .. }));
        self.shots.is_none() && file && st.rt.has_video(media) && st.rt.duration(media).is_some()
    }

    /// Looking for shots.
    pub fn busy(&self) -> bool {
        self.shots.is_some()
    }

    /// For captures: the look (0 list … 3 large), the search.
    pub fn set_look(&mut self, n: usize) {
        self.look = Look::ALL[n.min(3)];
    }

    pub fn set_search(&mut self, text: &str) {
        self.search = text.replace('_', " ");
    }
}

/// Size of the thumbnail of a picture of this size.
pub fn thumb_size((w, h): (u32, u32)) -> (u32, u32) {
    let (w, h) = (w.max(1) as f32, h.max(1) as f32);
    let k = (THUMB.0 / w).min(THUMB.1 / h).min(1.0);
    (((w * k).round() as u32).max(1), ((h * k).round() as u32).max(1))
}

/// Paints the frame of `src` at `t`, whole, in the middle of `rect` (while it is computed, the
/// nearest one already there).
pub fn paint_frame(ctx: &egui::Context, thumbs: &mut Thumbs, painter: &egui::Painter, rect: Rect, src: &Arc<dyn VideoSource>, t: Time) -> bool {
    let size = src.size();
    let Some(tex) = thumbs.nearest(ctx, src, src.frame_rate().frame_at(t), thumb_size(size)) else { return false };
    let (w, h) = (size.0.max(1) as f32, size.1.max(1) as f32);
    let k = (rect.width() / w).min(rect.height() / h);
    painter.image(tex.id(), Rect::from_center_size(rect.center(), vec2(w * k, h * k)), Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), Color32::WHITE);
    true
}

/// Label that follows the mouse while something is dragged from a panel.
pub fn drag_label(ctx: &egui::Context, text: &str) {
    let Some(p) = ctx.pointer_latest_pos() else { return };
    let painter = ctx.layer_painter(egui::LayerId::new(egui::Order::Tooltip, egui::Id::unique("media drag")));
    theme::dragged_at(&painter, p + vec2(14.0, 14.0), text);
}

/// Media that have just joined the project: picked, and brought into view.
pub fn show_new(st: &mut State, media: &[Id]) {
    places::make_visible(st, media);
    let words = folders::words(&st.media.search);
    let found = places::shown(st, |_, f| f.has_words(&words)).iter().filter(|(m, _)| media.contains(&m.id)).count();
    if found < media.len() {
        st.media.search.clear();
    }
    st.media.picked = media.iter().map(|id| Item::Media(*id)).collect();
    st.media.reveal = st.media.picked.first().copied();
}

/// Shows a media among the others, with its panel in front.
pub fn reveal(st: &mut State, media: Id) {
    show_new(st, &[media]);
    st.show_tab(crate::dock::Tab::Media);
}

// ---- What is placed --------------------------------------------------------------------------

/// The media and the name of a tile.
pub fn describe(p: &Project, item: Item) -> Option<(Id, String)> {
    match item {
        Item::Media(id) => p.media_item(id).map(|m| (id, m.name.clone())),
        Item::Part(id) => pieces::part(p, id).map(|(media, part)| (media, part.name.clone())),
    }
}

/// What a tile places: a part; or a media, between its in and out points if it has some.
pub fn piece_of(st: &State, item: Item) -> Option<Piece> {
    match item {
        Item::Media(id) => Some(Piece::of(id, st.marks.get(&id).copied())),
        Item::Part(id) => pieces::part(&st.doc.project, id).map(|(media, part)| Piece::of(media, Some((part.start, part.end)))),
    }
}

/// The tracks aimed at: the selected one, otherwise the first ones.
fn target_tracks(st: &State) -> (usize, usize) {
    match st.selected_track {
        Some((TrackKind::Video, t)) => (t, 0),
        Some((TrackKind::Audio, t)) => (0, t),
        None => (0, 0),
    }
}

/// An audio track with nothing between `start` and `end`: `wanted`, otherwise the first one below
/// it, otherwise a new one. The sound of a clip does not fall on the music.
fn free_audio_track(p: &Project, start: Time, end: Time, wanted: usize) -> usize {
    let free = |t: &rveg_engine::AudioTrack| t.events.iter().all(|e| e.end() <= start || e.start >= end);
    let n = p.audio_tracks.len();
    (wanted..n).chain(0..wanted.min(n)).find(|i| free(&p.audio_tracks[*i])).unwrap_or(n)
}

/// Places pieces on the timeline, one after another, and leaves the cursor at their end: the next
/// ones follow.
pub fn place(st: &mut State, list: &[Piece], to: Where) {
    if list.is_empty() || st.not_ready(list.iter().map(|p| p.media)) {
        return;
    }
    let rt = st.rt.clone();
    let rate = st.doc.project.settings.frame_rate;
    let (vt, at) = target_tracks(st);
    let mode = match to {
        Where::Cursor => st.ripple,
        Where::Insert if st.ripple.is_on() => st.ripple,
        Where::Insert => st.ripple_scope,
        Where::End => edit::Ripple::Off,
    };
    let start = match to {
        // On a frame, unless there is no picture.
        Where::Cursor | Where::Insert => {
            let sound = list.iter().all(|piece| !pieces::footprint(&st.doc.project, &rt, piece).1.video);
            st.cursor_at(Pace::placing(&st.doc.project, sound, mode, st.cursor))
        }
        Where::End => {
            let p = &st.doc.project;
            let video = list.iter().any(|piece| pieces::footprint(p, &rt, piece).1.video);
            let end = if video { p.video_tracks.get(vt).and_then(|t| t.events.iter().map(|e| e.end()).max()) } else { p.audio_tracks.get(at).and_then(|t| t.events.iter().map(|e| e.end()).max()) };
            end.unwrap_or(Time::ZERO)
        }
    };
    let (mut created, mut t) = (Vec::new(), start);
    st.doc.edit(if mode.is_on() { n_("Insert media") } else { n_("Add media") }, |p| {
        for piece in list {
            let f = pieces::footprint(p, &rt, piece).1;
            // Pushing makes its own room.
            let track = if mode.is_on() || f.sounds.len() != 1 { at } else { free_audio_track(p, t, t + f.length, at) };
            let (ids, length) = pieces::insert(p, &rt, piece, t, (vt, track), mode);
            created.extend(ids);
            t += length;
        }
    });
    let time = rate.timecode(start);
    let status = if mode.is_on() { tr!("Inserted at {time}: what follows moved later", time = time) } else { tr!("Placed at {time}; the cursor is at the end, ready for the next one", time = time) };
    st.status = crate::clip_sounds::with_note(st, status, &created);
    st.selection = created;
    st.show_time = Some(start);
    if !st.playing {
        st.set_cursor(t);
    }
}

/// The files of the folders among `paths`, with the names of the folders that lead to each; and the
/// other paths as they are. Numbered pictures count for one file.
pub fn with_folders(paths: Vec<PathBuf>) -> Vec<(PathBuf, Vec<String>)> {
    let mut out = Vec::new();
    let mut files = 0;
    let mut counts = |path: &Path, last: &mut Option<String>, all: usize| {
        let numbered = rveg_media::numbered::without_number(path);
        files += usize::from(numbered.is_none() || numbered != *last);
        *last = numbered;
        files <= MOST_FILES && all < MOST_PICTURES
    };
    for path in paths {
        if !path.is_dir() {
            out.push((path, Vec::new()));
            continue;
        }
        let mut todo = vec![(path, Vec::new())];
        while let Some((dir, mut names)) = todo.pop() {
            // The root of a disk has none.
            names.extend(dir.file_name().map(|n| n.to_string_lossy().into_owned()));
            let Ok(entries) = std::fs::read_dir(&dir) else { continue };
            let mut entries: Vec<_> = entries.flatten().collect();
            entries.sort_by_key(|e| e.file_name().to_string_lossy().to_lowercase());
            let (mut folders, mut last) = (Vec::new(), None);
            for e in entries {
                // Not followed: a link could lead back here.
                match e.file_type() {
                    Ok(k) if k.is_dir() => folders.push((e.path(), names.clone())),
                    Ok(k) if k.is_file() && crate::app::is_media_file(&e.path()) && counts(&e.path(), &mut last, out.len()) => out.push((e.path(), names.clone())),
                    _ => {}
                }
            }
            todo.extend(folders.into_iter().rev());
        }
    }
    out
}

/// Removes tiles: parts, and media with `clips`, their clips on the timeline (otherwise, those
/// used there stay).
pub fn remove(st: &mut State, items: &[Item], clips: bool) {
    let uses = pieces::uses(&st.doc.project);
    let parts: Vec<Id> = items.iter().filter_map(|i| if let Item::Part(id) = i { Some(*id) } else { None }).collect();
    let (used, media): (Vec<Id>, Vec<Id>) = items.iter().filter_map(|i| if let Item::Media(id) = i { Some(*id) } else { None }).partition(|id| !clips && uses.contains_key(id));
    if !media.is_empty() || !parts.is_empty() {
        // The timeline that is open may be one of them: another one opens.
        st.keeping_place(|d| {
            d.edit(if media.is_empty() { n_("Remove parts") } else { n_("Remove media") }, |p| {
                pieces::remove(p, &parts);
                rveg_engine::timelines::remove_media(p, &media);
            })
        });
        st.media.picked.clear();
        st.selected_media = None;
    }
    st.status = match (used.len(), media.len()) {
        (0, 0) => trn!("{n} part removed", "{n} parts removed", parts.len()),
        (0, n) => trn!("{n} media removed from the project", "{n} media removed from the project", n),
        (n, _) => trn!("{n} media is used on the timeline: right-click it to remove it with its clips", "{n} media are used on the timeline: right-click them to remove them with their clips", n),
    };
}

/// Another file for a media; the clips keep their place. The other files not found are looked
/// for beside it, and in the folders there.
pub fn replace_file(st: &mut State, media: Id, path: &Path) {
    let missing: Vec<Id> = st.doc.project.media.iter().filter(|m| m.id != media && st.rt.is_offline(m.id)).map(|m| m.id).collect();
    let name_of = |p: &Path| p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let mut found = 0;
    let (project, base) = (st.doc.project.clone(), st.rt.base_dir.clone());
    let written = |path: PathBuf| rveg_engine::gather::as_written(&project, base.as_deref(), path);
    let rt = st.rt.clone();
    let named: std::collections::HashMap<Id, String> = project.media.iter().filter_map(|m| if let MediaSource::File { path } = &m.source { Some((m.id, crate::series_ui::name_of(&rt.resolve(path), m.reading))) } else { None }).collect();
    // What was taken apart of their sounds may have been moved with them.
    let lost = |a: &rveg_engine::apart::Apart| !rt.resolve(&a.path).is_file();
    let beside = (!missing.is_empty() || st.doc.project.media.iter().any(|m| m.apart.iter().any(lost))).then(|| rveg_engine::exchange::files::Beside::of(path, &[]));
    st.doc.edit(n_("Replace media file"), |p| {
        let old = p.media_item(media).and_then(|m| if let MediaSource::File { path } = &m.source { Some(name_of(path).to_lowercase()) } else { None });
        if old.is_some_and(|old| old != name_of(path).to_lowercase()) {
            rveg_engine::apart::forget(p, &rt, media);
            for m in p.media.iter_mut().filter(|m| m.id == media) {
                m.talk.clear();
                // What was chosen for the other file. Numbered pictures may replace others.
                m.reading.fields = Default::default();
                m.reading.pictures = m.reading.pictures.filter(|_| rveg_media::numbered::has_number(path));
            }
        }
        for m in &mut p.media {
            for a in m.apart.iter_mut().filter(|a| lost(a)) {
                if let Some(there) = beside.as_ref().and_then(|b| b.find(&a.path, "")) {
                    a.path = written(there);
                }
            }
            let MediaSource::File { path: old } = &mut m.source else { continue };
            let new = if m.id == media {
                path.to_path_buf()
            } else {
                // By the name of its file: that of the media may have been chosen.
                match beside.as_ref().filter(|_| missing.contains(&m.id)).and_then(|b| b.find(old, "")) {
                    Some(f) => {
                        found += 1;
                        f
                    }
                    None => continue,
                }
            };
            if m.name == name_of(old) || named.get(&m.id) == Some(&m.name) {
                m.name = crate::series_ui::name_of(&new, m.reading);
            }
            *old = written(new);
        }
    });
    st.status = if found > 0 { trn!("File replaced, and {n} other one found in the same folder", "File replaced, and {n} other ones found in the same folder", found) } else { tr!("File replaced: the clips keep their place").into() };
}

/// Selects the clips of a media and brings the first one into view.
fn show_uses(st: &mut State, media: Id) {
    // On another timeline if this one has none.
    let held = |takes: &Option<rveg_engine::model::Takes>| takes.iter().flat_map(|t| &t.all).any(|t| t.media == media);
    let shows = |t: rveg_engine::timelines::Tracks| t.video.iter().flat_map(|t| &t.events).any(|e| e.media == media || held(&e.takes)) || t.audio.iter().flat_map(|t| &t.events).any(|e| e.media == media || held(&e.takes));
    let there = st.doc.project.each_timeline().find(|t| shows(*t)).and_then(|t| t.media);
    if let Some(there) = there.filter(|t| Some(*t) != st.doc.project.open_timeline) {
        crate::timelines_ui::open(st, there);
    }
    let p = &st.doc.project;
    let clips = p.video_tracks.iter().flat_map(|t| &t.events).filter(|e| e.media == media || held(&e.takes)).map(|e| (e.start, e.id));
    let clips: Vec<(Time, Id)> = clips.chain(p.audio_tracks.iter().flat_map(|t| &t.events).filter(|e| e.media == media || held(&e.takes)).map(|e| (e.start, e.id))).collect();
    st.show_time = clips.iter().map(|c| c.0).min();
    st.selection = clips.into_iter().map(|c| c.1).collect();
}

/// Looks for the shots of a video in the background; each becomes a part.
pub fn find_shots(st: &mut State, ctx: &egui::Context, media: Id) {
    let Some(m) = st.doc.project.media_item(media) else { return };
    let MediaSource::File { path } = &m.source else { return };
    let (path, name, reading) = (st.rt.resolve(path), m.name.clone(), m.reading);
    let (tx, done) = channel();
    let (progress, stop): (Arc<AtomicU32>, Arc<AtomicBool>) = Default::default();
    let (p, s, ctx) = (progress.clone(), stop.clone(), ctx.clone());
    std::thread::spawn(move || {
        let found = rveg_media::probe_as(&path, reading).and_then(|i| i.video.ok_or_else(|| tr!("no picture in this file").to_owned())).and_then(|info| {
            rveg_media::find_shots(&path, &info, |x| {
                p.store(x.to_bits(), Ordering::Relaxed);
                ctx.request_repaint();
                !s.load(Ordering::Relaxed)
            })
        });
        let _ = tx.send(found);
        ctx.request_repaint();
    });
    st.media.shots = Some(Search { media, name, progress, stop, done });
}

/// Turns the shots found into parts; once per frame.
fn poll_shots(st: &mut State) {
    let Some(search) = &st.media.shots else { return };
    let Ok(found) = search.done.try_recv() else { return };
    let (media, name) = (search.media, search.name.clone());
    st.media.shots = None;
    let cuts = match found {
        Ok(Some(cuts)) => cuts,
        Ok(None) => return,
        Err(e) => {
            st.status = tr!("The shots of “{name}” could not be found: {error}", name = name, error = e);
            return;
        }
    };
    let (Some((_, _, rate)), Some(length)) = (st.rt.video_format(media), st.rt.duration(media)) else { return };
    if cuts.is_empty() {
        st.status = tr!("“{name}” is a single shot", name = name);
        return;
    }
    let times: Vec<Time> = std::iter::once(Time::ZERO).chain(cuts.iter().map(|f| rate.time_of_frame(*f))).chain([length]).collect();
    st.doc.edit(n_("Find the shots"), |p| {
        for (i, w) in times.windows(2).enumerate() {
            pieces::keep(p, media, (w[0], w[1]), &tr!("Shot {n}", n = i + 1));
        }
    });
    st.media.folded.remove(&media);
    st.status = trn!("{n} shot found in “{name}”", "{n} shots found in “{name}”", times.len() - 1, name = name);
}

/// What must be done even when the panel is hidden: shots found, media gone; once per frame.
pub fn poll(st: &mut State, ctx: &egui::Context) {
    if let Some(thumbs) = &mut st.media.thumbs {
        thumbs.receive(ctx);
    }
    poll_shots(st);
    let p = &st.doc.project;
    st.marks.retain(|id, _| p.media_item(*id).is_some());
    st.media.picked.retain(|i| describe(p, *i).is_some());
    if st.selected_media.is_some_and(|id| p.media_item(id).is_none()) {
        st.selected_media = None;
    }
}

// ---- The panel ---------------------------------------------------------------------------------

/// A media of the panel: what it takes to put them all in order.
struct Entry<'a> {
    media: &'a MediaItem,
    id: Id,
    /// Its place among all the media, by name.
    rank: usize,
    name: &'a str,
    kind: Kind,
    length: Option<Time>,
    marks: Option<(Time, Time)>,
    uses: usize,
    parts: Vec<&'a Part>,
    date: Option<SystemTime>,
}

impl<'a> Entry<'a> {
    fn new(st: &State, m: &'a MediaItem, f: &Facts) -> Entry<'a> {
        let p = &st.doc.project;
        Entry {
            media: m,
            id: m.id,
            rank: f.rank,
            name: &m.name,
            kind: f.kind,
            length: if p.open_timeline == Some(m.id) { Some(p.duration()) } else { f.length },
            marks: st.marks.get(&m.id).copied(),
            uses: f.uses,
            parts: m.parts.iter().collect(),
            date: f.date,
        }
    }
}

/// The rest of it, only worked out for those in sight: a project can have thousands of media.
struct Details {
    path: Option<PathBuf>,
    /// Its format, or why it cannot be read.
    about: String,
    video: Option<Arc<dyn VideoSource>>,
    audio: Option<Arc<dyn AudioSource>>,
    /// Its highlights can be looked for.
    recording: bool,
    proxy: Option<Status>,
    color: Option<MarkerColor>,
    tags: String,
    note: String,
    folder: Option<String>,
}

impl Details {
    fn new(st: &State, e: &Entry) -> Details {
        let (rt, m, kind) = (&st.rt, e.media, e.kind);
        let about = match (kind, rt.error(m.id), rt.video_format(m.id)) {
            (Kind::Offline, e, _) => e.unwrap_or_default().to_owned(),
            (Kind::Opening, ..) => tr!("Reading…").to_owned(),
            (Kind::Timeline, ..) if st.doc.project.open_timeline == Some(m.id) => tr!("Open now").to_owned(),
            (Kind::Video, _, Some((w, h, r))) => format!("{w}×{h} · {}", tr!("{fps} fps", fps = fps_label(r))),
            (_, _, Some((w, h, _))) => format!("{w}×{h}"),
            _ => String::new(),
        };
        let about = match rt.decoder(m.id).and_then(|d| d.info().series.as_ref()) {
            Some(series) => format!("{about} · {}", trn!("{n} picture", "{n} pictures", series.pictures())),
            None => about,
        };
        let about = match rt.own_sounds(m.id) {
            n if n > 1 && about.is_empty() => trn!("{n} sound", "{n} sounds", n),
            n if n > 1 => format!("{about} · {}", trn!("{n} sound", "{n} sounds", n)),
            _ => about,
        };
        Details {
            path: if let MediaSource::File { path } = &m.source { Some(rt.resolve(path)) } else { None },
            about,
            video: (rt.has_video(m.id) && kind != Kind::Offline).then(|| rt.video(m.id)),
            audio: rt.audio(m.id),
            recording: crate::highlights_ui::can(st, m.id),
            proxy: st.proxies.status(rt, m.id).cloned(),
            color: m.color,
            tags: m.tags.join(", "),
            note: m.note.trim().to_owned(),
            folder: m.folder.and_then(|id| folders::get(&st.doc.project, id)).map(|f| f.name.clone()),
        }
    }
}

/// A tile: a media, or one of its parts.
#[derive(Clone, Copy)]
struct Cell<'a> {
    entry: &'a Entry<'a>,
    part: Option<&'a Part>,
}

impl Cell<'_> {
    fn item(&self) -> Item {
        self.part.map_or(Item::Media(self.entry.id), |p| Item::Part(p.id))
    }

    fn name(&self) -> &str {
        self.part.map_or(self.entry.name, |p| &p.name)
    }

    fn piece(&self) -> Piece {
        Piece::of(self.entry.id, self.part.map(|p| (p.start, p.end)).or(self.entry.marks))
    }

    /// The span shown, in the media's time.
    fn span(&self) -> (Time, Time) {
        self.part.map_or((Time::ZERO, self.entry.length.unwrap_or(Time::ZERO)), |p| (p.start, p.end))
    }

    /// The picture that stands for it: the first one of the piece; for a whole video, one a
    /// little further than its beginning, often black.
    fn poster(&self) -> Time {
        match (self.part, self.entry.marks) {
            (Some(p), _) => p.start,
            (None, Some((a, _))) => a,
            _ => self.entry.length.map_or(Time::ZERO, |d| d.scale(0.1).min(Time::from_seconds(3.0))),
        }
    }
}

enum Action {
    Open(Item),
    OpenTimeline(Id),
    Pick(Item, egui::Modifiers),
    Place(Vec<Item>, Where),
    PlaceWhole(Id),
    PlaceParts(Id),
    Rename(Item, String),
    StartRenaming(Item),
    Fold(Id),
    Explorer(PathBuf),
    ShowUses(Id),
    Replace(Id),
    Shots(Id),
    Highlights(Vec<Id>),
    Multicam(Vec<Id>),
    MakeProxy(Id),
    DeleteProxy(Id),
    ClearMarks(Id),
    /// Numbered pictures: one video, or a photo.
    AsVideo(Id),
    AsPhoto(Id),
    Remove(Vec<Item>, bool),
    Label(Vec<Id>, Label),
}

/// Content of the "Project media" tab.
pub fn show(ui: &mut egui::Ui, st: &mut State) {
    st.media.load();
    places::follow(st);
    // The search and the buttons stay in place above the tiles.
    header(ui, st);
    let room = ui.available_rect_before_wrap();
    let column = places::beside(st, room.width());
    if column.is_some() {
        st.media.places.set_drawer(false);
    }
    if st.media.places.is_drawer() {
        theme::scroll(ui, "places", |ui| places::list(ui, st));
    } else if let Some(width) = column {
        let (left, right) = room.split_left_right_at_x(room.left() + width);
        // Each scrolls on its own, a line between them.
        ui.scope_builder(egui::UiBuilder::new().max_rect(left.with_max_x(left.right() - theme::MARGIN)), |ui| theme::scroll(ui, "places", |ui| places::list(ui, st)));
        theme::vline(ui.painter(), left.right(), room.y_range(), 1.0, theme::LINE);
        ui.scope_builder(egui::UiBuilder::new().max_rect(right.with_min_x(right.left() + theme::MARGIN)), |ui| theme::scroll(ui, "media", |ui| tiles(ui, st)));
    } else {
        theme::scroll(ui, "media", |ui| tiles(ui, st));
    }
    places::settle(ui.ctx(), st);
}

fn tiles(ui: &mut egui::Ui, st: &mut State) {
    let words = folders::words(&st.media.search);
    let found = |p: &Part| {
        let name = folded(&p.name);
        words.iter().all(|w| name.contains(w.as_str()))
    };
    let shown = places::within(&st.doc.project, &st.media.places, |m, f| f.has_words(&words) || m.parts.iter().any(&found));
    let mut entries: Vec<Entry> = Vec::with_capacity(shown.len());
    for (m, f) in shown {
        let mut e = Entry::new(st, m, f);
        // By its parts only: those found.
        if !e.parts.is_empty() && !f.has_words(&words) {
            e.parts.retain(|p| found(p));
        }
        entries.push(e);
    }
    match st.media.sort {
        Sort::Added => {}
        Sort::Name => entries.sort_by_key(|e| e.rank),
        Sort::Length => entries.sort_by_key(|e| std::cmp::Reverse(e.length.unwrap_or(Time::ZERO))),
        Sort::Kind => entries.sort_by_key(|e| e.kind),
        // The last ones first; what has no file after them.
        Sort::Date => entries.sort_by_key(|e| std::cmp::Reverse(e.date)),
    }
    if st.media.reversed {
        entries.reverse();
    }
    if entries.is_empty() {
        empty(ui, st);
        return;
    }
    let mut cells: Vec<Cell> = Vec::new();
    for entry in &entries {
        cells.push(Cell { entry, part: None });
        // While searching, everything found is shown.
        if !st.media.folded.contains(&entry.id) || !words.is_empty() {
            cells.extend(entry.parts.iter().map(|p| Cell { entry, part: Some(*p) }));
        }
    }
    let open = st.source.item.filter(|_| st.source.shown);
    // Out of the state during the drawing: the tiles need the thumbnails, and the rest is read.
    let mut panel = std::mem::take(&mut st.media);
    let mut actions = Vec::new();
    let (width, list) = (ui.available_width(), panel.look == Look::List);
    let columns = if list { 1 } else { ((width + GAP) / (panel.look.width() + GAP)).floor().max(1.0) as usize };
    let cell_w = (width - GAP * (columns - 1) as f32) / columns as f32;
    let size = if list { vec2(width, ROW_H) } else { vec2(cell_w, (cell_w * 9.0 / 16.0).round() + NAME_H) };
    let spacing = std::mem::replace(&mut ui.spacing_mut().item_spacing, vec2(GAP, if list { 2.0 } else { GAP }));
    for row in cells.chunks(columns) {
        let space = ui.available_rect_before_wrap();
        let rect = Rect::from_min_size(space.min, vec2(width, size.y));
        let wanted = row.iter().any(|c| panel.reveal == Some(c.item()));
        if wanted {
            ui.scroll_to_rect(rect, None);
            panel.reveal = None;
        }
        // Rows out of sight only take their place: their thumbnails are not asked for.
        if !ui.is_rect_visible(rect) {
            ui.allocate_exact_size(rect.size(), Sense::hover());
            continue;
        }
        ui.horizontal(|ui| {
            for cell in row {
                tile(ui, st, &mut panel, *cell, &cells, size, list, open, &mut actions);
            }
        });
    }
    ui.spacing_mut().item_spacing = spacing;
    st.media = panel;
    let order: Vec<Item> = cells.iter().map(Cell::item).collect();
    for a in actions {
        act(ui.ctx(), st, a, &order);
    }
}

/// Buttons, search and filter; what is going on in the background.
fn header(ui: &mut egui::Ui, st: &mut State) {
    ui.horizontal(|ui| {
        let (import, generate) = (icons::with(icons::FOLDER, tr!("Import…")), icons::with(icons::PLUS, tr!("Generate")));
        // In a narrow panel, "Generate" keeps only its icon.
        let room = theme::beside(ui, 2) - theme::button_width(ui, &import) - ui.spacing().item_spacing.x;
        let generate = if theme::button_width(ui, &generate) <= room { generate } else { icons::PLUS.to_owned() };
        if ui.button(import).on_hover_text(tr!("Videos, images, sounds ({key}); you can also drop files and folders on the window", key = keys::said(Cmd::Import))).clicked() {
            st.import = crate::app::pick_media();
        }
        ui.menu_button(generate, |ui| generators(ui, st)).response.on_hover_text(tr!("A picture or a sound made by Rustyveg: a color, a title, a tone…"));
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            theme::menu(ui, icons::OPTIONS, tr!("Thumbnail size, sorting, cleaning up"), |ui| options(ui, st));
            theme::help(ui, tr!("Click: look and trim · double-click: place at the cursor · or drag onto the timeline"));
        });
    });
    ui.horizontal(|ui| {
        let room = ui.available_width();
        let button = places::button_width(st, room);
        let width = room - button - ui.spacing().item_spacing.x;
        theme::search(ui, &mut st.media.search, tr!("Search a media"), width).on_hover_text(tr!("In the names, the tags and the notes"));
        places::button(ui, st, button, room);
    });
    searching(ui, st);
    if let Some((ready, total)) = st.media.opening {
        ui.horizontal(|ui| {
            ui.spinner();
            ui.label(tr!("Opening files: {ready}/{n}…", ready = ready, n = total));
            if st.media.can_cancel {
                st.media.cancel_opening |= theme::tool(ui, icons::CLOSE, tr!("Cancel")).clicked();
            }
        });
    }
    if let Some(s) = &st.media.shots {
        ui.horizontal(|ui| {
            ui.spinner();
            let percent = (f32::from_bits(s.progress.load(Ordering::Relaxed)) * 100.0) as u32;
            ui.add(egui::Label::new(tr!("Finding the shots of “{name}”: {percent}%", name = s.name, percent = percent)).truncate());
            if theme::tool(ui, icons::CLOSE, tr!("Cancel")).clicked() {
                s.stop.store(true, Ordering::Relaxed);
            }
        });
    }
    if let Some((n, done)) = st.proxies.progress() {
        ui.horizontal(|ui| {
            ui.spinner();
            ui.add(egui::Label::new(trn!("Making {n} proxy: {percent}%", "Making {n} proxies: {percent}%", n, percent = (done * 100.0) as u32)).truncate())
                .on_hover_text(tr!("Light copies of the heavy videos, for a smooth playback. You can go on editing.\nSettings: View menu, Proxies"));
        });
    }
    let missing: Vec<Id> = st.doc.project.media.iter().filter(|m| matches!(m.source, MediaSource::File { .. }) && st.rt.is_offline(m.id)).map(|m| m.id).collect();
    if let Some(first) = missing.first() {
        let row = vec2(ui.available_width(), ui.spacing().interact_size.y);
        ui.allocate_ui_with_layout(row, egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if theme::tool(ui, icons::REFRESH, tr!("Try to open them again")).clicked() {
                let mut rt = (*st.rt).clone();
                rt.forget_offline();
                st.rt = Arc::new(rt);
                // Nothing to save: only the media are looked at again.
                st.rt_revision = !st.doc.revision();
            }
            if ui.button(tr!("Find…")).on_hover_text(tr!("Choose where the first one is: the others are looked for in the same folder")).clicked() {
                pick_file(st, *first);
            }
            ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                ui.add(egui::Label::new(theme::warning(trn!("{n} file not found", "{n} files not found", missing.len()))).truncate());
            });
        });
    }
    ui.add_space(4.0);
}

/// While something is searched: how many are found, and the search kept as a folder.
fn searching(ui: &mut egui::Ui, st: &mut State) {
    let words = folders::words(&st.media.search);
    if words.is_empty() || st.media.places.is_drawer() {
        return;
    }
    let n = places::shown(st, |_, f| f.has_words(&words)).len();
    let row = vec2(ui.available_width(), theme::ROW);
    ui.allocate_ui_with_layout(row, egui::Layout::right_to_left(egui::Align::Center), |ui| {
        let keep = theme::tool_if(ui, n > 0, icons::FOLDER_AUTO, false, tr!("Keep this search: a folder that fills itself with what it finds, now and later"));
        if keep.clicked() {
            let text = std::mem::take(&mut st.media.search);
            places::keep_search(st, &text);
        }
        ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
            let text = match &st.media.places.at() {
                Place::All => trn!("{n} media found", "{n} media found", n),
                place => trn!("{n} media found in “{name}”", "{n} media found in “{name}”", n, name = place.name(&st.doc.project)),
            };
            ui.add(egui::Label::new(theme::note(text)).truncate());
        });
    });
}

/// Asks for the new file of a media.
fn pick_file(st: &mut State, media: Id) {
    let name = st.doc.project.media_item(media).map_or_else(String::new, |m| m.name.clone());
    if let Some(path) = crate::outside::pick_file(rfd::FileDialog::new().set_title(tr!("The file for “{name}”", name = name)).set_file_name(name)) {
        replace_file(st, media, &path);
    }
}

fn generators(ui: &mut egui::Ui, st: &mut State) {
    let title = |ui: &mut egui::Ui, text: &str| ui.label(theme::note(text));
    let mut add = None;
    title(ui, tr!("Video generator"));
    let list: Vec<&'static PluginInfo> = st.rt.registry.video_generators.iter().map(|g| g.info()).collect();
    // The card of an empty place comes with a template.
    for info in list.into_iter().filter(|i| i.id != rveg_video::generator::SLOT_ID) {
        if ui.button(tr(info.name)).clicked() {
            let (width, height) = (st.doc.project.settings.width, st.doc.project.settings.height);
            add = Some((n_("Add generator"), info, MediaSource::VideoGenerator { generator: PluginRef::with_defaults(info), width, height }));
        }
    }
    ui.separator();
    title(ui, tr!("Sound effect"));
    let list: Vec<&'static PluginInfo> = st.rt.registry.audio_generators.iter().map(|g| g.info()).collect();
    for info in list {
        if ui.button(tr(info.name)).clicked() {
            add = Some((n_("Add sound effect"), info, MediaSource::AudioGenerator { generator: PluginRef::with_defaults(info) }));
        }
    }
    ui.separator();
    if ui.button(tr!("New timeline")).clicked() {
        crate::timelines_ui::create(st);
        ui.close();
    }
    if let Some((label, info, source)) = add {
        let (mut id, home) = (None, places::home(st));
        st.doc.edit(label, |p| {
            let new = p.add_media(tr(info.name), source);
            if let Some(home) = home {
                home.take(p, &[new]);
            }
            id = Some(new);
        });
        st.sync_runtime();
        if let Some(id) = id {
            pick_only(st, Item::Media(id));
            show_new(st, &[id]);
        }
        ui.close();
    }
}

fn options(ui: &mut egui::Ui, st: &mut State) {
    let mut changed = false;
    for l in Look::ALL {
        changed |= ui.radio_value(&mut st.media.look, l, l.label()).changed();
    }
    ui.separator();
    for s in Sort::ALL {
        changed |= ui.radio_value(&mut st.media.sort, s, s.label()).changed();
    }
    changed |= ui.checkbox(&mut st.media.reversed, tr!("In reverse order")).changed();
    if changed {
        st.media.save();
        ui.close();
    }
    let with_parts: Vec<Id> = st.doc.project.media.iter().filter(|m| !m.parts.is_empty()).map(|m| m.id).collect();
    if !with_parts.is_empty() {
        ui.separator();
        if ui.button(tr!("Show all the parts")).clicked() {
            st.media.folded.clear();
            ui.close();
        }
        if ui.button(tr!("Hide all the parts")).clicked() {
            st.media.folded = with_parts.into_iter().collect();
            ui.close();
        }
    }
    let uses = pieces::uses(&st.doc.project);
    let unused: Vec<Item> = st.doc.project.media.iter().filter(|m| !uses.contains_key(&m.id) && m.source != MediaSource::Timeline).map(|m| Item::Media(m.id)).collect();
    ui.separator();
    if ui.add_enabled(!unused.is_empty(), egui::Button::new(tr!("Remove the media not used ({n})", n = unused.len()))).clicked() {
        remove(st, &unused, false);
        ui.close();
    }
}

/// Nothing to show: how to bring media in, or why nothing matches.
fn empty(ui: &mut egui::Ui, st: &mut State) {
    if !st.doc.project.media.is_empty() {
        let place = st.media.places.at().clone();
        if !st.media.search.trim().is_empty() || place == Place::All {
            theme::empty(ui, icons::SEARCH, tr!("Nothing found"));
        } else if places::home(st).is_some() {
            theme::empty(ui, icons::FOLDER, tr!("This folder is empty: drag media onto its name, or import some here"));
        } else {
            theme::empty(ui, icons::FOLDER_AUTO, tr!("Nothing here for now"));
        }
        if place != Place::All {
            ui.add_space(6.0);
            ui.vertical_centered(|ui| {
                if ui.button(tr!("Show all the media")).clicked() {
                    places::go(st, Place::All);
                }
            });
        }
        return;
    }
    let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 132.0), Sense::click());
    let color = if resp.hovered() { theme::BRIGHT } else { theme::DIM };
    let corners = [rect.left_top(), rect.right_top(), rect.right_bottom(), rect.left_bottom(), rect.left_top()];
    ui.painter().extend(egui::Shape::dashed_line(&corners, Stroke::new(1.5, color.gamma_multiply(0.6)), 6.0, 5.0));
    ui.painter().text(rect.center() - vec2(0.0, 18.0), Align2::CENTER_CENTER, icons::FILM, theme::font(28.0), color);
    let galley = ui.painter().layout(tr!("Drop videos, images, sounds or folders here, or click to choose").to_owned(), theme::font(12.5), color, rect.width() - 24.0);
    ui.painter().galley(pos2(rect.center().x - galley.size().x / 2.0, rect.center().y + 6.0), galley, color);
    if resp.clicked() {
        st.import = crate::app::pick_media();
    }
    ui.add_space(8.0);
    ui.vertical_centered(|ui| {
        if ui.button(tr!("Begin with a template…")).on_hover_text(tr!("A montage ready to receive your clips")).clicked() {
            crate::templates_ui::browse(st);
        }
    });
}

#[allow(clippy::too_many_arguments)]
fn tile(ui: &mut egui::Ui, st: &State, panel: &mut MediaPanel, cell: Cell, cells: &[Cell], size: Vec2, list: bool, open: Option<Item>, actions: &mut Vec<Action>) {
    let (item, e) = (cell.item(), cell.entry);
    let d = &Details::new(st, e);
    let ctx = ui.ctx().clone();
    let (rect, _) = ui.allocate_exact_size(size, Sense::hover());
    let id = egui::Id::unique(("media tile", item));
    let resp = ui.interact(rect, id, Sense::click_and_drag());
    let painter = ui.painter_at(rect.expand(2.0));
    let picked = panel.picked.contains(&item);
    let hot = resp.hovered() || resp.dragged();
    let picture = if list {
        let indent = if cell.part.is_some() { 14.0 } else { 0.0 };
        Rect::from_min_size(rect.min + vec2(2.0 + indent, 2.0), vec2(((ROW_H - 4.0) * 16.0 / 9.0).round(), ROW_H - 4.0))
    } else {
        Rect::from_min_size(rect.min, vec2(size.x, size.y - NAME_H))
    };
    let back = if picked { theme::faded(theme::CHOSEN, 0.55) } else if hot { theme::RAISED } else { theme::faded(theme::BAR, 0.6) };
    painter.rect_filled(rect, theme::ROUND, back);
    painter.rect_filled(picture, theme::ROUND, BACK);
    // Its color: around its name, more at the edge.
    if let Some(color) = d.color.map(crate::markers_ui::color_of) {
        let (band, edge) = if list {
            (rect.with_min_x(picture.right()), Rect::from_min_max(rect.min, pos2(rect.left() + 3.0, rect.bottom())))
        } else {
            let band = rect.with_min_y(picture.bottom());
            (band, Rect::from_min_max(band.min, pos2(band.left() + 3.0, band.bottom())))
        };
        painter.rect_filled(band, theme::ROUND, theme::faded(color, 0.2));
        painter.rect_filled(edge, 0.0, color);
    }

    // The picture under the mouse: from one end of the tile to the other, the whole span.
    let (from, to) = cell.span();
    let over = resp.hover_pos().filter(|p| picture.contains(*p) && to > from).map(|p| ((p.x - picture.left()) / picture.width()).clamp(0.0, 1.0));
    let skimmed = over.map(|x| from + (to - from).scale(f64::from((x * SKIM).floor() / SKIM)));
    let inside = painter.with_clip_rect(picture.intersect(ui.clip_rect()));
    let drawn = match (&d.video, &d.audio) {
        (Some(v), _) => paint_frame(&ctx, panel.thumbs(), &inside, picture, v, skimmed.unwrap_or(cell.poster())),
        (None, Some(a)) => match waves::get(&ctx, a) {
            Some(wave) => {
                waves::paint(&inside, picture.shrink2(vec2(2.0, 5.0)), &wave, (from.seconds(), to.seconds()), theme::AUDIO);
                true
            }
            None => false,
        },
        _ => false,
    };
    if !drawn {
        let color = if e.kind == Kind::Offline { theme::BAD } else { theme::FAINT };
        painter.text(picture.center(), Align2::CENTER_CENTER, icon(e.kind), theme::font(picture.height() * 0.34), color);
    }
    // Between the in and out points: what will be placed.
    if let (None, Some((a, b)), Some(d)) = (cell.part, e.marks, e.length) {
        let x = |t: Time| picture.left() + picture.width() * (t.seconds() / d.seconds().max(1e-9)).clamp(0.0, 1.0) as f32;
        let dark = Color32::from_black_alpha(130);
        inside.rect_filled(Rect::from_min_max(picture.min, pos2(x(a), picture.bottom())), 0.0, dark);
        inside.rect_filled(Rect::from_min_max(pos2(x(b), picture.top()), picture.max), 0.0, dark);
        inside.rect_filled(Rect::from_min_max(pos2(x(a), picture.bottom() - 3.0), pos2(x(b).max(x(a) + 2.0), picture.bottom())), 0.0, MARK);
    }
    // Its proxy: a bar that fills while it is made.
    if let (None, Some(Status::Making(p))) = (cell.part, &d.proxy) {
        let bar = Rect::from_min_max(pos2(picture.left(), picture.bottom() - 3.0), picture.max);
        inside.rect_filled(bar, 0.0, Color32::from_black_alpha(170));
        inside.rect_filled(Rect::from_min_max(bar.min, pos2(bar.left() + bar.width() * p.progress(), bar.bottom())), 0.0, theme::ACCENT);
    }
    if let Some(x) = over {
        inside.vline((picture.left() + x * picture.width()).round(), picture.y_range(), Stroke::new(1.5, Color32::WHITE));
    }

    // Badges.
    let length = match (cell.part, e.marks) {
        (Some(p), _) => Some(p.end - p.start),
        (None, Some((a, b))) if e.length.is_some() => Some(b - a),
        _ => e.length,
    };
    let time = skimmed.map(|t| length_text(t - from)).or(length.map(length_text));
    let mut fold = Rect::NOTHING;
    if !list {
        if let Some(text) = &time {
            theme::badge(&painter, picture.right_bottom() - vec2(3.0, 4.0), Align2::RIGHT_BOTTOM, text, if skimmed.is_some() { MARK } else { theme::BRIGHT });
        }
        if cell.part.is_some() {
            theme::badge(&painter, picture.min + vec2(3.0, 3.0), Align2::LEFT_TOP, icons::SCISSORS, MARK);
        } else if e.kind != Kind::Video && drawn {
            theme::badge(&painter, picture.min + vec2(3.0, 3.0), Align2::LEFT_TOP, icon(e.kind), theme::BRIGHT);
        }
        if cell.part.is_none() && e.uses > 0 {
            theme::badge(&painter, picture.right_top() + vec2(-3.0, 3.0), Align2::RIGHT_TOP, &format!("×{}", e.uses), USED);
        }
        if cell.part.is_none() && !e.parts.is_empty() {
            let arrow = if panel.folded.contains(&e.id) { icons::CHEVRON_RIGHT } else { icons::CHEVRON_DOWN };
            fold = theme::badge(&painter, picture.left_bottom() + vec2(3.0, -4.0), Align2::LEFT_BOTTOM, &format!("{arrow} {}", e.parts.len()), MARK);
        }
    }

    // Its name (being changed: a text field).
    let text_left = if list { picture.right() + 7.0 } else if d.color.is_some() { rect.left() + 7.0 } else { rect.left() + 3.0 };
    let noted = cell.part.is_none() && !d.note.is_empty();
    let sign = if noted { 14.0 } else { 0.0 };
    let name_rect = if list { Rect::from_min_max(pos2(text_left, rect.top() + 2.0), pos2(rect.right() - 58.0, rect.top() + 19.0)) } else { Rect::from_min_max(pos2(text_left, picture.bottom()), rect.max - vec2(3.0, 0.0)) };
    if let Some(r) = panel.renaming.as_mut().filter(|r| r.item == item) {
        let field = ui.put(name_rect, egui::TextEdit::singleline(&mut r.text).font(theme::font(theme::SMALL)).margin(vec2(2.0, 0.0)));
        if !r.focused {
            r.focused = true;
            field.request_focus();
        } else if field.lost_focus() {
            if !ui.input(|i| i.key_pressed(egui::Key::Escape)) && !r.text.trim().is_empty() {
                actions.push(Action::Rename(item, r.text.trim().to_owned()));
            }
            panel.renaming = None;
        }
    } else {
        let color = if e.kind == Kind::Offline { theme::BAD } else if picked || hot { theme::BRIGHT } else { theme::TEXT };
        let name = theme::cut(&painter, cell.name(), theme::font(if list { 12.5 } else { theme::SMALL }), color, name_rect.width() - sign);
        let after = if list { name_rect.left() + name.size().x + 4.0 } else { name_rect.right() - 11.0 };
        painter.galley(name_rect.min + vec2(0.0, 1.0), name, color);
        if noted {
            painter.text(pos2(after, name_rect.min.y + 8.5), Align2::LEFT_CENTER, icons::NOTE, theme::font(11.0), theme::MARK);
        }
    }
    if list {
        let about = match cell.part {
            Some(_) => icons::with(icons::SCISSORS, e.name),
            None => {
                let uses = if e.uses > 0 { format!("×{}", e.uses) } else { String::new() };
                let tags = if d.tags.is_empty() { String::new() } else { icons::with(icons::TAG, &d.tags) };
                icons::with(icon(e.kind), [d.about.clone(), uses, tags].into_iter().filter(|t| !t.is_empty()).collect::<Vec<_>>().join(" · "))
            }
        };
        painter.galley(pos2(text_left, rect.top() + 18.0), theme::cut(&painter, &about, theme::font(theme::TINY), theme::DIM, rect.right() - text_left - 58.0), theme::DIM);
        let right = pos2(rect.right() - 5.0, rect.top() + 4.0);
        if let Some(text) = &time {
            painter.text(right, Align2::RIGHT_TOP, text, theme::digits(theme::SMALL), if skimmed.is_some() || e.marks.is_some() && cell.part.is_none() { MARK } else { theme::DIM });
        }
        if cell.part.is_none() && !e.parts.is_empty() {
            let arrow = if panel.folded.contains(&e.id) { icons::CHEVRON_RIGHT } else { icons::CHEVRON_DOWN };
            fold = theme::badge(&painter, pos2(rect.right() - 3.0, rect.bottom() - 2.0), Align2::RIGHT_BOTTOM, &format!("{arrow} {}", e.parts.len()), MARK);
        }
    }
    let border = if open == Some(item) { Some(MARK) } else if picked { Some(PICKED) } else if hot { Some(theme::FAINT) } else { None };
    if let Some(color) = border {
        painter.rect_stroke(rect, theme::ROUND, Stroke::new(if picked || open == Some(item) { 1.5 } else { 1.0 }, color), StrokeKind::Inside);
    }

    // Gestures.
    let several: Vec<Item> = if picked { cells.iter().map(Cell::item).filter(|i| panel.picked.contains(i)).collect() } else { vec![item] };
    if resp.dragged() {
        let list: Vec<(String, Piece)> = if picked { cells.iter().filter(|c| panel.picked.contains(&c.item())).map(|c| (c.name().to_owned(), c.piece())).collect() } else { vec![(cell.name().to_owned(), cell.piece())] };
        resp.dnd_set_drag_payload(Payload::Media(list));
        let text = if several.len() > 1 { trn!("{n} media", "{n} media", several.len()) } else { icons::with(if cell.part.is_some() { icons::SCISSORS } else { icon(e.kind) }, cell.name()) };
        drag_label(&ctx, &text);
        return;
    }
    let on_fold = resp.interact_pointer_pos().is_some_and(|p| fold.contains(p));
    if resp.clicked() && on_fold {
        actions.push(Action::Fold(e.id));
    } else if resp.double_clicked() && !on_fold && e.kind == Kind::Timeline && cell.part.is_none() {
        actions.push(Action::OpenTimeline(e.id));
    } else if resp.double_clicked() && !on_fold {
        actions.push(Action::Place(vec![item], Where::Cursor));
    } else if resp.clicked() {
        let m = ui.input(|i| i.modifiers);
        actions.push(Action::Pick(item, m));
        if !m.command && !m.shift && e.kind != Kind::Timeline {
            actions.push(Action::Open(item));
        }
    }
    if resp.secondary_clicked() && !picked {
        actions.push(Action::Pick(item, egui::Modifiers::NONE));
    }
    resp.context_menu(|ui| menu(ui, &st.doc.project, &mut panel.drafts, cell, d, &several, actions));
    // Not over the picture: it would hide the tiles around while skimming through.
    if over.is_some() {
        return;
    }
    resp.on_hover_ui(|ui| {
        ui.set_max_width(360.0);
        ui.label(theme::strong(cell.name()));
        if cell.part.is_some() {
            ui.label(tr!("Part of “{name}”", name = e.name));
        }
        if !d.about.is_empty() {
            ui.label(RichText::new(&d.about).color(if e.kind == Kind::Offline { theme::BAD } else { theme::DIM }));
        }
        if e.kind == Kind::Video && d.audio.is_none() {
            ui.label(RichText::new(tr!("Without sound")).color(theme::DIM));
        }
        if cell.part.is_none() {
            ui.label(RichText::new(if e.uses == 0 { tr!("Not on the timeline yet").to_owned() } else { trn!("{n} time on the timeline", "{n} times on the timeline", e.uses) }).color(USED));
        }
        if cell.part.is_none() {
            let place = [(icons::TAG, Some(d.tags.as_str()).filter(|t| !t.is_empty())), (icons::FOLDER, d.folder.as_deref())];
            for (icon, text) in place {
                if let Some(text) = text {
                    ui.label(icons::with(icon, text));
                }
            }
        }
        if noted {
            ui.label(RichText::new(icons::with(icons::NOTE, &d.note)).color(theme::MARK));
        }
        if let (None, Some(status)) = (cell.part, &d.proxy) {
            let (w, h) = match status {
                Status::Making(p) | Status::Ready(p) => p.size(),
                _ => (0, 0),
            };
            match status {
                Status::Looking | Status::None => {}
                Status::Waiting => drop(ui.label(theme::note(tr!("Its proxy will be made after the others")))),
                Status::Making(p) => drop(ui.label(theme::note(tr!("Its proxy is being made: {percent}%", percent = (p.progress() * 100.0) as u32)))),
                Status::Ready(p) => drop(ui.label(theme::note(tr!("Proxy: {width}×{height}, {mb} MB", width = w, height = h, mb = p.bytes() >> 20)))),
                Status::Failed(e) => drop(ui.label(theme::warning(tr!("No proxy: {error}", error = e)))),
            }
        }
        if let Some(p) = &d.path {
            ui.label(theme::note(p.display().to_string()));
        }
    });
}

fn menu(ui: &mut egui::Ui, project: &Project, drafts: &mut labels_ui::Drafts, cell: Cell, d: &Details, several: &[Item], actions: &mut Vec<Action>) {
    let (item, e) = (cell.item(), cell.entry);
    let media = cell.part.is_none();
    let mut push = |ui: &mut egui::Ui, on: bool, text: &str, action: &dyn Fn() -> Action| {
        if on && ui.button(text).clicked() {
            actions.push(action());
            ui.close();
        }
    };
    let one = several.len() == 1;
    push(ui, one && media && e.kind == Kind::Timeline, tr!("Open this timeline"), &|| Action::OpenTimeline(e.id));
    push(ui, one, tr!("Look and trim"), &|| Action::Open(item));
    push(ui, true, tr!("Place at the cursor"), &|| Action::Place(several.to_vec(), Where::Cursor));
    push(ui, true, tr!("Insert at the cursor, pushing what follows"), &|| Action::Place(several.to_vec(), Where::Insert));
    push(ui, true, tr!("Place after the last clip"), &|| Action::Place(several.to_vec(), Where::End));
    push(ui, one && media && e.marks.is_some(), tr!("Place all of it, ignoring the in and out points"), &|| Action::PlaceWhole(e.id));
    push(ui, one && media && e.parts.len() > 1, tr!("Place all its parts, one after another"), &|| Action::PlaceParts(e.id));
    if one {
        ui.separator();
    }
    let recordings = || -> Vec<Id> { several.iter().filter_map(|i| if let Item::Media(id) = i { Some(*id) } else { None }).collect() };
    push(ui, media && d.recording, tr!("Find the best moments…"), &|| Action::Highlights(recordings()));
    let mut together = false;
    if d.audio.is_some() && recordings().len() > 1 && ui.button(tr!("Create a multicam timeline")).on_hover_text(tr!("A new timeline with a track for each camera, in time with each other: their sounds are compared. A recorder can be one of them")).clicked() {
        together = true;
        ui.close();
    }
    let numbered = e.media.reading.pictures.is_some();
    push(ui, one && media && numbered, tr!("Read as a photo"), &|| Action::AsPhoto(e.id));
    let photo = one && media && !numbered && e.kind == Kind::Image && d.path.as_deref().is_some_and(rveg_media::numbered::has_number);
    push(ui, photo, tr!("Read as one video, with those numbered like it"), &|| Action::AsVideo(e.id));
    push(ui, one && media && e.kind == Kind::Video, tr!("Find the shots (a part for each)"), &|| Action::Shots(e.id));
    match d.proxy.as_ref().filter(|_| one && media) {
        Some(Status::None | Status::Failed(_)) => push(ui, true, tr!("Make a proxy"), &|| Action::MakeProxy(e.id)),
        Some(Status::Waiting | Status::Making(_)) => push(ui, true, tr!("Stop making its proxy"), &|| Action::DeleteProxy(e.id)),
        Some(Status::Ready(_)) => push(ui, true, tr!("Delete its proxy"), &|| Action::DeleteProxy(e.id)),
        _ => {}
    }
    push(ui, one && media && e.marks.is_some(), tr!("Clear the in and out points"), &|| Action::ClearMarks(e.id));
    push(ui, one, tr!("Rename"), &|| Action::StartRenaming(item));
    push(ui, one && media && e.uses > 0, tr!("Show it on the timeline"), &|| Action::ShowUses(e.id));
    if let (true, Some(path)) = (one && media, &d.path) {
        push(ui, true, tr!("Replace the file…"), &|| Action::Replace(e.id));
        push(ui, path.exists(), tr!("Show in File Explorer"), &|| Action::Explorer(path.clone()));
    }
    ui.separator();
    // The parts of a media have its labels.
    let mut label = None;
    if media {
        label = labels_ui::menu(ui, project, drafts, &recordings());
        ui.separator();
    }
    push(ui, true, if media { tr!("Remove from project") } else { tr!("Remove this part") }, &|| Action::Remove(several.to_vec(), false));
    push(ui, one && media && e.uses > 0, tr!("Remove with its clips on the timeline"), &|| Action::Remove(vec![item], true));
    if together {
        actions.push(Action::Multicam(recordings()));
    }
    actions.extend(label.map(|l| Action::Label(recordings(), l)));
}

fn pick_only(st: &mut State, item: Item) {
    st.media.picked = vec![item];
    st.selected_media = describe(&st.doc.project, item).map(|d| d.0);
    st.selection.clear();
    st.selected_track = None;
}

fn act(ctx: &egui::Context, st: &mut State, action: Action, order: &[Item]) {
    match action {
        Action::Pick(item, m) if m.command && !m.shift => {
            let picked = &mut st.media.picked;
            match picked.iter().position(|i| *i == item) {
                Some(i) => drop(picked.remove(i)),
                None => picked.push(item),
            }
            let last = picked.last().and_then(|i| describe(&st.doc.project, *i)).map(|d| d.0);
            st.selected_media = last;
            st.selection.clear();
        }
        Action::Pick(item, m) if m.shift => {
            let at = |i: Item| order.iter().position(|o| *o == i);
            match (st.media.picked.first().and_then(|f| at(*f)), at(item)) {
                (Some(a), Some(b)) => {
                    // The first one stays the start of the next range.
                    let mut range: Vec<Item> = order[a.min(b)..=a.max(b)].to_vec();
                    if a > b {
                        range.reverse();
                    }
                    st.media.picked = range;
                    st.selected_media = describe(&st.doc.project, item).map(|d| d.0);
                    st.selection.clear();
                }
                _ => pick_only(st, item),
            }
        }
        Action::Pick(item, _) => {
            // The track aimed at stays chosen: what is placed next goes there.
            let track = st.selected_track;
            pick_only(st, item);
            st.selected_track = track;
        }
        Action::Open(item) => source_viewer::open(st, item),
        Action::OpenTimeline(id) => crate::timelines_ui::open(st, id),
        Action::Place(items, to) => {
            let list: Vec<Piece> = items.iter().filter_map(|i| piece_of(st, *i)).collect();
            place(st, &list, to);
            st.source.shown = false;
        }
        Action::PlaceWhole(id) => place(st, &[Piece::whole(id)], Where::Cursor),
        Action::PlaceParts(id) => {
            let parts = st.doc.project.media_item(id).map(|m| m.parts.clone()).unwrap_or_default();
            let list: Vec<Piece> = parts.iter().map(|p| Piece::of(id, Some((p.start, p.end)))).collect();
            place(st, &list, Where::Cursor);
        }
        Action::Fold(id) => {
            if !st.media.folded.remove(&id) {
                st.media.folded.insert(id);
            }
        }
        Action::StartRenaming(item) => {
            if let Some((_, text)) = describe(&st.doc.project, item) {
                st.media.renaming = Some(Renaming { item, text, focused: false });
            }
        }
        Action::Rename(item, name) => {
            st.doc.edit(n_("Rename media"), |p| match item {
                Item::Media(id) => {
                    if let Some(m) = p.media.iter_mut().find(|m| m.id == id) {
                        m.name = name;
                    }
                }
                Item::Part(id) => {
                    if let Some(part) = pieces::part_mut(p, id) {
                        part.name = name;
                    }
                }
            });
        }
        Action::Explorer(path) => {
            crate::outside::show_in_explorer(&path);
        }
        Action::ShowUses(id) => show_uses(st, id),
        Action::Replace(id) => pick_file(st, id),
        Action::Shots(id) => find_shots(st, ctx, id),
        Action::Highlights(media) => crate::highlights_ui::find(st, &media),
        Action::Multicam(media) => crate::align_ui::multicam(st, &media),
        Action::MakeProxy(id) => st.proxies.ask(&st.rt, id),
        Action::DeleteProxy(id) => st.proxies.delete(&st.rt, id),
        Action::AsVideo(id) => crate::series_ui::as_video(st, id),
        Action::AsPhoto(id) => crate::series_ui::as_photo(st, id),
        Action::ClearMarks(id) => drop(st.marks.remove(&id)),
        Action::Remove(items, clips) => remove(st, &items, clips),
        Action::Label(media, label) => labels_ui::apply(st, &media, label),
    }
}

/// Keeps a new part, and shows it in the panel.
pub fn keep_part(st: &mut State, media: Id, range: (Time, Time)) -> Option<Id> {
    let taken: HashSet<&str> = st.doc.project.media.iter().flat_map(|m| &m.parts).map(|p| p.name.as_str()).collect();
    let name = (1..).map(|n| tr!("Part {n}", n = n)).find(|n| !taken.contains(n.as_str()))?;
    let mut id = None;
    st.doc.edit(n_("Keep a part"), |p| id = pieces::keep(p, media, range, &name));
    st.media.folded.remove(&media);
    st.media.reveal = id.map(Item::Part);
    st.status = tr!("“{name}” kept: it is under its media, ready to be placed", name = name);
    id
}

/// For captures: looks for the shots of a media.
pub fn capture_shots(st: &mut State, ctx: &egui::Context, media: Id) {
    find_shots(st, ctx, media);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn whatever_can_be_imported_can_go_in_a_template() {
        use crate::app::{AUDIO_EXT, IMAGE_EXT, VIDEO_EXT};
        let numbered = rveg_media::numbered::EXTENSIONS;
        let lost: Vec<_> = VIDEO_EXT.iter().chain(&IMAGE_EXT).chain(&AUDIO_EXT).chain(&numbered).filter(|e| !rveg_engine::template::may_bring(e)).collect();
        assert!(lost.is_empty(), "{lost:?}");
    }
    use rveg_core::FrameRate;
    use rveg_engine::{Document, ProjectSettings};

    fn s(x: f64) -> Time {
        Time::from_seconds(x)
    }

    /// A sound of 4 s in the project.
    fn state() -> (State, Id) {
        let mut p = Project::new(ProjectSettings { frame_rate: FrameRate::FPS_25, ..Default::default() });
        let sound = rveg_audio::sounds::library().into_iter().find(|s| s.id == "sfx.whip").expect("whip");
        let id = p.add_media("Whip", MediaSource::AudioGenerator { generator: sound.generator });
        let mut st = State::new(Document::new(p));
        st.sync_runtime();
        (st, id)
    }

    #[test]
    fn pieces_follow_one_another_and_leave_the_music_alone() {
        let (mut st, id) = state();
        let length = st.rt.duration(id).unwrap();
        let piece = Piece::of(id, Some((s(0.0), s(0.2))));
        // A music under the whole project, on the first audio track.
        let rt = st.rt.clone();
        st.doc.edit("Music", |p| drop(pieces::place(p, &rt, &Piece::whole(id), s(1.0), 0, 0)));
        st.set_cursor(s(1.0));
        place(&mut st, &[piece, piece], Where::Cursor);
        assert_eq!(st.doc.project.audio_tracks.len(), 2, "beside what is already there");
        let starts: Vec<Time> = st.doc.project.audio_tracks[1].events.iter().map(|e| e.start).collect();
        assert_eq!((starts, st.cursor, st.selection.len()), (vec![s(1.0), s(1.2)], s(1.4), 2));
        // Inserted: what is there makes room.
        st.set_cursor(s(1.0));
        place(&mut st, &[piece], Where::Insert);
        assert_eq!(st.doc.project.audio_tracks[0].events.iter().map(|e| e.start).collect::<Vec<_>>(), [s(1.0), s(1.2)]);
        // After the last clip.
        place(&mut st, &[piece], Where::End);
        assert_eq!(st.doc.project.audio_tracks[0].events.last().unwrap().start, s(1.2) + length);
        assert_eq!(st.doc.undo().as_deref(), Some("Add media"));
    }

    #[test]
    fn a_used_media_only_goes_with_its_clips() {
        let (mut st, id) = state();
        st.set_cursor(s(0.0));
        place(&mut st, &[Piece::whole(id)], Where::Cursor);
        let part = keep_part(&mut st, id, (s(0.0), s(0.1))).unwrap();
        assert_eq!(describe(&st.doc.project, Item::Part(part)).map(|d| d.0), Some(id));
        assert_eq!(piece_of(&st, Item::Part(part)).unwrap().range, Some((s(0.0), s(0.1))));
        remove(&mut st, &[Item::Media(id)], false);
        assert_eq!(st.doc.project.media.len(), 1);
        remove(&mut st, &[Item::Part(part)], false);
        assert!(st.doc.project.media[0].parts.is_empty());
        st.marks.insert(id, (s(0.0), s(0.1)));
        remove(&mut st, &[Item::Media(id)], true);
        assert!(st.doc.project.media.is_empty() && st.doc.project.audio_tracks[0].events.is_empty());
        poll(&mut st, &egui::Context::default());
        assert!(st.marks.is_empty(), "its in and out points go with it");
    }

    #[test]
    fn files_not_found_are_found_together_and_folders_are_opened() {
        let dir = std::env::temp_dir().join(format!("rustyveg-media-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("more")).unwrap();
        let clip = rveg_audio::source::sfx::impact(48_000, 0.3, 3);
        let bytes = rveg_audio::wav::encode_wav16(&clip.data, clip.sample_rate);
        for f in ["b.wav", "a.wav", "more/c.WAV", "notes.txt"] {
            std::fs::write(dir.join(f), &bytes).unwrap();
        }
        let files = with_folders(vec![PathBuf::from("Z:/alone.wav"), dir.clone()]);
        assert_eq!(files.iter().map(|f| f.0.file_name().unwrap().to_string_lossy().into_owned()).collect::<Vec<_>>(), ["alone.wav", "a.wav", "b.wav", "c.WAV"]);
        let top = dir.file_name().unwrap().to_string_lossy().into_owned();
        assert_eq!(files.iter().map(|f| f.1.clone()).collect::<Vec<_>>(), [vec![], vec![top.clone()], vec![top.clone()], vec![top, "more".into()]]);
        let mut p = Project::new(ProjectSettings::default());
        let a = p.add_media("a.wav", MediaSource::File { path: "Z:/lost/a.wav".into() });
        let b = p.add_media("My sound", MediaSource::File { path: "Z:/lost/b.wav".into() });
        let c = p.add_media("c", MediaSource::File { path: "Z:/lost/gone.wav".into() });
        let d = p.add_media("d", MediaSource::File { path: "Z:/lost/more/C.wav".into() });
        let e = p.add_media("e", MediaSource::File { path: "a".into() });
        let mut st = State::new(Document::new(p));
        replace_file(&mut st, a, &dir.join("a.wav"));
        st.sync_runtime();
        assert!(!st.rt.is_offline(a) && !st.rt.is_offline(b) && st.rt.is_offline(c));
        assert!(!st.rt.is_offline(d) && !st.rt.is_offline(e), "in a folder there, and written without its extension");
        assert_eq!(st.doc.project.media[1].name, "My sound");
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
