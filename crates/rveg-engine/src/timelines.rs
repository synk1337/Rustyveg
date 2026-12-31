//! Several timelines in a project, and timelines inside timelines.
//!
//! The project itself holds the timeline that is open: everything that edits, draws or plays the
//! project goes on without knowing that there are others. Those wait in [`Project::timelines`],
//! shared by the states of the history.
//!
//! Each timeline has its media ([`MediaSource::Timeline`]), which carries its name. Placed on
//! another timeline, it is a clip like any other: its speed, its frame, its effects, its
//! transitions ([`crate::nested`] gives its picture and its sound).

use std::collections::{HashMap, HashSet};

use rveg_core::{Envelope, Time, tr};

use crate::duck::{self, Duck};
use crate::{buses, cameras};
use crate::edit::{self, Kind};
use crate::model::{Around, AudioEvent, AudioTrack, BlendMode, Bus, Id, MediaItem, MediaSource, Project, Sent, Shared, Takes, Timeline, VideoEvent, VideoTrack};
use crate::runtime::Runtime;
use crate::takes;

/// Timelines one inside another, at most.
pub const DEEPEST: usize = 8;

/// What a timeline plays.
#[derive(Copy, Clone, Debug)]
pub struct Tracks<'a> {
    /// `None`: the only one of the project.
    pub media: Option<Id>,
    pub video: &'a [VideoTrack],
    pub audio: &'a [AudioTrack],
}

impl<'a> Tracks<'a> {
    /// The media of its clips, as many times as they are there; those of their other takes too.
    pub fn plays(self) -> impl Iterator<Item = Id> + 'a {
        let video = self.video.iter().flat_map(|t| &t.events).flat_map(VideoEvent::every_media);
        video.chain(self.audio.iter().flat_map(|t| &t.events).flat_map(AudioEvent::every_media))
    }

    /// Where its last clip ends.
    pub fn end(self) -> Time {
        let video = self.video.iter().flat_map(|t| &t.events).map(|e| e.end());
        video.chain(self.audio.iter().flat_map(|t| &t.events).map(|e| e.end())).max().unwrap_or(Time::ZERO)
    }
}

impl Project {
    /// Every timeline, the one open first.
    pub fn each_timeline(&self) -> impl Iterator<Item = Tracks<'_>> {
        let open = Tracks { media: self.open_timeline, video: &self.video_tracks, audio: &self.audio_tracks };
        std::iter::once(open).chain(self.timelines.iter().map(|t| Tracks { media: Some(t.media), video: &t.video_tracks, audio: &t.audio_tracks }))
    }

    /// The timeline of media `id`.
    pub fn timeline(&self, id: Id) -> Option<Tracks<'_>> {
        self.each_timeline().find(|t| t.media == Some(id))
    }

    pub fn is_timeline(&self, media: Id) -> bool {
        self.media_item(media).is_some_and(|m| m.source == MediaSource::Timeline)
    }

    /// The timelines, in the order of their media: their media and their names. None: there is only
    /// one.
    pub fn timeline_names(&self) -> Vec<(Id, &str)> {
        self.media.iter().filter(|m| m.source == MediaSource::Timeline).map(|m| (m.id, m.name.as_str())).collect()
    }

    /// Every media that timeline `id` shows, those of the timelines inside it too.
    pub fn shown_in(&self, id: Option<Id>) -> HashSet<Id> {
        let mut seen = HashSet::new();
        let mut todo: Vec<Tracks> = self.each_timeline().filter(|t| t.media == id).collect();
        while let Some(t) = todo.pop() {
            for media in t.plays() {
                if seen.insert(media) {
                    todo.extend(self.timeline(media));
                }
            }
        }
        seen
    }

    /// How many timelines there are one inside another from `id` down, itself included; `None`: one
    /// of them goes round in circles.
    fn depth(&self, id: Option<Id>, above: &mut Vec<Option<Id>>) -> Option<usize> {
        if above.contains(&id) {
            return None;
        }
        above.push(id);
        let inside: HashSet<Id> = self.each_timeline().filter(|t| t.media == id).flat_map(Tracks::plays).filter(|m| self.timeline(*m).is_some()).collect();
        let deepest = inside.into_iter().try_fold(0, |most: usize, m| self.depth(Some(m), above).map(|d| most.max(d)));
        above.pop();
        deepest.map(|d| d + 1)
    }

    /// Whether `media` can be placed on the timeline that is open: a timeline cannot be inside
    /// itself, whatever is between them.
    pub fn can_place(&self, media: Id) -> bool {
        if self.timeline(media).is_none() {
            return true;
        }
        let round = Some(media) == self.open_timeline || self.open_timeline.is_some_and(|open| self.shown_in(Some(media)).contains(&open));
        !round && self.depth(Some(media), &mut Vec::new()).is_some_and(|d| d + self.above(self.open_timeline, 0) <= DEEPEST)
    }

    /// How many timelines there are one inside another from the outermost down to `id`.
    fn above(&self, id: Option<Id>, from: usize) -> usize {
        let Some(media) = id.filter(|_| from < DEEPEST) else { return 1 };
        1 + self.each_timeline().filter(|t| t.plays().any(|m| m == media)).map(|t| self.above(t.media, from + 1)).max().unwrap_or(0)
    }

    /// `change` on each timeline in turn, as if it were the one open.
    pub(crate) fn each_timeline_mut(&mut self, change: impl FnMut(&mut Project)) {
        self.timelines_mut(|_| true, change);
    }

    /// The same, for those among the others that `some` picks; the one open always.
    pub(crate) fn timelines_mut(&mut self, some: impl Fn(Tracks) -> bool, mut change: impl FnMut(&mut Project)) {
        change(self);
        let Some(open) = self.open_timeline else { return };
        for i in 0..self.timelines.len() {
            let kept = self.put_away(open);
            let t = &self.timelines[i];
            let media = t.media;
            if !some(Tracks { media: Some(media), video: &t.video_tracks, audio: &t.audio_tracks }) {
                continue;
            }
            // Its place is held meanwhile.
            let t = std::mem::replace(&mut self.timelines[i], Shared::new(kept)).take();
            self.put_back(t);
            change(self);
            let done = self.put_away(media);
            let kept = std::mem::replace(&mut self.timelines[i], Shared::new(done)).take();
            self.put_back(kept);
        }
    }

    /// Puts right what does not hold together between the timelines and their media, in a project
    /// that was damaged. Returns how many things were.
    pub(crate) fn repair_timelines(&mut self) -> usize {
        let mut n = 0;
        let mut seen: HashSet<Id> = HashSet::new();
        if self.open_timeline.is_some_and(|id| !self.is_timeline(id)) || (self.open_timeline.is_none() && !self.timelines.is_empty()) {
            self.open_timeline = None;
            named(self);
            n += 1;
        }
        seen.extend(self.open_timeline);
        for i in 0..self.timelines.len() {
            let media = self.timelines[i].media;
            if !self.is_timeline(media) || !seen.insert(media) {
                let name = free_name(self);
                let id = self.add_media(&name, MediaSource::Timeline);
                self.timelines[i].make_mut().media = id;
                seen.insert(id);
                n += 1;
            }
        }
        for m in self.media.iter_mut().filter(|m| m.source == MediaSource::Timeline && !seen.contains(&m.id)) {
            // Gone: its clips stay, as those of a file to be found again.
            m.source = MediaSource::File { path: Default::default() };
            n += 1;
        }
        // One that would show itself: without the clips that do.
        for media in self.each_timeline().filter_map(|t| t.media).collect::<Vec<_>>() {
            let Some(t) = self.timeline(media) else { continue };
            let inside: HashSet<Id> = t.plays().filter(|m| self.timeline(*m).is_some()).collect();
            let round: Vec<Id> = inside.into_iter().filter(|m| *m == media || self.shown_in(Some(*m)).contains(&media)).collect();
            if round.is_empty() {
                continue;
            }
            n += round.len();
            if self.open_timeline == Some(media) {
                without(&mut self.video_tracks, &mut self.audio_tracks, |m| round.contains(&m));
            } else if let Some(t) = self.timelines.iter_mut().find(|t| t.media == media) {
                let t = t.make_mut();
                without(&mut t.video_tracks, &mut t.audio_tracks, |m| round.contains(&m));
            }
        }
        n
    }

    /// What is wrong with the timelines, for [`Project::validate`].
    pub(crate) fn timeline_errors(&self) -> Vec<String> {
        let mut errors = Vec::new();
        let mut seen = HashSet::new();
        for t in self.each_timeline() {
            let known = match t.media {
                Some(id) => self.is_timeline(id) && seen.insert(id),
                None => self.timelines.is_empty(),
            };
            if !known {
                errors.push(tr!("timeline {id}: its media is missing", id = t.media.map_or(0, |id| id.0)));
            }
            if self.depth(t.media, &mut Vec::new()).is_none() {
                errors.push(tr!("timeline {id}: it is inside itself", id = t.media.map_or(0, |id| id.0)));
            }
        }
        for (id, name) in self.timeline_names() {
            if !seen.contains(&id) {
                errors.push(tr!("media “{name}”: its timeline is missing", name = name));
            }
        }
        errors
    }

    /// The timeline that is open, taken out of the project.
    fn put_away(&mut self, media: Id) -> Timeline {
        use std::mem::{replace, take};
        Timeline {
            media,
            width: self.settings.width,
            height: self.settings.height,
            motion_blur: self.settings.motion_blur,
            video_tracks: take(&mut self.video_tracks),
            audio_tracks: take(&mut self.audio_tracks),
            buses: take(&mut self.buses),
            video_output_fx: take(&mut self.video_output_fx),
            video_output_grade: take(&mut self.video_output_grade),
            master_fx: take(&mut self.master_fx),
            master_volume_db: replace(&mut self.master_volume_db, 0.0.into()),
            show_master: take(&mut self.show_master),
            loudness: self.loudness.take(),
            markers: take(&mut self.markers),
            folders: take(&mut self.folders),
        }
    }

    fn put_back(&mut self, t: Timeline) {
        let Timeline { media, width, height, motion_blur, video_tracks, audio_tracks, buses, video_output_fx, video_output_grade, master_fx, master_volume_db, show_master, loudness, markers, folders } = t;
        (self.settings.width, self.settings.height, self.settings.motion_blur) = (width, height, motion_blur);
        (self.video_tracks, self.audio_tracks, self.markers, self.folders) = (video_tracks, audio_tracks, markers, folders);
        self.buses = buses;
        (self.video_output_fx, self.video_output_grade) = (video_output_fx, video_output_grade);
        (self.master_fx, self.master_volume_db, self.show_master, self.loudness) = (master_fx, master_volume_db, show_master, loudness);
        self.open_timeline = Some(media);
    }

    /// Opens the timeline of `media`; the one that was goes among the others. `false`: there is no
    /// such timeline, or it is the one open. For the editor: [`Document::go_to`](crate::Document::go_to).
    pub(crate) fn go_to(&mut self, media: Id) -> bool {
        let (Some(open), Some(i)) = (self.open_timeline, self.timelines.iter().position(|t| t.media == media)) else { return false };
        let next = self.timelines.remove(i).take();
        let now = self.put_away(open);
        self.timelines.insert(i, Shared::new(now));
        self.put_back(next);
        true
    }

    /// The project as it is when only timeline `media` is wanted, and what it shows: its content is
    /// `t`, that of the timeline.
    pub(crate) fn alone(&self, t: &Timeline, media: Vec<crate::model::MediaItem>) -> Project {
        let mut p = Project { settings: self.settings.clone(), media, next_id: self.next_id, ..Project::default() };
        p.put_back(t.clone());
        p
    }

    /// The timeline of `media` as it would be put away: the one open too.
    pub(crate) fn content_of(&self, media: Id) -> Option<Shared<Timeline>> {
        if self.open_timeline == Some(media) {
            let mut p = self.clone();
            return Some(Shared::new(p.put_away(media)));
        }
        self.timelines.iter().find(|t| t.media == media).cloned()
    }
}

/// Takes away the clips of some media. A clip that has another take plays it.
fn without(video: &mut [VideoTrack], audio: &mut [AudioTrack], gone: impl Fn(Id) -> bool) {
    takes::without(video, audio, &gone);
    video.iter_mut().for_each(|t| t.events.retain(|e| !gone(e.media)));
    audio.iter_mut().for_each(|t| t.events.retain(|e| !gone(e.media)));
}

/// The timeline that is open has its media: it needs one as soon as there are others. Returns it.
fn named(p: &mut Project) -> Id {
    if let Some(open) = p.open_timeline {
        return open;
    }
    let id = p.add_media(tr!("Main timeline"), MediaSource::Timeline);
    p.open_timeline = Some(id);
    id
}

/// A name no timeline has yet.
pub fn free_name(p: &Project) -> String {
    let taken: HashSet<&str> = p.timeline_names().into_iter().map(|(_, name)| name).collect();
    let first = p.timeline_names().len().max(1) + 1;
    (first..).map(|n| tr!("Timeline {n}", n = n)).find(|name| !taken.contains(name.as_str())).unwrap_or_default()
}

/// A new timeline, empty, of the size of the one open. Returns its media.
pub fn add(p: &mut Project, name: &str) -> Id {
    named(p);
    let id = p.add_media(name, MediaSource::Timeline);
    let (video, audio) = (p.new_id(), p.new_id());
    let (width, height, motion_blur) = (p.settings.width, p.settings.height, p.settings.motion_blur);
    p.timelines.push(Shared::new(Timeline {
        media: id,
        width,
        height,
        motion_blur,
        video_tracks: vec![VideoTrack::new(video, &tr!("Video {n}", n = 1))],
        audio_tracks: vec![AudioTrack::new(audio, &tr!("Audio {n}", n = 1))],
        buses: Vec::new(),
        video_output_fx: Vec::new(),
        video_output_grade: None,
        master_fx: Vec::new(),
        master_volume_db: 0.0.into(),
        show_master: false,
        loudness: None,
        markers: Vec::new(),
        folders: Vec::new(),
    }));
    id
}

/// The settings of what goes down on the timeline that is open.
fn ducks_of(p: &mut Project) -> impl Iterator<Item = &mut Duck> {
    p.audio_tracks.iter_mut().map(|t| &mut t.duck).chain(p.buses.iter_mut().map(|b| &mut b.duck)).flatten()
}

/// New numbers for tracks, what is on them and their buses, where they are said and where they are referred to.
fn renumbered(p: &mut Project, video: &mut [VideoTrack], audio: &mut [AudioTrack], buses: &mut [Bus]) {
    let mut new: HashMap<Id, Id> = HashMap::new();
    let mut own = |id: &mut Id| *id = *new.entry(*id).or_insert_with(|| p.new_id());
    for t in video.iter_mut() {
        own(&mut t.id);
        for e in &mut t.events {
            own(&mut e.id);
            e.group.iter_mut().for_each(&mut own);
        }
    }
    for b in buses.iter_mut() {
        own(&mut b.id);
        b.bus.iter_mut().chain(b.sends.iter_mut().map(|s| &mut s.to)).for_each(&mut own);
    }
    for t in audio.iter_mut() {
        own(&mut t.id);
        t.bus.iter_mut().chain(t.sends.iter_mut().map(|s| &mut s.to)).for_each(&mut own);
        for e in &mut t.events {
            own(&mut e.id);
            e.group.iter_mut().for_each(&mut own);
        }
    }
    for m in video.iter_mut().filter_map(|t| t.matte.as_mut()) {
        own(&mut m.track);
    }
    for d in audio.iter_mut().map(|t| &mut t.duck).chain(buses.iter_mut().map(|b| &mut b.duck)).flatten() {
        d.ignored = d.ignored.iter().filter_map(|id| new.get(id)).copied().collect();
    }
}

/// A copy of timeline `media`, to try something else. Returns its media.
pub fn duplicate(p: &mut Project, media: Id, name: &str) -> Option<Id> {
    let mut copy = p.content_of(media)?.take();
    let source = p.media_item(media)?.clone();
    let id = p.add_media(name, MediaSource::Timeline);
    if let Some(m) = p.media.last_mut() {
        m.beats = source.beats;
    }
    copy.media = id;
    renumbered(p, &mut copy.video_tracks, &mut copy.audio_tracks, &mut copy.buses);
    copy.markers.iter_mut().for_each(|m| m.id = p.new_id());
    p.timelines.push(Shared::new(copy));
    Some(id)
}

/// The timeline open in `other`, an earlier state of the same project, beside those of `p`: with what
/// it plays, media that `p` lost since and timelines inside it, those of `p` being used where they are
/// still the same. `name`: that of each timeline, from the one it had. Returns its media.
pub fn bring(p: &mut Project, other: &Project, name: &dyn Fn(&str) -> String) -> Id {
    let mut other = other.clone();
    named(p);
    let open = named(&mut other);
    p.next_id = p.next_id.max(other.next_id);
    bring_one(p, &other, open, name, &mut HashMap::new())
}

/// `known`: the media of `other` already brought, and what they are in `p`.
fn bring_one(p: &mut Project, other: &Project, media: Id, name: &dyn Fn(&str) -> String, known: &mut HashMap<Id, Id>) -> Id {
    let of = |p: &Project, id: Id| p.content_of(id).map(Shared::take);
    let Some(mut t) = of(other, media) else { return media };
    let plays: HashSet<Id> = Tracks { media: Some(media), video: &t.video_tracks, audio: &t.audio_tracks }.plays().collect();
    let mut plays: Vec<Id> = plays.into_iter().filter(|id| !known.contains_key(id)).collect();
    plays.sort_unstable();
    for id in plays {
        let Some(item) = other.media_item(id) else { continue };
        let own = if item.source == MediaSource::Timeline {
            // The same, and all that is inside it too.
            let same = other.shown_in(Some(id)).into_iter().chain([id]).all(|m| match other.media_item(m) {
                Some(x) if x.source == MediaSource::Timeline => of(p, m) == of(other, m),
                Some(x) => p.media_item(m).is_some_and(|y| y.source == x.source),
                None => true,
            });
            if same { id } else { bring_one(p, other, id, name, known) }
        } else if p.media_item(id).is_some_and(|m| m.source == item.source) {
            id
        } else {
            let new = MediaItem { id: p.new_id(), folder: item.folder.filter(|f| p.media_folders.iter().any(|x| x.id == *f)), ..item.clone() };
            p.media.push(new);
            p.media[p.media.len() - 1].id
        };
        known.insert(id, own);
    }
    let was = other.media_item(media);
    let id = p.add_media(&name(was.map_or("", |m| m.name.as_str())), MediaSource::Timeline);
    if let (Some(m), Some(was)) = (p.media.last_mut(), was) {
        m.beats = was.beats.clone();
    }
    t.media = id;
    replace_media(&mut t.video_tracks, &mut t.audio_tracks, known);
    renumbered(p, &mut t.video_tracks, &mut t.audio_tracks, &mut t.buses);
    t.markers.iter_mut().for_each(|m| m.id = p.new_id());
    p.timelines.push(Shared::new(t));
    id
}

/// The project with the timeline of `media` open, to be looked at; as it is, if it has none.
pub fn seen_on(p: &Project, media: Id) -> std::borrow::Cow<'_, Project> {
    if p.open_timeline == Some(media) || !p.timelines.iter().any(|t| t.media == media) {
        return std::borrow::Cow::Borrowed(p);
    }
    let mut p = p.clone();
    p.go_to(media);
    std::borrow::Cow::Owned(p)
}

/// The media of `p` that `change` wants otherwise on the timeline that is open: those that other
/// timelines use too are copied first, and stay as they are there.
pub(crate) fn own_media(p: &mut Project, change: impl Fn(&MediaItem) -> bool) {
    let away = |p: &Project, id: Id| p.each_timeline().skip(1).any(|t| t.plays().any(|m| m == id));
    let here = |p: &Project, id: Id| p.each_timeline().take(1).any(|t| t.plays().any(|m| m == id));
    let shared: Vec<MediaItem> = p.media.iter().filter(|m| change(m) && away(p, m.id) && here(p, m.id)).cloned().collect();
    let own = shared.into_iter().map(|m| (m.id, p.add_media(&m.name, m.source))).collect();
    replace_media(&mut p.video_tracks, &mut p.audio_tracks, &own);
}

fn replace_media(video: &mut [VideoTrack], audio: &mut [AudioTrack], by: &HashMap<Id, Id>) {
    fn of<'a>(media: &'a mut Id, takes: &'a mut Option<Takes>) -> impl Iterator<Item = &'a mut Id> {
        std::iter::once(media).chain(takes.iter_mut().flat_map(|t| &mut t.all).map(|t| &mut t.media))
    }
    let video = video.iter_mut().flat_map(|t| &mut t.events).flat_map(|e| of(&mut e.media, &mut e.takes));
    for media in video.chain(audio.iter_mut().flat_map(|t| &mut t.events).flat_map(|e| of(&mut e.media, &mut e.takes))) {
        *media = by.get(media).copied().unwrap_or(*media);
    }
}

/// Another version of the timeline that is open, beside it: `changed` is the project with that version
/// in its place. Returns its media.
pub fn version(p: &mut Project, name: &str, mut changed: Project) -> Id {
    // Pictures drawn at another size, for instance: this timeline has its own.
    let differ = |m: &&MediaItem| p.media_item(m.id).is_none_or(|own| own.source != m.source);
    let others: Vec<MediaItem> = changed.media.iter().filter(differ).cloned().collect();
    let beats = p.open_timeline.and_then(|open| p.media_item(open)).and_then(|m| m.beats.clone());
    named(p);
    let id = p.add_media(name, MediaSource::Timeline);
    if let Some(m) = p.media.last_mut() {
        m.beats = beats;
    }
    let mut new = changed.put_away(id);
    let plays = |id: Id| Tracks { media: None, video: &new.video_tracks, audio: &new.audio_tracks }.plays().any(|m| m == id);
    let others: HashMap<Id, Id> = others.into_iter().filter(|m| plays(m.id)).map(|m| (m.id, p.add_media(&m.name, m.source))).collect();
    replace_media(&mut new.video_tracks, &mut new.audio_tracks, &others);
    renumbered(p, &mut new.video_tracks, &mut new.audio_tracks, &mut new.buses);
    new.markers.iter_mut().for_each(|m| m.id = p.new_id());
    p.timelines.push(Shared::new(new));
    id
}

/// Takes media out of the project, with their clips on every timeline. A timeline goes with its
/// media; the last one stays.
pub fn remove_media(p: &mut Project, media: &[Id]) {
    let gone: HashSet<Id> = media.iter().copied().collect();
    let (going, left): (Vec<Id>, Vec<Id>) = p.timeline_names().into_iter().map(|(id, _)| id).partition(|id| gone.contains(id));
    let mut gone = gone;
    if let Some(open) = p.open_timeline.filter(|open| going.contains(open)) {
        match left.first() {
            Some(next) => {
                p.go_to(*next);
            }
            None => {
                gone.remove(&open);
            }
        }
    }
    p.timelines.retain(|t| !gone.contains(&t.media));
    without(&mut p.video_tracks, &mut p.audio_tracks, |m| gone.contains(&m));
    for t in &mut p.timelines {
        let used = |t: &Timeline| Tracks { media: None, video: &t.video_tracks, audio: &t.audio_tracks }.plays().any(|m| gone.contains(&m));
        if used(t) {
            let t = t.make_mut();
            without(&mut t.video_tracks, &mut t.audio_tracks, |m| gone.contains(&m));
        }
    }
    p.media.retain(|m| !gone.contains(&m.id));
    // Alone again: nothing says that there were others.
    if let Some(open) = p.open_timeline.filter(|_| p.timelines.is_empty()) {
        p.media.retain(|m| m.id != open);
        p.open_timeline = None;
    }
}

/// Leaves only the timeline that is open, and those it shows.
pub(crate) fn keep_shown(p: &mut Project) {
    let shown = p.shown_in(p.open_timeline);
    let others: Vec<Id> = p.timeline_names().into_iter().map(|(id, _)| id).filter(|id| Some(*id) != p.open_timeline && !shown.contains(id)).collect();
    if !others.is_empty() {
        remove_media(p, &others);
    }
}

fn is(e: &Envelope<f32>, value: f32) -> bool {
    e.is_constant() && e.keys()[0].value == value
}

/// A track that changes nothing of what is on it.
fn plain_video(p: &Project, t: &VideoTrack) -> bool {
    t.fx.is_empty() && is(&t.opacity, 1.0) && t.blend == BlendMode::SourceAlpha && t.grade.is_none() && t.matte.is_none() && !t.muted && !t.solo && !crate::render_video::is_matte(p, t.id)
}

/// `alone`: what goes down by itself on it is no matter.
fn plain_audio(t: &AudioTrack, alone: bool) -> bool {
    t.fx.is_empty() && is(&t.volume_db, 0.0) && is(&t.pan, 0.0) && t.around.does_nothing() && !t.muted && !t.solo && (alone || !t.duck.as_ref().is_some_and(|d| d.on))
}

/// Where the sounds of the tracks `on` go together. The bus that the clip which takes their place goes to; what is
/// sent of it; and the buses that are between them and that one, which go inside with them.
fn together(p: &Project, on: &[usize]) -> (Option<Id>, Vec<Sent>, Vec<Id>) {
    let tracks = || on.iter().map(|i| &p.audio_tracks[*i]);
    let Some(first) = tracks().next() else { return Default::default() };
    // The same ways for all: they stay outside. What is taken before the volume of a track must not find it changed.
    let bare = |t: &AudioTrack| is(&t.volume_db, 0.0) && is(&t.pan, 0.0) && t.around.does_nothing() && !t.duck.as_ref().is_some_and(|d| d.on);
    if tracks().all(|t| t.bus == first.bus && t.sends == first.sends && (bare(t) || t.sends.iter().all(|s| !s.before))) {
        return (first.bus, first.sends.clone(), Vec::new());
    }
    // All that they go through before `end`; `None`: something of them does not go to it as a whole.
    let before = |end: Option<Id>| {
        let (mut seen, mut todo): (Vec<Id>, Vec<Id>) = (Vec::new(), Vec::new());
        let out = |bus: Option<Id>, sends: &[Sent], todo: &mut Vec<Id>| {
            todo.extend(bus.filter(|b| Some(*b) != end).into_iter().chain(sends.iter().map(|s| s.to)));
            bus.is_some() || end.is_none()
        };
        for t in tracks() {
            out(t.bus, &t.sends, &mut todo).then_some(())?;
        }
        while let Some(id) = todo.pop() {
            if Some(id) == end {
                return None;
            }
            if let Some(b) = p.bus(id).filter(|_| !seen.contains(&id)) {
                seen.push(id);
                out(b.bus, &b.sends, &mut todo).then_some(())?;
            }
        }
        Some(seen)
    };
    let end = buses::path(&p.buses, first.bus).map(|b| b.id).find_map(|id| Some((Some(id), before(Some(id))?)));
    let (end, inside) = end.unwrap_or_else(|| (None, before(None).unwrap_or_default()));
    (end, Vec::new(), inside)
}

/// Whether a clip from `start` to `end` can take its place among `events`: it may only cross, at
/// each end, one that goes on beyond.
fn fits<'a>(events: impl Iterator<Item = (Time, Time)> + 'a, start: Time, end: Time) -> bool {
    let (mut left, mut right) = (start, end);
    for (a, b) in events.filter(|(a, b)| *a < end && *b > start) {
        match (a < start, b > end) {
            (true, false) if left == start => left = b,
            (false, true) if right == end => right = a,
            _ => return false,
        }
    }
    left <= right
}

/// A timeline made of clips ([`nest`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Nested {
    /// Its media.
    pub timeline: Id,
    /// The clips that take their place: its picture, its sound.
    pub clips: Vec<Id>,
}

/// Puts the clips `ids`, with those they are grouped with, in a timeline of their own named `name`;
/// a clip of it takes their place, and what is seen and heard stays the same. `None`: no clip.
pub fn nest(p: &mut Project, ids: &[Id], name: &str) -> Option<Nested> {
    let ids = edit::with_groups(p, ids);
    let spans: Vec<(Time, Time)> = {
        let video = p.video_tracks.iter().flat_map(|t| &t.events).map(|e| (e.id, e.start, e.end()));
        let audio = p.audio_tracks.iter().flat_map(|t| &t.events).map(|e| (e.id, e.start, e.end()));
        video.chain(audio).filter(|(id, ..)| ids.contains(id)).map(|(_, a, b)| (a, b)).collect()
    };
    let rate = p.settings.frame_rate;
    // On the frames of the project: those of the new timeline are the same.
    let start = rate.time_of_frame(rate.frame_at(spans.iter().map(|s| s.0).min()?));
    let end = spans.iter().map(|s| s.1).max()?;
    let end = match rate.time_of_frame(rate.frame_at(end)) {
        t if t < end => rate.time_of_frame(rate.frame_at(end) + 1),
        t => t,
    };
    let timeline = add(p, name);

    // The tracks they come from: the new ones look and sound like them.
    let on_video: Vec<usize> = (0..p.video_tracks.len()).filter(|i| p.video_tracks[*i].events.iter().any(|e| ids.contains(&e.id))).collect();
    let on_audio: Vec<usize> = (0..p.audio_tracks.len()).filter(|i| p.audio_tracks[*i].events.iter().any(|e| ids.contains(&e.id))).collect();
    let plain = on_video.iter().all(|i| plain_video(p, &p.video_tracks[*i]));
    let alone = on_audio.len() == 1;
    let quiet = on_audio.iter().all(|i| plain_audio(&p.audio_tracks[*i], alone));
    // What goes down while others speak goes on doing so here when it goes there alone; there, when they
    // come along; otherwise by points of its volume, as it is heard now.
    let lowered = duck::on_timeline(p, p.open_timeline);
    let moved: HashSet<Id> = ids.iter().copied().collect();
    let by_points = |p: &Project, own: Id, (volume, duck): (&mut Envelope<f32>, &mut Option<Duck>)| {
        if duck.as_ref().is_some_and(|d| d.on) && duck::hears_others(p, own, &moved, (start, end)) {
            *volume = lowered.iter().find(|l| l.0 == own).map_or_else(|| volume.clone(), |l| duck::both(volume, &l.1));
            *duck = None;
        }
    };
    let mut there: HashMap<Id, Id> = HashMap::new();
    // What they all go through stays outside; before that, each goes through a copy of its own buses, inside.
    let (shared, sent, between) = together(p, &on_audio);
    let copies: HashMap<Id, Id> = between.iter().map(|id| (*id, p.new_id())).collect();
    let mut renamed: HashMap<Id, Id> = HashMap::new();
    let (mut video, mut audio) = (Vec::new(), Vec::new());
    let from_there = |e: &Envelope<f32>| if e.is_constant() { e.clone() } else { e.split_at(start).1 };
    for i in &on_video {
        let id = p.new_id();
        let old = &mut p.video_tracks[*i];
        renamed.insert(old.id, id);
        let (moved, stay): (Vec<VideoEvent>, Vec<VideoEvent>) = std::mem::take(&mut old.events).into_iter().partition(|e| ids.contains(&e.id));
        old.events = stay;
        let mut new = VideoTrack { id, events: moved, fx: edit::params_from(&old.fx, start), opacity: from_there(&old.opacity), solo: false, show_opacity: old.show_opacity, folder: None, ..old.clone() };
        new.events.iter_mut().for_each(|e| e.start -= start);
        video.push(new);
    }
    for t in &mut video {
        // The matte came too, or the track shows without it.
        t.matte = t.matte.and_then(|m| Some(crate::model::Matte { track: *renamed.get(&m.track)?, ..m }));
    }
    let ways = |bus: Option<Id>, sends: &[Sent]| {
        let sends = sends.iter().filter_map(|s| Some(Sent { to: *copies.get(&s.to)?, level_db: from_there(&s.level_db), ..s.clone() })).collect::<Vec<_>>();
        (bus.and_then(|b| copies.get(&b)).copied(), sends)
    };
    let mut inside: Vec<Bus> = Vec::new();
    for mut b in p.buses.iter().filter(|b| copies.contains_key(&b.id)).cloned().collect::<Vec<_>>() {
        by_points(p, b.id, (&mut b.volume_db, &mut b.duck));
        let (bus, sends) = ways(b.bus, &b.sends);
        inside.push(Bus { id: copies[&b.id], fx: edit::params_from(&b.fx, start), volume_db: from_there(&b.volume_db), pan: from_there(&b.pan), around: b.around.moved(from_there), solo: false, bus, sends, ..b });
    }
    for i in &on_audio {
        let id = p.new_id();
        let (bus, sends) = ways(p.audio_tracks[*i].bus, &p.audio_tracks[*i].sends);
        let (mut volume, mut duck) = (p.audio_tracks[*i].volume_db.clone(), p.audio_tracks[*i].duck.clone().filter(|_| !alone));
        by_points(p, p.audio_tracks[*i].id, (&mut volume, &mut duck));
        let old = &mut p.audio_tracks[*i];
        there.insert(old.id, id);
        let (moved, stay): (Vec<AudioEvent>, Vec<AudioEvent>) = std::mem::take(&mut old.events).into_iter().partition(|e| ids.contains(&e.id));
        old.events = stay;
        let mut new = AudioTrack { id, events: moved, fx: edit::params_from(&old.fx, start), volume_db: from_there(&volume), pan: from_there(&old.pan), around: old.around.moved(from_there), solo: false, folder: None, bus, sends, duck, ..old.clone() };
        new.events.iter_mut().for_each(|e| e.start -= start);
        audio.push(new);
    }
    let ducks = audio.iter_mut().map(|t| &mut t.duck).chain(inside.iter_mut().map(|b| &mut b.duck));
    ducks.flatten().for_each(|d| d.ignored = d.ignored.iter().filter_map(|id| there.get(id)).copied().collect());

    let length = end - start;
    let group = (!video.is_empty() && !audio.is_empty()).then(|| p.new_id());
    let mut clips = Vec::new();
    if !video.is_empty() {
        // On the lowest of their tracks where there is room, or on a new one above them: theirs may
        // change what it shows.
        let room = |i: &usize| fits(p.video_tracks[*i].events.iter().map(|e| (e.start, e.end())), start, end);
        let track = on_video.iter().rev().copied().filter(|_| plain).find(room);
        let id = p.new_id();
        let mut clip = VideoEvent { group, loop_media: false, ..VideoEvent::new(id, timeline, start, length) };
        match track {
            Some(i) => {
                // It crosses the clip before it as the first of them did.
                let from = on_video.iter().position(|x| *x == i).map(|k| &mut video[k]);
                let crossed = p.video_tracks[i].events.iter().any(|e| e.start < start && e.end() > start);
                if let Some(first) = from.and_then(|t| t.events.first_mut()).filter(|e| crossed && e.start == Time::ZERO) {
                    clip.transition = first.transition.take();
                    clip.transition_curve = first.transition_curve;
                    clip.transition_keys = std::mem::take(&mut first.transition_keys);
                }
                p.video_tracks[i].add(clip);
            }
            None => {
                let new = p.new_id();
                let mut t = VideoTrack::new(new, name);
                t.add(clip);
                p.video_tracks.insert(on_video[0], t);
            }
        }
        clips.push(id);
        // What mixed with the clips beneath goes on mixing with them, as a whole.
        let mode = |t: &VideoTrack| if t.blend == BlendMode::SourceAlpha { t.events.first().map(|e| e.blend) } else { Some(t.blend) };
        if let [only] = &mut video[..] {
            let shared = mode(only).filter(|m| *m != BlendMode::SourceAlpha && (only.blend == *m || only.events.iter().all(|e| e.blend == *m)));
            if let (Some(mode), Some(e)) = (shared, edit::video_event_mut(p, id)) {
                e.blend = mode;
                only.blend = BlendMode::SourceAlpha;
                only.events.iter_mut().for_each(|e| e.blend = BlendMode::SourceAlpha);
            }
        }
    }
    if !audio.is_empty() {
        let room = |i: &usize| fits(p.audio_tracks[*i].events.iter().map(|e| (e.start, e.end())), start, end);
        let track = on_audio.iter().copied().filter(|i| quiet && (p.audio_tracks[*i].bus, &p.audio_tracks[*i].sends) == (shared, &sent)).find(room);
        let id = p.new_id();
        let clip = AudioEvent { group, ..AudioEvent::new(id, timeline, start, length) };
        match track {
            Some(i) => {
                p.audio_tracks[i].add(clip);
            }
            None => {
                let new = p.new_id();
                let duck = p.audio_tracks[on_audio[0]].duck.clone().filter(|_| alone);
                let mut t = AudioTrack { bus: shared, sends: sent, duck, ..AudioTrack::new(new, name) };
                t.add(clip);
                p.audio_tracks.insert(on_audio[0], t);
                // None of them counted: neither does what they are now.
                for d in ducks_of(p).filter(|d| there.keys().all(|id| d.ignored.contains(id))) {
                    d.ignored.push(new);
                }
            }
        }
        clips.push(id);
    }
    if let Some(t) = p.timelines.iter_mut().find(|t| t.media == timeline) {
        let t = t.make_mut();
        if !video.is_empty() {
            t.video_tracks = video;
        }
        if !audio.is_empty() {
            t.audio_tracks = audio;
        }
        t.buses = inside;
    }
    Some(Nested { timeline, clips })
}

/// Why the clips of a timeline cannot take the place of its clip `id`.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum Kept {
    /// It has effects, a frame, a speed or a level of its own, which would be lost.
    Changed,
    /// Its timeline does not have the size of this one.
    OtherSize,
}

/// The clips of timelines among `id` and what it is grouped with.
fn timeline_clips(p: &Project, id: Id) -> Vec<Id> {
    let is = |media: Id| p.timeline(media).is_some();
    let ours = |id: &Id| edit::video_event(p, *id).map(|e| e.media).or_else(|| edit::audio_event(p, *id).map(|e| e.media)).is_some_and(is);
    edit::with_group(p, id).into_iter().filter(ours).collect()
}

/// Whether [`unnest`] can be done for clip `id`; `None`: it is not the clip of a timeline.
pub fn unnest_check(p: &Project, id: Id) -> Option<Result<(), Kept>> {
    let clips = timeline_clips(p, id);
    if clips.is_empty() {
        return None;
    }
    for id in clips {
        let (media, plain) = match (edit::video_event(p, id), edit::audio_event(p, id)) {
            (Some(e), _) => {
                // As it was made, but for its place in it and its transition with the one before.
                let new = VideoEvent { camera: e.camera, off: e.off, group: e.group, take_offset: e.take_offset, loop_media: e.loop_media, resample: e.resample, transition: e.transition.clone(), transition_curve: e.transition_curve, transition_keys: e.transition_keys.clone(), ..VideoEvent::new(e.id, e.media, e.start, e.length) };
                // Cut from another one, the time of its only opacity is not 0 any more.
                (e.media, is(&e.opacity, 1.0) && VideoEvent { opacity: e.opacity.clone(), ..new } == *e)
            }
            (_, Some(e)) => {
                let new = AudioEvent { off: e.off, group: e.group, take_offset: e.take_offset, transition_curve: e.transition_curve, ..AudioEvent::new(e.id, e.media, e.start, e.length) };
                (e.media, AudioEvent { fade_in: e.fade_in, fade_out: e.fade_out, follows: e.follows, ..new } == *e && e.fade_in.is_none() && e.fade_out.is_none())
            }
            _ => continue,
        };
        if !plain {
            return Some(Err(Kept::Changed));
        }
        let t = p.timelines.iter().find(|t| t.media == media)?;
        if (t.width, t.height) != (p.settings.width, p.settings.height) || !t.video_output_fx.is_empty() || t.video_output_grade.is_some() || !t.master_fx.is_empty() || !is(&t.master_volume_db, 0.0) {
            return Some(Err(if (t.width, t.height) != (p.settings.width, p.settings.height) { Kept::OtherSize } else { Kept::Changed }));
        }
    }
    Some(Ok(()))
}

/// Where a sound goes once it is out of its timeline, whose buses are `lines`: to those buses, brought into `p`, or
/// where the clip of the timeline went, `ends`.
fn outside(p: &mut Project, lines: &[Bus], ends: &(Option<Id>, Vec<Sent>), brought: &mut HashMap<Id, Id>, (bus, sends): (Option<Id>, &[Sent])) -> (Option<Id>, Vec<Sent>) {
    let mut bring = |id: Id| {
        if let Some(there) = brought.get(&id) {
            return Some(*there);
        }
        let own = lines.iter().find(|b| b.id == id)?;
        let (bus, sends) = outside(p, lines, ends, brought, (own.bus, &own.sends));
        let own = Bus { bus, sends, ..own.clone() };
        // One just like it is there already: the one it was copied from, most often.
        let same = p.buses.iter().find(|b| Bus { id: own.id, show_volume: own.show_volume, show_pan: own.show_pan, around: Around { show: own.around.show, ..b.around.clone() }, ..(*b).clone() } == own).map(|b| b.id);
        let there = same.unwrap_or(own.id);
        if same.is_none() {
            p.buses.push(own);
        }
        brought.insert(id, there);
        Some(there)
    };
    let mut out: Vec<Sent> = sends.iter().filter_map(|s| Some(Sent { to: bring(s.to)?, ..s.clone() })).collect();
    let bus = match bus.and_then(bring) {
        Some(bus) => Some(bus),
        None => {
            out.extend(ends.1.iter().filter(|s| Some(s.to) != ends.0).cloned());
            ends.0
        }
    };
    // Twice to the same one, or there where all of it goes: once is enough.
    let mut seen: HashSet<Id> = bus.into_iter().collect();
    out.retain(|s| seen.insert(s.to));
    (bus, out)
}

/// The clips of a timeline take the place of its clip `id`, and of its sound; only those that are seen
/// and heard if it shows one of its cameras. The timeline stays in the project. Returns them.
pub fn unnest(p: &mut Project, rt: &Runtime, id: Id) -> Vec<Id> {
    let mut out = Vec::new();
    if unnest_check(p, id) != Some(Ok(())) {
        return out;
    }
    let clips = timeline_clips(p, id);
    let Some(media) = clips.first().and_then(|id| edit::video_event(p, *id).map(|e| e.media).or_else(|| edit::audio_event(p, *id).map(|e| e.media))) else { return out };
    let Some(content) = p.content_of(media) else { return out };
    let (mut video, mut audio, mut lines) = (content.video_tracks.clone(), content.audio_tracks.clone(), content.buses.clone());
    let cameras = rt.cameras(media);
    let camera = clips.iter().find_map(|id| edit::video_event(p, *id)?.camera);
    if let Some(chosen) = camera.filter(|id| cameras.iter().any(|c| c.track == *id)) {
        let mattes: Vec<(Id, Id)> = video.iter().filter_map(|t| Some((t.id, t.matte?.track))).collect();
        video.retain(|t| cameras::shows(cameras, chosen, t));
        // The matte of a track goes with it.
        let kept: Vec<Id> = video.iter().map(|t| t.id).collect();
        video.retain(|t| mattes.iter().all(|m| m.1 != t.id) || mattes.iter().any(|m| m.1 == t.id && kept.contains(&m.0)));
        audio.retain(|t| !t.muted && !buses::of(&lines, t).is_some_and(|b| b.muted));
    }
    renumbered(p, &mut video, &mut audio, &mut lines);
    // What goes down among them, and what was already here.
    let theirs: Vec<Id> = audio.iter().filter(|t| t.duck.is_some()).map(|t| t.id).chain(lines.iter().filter(|b| b.duck.is_some()).map(|b| b.id)).collect();
    let already: Vec<Id> = p.audio_tracks.iter().map(|t| t.id).collect();
    let own = |id: &Id| edit::locate(p, *id);
    let (pictures, sounds): (Vec<_>, Vec<_>) = clips.iter().filter_map(own).partition(|l| l.kind == Kind::Video);
    if let Some(at) = pictures.first() {
        let clip = p.video_tracks[at.track].events.remove(at.index);
        let (from, to, shift) = (clip.take_offset, clip.take_offset + clip.length, clip.start - clip.take_offset);
        let mut above = at.track;
        let lowest = video.len().saturating_sub(1);
        for (i, mut t) in video.into_iter().enumerate() {
            let events = std::mem::take(&mut t.events);
            let mut events: Vec<VideoEvent> = events.into_iter().filter(|e| e.start < to && e.end() > from).map(|mut e| {
                let (a, b, id) = (from.max(e.start), to.min(e.end()), e.id);
                edit::part_of_video(&mut e, a, b, id)
            }).collect();
            events.iter_mut().for_each(|e| (e.start, e.off) = (e.start + shift, e.off || clip.off));
            out.extend(events.iter().map(|e| e.id));
            if i == lowest && t.fx.is_empty() && is(&t.opacity, 1.0) && t.blend == BlendMode::SourceAlpha && t.grade.is_none() && t.matte.is_none() && !t.muted {
                if let Some(first) = events.first_mut().filter(|e| e.start == clip.start && clip.transition.is_some()) {
                    (first.transition, first.transition_curve, first.transition_keys) = (clip.transition.clone(), clip.transition_curve, clip.transition_keys.clone());
                }
                let mut track = std::mem::replace(&mut p.video_tracks[above], VideoTrack::new(Id(0), ""));
                track.events.extend(events);
                track.sort();
                p.video_tracks[above] = track;
            } else if !events.is_empty() {
                t.events = events;
                edit::shift_params(&mut t.fx, shift);
                t.opacity = t.opacity.shifted(shift);
                p.video_tracks.insert(above, t);
                above += 1;
            }
        }
    }
    // The track of its sound has not moved: only pictures were laid above.
    if let Some(at) = sounds.first() {
        let clip = p.audio_tracks[at.track].events.remove(at.index);
        let (from, to, shift) = (clip.take_offset, clip.take_offset + clip.length, clip.start - clip.take_offset);
        let mut below = at.track + 1;
        // Where the clip went: what went to the end of its timeline goes there now.
        let ends = (p.audio_tracks[at.track].bus, p.audio_tracks[at.track].sends.clone());
        let (track, duck) = (p.audio_tracks[at.track].id, p.audio_tracks[at.track].duck.clone());
        for d in ducks_of(p).filter(|d| d.ignored.contains(&track)) {
            d.ignored.extend(audio.iter().map(|t| t.id));
        }
        for b in &mut lines {
            edit::shift_params(&mut b.fx, shift);
            (b.volume_db, b.pan, b.around) = (b.volume_db.shifted(shift), b.pan.shifted(shift), b.around.moved(|e| e.shifted(shift)));
            b.sends.iter_mut().for_each(|s| s.level_db = s.level_db.shifted(shift));
        }
        let mut brought = HashMap::new();
        let mut joined = None;
        for (i, mut t) in audio.into_iter().enumerate() {
            t.sends.iter_mut().for_each(|s| s.level_db = s.level_db.shifted(shift));
            if !t.events.is_empty() {
                (t.bus, t.sends) = outside(p, &lines, &ends, &mut brought, (t.bus, &t.sends));
            }
            let events = std::mem::take(&mut t.events);
            let mut events: Vec<AudioEvent> = events.into_iter().filter(|e| e.start < to && e.end() > from).map(|mut e| {
                let (a, b, id) = (from.max(e.start), to.min(e.end()), e.id);
                edit::part_of_audio(&mut e, a, b, id)
            }).collect();
            events.iter_mut().for_each(|e| (e.start, e.off) = (e.start + shift, e.off || clip.off));
            out.extend(events.iter().map(|e| e.id));
            if i == 0 && plain_audio(&t, false) && (t.bus, &t.sends) == (ends.0, &ends.1) {
                p.audio_tracks[at.track].events.extend(events);
                p.audio_tracks[at.track].sort();
                joined = Some(t.id);
            } else if !events.is_empty() {
                t.events = events;
                edit::shift_params(&mut t.fx, shift);
                (t.volume_db, t.pan, t.around) = (t.volume_db.shifted(shift), t.pan.shifted(shift), t.around.moved(|e| e.shifted(shift)));
                t.duck = t.duck.or_else(|| duck.clone());
                p.audio_tracks.insert(below, t);
                below += 1;
            }
        }
        // It still does so for them only: one of them may be on a track that was here.
        for id in theirs {
            if let Some(Some(d)) = duck::place(p, id) {
                let counts = joined.is_some_and(|id| !d.ignored.contains(&id));
                d.ignored.extend(already.iter().filter(|id| !(counts && **id == track)));
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Marker;
    use crate::document::{Document, History, from_json, history_path, to_json};
    use crate::render_audio::render_audio;
    use crate::render_video::{Quality, render_frame};
    use rveg_audio::AudioBuffer;
    use rveg_video::Frame;

    fn s(x: f64) -> Time {
        Time::from_seconds(x)
    }

    fn picture(p: &Project, rt: &Runtime, t: f64) -> Frame {
        render_frame(p, rt, p.settings.frame_rate.frame_at(s(t)), Quality::preview(0.5))
    }

    fn sound(p: &Project, rt: &Runtime) -> AudioBuffer {
        render_audio(p, rt, Time::ZERO, p.duration())
    }

    /// The largest difference between two pictures.
    fn apart(a: &Frame, b: &Frame) -> f32 {
        assert_eq!(a.size(), b.size());
        a.pixels().iter().zip(b.pixels()).flat_map(|(a, b)| [a.r - b.r, a.g - b.g, a.b - b.b, a.a - b.a]).fold(0.0, |m, d| m.max(d.abs()))
    }

    fn heard_apart(a: &AudioBuffer, b: &AudioBuffer) -> f32 {
        let n = a.frames().min(b.frames());
        (0..a.channels()).flat_map(|c| a.channel(c)[..n].iter().zip(&b.channel(c)[..n])).fold(0.0, |m, (a, b)| m.max((a - b).abs()))
    }

    fn synced(p: &Project) -> Runtime {
        Runtime::for_project(p)
    }

    fn all_clips(p: &Project) -> Vec<Id> {
        p.video_tracks.iter().flat_map(|t| t.events.iter().map(|e| e.id)).chain(p.audio_tracks.iter().flat_map(|t| t.events.iter().map(|e| e.id))).collect()
    }

    #[test]
    fn a_new_timeline_is_beside_the_one_open_and_one_goes_from_one_to_the_other() {
        let mut p = crate::demo::build();
        let before = p.clone();
        assert_eq!((p.each_timeline().count(), p.timeline_names().len(), p.open_timeline), (1, 0, None));
        let intro = add(&mut p, "Intro");
        let main = p.open_timeline.unwrap();
        assert_eq!(p.timeline_names().iter().map(|t| t.1).collect::<Vec<_>>(), ["Main timeline", "Intro"]);
        assert_eq!((&p.video_tracks, &p.markers), (&before.video_tracks, &before.markers));
        p.validate().unwrap();

        let there = p.clone();
        assert!(p.go_to(intro) && !p.go_to(intro));
        assert_eq!((p.open_timeline, p.duration(), p.video_tracks.len(), p.audio_tracks.len()), (Some(intro), Time::ZERO, 1, 1));
        assert_eq!((p.settings.width, p.settings.frame_rate), (before.settings.width, before.settings.frame_rate));
        p.validate().unwrap();
        p.settings.width = 1080;
        assert!(p.go_to(main));
        assert_eq!(p.settings, there.settings);
        assert_eq!((&p.video_tracks, &p.audio_tracks, &p.master_fx), (&there.video_tracks, &there.audio_tracks, &there.master_fx));
        assert_eq!(p.timelines[0].width, 1080);
        assert_eq!(free_name(&p), "Timeline 3");
    }

    #[test]
    fn a_timeline_is_never_inside_itself() {
        let mut p = crate::demo::build();
        let (a, b) = (add(&mut p, "A"), add(&mut p, "B"));
        let main = p.open_timeline.unwrap();
        assert!(p.can_place(a) && p.can_place(b) && !p.can_place(main) && p.can_place(p.media[0].id));
        let place = |p: &mut Project, media: Id| {
            let rt = synced(p);
            assert_eq!(edit::place_media(p, &rt, media, Time::ZERO, 0, 0).len(), 1);
        };
        // A in the main one, B in A: neither the main one nor A in B.
        place(&mut p, a);
        p.go_to(a);
        assert!(p.can_place(b) && !p.can_place(a) && !p.can_place(main));
        place(&mut p, b);
        p.go_to(b);
        assert!(!p.can_place(a) && !p.can_place(b) && !p.can_place(main));
        p.validate().unwrap();

        // Not too many one inside another, from whichever one it is done.
        let mut last = b;
        for n in 3..DEEPEST {
            let next = add(&mut p, &format!("{n}"));
            assert!(p.can_place(next), "{n}");
            place(&mut p, next);
            p.go_to(next);
            last = next;
        }
        let one_more = add(&mut p, "one more");
        assert!(!p.can_place(one_more), "{last:?}");
        p.go_to(one_more);
        assert!(!p.can_place(main));
    }

    #[test]
    fn a_nested_montage_looks_and_sounds_the_same_and_comes_back() {
        let before = crate::demo::build();
        let rt = synced(&before);
        let times = [0.1, 1.2, 2.2, 3.2, 3.8, 4.5, 6.2, 7.0, 9.2, 10.1, 11.8];
        let (seen, heard): (Vec<Frame>, _) = (times.iter().map(|t| picture(&before, &rt, *t)).collect(), sound(&before, &rt));

        // All of it, then what is on its first tracks only.
        let low: Vec<Id> = before.video_tracks.last().unwrap().events.iter().map(|e| e.id).collect();
        for ids in [all_clips(&before), low] {
            let mut p = before.clone();
            let made = nest(&mut p, &ids, "Part").unwrap();
            p.validate().unwrap();
            assert!(edit::video_event(&p, made.clips[0]).is_some_and(|e| e.media == made.timeline && !e.loop_media));
            assert!(ids.iter().all(|id| edit::locate(&p, *id).is_none()));
            let rt = synced(&p);
            for (t, was) in times.iter().zip(&seen) {
                let d = apart(was, &picture(&p, &rt, *t));
                assert!(d < 2e-3, "{} clips at {t}: {d}", ids.len());
            }
            let d = heard_apart(&heard, &sound(&p, &rt));
            assert!(d < 1e-4, "{} clips: {d}", ids.len());

            // Back where they were: the same pictures again.
            assert_eq!(unnest_check(&p, made.clips[0]), Some(Ok(())));
            let back = unnest(&mut p, &rt, made.clips[0]);
            assert_eq!(back.len(), edit::with_groups(&before, &ids).len());
            p.validate().unwrap();
            let rt = synced(&p);
            for (t, was) in times.iter().zip(&seen) {
                assert!(apart(was, &picture(&p, &rt, *t)) < 2e-3, "back at {t}");
            }
            assert!(heard_apart(&heard, &sound(&p, &rt)) < 1e-4);
            assert!(p.is_timeline(made.timeline), "it stays among the media");
        }
        assert_eq!(nest(&mut before.clone(), &[], "Nothing"), None);
    }

    #[test]
    fn what_goes_through_buses_sounds_the_same_nested_and_comes_back() {
        let gain = |db: f32| rveg_core::PluginRef::new("rveg.gain", rveg_core::params::values([("gain", db.into())]));
        let moving = Envelope::ramp(s(1.0), -2.0f32, s(9.0), -14.0, rveg_core::Curve::Smooth);
        for (one, moves) in [(true, true), (false, false), (false, true)] {
            let mut before = crate::demo::build();
            let [music, sfx] = [0, 1].map(|i| before.audio_tracks[i].id);
            let first = buses::make(&mut before, &[music, sfx][..if one { 2 } else { 1 }], "First");
            let second = (!one).then(|| buses::make(&mut before, &[sfx], "Second"));
            let b = before.bus_mut(first).unwrap();
            (b.volume_db, b.pan, b.fx) = (if moves { moving.clone() } else { (-6.0).into() }, 0.4.into(), vec![gain(-3.0)]);
            if let Some(b) = second.and_then(|id| before.bus_mut(id)) {
                (b.volume_db, b.fx) = ((-2.0).into(), vec![gain(5.0)]);
            }
            before.validate().unwrap();
            let heard = sound(&before, &synced(&before));
            let mut p = before.clone();
            let made = nest(&mut p, &all_clips(&before), "Part").unwrap();
            p.validate().unwrap();
            // All of one bus: still on it, once. Of two: each has its own inside, and nothing outside.
            let t = p.timelines.iter().find(|t| t.media == made.timeline).unwrap();
            let at = edit::locate(&p, *made.clips.last().unwrap()).unwrap();
            assert_eq!((t.buses.len(), p.audio_tracks[at.track].bus), if one { (0, Some(first)) } else { (2, None) });
            let rt = synced(&p);
            let d = heard_apart(&heard, &sound(&p, &rt));
            assert!(d < 1e-4, "one bus {one}, moving {moves}: {d}");
            assert_eq!(unnest_check(&p, made.clips[0]), Some(Ok(())));
            unnest(&mut p, &rt, made.clips[0]);
            p.validate().unwrap();
            let d = heard_apart(&heard, &sound(&p, &synced(&p)));
            assert!(d < 1e-4, "back, one bus {one}, moving {moves}: {d}");
            assert!(p.buses.len() == before.buses.len() || moves, "{:?}", p.buses);
            assert!(p.audio_tracks.iter().filter(|t| !t.events.is_empty()).all(|t| t.bus.is_some_and(|b| p.bus(b).is_some())));
        }
    }

    #[test]
    fn a_nested_sound_with_buses_inside_and_outside_stays_as_it_is() {
        let mut p = crate::demo::build();
        let ids = all_clips(&p);
        let made = nest(&mut p, &ids, "Part").unwrap();
        let at = edit::locate(&p, *made.clips.last().unwrap()).unwrap();
        let outside = p.audio_tracks[at.track].id;
        let bus = buses::make(&mut p, &[outside], "Outside");
        let t = p.timelines.iter_mut().find(|t| t.media == made.timeline).unwrap().make_mut();
        t.buses.push(Bus::new(Id(5000), "Inside"));
        t.audio_tracks[0].bus = Some(Id(5000));
        t.buses[0].volume_db = (-6.0).into();
        let room = buses::make(&mut p, &[], "Room");
        assert_eq!(buses::send(&mut p, &[outside], room), 1);
        let heard = sound(&p, &synced(&p));
        assert_eq!(unnest_check(&p, made.clips[0]), Some(Ok(())));
        let rt = synced(&p);
        unnest(&mut p, &rt, made.clips[0]);
        p.validate().unwrap();
        // The one inside goes to the one outside, and what was sent of the whole is sent of each at its end.
        let inside = p.buses.iter().find(|b| b.name == "Inside").unwrap();
        assert_eq!((p.buses.len(), inside.bus, inside.sends.len()), (3, Some(bus), 1));
        assert!(p.audio_tracks.iter().filter(|t| !t.events.is_empty()).all(|t| if t.bus == Some(inside.id) { t.sends.is_empty() } else { t.bus == Some(bus) && t.sends.len() == 1 }));
        let d = heard_apart(&heard, &sound(&p, &synced(&p)));
        assert!(d < 1e-4, "{d}");
    }

    #[test]
    fn what_is_sent_and_what_goes_through_buses_in_a_row_sounds_the_same_nested() {
        let gain = |db: f32| rveg_core::PluginRef::new("rveg.gain", rveg_core::params::values([("gain", db.into())]));
        let moving = Envelope::ramp(s(1.0), -2.0f32, s(9.0), -14.0, rveg_core::Curve::Smooth);
        // What goes inside: nothing when both have the same ways, or go through a last one together.
        for (how, kept, out) in [("the same", 0, "First"), ("one room each goes to", 3, "All"), ("a room beside", 4, ""), ("sent to the last", 4, "")] {
            let mut before = crate::demo::build();
            let [music, sfx] = [0, 1].map(|i| before.audio_tracks[i].id);
            let first = buses::make(&mut before, &[music, sfx], "First");
            let second = buses::make(&mut before, &if how == "the same" { vec![] } else { vec![sfx] }, "Second");
            let room = buses::make(&mut before, &[], "Room");
            let all = buses::make(&mut before, &[first, second], "All");
            assert_eq!(buses::send(&mut before, &[music, sfx], room), 2);
            for id in [music, sfx] {
                before.sends_mut(id).unwrap()[0].level_db = moving.clone();
            }
            if how != "the same" {
                before.sends_mut(sfx).unwrap()[0].before = true;
                before.audio_tracks[1].volume_db = (-3.0).into();
                buses::send(&mut before, &[first], room);
            }
            if how == "one room each goes to" {
                buses::route(&mut before, &[room], Some(all));
            }
            if how == "sent to the last" {
                buses::route(&mut before, &[room], Some(second));
                buses::send(&mut before, &[music], all);
            }
            for (id, db) in [(first, -3.0), (second, 2.0), (room, -5.0), (all, -1.0)] {
                before.bus_mut(id).unwrap().fx = vec![gain(db)];
            }
            before.bus_mut(all).unwrap().volume_db = moving.clone();
            before.validate().unwrap();
            let heard = sound(&before, &synced(&before));
            let mut p = before.clone();
            let made = nest(&mut p, &all_clips(&before), "Part").unwrap();
            p.validate().unwrap();
            let t = p.timelines.iter().find(|t| t.media == made.timeline).unwrap();
            let at = edit::locate(&p, *made.clips.last().unwrap()).unwrap();
            let end = p.audio_tracks[at.track].bus.map_or("", |b| &p.bus(b).unwrap().name);
            assert_eq!((t.buses.len(), end, p.audio_tracks[at.track].sends.len()), (kept, out, usize::from(how == "the same")), "{how}");
            let rt = synced(&p);
            let d = heard_apart(&heard, &sound(&p, &rt));
            assert!(d < 1e-4, "{how}: {d}");
            unnest(&mut p, &rt, made.clips[0]);
            p.validate().unwrap();
            let d = heard_apart(&heard, &sound(&p, &synced(&p)));
            assert!(d < 1e-4, "back, {how}: {d}");
        }
    }

    #[test]
    fn a_part_of_a_nested_timeline_comes_back_as_that_part() {
        let mut p = crate::demo::build();
        let ids = all_clips(&p);
        let made = nest(&mut p, &ids, "Part").unwrap();
        // Only from 2 s to 8 s of it, moved to 1 s.
        for id in &made.clips {
            if let Some(e) = edit::video_event_mut(&mut p, *id) {
                (e.start, e.length, e.take_offset) = (s(1.0), s(6.0), s(2.0));
            }
            if let Some(e) = edit::audio_event_mut(&mut p, *id) {
                (e.start, e.length, e.take_offset) = (s(1.0), s(6.0), s(2.0));
            }
        }
        let rt = synced(&p);
        let times = [0.5, 1.1, 2.3, 4.0, 5.2, 6.9, 7.5];
        let seen: Vec<Frame> = times.iter().map(|t| picture(&p, &rt, *t)).collect();
        assert!(!unnest(&mut p, &rt, made.clips[0]).is_empty());
        p.validate().unwrap();
        let rt = synced(&p);
        for (t, was) in times.iter().zip(&seen) {
            let d = apart(was, &picture(&p, &rt, *t));
            assert!(d < 2e-3, "{t}: {d}");
        }
        assert!(p.video_tracks.iter().flat_map(|t| &t.events).all(|e| e.start >= s(1.0) && e.end() <= s(7.0)));

        // Changed since: what was done to it would be lost.
        let ids = all_clips(&p);
        let made = nest(&mut p, &ids, "Again").unwrap();
        edit::video_event_mut(&mut p, made.clips[0]).unwrap().playback_rate = 0.5;
        assert_eq!(unnest_check(&p, made.clips[0]), Some(Err(Kept::Changed)));
        assert!(unnest(&mut p, &rt, made.clips[0]).is_empty());
    }

    #[test]
    fn a_copy_of_a_timeline_is_its_own() {
        let mut p = crate::demo::build();
        let copy = duplicate(&mut p, Id(0), "x");
        assert_eq!(copy, None);
        let music = p.audio_tracks[0].id;
        let bus = buses::make(&mut p, &[music], "Music");
        let other = add(&mut p, "Other");
        let main = p.open_timeline.unwrap();
        let copy = duplicate(&mut p, main, "Copy").unwrap();
        p.validate().unwrap();
        let there = p.clone();
        p.go_to(copy);
        assert_eq!(p.duration(), there.duration());
        assert!(p.bus(bus).is_none() && p.audio_tracks[0].bus == Some(p.buses[0].id) && p.buses[0].name == "Music");
        let ids: HashSet<Id> = all_clips(&p).into_iter().collect();
        assert!(all_clips(&there).iter().all(|id| !ids.contains(id)));
        // Groups go with them.
        let groups = |p: &Project| p.audio_tracks.iter().flat_map(|t| &t.events).filter(|e| e.group.is_some_and(|g| p.video_tracks.iter().flat_map(|t| &t.events).any(|v| v.group == Some(g)))).count();
        assert_eq!(groups(&p), groups(&there));

        // Without the one open: another one is.
        remove_media(&mut p, &[copy, other]);
        assert_eq!((p.open_timeline, p.timelines.len(), p.timeline_names().len()), (None, 0, 0));
        assert_eq!(p.duration(), there.duration());
        p.validate().unwrap();
    }

    #[test]
    fn a_version_of_a_timeline_leaves_the_other_one_as_it_was() {
        let before = crate::demo::build();
        let mut changed = before.clone();
        (changed.settings.width, changed.settings.height) = (540, 960);
        changed.video_tracks[0].events.truncate(1);
        // One of the media it plays is not the same any more, another one is new.
        let drawn = changed.video_tracks.last().unwrap().events[0].media;
        let other = MediaSource::VideoGenerator { generator: rveg_core::PluginRef::new("rveg.gen.solid", Default::default()), width: 54, height: 96 };
        changed.media.iter_mut().find(|m| m.id == drawn).unwrap().source = other.clone();
        let extra = changed.add_media("Extra", other.clone());
        changed.video_tracks[0].events[0].media = extra;

        let mut p = before.clone();
        let id = version(&mut p, "Upright", changed.clone());
        p.validate().unwrap();
        assert_eq!((&p.settings, &p.video_tracks, &p.audio_tracks), (&before.settings, &before.video_tracks, &before.audio_tracks));
        assert!(before.media.iter().all(|m| p.media_item(m.id) == Some(m)));
        assert!(p.go_to(id));
        assert_eq!((p.settings.width, p.settings.height, p.video_tracks[0].events.len()), (540, 960, 1));
        for e in [&p.video_tracks[0].events[0], &p.video_tracks.last().unwrap().events[0]] {
            assert_eq!(p.media_item(e.media).unwrap().source, other);
        }
        let (rt, was) = (synced(&p), synced(&changed));
        assert!(apart(&picture(&changed, &was, 1.2), &picture(&p, &rt, 1.2)) < 1e-6);

        // Changed on one of them only: the other one keeps the media it had.
        let mut q = p.clone();
        own_media(&mut q, |m| m.source == other);
        assert_eq!(q.media.len(), p.media.len(), "nothing is shared");
        let main = p.timeline_names()[0].0;
        let shared = duplicate(&mut p, main, "Copy").unwrap();
        assert!(p.go_to(shared));
        let used = p.video_tracks.last().unwrap().events[0].media;
        own_media(&mut p, |m| m.id == used);
        assert_ne!(p.video_tracks.last().unwrap().events[0].media, used);
        assert!(p.timeline(main).unwrap().plays().any(|m| m == used));
        p.validate().unwrap();
    }

    #[test]
    fn a_timeline_taken_away_takes_its_clips_everywhere() {
        let mut p = crate::demo::build();
        let a = add(&mut p, "A");
        let main = p.open_timeline.unwrap();
        let rt = synced(&p);
        edit::place_media(&mut p, &rt, a, s(20.0), 0, 0);
        p.go_to(a);
        let photo = p.media.iter().find(|m| m.name == "HD photo").unwrap().id;
        let rt = synced(&p);
        edit::place_media(&mut p, &rt, photo, Time::ZERO, 0, 0);
        assert!(crate::pieces::uses(&p)[&photo] >= 2 && crate::pieces::uses(&p)[&a] == 1);
        // A media: on the timelines that are not open too.
        let mut q = p.clone();
        remove_media(&mut q, &[photo]);
        assert!(q.each_timeline().all(|t| t.plays().all(|m| m != photo)));
        q.validate().unwrap();
        remove_media(&mut p, &[a]);
        assert_eq!(p.open_timeline, None, "{main:?} is alone again");
        assert!(p.each_timeline().all(|t| t.plays().all(|m| m != a)));
        p.validate().unwrap();
    }

    #[test]
    fn undo_goes_back_to_where_it_was_done() {
        let mut d = Document::new(crate::demo::build());
        d.view.cursor = s(3.0);
        let mut a = Id(0);
        d.edit("New timeline", |p| a = add(p, "A"));
        let main = d.project.open_timeline.unwrap();
        let revision = d.revision();
        assert!(d.go_to(a) && d.revision() != revision);
        assert_eq!((d.history.len(), d.view.cursor), (1, Time::ZERO));
        d.view.cursor = s(1.0);
        d.view.region = Some((s(0.0), s(1.0)));
        d.edit("Marker", |p| { p.add_marker(Marker::new(s(0.5), "here")); });
        d.go_to(main);
        assert_eq!((d.view.cursor, d.view.region), (s(3.0), None));
        d.edit("Marker", |p| { p.add_marker(Marker::new(s(2.0), "there")); });

        // The marker of the main one, then that of A: it is opened to be seen.
        let markers = d.project.markers.len();
        d.undo();
        assert_eq!((d.project.open_timeline, d.project.markers.len()), (Some(main), markers - 1));
        d.undo();
        assert_eq!((d.project.open_timeline, d.project.markers.len()), (Some(a), 0));
        assert_eq!((d.view.cursor, d.view.region), (s(1.0), Some((s(0.0), s(1.0)))));
        d.go_to(main);
        d.redo();
        assert_eq!((d.project.open_timeline, d.project.markers.len()), (Some(a), 1));
        d.redo();
        assert_eq!((d.project.open_timeline, d.project.markers.len()), (Some(main), markers));
        // All the way back: one timeline, without a trace of the other.
        (0..3).for_each(|_| drop(d.undo()));
        assert_eq!(d.project, crate::demo::build());
        assert_eq!(d.view.cursor, s(3.0));
        (0..3).for_each(|_| drop(d.redo()));
        assert_eq!((d.project.open_timeline, d.project.markers.len(), d.project.timelines[0].markers.len()), (Some(main), markers, 1));
    }

    #[test]
    fn all_the_timelines_of_a_project_are_in_order_once_it_is_open() {
        let mut p = crate::demo::build();
        let a = add(&mut p, "A");
        let main = p.open_timeline.unwrap();
        assert!(p.go_to(a));
        let film = p.add_media("film", MediaSource::File { path: "Z:/nowhere/film.mp4".into() });
        let (picture, sound) = (p.new_id(), p.new_id());
        // The sound does not go at the speed of its picture: a file changed by hand, or a number put right on opening.
        p.video_tracks[0].add(VideoEvent { group: Some(picture), velocity: Some(Envelope::constant(0.5)), ..VideoEvent::new(picture, film, Time::ZERO, s(1.0)) });
        p.audio_tracks[0].add(AudioEvent { group: Some(picture), ..AudioEvent::new(sound, film, Time::ZERO, s(1.0)) });
        assert!(p.go_to(main));
        let mut back = Document::new(p);
        let opened = back.project.clone();
        assert!(back.go_to(a) && back.history.is_empty());
        assert_eq!(crate::edit::audio_event(&back.project, sound).unwrap().velocity, Some(Envelope::constant(0.5)));
        assert!(back.go_to(main));
        assert!(back.project == opened, "looking at it changes nothing");
    }

    #[test]
    fn going_to_another_timeline_is_nothing_to_save() {
        let dir = std::env::temp_dir().join(format!("rustyveg-timelines-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("several.rveg");
        let mut d = Document::new(crate::demo::build());
        d.save_as(&path).unwrap();
        assert!(std::fs::read_to_string(&path).unwrap().contains("\"version\": 1,"), "what an older Rustyveg reads stays so");

        let mut a = Id(0);
        d.edit("Nest", |p| a = nest(p, &all_clips(p), "A").unwrap().timeline);
        d.edit("Marker", |p| { p.add_marker(Marker::new(s(0.5), "here")); });
        d.view.cursor = s(2.0);
        d.view.region = Some((s(1.0), s(2.0)));
        d.save_as(&path).unwrap();
        assert!(std::fs::read_to_string(&path).unwrap().contains("\"version\": 2,"));
        assert!(d.go_to(a) && !d.is_dirty());
        d.view.region = Some((s(4.0), s(5.0)));
        assert!(d.is_dirty());
        d.save_as(&path).unwrap();
        d.go_to(d.project.timeline_names()[0].0);
        assert!(!d.is_dirty());
        d.go_to(a);

        // As it was left, with its history.
        let mut back = Document::open(&path).unwrap();
        assert_eq!((&back.project, &back.view, back.damage, back.history.len()), (&d.project, &d.view, None, 2));
        assert_eq!(back.view.tabs_of(&back.project).len(), 2);
        back.undo();
        assert_eq!((back.project.markers.len(), back.project.open_timeline == Some(a)), (crate::demo::build().markers.len(), false));
        assert_eq!(back.view.region, Some((s(1.0), s(2.0))));
        // The states of the history do not each have their own timelines.
        let text = std::fs::read_to_string(history_path(&path)).unwrap();
        let read = History::from_file(&text, &d.project).unwrap();
        let state = { let mut q = d.project.clone(); let mut h = read.clone(); h.undo(&mut q); q };
        assert!(state.timelines.iter().all(|t| t.media != a || !t.video_tracks.is_empty()));
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_damaged_project_does_not_go_round_in_circles() {
        let mut p = crate::demo::build();
        let (a, b) = (add(&mut p, "A"), add(&mut p, "B"));
        let main = p.open_timeline.unwrap();
        let healthy = p.clone();
        assert_eq!(p.repair(), 0);
        assert_eq!(p, healthy);
        // Each in the other, and the main one in itself.
        let put = |p: &mut Project, media: Id, in_: Id| {
            let id = p.new_id();
            p.go_to(in_);
            p.video_tracks[0].add(VideoEvent::new(id, media, s(30.0), s(1.0)));
        };
        put(&mut p, b, a);
        put(&mut p, a, b);
        put(&mut p, main, main);
        assert!(p.validate().is_err());
        // Even so, it is drawn.
        let rt = synced(&p);
        picture(&p, &rt, 30.5);
        p.go_to(a);
        let rt = synced(&p);
        picture(&p, &rt, 30.5);
        p.go_to(main);
        let read = from_json(&to_json(&p)).unwrap();
        read.validate().unwrap();
        assert_eq!(read.duration(), healthy.duration());

        // A timeline without its media, a media without its timeline, none said to be open.
        let mut p = healthy.clone();
        p.media.retain(|m| m.id != a);
        p.timelines.retain(|t| t.media != b);
        p.open_timeline = None;
        assert!(p.validate().is_err());
        assert!(p.repair() >= 3);
        p.validate().unwrap();
        assert_eq!((p.timelines.len(), p.duration()), (1, healthy.duration()));
    }

    #[test]
    fn an_earlier_state_is_put_beside_with_what_it_has_lost_since() {
        // Then: a clip nested, another one of a media that is gone now.
        let mut then = crate::demo::build();
        let clip = then.video_tracks.iter().flat_map(|t| &t.events).next().unwrap().id;
        let ids = crate::edit::with_group(&then, clip);
        let nested = nest(&mut then, &ids, "Inside").unwrap();
        let source = then.media.iter().find(|m| matches!(m.source, MediaSource::VideoGenerator { .. })).unwrap().source.clone();
        let lost = then.add_media("lost", source);
        let id = then.new_id();
        then.video_tracks[0].add(VideoEvent::new(id, lost, s(100.0), s(1.0)));
        let id = then.new_id();
        then.markers.push(Marker { id, ..Marker::new(s(1.0), "then") });
        then.validate().unwrap();
        // Now: neither, and what is inside the nested timeline is another thing.
        let mut now = then.clone();
        remove_media(&mut now, &[lost]);
        let inside = nested.timeline;
        let open = now.open_timeline.unwrap();
        now.go_to(inside);
        let id = now.new_id();
        now.markers.push(Marker { id, ..Marker::new(s(0.5), "now") });
        now.go_to(open);
        let before = now.clone();

        let new = bring(&mut now, &then, &|own| format!("{own} (then)"));
        now.validate().unwrap();
        assert_eq!(now.open_timeline, before.open_timeline, "one stays where one is");
        assert_eq!((&now.video_tracks, &now.audio_tracks, &now.markers), (&before.video_tracks, &before.audio_tracks, &before.markers));
        assert!(before.media.iter().all(|m| now.media_item(m.id) == Some(m)), "nothing of now is changed");
        let names: Vec<String> = now.timeline_names().iter().map(|t| t.1.to_owned()).collect();
        assert_eq!(names.iter().filter(|n| n.ends_with(" (then)")).count(), 2, "{names:?}");
        // It shows the same picture as then, all through, and sounds the same.
        let seen = seen_on(&now, new);
        let (rt, was) = (synced(&now), synced(&then));
        for t in [0.2, 1.0, 3.0, 100.5] {
            assert!(apart(&picture(&seen, &rt, t), &picture(&then, &was, t)) < 1e-5, "at {t}");
        }
        assert!(heard_apart(&sound(&seen, &rt), &sound(&then, &was)) < 1e-5);
        assert_eq!(seen.markers.len(), then.markers.len());
        // Nothing changed since: only its timeline is new, all that it plays is shared.
        let mut same = then.clone();
        let count = same.media.len();
        bring(&mut same, &then, &|own| own.into());
        same.validate().unwrap();
        assert_eq!(same.media.len(), count + 1);
    }

    #[test]
    fn another_timeline_is_looked_at_without_going_there() {
        let mut p = crate::demo::build();
        assert!(matches!(seen_on(&p, Id(9999)), std::borrow::Cow::Borrowed(_)));
        let new = add(&mut p, "Empty");
        let main = p.open_timeline.unwrap();
        assert!(matches!(seen_on(&p, main), std::borrow::Cow::Borrowed(_)), "already open");
        assert_eq!((seen_on(&p, new).duration(), p.open_timeline), (Time::ZERO, Some(main)));
    }
}
