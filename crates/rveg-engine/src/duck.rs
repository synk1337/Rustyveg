//! A track or a bus that goes down while someone speaks on the others: the music under a voice, that comes
//! back after it, without a point to lay by hand.
//!
//! Nothing is measured while it plays. Each sound is listened to once, ahead ([`rveg_audio::talk`]), and what
//! was found stays with its media ([`Talk`]). From there the lowering is a volume envelope like another one
//! ([`Lowered`]), computed again when a clip moves: it has gone down when the voice starts, for it knows
//! what comes next, and it stays down through a pause that is too short to come back for.

use std::borrow::Cow;
use std::collections::{BTreeMap, HashSet};

use rveg_core::{Curve, Envelope, Keyframe, Param, Time, VelocityMap};
use serde::{Deserialize, Serialize};

use crate::buses;
use crate::model::{AudioEvent, AudioTrack, Bus, Id, MediaSource, Project, Shared, volume_of};
use crate::runtime::Runtime;
use crate::timelines::DEEPEST;

/// Moments of a sound or of a timeline, from when to when.
pub type Spans = Vec<(Time, Time)>;

/// How a track or a bus goes down while someone speaks.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Duck {
    /// Turned off, it keeps its settings.
    pub on: bool,
    /// By how much (dB, positive).
    pub depth: f32,
    /// How long it takes to go down, before the voice starts, and to come back, after it stops.
    pub down: Time,
    pub up: Time,
    /// The pauses shorter than this are too short to come back.
    pub pauses: Time,
    /// The tracks whose voices do not count. A new one does.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub ignored: Vec<Id>,
}

impl Default for Duck {
    fn default() -> Duck {
        let s = Time::from_seconds;
        Duck { on: true, depth: 12.0, down: s(0.3), up: s(0.8), pauses: s(1.5), ignored: Vec::new() }
    }
}

/// The deepest it goes (dB), and the longest it takes for anything.
pub const DEEPEST_DB: f32 = 60.0;
pub const LONGEST: Time = Time::from_millis(10_000);
/// The shortest it takes: at once would be a click.
const SHORTEST: Time = Time::from_millis(10);
/// A voice quieter than this, all volumes counted (dB), lowers nothing.
const HEARD: f32 = -40.0;

/// When someone speaks in one of the sounds of a media.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Talk {
    pub stream: usize,
    /// What was listened to.
    pub heard: Spans,
    pub parts: Shared<Spans>,
}

/// Together, in order, those that are no further apart than `gap`.
fn together(mut spans: Spans, gap: Time) -> Spans {
    spans.sort_unstable();
    let mut out: Spans = Vec::with_capacity(spans.len());
    for (a, b) in spans.into_iter().filter(|(a, b)| a < b) {
        match out.last_mut().filter(|last| a <= last.1 + gap) {
            Some(last) => last.1 = last.1.max(b),
            None => out.push((a, b)),
        }
    }
    out
}

impl Talk {
    /// With what another one knows of the same sound.
    pub fn with(&self, other: &Talk) -> Talk {
        // One sentence heard in two parts.
        const SAME: Time = Time::from_millis(350);
        let both = |a: &Spans, b: &Spans, gap| together(a.iter().chain(b).copied().collect(), gap);
        Talk { stream: self.stream, heard: both(&self.heard, &other.heard, Time::ZERO), parts: Shared::new(both(&self.parts, &other.parts, SAME)) }
    }

    /// Whether everything from `from` to `to` was listened to.
    fn knows(&self, (from, to): (Time, Time)) -> bool {
        // What an envelope of speed plays is known within a few samples.
        let near = Time::from_millis(2);
        self.heard.iter().any(|(a, b)| *a <= from + near && *b + near >= to)
    }
}

/// Whether `all` already says everything that `talk` does.
pub fn holds(all: &[Talk], talk: &Talk) -> bool {
    all.iter().any(|t| t.stream == talk.stream && talk.heard.iter().all(|h| t.knows(*h)))
}

/// Adds what was heard in a sound to what is known of the others.
pub fn add(all: &mut Vec<Talk>, talk: Talk) {
    match all.iter_mut().find(|t| t.stream == talk.stream) {
        Some(t) => *t = t.with(&talk),
        None => all.push(talk),
    }
}

/// The project knows what was heard in a media.
pub fn learn(p: &mut Project, media: Id, talk: Talk) {
    if let Some(m) = p.media.iter_mut().find(|m| m.id == media) {
        add(&mut m.talk, talk);
    }
}

/// The sound of a timeline.
#[derive(Copy, Clone)]
struct Line<'a> {
    media: Option<Id>,
    tracks: &'a [AudioTrack],
    buses: &'a [Bus],
}

fn open(p: &Project) -> Line<'_> {
    Line { media: p.open_timeline, tracks: &p.audio_tracks, buses: &p.buses }
}

fn every(p: &Project) -> impl Iterator<Item = Line<'_>> {
    std::iter::once(open(p)).chain(p.timelines.iter().map(|t| Line { media: Some(t.media), tracks: &t.audio_tracks, buses: &t.buses }))
}

fn line(p: &Project, media: Option<Id>) -> Option<Line<'_>> {
    every(p).find(|l| l.media == media)
}

fn is_on(duck: &Option<Duck>) -> bool {
    duck.as_ref().is_some_and(|d| d.on)
}

impl<'a> Line<'a> {
    /// What goes down on it, tracks then buses.
    fn ducks(self) -> impl Iterator<Item = (Id, &'a Duck)> {
        let tracks = self.tracks.iter().map(|t| (t.id, &t.duck));
        tracks.chain(self.buses.iter().map(|b| (b.id, &b.duck))).filter(|(_, d)| is_on(d)).filter_map(|(id, d)| Some((id, d.as_ref()?)))
    }
}

/// Whether a track goes down itself while others speak, or a bus it goes through does.
pub fn is_lowered(track: &AudioTrack, buses: &[Bus]) -> bool {
    is_on(&track.duck) || buses::path(buses, track.bus).any(|b| is_on(&b.duck))
}

/// Whether anything goes down on one of the timelines of `p`.
pub fn any(p: &Project) -> bool {
    every(p).any(|l| l.ducks().next().is_some())
}

/// Whether `p` holds the settings of one, on or off.
pub(crate) fn is_used(p: &Project) -> bool {
    every(p).any(|l| l.tracks.iter().any(|t| t.duck.is_some()) || l.buses.iter().any(|b| b.duck.is_some()))
}

/// The tracks that could lower the track or the bus `own`: neither itself nor those that go down too, or
/// two musics would lower each other. One that is only sent to a bus does: its reverb goes down while it speaks.
pub fn others<'a>(tracks: &'a [AudioTrack], buses: &'a [Bus], own: Id) -> impl Iterator<Item = &'a AudioTrack> {
    tracks.iter().filter(move |t| t.id != own && buses::path(buses, t.bus).all(|b| b.id != own) && !is_lowered(t, buses))
}

/// When someone speaks in a clip, in the time of its timeline.
fn in_clip(p: &Project, e: &AudioEvent, depth: usize) -> Spans {
    let Some(m) = p.media_item(e.media) else { return Vec::new() };
    let inside;
    let parts: &[(Time, Time)] = match m.talk.iter().find(|t| t.stream == e.stream) {
        Some(t) => &t.parts,
        None if m.source == MediaSource::Timeline && depth < DEEPEST => {
            inside = in_timeline(p, m.id, depth + 1);
            &inside
        }
        None => return Vec::new(),
    };
    played(e, parts).into_iter().map(|(a, b)| (e.start + a, e.start + b)).collect()
}

/// When a clip plays the moments `parts` of its media, from its start.
fn played(e: &AudioEvent, parts: &[(Time, Time)]) -> Spans {
    let mut parts = parts;
    if e.velocity.is_none() {
        let (from, to) = e.played();
        parts = &parts[parts.partition_point(|p| p.1 <= from)..];
        parts = &parts[..parts.partition_point(|p| p.0 < to)];
    }
    if parts.is_empty() {
        return Vec::new();
    }
    let speeds = e.velocity.as_ref().map(|v| VelocityMap::new(v.clone()));
    let place = |t: Time| e.take_offset + speeds.as_ref().map_or_else(|| t.scale(e.playback_rate), |v| Time::from_seconds(e.playback_rate * v.source_offset(t)));
    let spoken = |at: Time| parts.get(parts.partition_point(|p| p.1 <= at)).is_some_and(|p| p.0 <= at);
    // Whatever its speed, and its way, it goes from one to the other at these instants only.
    let ends: Vec<Time> = parts.iter().flat_map(|p| [p.0, p.1]).collect();
    let mut cuts = vec![Time::ZERO];
    cuts.extend(e.locals_of(&ends).into_iter().map(|c| c.1));
    cuts.push(e.length);
    cuts.sort_unstable();
    cuts.windows(2).map(|w| (w[0], w[1])).filter(|(a, b)| a < b && spoken(place(Time((a.0 + b.0) / 2)))).collect()
}

/// When someone speaks on a track and is heard.
fn on_track(p: &Project, l: Line, track: &AudioTrack, depth: usize) -> Spans {
    let volume = |at: Time| volume_of(&track.volume_db, at) + buses::path(l.buses, track.bus).map(|b| volume_of(&b.volume_db, at)).sum::<f32>();
    let mut out = Vec::new();
    for e in track.on() {
        let loud = |(a, b): &(Time, Time)| [*a, Time((a.0 + b.0) / 2), *b].iter().any(|t| e.volume_at(*t - e.start) + volume(*t) > HEARD);
        out.extend(in_clip(p, e, depth).into_iter().filter(loud));
    }
    out
}

/// When someone speaks on the timeline `media`, as another one hears it: but for what goes down there.
fn in_timeline(p: &Project, media: Id, depth: usize) -> Spans {
    let Some(l) = line(p, Some(media)) else { return Vec::new() };
    let heard = buses::heard(l.tracks, l.buses);
    together(l.tracks.iter().filter(|t| heard(t) && !is_lowered(t, l.buses)).flat_map(|t| on_track(p, l, t, depth)).collect(), Time::ZERO)
}

/// What a timeline inside another one has to know of its media `m`, when something goes down on it: the
/// voices of the timelines that it does not hold.
pub(crate) fn known_inside(p: &Project, media: Id) -> Vec<Talk> {
    let Some(m) = p.media_item(media) else { return Vec::new() };
    if m.source == MediaSource::Timeline { vec![Talk { stream: 0, heard: Vec::new(), parts: Shared::new(in_timeline(p, media, 1)) }] } else { m.talk.clone() }
}

/// The volume (dB, 0 or less) of what `d` lowers while someone speaks at these moments; `None`: nobody does.
fn lowering(d: &Duck, spoken: Spans) -> Option<Envelope<f32>> {
    let spoken = together(spoken, d.pauses);
    let (down, up) = (d.down.max(SHORTEST), d.up.max(SHORTEST));
    let mut keys: Vec<Keyframe<f32>> = Vec::with_capacity(4 * spoken.len());
    let mut key = |t: Time, value: f32, curve: Curve| keys.push(Keyframe::new(t, value, curve));
    let mut before: Option<Time> = None;
    for (from, to) in spoken {
        match before {
            // No room to come all the way back: as far as there is.
            Some(end) if from - end < down + up => {
                let part = (from - end).seconds() / (down + up).seconds();
                key(end + up.scale(part), -d.depth * (1.0 - part as f32), Curve::Smooth);
            }
            Some(end) => {
                key(end + up, 0.0, Curve::Linear);
                key(from - down, 0.0, Curve::Smooth);
            }
            None if from > Time::ZERO => key((from - down).max(Time::ZERO), 0.0, Curve::Smooth),
            None => {}
        }
        key(from.max(Time::ZERO), -d.depth, Curve::Linear);
        key(to, -d.depth, Curve::Smooth);
        before = Some(to);
    }
    key(before? + up, 0.0, Curve::Linear);
    Some(Envelope::from_keys(keys))
}

/// What goes down on a timeline and by how much, and when someone speaks on the tracks that count for it.
fn lowered(p: &Project, l: Line) -> Lowered {
    let ducks: Vec<(Id, &Duck)> = l.ducks().collect();
    if ducks.is_empty() {
        return Default::default();
    }
    let heard = buses::heard(l.tracks, l.buses);
    let voices = l.tracks.iter().filter(|t| heard(t) && !is_lowered(t, l.buses) && ducks.iter().any(|(_, d)| !d.ignored.contains(&t.id)));
    let voices: Vec<(Id, Spans)> = voices.map(|t| (t.id, together(on_track(p, l, t, 0), Time::ZERO))).collect();
    let line = |(id, d): (Id, &Duck)| Some((id, lowering(d, voices.iter().filter(|v| !d.ignored.contains(&v.0)).flat_map(|v| v.1.iter().copied()).collect())?));
    Lowered { print: None, lines: ducks.into_iter().filter_map(line).collect(), voices }
}

/// By how much the tracks and the buses of a timeline of `p` go down, all along (dB, 0 or less). Those that
/// nothing lowers are not there.
pub fn on_timeline(p: &Project, media: Option<Id>) -> Vec<(Id, Envelope<f32>)> {
    line(p, media).map(|l| lowered(p, l).lines).unwrap_or_default()
}

/// Numbers mixed into one.
struct Print(u64);

impl Print {
    fn add(&mut self, x: u64) {
        self.0 = (self.0.rotate_left(5) ^ x).wrapping_mul(0x517c_c1b7_2722_0a95);
    }

    fn time(&mut self, t: Time) {
        self.add(t.0 as u64);
    }

    fn volume(&mut self, v: &Param) {
        v.keys().iter().for_each(|k| {
            self.time(k.time);
            self.add(u64::from(k.value.to_bits()) << 8 ^ k.curve.mark());
        });
    }
}

/// Changes with everything that the lowering of a timeline depends on.
fn print(p: &Project, l: Line, depth: usize, h: &mut Print) {
    for (id, d) in l.ducks() {
        h.add(id.0);
        [d.down, d.up, d.pauses].iter().for_each(|t| h.time(*t));
        h.add(u64::from(d.depth.to_bits()));
        d.ignored.iter().for_each(|i| h.add(i.0));
    }
    let heard = buses::heard(l.tracks, l.buses);
    for b in l.buses {
        h.add(b.id.0 << 1 ^ b.bus.map_or(1, |b| b.0));
        h.volume(&b.volume_db);
    }
    for t in l.tracks {
        h.add(t.id.0);
        if !heard(t) || is_lowered(t, l.buses) {
            continue;
        }
        h.add(t.bus.map_or(1, |b| b.0));
        h.volume(&t.volume_db);
        for e in t.on() {
            [e.start, e.length, e.take_offset].iter().for_each(|t| h.time(*t));
            h.add(e.media.0 << 8 ^ e.stream as u64);
            h.add(e.playback_rate.to_bits());
            h.add(u64::from(e.gain_db.to_bits()));
            e.volume.iter().for_each(|v| h.volume(v));
            for k in e.velocity.iter().flat_map(|v| v.keys()) {
                h.time(k.time);
                h.add(k.value.to_bits() ^ u64::from(k.glide.to_bits()));
                h.add(k.curve.mark() << 1 ^ u64::from(k.even));
            }
            if depth < DEEPEST && !p.timelines.is_empty() && p.is_timeline(e.media) {
                line(p, Some(e.media)).into_iter().for_each(|l| print(p, l, depth + 1, h));
            }
        }
    }
}

/// By how much the tracks and the buses of the timeline that is open go down, kept until something changes.
#[derive(Debug, Default)]
pub struct Lowered {
    print: Option<u64>,
    lines: Vec<(Id, Envelope<f32>)>,
    voices: Vec<(Id, Spans)>,
}

impl Lowered {
    /// As `p` is now: at each block of sound, at each picture of the window.
    pub fn follow(&mut self, p: &Project) {
        let l = open(p);
        if l.ducks().next().is_none() {
            if self.print.is_some() {
                *self = Lowered::default();
            }
            return;
        }
        let mut h = Print(1);
        print(p, l, 0, &mut h);
        for (m, t) in p.media.iter().flat_map(|m| m.talk.iter().map(move |t| (m.id, t))) {
            h.add(m.0 << 8 ^ t.stream as u64);
            h.add(t.parts.as_ptr() as u64);
            h.add(t.parts.len() as u64);
            t.parts.last().into_iter().for_each(|(a, b)| h.add((a.0 ^ b.0.rotate_left(20)) as u64));
        }
        if self.print != Some(h.0) {
            *self = Lowered { print: Some(h.0), ..lowered(p, l) };
        }
    }

    /// By how much a track or a bus goes down (dB, 0 or less); `None`: it does not.
    pub fn of(&self, id: Id) -> Option<&Envelope<f32>> {
        self.lines.iter().find(|l| l.0 == id).map(|l| &l.1)
    }

    /// When someone is heard speaking on a track that makes something go down.
    pub fn spoken(&self, track: Id) -> &[(Time, Time)] {
        self.voices.iter().find(|v| v.0 == track).map_or(&[], |v| &v.1)
    }
}

/// A volume with a lowering in it, by points only.
pub(crate) fn both(volume: &Param, lowered: &Envelope<f32>) -> Param {
    if volume.is_constant() {
        let own = volume.keys()[0].value;
        let mut sum = lowered.clone();
        sum.each_value(|v| *v += own);
        return sum;
    }
    // Where only one of them moves, its own points; where both do, straight lines close to it.
    const PARTS: i64 = 8;
    let sum = |t: Time| volume.value_at(t) + lowered.value_at(t);
    let mut times: Vec<Time> = volume.keys().iter().chain(lowered.keys()).map(|k| k.time).collect();
    times.sort_unstable();
    times.dedup();
    let mut keys = Vec::new();
    for w in times.windows(2) {
        let (a, b) = (w[0], w[1]);
        let still = |e: &Param| [1, 2, 3, 4].iter().all(|k| (e.value_at(a + Time((b - a).0 * k / 5)) - e.value_at(a)).abs() < 1e-4);
        // The shape of a whole piece of the one that moves.
        let whole = |e: &Param| e.keys().windows(2).find(|k| k[0].time == a && k[1].time == b).map(|k| k[0].curve);
        let shape = if still(volume) && still(lowered) { Some(Curve::Linear) } else if still(volume) { whole(lowered) } else if still(lowered) { whole(volume) } else { None };
        match shape {
            Some(curve) => keys.push(Keyframe::new(a, sum(a), curve)),
            None => keys.extend((0..PARTS).map(|k| a + Time((b - a).0 * k / PARTS)).map(|t| Keyframe::new(t, sum(t), Curve::Linear))),
        }
    }
    let last = times[times.len() - 1];
    keys.push(Keyframe::new(last, sum(last), Curve::Linear));
    Envelope::from_keys(keys)
}

/// The settings of a track or a bus.
pub fn of(p: &Project, id: Id) -> Option<&Duck> {
    let track = p.audio_tracks.iter().find(|t| t.id == id).map(|t| &t.duck);
    track.or_else(|| p.bus(id).map(|b| &b.duck))?.as_ref()
}

/// Where the settings of a track or a bus are.
pub fn place(p: &mut Project, id: Id) -> Option<&mut Option<Duck>> {
    if let Some(i) = p.audio_tracks.iter().position(|t| t.id == id) {
        return Some(&mut p.audio_tracks[i].duck);
    }
    p.bus_mut(id).map(|b| &mut b.duck)
}

/// Turns it on or off for a track or a bus: with the settings it had.
pub fn turn(p: &mut Project, id: Id, on: bool) {
    if let Some(d) = place(p, id).filter(|d| on || d.is_some()) {
        d.get_or_insert_default().on = on;
    }
}

/// What goes down by itself does so by points of its volume from now on, to be changed by hand. Whether
/// there was something to lower.
pub fn to_points(p: &mut Project, id: Id) -> bool {
    let Some((_, lowered)) = lowered(p, open(p)).lines.into_iter().find(|l| l.0 == id) else { return false };
    lay(p, id, &lowered);
    turn(p, id, false);
    true
}

fn lay(p: &mut Project, id: Id, lowered: &Envelope<f32>) {
    if let Some(t) = p.audio_tracks.iter_mut().find(|t| t.id == id) {
        (t.volume_db, t.show_volume) = (both(&t.volume_db, lowered), true);
    } else if let Some(b) = p.bus_mut(id) {
        (b.volume_db, b.show_volume) = (both(&b.volume_db, lowered), true);
    }
}

/// [`to_points`] for all that goes down on the timeline that is open: nothing does by itself any more.
pub(crate) fn all_to_points(p: &mut Project) {
    for (id, lowered) in lowered(p, open(p)).lines {
        lay(p, id, &lowered);
    }
    p.audio_tracks.iter_mut().map(|t| &mut t.duck).chain(p.buses.iter_mut().map(|b| &mut b.duck)).for_each(|d| *d = None);
}

/// Whether a voice that lowers the track or the bus `own` between two instants is not in one of the clips
/// `ids`.
pub(crate) fn hears_others(p: &Project, own: Id, ids: &HashSet<Id>, (from, to): (Time, Time)) -> bool {
    let (l, Some(d)) = (open(p), of(p, own)) else { return false };
    let heard = buses::heard(l.tracks, l.buses);
    let voices = others(l.tracks, l.buses, own).filter(|t| heard(t) && !d.ignored.contains(&t.id));
    voices.flat_map(|t| t.on()).filter(|e| !ids.contains(&e.id)).any(|e| in_clip(p, e, 0).iter().any(|(a, b)| *a < to && *b > from))
}

/// Settings within their limits, and no track that is not there. Returns how many things changed.
pub(crate) fn tidy(p: &mut Project) -> usize {
    if p.audio_tracks.iter().all(|t| t.duck.is_none()) && p.buses.iter().all(|b| b.duck.is_none()) {
        return 0;
    }
    let tracks: HashSet<Id> = p.audio_tracks.iter().map(|t| t.id).collect();
    let mut n = 0;
    for d in p.audio_tracks.iter_mut().map(|t| &mut t.duck).chain(p.buses.iter_mut().map(|b| &mut b.duck)).flatten() {
        let mut known = HashSet::new();
        let good = Duck {
            on: d.on,
            depth: if d.depth.is_finite() { d.depth.clamp(0.0, DEEPEST_DB) } else { Duck::default().depth },
            down: d.down.clamp(Time::ZERO, LONGEST),
            up: d.up.clamp(Time::ZERO, LONGEST),
            pauses: d.pauses.clamp(Time::ZERO, LONGEST),
            ignored: d.ignored.iter().copied().filter(|id| tracks.contains(id) && known.insert(*id)).collect(),
        };
        n += usize::from(good != *d);
        *d = good;
    }
    n
}

/// A part of a sound to listen to.
#[derive(Clone, Debug, PartialEq)]
pub struct Unheard {
    pub media: Id,
    pub stream: usize,
    pub from: Time,
    pub to: Time,
}

/// What still has to be listened to for everything that goes down in `p`: around what the clips play, of the
/// sounds that are there. In parts, so that the first ones are of use soon.
pub fn missing(p: &Project, rt: &Runtime) -> Vec<Unheard> {
    /// Listened to beyond what a clip plays: it may well be drawn out.
    const AROUND: Time = Time::from_millis(10_000);
    /// A sound this short is listened to whole; a long one by parts like this.
    const WHOLE: Time = Time::from_millis(60_000);
    const PART: Time = Time::from_millis(300_000);
    let mut played: BTreeMap<(Id, usize), Spans> = BTreeMap::new();
    let mut seen: HashSet<Id> = HashSet::new();
    for l in every(p) {
        let ducks: Vec<&Duck> = l.ducks().map(|d| d.1).collect();
        let mut todo: Vec<&AudioTrack> = l.tracks.iter().filter(|t| !is_lowered(t, l.buses) && ducks.iter().any(|d| !d.ignored.contains(&t.id))).collect();
        while let Some(t) = todo.pop() {
            for e in t.on() {
                match p.media_item(e.media).map(|m| &m.source) {
                    Some(MediaSource::File { .. }) => played.entry((e.media, e.stream)).or_default().push(e.played()),
                    Some(MediaSource::Timeline) if seen.insert(e.media) => todo.extend(line(p, Some(e.media)).into_iter().flat_map(|l| l.tracks.iter().filter(move |t| !is_lowered(t, l.buses)))),
                    _ => {}
                }
            }
        }
    }
    let mut out = Vec::new();
    for ((media, stream), spans) in played {
        let Some(length) = rt.sound(media, stream).and_then(|s| s.duration()).filter(|l| *l > Time::ZERO) else { continue };
        let known = p.media_item(media).and_then(|m| m.talk.iter().find(|t| t.stream == stream));
        let inside = |(a, b): (Time, Time)| (a.max(Time::ZERO), b.min(length));
        let lacking = spans.into_iter().map(inside).filter(|s| s.0 < s.1 && !known.is_some_and(|t| t.knows(*s)));
        let wide = lacking.map(|(a, b)| if length <= WHOLE { (Time::ZERO, length) } else { inside((a - AROUND, b + AROUND)) }).collect();
        for (from, to) in together(wide, AROUND) {
            // But for what is known.
            let mut at = from;
            let mut holes = Vec::new();
            for (a, b) in known.map_or(&[][..], |t| &t.heard).iter().filter(|(a, b)| *b > from && *a < to) {
                holes.push((at, *a));
                at = at.max(*b);
            }
            holes.push((at, to));
            for (mut a, b) in holes.into_iter().filter(|(a, b)| a < b) {
                while a < b {
                    let end = if b - a > PART + AROUND { a + PART } else { b };
                    out.push(Unheard { media, stream, from: a, to: end });
                    a = end;
                }
            }
        }
    }
    out
}

/// Listens to one of them: what the project is to [`learn`]. `None`: stopped by `each`, or not there any more.
pub fn listen(rt: &Runtime, u: &Unheard, each: &(dyn Fn(f32) -> bool + Sync)) -> Option<Talk> {
    let sound = rt.sound(u.media, u.stream)?;
    let parts = rveg_audio::talk::listen(&*sound, u.from, u.to, each)?;
    Some(Talk { stream: u.stream, heard: vec![(u.from, u.to)], parts: Shared::new(parts) })
}

/// `p` and its media for an export: listened to all that was not yet. `None`: stopped by `each`.
pub fn ready<'p, 'r>(p: &'p Project, rt: &'r Runtime, each: &(dyn Fn(f32) -> bool + Sync)) -> Option<(Cow<'p, Project>, Cow<'r, Runtime>)> {
    let todo = if any(p) { missing(p, rt) } else { Vec::new() };
    let (mut p, mut rt) = (Cow::Borrowed(p), Cow::Borrowed(rt));
    if todo.is_empty() {
        return Some((p, rt));
    }
    let all: f64 = todo.iter().map(|u| (u.to - u.from).seconds()).sum();
    let mut done = 0.0;
    for u in &todo {
        let own = (u.to - u.from).seconds();
        if let Some(talk) = listen(&rt, u, &|x| each(((done + own * f64::from(x)) / all) as f32)) {
            learn(p.to_mut(), u.media, talk);
        } else if !each((done / all) as f32) {
            return None;
        }
        done += own;
    }
    // The timelines inside others carry what is known.
    rt.to_mut().sync_but_files(&p);
    Some((p, rt))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Fade, ProjectSettings};
    use crate::render_audio::{BLOCK, render_audio};
    use crate::{AudioRenderer, edit, timelines};
    use rveg_audio::source::Clip;
    use rveg_audio::{AudioBuffer, db_to_gain};
    use rveg_core::PluginRef;
    use rveg_core::params::values;

    const SR: u32 = 48_000;

    fn s(x: f64) -> Time {
        Time::from_seconds(x)
    }

    fn spans(all: &[(f64, f64)]) -> Spans {
        all.iter().map(|(a, b)| (s(*a), s(*b))).collect()
    }

    fn talk(parts: &[(f64, f64)]) -> Talk {
        Talk { stream: 0, heard: spans(&[(0.0, 60.0)]), parts: Shared::new(spans(parts)) }
    }

    fn tone(p: &mut Project, name: &str) -> Id {
        p.add_media(name, MediaSource::AudioGenerator { generator: PluginRef::new("rveg.gen.tone", values([("level", (-6.0206).into()), ("length", 60.0.into())])) })
    }

    /// A voice on one track, that speaks from 2 to 3 s and from 6 to 7 s; the music on another one, that
    /// goes down for it by 12 dB, in 0.5 s, and comes back in 1 s. Their tracks and their media.
    fn project() -> (Project, [Id; 2], [Id; 2]) {
        let mut p = Project::new(ProjectSettings { width: 32, height: 18, ..Default::default() });
        let (voice, music) = (tone(&mut p, "voice"), tone(&mut p, "music"));
        learn(&mut p, voice, talk(&[(2.0, 3.0), (6.0, 7.0)]));
        let tracks = ["Voice", "Music"].map(|n| p.add_audio_track(n).id);
        for (t, m) in [voice, music].into_iter().enumerate() {
            let id = p.new_id();
            p.audio_tracks[t].add(AudioEvent::new(id, m, Time::ZERO, s(12.0)));
        }
        p.audio_tracks[1].duck = Some(Duck { down: s(0.5), up: s(1.0), pauses: s(1.0), ..Duck::default() });
        (p, tracks, [voice, music])
    }

    /// By how much a track or a bus goes down at each of these moments (dB).
    fn at<const N: usize>(p: &Project, id: Id, times: [f64; N]) -> [f32; N] {
        let mut l = Lowered::default();
        l.follow(p);
        times.map(|t| l.of(id).map_or(0.0, |l| l.value_at(s(t))))
    }

    /// The level of the sound at each of these moments: the highest over a tenth of a second.
    fn levels<const N: usize>(p: &Project, times: [f64; N]) -> [f32; N] {
        let sound = render_audio(p, &Runtime::for_project(p), Time::ZERO, p.duration());
        times.map(|t| sound.channel(0)[(t * f64::from(SR)) as usize..][..4800].iter().fold(0.0f32, |m, x| m.max(x.abs())))
    }

    fn near<const N: usize>(found: [f32; N], wanted: [f32; N]) {
        assert!(found.iter().zip(wanted).all(|(a, b)| (a - b).abs() < 0.02), "{found:?} instead of {wanted:?}");
    }

    #[test]
    fn it_is_down_when_the_voice_starts_and_comes_back_after_it() {
        let (p, [_, music], _) = project();
        near(at(&p, music, [0.0, 1.5, 1.75, 2.0, 3.0, 3.5, 4.0, 5.5, 6.5, 8.0, 11.0]), [0.0, 0.0, -6.0, -12.0, -12.0, -6.0, 0.0, 0.0, -12.0, 0.0, 0.0]);
        let d = Duck { down: s(0.5), up: s(1.0), pauses: s(1.0), ..Duck::default() };
        let line = |all: &[(f64, f64)], times: &[f64]| {
            let l = lowering(&d, spans(all)).unwrap();
            assert!(l.keys().iter().all(|k| k.time >= Time::ZERO));
            times.iter().map(|t| l.value_at(s(*t)).round()).collect::<Vec<_>>()
        };
        // A short pause: it stays down. A longer one, but too short to come all the way back: part of it.
        assert_eq!(line(&[(2.0, 3.0), (3.9, 5.0)], &[3.4, 4.5, 6.0]), [-12.0, -12.0, 0.0]);
        assert_eq!(line(&[(2.0, 3.0), (4.2, 5.0)], &[3.0, 3.8, 4.2]), [-12.0, -2.0, -12.0]);
        // At the very start: at once, or as fast as it takes.
        assert_eq!(line(&[(0.0, 1.0)], &[0.0, 1.0, 2.0]), [-12.0, -12.0, 0.0]);
        assert_eq!(line(&[(0.2, 1.0)], &[0.0, 0.1, 0.2]), [0.0, -6.0, -12.0]);
        // In no time at all, without a click; nobody speaks.
        let quick = lowering(&Duck { down: Time::ZERO, up: Time::ZERO, pauses: Time::ZERO, ..Duck::default() }, spans(&[(1.0, 2.0), (2.001, 3.0)])).unwrap();
        assert_eq!((quick.value_at(s(0.98)), quick.value_at(s(1.0)), quick.value_at(s(3.02))), (0.0, -12.0, 0.0));
        assert_eq!(lowering(&d, Vec::new()), None);
    }

    #[test]
    fn the_music_is_heard_lower_and_the_voice_as_it_was() {
        let (mut p, [voice, music], _) = project();
        // The voice is heard elsewhere, not here: only the music is measured.
        p.audio_tracks[0].events[0].set_gain(-30.0);
        let (low, v) = (0.5 * db_to_gain(-12.0), 0.5 * db_to_gain(-30.0));
        near(levels(&p, [1.0, 2.5, 4.5, 6.5, 10.0]), [0.5 + v, low + v, 0.5 + v, low + v, 0.5 + v]);
        // Off: as if there was nothing, and its settings stay.
        turn(&mut p, music, false);
        near(levels(&p, [2.5]), [0.5 + v]);
        turn(&mut p, music, true);
        assert_eq!(of(&p, music).unwrap().up, s(1.0));
        // On the volume it has, and through a bus instead.
        p.audio_tracks[1].volume_db = (-6.0206).into();
        near(levels(&p, [1.0, 2.5]), [0.25 + v, low / 2.0 + v]);
        let bus = crate::buses::make(&mut p, &[music], "Music");
        p.bus_mut(bus).unwrap().duck = p.audio_tracks[1].duck.take();
        near(levels(&p, [1.0, 2.5]), [0.25 + v, low / 2.0 + v]);
        // The same from anywhere, and at once when a setting changes.
        let rt = Runtime::for_project(&p);
        let (mut r, mut block) = (AudioRenderer::new(), AudioBuffer::new(2, BLOCK));
        let mut heard = |p: &Project| {
            r.render(p, &rt, i64::from(SR) * 5 / 2, &mut block);
            block.peak()
        };
        near([heard(&p)], [low / 2.0 + v]);
        place(&mut p, bus).unwrap().as_mut().unwrap().depth = 0.0;
        near([heard(&p)], [0.25 + v]);
        turn(&mut p, voice, false);
        assert_eq!(of(&p, voice), None, "nothing to turn off");
    }

    #[test]
    fn only_the_voices_that_are_heard_and_chosen_count() {
        let (p, [voice, music], [said, _]) = project();
        let with = |change: &dyn Fn(&mut Project)| {
            let mut p = p.clone();
            change(&mut p);
            at(&p, music, [2.5])[0]
        };
        assert_eq!(with(&|_| ()), -12.0);
        assert_eq!(with(&|p| p.audio_tracks[0].muted = true), 0.0);
        assert_eq!(with(&|p| p.audio_tracks[1].solo = true), 0.0);
        assert_eq!(with(&|p| p.audio_tracks[1].duck.as_mut().unwrap().ignored.push(voice)), 0.0);
        // Turned down so far that nobody hears it: by the clip, the track, both.
        assert_eq!(with(&|p| p.audio_tracks[0].events[0].set_gain(-50.0)), 0.0);
        assert_eq!(with(&|p| (p.audio_tracks[0].events[0].gain_db, p.audio_tracks[0].volume_db) = (-25.0, (-25.0).into())), 0.0);
        assert_eq!(with(&|p| p.audio_tracks[0].volume_db = (-25.0).into()), -12.0);
        // Another sound of the same file.
        assert_eq!(with(&|p| p.audio_tracks[0].events[0].stream = 1), 0.0);
        // Two musics do not lower each other, nor does one lower itself.
        assert_eq!(with(&|p| {
            p.audio_tracks[0].duck = Some(Duck::default());
            p.audio_tracks[1].events[0].media = said;
        }), 0.0);
        assert_eq!(others(&p.audio_tracks, &p.buses, music).map(|t| t.id).collect::<Vec<_>>(), [voice]);
        assert_eq!(others(&p.audio_tracks, &p.buses, voice).count(), 0);
        // The reverb of a voice goes down while it speaks; the group that the voice goes to, through another, does not.
        let mut q = p.clone();
        let room = crate::buses::make(&mut q, &[], "Room");
        crate::buses::send(&mut q, &[voice], room);
        let voices = crate::buses::make(&mut q, &[voice], "Voices");
        let all = crate::buses::make(&mut q, &[voices], "All");
        assert_eq!(others(&q.audio_tracks, &q.buses, room).map(|t| t.id).collect::<Vec<_>>(), [voice]);
        assert_eq!(others(&q.audio_tracks, &q.buses, all).count(), 0);
        turn(&mut q, all, true);
        assert!(is_lowered(q.audio_tracks.iter().find(|t| t.id == voice).unwrap(), &q.buses));
        let mut kept = Lowered::default();
        kept.follow(&p);
        assert_eq!((kept.spoken(voice), kept.spoken(music)), (&spans(&[(2.0, 3.0), (6.0, 7.0)])[..], &[][..]));
    }

    #[test]
    fn the_voice_is_followed_wherever_its_clip_plays_it() {
        let (mut p, [_, music], _) = project();
        // Moved, cut, from another place of its file: it speaks from 5 to 5.5 s.
        let e = &mut p.audio_tracks[0].events[0];
        (e.start, e.length, e.take_offset) = (s(5.0), s(4.0), s(2.5));
        near(at(&p, music, [4.4, 5.0, 5.5, 6.5, 8.6, 9.0]), [0.0, -12.0, -12.0, 0.0, -12.0, -12.0]);
        // Twice as fast: from 1 to 1.5 s and from 3 to 3.5 s.
        let e = &mut p.audio_tracks[0].events[0];
        (e.start, e.length, e.take_offset, e.playback_rate) = (Time::ZERO, s(6.0), Time::ZERO, 2.0);
        near(at(&p, music, [0.4, 1.0, 1.5, 2.5, 3.0, 3.5]), [0.0, -12.0, -12.0, 0.0, -12.0, -12.0]);
        // Backward from 8 s: 6 to 7 s is played from 1 to 2 s, 2 to 3 s from 5 to 6 s.
        let e = &mut p.audio_tracks[0].events[0];
        (e.length, e.take_offset, e.playback_rate, e.velocity) = (s(8.0), s(8.0), 1.0, Some(Envelope::constant(-1.0)));
        near(at(&p, music, [0.4, 1.0, 2.0, 3.0, 4.4, 5.0, 6.0]), [0.0, -12.0, -12.0, 0.0, 0.0, -12.0, -12.0]);
        // Nothing left to say.
        p.audio_tracks[0].events.clear();
        near(at(&p, music, [2.5]), [0.0]);
    }

    #[test]
    fn it_can_become_points_that_sound_the_same() {
        let (mut p, [_, music], _) = project();
        for volume in [Envelope::constant(-3.0), Envelope::from_keys([Keyframe::at(1.8, -3.0, Curve::Smooth), Keyframe::at(6.6, -9.0, Curve::Linear), Keyframe::at(9.0, 0.0, Curve::Linear)])] {
            (p.audio_tracks[1].volume_db, p.audio_tracks[1].show_volume) = (volume, false);
            turn(&mut p, music, true);
            let before = render_audio(&p, &Runtime::for_project(&p), Time::ZERO, s(12.0));
            assert!(to_points(&mut p, music) && p.audio_tracks[1].show_volume && !of(&p, music).unwrap().on);
            let after = render_audio(&p, &Runtime::for_project(&p), Time::ZERO, s(12.0));
            let worst = before.channel(0).iter().zip(after.channel(0)).map(|(a, b)| (a - b).abs()).fold(0.0, f32::max);
            // Less than a tenth of a decibel.
            assert!(worst < 0.0055, "{worst}");
            assert!(!to_points(&mut p, music), "nothing goes down by itself any more");
        }
    }

    #[test]
    fn a_voice_or_a_music_inside_another_timeline_goes_on() {
        let (mut p, [voice, music], _) = project();
        let clips = [0, 1].map(|t| p.audio_tracks[t].events[0].id);
        let sound = |p: &Project| render_audio(p, &Runtime::for_project(p), Time::ZERO, s(12.0));
        let same = |a: &AudioBuffer, b: &AudioBuffer| a.channel(0).iter().zip(b.channel(0)).all(|(a, b)| (a - b).abs() < 3e-3);
        let before = sound(&p);
        // Both together: it goes down in there.
        let mut both = p.clone();
        let made = timelines::nest(&mut both, &clips, "Both").unwrap();
        assert!(same(&before, &sound(&both)));
        let inside = &both.timelines[0].audio_tracks;
        assert!(inside[1].duck.as_ref().is_some_and(|d| d.on) && !inside[1].volume_db.is_animated());
        // Taken out again: the same, and a voice that was not in there does not count.
        let rt = Runtime::for_project(&both);
        timelines::unnest(&mut both, &rt, made.clips[0]);
        assert!(same(&before, &sound(&both)));
        // The voice alone: it lowers the music from there.
        let mut one = p.clone();
        timelines::nest(&mut one, &clips[..1], "Voice").unwrap();
        near(at(&one, music, [1.0, 2.5]), [0.0, -12.0]);
        assert!(same(&before, &sound(&one)));
        // The music alone: what holds it goes down.
        let mut other = p.clone();
        let made = timelines::nest(&mut other, &clips[1..], "Music").unwrap();
        assert!(same(&before, &sound(&other)) && other.timelines[0].audio_tracks[0].duck.is_none());
        assert_eq!(edit::locate(&other, made.clips[0]).map(|l| other.audio_tracks[l.track].duck.is_some()), Some(true));
        // With something else, and without the voice: points.
        let id = p.new_id();
        let track = p.add_audio_track("Game").id;
        let media = tone(&mut p, "game");
        p.audio_tracks[2].add(AudioEvent::new(id, media, s(1.0), s(2.0)).with_gain(-20.0));
        p.audio_tracks[1].duck.as_mut().unwrap().ignored = vec![track];
        let before = sound(&p);
        timelines::nest(&mut p, &[clips[1], id], "Rest").unwrap();
        assert!(same(&before, &sound(&p)));
        let inside = &p.timelines[0].audio_tracks[0];
        assert!(inside.duck.is_none() && inside.volume_db.is_animated());
        assert_eq!(p.audio_tracks[0].id, voice);
    }

    #[test]
    fn a_timeline_inside_another_goes_down_for_the_voices_that_are_deeper_still() {
        let (mut p, _, _) = project();
        let clips = [0, 1].map(|t| p.audio_tracks[t].events[0].id);
        let before = render_audio(&p, &Runtime::for_project(&p), Time::ZERO, s(12.0));
        timelines::nest(&mut p, &clips[..1], "Voice").unwrap();
        let all: Vec<Id> = p.audio_tracks.iter().flat_map(|t| &t.events).map(|e| e.id).collect();
        timelines::nest(&mut p, &all, "All").unwrap();
        let mut rt = Runtime::for_project(&p);
        let after = render_audio(&p, &rt, Time::ZERO, s(12.0));
        assert!(before.channel(0).iter().zip(after.channel(0)).all(|(a, b)| (a - b).abs() < 1e-3));
        // It is listened to: what is heard changes without anything else having moved.
        let voice = p.media[0].id;
        assert!(!rt.sync(&p));
        p.media[0].talk.clear();
        assert!(rt.sync(&p));
        learn(&mut p, voice, talk(&[(10.0, 11.0)]));
        assert!(rt.sync(&p));
        let after = render_audio(&p, &rt, Time::ZERO, s(12.0));
        let peak = |sound: &AudioBuffer, t: f64| sound.channel(0)[(t * f64::from(SR)) as usize..][..4800].iter().fold(0.0f32, |m, x| m.max(x.abs()));
        near([2.5, 10.5].map(|t| peak(&before, t)), [0.625, 1.0]);
        near([2.5, 10.5].map(|t| peak(&after, t)), [1.0, 0.625]);
    }

    #[test]
    fn what_was_not_listened_to_is_asked_for_once() {
        let mut p = Project::new(ProjectSettings::default());
        let file = |p: &mut Project, name: &str| p.add_media(name, MediaSource::File { path: name.into() });
        let (voice, long) = (file(&mut p, "voice.wav"), file(&mut p, "long.wav"));
        let tracks = ["Voice", "Long", "Music"].map(|n| p.add_audio_track(n).id);
        let mut rt = Runtime::for_project(&p);
        for (m, length) in [(voice, 20), (long, 3600)] {
            rt.set_sounds(m, vec![rveg_media::Sound::alone(std::sync::Arc::new(Clip { sample_rate: 100, data: AudioBuffer::new(1, 100 * length) }))]);
        }
        let ids = [0; 3].map(|_| p.new_id());
        p.audio_tracks[0].add(AudioEvent::new(ids[0], voice, s(1.0), s(5.0)));
        p.audio_tracks[1].add(AudioEvent { take_offset: s(1000.0), ..AudioEvent::new(ids[1], long, s(1.0), s(5.0)) });
        let wanted = |p: &Project| missing(p, &rt).iter().map(|u| (u.media, u.from.seconds(), u.to.seconds())).collect::<Vec<_>>();
        // Nothing goes down: nothing to listen to.
        assert_eq!(wanted(&p), []);
        turn(&mut p, tracks[2], true);
        assert_eq!(wanted(&p), [(voice, 0.0, 20.0), (long, 990.0, 1015.0)]);
        // A track that does not count, a file that is not there.
        place(&mut p, tracks[2]).unwrap().as_mut().unwrap().ignored = vec![tracks[1]];
        assert_eq!(wanted(&p), [(voice, 0.0, 20.0)]);
        place(&mut p, tracks[2]).unwrap().as_mut().unwrap().ignored.clear();
        let heard = |a: f64, b: f64, parts: &[(f64, f64)]| Talk { stream: 0, heard: spans(&[(a, b)]), parts: Shared::new(spans(parts)) };
        learn(&mut p, voice, heard(0.0, 20.0, &[]));
        learn(&mut p, long, heard(990.0, 1015.0, &[(1001.0, 1015.0)]));
        assert_eq!(wanted(&p), []);
        // Drawn out a little: known already. A lot: only what is not, in parts, one sentence across both.
        p.audio_tracks[1].events[0].length = s(12.0);
        assert_eq!(wanted(&p), []);
        p.audio_tracks[1].events[0].length = s(700.0);
        assert_eq!(wanted(&p), [(long, 1015.0, 1315.0), (long, 1315.0, 1615.0), (long, 1615.0, 1710.0)]);
        learn(&mut p, long, heard(1015.0, 1315.0, &[(1015.1, 1017.0)]));
        let known = &p.media_item(long).unwrap().talk;
        assert_eq!((known.len(), &known[0].heard, &*known[0].parts), (1, &spans(&[(990.0, 1315.0)]), &spans(&[(1001.0, 1017.0)])));
        assert!(holds(known, &heard(1000.0, 1100.0, &[])) && !holds(known, &heard(1300.0, 1400.0, &[])) && !holds(known, &Talk { stream: 1, ..heard(1000.0, 1100.0, &[]) }));
        // All the rest at once, before an export; or stopped.
        assert!(ready(&p, &rt, &|_| false).is_none());
        let known = ready(&p, &rt, &|_| true).unwrap().0.into_owned();
        assert_eq!(wanted(&known), []);
        assert!(matches!(ready(&known, &rt, &|_| true), Some((Cow::Borrowed(_), Cow::Borrowed(_)))));
    }

    #[test]
    fn it_is_in_the_file_and_older_versions_are_told() {
        let (mut p, [voice, music], [said, _]) = project();
        p.audio_tracks[1].duck.as_mut().unwrap().ignored.push(voice);
        let text = crate::document::to_json(&p);
        assert!(text.contains("\"version\": 7"));
        assert_eq!(crate::document::from_json(&text).unwrap(), p);
        // Damaged: read all the same.
        let d = p.audio_tracks[1].duck.as_mut().unwrap();
        (d.depth, d.up) = (900.0, s(-3.0));
        d.ignored.push(Id(4242));
        p.media[0].talk[0].parts = Shared::new(spans(&[(3.0, 2.0)]));
        let back = crate::document::from_json(&crate::document::to_json(&p)).unwrap();
        assert_eq!(of(&back, music), Some(&Duck { depth: DEEPEST_DB, up: Time::ZERO, down: s(0.5), pauses: s(1.0), ignored: vec![voice], ..Duck::default() }));
        assert!(back.media_item(said).unwrap().talk.is_empty());
        // Without any, a project is the one it was.
        p.audio_tracks[1].duck = None;
        p.media[0].talk.clear();
        let text = crate::document::to_json(&p);
        assert!(text.contains("\"version\": 1") && !text.contains("duck") && !text.contains("talk"));
    }

    #[test]
    fn other_programs_get_it_as_points() {
        let (mut p, _, [_, music]) = project();
        p.media.iter_mut().find(|m| m.id == music).unwrap().source = MediaSource::File { path: "music.wav".into() };
        p.audio_tracks[1].events[0].fade_in = Fade::NONE;
        let none = std::collections::HashMap::new();
        let told = crate::exchange::describe(&p, &std::collections::HashMap::new(), &none, None, &crate::exchange::FCP7);
        let clip = told.edit.sequences[0].audio.iter().flat_map(|t| &t.clips).next().unwrap();
        let gain = Envelope::from_keys(clip.gain.iter().map(|(t, v, c)| Keyframe::new(*t, *v, *c)));
        near([1.0, 2.5, 4.5, 6.5].map(|t| gain.value_at(s(t))), [1.0, db_to_gain(-12.0), 1.0, db_to_gain(-12.0)]);
    }
}
