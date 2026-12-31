//! How loud a timeline comes out: turned up or down as a whole to the level asked for by the web or the
//! television, its peaks held back rather than clipped ([`rveg_audio::loud`]).
//!
//! It is the very last thing the sound goes through, after the master volume. The gain it takes was found by
//! listening to the whole timeline ([`listen`]), and stands until the sound changes ([`print`]): the editor
//! then listens again in the background. An export listens to what it exports, and nothing else. Inside
//! another timeline, a timeline sounds as it was mixed: only the outer one is brought to its level.

use std::borrow::Cow;
use std::cell::Cell;
use std::collections::HashSet;
use std::collections::hash_map::DefaultHasher;
use std::hash::Hasher;
use std::io;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};

use rveg_audio::fx::unless;
use rveg_audio::loud::{Fitted, Heard, Leveler, MOST_GAIN, Meter};
use rveg_audio::AudioBuffer;
use rveg_core::Time;
use rveg_core::i18n::n_;
use serde::{Deserialize, Serialize};

use crate::duck;
use crate::model::{Around, AudioEvent, AudioTrack, Bus, Id, Project, Sent, Timeline};
use crate::render_audio::render_audio_to;
use crate::runtime::Runtime;

/// The loudness of a timeline.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Loudness {
    /// Off, its settings stay.
    pub on: bool,
    /// How loud it comes out (LUFS), and the most its true peaks reach (dBTP).
    pub target: f32,
    pub ceiling: f32,
    /// What brings it there, once listened to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub found: Option<Found>,
}

/// The gain that was found, and what for.
#[derive(Copy, Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Found {
    /// What the sound was then ([`print`]).
    pub print: u64,
    pub target: f32,
    pub ceiling: f32,
    pub gain_db: f32,
}

/// A level asked for somewhere.
pub struct Target {
    pub name: &'static str,
    pub target: f32,
    pub ceiling: f32,
}

pub const TARGETS: [Target; 4] = [
    // Spotify says so, YouTube is known to; TikTok and Instagram do not say.
    Target { name: n_("Web video, music"), target: -14.0, ceiling: -1.0 },
    Target { name: n_("Podcast"), target: -16.0, ceiling: -1.0 },
    // EBU R 128.
    Target { name: n_("Television, Europe"), target: -23.0, ceiling: -1.0 },
    // ATSC A/85.
    Target { name: n_("Television, United States"), target: -24.0, ceiling: -2.0 },
];

/// What can be asked for.
pub const LOUDNESS: (f32, f32) = (-36.0, -6.0);
pub const CEILING: (f32, f32) = (-9.0, 0.0);

impl Default for Loudness {
    fn default() -> Loudness {
        Loudness { on: true, target: TARGETS[0].target, ceiling: TARGETS[0].ceiling, found: None }
    }
}

impl Loudness {
    /// The gain it plays with and the ceiling of its peaks. `None`: it is off, or was never listened to.
    pub fn level(&self) -> Option<(f32, f32)> {
        let found = self.found.filter(|_| self.on)?;
        // Asked for something else since: close to it, until it is known.
        Some(((found.gain_db + self.target - found.target).min(MOST_GAIN), self.ceiling))
    }

    /// Whether the gain is the one for a sound of this print.
    pub fn is_for(&self, print: u64) -> bool {
        self.found.is_some_and(|f| (f.print, f.target, f.ceiling) == (print, self.target, self.ceiling))
    }

    /// The number of the target it is set to, among [`TARGETS`].
    pub fn known(&self) -> Option<usize> {
        TARGETS.iter().position(|t| (t.target, t.ceiling) == (self.target, self.ceiling))
    }

    /// Back within what can be asked for. Returns whether something was not.
    pub(crate) fn tidy(&mut self) -> bool {
        let before = self.clone();
        let within = |x: f32, (least, most): (f32, f32), usual: f32| if x.is_finite() { x.clamp(least, most) } else { usual };
        self.target = within(self.target, LOUDNESS, TARGETS[0].target);
        self.ceiling = within(self.ceiling, CEILING, TARGETS[0].ceiling);
        self.found = self.found.filter(|f| f.gain_db.is_finite() && f.target.is_finite() && f.gain_db <= MOST_GAIN);
        *self != before
    }
}

/// Listens to the timeline that is open, from `start` to `end`, as it was mixed. `go` is told how far it is,
/// and stops it. `None`: stopped.
pub fn listen(project: &Project, rt: &Runtime, start: Time, end: Time, go: &(dyn Fn(f32) -> bool + Sync)) -> Option<Heard> {
    // First the voices, if something goes down for them that were not all listened to.
    let voices_first = AtomicBool::new(false);
    let (spoken, voices) = duck::ready(project, rt, &|x| {
        voices_first.store(true, Relaxed);
        go(x * 0.5)
    })?;
    let from = if voices_first.into_inner() { 0.5 } else { 0.0 };
    let s = &project.settings;
    let mut meter = Meter::new(s.sample_rate, s.channels);
    let (all, done) = ((end - start).to_samples(s.sample_rate).max(1) as f32, Cell::new(0));
    let on = || go(from + (1.0 - from) * done.get() as f32 / all);
    unless(&|| !on(), || {
        render_audio_to(&as_mixed(&spoken), &voices, start, end, |block| {
            meter.push(block);
            done.set(done.get() + block.frames());
            if on() { Ok(()) } else { Err(()) }
        })
    })
    .ok()?;
    Some(meter.finish())
}

/// The project without the level its sound is brought to.
pub fn as_mixed(project: &Project) -> Cow<'_, Project> {
    if project.loudness.is_none() { Cow::Borrowed(project) } else { Cow::Owned(Project { loudness: None, ..project.clone() }) }
}

/// Brings `sound`, as it was mixed, to the level the project asks for. Returns what was done, if anything was.
pub fn bring(sound: &mut AudioBuffer, project: &Project) -> Option<Fitted> {
    let (l, rate) = (project.loudness.as_ref().filter(|l| l.on)?, project.settings.sample_rate);
    let mut meter = Meter::new(rate, sound.channels());
    meter.push(sound);
    let fitted = meter.finish().fit(l.target, l.ceiling)?;
    Leveler::whole(sound, rate, fitted.gain_db, l.ceiling);
    Some(fitted)
}

/// What the sound of the timeline that is open is made of: another print, another sound. What nobody hears,
/// like the names of the tracks, does not count.
pub fn print(p: &Project, rt: &Runtime) -> u64 {
    let mut out = Print(DefaultHasher::new());
    let s = &p.settings;
    out.say(&(s.sample_rate, s.channels, s.frame_rate, &p.master_fx, &p.master_volume_db));
    let mut media = out.line(&p.audio_tracks, &p.buses);
    let mut seen = HashSet::new();
    while let Some(id) = media.pop() {
        if !seen.insert(id) {
            continue;
        }
        let sounds: Vec<Option<Time>> = rt.sounds(id).iter().map(|s| s.audio.duration()).collect();
        out.say(&(id, p.media_item(id).map(|m| (&m.source, &m.apart, &m.talk)), sounds));
        if let Some(t) = p.timelines.iter().find(|t| t.media == id) {
            out.say(&(&t.master_fx, &t.master_volume_db));
            media.extend(out.line(&t.audio_tracks, &t.buses));
        }
    }
    // A number too large to be a time is taken for a damaged one when a project is opened.
    out.0.finish() >> 16
}

/// Whether what makes the sound is the same in both, said faster than by their [prints](print): a change of name
/// may count for one.
pub fn alike(a: &Project, b: &Project) -> bool {
    let (s, r) = (&a.settings, &b.settings);
    let lines = |t: &Timeline, u: &Timeline| (t.media, &t.master_fx, &t.master_volume_db, &t.buses, &t.audio_tracks) == (u.media, &u.master_fx, &u.master_volume_db, &u.buses, &u.audio_tracks);
    (s.sample_rate, s.channels, s.frame_rate) == (r.sample_rate, r.channels, r.frame_rate)
        && (&a.master_fx, &a.master_volume_db, &a.buses, &a.audio_tracks, &a.media) == (&b.master_fx, &b.master_volume_db, &b.buses, &b.audio_tracks, &b.media)
        && a.timelines.len() == b.timelines.len()
        && a.timelines.iter().zip(&b.timelines).all(|(t, u)| lines(t, u))
}

struct Print(DefaultHasher);

impl Print {
    fn say(&mut self, what: &impl Serialize) {
        // What cannot be written (a number that is none) stops there: so it does each time.
        let _ = serde_json::to_writer(self, what);
    }

    /// Where a bus goes, and what is sent elsewhere: nothing is said of what does not, so that what was heard before
    /// there was any of it still holds.
    fn sent(&mut self, bus: Option<Id>, sends: &[Sent]) {
        if bus.is_some() {
            self.say(&bus);
        }
        sends.iter().filter(|s| !s.off).for_each(|s| self.say(&(s.to, &s.level_db, s.before)));
    }

    fn around(&mut self, a: &Around) {
        self.say(&(&a.depth, a.center, a.lows()));
    }

    /// The tracks of a timeline and what they go through. Returns the media they play.
    fn line(&mut self, tracks: &[AudioTrack], buses: &[Bus]) -> Vec<Id> {
        for t in tracks {
            let AudioTrack { id, name: _, events, fx, volume_db, pan, around, muted, solo, show_volume: _, show_pan: _, folder: _, bus, sends, duck } = t;
            let events: Vec<&AudioEvent> = events.iter().filter(|e| !e.off).collect();
            self.say(&(id, events, fx, volume_db, pan, muted, solo, bus, duck));
            self.around(around);
            self.sent(None, sends);
        }
        for b in buses {
            let Bus { id, name: _, fx, volume_db, pan, around, muted, solo, show_volume: _, show_pan: _, bus, sends, duck } = b;
            self.say(&(id, fx, volume_db, pan, muted, solo, duck));
            self.around(around);
            self.sent(*bus, sends);
        }
        tracks.iter().flat_map(|t| t.on()).map(|e| e.media).collect()
    }
}

impl io::Write for Print {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0.write(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use rveg_core::PluginRef;
    use rveg_core::params::values;

    use super::*;
    use crate::model::{AudioEvent, MediaSource, ProjectSettings};
    use crate::render_audio::{AudioRenderer, BLOCK, render_audio};
    use crate::{edit, timelines};

    fn s(x: f64) -> Time {
        Time::from_seconds(x)
    }

    /// Ten seconds: a tone at −12 dB, then the same at −3 dB for a while.
    fn project() -> (Project, Runtime) {
        let mut p = Project::new(ProjectSettings { width: 32, height: 18, ..Default::default() });
        let tone = p.add_media("beep", MediaSource::AudioGenerator { generator: PluginRef::new("rveg.gen.tone", values([("level", 0.0.into()), ("length", 10.0.into())])) });
        p.add_audio_track("A1");
        for (start, length, gain) in [(0.0, 7.0, -12.0), (7.0, 3.0, -3.0)] {
            let id = p.new_id();
            p.audio_tracks[0].events.push(AudioEvent { gain_db: gain, ..AudioEvent::new(id, tone, s(start), s(length)) });
        }
        let mut rt = Runtime::new(std::sync::Arc::new(crate::Registry::builtin()));
        rt.sync(&p);
        (p, rt)
    }

    fn found(p: &mut Project, rt: &Runtime) -> Fitted {
        let heard = listen(p, rt, Time::ZERO, p.duration(), &|_| true).unwrap();
        let print = print(p, rt);
        let l = p.loudness.as_mut().unwrap();
        let f = heard.fit(l.target, l.ceiling).unwrap();
        l.found = Some(Found { print, target: l.target, ceiling: l.ceiling, gain_db: f.gain_db });
        f
    }

    fn heard(sound: &AudioBuffer) -> rveg_audio::loud::Reading {
        let mut m = Meter::new(48_000, sound.channels());
        m.push(sound);
        m.finish().reading()
    }

    #[test]
    fn a_timeline_comes_out_at_its_loudness_from_anywhere() {
        let (mut p, rt) = project();
        let plain = render_audio(&p, &rt, Time::ZERO, p.duration());
        p.loudness = Some(Loudness { target: -4.0, ..Loudness::default() });
        // Not listened to yet: as it was mixed.
        assert_eq!(render_audio(&p, &rt, Time::ZERO, p.duration()), plain);
        let f = found(&mut p, &rt);
        assert!(f.held_db > 0.5, "{f:?}");
        let out = render_audio(&p, &rt, Time::ZERO, p.duration());
        let r = heard(&out);
        assert!((r.loudness + 4.0).abs() < 0.1 && r.peak < -0.9, "{r:?}");
        // The same from the middle, once it has settled, and nothing late.
        let half = render_audio(&p, &rt, s(8.0), s(9.0));
        let apart = (24_000..48_000).map(|i| (half.channel(0)[i] - out.channel(0)[8 * 48_000 + i]).abs()).fold(0.0, f32::max);
        assert!(apart < 0.03, "{apart}");
        // Brought there all at once, it is the same.
        let mut whole = plain.clone();
        let again = bring(&mut whole, &p).unwrap();
        assert!((again.gain_db - f.gain_db).abs() < 0.01);
        assert!(whole.channel(0).iter().zip(out.channel(0)).all(|(a, b)| (a - b).abs() < 1e-3));
        // Off, its settings stay and it does nothing.
        p.loudness.as_mut().unwrap().on = false;
        assert_eq!(render_audio(&p, &rt, Time::ZERO, p.duration()), plain);
        assert_eq!(bring(&mut whole, &p), None);
    }

    #[test]
    fn turned_on_while_it_plays_the_sound_goes_on() {
        let (mut p, rt) = project();
        p.loudness = Some(Loudness { target: -30.0, on: false, ..Loudness::default() });
        found(&mut p, &rt);
        let (mut r, mut all) = (AudioRenderer::new(), Vec::new());
        for k in 0..40 {
            p.loudness.as_mut().unwrap().on = (10..30).contains(&k);
            let mut b = AudioBuffer::new(2, BLOCK);
            r.render(&p, &rt, k * BLOCK as i64, &mut b);
            let gain = if (10..30).contains(&k) { p.loudness.as_ref().unwrap().level().unwrap().0 } else { 0.0 };
            all.extend(b.channel(0).iter().map(|x| x / rveg_audio::db_to_gain(gain)));
        }
        let plain = render_audio(&p, &rt, Time::ZERO, Time::from_samples(40 * BLOCK as i64, 48_000));
        assert!(all.iter().zip(plain.channel(0)).all(|(a, b)| (a - b).abs() < 1e-5));
    }

    #[test]
    fn only_what_changes_the_sound_asks_to_listen_again() {
        let (mut p, rt) = project();
        let first = print(&p, &rt);
        p.audio_tracks[0].name = "Music".into();
        p.audio_tracks[0].show_volume = true;
        let named = p.clone();
        p.add_video_track("V1");
        p.add_marker(crate::model::Marker::new(s(1.0), "here"));
        p.loudness = Some(Loudness::default());
        assert_eq!(print(&p, &rt), first);
        assert!(alike(&named, &p));
        for change in [
            |p: &mut Project| p.master_volume_db = 1.0.into(),
            |p: &mut Project| p.audio_tracks[0].volume_db = 1.0.into(),
            |p: &mut Project| p.audio_tracks[0].events[1].gain_db = 1.0,
            |p: &mut Project| p.audio_tracks[0].events[1].start = s(6.0),
            |p: &mut Project| p.audio_tracks[0].muted = true,
            |p: &mut Project| p.master_fx.push(PluginRef::new("rveg.compressor", Default::default())),
        ] {
            let mut q = p.clone();
            change(&mut q);
            assert_ne!(print(&q, &rt), first);
            assert!(!alike(&p, &q));
        }
        let mut l = Loudness { found: Some(Found { print: first, target: -14.0, ceiling: -1.0, gain_db: 3.0 }), ..Loudness::default() };
        assert!(l.is_for(first) && !l.is_for(first + 1) && l.known() == Some(0));
        // Asked for something else, it follows at once.
        l.target = -16.0;
        assert_eq!((l.is_for(first), l.level(), l.known()), (false, Some((1.0, -1.0)), Some(1)));
        l.target = f32::NAN;
        l.ceiling = 40.0;
        assert!(l.tidy() && !l.tidy());
        assert_eq!((l.target, l.ceiling), (-14.0, 0.0));
    }

    #[test]
    fn each_timeline_has_its_own_and_inside_another_it_sounds_as_it_was_mixed() {
        let (mut p, mut rt) = project();
        let plain = render_audio(&p, &rt, Time::ZERO, p.duration());
        p.loudness = Some(Loudness { target: -30.0, ..Loudness::default() });
        found(&mut p, &rt);
        let inner_print = print(&p, &rt);
        let outer = timelines::add(&mut p, "Outer");
        let inner = p.open_timeline.unwrap();
        assert!(p.go_to(outer));
        assert_eq!(p.loudness, None);
        let empty = print(&p, &rt);
        let _ = rt.sync(&p);
        edit::place_media(&mut p, &rt, inner, Time::ZERO, 0, 0);
        assert_ne!(print(&p, &rt), empty);
        let out = render_audio(&p, &rt, Time::ZERO, s(10.0));
        assert!(out.channel(0).iter().zip(plain.channel(0)).all(|(a, b)| (a - b).abs() < 1e-4));
        // Another volume inside is another sound outside.
        let before = print(&p, &rt);
        p.timelines[0].make_mut().audio_tracks[0].volume_db = (-3.0).into();
        assert_ne!(print(&p, &rt), before);
        p.timelines[0].make_mut().audio_tracks[0].volume_db = 0.0.into();
        assert!(p.go_to(inner));
        assert!(p.loudness.as_ref().unwrap().is_for(inner_print));
        assert_eq!(print(&p, &rt), inner_print);
    }

    #[test]
    fn listening_stops_when_told() {
        let (p, rt) = project();
        let far = std::sync::Mutex::new(0.0);
        assert!(listen(&p, &rt, Time::ZERO, p.duration(), &|x| { *far.lock().unwrap() = x; x < 0.5 }).is_none());
        assert!((0.5..0.52).contains(&*far.lock().unwrap()));
        assert!(listen(&p, &rt, Time::ZERO, Time::ZERO, &|_| true).unwrap().is_empty());
    }
}
