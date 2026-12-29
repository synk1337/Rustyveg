//! What a clip has, given to others: once a clip is copied, only what is chosen of it (its frame, its
//! effects, its colors, its speed, its volume…) goes on other clips, which keep the rest.
//!
//! [`Attributes`] holds all of it from the moment of the copy: the clip may be changed or deleted since,
//! or the project closed.
//!
//! **Which clips.** A clip is a picture with its own sounds (same media, same group). A picture brings
//! its sounds along, on both sides; a sound chosen by itself is only a sound. The sounds of a recording
//! with several (game, voice, music) go each on the same one of the other clip.
//!
//! **What does not go**: what belongs to the place of a clip (its cut with the one before, what it is
//! attached to), to its media (its stabilization, measured on its pictures), and the words of a title.

use std::collections::HashSet;

use rveg_core::{Envelope, Id, Lerp, PluginRef, Time};
use rveg_video::blend::BlendMode;

use crate::edit::{self, audio_event, audio_event_mut, video_event, video_event_mut};
use crate::model::*;
use crate::own_moves::Copied;
use crate::remusic::effects_last;
use crate::speed::{Place, SpeedCurve};
use crate::subtitles::{TITLE, is_title_clip};
use crate::Runtime;

/// One of the things a clip has.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub enum Part {
    /// Its Pan/Crop.
    Frame,
    /// The effects of its picture.
    Fx,
    /// Its grade.
    Colors,
    /// Its opacity and its blend mode.
    Opacity,
    /// How the words of a title are written.
    Text,
    /// Its speed curve, its rate, and how the pictures it lacks are made.
    Speed,
    /// How its picture comes and goes.
    Fades,
    Volume,
    /// The effects of its sound.
    SoundFx,
    Pitch,
    /// How its sound comes and goes.
    SoundFades,
}

impl Part {
    pub const ALL: [Part; 11] = [Part::Frame, Part::Fx, Part::Colors, Part::Opacity, Part::Text, Part::Speed, Part::Fades, Part::Volume, Part::SoundFx, Part::Pitch, Part::SoundFades];

    /// Its name in the files of the user.
    pub fn id(self) -> &'static str {
        match self {
            Part::Frame => "frame",
            Part::Fx => "fx",
            Part::Colors => "colors",
            Part::Opacity => "opacity",
            Part::Text => "text",
            Part::Speed => "speed",
            Part::Fades => "fades",
            Part::Volume => "volume",
            Part::SoundFx => "sound_fx",
            Part::Pitch => "pitch",
            Part::SoundFades => "sound_fades",
        }
    }

    pub fn of_id(id: &str) -> Option<Part> {
        Part::ALL.into_iter().find(|p| p.id() == id)
    }

    /// It is one of the sound; the speed is of both.
    pub fn is_sound(self) -> bool {
        matches!(self, Part::Volume | Part::SoundFx | Part::Pitch | Part::SoundFades)
    }

    /// Whether the picture `e` has something else there than a new clip. `title`: it is a title clip,
    /// whose words are not an effect.
    fn in_picture(self, e: &VideoEvent, title: bool) -> bool {
        match self {
            Part::Frame => e.pan_crop.is_some(),
            Part::Fx => e.fx.iter().any(|f| !title || f.plugin != TITLE),
            Part::Colors => e.grade.as_ref().is_some_and(|g| !g.is_neutral()),
            Part::Opacity => e.opacity != Envelope::constant(1.0) || e.blend != BlendMode::default(),
            Part::Text => e.fx.iter().any(|f| f.plugin == TITLE),
            Part::Speed => !e.at_own_speed() || e.resample != Resample::default(),
            Part::Fades => !e.fade_in.is_none() || !e.fade_out.is_none(),
            _ => false,
        }
    }

    fn in_sound(self, e: &AudioEvent) -> bool {
        match self {
            Part::Speed => !e.at_own_speed(),
            Part::Volume => e.gain_db != 0.0 || e.volume.is_some(),
            Part::SoundFx => !e.fx.is_empty(),
            Part::Pitch => e.semitones != 0.0 || (e.pitch == Pitch::Tape && !e.at_own_speed()),
            Part::SoundFades => !e.fade_in.is_none() || !e.fade_out.is_none(),
            _ => false,
        }
    }
}

/// How they are given.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub struct How {
    /// The effects go after those the clip has, instead of in their place.
    pub after: bool,
    /// What moves lasts as long as the clip, instead of as long as where it comes from.
    pub stretched: bool,
}

/// What was copied from a clip.
#[derive(Clone, Debug, PartialEq)]
pub struct Attributes {
    /// Its media, by name; the words of a title.
    pub name: String,
    pub picture: Option<VideoEvent>,
    /// The sound chosen if it is one, otherwise all of those of the picture.
    pub sounds: Vec<AudioEvent>,
    frame: Option<Copied>,
    /// It is a title clip.
    title: bool,
}

/// The clips among `ids`, a picture and its own sounds being one: the sounds left are chosen by themselves.
fn clips(p: &Project, ids: &[Id]) -> (Vec<Id>, Vec<Id>) {
    let pictures: Vec<Id> = ids.iter().copied().filter(|id| video_event(p, *id).is_some()).collect();
    let theirs: HashSet<Id> = pictures.iter().flat_map(|id| edit::linked_sounds(p, *id)).collect();
    let alone = ids.iter().copied().filter(|id| !theirs.contains(id) && audio_event(p, *id).is_some()).collect();
    (pictures, alone)
}

/// How many clips `ids` are.
pub fn count(p: &Project, ids: &[Id]) -> usize {
    let (pictures, alone) = clips(p, ids);
    pictures.len() + alone.len()
}

/// The one of the clips `ids` whose settings are taken: the first in time, the highest if several start
/// together, a picture rather than a sound.
pub fn first(p: &Project, ids: &[Id]) -> Option<Id> {
    let (pictures, alone) = clips(p, ids);
    // In the order of the tracks, which `min_by_key` keeps.
    let video = p.video_tracks.iter().flat_map(|t| &t.events).filter(|e| pictures.contains(&e.id)).map(|e| (e.start, e.id));
    let audio = p.audio_tracks.iter().flat_map(|t| &t.events).filter(|e| alone.contains(&e.id)).map(|e| (e.start, e.id));
    video.min_by_key(|e| e.0).or_else(|| audio.min_by_key(|e| e.0)).map(|e| e.1)
}

/// A curve of a clip of this length, without what is hidden past its edges, `k` times as long.
fn taken<T: Lerp>(curve: &Envelope<T>, length: Time, k: f64) -> Envelope<T> {
    let seen = curve.split_at(Time::ZERO).1.split_at(length).0;
    if k == 1.0 { seen } else { seen.stretched(k) }
}

fn fitting(fade: Fade, length: Time) -> Fade {
    Fade { length: fade.length.min(length), ..fade }
}

/// What stays in a title given the style of another: its words, where they are, and when each of them
/// is said.
const OF_THE_TITLE: [&str; 4] = ["text", "center_x", "center_y", "highlight_at"];

impl Attributes {
    /// Those of the clip `id`, picture or sound.
    pub fn of(p: &Project, rt: &Runtime, id: Id) -> Option<Attributes> {
        let named = |media: Id| p.media_item(media).map_or_else(String::new, |m| m.name.clone());
        if let Some(e) = audio_event(p, id) {
            return Some(Attributes { name: named(e.media), picture: None, sounds: vec![e.clone()], frame: None, title: false });
        }
        let e = video_event(p, id)?;
        let mut sounds: Vec<AudioEvent> = edit::linked_sounds(p, id).into_iter().filter_map(|s| audio_event(p, s)).cloned().collect();
        sounds.sort_by_key(|s| s.stream);
        let title = is_title_clip(p, e);
        let words = crate::subtitles::title_text(e).filter(|_| title).map(|t| t.split_whitespace().collect::<Vec<_>>().join(" "));
        Some(Attributes { name: words.unwrap_or_else(|| named(e.media)), picture: Some(e.clone()), sounds, frame: Copied::of(p, rt, id), title })
    }

    /// Whether it has something there to give.
    pub fn has(&self, part: Part) -> bool {
        match &self.picture {
            // The speed of a sound is that of its picture.
            Some(e) if !part.is_sound() => part.in_picture(e, self.title) && (part != Part::Frame || self.frame.is_some()),
            _ => self.sounds.iter().any(|s| part.in_sound(s)),
        }
    }

    /// Whether it could: a sound has no Pan/Crop, a picture alone has no volume.
    pub fn may_have(&self, part: Part) -> bool {
        match part {
            Part::Text => self.has(part),
            Part::Speed => true,
            _ if part.is_sound() => !self.sounds.is_empty(),
            _ => self.picture.is_some(),
        }
    }

    /// The one of its sounds that goes on `to`.
    fn sound_for(&self, to: &AudioEvent) -> Option<&AudioEvent> {
        self.sounds.iter().find(|s| s.stream == to.stream).or(self.sounds.first())
    }

    /// Gives `parts` of it to the clips `ids`. Returns how many clips took something.
    pub fn give(&self, p: &mut Project, rt: &Runtime, ids: &[Id], parts: &[Part], how: How) -> usize {
        let parts: Vec<Part> = parts.iter().copied().filter(|part| self.has(*part)).collect();
        let (pictures, alone) = clips(p, ids);
        let mut took: HashSet<Id> = HashSet::new();
        for id in &pictures {
            // Every part, even once one was taken.
            let given = parts.iter().filter(|part| self.to_picture(p, rt, *id, **part, how)).count();
            let sounds = edit::linked_sounds(p, *id).into_iter().filter(|s| self.to_sound(p, *s, &parts, how)).count();
            if given + sounds > 0 {
                took.insert(*id);
            }
        }
        for id in &alone {
            if self.to_sound(p, *id, &parts, how) {
                took.insert(*id);
            }
        }
        if parts.contains(&Part::Speed) {
            // Once for a picture and the sounds that follow it.
            let mut done: HashSet<Id> = HashSet::new();
            for id in pictures.iter().chain(&alone) {
                let owner = edit::speed_owner(p, *id);
                if done.insert(owner) {
                    self.to_speed(p, owner, how);
                }
                took.insert(*id);
            }
        }
        took.len()
    }

    fn to_picture(&self, p: &mut Project, rt: &Runtime, id: Id, part: Part, how: How) -> bool {
        let (Some(from), Some(to)) = (&self.picture, video_event(p, id)) else { return false };
        let k = if how.stretched && from.length > Time::ZERO { to.length.seconds() / from.length.seconds() } else { 1.0 };
        let title = is_title_clip(p, to);
        if part == Part::Frame {
            return self.frame.as_ref().is_some_and(|f| if k == 1.0 { f.paste(p, rt, id) } else { f.stretched(k).paste(p, rt, id) });
        }
        let Some(e) = video_event_mut(p, id) else { return false };
        match part {
            Part::Fx => {
                // A title does not become another one, nor a picture get the words of a title.
                let mut fx: Vec<PluginRef> = from.fx.iter().filter(|f| f.plugin != TITLE || !(self.title || title)).cloned().collect();
                effects_last(&mut fx, k);
                if !how.after {
                    e.fx.retain(|f| title && f.plugin == TITLE);
                }
                e.fx.extend(fx);
            }
            Part::Colors => e.grade = from.grade.as_ref().map(|g| g.stretched(k)),
            Part::Opacity => (e.opacity, e.blend) = (taken(&from.opacity, from.length, k), from.blend),
            Part::Text => {
                let mut style: Vec<PluginRef> = from.fx.iter().find(|f| f.plugin == TITLE).cloned().into_iter().collect();
                effects_last(&mut style, k);
                let (Some(style), Some(own)) = (style.pop(), e.fx.iter_mut().find(|f| f.plugin == TITLE)) else { return false };
                own.params.retain(|name, _| OF_THE_TITLE.contains(&name.as_str()));
                own.params.extend(style.params.into_iter().filter(|(name, _)| !OF_THE_TITLE.contains(&name.as_str())));
            }
            Part::Fades => {
                (e.fade_in, e.fade_out) = (fitting(from.fade_in, e.length), fitting(from.fade_out, e.length));
                (e.fade_in_transition, e.fade_out_transition) = (from.fade_in_transition.clone(), from.fade_out_transition.clone());
            }
            _ => return false,
        }
        true
    }

    fn to_sound(&self, p: &mut Project, id: Id, parts: &[Part], how: How) -> bool {
        let Some(e) = audio_event_mut(p, id) else { return false };
        let Some(from) = self.sound_for(e) else { return false };
        let k = if how.stretched && from.length > Time::ZERO { e.length.seconds() / from.length.seconds() } else { 1.0 };
        let mut given = false;
        for part in parts {
            match part {
                Part::Volume => (e.gain_db, e.volume) = (from.gain_db, from.volume.as_ref().map(|v| taken(v, from.length, k))),
                Part::SoundFx => {
                    let mut fx = from.fx.clone();
                    effects_last(&mut fx, k);
                    if !how.after {
                        e.fx.clear();
                    }
                    e.fx.extend(fx);
                }
                Part::Pitch => (e.pitch, e.semitones, e.natural) = (from.pitch, from.semitones, from.natural),
                Part::SoundFades => (e.fade_in, e.fade_out) = (fitting(from.fade_in, e.length), fitting(from.fade_out, e.length)),
                _ => continue,
            }
            given = true;
        }
        given
    }

    /// The length of the clip stays: nothing else moves on the timeline.
    fn to_speed(&self, p: &mut Project, id: Id, how: How) {
        let (velocity, rate, length) = match (&self.picture, self.sounds.first()) {
            (Some(e), _) => (&e.velocity, e.playback_rate, e.length),
            (None, Some(e)) => (&e.velocity, e.playback_rate, e.length),
            (None, None) => return,
        };
        let Some((start, end, _)) = edit::span(p, id) else { return };
        let place = if how.stretched { Place::Whole } else { Place::Start };
        let velocity = velocity.as_ref().map(|v| SpeedCurve::new(v, length).placed(None, end - start, place, Time::ZERO));
        if let Some(e) = video_event_mut(p, id) {
            (e.velocity, e.playback_rate) = (velocity, rate);
            if let Some(from) = &self.picture {
                e.resample = from.resample;
            }
        } else if let Some(e) = audio_event_mut(p, id) {
            (e.velocity, e.playback_rate) = (velocity, rate);
        }
    }
}

/// What at least one of the clips `ids` has, that [`clear`] takes away.
pub fn present(p: &Project, ids: &[Id]) -> Vec<Part> {
    let (pictures, _) = clips(p, ids);
    let sounds = edit::sounds_of(p, ids);
    let has = |part: &Part| {
        let picture = |id: &Id| video_event(p, *id).is_some_and(|e| part.in_picture(e, is_title_clip(p, e)));
        // The speed of a sound that follows its picture is that of the picture.
        let sound = |id: &Id| audio_event(p, *id).is_some_and(|e| part.in_sound(e));
        *part != Part::Text && (pictures.iter().any(picture) || sounds.iter().any(sound))
    };
    Part::ALL.into_iter().filter(has).collect()
}

/// Puts `parts` of the clips `ids` back as they are in a new clip; a title keeps its words. Returns how
/// many clips changed.
pub fn clear(p: &mut Project, ids: &[Id], parts: &[Part]) -> usize {
    let (pictures, alone) = clips(p, ids);
    let mut changed: HashSet<Id> = HashSet::new();
    for id in &pictures {
        let title = video_event(p, *id).is_some_and(|e| is_title_clip(p, e));
        let Some(e) = video_event_mut(p, *id) else { continue };
        for part in parts.iter().filter(|part| **part != Part::Text) {
            if part.in_picture(e, title) {
                changed.insert(*id);
            }
            match part {
                Part::Frame => e.pan_crop = None,
                Part::Fx => e.fx.retain(|f| title && f.plugin == TITLE),
                Part::Colors => e.grade = None,
                Part::Opacity => (e.opacity, e.blend) = (Envelope::constant(1.0), BlendMode::default()),
                Part::Speed => (e.velocity, e.playback_rate, e.resample) = (None, 1.0, Resample::default()),
                Part::Fades => (e.fade_in, e.fade_out, e.fade_in_transition, e.fade_out_transition) = (Fade::NONE, Fade::NONE, None, None),
                _ => {}
            }
        }
    }
    let sounds = pictures.iter().flat_map(|id| edit::linked_sounds(p, *id).into_iter().map(|s| (*id, s))).chain(alone.iter().map(|id| (*id, *id)));
    for (clip, id) in sounds.collect::<Vec<_>>() {
        // A sound chosen by itself changes the speed of the picture it follows.
        let owner = edit::speed_owner(p, id);
        if parts.contains(&Part::Speed)
            && let Some(e) = video_event_mut(p, owner).filter(|e| !e.at_own_speed())
        {
            (e.velocity, e.playback_rate) = (None, 1.0);
            changed.insert(clip);
        }
        let Some(e) = audio_event_mut(p, id) else { continue };
        for part in parts {
            if part.in_sound(e) {
                changed.insert(clip);
            }
            match part {
                Part::Speed if owner == id => (e.velocity, e.playback_rate) = (None, 1.0),
                Part::Volume => (e.gain_db, e.volume) = (0.0, None),
                Part::SoundFx => e.fx.clear(),
                Part::Pitch => (e.pitch, e.semitones, e.natural) = (Pitch::Kept, 0.0, false),
                Part::SoundFades => (e.fade_in, e.fade_out) = (Fade::NONE, Fade::NONE),
                _ => {}
            }
        }
    }
    changed.len()
}

#[cfg(test)]
mod tests {
    use rveg_core::params::values;
    use rveg_core::{Curve, Keyframe, ParamValue};
    use rveg_video::color::Grade;
    use rveg_video::{CropRect, PanCrop};

    use super::*;

    fn s(x: f64) -> Time {
        Time::from_seconds(x)
    }

    fn ramp(from: f32, to: f32, end: f64) -> Envelope<f32> {
        Envelope::from_keys([Keyframe::at(0.0, from, Curve::Linear), Keyframe::at(end, to, Curve::Linear)])
    }

    /// A clip that has everything (4 s), with the two sounds of its recording; a plain one (2 s) with its
    /// own, on a picture of another size.
    struct Set {
        p: Project,
        rt: Runtime,
        full: Id,
        full_sounds: [Id; 2],
        plain: Id,
        plain_sounds: [Id; 2],
    }

    fn set() -> Set {
        let mut p = Project::new(ProjectSettings { width: 1920, height: 1080, ..Default::default() });
        let picture = |p: &mut Project, name: &str, width, height| p.add_media(name, MediaSource::VideoGenerator { generator: PluginRef::new("rveg.gen.clock", Default::default()), width, height });
        let (one, two) = (picture(&mut p, "One", 1280, 720), picture(&mut p, "Two", 1080, 1920));
        let v = p.add_video_track("V").id;
        let tracks = [p.add_audio_track("Game").id, p.add_audio_track("Voice").id];
        let clip = |p: &mut Project, media: Id, start: f64, length: f64| {
            let (id, group) = (p.new_id(), p.new_id());
            let sounds = [0, 1].map(|stream| {
                let id = p.new_id();
                let e = AudioEvent { stream, group: Some(group), ..AudioEvent::new(id, media, s(start), s(length)) };
                p.audio_tracks.iter_mut().find(|t| t.id == tracks[stream]).unwrap().add(e);
                id
            });
            let e = VideoEvent { group: Some(group), ..VideoEvent::new(id, media, s(start), s(length)) };
            p.video_tracks.iter_mut().find(|t| t.id == v).unwrap().add(e);
            (id, sounds)
        };
        let (full, full_sounds) = clip(&mut p, one, 0.0, 4.0);
        let (plain, plain_sounds) = clip(&mut p, two, 5.0, 2.0);
        let e = video_event_mut(&mut p, full).unwrap();
        e.pan_crop = Some(PanCrop::new(Envelope::from_keys([Keyframe::at(0.0, CropRect::full(1280, 720), Curve::Smooth), Keyframe::at(2.0, CropRect::full(1280, 720).zoom(2.0), Curve::Smooth)])));
        e.fx = vec![PluginRef::new("rveg.blur", values([("amount", ramp(0.0, 10.0, 4.0).into())]))];
        e.grade = Some(Grade { exposure: ramp(0.0, 1.0, 4.0), ..Grade::default() });
        (e.opacity, e.blend) = (ramp(0.2, 1.0, 4.0), BlendMode::Screen);
        (e.fade_in, e.fade_out) = (Fade::new(s(0.5), Curve::Linear), Fade::new(s(3.0), Curve::Smooth));
        e.fade_in_transition = Some(PluginRef::new("rveg.wipe", Default::default()));
        e.velocity = Some(Envelope::from_keys([Keyframe::at(0.0, 2.0, Curve::Smooth), Keyframe::at(4.0, 0.5, Curve::Smooth)]));
        (e.playback_rate, e.resample) = (1.5, Resample::OpticalFlow);
        for (i, id) in full_sounds.iter().enumerate() {
            let e = audio_event_mut(&mut p, *id).unwrap();
            e.gain_db = -3.0 - i as f32;
            e.volume = (i == 1).then(|| ramp(-20.0, 0.0, 4.0));
            e.fx = vec![PluginRef::new("rveg.eq", values([("low", (i as f32).into())]))];
            (e.semitones, e.natural) = (2.0 + i as f32, true);
            e.fade_out = Fade::new(s(1.0 + i as f64), Curve::Slow);
        }
        edit::follow_pictures(&mut p);
        let rt = Runtime::for_project(&p);
        Set { p, rt, full, full_sounds, plain, plain_sounds }
    }

    impl Set {
        fn copied(&self) -> Attributes {
            Attributes::of(&self.p, &self.rt, self.full).unwrap()
        }

        fn given(&self, parts: &[Part], how: How) -> Project {
            let mut p = self.p.clone();
            assert_eq!(self.copied().give(&mut p, &self.rt, &[self.plain], parts, how), 1);
            edit::follow_pictures(&mut p);
            p
        }
    }

    #[test]
    fn each_part_goes_alone_and_the_rest_stays() {
        let set = set();
        let copied = set.copied();
        assert_eq!((copied.name.as_str(), copied.sounds.len()), ("One", 2));
        let (from, was) = (video_event(&set.p, set.full).unwrap(), video_event(&set.p, set.plain).unwrap());
        for part in Part::ALL {
            assert_eq!(Part::of_id(part.id()), Some(part));
            assert_eq!((copied.has(part), copied.may_have(part)), (part != Part::Text, part != Part::Text), "{part:?}");
            if part == Part::Text {
                continue;
            }
            let p = set.given(&[part], How::default());
            let mut expected = was.clone();
            match part {
                Part::Frame => expected.pan_crop = video_event(&p, set.plain).unwrap().pan_crop.clone(),
                Part::Fx => expected.fx = from.fx.clone(),
                Part::Colors => expected.grade = from.grade.clone(),
                Part::Opacity => (expected.opacity, expected.blend) = (from.opacity.clone(), from.blend),
                Part::Speed => (expected.velocity, expected.playback_rate, expected.resample) = (from.velocity.clone(), 1.5, Resample::OpticalFlow),
                // One longer than the clip lasts as long as it.
                Part::Fades => (expected.fade_in, expected.fade_in_transition, expected.fade_out) = (from.fade_in, from.fade_in_transition.clone(), Fade::new(s(2.0), Curve::Smooth)),
                _ => {}
            }
            assert_eq!(video_event(&p, set.plain).unwrap(), &expected, "{part:?}");
            assert_eq!(expected == *was, part.is_sound(), "{part:?}");
            for (from, to) in set.full_sounds.iter().zip(&set.plain_sounds) {
                let (from, was) = (audio_event(&set.p, *from).unwrap(), audio_event(&set.p, *to).unwrap());
                let mut expected = was.clone();
                match part {
                    Part::Volume => (expected.gain_db, expected.volume) = (from.gain_db, from.volume.clone()),
                    Part::SoundFx => expected.fx = from.fx.clone(),
                    Part::Pitch => (expected.semitones, expected.natural) = (from.semitones, true),
                    Part::SoundFades => expected.fade_out = from.fade_out,
                    // It follows its picture.
                    Part::Speed => (expected.velocity, expected.playback_rate) = (from.velocity.clone(), 1.5),
                    _ => {}
                }
                assert_eq!(audio_event(&p, *to).unwrap(), &expected, "{part:?}");
                assert_eq!(expected != *was, part.is_sound() || part == Part::Speed, "{part:?}");
            }
            // The clip it comes from, and where the others are, do not change.
            assert_eq!(video_event(&p, set.full), video_event(&set.p, set.full));
        }
    }

    #[test]
    fn it_is_given_though_the_clip_is_gone() {
        let set = set();
        let copied = set.copied();
        let mut p = set.p.clone();
        edit::delete(&mut p, &edit::with_group(&set.p, set.full));
        let rt = Runtime::for_project(&p);
        assert_eq!(copied.give(&mut p, &rt, &[set.plain], &Part::ALL, How::default()), 1);
        edit::follow_pictures(&mut p);
        let mut all = set.given(&Part::ALL, How::default());
        edit::delete(&mut all, &edit::with_group(&set.p, set.full));
        assert_eq!(p, all);
    }

    #[test]
    fn what_moves_lasts_as_long_as_the_clip_if_asked_for() {
        let set = set();
        let p = set.given(&Part::ALL, How { stretched: true, ..How::default() });
        let (from, to) = (video_event(&set.p, set.full).unwrap(), video_event(&p, set.plain).unwrap());
        assert_eq!(to.opacity, from.opacity.stretched(0.5));
        assert_eq!(to.velocity, from.velocity.as_ref().map(|v| v.stretched(0.5)));
        assert_eq!(to.grade.as_ref().unwrap().exposure, from.grade.as_ref().unwrap().exposure.stretched(0.5));
        assert_eq!(to.fx[0].params["amount"], ParamValue::Float(ramp(0.0, 10.0, 2.0)));
        assert_eq!(to.pan_crop.as_ref().unwrap().frame.keys()[1].time, s(1.0));
        // A fade is not longer in a longer clip.
        assert_eq!(to.fade_in, from.fade_in);
        assert_eq!(audio_event(&p, set.plain_sounds[1]).unwrap().volume, Some(ramp(-20.0, 0.0, 2.0)));
    }

    #[test]
    fn effects_replace_those_there_or_follow_them() {
        let mut set = set();
        let own = PluginRef::new("rveg.glow", Default::default());
        video_event_mut(&mut set.p, set.plain).unwrap().fx = vec![own.clone()];
        let fx = |p: &Project| video_event(p, set.plain).unwrap().fx.iter().map(|f| f.plugin.clone()).collect::<Vec<_>>();
        assert_eq!(fx(&set.given(&[Part::Fx], How::default())), ["rveg.blur"]);
        assert_eq!(fx(&set.given(&[Part::Fx], How { after: true, ..How::default() })), ["rveg.glow", "rveg.blur"]);
    }

    #[test]
    fn a_sound_chosen_by_itself_is_only_a_sound() {
        let set = set();
        // The voice of the first clip, on the game of the other: just that.
        let voice = Attributes::of(&set.p, &set.rt, set.full_sounds[1]).unwrap();
        assert!(voice.has(Part::Volume) && !voice.has(Part::Fx) && !voice.may_have(Part::Frame));
        let mut p = set.p.clone();
        assert_eq!(voice.give(&mut p, &set.rt, &[set.plain_sounds[0]], &Part::ALL[..6], How::default()), 1);
        assert_eq!(voice.give(&mut p, &set.rt, &[set.plain_sounds[0]], &[Part::Volume, Part::Fx], How::default()), 1);
        assert_eq!(audio_event(&p, set.plain_sounds[0]).unwrap().gain_db, -4.0);
        assert_eq!(audio_event(&p, set.plain_sounds[1]), audio_event(&set.p, set.plain_sounds[1]));
        assert!(video_event(&p, set.plain).unwrap().fx.is_empty());
        // The pictures chosen with their sounds are as many clips.
        let all: Vec<Id> = [set.full, set.plain].into_iter().chain(set.full_sounds).collect();
        assert_eq!((count(&set.p, &all), first(&set.p, &all)), (2, Some(set.full)));
        assert_eq!((count(&set.p, &set.plain_sounds), first(&set.p, &set.plain_sounds)), (2, Some(set.plain_sounds[0])));
        assert_eq!(first(&set.p, &[]), None);
    }

    #[test]
    fn a_title_keeps_its_words_and_gives_its_style() {
        let mut set = set();
        let track = set.p.new_id();
        set.p.video_tracks.insert(0, VideoTrack::new(track, "Titles"));
        let blank = crate::subtitles::title_picture(&mut set.p, "Blank");
        let title = |p: &mut Project, text: &str, start: f64, size: f32, x: f32| {
            let id = p.new_id();
            let fx = PluginRef::new(TITLE, values([("text", text.into()), ("size", size.into()), ("center_x", x.into())]));
            p.video_tracks[0].add(VideoEvent { fx: vec![fx, PluginRef::new("rveg.glow", Default::default())], ..VideoEvent::new(id, blank, s(start), s(2.0)) });
            id
        };
        let (one, two) = (title(&mut set.p, "First\nwords", 0.0, 20.0, 10.0), title(&mut set.p, "Second", 3.0, 9.0, -30.0));
        set.rt = Runtime::for_project(&set.p);
        let copied = Attributes::of(&set.p, &set.rt, one).unwrap();
        assert_eq!(copied.name, "First words");
        assert!(copied.has(Part::Text) && copied.has(Part::Fx) && !copied.may_have(Part::Volume));
        let mut p = set.p.clone();
        assert_eq!(copied.give(&mut p, &set.rt, &[two], &[Part::Text], How::default()), 1);
        let fx = &video_event(&p, two).unwrap().fx;
        assert_eq!(fx[0].params, values([("text", "Second".into()), ("size", 20.0.into()), ("center_x", (-30.0).into())]));
        assert_eq!(fx.len(), 2);
        // Nothing to write differently in a clip without words.
        assert_eq!(copied.give(&mut p, &set.rt, &[set.plain], &[Part::Text], How::default()), 0);
        // The effects of one: the words stay on their title, and do not go on a picture.
        assert_eq!(copied.give(&mut p, &set.rt, &[set.plain], &[Part::Fx], How::default()), 1);
        assert_eq!(video_event(&p, set.plain).unwrap().fx, [PluginRef::new("rveg.glow", Default::default())]);
        assert_eq!(set.copied().give(&mut p, &set.rt, &[two], &[Part::Fx], How::default()), 1);
        let fx = &video_event(&p, two).unwrap().fx;
        assert_eq!((crate::subtitles::title_text(video_event(&p, two).unwrap()), fx.len(), fx[1].plugin.as_str()), (Some("Second"), 2, "rveg.blur"));
        assert_eq!(clear(&mut p, &[two], &Part::ALL), 1);
        assert_eq!(video_event(&p, two).unwrap().fx.len(), 1);
    }

    #[test]
    fn what_a_clip_has_can_be_taken_away() {
        let set = set();
        let mut p = set.p.clone();
        let all: Vec<Part> = Part::ALL.into_iter().filter(|x| *x != Part::Text).collect();
        assert_eq!(present(&p, &[set.full]), all);
        assert!(present(&p, &[set.plain]).is_empty());
        assert_eq!(present(&p, &[set.full_sounds[0]]), [Part::Speed, Part::Volume, Part::SoundFx, Part::Pitch, Part::SoundFades]);
        // One only.
        assert_eq!(clear(&mut p, &[set.full, set.plain], &[Part::Colors]), 1);
        assert_eq!(present(&p, &[set.full]).len(), all.len() - 1);
        assert_eq!(clear(&mut p, &[set.full], &all), 1);
        edit::follow_pictures(&mut p);
        assert!(present(&p, &[set.full]).is_empty());
        let (e, media) = (video_event(&p, set.full).unwrap(), video_event(&set.p, set.full).unwrap().media);
        assert_eq!(e, &VideoEvent { group: e.group, ..VideoEvent::new(set.full, media, s(0.0), s(4.0)) });
        assert_eq!(clear(&mut p, &[set.full], &all), 0);
        // By one of its sounds: the picture they follow.
        let mut p = set.p.clone();
        assert_eq!(clear(&mut p, &[set.full_sounds[0]], &[Part::Speed]), 1);
        edit::follow_pictures(&mut p);
        assert!(video_event(&p, set.full).unwrap().at_own_speed() && audio_event(&p, set.full_sounds[1]).unwrap().at_own_speed());
    }
}
