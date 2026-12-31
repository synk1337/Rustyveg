//! Block-based audio mixing: events (their own FX, gain and fades) → track FX → track
//! volume/pan → the bus of the track, if it has one (FX, volume/pan), and those that it goes to in its turn →
//! master bus. A bus may also get a part of any of them, before or after their volume ([`crate::buses`]). A track
//! or a bus that goes down while someone speaks ([`crate::duck`]) does so with its volume. The last of all is the
//! loudness the whole is brought to ([`crate::loud`]).
//!
//! Unlike video, audio has state (reverb, compressor…): rendering is sequential and
//! [`AudioRenderer::reset`] must be called on every playback jump.
//!
//! The engine receives the project **on every block**: during playback, the interface can change
//! a setting (volume, effect parameter) and the effect is immediate. The DSP processors are
//! only recreated if the structure (tracks, effect chains) changes.
//!
//! Some effects answer late, for they have to hear what comes next. Nothing is late for all that: each
//! effect asks the one before it, and in the end the clips, for the sound it needs, ahead ([`Pass`]). A sound that
//! goes to several places may be asked for at a different moment by each: it is kept for a while ([`Kept`]).
//!
//! In a project on six speakers, a track whose clips have one or two channels works on two up to its volume, where it
//! takes its place around who listens ([`Around`]); one with a sound made for six works on all of them, like the buses.

use std::collections::HashMap;

use rveg_audio::around::{self, AROUND, LOW, Lows, Place};
use rveg_audio::loud::{Leveler, Moment};
use rveg_audio::stretch::{Map, Stretch, Taped, tape};
use rveg_audio::{AudioBuffer, AudioContext, AudioProcessor, AudioSource, db_to_gain};
use rveg_core::params::{any_steps, held};
use rveg_core::{Envelope, Param, ParamValue, ParamValues, Params, PluginInfo, PluginRef, Time, VelocityMap};

use crate::beats;
use crate::buses::{self, Way};
use crate::duck::Lowered;
use crate::loud::Loudness;
use crate::model::{Around, AudioEvent, AudioTrack, Id, Pitch, Project, Sent, volume_of};
use crate::runtime::Runtime;

/// Default block size (≈ 10.7 ms at 48 kHz).
pub const BLOCK: usize = 512;

/// An effect at work.
struct Link {
    proc: Box<dyn AudioProcessor>,
    /// The sample that goes on from what it heard ([`Pass`]).
    next: i64,
}

impl Link {
    fn new(proc: Box<dyn AudioProcessor>) -> Link {
        Link { proc, next: i64::MIN }
    }

    fn reset(&mut self) {
        self.proc.reset();
        self.next = i64::MIN;
    }
}

type Chain = Vec<Option<Link>>;

/// A track or a bus at work.
#[derive(Default)]
struct Node {
    fx: Chain,
    kept: Kept,
    lows: Option<Deep>,
}

/// What the speaker of the lowest sounds gets of a track or a bus, before its volume.
struct Deep {
    lows: Lows,
    /// The sample that goes on from what it heard.
    next: i64,
    /// What comes out of the effects.
    sound: AudioBuffer,
}

/// What came out of the effects of a track or a bus lately, for the places where it goes: one of them may have an
/// effect that asks for it ahead, and another not. The effects work once for all of them.
#[derive(Default)]
struct Kept {
    /// The sample it begins at.
    from: i64,
    channels: Vec<Vec<f32>>,
    part: AudioBuffer,
}

/// For how long it is kept (samples), and how far ahead of what there is one may ask for more: further, it is a jump.
const KEPT: usize = 96_000;
const AHEAD: i64 = 48_000;

impl Kept {
    fn end(&self) -> i64 {
        self.from + self.channels.first().map_or(0, |c| c.len() as i64)
    }

    /// Whether it still has something of the sample `at`.
    fn holds(&self, at: i64) -> bool {
        self.from <= at && at < self.end()
    }

    fn forget(&mut self) {
        self.channels.clear();
    }

    /// The sound from the sample `at`; `source` makes what follows on from what there is.
    fn read(&mut self, at: i64, out: &mut AudioBuffer, source: &mut dyn FnMut(i64, &mut AudioBuffer)) {
        if self.channels.len() != out.channels() || at < self.from || at > self.end() + AHEAD {
            (self.from, self.channels) = (at, vec![Vec::new(); out.channels()]);
        }
        let last = at + out.frames() as i64;
        while self.end() < last {
            self.part.resize(out.channels(), (last - self.end()).min(BLOCK as i64) as usize);
            source(self.end(), &mut self.part);
            for (ch, kept) in self.channels.iter_mut().enumerate() {
                kept.extend_from_slice(self.part.channel(ch));
            }
        }
        let (first, count) = ((at - self.from) as usize, out.frames());
        for (ch, kept) in self.channels.iter().enumerate() {
            out.channel_mut(ch).copy_from_slice(&kept[first..first + count]);
        }
        let old = first.saturating_sub(KEPT);
        if old > KEPT {
            self.channels.iter_mut().for_each(|kept| _ = kept.drain(..old));
            self.from += old as i64;
        }
    }
}

/// What brings the whole to its loudness, and the sample that goes on from what it heard.
struct Level {
    leveler: Leveler,
    next: i64,
}

impl Level {
    /// Like [`Pass::pull`]: what comes out of it from the sample `at`.
    fn pull(&mut self, (gain, ceiling): (f32, f32), at: i64, out: &mut AudioBuffer, source: &mut dyn FnMut(i64, &mut AudioBuffer)) {
        let late = self.leveler.late() as i64;
        if self.next != at + late {
            self.leveler.reset();
            let mut ahead = AudioBuffer::new(out.channels(), late as usize);
            source(at, &mut ahead);
            self.leveler.level(&mut ahead, gain, ceiling);
        }
        source(at + late, out);
        self.leveler.level(out, gain, ceiling);
        self.next = at + late + out.frames() as i64;
    }
}

#[derive(Default)]
pub struct AudioRenderer {
        /// Signature of the structure the processors were created for: on how many channels, and which.
    layout: Layout,
    format: (u32, usize),
    /// Which plug-ins of others there were ([`rveg_plugins::edition`]).
    edition: u64,
    /// From where to where the sounds go.
    routes: Vec<(Id, Option<Id>)>,
    /// See [`AudioRenderer::of_the_editor`].
    shown: bool,
    /// See [`AudioRenderer::of_tracks`].
    only: Option<Vec<Id>>,
    /// The tracks, then the buses.
    nodes: Vec<Node>,
    master_fx: Chain,
    level: Option<Level>,
    /// By how much each goes down while someone speaks.
    lowered: Lowered,
    clips: Clips,
    /// Those to work in, one for each track or bus that a sound goes through on its way.
    spare: Vec<AudioBuffer>,
        /// Peaks measured since the last call to [`AudioRenderer::take_levels`].
    levels: Levels,
}

/// What the clips need to be heard.
#[derive(Default)]
struct Clips {
        /// The chains of the events that have effects, by event.
    event_fx: Vec<(Id, Chain)>,
    event_buf: AudioBuffer,
    /// The events that play at another speed while their pitch stays, or at another pitch: where
    /// each one is.
    voices: Vec<Voice>,
    /// Blocks asked for backward: see [`AudioRenderer::scrub`].
    scrub: bool,
        /// An event's samples in the block, at the project's channels, for its effects.
    clip_buf: AudioBuffer,
}

struct Voice {
    event: Id,
    media: Id,
    /// Moved in pitch after having played like a tape: its speed then (offset, rate, velocity). What
    /// was computed from the sound only holds as long as it stays.
    tape: Option<(Time, f64, Option<Envelope<f64>>)>,
    sound: Stretch,
}

/// Peaks (maximum absolute value, per left / right channel) for the mixer's VU meters.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Levels {
    /// Master bus output, after its volume (above 1.0: clipping).
    pub master: [f32; 2],
    /// The same for each of the six speakers, in a project that has them.
    pub around: Option<[f32; AROUND]>,
        /// Each audio track and each bus (by identifier), after effects, volume and pan.
    pub tracks: Vec<(Id, [f32; 2])>,
    /// How loud the whole is, when that is measured while it plays.
    pub loud: Option<Moment>,
}

impl Levels {
        /// Keeps the maximum of `self` and `other`.
    pub fn merge(&mut self, other: &Levels) {
        for c in 0..2 {
            self.master[c] = self.master[c].max(other.master[c]);
        }
        self.around = match (self.around, other.around) {
            (Some(a), Some(b)) => Some(std::array::from_fn(|c| a[c].max(b[c]))),
            (was, now) => now.or(was),
        };
        self.loud = other.loud.or(self.loud);
        for (id, peak) in &other.tracks {
            match self.tracks.iter_mut().find(|(i, _)| i == id) {
                Some((_, p)) => {
                    p[0] = p[0].max(peak[0]);
                    p[1] = p[1].max(peak[1]);
                }
                None => self.tracks.push((*id, *peak)),
            }
        }
    }

    pub fn track(&self, id: Id) -> [f32; 2] {
        self.tracks.iter().find(|(i, _)| *i == id).map_or([0.0; 2], |(_, p)| *p)
    }
}

/// The peak of a track or a bus: that of the last time it was asked for.
fn note(levels: &mut Vec<(Id, [f32; 2])>, id: Id, peak: [f32; 2]) {
    match levels.iter_mut().find(|l| l.0 == id) {
        Some(l) => l.1 = peak,
        None => levels.push((id, peak)),
    }
}

/// Peaks of a buffer: in stereo (a mono buffer gives the same value to both sides), and of each of the six speakers.
fn peaks(buf: &AudioBuffer) -> ([f32; 2], Option<[f32; AROUND]>) {
    let peak = |ch: usize| buf.channel(ch).iter().fold(0.0f32, |m, x| m.max(x.abs()));
    match buf.channels() {
        0 => ([0.0; 2], None),
        1 => ([peak(0); 2], None),
        AROUND => {
            let all = std::array::from_fn(peak);
            (around::sides(&all), Some(all))
        }
        _ => ([peak(0), peak(1)], None),
    }
}

/// The chains of effects of a project: whose they are, on how many channels they work, and what they are made of.
type Layout = Vec<(Id, usize, Vec<String>)>;

/// On how many channels a track works.
fn width(project: &Project, rt: &Runtime, track: &AudioTrack) -> usize {
    let all = project.settings.channels;
    let wide = || track.events.iter().any(|e| rt.sound_channels(e.media, e.stream) > 2);
    if all == AROUND && !wide() { 2 } else { all }
}

fn layout_of(project: &Project, rt: &Runtime) -> Layout {
    let ids = |chain: &[PluginRef]| chain.iter().map(|r| r.plugin.clone()).collect();
    let all = project.settings.channels;
    let widths: Vec<usize> = project.audio_tracks.iter().map(|t| width(project, rt, t)).collect();
    let tracks = || project.audio_tracks.iter().zip(&widths);
    let mut l: Vec<_> = tracks().map(|(t, w)| (t.id, *w, ids(&t.fx))).collect();
    l.extend(project.buses.iter().map(|b| (b.id, all, ids(&b.fx))));
    l.push((Id(0), all, ids(&project.master_fx)));
    l.extend(tracks().flat_map(|(t, w)| t.events.iter().filter(|e| !e.fx.is_empty()).map(|e| (e.id, *w, ids(&e.fx)))));
    l
}

impl AudioRenderer {
    pub fn new() -> Self {
        Self::default()
    }

    /// The one that is listened to while editing: the plug-ins it plays with are those that their windows show.
    pub fn of_the_editor() -> Self {
        Self { shown: true, ..Self::default() }
    }

    /// Only what is heard of the sound of these tracks, in the buses they go through too: all the tracks of a
    /// project shared out between several, the sum of what each one gives is the whole mix (an effect that
    /// changes with how loud it gets, a compressor on the master bus, hears less at a time).
    pub(crate) fn of_tracks(only: &[Id]) -> Self {
        Self { only: Some(only.to_vec()), ..Self::default() }
    }

    /// A track that goes elsewhere: the effects of the buses it leaves and of those it joins have already
    /// listened further on, those that answer late. They listen again, or it would be heard twice, or not at
    /// all, for a moment.
    fn follow_routes(&mut self, project: &Project) {
        let routes = buses::routes(&project.audio_tracks, &project.buses);
        if routes == self.routes {
            return;
        }
        for (bus, node) in project.buses.iter().zip(&mut self.nodes[project.audio_tracks.len()..]) {
            // A bus between the two changes nothing: only the tracks have a sound.
            let from = |routes| {
                let mut all = buses::reaching(routes, bus.id);
                all.retain(|id| project.audio_tracks.iter().any(|t| t.id == *id));
                all
            };
            if from(&routes) != from(&self.routes) {
                node.fx.iter_mut().flatten().for_each(|l| l.next = i64::MIN);
                node.kept.forget();
            }
        }
        self.routes = routes;
    }

        /// Recreates the processors if the project's structure changed.
    fn prepare(&mut self, project: &Project, rt: &Runtime) {
        let format = (project.settings.sample_rate, project.settings.channels);
        let layout = layout_of(project, rt);
        // A plug-in that was missing may have been found.
        let edition = rveg_plugins::edition();
        if layout == self.layout && format == self.format && edition == self.edition {
            return;
        }
        self.edition = edition;
        // What there was, in the order of the layout: a chain that stays the same goes on as if nothing had
        // happened elsewhere.
        let alone = |fx: Chain| Node { fx, ..Node::default() };
        let nodes = self.nodes.drain(..).chain([alone(std::mem::take(&mut self.master_fx))]).chain(self.clips.event_fx.drain(..).map(|e| alone(e.1)));
        let mut old: HashMap<Id, (usize, Vec<String>, Node)> = self.layout.drain(..).zip(nodes).map(|((id, width, names), node)| (id, (width, names, node))).collect();
        if format != self.format {
            old.clear();
            self.level = None;
        }
        let widths: HashMap<Id, usize> = layout.iter().map(|l| (l.0, l.1)).collect();
        let mut build = |id: Id, chain: &[PluginRef]| -> Node {
            let width = widths.get(&id).copied().unwrap_or(format.1);
            let (_, mut names, node) = old.remove(&id).filter(|o| o.0 == width).unwrap_or_default();
            if names.iter().eq(chain.iter().map(|r| &r.plugin)) && node.fx.iter().all(Option::is_some) {
                return node;
            }
            let mut links = node.fx;
            // In another one, an effect that was already there is not made again, for some take long to make:
            // it forgets what it heard.
            links.iter_mut().flatten().for_each(Link::reset);
            let one = |r: &PluginRef| {
                let kept = names.iter().position(|n| *n == r.plugin).and_then(|i| {
                    names.remove(i);
                    links.remove(i)
                });
                kept.or_else(|| rt.registry.audio_fx(&r.plugin).map(|fx| Link::new(fx.instantiate(format.0, width))))
            };
            alone(chain.iter().map(one).collect())
        };
        self.nodes = project.audio_tracks.iter().map(|t| (t.id, &t.fx)).chain(project.buses.iter().map(|b| (b.id, &b.fx))).map(|(id, fx)| build(id, fx)).collect();
        self.master_fx = build(Id(0), &project.master_fx).fx;
        let events = project.audio_tracks.iter().flat_map(|t| &t.events).filter(|e| !e.fx.is_empty());
        self.clips.event_fx = events.map(|e| (e.id, build(e.id, &e.fx).fx)).collect();
        if self.shown {
            let chains = self.nodes.iter_mut().map(|n| &mut n.fx).chain([&mut self.master_fx]).chain(self.clips.event_fx.iter_mut().map(|e| &mut e.1));
            for ((owner, ..), chain) in layout.iter().zip(chains) {
                for (i, link) in chain.iter_mut().enumerate() {
                    if let Some(link) = link {
                        link.proc.placed(owner.0, i);
                    }
                }
            }
        }
        self.layout = layout;
        self.format = format;
    }

        /// Forgets the effects' state (to call after a playback jump).
    pub fn reset(&mut self) {
        for n in &mut self.nodes {
            n.kept.forget();
            n.lows = None;
        }
        let clips = self.clips.event_fx.iter_mut().map(|(_, chain)| chain);
        self.nodes.iter_mut().map(|n| &mut n.fx).chain([&mut self.master_fx]).chain(clips).flatten().flatten().for_each(Link::reset);
        self.level = None;
        self.clips.voices.clear();
    }

    /// The blocks to come are asked for backward (shuttle), each on its own: a pitch cannot be
    /// kept from one to the next, all sounds play like a tape. Nor is an effect heard that has to listen
    /// for a while beforehand.
    pub fn scrub(&mut self, on: bool) {
        self.clips.scrub = on;
    }

        /// Peaks measured since the previous call (reset to zero).
    pub fn take_levels(&mut self) -> Levels {
        std::mem::take(&mut self.levels)
    }

        /// Renders `out.frames()` samples starting at timeline sample `start`.
    pub fn render(&mut self, project: &Project, rt: &Runtime, start: i64, out: &mut AudioBuffer) {
        self.prepare(project, rt);
        self.follow_routes(project);
        self.lowered.follow(project);
        let s = &project.settings;
        let (sr, n) = (s.sample_rate, out.frames());
        if out.channels() != s.channels {
            out.resize(s.channels, n);
        }
        let AudioRenderer { nodes, master_fx, level, lowered, clips, spare, layout, .. } = self;
        let pass = |chain| Pass { project, start: Time::ZERO, rt, chain, sample_rate: sr, scrub: clips.scrub };
        let master = pass(&project.master_fx);
        let tracks = project.audio_tracks.iter().map(|t| Source { id: t.id, volume: &t.volume_db, pan: &t.pan, around: &t.around, sends: &t.sends, pass: pass(&t.fx), track: Some(t) });
        let sources: Vec<Source> = tracks.chain(project.buses.iter().map(|b| Source { id: b.id, volume: &b.volume_db, pan: &b.pan, around: &b.around, sends: &b.sends, pass: pass(&b.fx), track: None })).collect();
        // What is not heard has no level.
        let mut levels = Levels { tracks: sources.iter().map(|s| (s.id, [0.0; 2])).collect(), ..Levels::default() };
        let mut ways = buses::playing(&project.audio_tracks, &project.buses);
        if let Some(only) = &self.only {
            ways = buses::taken(ways, &project.audio_tracks, only);
        }
        let mut mix = Mix { ways, sources, layout, nodes, clips, lowered, levels: &mut levels.tracks, spare };
        let mut mixed = |at: i64, out: &mut AudioBuffer| {
            master.pull(master_fx, at, out, &mut |at, out| mix.arrives(None, at, out));
            let (ctx, n) = (master.context(at), out.frames());
            let (g0, g1) = (db_to_gain(volume_of(&project.master_volume_db, ctx.time)), db_to_gain(volume_of(&project.master_volume_db, ctx.end(n))));
            for ch in out.channels_mut() {
                for (i, x) in ch.iter_mut().enumerate() {
                    *x *= g0 + (g1 - g0) * i as f32 / n as f32;
                    // Safeguard: a diverging effect must never send NaN to the speakers.
                    if x.is_nan() || x.abs() >= 1e9 {
                        *x = 0.0;
                    }
                }
            }
        };
        match project.loudness.as_ref().and_then(Loudness::level) {
            Some(to) => level.get_or_insert_with(|| Level { leveler: Leveler::new(sr, s.channels), next: i64::MIN }).pull(to, start, out, &mut mixed),
            None => {
                *level = None;
                mixed(start, out);
            }
        }
        (levels.master, levels.around) = peaks(out);
        self.levels.merge(&levels);
    }
}

/// A track or a bus, as the mix sees it.
struct Source<'a> {
    id: Id,
    volume: &'a Param,
    pan: &'a Param,
    around: &'a Around,
    sends: &'a [Sent],
    pass: Pass<'a>,
    /// `None`: it is a bus.
    track: Option<&'a AudioTrack>,
}

/// The tracks and the buses together, from any sample: the effects further on may ask for them ahead.
struct Mix<'a, 'b> {
    /// The ways that are heard.
    ways: Vec<Way>,
    /// The tracks, then the buses, as [`AudioRenderer::nodes`].
    sources: Vec<Source<'a>>,
    /// On how many channels each one works: it begins with them.
    layout: &'b Layout,
    nodes: &'b mut [Node],
    clips: &'b mut Clips,
    lowered: &'b Lowered,
    levels: &'b mut Vec<(Id, [f32; 2])>,
    spare: &'b mut Vec<AudioBuffer>,
}

impl Mix<'_, '_> {
    /// All that comes to a bus; `None`: to the master bus.
    fn arrives(&mut self, to: Option<usize>, at: i64, out: &mut AudioBuffer) {
        out.clear();
        for k in 0..self.ways.len() {
            let way = self.ways[k];
            if way.to != to {
                continue;
            }
            let mut sound = self.spare.pop().unwrap_or_default();
            let (width, around) = (self.layout[way.from].1, out.channels() == AROUND);
            // What the speaker of the lowest sounds gets comes along, after the others.
            let low = self.sources[way.from].around.lows().filter(|_| around);
            sound.resize(width + usize::from(low.is_some()), out.frames());
            self.leaves(way.from, at, &mut sound);
            let s = &self.sources[way.from];
            let ctx = s.pass.context(at);
            let lowered = self.lowered.of(s.id);
            let volume = |t: Time| db_to_gain(volume_of(s.volume, t) + lowered.map_or(0.0, |l| l.value_at(t)));
            match way.sent.map(|i| &s.sends[i]) {
                None => {
                    let peak = if around { spread(&volume, &|t| s.around.place(s.pan, t), low, (&sound, width), out, &ctx) } else { apply_volume_pan((&volume, Some(s.pan)), &sound, out, &ctx) };
                    note(self.levels, s.id, peak);
                }
                Some(sent) => {
                    let level = |t: Time| db_to_gain(volume_of(&sent.level_db, t));
                    let both = |t: Time| volume(t) * level(t);
                    if around && sent.before {
                        spread(&level, &|_| Place::default(), None, (&sound, width), out, &ctx);
                    } else if around {
                        spread(&both, &|t| s.around.place(s.pan, t), low, (&sound, width), out, &ctx);
                    } else if sent.before {
                        apply_volume_pan((&level, None), &sound, out, &ctx);
                    } else {
                        apply_volume_pan((&both, Some(s.pan)), &sound, out, &ctx);
                    }
                }
            }
            self.spare.push(sound);
        }
    }

    /// What comes out of the effects of a track or a bus, before its volume. With one more channel than it works on:
    /// its lowest sounds, all together.
    fn leaves(&mut self, n: usize, at: i64, out: &mut AudioBuffer) {
        let several = self.ways.iter().filter(|w| w.from == n).count() > 1;
        // It is there again before it is asked for again: nothing goes round in circles.
        let Node { mut fx, mut kept, mut lows } = std::mem::take(&mut self.nodes[n]);
        let width = self.layout[n].1;
        let Pass { project, rt, .. } = self.sources[n].pass;
        let (pass, track, first_bus) = (self.sources[n].pass, self.sources[n].track, self.sources.len() - project.buses.len());
        let mut goes_in = |at: i64, buf: &mut AudioBuffer| match track {
            Some(t) => self.clips.mix(project, rt, t, at, buf),
            None => self.arrives(Some(n - first_bus), at, buf),
        };
        if out.channels() == width {
            lows = None;
        }
        let mut comes_out = |at: i64, buf: &mut AudioBuffer| {
            if buf.channels() == width {
                return pass.pull(&mut fx, at, buf, &mut goes_in);
            }
            let Deep { lows, next, sound } = lows.get_or_insert_with(|| Deep { lows: Lows::new(pass.sample_rate), next: at, sound: AudioBuffer::default() });
            if *next != at {
                lows.reset();
            }
            sound.resize(width, buf.frames());
            pass.pull(&mut fx, at, sound, &mut goes_in);
            (0..width).for_each(|ch| buf.channel_mut(ch).copy_from_slice(sound.channel(ch)));
            lows.of(sound, buf.channel_mut(width));
            *next = at + buf.frames() as i64;
        };
        // It no longer goes to several places, but one of them was ahead: what there is first.
        if several || kept.holds(at) {
            kept.read(at, out, &mut comes_out);
        } else {
            kept.forget();
            comes_out(at, out);
        }
        self.nodes[n] = Node { fx, kept, lows };
    }
}

impl Clips {
    /// The clips of a track together, from the timeline sample `at`.
    fn mix(&mut self, project: &Project, rt: &Runtime, track: &AudioTrack, at: i64, out: &mut AudioBuffer) {
        out.clear();
        for index in (0..track.events.len()).filter(|i| !track.events[*i].off) {
            self.mix_event(project, rt, track, index, at, out);
        }
    }

        /// Adds the part of an event that falls in the block to `out`.
    fn mix_event(&mut self, project: &Project, rt: &Runtime, track: &AudioTrack, index: usize, block_start: i64, out: &mut AudioBuffer) {
        let event = &track.events[index];
        let sr = project.settings.sample_rate;
        let n = out.frames() as i64;
        let (ev_start, ev_end) = (event.start.to_samples(sr), event.end().to_samples(sr));
        let (from, to) = (block_start.max(ev_start), (block_start + n).min(ev_end));
        if from >= to {
            return;
        }
        let Some(src) = rt.sound(event.media, event.stream) else { return };
        // The event's sound in the block, through its own effects, which see the clip's time. They may ask for
        // it ahead, or from before the clip: the file goes on.
        let (channels, len) = (out.channels(), (to - from) as usize);
        self.clip_buf.resize(channels, len);
        let Clips { event_fx, event_buf, voices, scrub, clip_buf } = self;
        let scrub = *scrub;
        let mut sound = |at: i64, out: &mut AudioBuffer| read_event(event, &*src, sr, scrub, voices, event_buf, at, out);
        match event_fx.iter_mut().find(|(id, _)| *id == event.id) {
            Some((_, links)) => Pass { project, start: event.start, rt, chain: &event.fx, sample_rate: sr, scrub }.pull(links, from - ev_start, clip_buf, &mut sound),
            None => sound(from - ev_start, clip_buf),
        }
        if to == ev_end {
            voices.retain(|v| v.event != event.id);
        }

        // An overlap on the track becomes an automatic crossfade: the incoming sound
        // follows the overlap's curve, the outgoing one its reciprocal (reversed in time).
        let prev = track.events[..index].iter().rfind(|p| !p.off).filter(|p| p.end() > event.start);
        let next = track.events[index + 1..].iter().find(|nx| !nx.off).filter(|nx| nx.start < event.end());
        let (fade_in_len, fade_in_curve) = match prev {
            Some(p) => (p.end().min(event.end()) - event.start, event.transition_curve),
            None => (event.fade_in.length, event.fade_in.curve),
        };
        let (fade_out_len, fade_out_curve) = match next {
            Some(nx) => (event.end() - nx.start, nx.transition_curve.reciprocal()),
            None => (event.fade_out.length, event.fade_out.curve),
        };
        // A volume that moves is read every `STEP` samples of the clip, whatever the blocks.
        const STEP: i64 = 64;
        let gain = db_to_gain(event.gain_db);
        let volume = event.volume.as_ref().map(|v| move |step: i64| db_to_gain(volume_of(v, Time::from_samples(step * STEP, sr))));
        let (mut step, mut ends) = (i64::MIN, (gain, gain));
        for i in 0..len {
            let sample = from - ev_start + i as i64;
            let local = Time::from_samples(sample, sr);
            let mut g = gain;
            if let Some(at) = &volume {
                let now = sample.div_euclid(STEP);
                if now != step {
                    ends = (if now == step.wrapping_add(1) { ends.1 } else { at(now) }, at(now + 1));
                    step = now;
                }
                g = ends.0 + (ends.1 - ends.0) * (sample - now * STEP) as f32 / STEP as f32;
            }
            if local < fade_in_len {
                g *= fade_in_curve.shape(local.seconds() / fade_in_len.seconds()) as f32;
            }
            let remaining = event.length - local;
            if remaining < fade_out_len {
                g *= 1.0 - fade_out_curve.shape(1.0 - remaining.seconds() / fade_out_len.seconds()) as f32;
            }
            let dst = (from - block_start) as usize + i;
            for ch in 0..channels {
                out.channel_mut(ch)[dst] += clip_buf.channel(ch)[i] * g;
            }
        }
    }
}

/// The sound of an event from its sample `at`, on the channels of `out` ([`around::lay`]: a mono source on both sides),
/// before its effects.
#[allow(clippy::too_many_arguments)]
fn read_event(event: &AudioEvent, src: &dyn AudioSource, sr: u32, scrub: bool, voices: &mut Vec<Voice>, buf: &mut AudioBuffer, at: i64, out: &mut AudioBuffer) {
    let src_channels = src.channels().max(1);
    buf.resize(src_channels, out.frames());
    let shift = event.shift();
    if event.at_own_speed() && (shift.is_none() || scrub) {
        src.read(event.take_offset.to_samples(sr) + at, buf);
    } else {
        // Position in the media (samples) at each sample of the clip.
        let speeds = event.velocity.as_ref().map(|v| VelocityMap::new(v.clone()));
        let (offset, rate, per_second) = (event.take_offset.seconds(), event.playback_rate, f64::from(sr));
        let map: Map = &|t: f64| {
            let local = t / per_second;
            (offset + rate * speeds.as_ref().map_or(local, |v| v.source_offset(Time::from_seconds(local)))) * per_second
        };
        // The speed of another clock is no reason to work on the pitch: nobody hears it move.
        let like_tape = !event.at_own_speed() && (event.pitch == Pitch::Tape || event.at_clock_speed());
        if scrub || (like_tape && shift.is_none()) {
            tape(src, map, at, buf);
        } else {
            let speed = like_tape.then(|| (event.take_offset, event.playback_rate, event.velocity.clone()));
            voices.retain(|v| v.event != event.id || (v.media == event.media && v.tape == speed));
            let i = voices.iter().position(|v| v.event == event.id).unwrap_or_else(|| {
                voices.push(Voice { event: event.id, media: event.media, tape: speed, sound: Stretch::new(sr, src_channels) });
                voices.len() - 1
            });
            let voice = &mut voices[i].sound;
            if like_tape {
                voice.shift(&Taped { src, map }, &|t| t, shift, at, buf);
            } else {
                voice.shift(src, map, shift, at, buf);
            }
        }
    }
    around::lay(buf, out);
}

/// A sound going through a chain of effects.
#[derive(Copy, Clone)]
struct Pass<'a> {
    project: &'a Project,
    /// Where its time begins, in that of the project.
    start: Time,
    rt: &'a Runtime,
    chain: &'a [PluginRef],
    sample_rate: u32,
    scrub: bool,
}

impl Pass<'_> {
    fn context(&self, at: i64) -> AudioContext {
        AudioContext::new(self.sample_rate, Time::from_samples(at, self.sample_rate))
    }

    /// The same for an effect: a plug-in of others is told where the music is.
    fn context_of(&self, info: &PluginInfo, at: i64) -> AudioContext {
        let ctx = self.context(at);
        if rveg_plugins::is_plugin(info.id) { AudioContext { pulse: beats::pulse(self.project, self.start + ctx.time), ..ctx } } else { ctx }
    }

    /// What comes out of the effects of `links` from the sample `at`; `source` gives what goes in, from any
    /// sample.
    ///
    /// The last one asks the others for its sound, as far ahead as it is late. When it does not go on from
    /// what it last heard, it begins by what comes before, for as long as it needs to get used to it.
    fn pull(&self, links: &mut [Option<Link>], at: i64, out: &mut AudioBuffer, source: &mut dyn FnMut(i64, &mut AudioBuffer)) {
        let Some((link, before)) = links.split_last_mut() else { return source(at, out) };
        let r = &self.chain[before.len()];
        let (true, Some(link), Some(fx)) = (r.enabled, link, self.rt.registry.audio_fx(&r.plugin)) else { return self.pull(before, at, out, source) };
        let info = fx.info();
        link.proc.prepare(&Params::new(info.params, &held(info.params, &r.params, self.context(at).time)).with(r.state.as_ref()), &self.context_of(info, at));
        let (late, habit) = (link.proc.latency() as i64, link.proc.habit() as i64);
        if self.scrub && habit > 0 {
            return self.pull(before, at, out, source);
        }
        if late + habit > 0 && link.next != at + late {
            link.proc.reset();
            let (mut from, mut part) = (at - habit, AudioBuffer::default());
            while from < at + late {
                part.resize(out.channels(), (at + late - from).min(BLOCK as i64) as usize);
                self.pull(before, from, &mut part, source);
                self.work(&mut *link.proc, info, r, from - late, &mut part);
                from += part.frames() as i64;
            }
        }
        self.pull(before, at + late, out, source);
        self.work(&mut *link.proc, info, r, at, out);
        link.next = at + late + out.frames() as i64;
    }

    /// `buf`, that begins at the sample `at`, through an effect. What it has on, or chosen in a list, changes at the
    /// very sample of its keyframe: the sound goes through in as many parts as there are such changes.
    fn work(&self, proc: &mut dyn AudioProcessor, info: &PluginInfo, r: &PluginRef, at: i64, buf: &mut AudioBuffer) {
        let mut through = |values: &ParamValues, at: i64, buf: &mut AudioBuffer| proc.process(buf, &Params::new(info.params, values).with(r.state.as_ref()), &self.context_of(info, at));
        // A plug-in of others follows by itself what moves.
        if rveg_plugins::is_plugin(info.id) || !any_steps(info.params, &r.params) {
            return through(&r.params, at, buf);
        }
        let first = |t: Time| {
            let n = t.to_samples(self.sample_rate);
            n + i64::from(Time::from_samples(n, self.sample_rate) < t) - at
        };
        let frames = buf.frames();
        let moved = info.params.iter().filter(|s| s.steps().is_some()).filter_map(|s| match r.params.get(s.id) {
            Some(ParamValue::Float(env)) => Some(env.keys()),
            _ => None,
        });
        let mut ends: Vec<usize> = moved.flatten().filter_map(|k| usize::try_from(first(k.time)).ok()).filter(|n| (1..frames).contains(n)).chain([frames]).collect();
        ends.sort_unstable();
        ends.dedup();
        let now = |from: usize| held(info.params, &r.params, self.context(at + from as i64).time);
        if ends.len() == 1 {
            return through(&now(0), at, buf);
        }
        let mut from = 0;
        for end in ends {
            let mut part = AudioBuffer::from_channels((0..buf.channels()).map(|c| buf.channel(c)[from..end].to_vec()).collect());
            through(&now(from), at + from as i64, &mut part);
            buf.write_at(from, &part);
            from = end;
        }
    }
}

/// Adds a sound to `out`, with the gain it has at each instant and its pan ([`around::balance`]), ramped over the block to avoid
/// clicks when an envelope moves. Returns the peak of what it adds (left, right).
fn apply_volume_pan((gain, pan): (&dyn Fn(Time) -> f32, Option<&Param>), src: &AudioBuffer, out: &mut AudioBuffer, ctx: &AudioContext) -> [f32; 2] {
    let n = src.frames();
    let t1 = ctx.end(n);
    let (v0, v1) = (gain(ctx.time), gain(t1));
    let pan = |t: Time| pan.map_or(0.0, |p| p.value_at(t).clamp(-1.0, 1.0));
    let (p0, p1) = (pan(ctx.time), pan(t1));
    let stereo = out.channels() >= 2;
    let mut peak = [0.0f32; 2];
    for i in 0..n {
        let k = i as f32 / n as f32;
        let (v, p) = (v0 + (v1 - v0) * k, p0 + (p1 - p0) * k);
        let lr = stereo.then(|| around::balance(src.channel(0)[i], src.channel(1)[i], p));
        for ch in 0..out.channels() {
            let x = v * match (lr, ch) {
                (Some((l, _)), 0) => l,
                (Some((_, r)), 1) => r,
                _ => src.channel(ch)[i],
            };
            out.channel_mut(ch)[i] += x;
            let side = ch.min(1);
            peak[side] = peak[side].max(x.abs());
        }
    }
    if out.channels() == 1 {
        peak[1] = peak[0];
    }
    peak
}

/// The same on six speakers: `sound`, on `width` channels, goes where `place` says at each instant. With `low`, that
/// one gets the lowest sounds too, at this level (dB): they are the channel that follows.
fn spread(gain: &dyn Fn(Time) -> f32, place: &dyn Fn(Time) -> Place, low: Option<f32>, (sound, width): (&AudioBuffer, usize), out: &mut AudioBuffer, ctx: &AudioContext) -> [f32; 2] {
    let n = sound.frames();
    let end = ctx.end(n);
    let (v0, v1) = (gain(ctx.time), gain(end));
    let (from, to) = (place(ctx.time).ways(width), place(end).ways(width));
    let mut peaks = [0.0f32; AROUND];
    let mut line = [0.0f32; BLOCK];
    for (speaker, peak) in peaks.iter_mut().enumerate() {
        let lows = low.filter(|_| speaker == LOW).map(|db| (width, db_to_gain(db), db_to_gain(db)));
        let mut comes = (0..width).map(|ch| (ch, from[speaker][ch], to[speaker][ch])).chain(lows).filter(|w| w.1 != 0.0 || w.2 != 0.0).peekable();
        if comes.peek().is_none() {
            continue;
        }
        let comes: Vec<_> = comes.collect();
        for first in (0..n).step_by(BLOCK) {
            let line = &mut line[..BLOCK.min(n - first)];
            line.fill(0.0);
            for (ch, a, b) in &comes {
                let (a, b) = (a * v0, b * v1);
                for (i, (x, s)) in line.iter_mut().zip(&sound.channel(*ch)[first..]).enumerate() {
                    *x += s * (a + (b - a) * (first + i) as f32 / n as f32);
                }
            }
            for (x, y) in out.channel_mut(speaker)[first..].iter_mut().zip(&*line) {
                *x += y;
                *peak = peak.max(y.abs());
            }
        }
    }
    around::sides(&peaks)
}

/// Renders all the audio between `start` and `end` (offline, in blocks of [`BLOCK`]).
pub fn render_audio(project: &Project, rt: &Runtime, start: Time, end: Time) -> AudioBuffer {
    let s = &project.settings;
    let total = (end.to_samples(s.sample_rate) - start.to_samples(s.sample_rate)).max(0) as usize;
    let mut out = AudioBuffer::new(s.channels, total);
    let mut pos = 0;
    let _ = render_audio_to(project, rt, start, end, |block| {
        out.write_at(pos, block);
        pos += block.frames();
        Ok::<(), ()>(())
    });
    out
}

/// [`render_audio`], block after block: `take` receives each one, and stops everything with an
/// error.
pub fn render_audio_to<E>(project: &Project, rt: &Runtime, start: Time, end: Time, take: impl FnMut(&AudioBuffer) -> Result<(), E>) -> Result<(), E> {
    render_with(AudioRenderer::new(), project, rt, (start, end), take)
}

/// The same with this renderer, which is new.
pub(crate) fn render_with<E>(mut renderer: AudioRenderer, project: &Project, rt: &Runtime, (start, end): (Time, Time), mut take: impl FnMut(&AudioBuffer) -> Result<(), E>) -> Result<(), E> {
    let s = &project.settings;
    let (mut pos, last) = (start.to_samples(s.sample_rate), end.to_samples(s.sample_rate));
    let mut block = AudioBuffer::new(s.channels, BLOCK);
    while pos < last {
        let len = BLOCK.min((last - pos) as usize);
        if block.frames() != len {
            block.resize(s.channels, len);
        }
        renderer.render(project, rt, pos, &mut block);
        take(&block)?;
        pos += len as i64;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::*;
    use rveg_core::Curve;
    use rveg_core::params::values;

    const SR: u32 = 48_000;

    fn s(x: f64) -> Time {
        Time::from_seconds(x)
    }

        /// Project with a 1 kHz tone at −6 dB (amplitude ≈ 0.5) and one track.
    fn project() -> (Project, Id, Id) {
        let mut p = Project::new(ProjectSettings { width: 32, height: 18, ..Default::default() });
        let tone = p.add_media(
            "beep",
            MediaSource::AudioGenerator { generator: PluginRef::new("rveg.gen.tone", values([("level", (-6.0206).into()), ("length", 3.0.into())])) },
        );
        let track = p.add_audio_track("A1").id;
        (p, tone, track)
    }

    fn peak(buf: &AudioBuffer, ch: usize, from: f64, to: f64) -> f32 {
        buf.channel(ch)[(from * SR as f64) as usize..(to * SR as f64) as usize].iter().fold(0.0, |m, x| m.max(x.abs()))
    }

    #[test]
    fn a_clips_own_effects_act_on_it_alone_in_its_time() {
        let (mut p, tone, _) = project();
        let (a, b) = (p.new_id(), p.new_id());
        // −12 dB at the clip's start, 0 dB one second into it: the clip's time, not the project's.
        let ramp = rveg_core::Envelope::from_keys([rveg_core::Keyframe::at(0.0, -12.0f32, Curve::Linear), rveg_core::Keyframe::at(1.0, 0.0, Curve::Linear)]);
        let gain = PluginRef::new("rveg.gain", values([("gain", rveg_core::ParamValue::Float(ramp))]));
        p.audio_tracks[0].add(AudioEvent::new(a, tone, s(1.0), s(1.0)).with_fx(gain));
        p.audio_tracks[0].add(AudioEvent::new(b, tone, s(2.5), s(0.5)));
        let rt = Runtime::for_project(&p);
        let out = render_audio(&p, &rt, Time::ZERO, s(3.0));
        // At the clip's start, −12 dB of 0.5; near its end, almost 0.5; the other clip untouched.
        assert!((peak(&out, 0, 1.0, 1.01) - 0.5 * 0.2512).abs() < 0.01, "{}", peak(&out, 0, 1.0, 1.01));
        assert!((peak(&out, 0, 1.95, 1.99) - 0.5).abs() < 0.02);
        assert!((peak(&out, 0, 2.6, 2.9) - 0.5).abs() < 2e-3);
        // Played in blocks with a jump, the same sound (the renderer keeps the clip's processors).
        let mut r = AudioRenderer::new();
        let mut block = AudioBuffer::new(2, BLOCK);
        r.render(&p, &rt, s(1.9).to_samples(SR), &mut block);
        let reference = render_audio(&p, &rt, s(1.9), s(1.9) + Time::from_samples(BLOCK as i64, SR));
        assert_eq!(block.channel(0), reference.channel(0));
    }

    #[test]
    fn what_an_effect_has_on_changes_at_the_very_sample_of_its_keyframes() {
        let mut p = Project::default();
        let tone = p.add_media("tone", MediaSource::AudioGenerator { generator: PluginRef::new("rveg.gen.tone", values([("freq", 440.0.into())])) });
        let id = p.new_id();
        let sr = p.settings.sample_rate;
        p.add_audio_track("A1").add(AudioEvent::new(id, tone, Time::from_seconds(0.25), Time::from_seconds(1.0)));
        let rt = Runtime::for_project(&p);
        let whole = |p: &Project| render_audio(p, &rt, Time::ZERO, Time::from_seconds(1.5));
        let plain = whole(&p);
        // In the time of the clip: upside down from its sample 1001 to its sample 9000.
        let keys = [(0, 0.0), (1001, 1.0), (9000, 0.0)].map(|(n, v)| rveg_core::Keyframe::new(Time::from_samples(n, sr), v, Curve::Hold));
        p.audio_tracks[0].events[0].fx = vec![PluginRef::new("rveg.stereo", values([("invert_left", ParamValue::Float(Envelope::from_keys(keys)))]))];
        let (out, start) = (whole(&p), Time::from_seconds(0.25).to_samples(sr) as usize);
        for i in 0..plain.frames() {
            let sign = if (1001..9000).contains(&i.wrapping_sub(start)) { -1.0 } else { 1.0 };
            assert!((out.channel(0)[i] - sign * plain.channel(0)[i]).abs() < 1e-6 && (out.channel(1)[i] - plain.channel(1)[i]).abs() < 1e-6, "{i}");
        }
    }

    #[test]
    fn a_clips_volume_follows_its_points_whatever_the_blocks() {
        let (mut p, tone, _) = project();
        let id = p.new_id();
        let mut e = AudioEvent::new(id, tone, s(0.5), s(2.0));
        // Down to a quarter in half a second, silence at once at 1 s, back at 1.5 s.
        e.volume = Some(rveg_core::Envelope::from_keys([(0.0, 0.0f32, Curve::Linear), (0.5, -12.0412, Curve::Hold), (1.0, -96.0, Curve::Hold), (1.5, 0.0, Curve::Linear)].map(|(t, v, c)| rveg_core::Keyframe::at(t, v, c))));
        p.audio_tracks[0].add(e);
        let rt = Runtime::for_project(&p);
        let out = render_audio(&p, &rt, Time::ZERO, s(3.0));
        for (from, to, level) in [(0.5, 0.502, 0.5), (0.749, 0.751, 0.25), (1.1, 1.4, 0.125), (1.51, 1.99, 0.0), (2.01, 2.4, 0.5)] {
            let heard = peak(&out, 0, from, to);
            assert!((heard - level).abs() < 0.01, "{from}: {heard}");
        }
        // From anywhere, in blocks of any size: the same samples.
        let mut r = AudioRenderer::new();
        for (from, size) in [(30_001i64, 777usize), (30_778, 64), (40_000, 1)] {
            let mut block = AudioBuffer::new(2, size);
            r.render(&p, &rt, from, &mut block);
            for i in 0..size {
                assert!((block.channel(0)[i] - out.channel(0)[from as usize + i]).abs() < 1e-6, "{from} + {i}");
            }
        }
    }

    #[test]
    fn event_lands_at_its_position_with_gain() {
        let (mut p, tone, _) = project();
        let id = p.new_id();
        p.audio_tracks[0].add(AudioEvent::new(id, tone, s(0.5), s(1.0)).with_gain(-6.0206));
        let rt = Runtime::for_project(&p);
        let out = render_audio(&p, &rt, Time::ZERO, s(2.0));
        assert_eq!(peak(&out, 0, 0.0, 0.499), 0.0);
        assert!((peak(&out, 0, 0.6, 1.4) - 0.25).abs() < 2e-3);
        assert_eq!(peak(&out, 0, 1.501, 2.0), 0.0);
    }

    #[test]
    fn a_faster_event_reads_more_media_and_rises_in_pitch() {
        let (mut p, tone, _) = project();
        let id = p.new_id();
        let mut e = AudioEvent::new(id, tone, Time::ZERO, s(1.0));
        (e.playback_rate, e.pitch) = (2.0, Pitch::Tape);
        p.audio_tracks[0].add(e);
        let rt = Runtime::for_project(&p);
        let out = render_audio(&p, &rt, Time::ZERO, s(1.5));
        // Twice the frequency of the 1 kHz tone: 4000 sign changes per second.
        assert!((crossings(&out, 0.1, 0.9) - 3200.0).abs() < 20.0);
        // Same level, and silence once the event ends.
        assert!((peak(&out, 0, 0.1, 0.9) - 0.5).abs() < 0.01);
        assert_eq!(peak(&out, 0, 1.01, 1.5), 0.0);
    }

    /// Sign changes between two instants.
    fn crossings(out: &AudioBuffer, from: f64, to: f64) -> f64 {
        let c = &out.channel(0)[(from * SR as f64) as usize..(to * SR as f64) as usize];
        c.windows(2).filter(|w| (w[0] < 0.0) != (w[1] < 0.0)).count() as f64
    }

    /// Frequency of a tone, from its rises through zero over a second.
    fn frequency(out: &AudioBuffer, from: usize) -> usize {
        out.channel(0)[from..from + SR as usize].windows(2).filter(|w| w[0] < 0.0 && w[1] >= 0.0).count()
    }

    #[test]
    fn a_clip_moves_by_semitones_at_any_speed_without_changing_length() {
        let (mut p, tone, _) = project();
        let id = p.new_id();
        p.audio_tracks[0].add(AudioEvent::new(id, tone, Time::ZERO, s(1.4)));
        let rt = Runtime::for_project(&p);
        for (semitones, rate, pitch, expected) in [
            (12.0f32, 1.0, Pitch::Kept, 2000.0),
            (12.0, 1.0, Pitch::Tape, 2000.0),
            (-5.0, 1.0, Pitch::Kept, 749.2),
            (7.0, 0.5, Pitch::Kept, 1498.3),
            (7.0, 0.5, Pitch::Tape, 749.2),
            (-12.0, 2.0, Pitch::Tape, 1000.0),
            // More than two octaves: two octaves.
            (99.0, 1.0, Pitch::Kept, 4000.0),
        ] {
            let e = &mut p.audio_tracks[0].events[0];
            (e.semitones, e.playback_rate, e.pitch) = (semitones, rate, pitch);
            let out = render_audio(&p, &rt, Time::ZERO, s(1.6));
            let f = frequency(&out, 9600);
            assert!((f as f64 - expected).abs() <= 2.0, "{semitones} at x{rate}, {pitch:?}: {f} Hz instead of {expected}");
            assert!(peak(&out, 0, 1.3, 1.39) > 0.4 && peak(&out, 0, 1.401, 1.6) == 0.0, "its length stays");
        }
        // A change while it plays is heard at once, from that point, without a gap.
        let mut r = AudioRenderer::new();
        let mut block = AudioBuffer::new(2, 24_000);
        (p.audio_tracks[0].events[0].semitones, p.audio_tracks[0].events[0].playback_rate) = (0.0, 1.0);
        for (i, semitones) in [0.0f32, 12.0].into_iter().enumerate() {
            p.audio_tracks[0].events[0].semitones = semitones;
            r.render(&p, &rt, i as i64 * 24_000, &mut block);
            let rises = block.channel(0).windows(2).filter(|w| w[0] < 0.0 && w[1] >= 0.0).count();
            assert!(rises.abs_diff(if i == 0 { 500 } else { 1000 }) <= 2, "{semitones}: {rises}");
        }
        // Back to nothing: not in the file, and the sound untouched.
        p.audio_tracks[0].events[0].semitones = 0.0;
        assert!(!serde_json::to_string(&p.audio_tracks[0].events[0]).unwrap().contains("semitones"));
    }

    #[test]
    fn a_speed_ramp_is_heard_and_keeps_the_pitch() {
        let (mut p, tone, _) = project();
        let id = p.new_id();
        // Full speed, then a stop from 1 s to 1.5 s, then backward.
        let keys = [rveg_core::Keyframe::at(0.0, 1.0, Curve::Linear), rveg_core::Keyframe::at(1.0, 0.0, Curve::Hold), rveg_core::Keyframe::at(1.5, -0.5, Curve::Hold)];
        p.audio_tracks[0].add(AudioEvent::new(id, tone, Time::ZERO, s(2.4)).with_velocity(rveg_core::Envelope::from_keys(keys)));
        let rt = Runtime::for_project(&p);
        let out = render_audio(&p, &rt, Time::ZERO, s(2.5));
        // 1 kHz all along, silent at the stop.
        assert!((crossings(&out, 0.1, 0.8) - 1400.0).abs() < 20.0, "{}", crossings(&out, 0.1, 0.8));
        assert!((crossings(&out, 1.6, 2.3) - 1400.0).abs() < 20.0, "{}", crossings(&out, 1.6, 2.3));
        assert!(peak(&out, 0, 0.1, 0.8) > 0.45 && peak(&out, 0, 1.05, 1.45) == 0.0 && peak(&out, 0, 1.6, 2.3) > 0.45);
        // Like a tape: half the speed, half the pitch.
        p.audio_tracks[0].events[0].pitch = Pitch::Tape;
        let tape = render_audio(&p, &rt, Time::ZERO, s(2.5));
        assert!((crossings(&tape, 1.6, 2.3) - 700.0).abs() < 10.0, "{}", crossings(&tape, 1.6, 2.3));
        // Shuttle backward: each block stands on its own, at the same place as when played whole.
        p.audio_tracks[0].events[0].pitch = Pitch::Kept;
        let mut r = AudioRenderer::new();
        r.scrub(true);
        let mut block = AudioBuffer::new(2, BLOCK);
        r.render(&p, &rt, s(1.8).to_samples(SR), &mut block);
        let at = s(1.8).to_samples(SR) as usize;
        assert!(block.channel(0).iter().zip(&tape.channel(0)[at..]).all(|(a, b)| (a - b).abs() < 1e-4));
    }

    #[test]
    fn solo_mute_and_levels() {
        let (mut p, tone, _) = project();
        p.add_audio_track("A2");
        let (a, b) = (p.new_id(), p.new_id());
        p.audio_tracks[0].add(AudioEvent::new(a, tone, Time::ZERO, s(1.0)));
        p.audio_tracks[1].add(AudioEvent::new(b, tone, Time::ZERO, s(1.0)).with_gain(-6.0206));
        let rt = Runtime::for_project(&p);
        let level = |p: &Project| peak(&render_audio(p, &rt, Time::ZERO, s(0.5)), 0, 0.1, 0.5);
        assert!((level(&p) - 0.75).abs() < 5e-3, "both tracks");
        // Solo on the second: only it is heard.
        p.audio_tracks[1].solo = true;
        assert!((level(&p) - 0.25).abs() < 5e-3);
        // Two tracks soloed: both.
        p.audio_tracks[0].solo = true;
        assert!((level(&p) - 0.75).abs() < 5e-3);
        // Mute wins over solo.
        p.audio_tracks[0].muted = true;
        assert!((level(&p) - 0.25).abs() < 5e-3);

        // VU meters: peak of each track (after volume) and of the master.
        let mut r = AudioRenderer::new();
        let mut block = AudioBuffer::new(p.settings.channels, BLOCK);
        r.render(&p, &rt, (0.2 * SR as f64) as i64, &mut block);
        let l = r.take_levels();
        assert_eq!(l.track(p.audio_tracks[0].id), [0.0; 2], "muted track");
        assert!((l.track(p.audio_tracks[1].id)[0] - 0.25).abs() < 5e-3);
        assert!((l.master[0] - 0.25).abs() < 5e-3 && (l.master[1] - 0.25).abs() < 5e-3);
        assert_eq!(r.take_levels().master, [0.0; 2], "reset after reading");
    }

    /// What two speakers play of it.
    fn on_two(sound: &AudioBuffer) -> AudioBuffer {
        let mut two = AudioBuffer::new(2, sound.frames());
        around::lay(sound, &mut two);
        two
    }

    fn apart(a: &AudioBuffer, b: &AudioBuffer) -> f32 {
        assert_eq!((a.channels(), a.frames()), (b.channels(), b.frames()));
        (0..a.channels()).flat_map(|c| a.channel(c).iter().zip(b.channel(c))).fold(0.0, |m, (a, b)| m.max((a - b).abs()))
    }

    /// A sound for a home cinema: each speaker says its own number, and the last one nothing after a second.
    fn film(p: &mut Project) -> (Id, impl Fn(&mut Runtime) + use<>) {
        let id = p.add_media("film", MediaSource::File { path: "film.wav".into() });
        let n = 3 * SR as usize;
        let data = AudioBuffer::from_channels((0..AROUND).map(|c| (0..n).map(|i| if c == 5 && i >= SR as usize { 0.0 } else { 0.1 * (c + 1) as f32 }).collect()).collect());
        let clip = std::sync::Arc::new(rveg_audio::source::Clip { sample_rate: SR, data });
        (id, move |rt: &mut Runtime| rt.set_sounds(id, vec![rveg_media::Sound::alone(clip.clone())]))
    }

    #[test]
    fn a_project_laid_on_six_speakers_is_the_same_on_two() {
        let (mut p, bus) = through_a_bus();
        p.audio_tracks[0].pan = rveg_core::Envelope::ramp(s(0.0), -1.0, s(1.0), 0.7, Curve::Linear);
        p.audio_tracks[1].volume_db = rveg_core::Envelope::ramp(s(0.0), -20.0, s(1.0), 3.0, Curve::Smooth);
        p.audio_tracks[2].fx = vec![PluginRef::new("rveg.delay", values([("time", 0.05.into())])), PluginRef::new("rveg.reverb", Default::default())];
        let far = crate::buses::make(&mut p, &[], "Far");
        p.audio_tracks[0].sends.push(Sent { before: true, ..Sent::new(far, -3.0) });
        p.audio_tracks[2].sends.push(Sent::new(far, -9.0));
        let b = p.bus_mut(bus).unwrap();
        (b.fx, b.pan) = (vec![PluginRef::new("rveg.stereo", values([("width", 1.6.into())]))], 0.4.into());
        p.master_fx = vec![PluginRef::new("rveg.compressor", values([("threshold", (-20.0).into())])), PluginRef::new("rveg.limiter", Default::default())];
        let whole = |p: &Project| render_audio(p, &Runtime::for_project(p), Time::ZERO, s(1.5));
        let two = whole(&p);
        p.settings.channels = AROUND;
        let six = whole(&p);
        assert_eq!(six.channels(), AROUND);
        assert!((2..6).all(|c| peak(&six, c, 0.0, 1.5) == 0.0), "all of it is in front");
        assert!(peak(&two, 0, 0.1, 1.4) > 0.05 && apart(&two, &on_two(&six)) < 1e-5, "{}", apart(&two, &on_two(&six)));
        // From the speaker in the middle, what is in the middle is heard the same too.
        let (mut middle, tone, _) = project();
        let id = middle.new_id();
        middle.audio_tracks[0].add(AudioEvent::new(id, tone, Time::ZERO, s(2.0)));
        let two = whole(&middle);
        middle.settings.channels = AROUND;
        middle.audio_tracks[0].around.center = 1.0;
        let six = whole(&middle);
        assert!(peak(&six, 0, 0.0, 1.0) == 0.0 && (peak(&six, around::CENTER, 0.1, 1.0) - 0.5 * 2f32.sqrt()).abs() < 5e-3);
        assert!(apart(&two, &on_two(&six)) < 1e-5);
    }

    #[test]
    fn a_sound_made_for_six_speakers_comes_out_of_the_six() {
        let mut p = Project::new(ProjectSettings { width: 32, height: 18, channels: AROUND, ..Default::default() });
        let (film, open) = film(&mut p);
        let id = p.new_id();
        p.add_audio_track("A1").add(AudioEvent::new(id, film, Time::ZERO, s(3.0)));
        let mut rt = Runtime::for_project(&p);
        open(&mut rt);
        let at = |p: &Project, rt: &Runtime| {
            let out = render_audio(p, rt, Time::ZERO, s(0.5));
            (0..out.channels()).map(|c| (out.channel(c)[9000] * 1000.0).round() / 1000.0).collect::<Vec<_>>()
        };
        assert_eq!(at(&p, &rt), [0.1, 0.2, 0.3, 0.4, 0.5, 0.6]);
        // Its volume is that of all; its effects hear them all; a bus takes them all.
        p.audio_tracks[0].volume_db = (-6.0206).into();
        let track = p.audio_tracks[0].id;
        let bus = crate::buses::make(&mut p, &[track], "Films");
        assert_eq!(at(&p, &rt), [0.05, 0.1, 0.15, 0.2, 0.25, 0.3]);
        p.audio_tracks[0].fx = vec![PluginRef::new("rveg.gain", values([("gain", 6.0206.into())]))];
        assert_eq!(at(&p, &rt), [0.1, 0.2, 0.3, 0.4, 0.5, 0.6]);
        // On the left, then behind, by its bus: the lowest sounds stay.
        p.bus_mut(bus).unwrap().pan = (-1.0).into();
        let left = at(&p, &rt);
        assert!([1, 2, 5].iter().all(|c| left[*c] == 0.0) && left[3] == 0.4 && left[0] > 0.3, "{left:?}");
        let b = p.bus_mut(bus).unwrap();
        (b.pan, b.around.depth) = (0.0.into(), 1.0.into());
        let behind = at(&p, &rt);
        assert!([0, 1, 2].iter().all(|c| behind[*c] == 0.0) && behind[3] == 0.4 && behind[4] > 0.6, "{behind:?}");
        // On two speakers, what they play of it: the voices are there.
        p.settings.channels = 2;
        p.buses[0].around = Around::default();
        assert_eq!(at(&p, &rt), [0.666, 0.836]);
    }

    #[test]
    fn a_track_goes_around_who_listens_and_its_lowest_sounds_to_their_speaker() {
        let (mut p, tone, _) = project();
        p.settings.channels = AROUND;
        let low = p.add_media("low", MediaSource::AudioGenerator { generator: PluginRef::new("rveg.gen.tone", values([("freq", 40.0.into()), ("level", (-6.0206).into()), ("length", 3.0.into())])) });
        let (a, b) = (p.new_id(), p.new_id());
        p.audio_tracks[0].add(AudioEvent::new(a, tone, Time::ZERO, s(2.0)));
        p.audio_tracks[0].around.depth = rveg_core::Envelope::ramp(s(0.5), 0.0, s(1.5), 1.0, Curve::Linear);
        p.add_audio_track("A2").add(AudioEvent::new(b, low, Time::ZERO, s(2.0)));
        p.audio_tracks[1].muted = true;
        let rt = Runtime::for_project(&p);
        let out = render_audio(&p, &rt, Time::ZERO, s(2.0));
        let level = |c: usize, t: f64| peak(&out, c, t, t + 0.01);
        assert!((level(0, 0.3) - 0.5).abs() < 5e-3 && level(4, 0.3) == 0.0, "in front");
        assert!((level(0, 1.0) - 0.5 * 0.5f32.sqrt()).abs() < 0.01 && (level(4, 1.0) - level(0, 1.0)).abs() < 0.01, "on its way");
        assert!(level(0, 1.6) == 0.0 && (level(5, 1.6) - 0.5).abs() < 5e-3, "behind");
        // It goes there without a step.
        let step = out.channel(4).windows(2).map(|w| (w[1] - w[0]).abs()).fold(0.0, f32::max);
        assert!(step < 0.5 * std::f32::consts::TAU * 1000.0 / SR as f32 * 1.05, "{step}");

        // The low one: nothing for its speaker until it is asked; then its share, by its volume and to its level.
        (p.audio_tracks[0].muted, p.audio_tracks[1].muted) = (true, false);
        let lows = |p: &Project| {
            let out = render_audio(p, &rt, Time::ZERO, s(2.0));
            [0, around::LOW].map(|c| peak(&out, c, 1.0, 1.9))
        };
        assert_eq!(lows(&p)[1], 0.0);
        p.audio_tracks[1].around.low = true;
        let [front, under] = lows(&p);
        assert!((front - 0.5).abs() < 5e-3 && (under - 0.5).abs() < 0.02, "{front} {under}");
        (p.audio_tracks[1].around.low_db, p.audio_tracks[1].volume_db) = (-6.0206, (-6.0206).into());
        assert!((lows(&p)[1] - 0.125).abs() < 0.01);
        // What is sent of it, at two places at once: the lowest sounds go on without a break.
        let far = crate::buses::make(&mut p, &[], "Far");
        p.bus_mut(far).unwrap().fx = vec![PluginRef::new("rveg.limiter", Default::default())];
        p.audio_tracks[1].sends.push(Sent::new(far, 0.0));
        p.audio_tracks[1].around.low_db = 0.0;
        p.audio_tracks[1].around.low = true;
        let [front, under] = lows(&p);
        assert!((front - 0.5).abs() < 0.01 && (under - 0.5).abs() < 0.02, "{front} {under}");
        // Taken before its volume, it has no place yet.
        (p.audio_tracks[1].sends[0].before, p.audio_tracks[1].volume_db, p.audio_tracks[1].around.depth) = (true, (-100.0).into(), 1.0.into());
        let [front, under] = lows(&p);
        assert!((front - 0.5).abs() < 0.01 && under < 1e-3, "{front} {under}");
    }

    #[test]
    fn the_peaks_of_each_speaker_are_told_and_those_of_each_side() {
        let (mut p, tone, track) = project();
        let id = p.new_id();
        p.audio_tracks[0].add(AudioEvent::new(id, tone, Time::ZERO, s(2.0)));
        let levels = |p: &Project| {
            let (mut r, mut block) = (AudioRenderer::new(), AudioBuffer::new(p.settings.channels, BLOCK));
            r.render(p, &Runtime::for_project(p), 4 * BLOCK as i64, &mut block);
            r.take_levels()
        };
        assert_eq!(levels(&p).around, None);
        p.settings.channels = AROUND;
        (p.audio_tracks[0].pan, p.audio_tracks[0].around.depth) = (1.0.into(), 1.0.into());
        let l = levels(&p);
        let all = l.around.unwrap();
        assert!(all[..5].iter().all(|v| *v == 0.0) && all[5] > 0.6 && l.master == [0.0, all[5]]);
        assert!(l.tracks.iter().any(|(id, v)| *id == track && v[0] == 0.0 && (v[1] - all[5]).abs() < 1e-6));
        // They are not forgotten when nothing new was mixed since.
        let mut kept = l.clone();
        kept.merge(&Levels::default());
        assert_eq!(kept.around, l.around);
    }

    /// The tone on three tracks, at −6 dB each, the first two on a bus.
    fn through_a_bus() -> (Project, Id) {
        let (mut p, tone, first) = project();
        let second = p.add_audio_track("A2").id;
        p.add_audio_track("A3");
        for t in 0..3 {
            let id = p.new_id();
            p.audio_tracks[t].add(AudioEvent::new(id, tone, Time::ZERO, s(2.0)).with_gain(-6.0206));
        }
        let bus = crate::buses::make(&mut p, &[first, second], "Both");
        (p, bus)
    }

    #[test]
    fn a_bus_sets_its_tracks_together_and_no_other() {
        let (mut p, bus) = through_a_bus();
        let rt = Runtime::for_project(&p);
        let whole = |p: &Project| render_audio(p, &rt, Time::ZERO, s(1.0));
        // A bus that does nothing: not a sample of difference with no bus at all.
        let through = whole(&p);
        let mut without = p.clone();
        crate::buses::remove(&mut without, bus);
        let bare = whole(&without);
        assert!((0..2).all(|ch| through.channel(ch).iter().zip(bare.channel(ch)).all(|(a, b)| (a - b).abs() < 1e-6)));
        assert!((peak(&through, 0, 0.1, 0.9) - 0.75).abs() < 5e-3);

        // Its volume is theirs: half of two quarters, and the third untouched.
        p.bus_mut(bus).unwrap().volume_db = (-6.0206).into();
        assert!((peak(&whole(&p), 0, 0.1, 0.9) - 0.5).abs() < 5e-3);
        // All on the left, at the same loudness; the third stays in the middle.
        p.bus_mut(bus).unwrap().pan = (-1.0).into();
        let left = whole(&p);
        assert!((peak(&left, 0, 0.1, 0.9) - (0.25 * 2f32.sqrt() + 0.25)).abs() < 5e-3 && (peak(&left, 1, 0.1, 0.9) - 0.25).abs() < 5e-3);
        // Muted, soloed.
        p.bus_mut(bus).unwrap().muted = true;
        assert!((peak(&whole(&p), 0, 0.1, 0.9) - 0.25).abs() < 5e-3);
        (p.bus_mut(bus).unwrap().muted, p.bus_mut(bus).unwrap().solo) = (false, true);
        assert_eq!(peak(&whole(&p), 1, 0.1, 0.9), 0.0);

        // The levels: each track before the bus, the bus after its volume.
        p.bus_mut(bus).unwrap().pan = 0.0.into();
        p.bus_mut(bus).unwrap().solo = false;
        let (mut r, mut block) = (AudioRenderer::new(), AudioBuffer::new(2, BLOCK));
        r.render(&p, &rt, s(0.5).to_samples(SR), &mut block);
        let l = r.take_levels();
        for (id, level) in [(p.audio_tracks[0].id, 0.25), (p.audio_tracks[2].id, 0.25), (bus, 0.25)] {
            assert!((l.track(id)[0] - level).abs() < 5e-3, "{id:?}: {:?}", l.track(id));
        }
        assert!((l.master[0] - 0.5).abs() < 5e-3);
        // Muted while it plays: the levels fall, those of its tracks too.
        p.bus_mut(bus).unwrap().muted = true;
        r.render(&p, &rt, s(0.6).to_samples(SR), &mut block);
        let l = r.take_levels();
        assert_eq!((l.track(bus), l.track(p.audio_tracks[0].id)), ([0.0; 2], [0.0; 2]));
    }

    #[test]
    fn a_bus_goes_through_another_and_gets_a_part_of_what_goes_elsewhere() {
        let (mut p, bus) = through_a_bus();
        let rt = Runtime::for_project(&p);
        let level = |p: &Project| peak(&render_audio(p, &rt, Time::ZERO, s(1.0)), 0, 0.1, 0.9);
        let half = -6.0206f32;
        // Two quarters on a bus, by half; the third quarter with them in the next one, by half again.
        let third = p.audio_tracks[2].id;
        let all = crate::buses::make(&mut p, &[bus, third], "All");
        p.bus_mut(bus).unwrap().volume_db = half.into();
        p.bus_mut(all).unwrap().volume_db = half.into();
        assert!((level(&p) - 0.25).abs() < 5e-3, "{}", level(&p));

        // A part of the first one goes to another bus besides: with its volume, or without.
        let (mut p, bus) = through_a_bus();
        (p.audio_tracks[1].muted, p.audio_tracks[2].muted) = (true, true);
        let first = p.audio_tracks[0].id;
        let room = crate::buses::make(&mut p, &[], "Room");
        assert_eq!(crate::buses::send(&mut p, &[first], room), 1);
        p.sends_mut(first).unwrap()[0].level_db = half.into();
        assert!((level(&p) - 0.375).abs() < 5e-3);
        p.audio_tracks[0].volume_db = half.into();
        assert!((level(&p) - 0.1875).abs() < 5e-3);
        p.sends_mut(first).unwrap()[0].before = true;
        assert!((level(&p) - 0.25).abs() < 5e-3);
        // The volume of its bus is not that of what is sent of it before; the pan of the track is not either.
        p.bus_mut(bus).unwrap().volume_db = (-120.0).into();
        p.audio_tracks[0].pan = (-1.0).into();
        let out = render_audio(&p, &rt, Time::ZERO, s(1.0));
        assert!((0..2).all(|ch| (peak(&out, ch, 0.1, 0.9) - 0.125).abs() < 5e-3));
        p.sends_mut(first).unwrap()[0].off = true;
        assert!(level(&p) < 1e-4);

        // The levels: that of a bus which only gets parts, and nothing of the track itself when that bus is soloed.
        p.sends_mut(first).unwrap()[0].off = false;
        p.bus_mut(room).unwrap().solo = true;
        let (mut r, mut block) = (AudioRenderer::new(), AudioBuffer::new(2, BLOCK));
        r.render(&p, &rt, s(0.5).to_samples(SR), &mut block);
        let l = r.take_levels();
        assert!((l.track(room)[0] - 0.125).abs() < 5e-3 && (l.master[0] - 0.125).abs() < 5e-3 && l.track(first) == [0.0; 2]);
    }

    #[test]
    fn what_goes_to_several_places_is_in_time_in_each() {
        // Straight to the end, and through buses whose effects answer late, one after the other or not.
        let fx: Vec<PluginRef> = late().into_iter().map(|(_, r)| r).collect();
        let (mut p, bus) = through_a_bus();
        let ids: Vec<Id> = p.audio_tracks.iter().map(|t| t.id).collect();
        let rt = Runtime::for_project(&p);
        let (room, last) = (crate::buses::make(&mut p, &[], "Room"), crate::buses::make(&mut p, &[], "Last"));
        crate::buses::route(&mut p, &[room], Some(last));
        assert_eq!(crate::buses::send(&mut p, &ids, room) + crate::buses::send(&mut p, &[bus, ids[2]], last), 5);
        let bare = render_audio(&p, &rt, Time::ZERO, s(2.0));
        p.audio_tracks[0].fx = vec![fx[1].clone()];
        p.bus_mut(bus).unwrap().fx = vec![fx[0].clone()];
        p.bus_mut(room).unwrap().fx = vec![fx[2].clone(), fx[0].clone()];
        p.bus_mut(last).unwrap().fx = vec![fx[1].clone()];
        let apart = |out: &AudioBuffer, from: usize| (0..out.frames()).filter(|i| from + i > 200).map(|i| (out.channel(0)[i] - bare.channel(0)[from + i]).abs()).fold(0.0, f32::max);
        let whole = render_audio(&p, &rt, Time::ZERO, s(1.0));
        assert!(apart(&whole, 0) < 1e-3, "{}", apart(&whole, 0));
        // While it plays: effects that come and go, a jump, a track that is muted for a while.
        let (mut r, mut block) = (AudioRenderer::new(), AudioBuffer::new(2, BLOCK));
        for k in 0..150usize {
            p.bus_mut(room).unwrap().fx[0].enabled = k % 20 < 10;
            p.audio_tracks[0].fx[0].enabled = k % 50 < 25;
            if k % 40 == 39 {
                p.bus_mut(last).unwrap().fx.reverse();
                p.bus_mut(last).unwrap().fx.push(fx[k % 3].clone());
            }
            let mute = (60..70).contains(&k);
            p.audio_tracks[1].muted = mute;
            let at = if k < 100 { k } else { k - 60 };
            if k == 100 {
                r.reset();
            }
            r.render(&p, &rt, (at * BLOCK) as i64, &mut block);
            if !mute && !(70..75).contains(&k) {
                assert!(apart(&block, at * BLOCK) < 1e-3, "block {k}: {}", apart(&block, at * BLOCK));
            }
        }
        // The send of one is off while the others go on: what it goes to besides stays in its place.
        for k in 90..150usize {
            let off = k % 20 < 10;
            p.sends_mut(ids[2]).unwrap().iter_mut().for_each(|s| s.off = off);
            r.render(&p, &rt, (k * BLOCK) as i64, &mut block);
            let level = peak(&block, 0, 0.0, 0.01);
            assert!(level > 0.5 && level < 1.6, "block {k}: {level}");
        }
        // Backward, each block on its own, without what has to listen beforehand.
        r.scrub(true);
        for k in (20..40usize).rev() {
            r.render(&p, &rt, (k * BLOCK) as i64, &mut block);
            assert!(block.peak() > 0.3 && block.peak() < 1.6, "block {k}: {}", block.peak());
        }
    }

    #[test]
    fn the_effects_of_a_track_work_once_wherever_it_goes() {
        // A reverb remembers: twice the same sound is twice as loud, not another one.
        let (mut p, tone, _) = project();
        let id = p.new_id();
        p.audio_tracks[0].add(AudioEvent::new(id, tone, Time::ZERO, s(0.4)));
        p.audio_tracks[0].fx = vec![PluginRef::new("rveg.reverb", Default::default())];
        let rt = Runtime::for_project(&p);
        let once = render_audio(&p, &rt, Time::ZERO, s(1.5));
        let first = p.audio_tracks[0].id;
        let room = crate::buses::make(&mut p, &[], "Room");
        crate::buses::send(&mut p, &[first], room);
        p.sends_mut(first).unwrap()[0].level_db = 0.0.into();
        let twice = render_audio(&p, &rt, Time::ZERO, s(1.5));
        assert!(peak(&once, 0, 0.5, 1.4) > 1e-3);
        assert!(once.channel(0).iter().zip(twice.channel(0)).all(|(a, b)| (2.0 * a - b).abs() < 1e-5));
        // Kept no longer than needed, over a long time.
        let (mut r, mut block) = (AudioRenderer::new(), AudioBuffer::new(2, BLOCK));
        for k in 0..1200 {
            r.render(&p, &rt, (k * BLOCK) as i64, &mut block);
        }
        assert!(r.nodes[0].kept.channels[0].len() <= 2 * KEPT + 2 * BLOCK, "{}", r.nodes[0].kept.channels[0].len());
        assert!(r.nodes[1].kept.channels.is_empty());
    }

    #[test]
    fn a_volume_that_moves_on_a_bus_follows_the_time_of_the_project() {
        let (mut p, bus) = through_a_bus();
        p.audio_tracks[2].muted = true;
        let down = [rveg_core::Keyframe::at(0.5, 0.0f32, Curve::Linear), rveg_core::Keyframe::at(1.0, -20.0, Curve::Linear)];
        p.bus_mut(bus).unwrap().volume_db = Envelope::from_keys(down);
        let out = render_audio(&p, &Runtime::for_project(&p), Time::ZERO, s(2.0));
        for (t, db) in [(0.3, 0.0f32), (0.75, -10.0), (1.5, -20.0)] {
            assert!((level_at(&out, t) - 0.5 * db_to_gain(db)).abs() < 0.01, "{t}: {}", level_at(&out, t));
        }
    }

    #[test]
    fn the_effects_of_a_bus_hear_all_its_tracks_and_stay_in_time() {
        // One effect hears the two together: the limiter holds what neither reaches alone.
        let (mut p, bus) = through_a_bus();
        p.audio_tracks[2].muted = true;
        p.bus_mut(bus).unwrap().fx.push(PluginRef::new("rveg.limiter", values([("ceiling", (-12.0).into())])));
        let rt = Runtime::for_project(&p);
        let held = peak(&render_audio(&p, &rt, Time::ZERO, s(1.0)), 0, 0.3, 0.9);
        assert!((held - 0.251).abs() < 0.01, "{held}");
        // Those that answer late, on the bus, on a track before it and on the master bus after it: all in place.
        let (mut p, bus) = through_a_bus();
        let bare = render_audio(&p, &rt, Time::ZERO, s(1.0));
        let fx: Vec<PluginRef> = late().into_iter().map(|(_, r)| r).collect();
        p.bus_mut(bus).unwrap().fx = fx.clone();
        p.audio_tracks[0].fx = vec![fx[1].clone()];
        p.master_fx = vec![fx[0].clone()];
        let whole = render_audio(&p, &rt, Time::ZERO, s(1.0));
        let apart = |out: &AudioBuffer, from: usize| (0..out.frames()).filter(|i| from + i > 200).map(|i| (out.channel(0)[i] - bare.channel(0)[from + i]).abs()).fold(0.0, f32::max);
        assert!(apart(&whole, 0) < 1e-3, "{}", apart(&whole, 0));
        // A track that changes bus while it plays, a jump: still in place.
        let (mut r, mut block) = (AudioRenderer::new(), AudioBuffer::new(2, BLOCK));
        for k in 0..60usize {
            p.audio_tracks[1].bus = (k % 20 < 10).then_some(bus);
            p.audio_tracks[2].bus = (k % 30 < 10).then_some(bus);
            if k == 40 {
                r.reset();
            }
            r.render(&p, &rt, (k * BLOCK) as i64, &mut block);
            assert!(apart(&block, k * BLOCK) < 1e-3, "block {k}: {}", apart(&block, k * BLOCK));
        }
    }

        /// Two takes of the same sound, in phase, overlapping by one second (from 1 to 2 s).
    fn coherent_overlap(curve: Option<Curve>) -> (Project, Runtime) {
        let (mut p, tone, _) = project();
        let (a, b) = (p.new_id(), p.new_id());
        p.audio_tracks[0].add(AudioEvent::new(a, tone, Time::ZERO, s(2.0)));
        // Same phase: take offset by one second to stay consistent with the first.
        let mut ev = AudioEvent::new(b, tone, s(1.0), s(2.0));
        ev.take_offset = s(1.0);
        if let Some(c) = curve {
            ev.transition_curve = c;
        }
        p.audio_tracks[0].add(ev);
        let rt = Runtime::for_project(&p);
        (p, rt)
    }

        /// Level (peak of the −6 dB beep × gain) around `t`.
    fn level_at(out: &AudioBuffer, t: f64) -> f32 {
        peak(out, 0, t - 0.003, t + 0.003)
    }

        /// Default crossfade: Vegas Pro 2026's fast / slow pair. On the same in-phase sound,
        /// the sum of gains measured in Vegas rises to 1.5 in the middle; on two different
        /// sounds, the power stays within 0.5 dB of a single one's.
    #[test]
    fn default_crossfade_matches_vegas_2026() {
        let (p, rt) = coherent_overlap(None);
        assert_eq!(p.audio_tracks[0].events[1].transition_curve, Curve::Fast);
        let vegas = [1.0, 1.18, 1.32, 1.42, 1.48, 1.5, 1.48, 1.42, 1.32, 1.18, 1.0];
        let out = render_audio(&p, &rt, Time::ZERO, s(3.0));
        for (k, want) in vegas.iter().enumerate().skip(1).take(9) {
            let t = 1.0 + k as f64 / 10.0;
            assert!((level_at(&out, t) - 0.5 * want).abs() < 0.01, "at {t} s: {} instead of {}", level_at(&out, t), 0.5 * want);
        }
        // Each side alone: the entry follows the curve, the exit its reciprocal.
        let mut only_b = p.clone();
        only_b.audio_tracks[0].events[0].gain_db = -200.0;
        let mut only_a = p.clone();
        only_a.audio_tracks[0].events[1].gain_db = -200.0;
        let (ob, oa) = (render_audio(&only_b, &rt, Time::ZERO, s(3.0)), render_audio(&only_a, &rt, Time::ZERO, s(3.0)));
        for k in 1..10 {
            let x = k as f64 / 10.0;
            let (gi, go) = (level_at(&ob, 1.0 + x) / 0.5, level_at(&oa, 1.0 + x) / 0.5);
            assert!((gi - Curve::Fast.shape(x) as f32).abs() < 0.02 && (go - Curve::Fast.shape(1.0 - x) as f32).abs() < 0.02, "at {x}: in {gi}, out {go}");
            let power = gi * gi + go * go;
            assert!((0.98..1.15).contains(&power), "power {power} at {x}");
        }
    }

        /// Smooth (like linear): the level of the same sound spliced together stays constant.
    #[test]
    fn smooth_crossfade_keeps_the_level_of_one_sound() {
        let (p, rt) = coherent_overlap(Some(Curve::Smooth));
        let out = render_audio(&p, &rt, Time::ZERO, s(3.0));
        for k in 0..10 {
            let t = 1.0 + k as f64 * 0.1;
            assert!((peak(&out, 0, t, t + 0.05) - 0.5).abs() < 5e-3, "at {t} s");
        }
    }

        /// Pan: the side being left folds into the other, and a centered sound keeps its power.
    #[test]
    fn balance_moves_the_sound_without_getting_louder() {
        for k in 0..=20 {
            let pan = -1.0 + k as f32 / 10.0;
            let (l, r) = around::balance(0.5, 0.5, pan);
            assert!((l * l + r * r - 0.5).abs() < 1e-6, "centered sound, pan {pan}: {l} {r}");
        }
        assert_eq!(around::balance(0.3, -0.2, 0.0), (0.3, -0.2), "unity gain at the center");
        // Full left: the right alone ends up on the left, nothing comes out on the right.
        let (l, r) = around::balance(0.0, 0.5, -1.0);
        assert!((l - 0.5 / 2f32.sqrt()).abs() < 1e-6 && r == 0.0);
        // Vegas: half-left = (L + R/2, R/2); here the same split, compensated.
        let (l, r) = around::balance(0.5, 0.5, -0.5);
        assert!((l / r - 3.0).abs() < 1e-5);
    }

    #[test]
    fn pan_fades_and_live_parameter_changes() {
        let (mut p, tone, _) = project();
        let id = p.new_id();
        p.audio_tracks[0].pan = (-1.0).into();
        p.audio_tracks[0].add(AudioEvent::new(id, tone, Time::ZERO, s(2.0)).with_fades(Fade::new(s(1.0), Curve::Linear), Fade::NONE));
        let rt = Runtime::for_project(&p);
        let out = render_audio(&p, &rt, Time::ZERO, s(2.0));
        // Linear fade at mid-course (0.25), mono sound full left: +3 dB on the left.
        assert!((peak(&out, 0, 0.49, 0.51) - 0.25 * 2f32.sqrt()).abs() < 0.01, "linear fade halfway");
        assert_eq!(peak(&out, 1, 0.0, 2.0), 0.0, "pan hard left");

        // The same engine, block after block: a volume change is picked up immediately.
        let mut r = AudioRenderer::new();
        let mut block = AudioBuffer::new(2, BLOCK);
        r.render(&p, &rt, SR as i64 * 3 / 2, &mut block);
        let before = block.peak();
        p.audio_tracks[0].volume_db = (-96.0).into();
        r.render(&p, &rt, SR as i64 * 3 / 2, &mut block);
        assert!(before > 0.4 && block.peak() == 0.0);
    }

    #[test]
    fn track_fx_tail_rings_after_the_event() {
        let (mut p, tone, _) = project();
        let id = p.new_id();
        p.audio_tracks[0].fx.push(PluginRef::new("rveg.delay", values([("time", 100.0.into()), ("feedback", 0.0.into()), ("mix", 0.5.into())])));
        p.audio_tracks[0].add(AudioEvent::new(id, tone, Time::ZERO, s(0.05)));
        let rt = Runtime::for_project(&p);
        let out = render_audio(&p, &rt, Time::ZERO, s(0.3));
        // The echo arrives 100 ms later, when the event is already over.
        assert!(peak(&out, 0, 0.11, 0.14) > 0.2);
        assert!(peak(&out, 0, 0.16, 0.3) < 1e-6);
    }

    /// Effects that change nothing, but answer late.
    fn late() -> [(&'static str, PluginRef); 3] {
        [
            ("limiter", PluginRef::new("rveg.limiter", Default::default())),
            ("noise reduction", PluginRef::new("rveg.audio_denoise", values([("reduction", 0.0.into())]))),
            ("voice cleanup", PluginRef::new("rveg.voice_cleanup", values([("amount", 0.0.into())]))),
        ]
    }

    #[test]
    fn an_effect_that_answers_late_leaves_the_sound_in_its_place() {
        for rate in [SR, 44_100, 96_000] {
            let project = |fx: &[(usize, &PluginRef)]| {
                let mut p = Project::new(ProjectSettings { width: 32, height: 18, sample_rate: rate, ..Default::default() });
                let set = |hz: f32| values([("freq", hz.into()), ("level", (-16.0).into()), ("length", 3.0.into())]);
                let media = |p: &mut Project, hz| p.add_media("beep", MediaSource::AudioGenerator { generator: PluginRef::new("rveg.gen.tone", set(hz)) });
                let (a, b) = (media(&mut p, 311.3), media(&mut p, 527.9));
                p.add_audio_track("A1");
                p.add_audio_track("A2");
                let (first, second) = (p.new_id(), p.new_id());
                p.audio_tracks[0].add(AudioEvent { take_offset: s(0.4), ..AudioEvent::new(first, a, s(0.2), s(0.5)) });
                p.audio_tracks[1].add(AudioEvent::new(second, b, s(0.4), s(0.5)));
                for (on, r) in fx {
                    match on {
                        0 => p.audio_tracks[0].events[0].fx.push((*r).clone()),
                        1 => p.audio_tracks[0].fx.push((*r).clone()),
                        _ => p.master_fx.push((*r).clone()),
                    }
                }
                p
            };
            let whole = |p: &Project| render_audio(p, &Runtime::for_project(p), Time::ZERO, s(1.0));
            let bare = whole(&project(&[]));
            // The edges of the clips aside: their click has frequencies that the way to 48 kHz and back
            // does not keep.
            let edge = |i: usize| [0.2, 0.4, 0.7, 0.9].iter().any(|e| (i as f64 / f64::from(rate) - e).abs() < 0.003);
            let apart = |out: &AudioBuffer, from: usize| {
                let gap = |i: usize| (out.channel(0)[i] - bare.channel(0)[from + i]).abs();
                (0..out.frames()).filter(|i| !edge(from + i)).map(gap).fold(0.0, f32::max)
            };
            let fx = late();
            let mut chains: Vec<(String, Vec<(usize, &PluginRef)>)> = Vec::new();
            for (name, r) in &fx {
                chains.extend(["the clip", "the track", "all"].iter().enumerate().map(|(on, place)| (format!("{name} on {place}"), vec![(on, r)])));
            }
            chains.push(("everywhere".into(), (0..3).flat_map(|on| fx.iter().map(move |(_, r)| (on, r))).collect()));
            for (name, chain) in &chains {
                let p = project(chain);
                let worst = apart(&whole(&p), 0);
                assert!(worst < 1e-3, "{name}, {rate} Hz: {worst}");
                // After a jump, from the first block.
                let rt = Runtime::for_project(&p);
                let (mut r, mut block) = (AudioRenderer::new(), AudioBuffer::new(2, BLOCK));
                r.render(&p, &rt, 0, &mut block);
                for at in [s(0.5), s(0.3)] {
                    let at = at.to_samples(rate);
                    r.reset();
                    r.render(&p, &rt, at, &mut block);
                    let worst = apart(&block, at as usize);
                    assert!(worst < 1e-3, "{name}, {rate} Hz, after a jump: {worst}");
                }
            }
        }
    }

    #[test]
    fn a_late_effect_can_be_turned_off_or_muted_while_it_plays() {
        let (mut p, tone, _) = project();
        let id = p.new_id();
        p.audio_tracks[0].add(AudioEvent::new(id, tone, Time::ZERO, s(3.0)));
        let bare = render_audio(&p, &Runtime::for_project(&p), Time::ZERO, s(1.0));
        p.audio_tracks[0].fx.push(late()[2].1.clone());
        let rt = Runtime::for_project(&p);
        let (mut r, mut block) = (AudioRenderer::new(), AudioBuffer::new(2, BLOCK));
        for k in 0..80 {
            p.audio_tracks[0].fx[0].enabled = !(20..30).contains(&k);
            p.audio_tracks[0].muted = (50..60).contains(&k);
            r.render(&p, &rt, (k * BLOCK) as i64, &mut block);
            let expected = if p.audio_tracks[0].muted { &[0.0; BLOCK] } else { &bare.channel(0)[k * BLOCK..][..BLOCK] };
            let worst = block.channel(0).iter().zip(expected).map(|(a, b)| (a - b).abs()).fold(0.0, f32::max);
            assert!(worst < 1e-3, "block {k}: {worst}");
        }
        // Backward, block by block, it is not heard: it would have to listen again to what comes before.
        p.audio_tracks[0].fx[0].params.insert("amount".into(), 100.0.into());
        r.scrub(true);
        r.reset();
        r.render(&p, &rt, 40 * BLOCK as i64, &mut block);
        assert_eq!(block.channel(0), &bare.channel(0)[40 * BLOCK..][..BLOCK]);
    }
}
