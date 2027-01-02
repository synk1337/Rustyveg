//! From a project to the description of its edit: what [`build`](super::build) does, the other way
//! round. What these files cannot say is counted ([`Left`]).
//!
//! What moves in a clip follows shapes that other programs do not have, or draw otherwise: it is
//! told by points with straight lines between them, as few as it takes to stay on it.

use std::collections::{HashMap, HashSet};
use std::path::Path;

use rveg_audio::db_to_gain;
use rveg_core::{Curve, FrameRate, Param, ParamValue, Params, PluginRef, Time, VelocityMap, i18n, tr};
use rveg_video::color::Grade;
use rveg_video::generator::ADJUSTMENT_ID;
use rveg_video::{CropRect, Fit, Placing};

use super::build::{Facts, within};
use super::names;
use super::program::Skills;
use super::report::{Left, count};
use super::{Basis, Clip, Edit, Framing, Keys, Mark, Media, Pace, Passage, Sequence, Source, Stops, Title, Track, Unit};
use crate::model::{AudioEvent, AudioTrack, BlendMode, Bus, Fade, Id, Marker, MediaSource, Project, VideoEvent, VideoTrack};
use crate::subtitles::TITLE;
use crate::{Registry, buses, duck};

/// Pieces a clip is cut into at most when its media starts again and again.
const MOST_PIECES: usize = 2000;

#[derive(Clone, Debug, PartialEq)]
pub struct Described {
    pub edit: Edit,
    /// What is known of each of its files.
    pub facts: Vec<Option<Facts>>,
    pub left: Left,
    pub poor: Poor,
}

/// The clips of the open timeline of which something would be lost, by their identifiers in the project.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Poor {
    pub pictures: HashMap<Id, Need>,
    pub sounds: HashSet<Id>,
    /// The sound tracks that something changes as a whole.
    pub tracks: HashSet<Id>,
}

/// What a clip needs to be said whole.
#[derive(Copy, Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Need {
    /// Its media at its own speed, from its first picture: the rest can be said.
    Pace,
    /// To be drawn as it is seen.
    Look,
}

impl Poor {
    fn picture(&mut self, id: Id, need: Need) {
        let known = self.pictures.entry(id).or_insert(need);
        *known = need.max(*known);
    }
}

/// The edit of `p`, the open timeline first, for a format that says what `can` tells. `facts`: what its
/// files say; `of`: the recording each file of separated sounds comes from; `base`: the folder the paths of
/// the project start from.
pub fn describe(p: &Project, facts: &HashMap<Id, Facts>, of: &HashMap<Id, Id>, base: Option<&Path>, can: &Skills) -> Described {
    let list = can.list;
    let lowered = &p.each_timeline().map(|t| (t.media, duck::on_timeline(p, t.media))).collect();
    let mut d = Describer { p, lowered, known: facts, of, base, list, can, registry: Registry::builtin(), out: Described { edit: Edit::default(), facts: Vec::new(), left: Left::default(), poor: Poor::default() }, lost_inside: false, short: HashMap::new(), media_at: HashMap::new(), sequence_at: HashMap::new() };
    let name = p.open_timeline.and_then(|id| p.media_item(id)).map(|m| m.name.clone()).unwrap_or_default();
    d.sequence((p.open_timeline, None), name);
    let left = &mut d.out.left;
    left.loudness = p.loudness.as_ref().is_some_and(|l| l.on);
    left.around = p.settings.is_around();
    left.bare = !can.looks && !list;
    if list {
        // Said once for all.
        *left = Left { list, loudness: false, around: false, stretched: 0, pans: 0, loud: 0, ..std::mem::take(left) };
    }
    d.out
}

/// A timeline of the project, open or not.
#[derive(Copy, Clone)]
struct Line<'a> {
    size: (u32, u32),
    video: &'a [VideoTrack],
    audio: &'a [AudioTrack],
    buses: &'a [Bus],
    markers: &'a [Marker],
    volume: &'a Param,
    /// By how much its tracks and buses go down while someone speaks.
    lowered: &'a [(Id, Param)],
    fx: [&'a [PluginRef]; 2],
    grade: Option<&'a Grade>,
}

fn line<'a>(p: &'a Project, lowered: &'a HashMap<Option<Id>, Vec<(Id, Param)>>, media: Option<Id>) -> Option<Line<'a>> {
    let lowered = lowered.get(&media).map_or(&[][..], Vec::as_slice);
    if media == p.open_timeline {
        return Some(Line { size: (p.settings.width, p.settings.height), video: &p.video_tracks, audio: &p.audio_tracks, buses: &p.buses, markers: &p.markers, volume: &p.master_volume_db, lowered, fx: [&p.video_output_fx, &p.master_fx], grade: p.video_output_grade.as_ref() });
    }
    let t = p.timelines.iter().find(|t| Some(t.media) == media)?;
    Some(Line { size: (t.width, t.height), video: &t.video_tracks, audio: &t.audio_tracks, buses: &t.buses, markers: &t.markers, volume: &t.master_volume_db, lowered, fx: [&t.video_output_fx, &t.master_fx], grade: t.video_output_grade.as_ref() })
}

/// The volumes that the sound of a track goes through: its own, those of its buses, that of its timeline, and
/// what lowers it while someone speaks.
fn volumes<'a>(l: Line<'a>, track: &'a AudioTrack) -> Vec<&'a Param> {
    let path = || buses::path(l.buses, track.bus);
    let lowered = l.lowered.iter().filter(|(id, _)| *id == track.id || path().any(|b| b.id == *id)).map(|(_, v)| v);
    [&track.volume_db].into_iter().chain(path().map(|b| &b.volume_db)).chain([l.volume]).chain(lowered).collect()
}

/// How a clip goes through its media.
struct Run {
    take: f64,
    rate: f64,
    velocity: Option<VelocityMap>,
}

impl Run {
    fn of_picture(e: &VideoEvent) -> Run {
        Run { take: e.take_offset.seconds(), rate: e.playback_rate, velocity: e.velocity.clone().map(VelocityMap::new) }
    }

    fn of_sound(e: &AudioEvent) -> Run {
        Run { take: e.take_offset.seconds(), rate: e.playback_rate, velocity: e.velocity.clone().map(VelocityMap::new) }
    }

    /// The place in the media at `t`, in seconds, before it starts again.
    fn at(&self, t: Time) -> f64 {
        self.take + self.rate * self.velocity.as_ref().map_or(t.seconds(), |v| v.source_offset(t))
    }

    fn speed(&self, t: Time) -> f64 {
        self.rate * self.velocity.as_ref().map_or(1.0, |v| v.velocity_at(t))
    }

    /// Its speed when it is the same all along.
    fn steady(&self) -> Option<f64> {
        match &self.velocity {
            None => Some(self.rate),
            Some(v) if v.envelope().is_constant() || v.envelope().keys().iter().all(|k| k.value == v.envelope().keys()[0].value) => Some(self.speed(Time::ZERO)),
            Some(_) => None,
        }
    }

    fn pace(&self) -> Pace {
        match (self.steady(), &self.velocity) {
            // The other programs know plain curves only.
            (None, Some(v)) => Pace::Changing(rveg_core::in_plain_curves(v.envelope()).keys().iter().map(|k| (k.time, self.rate * k.value, k.curve)).collect()),
            (speed, _) => Pace::Steady(speed.unwrap_or(1.0)),
        }
    }

    /// The first and the last place it plays over `times`.
    fn span(&self, times: &[Time]) -> (f64, f64) {
        let ends = [times.first(), times.last()];
        let all: Box<dyn Iterator<Item = &Time>> = if self.steady().is_some() { Box::new(ends.into_iter().flatten()) } else { Box::new(times.iter()) };
        all.map(|t| self.at(*t)).fold((f64::MAX, f64::MIN), |(a, b), x| (a.min(x), b.max(x)))
    }
}

/// A part of a clip whose media goes on without starting again.
struct Piece {
    from: Time,
    to: Time,
    /// What to take off its place in the media, in seconds.
    back: f64,
    /// Past an end of its media: its last picture, or nothing to hear.
    held: Option<f64>,
}

/// What a clip shows.
struct Shown<'a> {
    source: Source,
    /// In pixels; `None`: not known.
    size: Option<(u32, u32)>,
    rate: Option<FrameRate>,
    /// `None`: it has no end.
    length: Option<f64>,
    still: bool,
    run: Run,
    /// The clip of the camera it shows, on a timeline of this size: it is what is given.
    camera: Option<(&'a VideoEvent, (u32, u32))>,
    /// How much of what is beneath it hides, for a color.
    alpha: f32,
}

struct Describer<'a> {
    p: &'a Project,
    lowered: &'a HashMap<Option<Id>, Vec<(Id, Param)>>,
    known: &'a HashMap<Id, Facts>,
    of: &'a HashMap<Id, Id>,
    base: Option<&'a Path>,
    list: bool,
    can: &'a Skills,
    registry: Registry,
    out: Described,
    /// Something is lost on a timeline that the clip being described shows.
    lost_inside: bool,
    /// The timelines of which something is lost, among their pictures, among their sounds.
    short: HashMap<(Option<Id>, Option<Id>), (bool, bool)>,
    media_at: HashMap<Id, usize>,
    /// By timeline, and by camera when it only shows that one.
    sequence_at: HashMap<(Option<Id>, Option<Id>), usize>,
}

impl<'a> Describer<'a> {
    fn sequence(&mut self, key: (Option<Id>, Option<Id>), name: String) -> Option<usize> {
        if let Some(at) = self.sequence_at.get(&key) {
            return Some(*at);
        }
        let l = line(self.p, self.lowered, key.0)?;
        let at = self.out.edit.sequences.len();
        let s = &self.p.settings;
        // Without a name, its number: the others show nothing of a marker that has neither.
        let markers = l.markers.iter().enumerate().map(|(i, m)| Mark { at: m.time, lasts: m.length, label: if m.label.is_empty() { (i + 1).to_string() } else { m.label.clone() }, color: m.color }).collect();
        self.out.edit.sequences.push(Sequence { name, size: Some(l.size), rate: Some(s.frame_rate), sample_rate: Some(s.sample_rate), inner: at > 0, markers, ..Sequence::default() });
        self.sequence_at.insert(key, at);
        // The clips of the timeline it is in come back afterwards.
        let outer = std::mem::take(&mut self.out.poor);
        // What changes the whole picture, or that of a track, changes each of its clips.
        let whole = self.loses(|d| {
            d.effects(l.fx[0], false);
            d.graded(l.grade);
        });
        let solo = l.video.iter().any(|t| t.solo);
        let mut video = Vec::new();
        for t in l.video.iter().filter(|t| key.1.is_none_or(|camera| t.id == camera)) {
            // A camera is seen whatever is muted.
            let hidden = key.1.is_none() && (!t.plays(solo) || l.video.iter().any(|o| o.id != t.id && o.matte.is_some_and(|m| m.track == t.id)));
            let own = self.loses(|d| {
                d.effects(&t.fx, false);
                d.graded(t.grade.as_ref());
                if t.matte.is_some() {
                    count(&mut d.out.left.effects, tr!("Track matte"));
                }
            });
            // Those that are off are apart: nothing meets them.
            let (mut here, mut aside) = ([Vec::new(), Vec::new()], [Vec::new(), Vec::new()]);
            for e in &t.events {
                if e.off {
                    let [clips, titles] = &mut aside;
                    self.unseen(|d| d.picture(e, t, l.size, clips, titles));
                    continue;
                }
                let [clips, titles] = &mut here;
                let from = clips.len();
                let mut lost = self.loses(|d| d.picture(e, t, l.size, clips, titles));
                let asked = clips[from..].iter().map(|c| self.asks(c, false)).max().flatten();
                let words = !self.can.texts && e.fx.iter().any(|r| r.enabled && r.plugin == TITLE);
                lost |= own || whole || words && !self.list;
                if !hidden && let Some(need) = lost.then_some(Need::Look).max(asked) {
                    self.out.poor.picture(e.id, need);
                }
            }
            let mut layers: Vec<Vec<Clip>> = here.into_iter().zip(aside).flat_map(|(on, off)| with_off(lay(on, s.frame_rate), off, s.frame_rate)).collect();
            layers.retain(|l| !l.is_empty());
            // The first one is over the others.
            video.extend(layers.into_iter().rev().map(|clips| Track { name: t.name.clone(), muted: hidden, clips, ..Track::default() }));
        }
        let mut audio = Vec::new();
        if key.1.is_none() {
            self.effects(l.fx[1], true);
            l.buses.iter().for_each(|b| self.effects(&b.fx, true));
            let heard = buses::heard(l.audio, l.buses);
            for t in l.audio {
                self.effects(&t.fx, true);
                let through = || buses::path(l.buses, t.bus);
                let aside = [&t.pan].into_iter().chain(through().map(|b| &b.pan)).any(|p| !p.is_constant() || p.value_at(Time::ZERO) != 0.0);
                let (mut clips, mut off) = (Vec::new(), Vec::new());
                for e in &t.events {
                    if e.off {
                        self.unseen(|d| d.sound(e, t, l, &mut off));
                        continue;
                    }
                    let from = clips.len();
                    let lost = self.loses(|d| d.sound(e, t, l, &mut clips));
                    if heard(t) && (lost || aside && !self.can.pans || clips[from..].iter().any(|c| self.asks(c, true).is_some())) {
                        self.out.poor.sounds.insert(e.id);
                    }
                }
                let changed = || [&t.fx].into_iter().chain(through().map(|b| &b.fx)).flatten().any(|r| r.enabled) || buses::is_sent(l.audio, l.buses, t);
                if heard(t) && t.on().next().is_some() && changed() {
                    self.out.poor.tracks.insert(t.id);
                }
                let pan = t.pan.value_at(Time::ZERO).clamp(-1.0, 1.0);
                self.out.left.pans += usize::from(aside && !clips.is_empty());
                let layers = with_off(lay(clips, s.frame_rate), off, s.frame_rate);
                audio.extend(layers.into_iter().filter(|l| !l.is_empty()).map(|clips| Track { name: t.name.clone(), muted: !heard(t), pan, clips, ..Track::default() }));
            }
        }
        let passages = video.iter().flat_map(|t| &t.clips).filter(|c| !c.off && !matches!(c.source, Source::Titles(_))).flat_map(|c| [(&c.fade_in, true), (&c.fade_out, true), (&c.into, false)]);
        let lost = self.loses(|d| {
            for look in passages.filter_map(|(p, edge)| p.as_ref()?.look.as_ref().filter(|look| !(d.can.passage)(look, edge))) {
                let name = d.name_of(&look.plugin);
                count(&mut d.out.left.transitions, &name);
            }
        });
        let own = std::mem::replace(&mut self.out.poor, outer);
        self.short.insert(key, (lost || whole || !own.pictures.is_empty(), !own.sounds.is_empty() || !own.tracks.is_empty() || l.fx[1].iter().any(|r| r.enabled)));
        if at == 0 {
            self.out.poor = own;
        }
        // Clips that go together: one on each track.
        let mut numbers: HashMap<(u64, usize), u64> = HashMap::new();
        for track in video.iter_mut().chain(&mut audio) {
            let mut seen: HashMap<u64, usize> = HashMap::new();
            for link in track.clips.iter_mut().filter_map(|c| c.link.as_mut()) {
                let nth = seen.entry(*link).or_default();
                let next = numbers.len() as u64 + 1;
                *link = *numbers.entry((*link, *nth)).or_insert(next);
                *nth += 1;
            }
        }
        let own = &mut self.out.edit.sequences[at];
        (own.video, own.audio) = (video, audio);
        Some(at)
    }

    fn name_of(&self, plugin: &str) -> String {
        self.registry.info(plugin).map_or_else(|| plugin.to_owned(), |i| crate::plugins::name_of(i).to_owned())
    }

    /// Whether something is lost while `f` describes.
    fn loses(&mut self, f: impl FnOnce(&mut Self)) -> bool {
        let (before, inside) = (self.out.left.lost(), std::mem::take(&mut self.lost_inside));
        f(self);
        let deeper = std::mem::replace(&mut self.lost_inside, inside);
        deeper || self.out.left.lost() != before
    }

    /// Does `what` for a clip that is off: what it loses does not count, but for its file.
    fn unseen(&mut self, what: impl FnOnce(&mut Self)) {
        let (left, inside) = (self.out.left.clone(), self.lost_inside);
        what(self);
        let missing = self.out.left.missing;
        (self.out.left, self.lost_inside) = (Left { missing, ..left }, inside);
    }

    /// What `c` would need: what these files can say depends on how it goes through its media.
    fn asks(&self, c: &Clip, sound: bool) -> Option<Need> {
        let can = self.can;
        if can.list {
            return None;
        }
        if let Source::File(i) = c.source
            && self.out.facts[i].is_none()
        {
            return None;
        }
        let plain = c.pace == Pace::Steady(1.0) && c.take == Time::ZERO;
        let paced = match &c.pace {
            Pace::Steady(0.0) => can.frozen,
            Pace::Steady(s) => (can.backward || *s > 0.0) && s.abs() > can.steady.0 * 0.999 && s.abs() < can.steady.1 * 1.001,
            Pace::Changing(keys) => can.ramps.is_some_and(|(least, most)| keys.iter().all(|k| k.1 > least - 1e-3 && k.1 < most + 1e-3)),
        };
        let f = &c.framing;
        let cut = c.crop.iter().any(|k| k.len() > 1);
        let fades = c.fade_in.is_some() || c.fade_out.is_some();
        // A picture that fades is said by points, where they are.
        let moves = f.scale.len() > 1 || f.place.len() > 1 || f.turn.len() > 1 || c.opacity.len() > 1 || c.gain.len() > 1 || fades && !sound;
        let seen = can.looks || c.opacity.is_empty() && c.gain.is_empty() && !fades && c.crop.iter().all(Vec::is_empty) && f.turn.is_empty() && self.fits(c);
        if !seen || cut && !can.crops_move || sound && !can.sounds && c.channels.is_some_and(|c| c.0 > 0) {
            return Some(Need::Look);
        }
        // Numbered pictures become a movie.
        let numbered = matches!(c.source, Source::File(i) if self.out.facts[i].as_ref().is_some_and(|f| f.numbered));
        (numbered || !paced || moves && !can.moves && !plain).then_some(Need::Pace)
    }

    /// Whether its picture is whole, in the middle, as large as it can be: what is shown when nothing is said.
    fn fits(&self, c: &Clip) -> bool {
        let Source::File(i) = c.source else { return c.framing.is_plain() };
        let (Some(size), Some(out)) = (self.out.edit.media[i].size, self.out.edit.sequences[0].size) else { return true };
        let whole = (f64::from(out.0) / f64::from(size.0.max(1))).min(f64::from(out.1) / f64::from(size.1.max(1)));
        let (x, y) = c.framing.scale.first().map_or((1.0, 1.0), |k| k.1);
        let far = c.framing.place.first().map_or(0.0, |k| (k.1.0 * whole * f64::from(size.0)).hypot(k.1.1 * whole * f64::from(size.1)));
        let near = |s: f64| (s / whole - 1.0).abs() < 0.003;
        near(x) && near(y) && far < 0.003 * f64::from(out.1)
    }

    /// Counts those that stay behind.
    fn effects(&mut self, chain: &[PluginRef], sound: bool) {
        for r in chain.iter().filter(|r| r.enabled && (sound || r.plugin != TITLE && !is_plain_crop(r))) {
            let name = self.name_of(&r.plugin);
            count(&mut self.out.left.effects, &name);
        }
    }

    fn graded(&mut self, grade: Option<&Grade>) {
        if grade.is_some_and(|g| !g.is_neutral()) {
            count(&mut self.out.left.effects, tr!("Color grading (Color panel)"));
        }
    }

    /// The place of the file `id` in the edit, with what is known of it.
    fn file(&mut self, id: Id) -> usize {
        if let Some(at) = self.media_at.get(&id) {
            return *at;
        }
        let facts = self.known.get(&id).cloned();
        let item = self.p.media_item(id);
        let path = match item.map(|m| &m.source) {
            Some(MediaSource::File { path }) if path.is_relative() => self.base.map_or(path.clone(), |b| b.join(path)),
            Some(MediaSource::File { path }) => path.clone(),
            _ => Default::default(),
        };
        self.out.left.missing += usize::from(facts.is_none());
        self.out.left.numbered += usize::from(facts.as_ref().is_some_and(|f| f.numbered));
        let f = facts.clone().unwrap_or_default();
        self.out.edit.media.push(Media { name: item.map(|m| m.name.clone()).unwrap_or_default(), path, size: f.size, rate: f.rate, length: f.length.filter(|_| !f.still), by_timecode: None });
        self.out.facts.push(facts);
        self.media_at.insert(id, self.out.facts.len() - 1);
        self.out.facts.len() - 1
    }

    /// The instants at which a clip of `length` is seen, in its time, and its end.
    fn times(&self, length: Time) -> Vec<Time> {
        let rate = self.p.settings.frame_rate;
        let n = rate.frame_at(length - Time(1)).max(0) + 1;
        (0..n).map(|k| rate.time_of_frame(k)).chain([length]).collect()
    }

    /// How near what moves is said, for one that is near enough: closer when curves are to be found from it, that its own
    /// small corners would hide.
    fn near(&self) -> f64 {
        if self.can.bends { 0.1 } else { 1.0 }
    }

    /// These instants and those of the keyframes between them: a corner is where it is.
    fn finer(times: &[Time], stops: &[Time]) -> Vec<Time> {
        let end = times[times.len() - 1];
        let mut all: Vec<Time> = times.iter().chain(stops.iter().filter(|t| (Time::ZERO..end).contains(t))).copied().collect();
        all.sort();
        all.dedup();
        all
    }

    /// What picture `e` shows; `None`: nothing that can be said.
    fn shown(&mut self, e: &VideoEvent, times: &[Time]) -> Option<Shown<'a>> {
        let item = self.p.media_item(e.media)?;
        let run = Run::of_picture(e);
        match &item.source {
            MediaSource::File { .. } => {
                let f = self.known.get(&e.media).cloned().unwrap_or_default();
                let length = f.length.filter(|l| !f.still && *l > Time::ZERO).map(Time::seconds);
                Some(Shown { source: Source::File(self.file(e.media)), size: f.size, rate: f.rate, length, still: f.still, run, camera: None, alpha: 1.0 })
            }
            MediaSource::Timeline => {
                let l = line(self.p, self.lowered, Some(e.media))?;
                if let Some(shot) = e.camera.and_then(|camera| self.shot(l, camera, run.span(times))) {
                    // The media of the camera itself, for whoever goes on with the edit.
                    let f = self.known.get(&shot.media).cloned().unwrap_or_default();
                    let inner = Run::of_picture(shot);
                    let run = Run { take: inner.at(Time::from_seconds(run.take) - shot.start), rate: run.rate * inner.speed(Time::ZERO), velocity: run.velocity };
                    self.clip_effects(shot);
                    return Some(Shown { source: Source::File(self.file(shot.media)), size: f.size, rate: f.rate, length: f.length.map(Time::seconds), still: f.still, run, camera: Some((shot, l.size)), alpha: 1.0 });
                }
                if !self.can.nested {
                    self.out.left.nested += 1;
                    return None;
                }
                let track = e.camera.and_then(|c| l.video.iter().find(|t| t.id == c));
                let name = track.map_or(item.name.clone(), |t| format!("{} · {}", item.name, t.name));
                let key = (Some(e.media), track.map(|t| t.id));
                let source = Source::Sequence(self.sequence(key, name)?);
                self.lost_inside |= self.short.get(&key).is_some_and(|s| s.0);
                let end = l.video.iter().flat_map(|t| &t.events).map(|e| e.end()).chain(l.audio.iter().flat_map(|t| &t.events).map(|e| e.end())).max()?;
                Some(Shown { source, size: Some(l.size), rate: Some(self.p.settings.frame_rate), length: Some(end.seconds()), still: false, run, camera: None, alpha: 1.0 })
            }
            MediaSource::VideoGenerator { generator, width, height } => {
                let info = self.registry.info(&generator.plugin)?;
                let color = (generator.plugin == "rveg.gen.solid").then(|| Params::new(info.params, &generator.params).color("color"));
                let Some([r, g, b, alpha]) = color.filter(|c| !self.list || c[3] == 0.0) else {
                    // Its effects are said already.
                    if generator.plugin != ADJUSTMENT_ID {
                        count(&mut self.out.left.generators, i18n::tr(info.name));
                    }
                    return (generator.plugin == ADJUSTMENT_ID).then_some(Shown { source: Source::Adjustment, size: Some((*width, *height)), rate: None, length: None, still: true, run, camera: None, alpha: 0.0 });
                };
                Some(Shown { source: Source::Color([r, g, b, 1.0]), size: Some((*width, *height)), rate: None, length: None, still: true, run, camera: None, alpha })
            }
            MediaSource::AudioGenerator { .. } => None,
        }
    }

    /// The clip that `camera` shows all along `span` of its timeline, if it is one of a file, at a
    /// speed that stays the same, without a fade.
    fn shot(&self, l: Line<'a>, camera: Id, span: (f64, f64)) -> Option<&'a VideoEvent> {
        let (from, to) = (Time::from_seconds(span.0), Time::from_seconds(span.1));
        let track = l.video.iter().find(|t| t.id == camera)?;
        let near = Time::from_millis(1);
        let mut there = track.on().filter(|e| e.start + near < to && e.end() > from + near);
        let e = there.next().filter(|_| there.next().is_none())?;
        let run = Run::of_picture(e);
        let file = matches!(self.p.media_item(e.media)?.source, MediaSource::File { .. });
        let whole = e.start <= from + near && e.end() + near >= to;
        let clear = e.start + e.fade_in.length <= from + near && e.end() - e.fade_out.length + near >= to;
        let plain = e.opacity.is_constant() && track.opacity.is_constant() && !e.fx.iter().any(|r| r.enabled && r.plugin == TITLE);
        let inside = match self.known.get(&e.media)?.length {
            Some(length) => run.at(from - e.start) > -0.05 && run.at(to - e.start) <= length.seconds() + 0.05,
            None => true,
        };
        (file && whole && clear && plain && inside && run.steady().is_some_and(|s| s > 0.0)).then_some(e)
    }

    /// Counts what stays behind of a clip.
    fn clip_effects(&mut self, e: &VideoEvent) {
        self.effects(&e.fx, false);
        self.graded(e.grade.as_ref());
        let left = &mut self.out.left.effects;
        if e.stabilize.is_some() {
            count(left, tr!("Stabilization"));
        }
        if let Some(pc) = &e.pan_crop {
            if !pc.bars.is_empty() {
                count(left, tr!("Blurred bars"));
            }
            if pc.motion_blur > 0.0 {
                count(left, tr!("Motion blur"));
            }
        }
    }

    /// The clips of picture `e`, and those of the texts over it.
    fn picture(&mut self, e: &VideoEvent, track: &VideoTrack, out: (u32, u32), clips: &mut Vec<Clip>, titles: &mut Vec<Clip>) {
        let times = self.times(e.length);
        self.clip_effects(e);
        if e.attach.as_ref().is_some_and(|a| a.lay.is_some()) {
            count(&mut self.out.left.effects, tr!("Laid on a surface"));
        }
        let Some(shown) = self.shown(e, &times) else { return };
        let name = self.p.media_item(e.media).map(|m| m.name.clone()).unwrap_or_default();
        let mut clip = Clip::new(&name, shown.source.clone(), e.start, e.length);
        clip.pace = if shown.still { Pace::Steady(1.0) } else { shown.run.pace() };
        clip.blend = if e.blend == BlendMode::SourceAlpha { track.blend } else { e.blend };
        if clip.blend != BlendMode::SourceAlpha && !(self.can.blend)(clip.blend) {
            *self.out.left.blends.entry(i18n::tr(clip.blend.label()).to_owned()).or_default() += 1;
            clip.blend = BlendMode::SourceAlpha;
        }
        clip.stops = stops_of(e, track);
        let (fine, shades) = (Self::finer(&times, &clip.stops.place), Self::finer(&times, &clip.stops.level));
        let near = self.near();
        let inner = shown.camera.map_or(1.0, |c| c.0.opacity.value_at(Time::ZERO));
        let seen = |t: Time| f64::from((e.opacity.value_at(t) * track.opacity.value_at(e.start + t) * inner).clamp(0.0, 1.0));
        let moves = !e.opacity.is_constant() || !track.opacity.is_constant();
        let opacity = |alpha: f32| -> Keys<f32> {
            let points = points(if moves { &shades } else { &shades[..1] }, |t| [seen(t) * f64::from(alpha)], |a, b| (a[0] - b[0]).abs() / (0.012 * near));
            if points.iter().all(|p| p.1[0] >= 1.0) { Vec::new() } else { points.into_iter().map(|(t, [v])| (t, v as f32, Curve::Linear)).collect() }
        };
        let passage = |fade: Fade, look: &Option<PluginRef>| (!fade.is_none()).then(|| Passage { length: fade.length.min(e.length), look: look.clone().filter(|r| r.enabled), curve: fade.curve });
        clip.fade_in = passage(e.fade_in, &e.fade_in_transition);
        clip.fade_out = passage(e.fade_out, &e.fade_out_transition);
        clip.into = Some(Passage { length: Time::ZERO, look: e.transition.clone().filter(|r| r.enabled), curve: e.transition_curve });
        // Where it is in the frame.
        let place = |t: Time| placed(e, &shown, t, out);
        let framed = |e: &VideoEvent| e.pan_crop.as_ref().is_some_and(|pc| !pc.is_still());
        let travels = framed(e) || shown.camera.is_some_and(|c| framed(c.0));
        let over = if travels { &fine[..] } else { &fine[..1] };
        self.texts(e, &clip, over, &times, &place, &opacity(1.0), out, titles);
        if shown.alpha <= 0.0 {
            return;
        }
        clip.opacity = opacity(shown.alpha);
        if let Some(size) = shown.size {
            // What the program draws is as large as its frame.
            let drawn = matches!(shown.source, Source::Color(_));
            let size = (f64::from(size.0), f64::from(size.1));
            let (upright, flip) = place(Time::ZERO).upright(size);
            if flip != (false, false) {
                clip.fx.push(names::flipped(flip));
            }
            if flip != (false, false) && !self.can.flips {
                let name = self.name_of("rveg.flip_picture");
                count(&mut self.out.left.effects, &name);
            }
            let far = 0.35 * f64::from(out.1) / 1080.0 * near;
            let half = 0.5 * size.0.hypot(size.1);
            let mut last = upright.turn();
            let spots: HashMap<Time, [f64; 5]> = over
                .iter()
                .map(|t| {
                    let m = place(*t).flipped(flip, size);
                    // A turn goes on past half a circle.
                    let turn = m.turn();
                    last = turn - 360.0 * ((turn - last) / 360.0).round();
                    let (x, y) = m.at(size.0 / 2.0, size.1 / 2.0);
                    (*t, [m.scale().0, m.scale().1, x - f64::from(out.0) / 2.0, y - f64::from(out.1) / 2.0, last])
                })
                .collect();
            let apart = |a: [f64; 5], b: [f64; 5]| {
                let grown = (a[0] - b[0]).abs().max((a[1] - b[1]).abs()) * half;
                (grown + (a[2] - b[2]).hypot(a[3] - b[3]) + (a[4] - b[4]).abs().to_radians() * half * a[0].max(b[0])) / far
            };
            let mut keys = points(over, |t| spots[&t], apart);
            if drawn {
                self.fills(&mut keys, &mut clip, size, out);
            }
            if keys.iter().any(|k| (k.1[0] - k.1[1]).abs() > 0.005 * k.1[0].max(k.1[1])) {
                self.out.left.stretched += usize::from(!self.can.stretches);
            }
            let given = if drawn { (f64::from(out.0), f64::from(out.1)) } else { size };
            clip.framing = framing(&keys, given);
        }
        // What its first effect cuts off its picture.
        if let Some(r) = e.fx.iter().find(|r| r.enabled).filter(|r| is_plain_crop(r) && clip.crop.iter().all(Vec::is_empty))
            && let Some(info) = self.registry.info(&r.plugin)
        {
            let v = Params::new(info.params, &r.params);
            clip.crop = ["left", "top", "right", "bottom"].map(|side| {
                let points = points(if v.is_animated(side) { &times } else { &times[..1] }, |t| [f64::from(v.float(side, t))], |a, b| (a[0] - b[0]).abs() / 0.05);
                if points.iter().all(|p| p.1[0] == 0.0) { Vec::new() } else { points.into_iter().map(|(t, [v])| (t, v as f32, Curve::Linear)).collect() }
            });
        }
        let group = e.group.map(|g| (g, e.media));
        self.cut(&clip, &shown, e.loop_media, &times, group, true, clips);
    }

    /// The same places for a color that fills the frame instead of its own size: what is past it is
    /// cut off.
    fn fills(&self, keys: &mut [(Time, [f64; 5])], clip: &mut Clip, size: (f64, f64), out: (u32, u32)) {
        let (kx, ky) = (size.0 / f64::from(out.0), size.1 / f64::from(out.1));
        let mut cut: [Keys<f32>; 2] = Default::default();
        for (t, k) in keys.iter_mut() {
            let (x, y) = (k[0] * kx, k[1] * ky);
            let s = x.max(y).max(1e-6);
            (k[0], k[1]) = (s, s);
            for (side, part) in [x / s, y / s].into_iter().enumerate() {
                cut[side].push((*t, (50.0 * (1.0 - part)) as f32, Curve::Linear));
            }
        }
        let [across, down] = cut.map(|k| if k.iter().all(|k| k.1 < 0.05) { Vec::new() } else { k });
        clip.crop = [across.clone(), down.clone(), across, down];
    }

    /// The texts of `e`, each a clip of its own.
    #[allow(clippy::too_many_arguments)]
    fn texts(&mut self, e: &VideoEvent, clip: &Clip, over: &[Time], times: &[Time], place: &dyn Fn(Time) -> Affine, opacity: &Keys<f32>, out: (u32, u32), titles: &mut Vec<Clip>) {
        let (w, h) = (f64::from(out.0), f64::from(out.1));
        for r in e.fx.iter().filter(|r| !self.list && r.enabled && r.plugin == TITLE) {
            let Some(info) = self.registry.info(TITLE) else { return };
            let v = Params::new(info.params, &r.params);
            if v.text("text").trim().is_empty() {
                continue;
            }
            let item = self.p.media_item(e.media).map(|m| &m.source);
            let own = match item {
                Some(MediaSource::File { .. }) => self.known.get(&e.media).and_then(|f| f.size),
                Some(MediaSource::Timeline) => line(self.p, self.lowered, Some(e.media)).map(|l| l.size),
                Some(MediaSource::VideoGenerator { width, height, generator }) if generator.plugin != ADJUSTMENT_ID => Some((*width, *height)),
                _ => Some(out),
            };
            let Some((sw, sh)) = own.map(|s| (f64::from(s.0), f64::from(s.1))) else { continue };
            // Its middle and the height of its letters, in parts of the frame, and its turn.
            let spot = |t: Time| {
                let m = place(t);
                let (x, y) = m.at(sw * (0.5 + f64::from(v.float("center_x", t)) / 100.0), sh * (0.5 + f64::from(v.float("center_y", t)) / 100.0));
                [f64::from(v.float("size", t)) / 100.0 * sh * m.scale().1 / h, m.scale().1, x / w - 0.5, y / h - 0.5, m.turn() + f64::from(v.float("angle", t))]
            };
            const PLACE: [&str; 4] = ["center_x", "center_y", "size", "angle"];
            let moving = over.len() > 1 || PLACE.iter().any(|n| v.is_animated(n));
            let own = PLACE.iter().filter_map(|n| if let Some(ParamValue::Float(env)) = r.params.get(*n) { Some(env.keys().iter().map(|k| k.time)) } else { None });
            let stops = Stops { place: clip.stops.place.iter().copied().chain(own.flatten()).collect(), level: clip.stops.level.clone() };
            let (fine, near) = (Self::finer(times, &stops.place), self.near());
            let points = points(if moving { &fine } else { &fine[..1] }, spot, |a, b| ((a[0] - b[0]).abs() + (a[2] - b[2]).hypot(a[3] - b[3])) * 2500.0 / near + (a[4] - b[4]).abs() * 5.0 / near);
            let first = points[0].1;
            let size = points.iter().map(|p| p.1[0]).fold(0.0, f64::max).max(1e-4);
            let simple = points.len() == 1 && first[4].abs() < 0.01;
            let mut c = Clip { source: Source::Titles(vec![Title {
                text: v.text("text").to_owned(),
                font: Some(v.text("font").to_owned()),
                size: size as f32,
                weight: 100 * (v.choice("weight") as u16 + 1),
                italic: v.toggle("italic"),
                tracking: v.float("tracking", Time::ZERO) / 100.0,
                leading: v.float("leading", Time::ZERO) / 100.0,
                align: v.choice("align"),
                color: { let [r, g, b, _] = v.color("color"); [r, g, b, 1.0] },
                place: if simple { ((100.0 * first[2]) as f32, (100.0 * first[3]) as f32) } else { (0.0, 0.0) },
                by_line: false,
            }]), pace: Pace::Steady(1.0), opacity: opacity.clone(), stops, ..clip.clone() };
            if !simple {
                let keys: Vec<(Time, [f64; 5])> = points.iter().map(|(t, p)| (*t, [p[0] / size, p[0] / size, p[2] * w, p[3] * h, p[4]])).collect();
                c.framing = framing(&keys, (w, h));
            } else {
                c.framing = Framing { unit: Unit::Sources, ..Framing::new(Basis::Native) };
            }
            c.name = v.text("text").split_whitespace().collect::<Vec<_>>().join(" ").chars().take(40).collect();
            self.out.left.titles += usize::from(dressed(&v, self.can.spaces));
            titles.push(c);
        }
    }

    /// The clips of sound `e`.
    fn sound(&mut self, e: &AudioEvent, track: &AudioTrack, l: Line<'a>, clips: &mut Vec<Clip>) {
        let Some(item) = self.p.media_item(e.media) else { return };
        let times = self.times(e.length);
        self.effects(&e.fx, true);
        if e.semitones != 0.0 {
            count(&mut self.out.left.effects, tr!("Pitch"));
        }
        let mut run = Run::of_sound(e);
        let mut stream = e.stream;
        // The sound it is, on a timeline of its own, and the volumes that one goes through.
        let mut under: Option<(&AudioEvent, Vec<&Param>)> = None;
        let (source, media) = match &item.source {
            MediaSource::File { .. } => (Source::File(self.file(e.media)), e.media),
            MediaSource::Timeline => {
                let Some(l) = line(self.p, self.lowered, Some(e.media)) else { return };
                match self.take(l, run.span(&times)) {
                    Some((inner, own)) => {
                        let through = Run::of_sound(inner);
                        run = Run { take: through.at(Time::from_seconds(run.take) - inner.start), rate: run.rate * through.speed(Time::ZERO), velocity: run.velocity };
                        (stream, under) = (inner.stream, Some((inner, volumes(l, own))));
                        (Source::File(self.file(inner.media)), inner.media)
                    }
                    None if !self.can.nested => {
                        self.out.left.nested += 1;
                        return;
                    }
                    None => {
                        let key = (Some(e.media), None);
                        let Some(at) = self.sequence(key, item.name.clone()) else { return };
                        self.lost_inside |= self.short.get(&key).is_some_and(|s| s.1);
                        (Source::Sequence(at), e.media)
                    }
                }
            }
            MediaSource::AudioGenerator { generator } | MediaSource::VideoGenerator { generator, .. } => {
                let name = self.name_of(&generator.plugin);
                count(&mut self.out.left.generators, &name);
                return;
            }
        };
        let facts = self.known.get(&media).cloned().unwrap_or_default();
        let mut clip = Clip::new(&item.name, source.clone(), e.start, e.length);
        clip.pace = run.pace();
        if matches!(source, Source::File(_)) {
            let n = facts.sounds.get(stream).copied().unwrap_or(2);
            let before = if facts.sounds.is_empty() { 2 * stream } else { facts.sounds.iter().take(stream).sum() };
            self.out.left.channels += usize::from(n > 2);
            clip.channels = Some((before, n.clamp(1, 2)));
        }
        let start = Time::from_seconds(Run::of_sound(e).take);
        let through = volumes(l, track);
        let gain = |own: f32, through: &[&Param], at: Time| std::iter::once(own).chain(through.iter().map(|v| v.value_at(at))).map(|db| f64::from(db_to_gain(db))).product::<f64>();
        let level = |t: Time| {
            let inner = under.as_ref().map_or(1.0, |(inner, through)| gain(inner.volume_at(start + t - inner.start), through, start + t));
            gain(e.volume_at(t), &through, e.start + t) * inner
        };
        let moves = e.volume.as_ref().is_some_and(|v| !v.is_constant()) || through.iter().any(|v| !v.is_constant());
        let turns = |v: &Param, from: Time| -> Vec<Time> { if v.is_constant() { Vec::new() } else { v.keys().iter().map(|k| k.time - from).collect() } };
        clip.stops.level = e.volume.iter().flat_map(|v| turns(v, Time::ZERO)).chain(through.iter().flat_map(|v| turns(v, e.start))).filter(|t| (Time::ZERO..e.length).contains(t)).collect();
        let (fine, near) = (Self::finer(&times, &clip.stops.level), self.near());
        let levels = points(if moves { &fine } else { &fine[..1] }, |t| [level(t)], |a, b| (a[0] - b[0]).abs() / ((0.03 * a[0].max(b[0]) + 0.003) * near));
        self.out.left.loud += usize::from(levels.iter().any(|k| k.1[0] > self.can.loudest * 1.001));
        if levels.iter().any(|k| (k.1[0] - 1.0).abs() > 1e-4) {
            clip.gain = levels.into_iter().map(|(t, [v])| (t, v.min(self.can.loudest) as f32, Curve::Linear)).collect();
        }
        let passage = |fade: Fade| (!fade.is_none()).then(|| Passage { length: fade.length.min(e.length), look: None, curve: fade.curve });
        (clip.fade_in, clip.fade_out) = (passage(e.fade_in), passage(e.fade_out));
        clip.into = Some(Passage { length: Time::ZERO, look: None, curve: e.transition_curve });
        let shown = Shown { source, size: None, rate: facts.rate, length: facts.length.map(Time::seconds).filter(|l| *l > 0.0), still: false, run, camera: None, alpha: 1.0 };
        let group = e.group.map(|g| (g, self.of.get(&e.media).copied().unwrap_or(e.media)));
        self.cut(&clip, &shown, false, &times, group, false, clips);
    }

    /// The only sound heard all along `span` of a timeline, when it is one of a file that nothing
    /// changes but its volume.
    fn take(&self, l: Line<'a>, span: (f64, f64)) -> Option<(&'a AudioEvent, &'a AudioTrack)> {
        let (from, to) = (Time::from_seconds(span.0), Time::from_seconds(span.1));
        let near = Time::from_millis(1);
        let heard = buses::heard(l.audio, l.buses);
        let mut there = l.audio.iter().filter(|t| heard(t)).flat_map(|t| t.on().map(move |e| (e, t))).filter(|(e, _)| e.start + near < to && e.end() > from + near);
        let (e, track) = there.next().filter(|_| there.next().is_none())?;
        let file = matches!(self.p.media_item(e.media)?.source, MediaSource::File { .. });
        let whole = e.start + e.fade_in.length <= from + near && e.end() - e.fade_out.length + near >= to;
        let path = || buses::path(l.buses, track.bus);
        let centered = |p: &Param| p.is_constant() && p.value_at(Time::ZERO) == 0.0;
        let plain = e.volume.is_none() && volumes(l, track).iter().all(|v| v.is_constant()) && centered(&track.pan) && path().all(|b| centered(&b.pan)) && !buses::is_sent(l.audio, l.buses, track);
        let bare = [&e.fx[..], &track.fx, l.fx[1]].into_iter().chain(path().map(|b| &b.fx[..])).all(|fx| !fx.iter().any(|r| r.enabled)) && e.semitones == 0.0;
        (file && whole && plain && bare && Run::of_sound(e).steady().is_some_and(|s| s > 0.0)).then_some((e, track))
    }

    /// Adds `clip`, cut where its media starts again, or ends before it.
    #[allow(clippy::too_many_arguments)]
    fn cut(&mut self, clip: &Clip, shown: &Shown, loops: bool, times: &[Time], group: Option<(Id, Id)>, picture: bool, out: &mut Vec<Clip>) {
        let pieces = self.pieces(shown, loops, times);
        let last = pieces.len() - 1;
        // A list only knows speeds that stay the same.
        let changing = self.list && matches!(clip.pace, Pace::Changing(_));
        self.out.left.speeds += usize::from(changing);
        for (i, piece) in pieces.iter().enumerate() {
            if piece.held.is_some() && !picture {
                continue;
            }
            let mut c = part(clip, piece.from, piece.to);
            let place = shown.run.at(piece.from) - piece.back;
            let backward = shown.run.speed(piece.from) < 0.0;
            c.take = match (piece.held, shown.rate) {
                (Some(at), _) => Time::from_seconds(at),
                (None, _) if shown.still => Time::ZERO,
                // The end of the picture it shows.
                (None, Some(rate)) if backward => rate.time_of_frame((place * rate.fps() + 1e-6).floor() as i64 + 1),
                _ => Time::from_seconds(place.max(0.0)),
            };
            if piece.held.is_some() {
                c.pace = Pace::Steady(0.0);
            } else if changing {
                c.pace = Pace::Steady((shown.run.at(piece.to) - shown.run.at(piece.from)) / (piece.to - piece.from).seconds().max(1e-6));
            }
            (c.fade_in, c.into) = if i == 0 { (c.fade_in, c.into) } else { (None, None) };
            c.fade_out = c.fade_out.filter(|_| i == last);
            c.link = group.map(|(g, media)| {
                use std::hash::{DefaultHasher, Hash, Hasher};
                let mut h = DefaultHasher::new();
                (g, media, i).hash(&mut h);
                h.finish()
            });
            out.push(c);
        }
    }

    fn pieces(&self, shown: &Shown, loops: bool, times: &[Time]) -> Vec<Piece> {
        let end = times[times.len() - 1];
        let whole = |held| vec![Piece { from: Time::ZERO, to: end, back: 0.0, held }];
        let Some(length) = shown.length.filter(|_| !shown.still) else { return whole(None) };
        let frame = self.p.settings.frame_rate.frame_duration().seconds();
        let (from, to) = shown.run.span(times);
        // A frame more or less than it lasts is only a rounding.
        if from >= -1.5 * frame && to <= length + 1.5 * frame {
            return whole(None);
        }
        let last = shown.rate.map_or(length, |r| (length - 1.0 / r.fps()).max(0.0));
        // How many times it started again, or on which side of it.
        let turn = |t: Time| {
            let at = shown.run.at(t);
            if loops { ((at + 1e-6) / length).floor() } else { f64::from(i8::from(at >= length - 1e-6) - i8::from(at < -1e-6)) }
        };
        let mut out: Vec<Piece> = Vec::new();
        let mut now = f64::NAN;
        for t in &times[..times.len() - 1] {
            let n = turn(*t);
            if n != now && out.len() < MOST_PIECES {
                if let Some(before) = out.last_mut() {
                    before.to = *t;
                }
                now = n;
                let held = (!loops && n != 0.0).then_some(if n > 0.0 { last } else { 0.0 });
                out.push(Piece { from: *t, to: end, back: if loops { n * length } else { 0.0 }, held });
            }
        }
        out
    }
}

/// `clip` from `from` to `to`, in its time.
fn part(clip: &Clip, from: Time, to: Time) -> Clip {
    if from == Time::ZERO && to == clip.length {
        return clip.clone();
    }
    let length = to - from;
    fn moved<T: Copy>(keys: &Keys<T>, by: Time) -> Keys<T> {
        keys.iter().map(|k| (k.0 - by, k.1, k.2)).collect()
    }
    let one = |a: f32, b: f32, x: f64| a + (b - a) * x as f32;
    let real = |a: f64, b: f64, x: f64| a + (b - a) * x;
    let two = |a: (f64, f64), b: (f64, f64), x: f64| (a.0 + (b.0 - a.0) * x, a.1 + (b.1 - a.1) * x);
    let mut c = Clip { start: clip.start + from, length, ..clip.clone() };
    if let Pace::Changing(keys) = &clip.pace {
        c.pace = Pace::of(within(&moved(keys, from), length, 1.0, real));
    }
    let within_it = |stops: &[Time]| stops.iter().map(|t| *t - from).filter(|t| (Time::ZERO..=length).contains(t)).collect();
    c.stops = Stops { place: within_it(&clip.stops.place), level: within_it(&clip.stops.level) };
    c.opacity = within(&moved(&clip.opacity, from), length, 1.0, one);
    c.gain = within(&moved(&clip.gain, from), length, 1.0, one);
    c.crop = [0, 1, 2, 3].map(|side| within(&moved(&clip.crop[side], from), length, 0.0, one));
    let f = &clip.framing;
    c.framing = Framing { scale: within(&moved(&f.scale, from), length, (1.0, 1.0), two), place: within(&moved(&f.place, from), length, (0.0, 0.0), two), turn: within(&moved(&f.turn, from), length, 0.0, real), ..f.clone() };
    c
}

/// The clips of a track on as few layers as they need, the lowest first: there, two of them may only
/// overlap for a transition, and none does for two.
fn lay(mut clips: Vec<Clip>, rate: FrameRate) -> Vec<Vec<Clip>> {
    clips.sort_by_key(|c| c.start);
    let near = rate.frame_duration().scale(0.5);
    let mut layers: Vec<Vec<Clip>> = Vec::new();
    'clips: for mut c in clips {
        let into = c.into.take();
        for n in 0.. {
            if layers.len() == n {
                layers.push(Vec::new());
            }
            let Some(last) = layers[n].last_mut() else {
                // Over what it came in on.
                if n > 0 && let Some(p) = &into {
                    let under = layers[0].iter().rev().find(|a| a.start <= c.start && a.end() > c.start).map(|a| a.end().min(c.end()) - c.start);
                    c.fade_in = under.map(|length| Passage { length, ..p.clone() }).or(c.fade_in);
                }
                layers[n].push(c);
                continue 'clips;
            };
            let shared = last.end() - c.start;
            // The part of the one before that no transition holds yet.
            let free = last.start + last.into.as_ref().map_or(Time::ZERO, |p| p.length);
            if shared <= near {
                last.length = last.length.min(c.start - last.start);
            } else if c.start > last.start && c.start + near >= free && c.end() > last.end() {
                (last.fade_out, c.fade_in) = (None, None);
                c.into = into.map(|p| Passage { length: shared, ..p }).or(Some(Passage { length: shared, look: None, curve: Curve::Linear }));
            } else {
                continue;
            }
            layers[n].push(c);
            continue 'clips;
        }
    }
    layers
}

/// These layers with the clips `off`, that are off: each on the first one where its place is free, or over
/// them all.
fn with_off(mut layers: Vec<Vec<Clip>>, off: Vec<Clip>, rate: FrameRate) -> Vec<Vec<Clip>> {
    let near = rate.frame_duration().scale(0.5);
    for c in off {
        let c = Clip { off: true, into: None, ..c };
        let free = |l: &Vec<Clip>| l.iter().all(|o| o.end() <= c.start + near || o.start + near >= c.end());
        let at = layers.iter().position(free).unwrap_or(layers.len());
        if at == layers.len() {
            layers.push(Vec::new());
        }
        let place = layers[at].partition_point(|o| o.start <= c.start);
        layers[at].insert(place, c);
    }
    layers
}

/// The instants of the keyframes of `e` that move its picture or say how much of it is seen, in its time.
fn stops_of(e: &VideoEvent, track: &VideoTrack) -> Stops {
    let framed = e.pan_crop.iter().filter(|pc| !pc.is_still()).flat_map(|pc| pc.frame.keys().iter().map(|k| k.time));
    let seen = |v: &Param, from: Time| -> Vec<Time> { if v.is_constant() { Vec::new() } else { v.keys().iter().map(|k| k.time - from).collect() } };
    let there = |t: &Time| (Time::ZERO..e.length).contains(t);
    Stops { place: framed.filter(there).collect(), level: seen(&e.opacity, Time::ZERO).into_iter().chain(seen(&track.opacity, e.start)).filter(there).collect() }
}

/// As few of the points of `f` at `times` as it takes for the straight lines between them to stay
/// near it: `apart` says how far two values are, 1 being too far.
pub(super) fn points<const N: usize>(times: &[Time], f: impl Fn(Time) -> [f64; N], apart: impl Fn([f64; N], [f64; N]) -> f64) -> Vec<(Time, [f64; N])> {
    let all: Vec<(Time, [f64; N])> = times.iter().map(|t| (*t, f(*t))).collect();
    let mut kept = vec![false; all.len()];
    kept[0] = true;
    if all.iter().any(|p| apart(p.1, all[0].1) > 0.5) {
        kept[all.len() - 1] = true;
        let mut todo = vec![(0, all.len() - 1)];
        while let Some((a, b)) = todo.pop() {
            let ((from, x), (to, y)) = (all[a], all[b]);
            let line = |t: Time| {
                let k = (t - from).0 as f64 / (to - from).0.max(1) as f64;
                std::array::from_fn(|i| x[i] + (y[i] - x[i]) * k)
            };
            let worst = (a + 1..b).map(|i| (i, apart(all[i].1, line(all[i].0)))).max_by(|p, q| p.1.total_cmp(&q.1));
            if let Some((i, _)) = worst.filter(|w| w.1 > 1.0) {
                kept[i] = true;
                todo.extend([(a, i), (i, b)]);
            }
        }
    }
    all.into_iter().zip(kept).filter(|(_, k)| *k).map(|(p, _)| p).collect()
}

/// The scale, the place and the turn of a picture of `size` whose middle goes through `keys` (scales,
/// place from the middle of the frame in its pixels, turn).
fn framing(keys: &[(Time, [f64; 5])], size: (f64, f64)) -> Framing {
    fn along<T: Copy + PartialEq>(keys: &[(Time, [f64; 5])], usual: T, of: impl Fn(&[f64; 5]) -> T) -> Keys<T> {
        let all: Keys<T> = keys.iter().map(|k| (k.0, of(&k.1), Curve::Linear)).collect();
        match all.iter().all(|k| k.1 == all[0].1) {
            true if all[0].1 == usual => Vec::new(),
            true => all[..1].to_vec(),
            false => all,
        }
    }
    let round = |x: f64, by: f64| (x * by).round() / by;
    Framing {
        unit: Unit::Sources,
        scale: along(keys, (1.0, 1.0), |k| (round(k[0], 1e6), round(k[1], 1e6))),
        place: along(keys, (0.0, 0.0), |k| (round(k[2] / size.0, 1e6), round(k[3] / size.1, 1e6))),
        turn: along(keys, 0.0, |k| round(k[4], 1e4)),
        ..Framing::new(Basis::Native)
    }
}

/// A crop with nothing more, which these files can say.
fn is_plain_crop(r: &PluginRef) -> bool {
    let none = |name: &str| matches!(r.params.get(name), Some(ParamValue::Float(v)) if v.is_constant() && v.value_at(Time::ZERO) == 0.0);
    r.plugin == "rveg.crop" && r.mask.is_empty() && none("radius") && none("feather")
}

/// Where each point of a picture goes in the frame.
#[derive(Copy, Clone, Debug, PartialEq)]
struct Affine {
    /// What a step across, then a step down in the picture becomes.
    x: (f64, f64),
    y: (f64, f64),
    zero: (f64, f64),
}

impl Affine {
    fn of(p: &Placing) -> Affine {
        let (zero, x, y) = (p.output(0.0, 0.0), p.output(1.0, 0.0), p.output(0.0, 1.0));
        Affine { x: (x.0 - zero.0, x.1 - zero.1), y: (y.0 - zero.0, y.1 - zero.1), zero }
    }

    fn at(&self, x: f64, y: f64) -> (f64, f64) {
        (self.zero.0 + x * self.x.0 + y * self.y.0, self.zero.1 + x * self.x.1 + y * self.y.1)
    }

    /// This one, then `next`.
    fn then(&self, next: &Affine) -> Affine {
        let way = |v: (f64, f64)| (v.0 * next.x.0 + v.1 * next.y.0, v.0 * next.x.1 + v.1 * next.y.1);
        Affine { x: way(self.x), y: way(self.y), zero: next.at(self.zero.0, self.zero.1) }
    }

    fn scale(&self) -> (f64, f64) {
        (self.x.0.hypot(self.x.1), self.y.0.hypot(self.y.1))
    }

    /// Degrees, clockwise.
    fn turn(&self) -> f64 {
        self.x.1.atan2(self.x.0).to_degrees()
    }

    /// The picture of `size` first mirrored around its middle.
    fn flipped(&self, (across, down): (bool, bool), size: (f64, f64)) -> Affine {
        let mut m = *self;
        if across {
            (m.zero, m.x) = ((m.zero.0 + size.0 * m.x.0, m.zero.1 + size.0 * m.x.1), (-m.x.0, -m.x.1));
        }
        if down {
            (m.zero, m.y) = ((m.zero.0 + size.1 * m.y.0, m.zero.1 + size.1 * m.y.1), (-m.y.0, -m.y.1));
        }
        m
    }

    /// The same without a mirror, and the one it had: the one that leaves it the least turned.
    fn upright(&self, size: (f64, f64)) -> (Affine, (bool, bool)) {
        let mirrored = self.x.0 * self.y.1 - self.x.1 * self.y.0 < 0.0;
        let ways: &[(bool, bool)] = if mirrored { &[(true, false), (false, true)] } else { &[(false, false), (true, true)] };
        let made = |flip: &(bool, bool)| (self.flipped(*flip, size), *flip);
        let turned = |m: &(Affine, (bool, bool))| m.0.turn().abs();
        ways.iter().map(made).min_by(|a, b| turned(a).total_cmp(&turned(b))).unwrap_or((*self, (false, false)))
    }
}

/// Where the picture of clip `e` is in a frame of size `out`, `t` after it starts.
fn placed(e: &VideoEvent, shown: &Shown, t: Time, out: (u32, u32)) -> Affine {
    let own = |e: &VideoEvent, t: Time, size: (u32, u32), out: (u32, u32)| {
        let (w, h) = (f64::from(out.0), f64::from(out.1));
        let (rect, fit) = match &e.pan_crop {
            Some(pc) => (pc.rect_at(t, size, out), pc.fit()),
            None => (CropRect::fit(size.0, size.1, w / h), Fit::KEEP),
        };
        Affine::of(&Placing::new(&rect, fit, w, h))
    };
    let size = shown.size.unwrap_or(out);
    match shown.camera {
        Some((shot, frame)) => {
            let there = Time::from_seconds(e.source_seconds(t)) - shot.start;
            own(shot, there, size, frame).then(&own(e, t, frame, out))
        }
        None => own(e, t, size, out),
    }
}

/// Whether a title has more than its words, their font, their size, their color and their place: what it has besides
/// stays here.
fn dressed(v: &Params, spaces: bool) -> bool {
    let some = |id: &str| v.is_animated(id) || v.float(id, Time::ZERO) > 0.0;
    ["outline", "glow", "shadow"].into_iter().any(some)
        || v.color("box")[3] > 0.0
        || v.color("color")[3] < 1.0
        || ["anim_in", "anim_out", "letters_loop", "highlight", "roll"].into_iter().any(|id| v.choice(id) != 0)
        || v.toggle("cursor")
        || v.is_animated("tracking")
        || v.is_animated("leading")
        || !spaces && (v.float("tracking", Time::ZERO) != 0.0 || (v.float("leading", Time::ZERO) - 100.0).abs() > 0.01)
}
