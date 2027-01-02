//! What differs between two states of a project: a version kept yesterday and the montage as it is
//! now, for instance.
//!
//! **What is counted.** A clip is a picture with its own sounds (same media, same group), counted
//! once; a sound by itself is one too. Clips are told apart by their numbers, which they keep as long
//! as they live: one that moved is not one removed and one added. A clip that was cut is not either:
//! its pieces, which are new, play parts of it that it does not play any more. Pasted elsewhere after
//! having been cut out, it has moved.
//!
//! **What is never missed.** The list is empty if, and only if, nothing differs but the timeline that
//! is open: what has no name of its own is said as [`What::Other`].

use std::collections::{HashMap, HashSet};

use rveg_core::{FrameRate, Id, Param, PluginRef, Time, tr};
use rveg_video::color::Grade;
use serde::Serialize;
use serde_json::Value;

use crate::attributes::Part;
use crate::loud::Loudness;
use crate::model::*;
use crate::subtitles::TITLE;

/// What a clip is, to whoever reads the list.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub enum Sort {
    Clip,
    Title,
    Sound,
}

/// What a track, a bus or an output has.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub enum Has {
    Name,
    Fx,
    Volume,
    Balance,
    Opacity,
    Colors,
    Matte,
    Mute,
    Solo,
    Bus,
    Sends,
    Ducking,
    Folder,
    Subtitles,
    Loudness,
}

#[derive(Clone, Debug, PartialEq)]
pub enum What {
    // ---- The project
    Rate { from: FrameRate, to: FrameRate },
    /// Its sound format, HDR.
    Settings,
    // ---- Its timelines
    TimelineAdded,
    TimelineRemoved,
    TimelineNamed { from: String },
    Size { from: (u32, u32), to: (u32, u32) },
    MotionBlur,
    // ---- Their clips
    Added(Sort),
    Removed(Sort),
    /// To the timeline of this media.
    Elsewhere(Id),
    /// Into so many pieces, all together.
    Cut { pieces: usize },
    Trimmed,
    /// All of them by as much; `None`: each its own way.
    Moved { by: Option<Time> },
    /// To another track.
    Lane,
    /// They play another part of their media, at the same place.
    Slipped,
    /// They play another media.
    Replaced,
    Take,
    Camera,
    Part(Part),
    Transition,
    Stabilized,
    Attached,
    Off,
    On,
    /// Something else of clips.
    Clips,
    // ---- Their tracks and their outputs
    TracksAdded(Vec<String>),
    TracksRemoved(Vec<String>),
    TracksOrdered,
    Track { name: String, has: Vec<Has> },
    TrackFolders,
    BusesAdded(Vec<String>),
    BusesRemoved(Vec<String>),
    Bus { name: String, has: Vec<Has> },
    /// The sound of the whole timeline.
    Master(Vec<Has>),
    /// The picture of the whole timeline.
    Output(Vec<Has>),
    MarkersAdded,
    MarkersRemoved,
    MarkersChanged,
    /// Where the timeline ends.
    Length { from: Time, to: Time },
    // ---- The media
    MediaAdded,
    MediaRemoved,
    MediaChanged,
    /// Their folders, tags, colors, notes.
    MediaTidied,
    /// Nothing that has a name.
    Other,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Change {
    /// The media of the timeline it is on; `None`: of the project, or of its only timeline.
    pub timeline: Option<Id>,
    pub what: What,
    /// The clips, the markers or the media it is about: in the state after, or in the one before for
    /// what is gone.
    pub ids: Vec<Id>,
    /// How many: of clips, not of what they are made of.
    pub count: usize,
}

/// How a clip differs, to be drawn.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum State {
    /// Only there.
    Alone,
    Moved,
    Changed,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Changes {
    pub all: Vec<Change>,
    /// The clips that differ, sounds of pictures too: in the state before, and in the one after.
    pub before: HashMap<Id, State>,
    pub after: HashMap<Id, State>,
}

impl Changes {
    pub fn is_empty(&self) -> bool {
        self.all.is_empty()
    }
}

/// All that a timeline is made of, open or not.
#[derive(Clone, Copy, PartialEq, Serialize)]
struct Sheet<'a> {
    media: Option<Id>,
    size: (u32, u32),
    motion_blur: Option<MotionBlur>,
    video: &'a [VideoTrack],
    audio: &'a [AudioTrack],
    buses: &'a [Bus],
    output_fx: &'a [PluginRef],
    output_grade: &'a Option<Grade>,
    master_fx: &'a [PluginRef],
    master_volume: &'a Param,
    loudness: &'a Option<Loudness>,
    markers: &'a [Marker],
    folders: &'a [Folder],
}

fn sheets(p: &Project) -> Vec<Sheet<'_>> {
    let open = Sheet {
        media: p.open_timeline,
        size: (p.settings.width, p.settings.height),
        motion_blur: p.settings.motion_blur,
        video: &p.video_tracks,
        audio: &p.audio_tracks,
        buses: &p.buses,
        output_fx: &p.video_output_fx,
        output_grade: &p.video_output_grade,
        master_fx: &p.master_fx,
        master_volume: &p.master_volume_db,
        loudness: &p.loudness,
        markers: &p.markers,
        folders: &p.folders,
    };
    let others = p.timelines.iter().map(|t| Sheet {
        media: Some(t.media),
        size: (t.width, t.height),
        motion_blur: t.motion_blur,
        video: &t.video_tracks,
        audio: &t.audio_tracks,
        buses: &t.buses,
        output_fx: &t.video_output_fx,
        output_grade: &t.video_output_grade,
        master_fx: &t.master_fx,
        master_volume: &t.master_volume_db,
        loudness: &t.loudness,
        markers: &t.markers,
        folders: &t.folders,
    });
    std::iter::once(open).chain(others).collect()
}

impl Sheet<'_> {
    fn tracks(&self) -> HashSet<Id> {
        self.video.iter().map(|t| t.id).chain(self.audio.iter().map(|t| t.id)).collect()
    }

    fn end(&self) -> Time {
        crate::timelines::Tracks { media: self.media, video: self.video, audio: self.audio }.end()
    }
}

/// The timelines of both states, two by two. A project with a single timeline does not name it: its
/// tracks tell which one it is among several.
fn pairs<'a, 'b>(a: &[Sheet<'a>], b: &[Sheet<'b>]) -> Vec<(Option<Sheet<'a>>, Option<Sheet<'b>>)> {
    let mut left: Vec<Sheet<'b>> = b.to_vec();
    let mut out: Vec<(Option<Sheet<'a>>, Option<Sheet<'b>>)> = Vec::new();
    for from in a {
        let same = |to: &Sheet| match (from.media, to.media) {
            (Some(x), Some(y)) => x == y,
            (None, None) => true,
            _ => !from.tracks().is_disjoint(&to.tracks()),
        };
        // (Without any track in common, the timeline of one is the first of the other.)
        let at = left.iter().position(same).or_else(|| (from.media.is_none() && !left.is_empty()).then_some(0));
        out.push((Some(*from), at.map(|i| left.remove(i))));
    }
    // The only timeline of the state after may be any of those before.
    if let Some(i) = left.iter().position(|to| to.media.is_none())
        && let Some(pair) = out.iter_mut().find(|p| p.1.is_none())
    {
        pair.1 = Some(left.remove(i));
    }
    out.extend(left.into_iter().map(|to| (None, Some(to))));
    out
}

/// A picture or a sound on a track.
#[derive(Clone, Copy)]
struct Event<'a> {
    id: Id,
    /// The picture it is the sound of; itself otherwise.
    owner: Id,
    track: Id,
    start: Time,
    length: Time,
    offset: Time,
    media: Id,
    picture: Option<&'a VideoEvent>,
    sound: Option<&'a AudioEvent>,
}

impl Event<'_> {
    fn end(&self) -> Time {
        self.start + self.length
    }

    fn sort(&self) -> Sort {
        match self.picture {
            None => Sort::Sound,
            Some(e) if e.fx.iter().any(|f| f.plugin == TITLE) => Sort::Title,
            Some(_) => Sort::Clip,
        }
    }

    /// The part of its media that it plays (s).
    fn plays(&self) -> (f64, f64) {
        match (self.picture, self.sound) {
            (Some(e), _) => (e.source_seconds(Time::ZERO), e.source_seconds(e.length)),
            (_, Some(e)) => {
                let (from, to) = e.played();
                (from.seconds(), to.seconds())
            }
            _ => (0.0, 0.0),
        }
    }

    /// Both play the same thing, but for which part of it: the words of a title are what it plays.
    fn is_like(&self, other: &Event) -> bool {
        let words = |e: &Event| e.picture.and_then(|e| e.fx.iter().find(|f| f.plugin == TITLE).cloned());
        let camera = |e: &Event| e.picture.and_then(|e| e.camera);
        let stream = |e: &Event| e.sound.map(|e| e.stream);
        self.media == other.media && self.picture.is_some() == other.picture.is_some() && camera(self) == camera(other) && stream(self) == stream(other) && !differs(&words(self), &words(other))
    }
}

/// The pieces of one media in one group: from when to when, and which clip.
type Pieces = Vec<(Time, Time, Id)>;

/// What is on a timeline, in the order of its tracks, and where each is among them.
fn events<'a>(s: &Sheet<'a>) -> (Vec<Event<'a>>, HashMap<Id, usize>) {
    let mut out: Vec<Event<'a>> = Vec::new();
    // The pictures of each group: several pieces of a media may be in one.
    let mut pictures: HashMap<(Id, Id), Pieces> = HashMap::new();
    for t in s.video {
        for e in &t.events {
            if let Some(group) = e.group {
                pictures.entry((group, e.media)).or_default().push((e.start, e.end(), e.id));
            }
            out.push(Event { id: e.id, owner: e.id, track: t.id, start: e.start, length: e.length, offset: e.take_offset, media: e.media, picture: Some(e), sound: None });
        }
    }
    for t in s.audio {
        for e in &t.events {
            let own = e.group.and_then(|g| pictures.get(&(g, e.media))).and_then(|all| all.iter().max_by_key(|(from, to, _)| (*to).min(e.end()) - (*from).max(e.start)));
            out.push(Event { id: e.id, owner: own.map_or(e.id, |o| o.2), track: t.id, start: e.start, length: e.length, offset: e.take_offset, media: e.media, picture: None, sound: Some(e) });
        }
    }
    let at = out.iter().enumerate().map(|(i, e)| (e.id, i)).collect();
    (out, at)
}

/// Those of a list, each once.
#[derive(Default)]
struct Found {
    all: Vec<(What, Vec<Id>, HashSet<Id>)>,
}

impl Found {
    fn add(&mut self, what: What, id: Id) {
        let at = self.all.iter().position(|(w, ..)| *w == what).unwrap_or_else(|| {
            self.all.push((what, Vec::new(), HashSet::new()));
            self.all.len() - 1
        });
        let (_, ids, seen) = &mut self.all[at];
        if seen.insert(id) {
            ids.push(id);
        }
    }

    fn take(&mut self, what: &What) -> Option<Vec<Id>> {
        self.all.iter().position(|(w, ..)| w == what).map(|i| self.all.remove(i).1)
    }
}

/// What differs from one picture to the same one later, but for where it is. `trimmed`: its edges moved,
/// and the keyframes with them, which nobody touched.
fn in_picture(a: &VideoEvent, b: &VideoEvent, trimmed: bool) -> Vec<What> {
    let not = Compared { trimmed };
    let words = |e: &VideoEvent| e.fx.iter().find(|f| f.plugin == TITLE).cloned();
    let fx = |e: &VideoEvent| e.fx.iter().filter(|f| f.plugin != TITLE).cloned().collect::<Vec<PluginRef>>();
    let playing = |e: &VideoEvent| e.takes.as_ref().map(|t| t.playing);
    let mut out = Vec::new();
    let mut say = |differs: bool, what: What| {
        if differs {
            out.push(what);
        }
    };
    say(not.differ(&a.takes, &b.takes), What::Take);
    let taken = playing(a) != playing(b);
    say(not.differ(&a.media, &b.media) && !taken, What::Replaced);
    say(not.differ(&a.camera, &b.camera) && !taken, What::Camera);
    say(!a.off && b.off, What::Off);
    say(a.off && !b.off, What::On);
    say(not.differ(&a.playback_rate, &b.playback_rate) || not.differ(&a.velocity, &b.velocity) || not.differ(&a.loop_media, &b.loop_media) || not.differ(&a.resample, &b.resample), What::Part(Part::Speed));
    say(not.differ(&a.pan_crop, &b.pan_crop), What::Part(Part::Frame));
    say(not.differ(&words(a), &words(b)), What::Part(Part::Text));
    say(not.differ(&fx(a), &fx(b)), What::Part(Part::Fx));
    say(not.differ(&a.grade, &b.grade), What::Part(Part::Colors));
    say(not.differ(&a.opacity, &b.opacity) || not.differ(&a.blend, &b.blend), What::Part(Part::Opacity));
    say(not.differ(&a.fade_in, &b.fade_in) || not.differ(&a.fade_out, &b.fade_out) || not.differ(&a.fade_in_transition, &b.fade_in_transition) || not.differ(&a.fade_out_transition, &b.fade_out_transition), What::Part(Part::Fades));
    say(not.differ(&a.transition, &b.transition) || not.differ(&a.transition_curve, &b.transition_curve) || not.differ(&a.transition_keys, &b.transition_keys), What::Transition);
    say(not.differ(&a.stabilize, &b.stabilize), What::Stabilized);
    say(not.differ(&a.attach, &b.attach), What::Attached);
    out
}

fn in_sound(a: &AudioEvent, b: &AudioEvent, trimmed: bool) -> Vec<What> {
    let not = Compared { trimmed };
    let playing = |e: &AudioEvent| e.takes.as_ref().map(|t| t.playing);
    let mut out = Vec::new();
    let mut say = |differs: bool, what: What| {
        if differs {
            out.push(what);
        }
    };
    say(not.differ(&a.takes, &b.takes), What::Take);
    say((not.differ(&a.media, &b.media) || not.differ(&a.stream, &b.stream)) && playing(a) == playing(b), What::Replaced);
    say(!a.off && b.off, What::Off);
    say(a.off && !b.off, What::On);
    say(not.differ(&a.playback_rate, &b.playback_rate) || not.differ(&a.velocity, &b.velocity) || not.differ(&a.follows, &b.follows), What::Part(Part::Speed));
    say(not.differ(&a.gain_db, &b.gain_db) || not.differ(&a.volume, &b.volume), What::Part(Part::Volume));
    say(not.differ(&a.fx, &b.fx), What::Part(Part::SoundFx));
    say(not.differ(&a.pitch, &b.pitch) || not.differ(&a.semitones, &b.semitones) || not.differ(&a.natural, &b.natural), What::Part(Part::Pitch));
    say(not.differ(&a.fade_in, &b.fade_in) || not.differ(&a.fade_out, &b.fade_out), What::Part(Part::SoundFades));
    say(not.differ(&a.transition_curve, &b.transition_curve), What::Transition);
    out
}

/// So little of a media (s) is an edge: a cut falls between two frames.
const EDGE: f64 = 0.002;

/// The order in which what happened to clips is told.
fn rank(what: &What) -> usize {
    match what {
        What::Added(_) => 0,
        What::Removed(_) => 1,
        What::Elsewhere(_) => 2,
        What::Cut { .. } => 3,
        What::Trimmed => 4,
        What::Moved { .. } => 5,
        What::Lane => 6,
        What::Slipped => 7,
        What::Replaced => 8,
        What::Take => 9,
        What::Camera => 10,
        What::Part(p) => 11 + Part::ALL.iter().position(|q| q == p).unwrap_or(0),
        What::Transition => 30,
        What::Stabilized => 31,
        What::Attached => 32,
        What::Off => 33,
        What::On => 34,
        _ => 35,
    }
}

struct Reader {
    frame: Time,
    /// The timeline each event is on, before and after.
    was: HashMap<Id, Option<Id>>,
    is: HashMap<Id, Option<Id>>,
    out: Changes,
    /// Its timelines are told apart.
    several: bool,
}

impl Reader {
    fn say(&mut self, timeline: Option<Id>, what: What, ids: Vec<Id>, count: usize) {
        self.out.all.push(Change { timeline: timeline.filter(|_| self.several), what, ids, count });
    }

    fn clips(&mut self, a: &Sheet, b: &Sheet) {
        let on = b.media.or(a.media);
        let ((old, old_at), (new, new_at)) = (events(a), events(b));
        // Numbered the same, or put back elsewhere: the same clip.
        let mut same: Vec<(usize, usize)> = old.iter().enumerate().filter_map(|(i, e)| new_at.get(&e.id).map(|j| (i, *j))).collect();
        let mut gone: Vec<usize> = (0..old.len()).filter(|i| !new_at.contains_key(&old[*i].id)).collect();
        let mut born: Vec<usize> = (0..new.len()).filter(|j| !old_at.contains_key(&new[*j].id)).collect();
        // Those that went to another timeline, or came from one.
        let mut found = Found::default();
        gone.retain(|i| {
            let e = &old[*i];
            let there = self.is.get(&e.id).copied().flatten();
            if let Some(there) = there {
                self.out.before.insert(e.id, State::Alone);
                if old_at.get(&e.owner).is_none_or(|o| !new_at.contains_key(&old[*o].id)) {
                    found.add(What::Elsewhere(there), e.owner);
                }
            }
            there.is_none()
        });
        born.retain(|j| {
            let came = self.was.contains_key(&new[*j].id);
            if came {
                self.out.after.insert(new[*j].id, State::Alone);
            }
            !came
        });
        let played: HashMap<usize, (f64, f64)> = if born.is_empty() { HashMap::new() } else { (0..old.len()).map(|i| (i, old[i].plays())).collect() };
        let mut by_media: HashMap<Id, Vec<usize>> = HashMap::new();
        for (i, e) in old.iter().enumerate().filter(|_| !born.is_empty()) {
            by_media.entry(e.media).or_default().push(i);
        }
        let near = |x: f64, y: f64| (x - y).abs() <= EDGE;
        // Cut out here and pasted there.
        let mut left: HashSet<usize> = gone.iter().copied().collect();
        born.retain(|j| {
            let e = &new[*j];
            let (from, to) = e.plays();
            let from_there = by_media.get(&e.media).into_iter().flatten().copied().find(|i| left.contains(i) && old[*i].length == e.length && near(played[i].0, from) && near(played[i].1, to) && old[*i].is_like(e));
            if let Some(i) = from_there {
                left.remove(&i);
                same.push((i, *j));
            }
            from_there.is_none()
        });
        gone.retain(|i| left.contains(i));
        // The pieces of what was cut.
        let mut cut: HashMap<usize, Vec<Id>> = HashMap::new();
        let still: HashMap<usize, (f64, f64)> = if born.is_empty() { HashMap::new() } else { same.iter().map(|(i, j)| (*i, new[*j].plays())).collect() };
        born.retain(|j| {
            let e = &new[*j];
            let (from, to) = e.plays();
            let of = by_media.get(&e.media).into_iter().flatten().copied().find(|i| {
                let (a, b) = played[i];
                let within = a.min(b) - EDGE <= from.min(to) && from.max(to) <= a.max(b) + EDGE;
                // What plays all of it still, or that part of it, was copied rather than cut.
                let apart = still.get(i).is_none_or(|(c, d)| from.max(to).min(c.max(*d)) - from.min(to).max(c.min(*d)) <= EDGE);
                within && apart && old[*i].is_like(e)
            });
            if let Some(i) = of {
                cut.entry(i).or_default().push(e.id);
                self.out.after.insert(e.id, State::Changed);
            }
            of.is_none()
        });
        let was_cut: HashSet<usize> = cut.keys().copied().collect();
        let mut pieces: Vec<Id> = Vec::new();
        let mut whole = 0;
        let mut order: Vec<usize> = cut.keys().copied().filter(|i| old[*i].owner == old[*i].id).collect();
        order.sort_unstable();
        for i in order {
            whole += 1;
            pieces.extend(same.iter().find(|s| s.0 == i).map(|s| new[s.1].id));
            pieces.extend(&cut[&i]);
        }
        for i in &was_cut {
            self.out.before.insert(old[*i].id, State::Changed);
        }
        gone.retain(|i| !was_cut.contains(i));

        // A sound goes with its picture, unless the picture stays without it.
        let gone_ids: HashSet<Id> = gone.iter().map(|i| old[*i].id).collect();
        let born_ids: HashSet<Id> = born.iter().map(|j| new[*j].id).collect();
        for i in gone {
            let e = &old[i];
            self.out.before.insert(e.id, State::Alone);
            if e.owner == e.id || !gone_ids.contains(&e.owner) {
                found.add(What::Removed(e.sort()), e.id);
            }
        }
        for j in born {
            let e = &new[j];
            self.out.after.insert(e.id, State::Alone);
            // (The sound of a piece is a piece.)
            if e.owner == e.id || !(born_ids.contains(&e.owner) || pieces.contains(&e.owner)) {
                found.add(What::Added(e.sort()), e.id);
            }
        }

        // What is still there, and how.
        let moved_by: HashMap<Id, (Time, Time)> = same.iter().map(|(i, j)| (new[*j].id, (new[*j].start - old[*i].start, new[*j].end() - old[*i].end()))).collect();
        let lane_of: HashMap<Id, bool> = same.iter().map(|(i, j)| (new[*j].id, new[*j].track != old[*i].track)).collect();
        let mut moves: Vec<(Time, Vec<Id>)> = Vec::new();
        let mut move_at: HashMap<Time, usize> = HashMap::new();
        for (i, j) in same {
            let (e, now) = (&old[i], &new[j]);
            let (first, last) = (now.start - e.start, now.end() - e.end());
            let mut what = match (e.picture, now.picture, e.sound, now.sound) {
                (Some(x), Some(y), ..) => in_picture(x, y, first != last),
                (.., Some(x), Some(y)) => in_sound(x, y, first != last),
                _ => vec![What::Clips],
            };
            let speed = what.contains(&What::Part(Part::Speed));
            // A sound that goes with its picture, to the frame, says nothing that the picture does not.
            let with_picture = now.owner != now.id && moved_by.get(&now.owner).is_some_and(|(a, b)| (first - *a).0.abs() < self.frame.0 && (last - *b).0.abs() < self.frame.0);
            let mut moves_only = false;
            if !with_picture || e.track != now.track {
                let anchored = now.start - now.offset == e.start - e.offset && !speed;
                let moved = first != Time::ZERO && last != Time::ZERO && (first == last || !anchored);
                if moved && !with_picture {
                    let at = *move_at.entry(first).or_insert_with(|| {
                        moves.push((first, Vec::new()));
                        moves.len() - 1
                    });
                    if moves[at].1.last() != Some(&now.owner) {
                        moves[at].1.push(now.owner);
                    }
                    moves_only = true;
                }
                if e.track != now.track {
                    // (A sound whose picture changed track went with it.)
                    if (!moved || with_picture) && (now.owner == now.id || !lane_of.get(&now.owner).is_some_and(|l| *l)) {
                        found.add(What::Lane, now.id);
                    }
                    moves_only = true;
                }
                if first != last && !speed && !was_cut.contains(&i) && !with_picture {
                    what.push(What::Trimmed);
                } else if first == last && now.offset != e.offset && !speed && !with_picture && !what.contains(&What::Take) {
                    what.push(What::Slipped);
                }
            }
            let differs = match (e.picture, now.picture, e.sound, now.sound) {
                (Some(x), Some(y), ..) => differs(x, y),
                (.., Some(x), Some(y)) => differs(x, y),
                _ => true,
            };
            let placed = first != Time::ZERO || last != Time::ZERO || e.offset != now.offset;
            if differs && what.is_empty() && !placed && e.id == now.id {
                what.push(What::Clips);
            }
            if !what.is_empty() || was_cut.contains(&i) || (with_picture && placed && first != last) {
                self.out.before.insert(e.id, State::Changed);
                self.out.after.insert(now.id, State::Changed);
            } else if moves_only || placed {
                self.out.before.insert(e.id, State::Moved);
                self.out.after.insert(now.id, State::Moved);
            }
            for w in what {
                found.add(w, now.owner);
            }
        }

        if whole > 0 {
            let n = pieces.len();
            self.say(on, What::Cut { pieces: n }, pieces, whole);
        }
        // Those that moved together are told together; the others, as so many that moved.
        moves.sort_by_key(|(_, ids)| std::cmp::Reverse(ids.len()));
        let total: usize = moves.iter().map(|m| m.1.len()).sum();
        let mut rest: Vec<Id> = Vec::new();
        let few = moves.len() <= 2;
        for (by, ids) in moves {
            if few || (ids.len() >= 3 && ids.len() * 2 >= total) {
                let n = ids.len();
                self.say(on, What::Moved { by: Some(by) }, ids, n);
            } else {
                rest.extend(ids);
            }
        }
        let mut seen = HashSet::new();
        rest.retain(|id| seen.insert(*id));
        if !rest.is_empty() {
            let n = rest.len();
            self.say(on, What::Moved { by: None }, rest, n);
        }
        // Titles and sounds after clips, whatever came first.
        for sort in [Sort::Clip, Sort::Title, Sort::Sound] {
            for what in [What::Added(sort), What::Removed(sort)] {
                if let Some(ids) = found.take(&what) {
                    let n = ids.len();
                    self.say(on, what, ids, n);
                }
            }
        }
        for (what, ids, _) in found.all {
            let n = ids.len();
            self.say(on, what, ids, n);
        }
    }

    fn tracks(&mut self, a: &Sheet, b: &Sheet) {
        let on = b.media.or(a.media);
        let names = |s: &Sheet| -> Vec<(Id, String)> { s.video.iter().enumerate().map(|(i, t)| (t.id, called(&t.name, Row::Video, i))).chain(s.audio.iter().enumerate().map(|(i, t)| (t.id, called(&t.name, Row::Audio, i)))).collect() };
        self.names(on, &names(a), &names(b), What::TracksAdded, What::TracksRemoved);
        let order = |s: &Sheet, other: &Sheet| -> (Vec<Id>, Vec<Id>) {
            let there = other.tracks();
            (s.video.iter().map(|t| t.id).filter(|id| there.contains(id)).collect(), s.audio.iter().map(|t| t.id).filter(|id| there.contains(id)).collect())
        };
        if order(a, b) != order(b, a) {
            self.say(on, What::TracksOrdered, Vec::new(), 1);
        }
        for (i, now) in b.video.iter().enumerate() {
            let Some(was) = a.video.iter().find(|t| t.id == now.id) else { continue };
            let has = [
                (differs(&was.name, &now.name), Has::Name),
                (differs(&was.fx, &now.fx), Has::Fx),
                (differs(&was.opacity, &now.opacity) || differs(&was.blend, &now.blend), Has::Opacity),
                (differs(&was.grade, &now.grade), Has::Colors),
                (differs(&was.matte, &now.matte), Has::Matte),
                (differs(&was.muted, &now.muted), Has::Mute),
                (differs(&was.solo, &now.solo), Has::Solo),
                (differs(&was.folder, &now.folder), Has::Folder),
                (differs(&was.subtitles, &now.subtitles), Has::Subtitles),
            ];
            self.has(on, &has, |has| What::Track { name: called(&now.name, Row::Video, i), has });
        }
        for (i, now) in b.audio.iter().enumerate() {
            let Some(was) = a.audio.iter().find(|t| t.id == now.id) else { continue };
            let has = [
                (differs(&was.name, &now.name), Has::Name),
                (differs(&was.fx, &now.fx), Has::Fx),
                (differs(&was.volume_db, &now.volume_db), Has::Volume),
                (differs(&(&was.pan, &was.around), &(&now.pan, &now.around)), Has::Balance),
                (differs(&was.muted, &now.muted), Has::Mute),
                (differs(&was.solo, &now.solo), Has::Solo),
                (differs(&was.bus, &now.bus), Has::Bus),
                (differs(&sent(&was.sends), &sent(&now.sends)), Has::Sends),
                (differs(&was.duck, &now.duck), Has::Ducking),
                (differs(&was.folder, &now.folder), Has::Folder),
            ];
            self.has(on, &has, |has| What::Track { name: called(&now.name, Row::Audio, i), has });
        }
        if a.folders != b.folders {
            self.say(on, What::TrackFolders, Vec::new(), 1);
        }
        let names = |s: &Sheet| -> Vec<(Id, String)> { s.buses.iter().enumerate().map(|(i, t)| (t.id, called(&t.name, Row::Bus, i))).collect() };
        self.names(on, &names(a), &names(b), What::BusesAdded, What::BusesRemoved);
        for (i, now) in b.buses.iter().enumerate() {
            let Some(was) = a.buses.iter().find(|t| t.id == now.id) else { continue };
            let has = [
                (differs(&was.name, &now.name), Has::Name),
                (differs(&was.fx, &now.fx), Has::Fx),
                (differs(&was.volume_db, &now.volume_db), Has::Volume),
                (differs(&(&was.pan, &was.around), &(&now.pan, &now.around)), Has::Balance),
                (differs(&was.muted, &now.muted), Has::Mute),
                (differs(&was.solo, &now.solo), Has::Solo),
                (differs(&was.bus, &now.bus), Has::Bus),
                (differs(&sent(&was.sends), &sent(&now.sends)), Has::Sends),
                (differs(&was.duck, &now.duck), Has::Ducking),
            ];
            self.has(on, &has, |has| What::Bus { name: called(&now.name, Row::Bus, i), has });
        }
        self.has(on, &[(differs(&a.master_fx, &b.master_fx), Has::Fx), (differs(&a.master_volume, &b.master_volume), Has::Volume), (differs(&a.loudness, &b.loudness), Has::Loudness)], What::Master);
        self.has(on, &[(differs(&a.output_fx, &b.output_fx), Has::Fx), (differs(&a.output_grade, &b.output_grade), Has::Colors)], What::Output);
    }

    fn names(&mut self, on: Option<Id>, a: &[(Id, String)], b: &[(Id, String)], added: fn(Vec<String>) -> What, removed: fn(Vec<String>) -> What) {
        for (from, to, what) in [(a, b, added), (b, a, removed)] {
            let known: HashSet<Id> = from.iter().map(|t| t.0).collect();
            let new: Vec<String> = to.iter().filter(|t| !known.contains(&t.0)).map(|t| t.1.clone()).collect();
            if !new.is_empty() {
                let n = new.len();
                self.say(on, what(new), Vec::new(), n);
            }
        }
    }

    fn has(&mut self, on: Option<Id>, all: &[(bool, Has)], what: impl FnOnce(Vec<Has>) -> What) {
        let has: Vec<Has> = all.iter().filter(|h| h.0).map(|h| h.1).collect();
        if !has.is_empty() {
            self.say(on, what(has), Vec::new(), 1);
        }
    }

    /// Things with a number each: those added, removed, changed.
    fn things<T>(&mut self, on: Option<Id>, (a, b): (&[T], &[T]), id: impl Fn(&T) -> Id, whats: [What; 3], changed: impl Fn(&T, &T) -> bool) {
        let was: HashMap<Id, &T> = a.iter().map(|t| (id(t), t)).collect();
        let is: HashSet<Id> = b.iter().map(&id).collect();
        let added: Vec<Id> = b.iter().map(&id).filter(|i| !was.contains_key(i)).collect();
        let removed: Vec<Id> = a.iter().map(&id).filter(|i| !is.contains(i)).collect();
        let others: Vec<Id> = b.iter().filter(|t| was.get(&id(t)).is_some_and(|x| changed(x, t))).map(&id).collect();
        for (what, ids) in whats.into_iter().zip([added, removed, others]) {
            if !ids.is_empty() {
                let n = ids.len();
                self.say(on, what, ids, n);
            }
        }
    }
}

/// Whether both are the same montage: which timeline is open does not count, nor the next number.
pub fn same(a: &Project, b: &Project) -> bool {
    let (left, right) = (sheets(a), sheets(b));
    let own = |p: &Project| {
        let mut s = p.settings.clone();
        (s.width, s.height, s.motion_blur) = (0, 0, None);
        s
    };
    let kept = !differs(&own(a), &own(b)) && !differs(&a.media, &b.media) && !differs(&a.media_folders, &b.media_folders);
    kept && left.len() == right.len() && left.iter().all(|s| right.iter().any(|t| s.media == t.media && !differs(s, t)))
}

/// What is sent, drawn on the timeline or not.
fn sent(sends: &[Sent]) -> Vec<Sent> {
    sends.iter().map(|s| Sent { show: false, ..s.clone() }).collect()
}

#[derive(Copy, Clone)]
enum Row {
    Video,
    Audio,
    Bus,
}

/// The name of a track or a bus, the `i`-th of its kind from 0: one without a name is said by its number.
fn called(name: &str, row: Row, i: usize) -> String {
    if !name.trim().is_empty() {
        return name.to_owned();
    }
    match row {
        Row::Video => tr!("Video {n}", n = i + 1),
        Row::Audio => tr!("Audio {n}", n = i + 1),
        Row::Bus => tr!("Bus {n}", n = i + 1),
    }
}

/// Whether two things differ: a number read back from a file may not be the very one that was
/// written, by a hair, and nobody changed it.
fn differs<T: PartialEq + Serialize>(a: &T, b: &T) -> bool {
    a != b && !matches!((serde_json::to_value(a), serde_json::to_value(b)), (Ok(a), Ok(b)) if near(&a, &b))
}

/// How the settings of a clip are compared.
#[derive(Clone, Copy)]
struct Compared {
    /// Whatever the instants of the keyframes.
    trimmed: bool,
}

impl Compared {
    fn differ<T: PartialEq + Serialize>(self, a: &T, b: &T) -> bool {
        let timeless = |v: &T| serde_json::to_value(v).map(|mut v| {
            without_times(&mut v);
            v
        });
        differs(a, b) && !(self.trimmed && matches!((timeless(a), timeless(b)), (Ok(a), Ok(b)) if near(&a, &b)))
    }
}

/// Keyframes without their instants.
fn without_times(v: &mut Value) {
    match v {
        Value::Array(all) => all.iter_mut().for_each(without_times),
        Value::Object(all) => {
            if all.contains_key("value") {
                all.remove("time");
            }
            all.values_mut().for_each(without_times);
        }
        _ => {}
    }
}

fn near(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Number(x), Value::Number(y)) => x == y || matches!((x.as_f64(), y.as_f64()), (Some(x), Some(y)) if !a.is_i64() && (x - y).abs() <= 1e-12 * x.abs().max(y.abs())),
        (Value::Array(x), Value::Array(y)) => x.len() == y.len() && x.iter().zip(y).all(|(x, y)| near(x, y)),
        (Value::Object(x), Value::Object(y)) => x.len() == y.len() && x.iter().all(|(k, x)| y.get(k).is_some_and(|y| near(x, y))),
        _ => a == b,
    }
}

/// What changed from `a` to `b`, the most telling first.
pub fn between(a: &Project, b: &Project) -> Changes {
    let (left, right) = (sheets(a), sheets(b));
    let places = |all: &[Sheet]| -> HashMap<Id, Option<Id>> {
        let ids = |s: &Sheet| -> Vec<Id> { s.video.iter().flat_map(|t| &t.events).map(|e| e.id).chain(s.audio.iter().flat_map(|t| &t.events).map(|e| e.id)).collect() };
        all.iter().flat_map(|s| ids(s).into_iter().map(|id| (id, s.media))).collect()
    };
    let several = left.len() > 1 || right.len() > 1;
    let mut r = Reader { frame: b.settings.frame_rate.frame_duration(), was: places(&left), is: places(&right), out: Changes::default(), several };
    if a.settings.frame_rate != b.settings.frame_rate {
        r.say(None, What::Rate { from: a.settings.frame_rate, to: b.settings.frame_rate }, Vec::new(), 1);
    }
    if a.settings.sample_rate != b.settings.sample_rate || a.settings.channels != b.settings.channels || a.settings.hdr != b.settings.hdr {
        r.say(None, What::Settings, Vec::new(), 1);
    }
    for (from, to) in pairs(&left, &right) {
        match (from, to) {
            (Some(from), Some(to)) => timeline(&mut r, (a, b), &from, &to),
            (Some(s), None) => {
                r.out.before.extend(events(&s).0.iter().map(|e| (e.id, State::Alone)));
                r.say(s.media, What::TimelineRemoved, Vec::new(), 1);
            }
            (None, Some(s)) => {
                r.out.after.extend(events(&s).0.iter().map(|e| (e.id, State::Alone)));
                r.say(s.media, What::TimelineAdded, Vec::new(), 1);
            }
            (None, None) => {}
        }
    }
    // (The timelines are media too: they were told.)
    let files = |p: &Project| -> Vec<MediaItem> { p.media.iter().filter(|m| m.source != MediaSource::Timeline).cloned().collect() };
    let (was, is) = (files(a), files(b));
    let own = |x: &MediaItem, y: &MediaItem| {
        x.name != y.name || x.source != y.source || x.reading != y.reading || x.sounds != y.sounds || x.parts != y.parts || x.stays != y.stays || differs(&x.beats, &y.beats) || differs(&x.crosses, &y.crosses) || differs(&x.filmings, &y.filmings) || differs(&x.cutouts, &y.cutouts) || differs(&x.apart, &y.apart)
    };
    r.things(None, (&was, &is), |m| m.id, [What::MediaAdded, What::MediaRemoved, What::MediaChanged], own);
    let place = |m: &MediaItem| (m.id, m.folder, m.color, m.tags.clone(), m.note.clone());
    let before: HashMap<Id, _> = a.media.iter().map(|m| (m.id, place(m))).collect();
    let tidied: Vec<Id> = b.media.iter().filter(|m| before.get(&m.id).is_some_and(|x| *x != place(m))).map(|m| m.id).collect();
    if !tidied.is_empty() || a.media_folders != b.media_folders {
        let n = tidied.len();
        r.say(None, What::MediaTidied, tidied, n);
    }
    if r.out.all.is_empty() && !same(a, b) {
        r.say(None, What::Other, Vec::new(), 1);
    }
    r.out
}

/// What changed on one timeline.
fn timeline(r: &mut Reader, (a, b): (&Project, &Project), from: &Sheet, to: &Sheet) {
    let on = to.media.or(from.media);
    let first = r.out.all.len();
    r.clips(from, to);
    r.out.all[first..].sort_by_key(|c| rank(&c.what));
    if let (Some(x), Some(y)) = (from.media.and_then(|id| a.media_item(id)), to.media.and_then(|id| b.media_item(id)))
        && x.name != y.name
    {
        r.say(on, What::TimelineNamed { from: x.name.clone() }, Vec::new(), 1);
    }
    if from.size != to.size {
        r.say(on, What::Size { from: from.size, to: to.size }, Vec::new(), 1);
    }
    if from.motion_blur != to.motion_blur {
        r.say(on, What::MotionBlur, Vec::new(), 1);
    }
    r.tracks(from, to);
    r.things(on, (from.markers, to.markers), |m| m.id, [What::MarkersAdded, What::MarkersRemoved, What::MarkersChanged], |x, y| x != y);
    let (was, is) = (from.end(), to.end());
    if was != is {
        r.say(on, What::Length { from: was, to: is }, Vec::new(), 1);
    }
}

#[cfg(test)]
mod tests {
    use rveg_core::Envelope;

    use super::*;
    use crate::edit::{self, Ripple, video_event_mut};
    use crate::{Document, document};

    fn s(x: f64) -> Time {
        Time::from_seconds(x)
    }

    /// Three clips of a video and its sound, 4 s each, one after another; a title over the second one,
    /// and a sound alone.
    fn montage() -> (Project, Vec<Id>) {
        let mut p = Project::new(ProjectSettings { width: 64, height: 36, ..Default::default() });
        let video = p.add_media("match", MediaSource::File { path: "match.mp4".into() });
        let music = p.add_media("music", MediaSource::File { path: "music.wav".into() });
        let title = crate::subtitles::title_picture(&mut p, "Titles");
        p.add_video_track("Titles");
        p.add_video_track("Video");
        p.add_audio_track("Game");
        p.add_audio_track("Music");
        let mut ids = Vec::new();
        for i in 0..3 {
            let (v, a, group) = (p.new_id(), p.new_id(), p.new_id());
            let at = s(4.0 * f64::from(i));
            p.video_tracks[1].add(VideoEvent { group: Some(group), ..VideoEvent::new(v, video, at, s(4.0)).with_take_offset(s(10.0 * f64::from(i))) });
            let mut sound = AudioEvent { group: Some(group), ..AudioEvent::new(a, video, at, s(4.0)) };
            sound.set_offset(s(10.0 * f64::from(i)));
            p.audio_tracks[0].add(sound);
            ids.push(v);
        }
        let (t, m) = (p.new_id(), p.new_id());
        p.video_tracks[0].add(VideoEvent::new(t, title, s(4.0), s(2.0)).with_fx(PluginRef::new(TITLE, rveg_core::params::values([("text", "Ace".into())]))));
        p.audio_tracks[1].add(AudioEvent::new(m, music, Time::ZERO, s(12.0)));
        ids.extend([t, m]);
        (p, ids)
    }

    fn told(a: &Project, b: &Project) -> Vec<(What, usize)> {
        between(a, b).all.into_iter().map(|c| (c.what, c.count)).collect()
    }

    fn after(change: impl FnOnce(&mut Project, &[Id])) -> Vec<(What, usize)> {
        let (a, ids) = montage();
        let mut b = a.clone();
        change(&mut b, &ids);
        assert_eq!(told(&a, &a), []);
        // The other way round, there is something to say too.
        assert_eq!(told(&a, &b).is_empty(), told(&b, &a).is_empty());
        told(&a, &b)
    }

    #[test]
    fn a_clip_and_its_sound_count_as_one() {
        let end = What::Length { from: s(12.0), to: s(12.0) };
        assert!(!after(|p, ids| edit::delete(p, &edit::with_group(p, ids[1]))).iter().any(|c| c.0 == end));
        assert_eq!(after(|p, ids| edit::delete(p, &edit::with_group(p, ids[1]))), [(What::Removed(Sort::Clip), 1)]);
        assert_eq!(after(|p, ids| edit::delete(p, &[ids[3]])), [(What::Removed(Sort::Title), 1)]);
        // Its sound alone: the picture stays.
        assert_eq!(after(|p, ids| edit::delete(p, &edit::linked_sounds(p, ids[0]))), [(What::Removed(Sort::Sound), 1)]);
        let all = after(edit::delete);
        assert_eq!(all[..3], [(What::Removed(Sort::Clip), 3), (What::Removed(Sort::Title), 1), (What::Removed(Sort::Sound), 1)]);
    }

    #[test]
    fn a_clip_taken_away_and_put_back_did_not_change() {
        let (a, ids) = montage();
        let mut b = a.clone();
        let (v, group) = (b.new_id(), b.new_id());
        let sound = b.new_id();
        for e in b.video_tracks[1].events.iter_mut().filter(|e| e.id == ids[1]) {
            (e.id, e.group) = (v, Some(group));
        }
        (b.audio_tracks[0].events[1].id, b.audio_tracks[0].events[1].group) = (sound, Some(group));
        // Its number is not the same, and nobody sees numbers.
        let c = between(&a, &b);
        assert!(c.before.is_empty() && c.after.is_empty(), "{:?} {:?}", c.before, c.after);
        assert!(c.all.iter().all(|c| c.what == What::Other), "{:?}", c.all);
        // Put back a second later, it moved.
        edit::move_by(&mut b, &[v, sound], s(1.0));
        assert_eq!(told(&a, &b)[0], (What::Moved { by: Some(s(1.0)) }, 1));
    }

    #[test]
    fn what_a_ripple_moves_is_told_once() {
        // The first one goes, all that follows on its tracks comes 4 s earlier.
        let all = after(|p, ids| edit::delete_ripple(p, &edit::with_group(p, ids[0]), Ripple::Tracks));
        assert_eq!(all, [(What::Removed(Sort::Clip), 1), (What::Moved { by: Some(s(-4.0)) }, 2)]);
        // One that moves by itself, and one that changes track.
        assert_eq!(after(|p, ids| edit::move_by(p, &[ids[3]], s(1.0))), [(What::Moved { by: Some(s(1.0)) }, 1)]);
        assert_eq!(after(|p, ids| edit::move_to_track(p, ids[3], 1))[0], (What::Lane, 1));
        // The sound of a picture goes to another track without it; then the picture does too.
        let sound = |p: &mut Project, ids: &[Id]| {
            let a = edit::linked_sounds(p, ids[0])[0];
            let track = p.add_audio_track("Voices").id;
            let i = p.audio_tracks[0].events.iter().position(|e| e.id == a).unwrap();
            let e = p.audio_tracks[0].events.remove(i);
            p.audio_tracks.iter_mut().find(|t| t.id == track).unwrap().add(e);
        };
        assert_eq!(after(sound)[0], (What::Lane, 1));
        let both = after(|p, ids| {
            sound(p, ids);
            p.add_video_track("Below");
            let e = p.video_tracks[1].events.remove(0);
            p.video_tracks[2].add(e);
        });
        assert_eq!(both.iter().filter(|c| c.0 == What::Lane).collect::<Vec<_>>(), [&(What::Lane, 1)]);
        // Each its own way.
        let all = after(|p, ids| (0..5).for_each(|i| edit::move_by(p, &edit::with_group(p, ids[i]), s(20.0 + i as f64))));
        assert_eq!(all[0], (What::Moved { by: None }, 5));
    }

    #[test]
    fn a_clip_cut_in_pieces_is_neither_removed_nor_added() {
        let cut = |p: &mut Project, id: Id, times: &[f64]| {
            for id in edit::with_group(p, id) {
                edit::split_all(p, id, &times.iter().map(|t| s(*t)).collect::<Vec<_>>());
            }
        };
        assert_eq!(after(|p, ids| cut(p, ids[1], &[5.0, 6.0])), [(What::Cut { pieces: 3 }, 1)]);
        // A piece taken away since: the two others are still pieces.
        let all = after(|p, ids| {
            cut(p, ids[1], &[5.0, 6.0]);
            let middle = p.video_tracks[1].events.iter().find(|e| e.start == s(5.0)).unwrap().id;
            edit::delete(p, &edit::with_group(p, middle));
        });
        assert_eq!(all, [(What::Cut { pieces: 2 }, 1)]);
        // A copy is no piece: the first plays all it did.
        let all = after(|p, ids| {
            let mut copy = edit::video_event(p, ids[0]).unwrap().clone();
            (copy.id, copy.start, copy.group) = (p.new_id(), s(20.0), None);
            p.video_tracks[1].add(copy);
        });
        assert_eq!(all, [(What::Added(Sort::Clip), 1), (What::Length { from: s(12.0), to: s(24.0) }, 1)]);
        // Cut out and pasted further, under another number: it has moved.
        let all = after(|p, ids| {
            let mut e = edit::video_event(p, ids[3]).unwrap().clone();
            edit::delete(p, &[ids[3]]);
            (e.id, e.start) = (p.new_id(), s(7.0));
            p.video_tracks[0].add(e);
        });
        assert_eq!(all, [(What::Moved { by: Some(s(3.0)) }, 1)]);
    }

    #[test]
    fn an_edge_that_moves_is_a_trim() {
        assert_eq!(after(|p, ids| edit::trim_end(p, ids[3], s(5.0), s(0.1))), [(What::Trimmed, 1)]);
        assert_eq!(after(|p, ids| edit::trim_start(p, ids[3], s(5.0), s(0.1))), [(What::Trimmed, 1)]);
        let all = after(|p, ids| edit::with_group(p, ids[1]).iter().for_each(|id| edit::trim_start_ripple(p, *id, s(5.0), s(0.1), Ripple::Tracks)));
        assert!(all.contains(&(What::Trimmed, 1)), "{all:?}");
        // Its keyframes went with its edge: nobody changed them.
        let fade = |p: &mut Project, id: Id| video_event_mut(p, id).unwrap().opacity = Envelope::from_keys(vec![rveg_core::Keyframe::new(s(0.5), 0.0, rveg_core::Curve::Linear), rveg_core::Keyframe::new(s(1.5), 1.0, rveg_core::Curve::Linear)]);
        let (mut a, ids) = montage();
        fade(&mut a, ids[3]);
        let mut b = a.clone();
        edit::trim_start(&mut b, ids[3], s(4.2), s(0.1));
        assert_eq!(told(&a, &b), [(What::Trimmed, 1)]);
        video_event_mut(&mut b, ids[3]).unwrap().opacity = 0.5.into();
        assert_eq!(told(&a, &b), [(What::Trimmed, 1), (What::Part(Part::Opacity), 1)]);
        // The part it plays, at the same place.
        assert_eq!(after(|p, ids| video_event_mut(p, ids[0]).unwrap().take_offset = s(3.0)), [(What::Slipped, 1)]);
    }

    #[test]
    fn what_a_clip_has_is_told_by_its_name() {
        let e = |change: fn(&mut VideoEvent)| after(move |p, ids| change(video_event_mut(p, ids[0]).unwrap()));
        assert_eq!(e(|e| e.opacity = 0.5.into()), [(What::Part(Part::Opacity), 1)]);
        assert_eq!(e(|e| e.off = true), [(What::Off, 1)]);
        assert_eq!(e(|e| e.fx.push(PluginRef::new("rveg.fx.glow", Default::default()))), [(What::Part(Part::Fx), 1)]);
        assert_eq!(e(|e| e.fade_in = Fade::new(s(0.5), rveg_core::Curve::Smooth)), [(What::Part(Part::Fades), 1)]);
        // Slowed down, it lasts longer: that is its speed.
        assert_eq!(e(|e| e.velocity = Some(Envelope::constant(0.5))), [(What::Part(Part::Speed), 1)]);
        let slow = after(|p, ids| edit::with_group(p, ids[2]).iter().for_each(|id| edit::stretch_end(p, *id, s(16.0), s(0.1))));
        assert_eq!(slow[0], (What::Part(Part::Speed), 1));
        assert!(!slow.iter().any(|c| c.0 == What::Trimmed), "{slow:?}");
        // The words of a title are not an effect.
        let words = after(|p, ids| video_event_mut(p, ids[3]).unwrap().fx[0] = PluginRef::new(TITLE, rveg_core::params::values([("text", "Clutch".into())])));
        assert_eq!(words, [(What::Part(Part::Text), 1)]);
        // What has no name is not kept quiet.
        assert_eq!(e(|e| e.group = None).iter().filter(|c| c.0 == What::Clips).count(), 1);
    }

    #[test]
    fn tracks_outputs_markers_and_media_are_told_too() {
        assert_eq!(after(|p, _| p.add_audio_track("Voice").events.clear()), [(What::TracksAdded(vec!["Voice".into()]), 1)]);
        assert_eq!(after(|p, _| p.video_tracks.swap(0, 1)), [(What::TracksOrdered, 1)]);
        let louder = after(|p, _| (p.audio_tracks[1].volume_db, p.audio_tracks[1].muted) = ((-6.0).into(), true));
        assert_eq!(louder, [(What::Track { name: "Music".into(), has: vec![Has::Volume, Has::Mute] }, 1)]);
        // Without a name, it is said by its number; placed around who listens, it is as if it was panned.
        let nameless = after(|p, _| (p.audio_tracks[1].name, p.audio_tracks[1].around.depth) = (" ".into(), 1.0.into()));
        assert_eq!(nameless, [(What::Track { name: "Audio 2".into(), has: vec![Has::Name, Has::Balance] }, 1)]);
        assert_eq!(after(|p, _| p.master_volume_db = (-3.0).into()), [(What::Master(vec![Has::Volume]), 1)]);
        assert_eq!(after(|p, _| assert!(p.add_marker(Marker::new(s(1.0), "Here")).0 > 0)), [(What::MarkersAdded, 1)]);
        assert_eq!(after(|p, _| assert!(p.add_media("b", MediaSource::File { path: "b.mp4".into() }).0 > 0)), [(What::MediaAdded, 1)]);
        assert_eq!(after(|p, _| p.media[0].tags.push("ace".into())), [(What::MediaTidied, 1)]);
        assert_eq!(after(|p, _| p.settings.sample_rate = 44_100), [(What::Settings, 1)]);
        assert_eq!(after(|p, _| p.settings.width = 32), [(What::Size { from: (64, 36), to: (32, 36) }, 1)]);
        // Shown or not, an envelope changes nothing that is heard: something differs all the same.
        assert_eq!(after(|p, _| p.audio_tracks[0].show_volume = true), [(What::Other, 1)]);
        // The next number is nobody's business.
        assert_eq!(after(|p, _| p.next_id += 5), []);
    }

    #[test]
    fn several_timelines_are_told_apart() {
        let (a, ids) = montage();
        let (mut d, mut intro) = (Document::new(a.clone()), Id(0));
        d.edit("Timeline", |p| intro = crate::timelines::add(p, "Intro"));
        let c = between(&a, &d.project);
        assert_eq!(c.all.iter().map(|c| (c.timeline, c.what.clone())).collect::<Vec<_>>(), [(Some(intro), What::TimelineAdded)]);
        // Going from one to another is no change.
        let before = d.project.clone();
        d.go_to(intro);
        assert!(between(&before, &d.project).is_empty() && same(&before, &d.project));
        // From the other timeline, what was done on the first is still told of it.
        d.go_to(before.open_timeline.unwrap());
        d.edit("Delete", |p| edit::delete(p, &[ids[3]]));
        let here = d.project.open_timeline;
        d.go_to(intro);
        let c = between(&before, &d.project);
        assert_eq!(c.all.iter().map(|c| (c.timeline, c.what.clone())).collect::<Vec<_>>(), [(here, What::Removed(Sort::Title))]);
        assert_eq!(c.before.get(&ids[3]), Some(&State::Alone));
        // Clips put in a timeline of their own went there.
        let mut d = Document::new(a.clone());
        d.edit("Nest", |p| drop(crate::timelines::nest(p, &edit::with_group(p, ids[1]), "Ace")));
        let c = between(&a, &d.project);
        assert!(c.all.iter().any(|c| c.what == What::TimelineAdded), "{:?}", c.all);
    }

    #[test]
    fn a_project_read_back_from_its_file_has_not_changed() {
        let (mut p, ids) = montage();
        // Numbers with all their digits.
        for (i, id) in ids[..3].iter().enumerate() {
            let e = video_event_mut(&mut p, *id).unwrap();
            e.playback_rate = 1.0 / (3.0 + i as f64 * 0.7);
            e.velocity = Some(Envelope::constant(std::f64::consts::E / (7.0 + i as f64)));
        }
        let again = document::from_json(&document::to_json(&p)).unwrap();
        assert_eq!(between(&p, &again), Changes::default());
        let mut other = again.clone();
        video_event_mut(&mut other, ids[0]).unwrap().playback_rate *= 1.0001;
        assert_eq!(told(&p, &other), [(What::Part(Part::Speed), 1)]);
    }
}
