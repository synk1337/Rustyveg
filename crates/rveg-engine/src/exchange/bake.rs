//! Rendering, one clip at a time, what the file of another program cannot say ([`Skills`]): an effect, a
//! color grade, a transition, a picture that is drawn, a sound that is processed. The clip then plays the new
//! file, at the same place, and everything else stays as it was: the other cuts, its fades, its
//! opacity, its volume.
//!
//! A clip that is drawn as it is seen has, besides its own effects, those of its track, of the
//! adjustment clips over it and of the output, which would have nowhere to go. Where nothing is
//! beneath it, it is an ordinary film; elsewhere it keeps its transparency.

use std::collections::{HashMap, HashSet};
use std::ops::Range;
use std::path::{Path, PathBuf};

use rveg_audio::fx::unless;
use rveg_core::i18n::tr;
use rveg_core::{FrameRate, Param, ParamValue, PluginRef, Time, tr};
use rveg_media::convert::{SoundCodec, write_picture, write_sound};
use rveg_media::{EncodeOptions, Mix, VideoCodec, even};
use rveg_video::{Coding, Colors};

use super::build::Facts;
use super::describe::{Need, Poor};
use super::program::Skills;
use crate::edit::{trim_end_one, trim_start_one};
use crate::export::{Draft, IS_A_SOURCE, Progress, Reel, Render, Stop, film_of, in_order, is_a_source, together};
use crate::model::{AudioEvent, AudioTrack, BlendMode, Fade, Id, MediaSource, Pitch, Project, VideoEvent, VideoTrack};
use crate::render_audio::render_audio_to;
use crate::render_video::{Copies, Quality, is_matte, output_size, plan_frame, repeats_frames};
use crate::runtime::Runtime;
use crate::subtitles::TITLE;
use crate::{buses, duck};

/// Constant quality of the new files: what comes back from the other program is encoded once more.
const QUALITY: u8 = 14;

/// What a reverb goes on for after the last sound of its track.
const TAIL: Time = Time(4 * rveg_core::time::FLICKS_PER_SECOND);

/// How a project is rendered.
pub(super) struct Baking<'a> {
    pub can: &'a Skills,
    /// What a picture that hides all that is beneath is encoded in.
    pub movie: VideoCodec,
    /// Where the new files go: it is made with the first of them.
    pub folder: &'a Path,
    pub progress: &'a Progress,
    pub render: &'a Render<'a>,
}

/// A project once rendered.
pub(super) struct Baked {
    pub project: Project,
    /// What its new files say.
    pub facts: HashMap<Id, Facts>,
    pub files: Vec<PathBuf>,
}

/// A picture to render, and the clip that will play it.
struct Picture {
    clip: Id,
    name: String,
    stage: Stage,
    frames: Range<i64>,
    /// Something may be beneath it.
    over: bool,
    /// It has what is beneath it in it, for a blend mode that has no word.
    under: bool,
}

enum Stage {
    /// These clips of a track, as they are seen in the frame.
    Frame(usize, Vec<VideoEvent>),
    /// The media of a clip, at the pace of the clip, in its own size.
    Media(Box<VideoEvent>, (u32, u32)),
}

/// A sound to render.
struct Sound {
    name: String,
    track: usize,
    /// `None`: all of its track, as it is mixed.
    clip: Option<Id>,
    span: (Time, Time),
    /// By how much it is brought closer to what the file can say, in decibels.
    louder: f32,
}

/// Whether the clip `e` changes the pictures under it.
fn adjusts(p: &Project, e: &VideoEvent) -> bool {
    p.is_adjustment(e.media) && (e.fx.iter().any(|r| r.enabled && r.plugin != TITLE) || e.grade.as_ref().is_some_and(|g| !g.is_neutral()))
}

/// How `e`, on the track `t`, is blended, when these files cannot say it.
fn unsaid(t: &VideoTrack, e: &VideoEvent, can: &Skills) -> Option<BlendMode> {
    Some(if e.blend == BlendMode::SourceAlpha { t.blend } else { e.blend }).filter(|m| *m != BlendMode::SourceAlpha && !(can.blend)(*m))
}

/// Whether nothing is seen of `e` but its texts.
fn only_words(p: &Project, e: &VideoEvent) -> bool {
    let clear = match p.media_item(e.media).map(|m| &m.source) {
        Some(MediaSource::VideoGenerator { generator, .. }) => generator.plugin == rveg_video::generator::ADJUSTMENT_ID || generator.plugin == "rveg.gen.solid" && matches!(generator.params.get("color"), Some(ParamValue::Color(c)) if c[3] == 0.0),
        _ => false,
    };
    clear && e.fx.iter().filter(|r| r.enabled).all(|r| r.plugin == TITLE)
}

/// The texts of `e` that can stay so: those that no effect comes after.
fn words(e: &VideoEvent) -> Vec<PluginRef> {
    let mut on = e.fx.iter().filter(|r| r.enabled).skip_while(|r| r.plugin != TITLE);
    if on.clone().all(|r| r.plugin == TITLE) { on.by_ref().cloned().collect() } else { Vec::new() }
}

/// The frames of the output that cover from `from` to `to`.
fn covering(rate: FrameRate, from: Time, to: Time) -> Range<i64> {
    let first = rate.frame_at(from.max(Time::ZERO));
    let mut last = rate.frame_at(to);
    if rate.time_of_frame(last) < to {
        last += 1;
    }
    first..last.max(first + 1)
}

/// The clips that are seen, by their group, for the sounds filmed with them. Not those that a transition holds a
/// part of: the picture is cut in its middle there, and its sound would be too.
fn filmed(p: &Project) -> HashMap<Id, Vec<&VideoEvent>> {
    let mut out: HashMap<Id, Vec<&VideoEvent>> = HashMap::new();
    let solo = p.video_tracks.iter().any(|t| t.solo);
    for t in p.video_tracks.iter().filter(|t| t.plays(solo) && !is_matte(p, t.id)) {
        // They are in the order of their starts.
        let mut last = Time::ZERO;
        for (k, v) in t.events.iter().enumerate() {
            let alone = v.start >= last && t.events.get(k + 1).is_none_or(|n| n.start >= v.end());
            last = last.max(v.end());
            if let Some(group) = v.group.filter(|_| alone) {
                out.entry(group).or_default().push(v);
            }
        }
    }
    out
}

/// The clip of `filmed` that has the sound `e` in the same file, at the same moment, as it was filmed: `None` when
/// something was done to the sound alone.
fn rides(p: &Project, filmed: &HashMap<Id, Vec<&VideoEvent>>, track: &AudioTrack, e: &AudioEvent) -> Option<Id> {
    let still = |v: &Param| v.is_constant();
    let plain = e.stream == 0
        && e.semitones == 0.0
        && e.volume.is_none()
        && !e.fx.iter().any(|r| r.enabled)
        && still(&track.volume_db)
        && still(&p.master_volume_db)
        && buses::path(&p.buses, track.bus).all(|b| still(&b.volume_db))
        && !duck::is_lowered(track, &p.buses);
    let seen = filmed.get(&e.group.filter(|_| plain)?)?;
    let near = |a: Time, b: Time| (a - b).seconds().abs() < 0.002;
    let same = |v: &&VideoEvent| {
        v.media == e.media && v.camera.is_none() && near(v.start, e.start) && near(v.length, e.length) && near(v.take_offset, e.take_offset) && (v.playback_rate - e.playback_rate).abs() < 1e-6 && v.velocity == e.velocity
    };
    seen.iter().copied().find(same).map(|v| v.id)
}

/// `p` with new files for all that is `poor` in it. `facts`: what its files say.
pub(super) fn bake(p: &Project, rt: &Runtime, facts: &HashMap<Id, Facts>, poor: &Poor, how: &Baking) -> Result<Baked, String> {
    let mut out = Baked { project: p.clone(), facts: HashMap::new(), files: Vec::new() };
    // Those that are off stay as they are.
    let playing = p.playing();
    let p = &*playing;
    let mut pictures = pictures(p, rt, &mut out.project, facts, poor, how);
    let heard = out.project.playing().into_owned();
    let sounds = sounds(&heard, facts, poor, how);
    pictures.sort_by_key(|j| j.frames.start);
    let rate = p.settings.frame_rate;
    // A sound is made much faster than as many pictures.
    let weight = |s: &Sound| 1 + rate.frame_at(s.span.1 - s.span.0) / 30;
    how.progress.begin(pictures.iter().map(|j| j.frames.end - j.frames.start).sum::<i64>() + sounds.iter().map(weight).sum::<i64>());
    if !pictures.is_empty() || !sounds.is_empty() {
        std::fs::create_dir_all(how.folder).map_err(|e| tr!("{path}: {error}", path = how.folder.display(), error = e))?;
    }
    let mut number = 0;
    let mut named = |name: &str| {
        number += 1;
        format!("{number:03} {name}")
    };
    let names: Vec<String> = pictures.iter().map(|j| &j.name).chain(sounds.iter().map(|j| &j.name)).map(|n| named(n)).collect();
    let made = together(names.len(), how.progress, &|i, stop| match pictures.get(i) {
        Some(job) => film(p, rt, job, &names[i], how, stop),
        None => {
            let job = &sounds[i - pictures.len()];
            let made = record(&heard, rt, job, &names[i], how, stop)?;
            how.progress.add(weight(job));
            Ok(made)
        }
    })?;
    let mut made = made.into_iter();
    for (job, (path, made)) in pictures.into_iter().zip(&mut made) {
        let media = out.project.add_media(&job.name, MediaSource::File { path: path.clone() });
        out.facts.insert(media, made);
        out.files.push(path);
        if let Some(e) = out.project.video_tracks.iter_mut().flat_map(|t| &mut t.events).find(|e| e.id == job.clip) {
            e.media = media;
        }
    }
    for (job, (path, made)) in sounds.into_iter().zip(made) {
        let media = out.project.add_media(&job.name, MediaSource::File { path: path.clone() });
        out.facts.insert(media, made);
        out.files.push(path);
        played(&mut out.project, &job, media, how.can);
    }
    // What is on each clip now is not said again.
    let p = &mut out.project;
    for t in p.audio_tracks.iter_mut().filter(|_| !how.can.pans) {
        t.pan = 0.0.into();
    }
    Ok(out)
}

/// What a clip is called, for the file it becomes.
pub(super) fn called(p: &Project, media: Id) -> String {
    let name = p.media_item(media).map_or_else(String::new, |m| m.name.clone());
    // Its extension says nothing any more.
    let stem = Path::new(&name).file_stem().map_or(name.clone(), |s| s.to_string_lossy().into_owned());
    file_name(&stem)
}

/// `text` as a part of the name of a file, short and accepted everywhere.
pub(super) fn file_name(text: &str) -> String {
    let plain: String = text.chars().map(|c| if c.is_alphanumeric() || " -_()+&'".contains(c) { c } else { ' ' }).collect();
    let short: String = plain.split_whitespace().collect::<Vec<_>>().join(" ").chars().take(40).collect();
    let short = short.trim_end_matches(['.', ' ']);
    if short.is_empty() { tr!("clip").to_owned() } else { short.to_owned() }
}

/// Takes out of the project `out` what is to be rendered of the pictures of `p`: the clips are in place, and wait
/// for their files.
fn pictures(p: &Project, rt: &Runtime, out: &mut Project, facts: &HashMap<Id, Facts>, poor: &Poor, how: &Baking) -> Vec<Picture> {
    let can = how.can;
    let rate = p.settings.frame_rate;
    let solo = p.video_tracks.iter().any(|t| t.solo);
    let seen: Vec<bool> = p.video_tracks.iter().map(|t| t.plays(solo) && !is_matte(p, t.id)).collect();
    let played = || (0..p.video_tracks.len()).filter(|i| seen[*i]);
    let over: Vec<(usize, Time, Time)> = played().flat_map(|i| p.video_tracks[i].events.iter().filter(|e| adjusts(p, e)).map(move |e| (i, e.start, e.end()))).collect();
    let beneath = |i: usize, from: Time, to: Time| played().filter(|j| *j > i).any(|j| p.video_tracks[j].events.iter().any(|e| e.start < to && e.end() > from));
    let there = |e: &VideoEvent| !matches!(p.media_item(e.media).map(|m| &m.source), Some(MediaSource::File { .. }) | None) || facts.contains_key(&e.media);
    let mut jobs = Vec::new();
    for i in played() {
        for (from, to, ids) in passages(p, i, can) {
            let mut shown: Vec<VideoEvent> = p.video_tracks[i].events.iter().filter(|e| ids.contains(&e.id)).cloned().collect();
            if !shown.iter().all(there) {
                continue;
            }
            let least = Time(1);
            for e in &shown {
                // What is left of the clip, on one side of it.
                let keeps = if e.start < from { from > e.start } else { to < e.end() };
                if !keeps {
                    out.video_tracks[i].events.retain(|x| x.id != e.id);
                    continue;
                }
                let first = e.start < from;
                if first { trim_end_one(out, e.id, from, least) } else { trim_start_one(out, e.id, to, least) }
                let Some(e) = crate::edit::video_event_mut(out, e.id) else { continue };
                if first {
                    (e.fade_out, e.fade_out_transition) = (Fade::NONE, None);
                } else {
                    (e.fade_in, e.fade_in_transition, e.transition) = (Fade::NONE, None, None);
                }
            }
            let under = blended(&p.video_tracks[i], &mut shown, can);
            let look = shown.last().and_then(|e| e.transition.as_ref().or(e.fade_in_transition.as_ref()).or(e.fade_out_transition.as_ref()));
            let name = look.and_then(|r| crate::Registry::builtin().info(&r.plugin).map(|i| tr(i.name).to_owned())).unwrap_or_default();
            let id = out.new_id();
            let mut clip = VideoEvent::new(id, shown[0].media, from, to - from);
            clip.loop_media = false;
            out.video_tracks[i].events.push(clip);
            jobs.push(Picture { clip: id, name: file_name(&name), stage: Stage::Frame(i, shown), frames: covering(rate, from, to), over: !under && beneath(i, from, to), under });
        }
        out.video_tracks[i].events.sort_by_key(|e| e.start);
    }
    let made: HashSet<Id> = jobs.iter().map(|j| j.clip).collect();
    let mut texts: Vec<(usize, Vec<VideoEvent>)> = Vec::new();
    for i in played() {
        let mut own = Vec::new();
        for e in out.video_tracks[i].events.clone() {
            if e.off || made.contains(&e.id) {
                continue;
            }
            // Those beneath it have its effects.
            if adjusts(p, &e) {
                match can.texts && !words(&e).is_empty() {
                    true => at(out, e.id, |e| (e.fx, e.grade) = (words(e), None)),
                    false => out.video_tracks[i].events.retain(|x| x.id != e.id),
                }
                continue;
            }
            let changed = over.iter().any(|(t, from, to)| *t < i && *from < e.end() && *to > e.start);
            // The frames it lacks are made: nothing else would make the same ones.
            let made = e.resample.makes_frames() && repeats_frames(rt, &e, rate.fps());
            let need = poor.pictures.get(&e.id).copied().max((changed || unsaid(&p.video_tracks[i], &e, can).is_some()).then_some(Need::Look)).max(made.then_some(Need::Pace));
            let kept = if can.texts { words(&e) } else { Vec::new() };
            let Some(need) = need.filter(|_| there(&e)) else { continue };
            if only_words(p, &e) && !kept.is_empty() {
                continue;
            }
            let frames = covering(rate, e.start, e.end());
            let mut shown = VideoEvent { fx: e.fx.iter().filter(|r| kept.is_empty() || r.plugin != TITLE).cloned().collect(), ..e.clone() };
            let size = facts.get(&e.media).and_then(|f| f.size).filter(|_| need == Need::Pace && e.camera.is_none());
            if can.looks {
                (shown.fade_in, shown.fade_out, shown.fade_in_transition, shown.fade_out_transition) = (Fade::NONE, Fade::NONE, None, None);
                (shown.opacity, shown.blend) = (1.0.into(), BlendMode::SourceAlpha);
            }
            shown.transition = None;
            // What is seen through it is then the same picture without it.
            let mode = unsaid(&p.video_tracks[i], &e, can);
            shown.blend = mode.unwrap_or_default();
            let name = called(p, e.media);
            let stage = match size {
                Some(size) => Stage::Media(Box::new(VideoEvent { fx: Vec::new(), pan_crop: None, attach: None, ..shown }), size),
                None => Stage::Frame(i, vec![shown]),
            };
            let drawn = matches!(stage, Stage::Frame(..));
            // The texts over a picture that is drawn again go above it, where the picture had them.
            if drawn && !kept.is_empty() {
                let own_size = match p.media_item(e.media).map(|m| &m.source) {
                    Some(MediaSource::VideoGenerator { width, height, .. }) => Some((*width, *height)),
                    Some(MediaSource::Timeline) => p.timelines.iter().find(|t| t.media == e.media).map(|t| (t.width, t.height)),
                    _ => facts.get(&e.media).and_then(|f| f.size),
                };
                let (media, id) = (nothing(out, own_size.unwrap_or((p.settings.width, p.settings.height))), out.new_id());
                own.push(VideoEvent { id, media, camera: None, group: None, takes: None, slot: None, fx: kept, grade: None, stabilize: None, velocity: None, playback_rate: 1.0, take_offset: Time::ZERO, ..e.clone() });
            }
            let start = rate.time_of_frame(frames.start);
            at(out, e.id, |e| {
                (e.camera, e.takes, e.slot, e.velocity, e.playback_rate, e.loop_media) = (None, None, None, None, 1.0, false);
                e.take_offset = (e.start - start).max(Time::ZERO);
                if drawn {
                    (e.fx, e.grade, e.stabilize, e.pan_crop, e.attach) = (Vec::new(), None, None, None, None);
                }
                if mode.is_some() {
                    e.blend = BlendMode::SourceAlpha;
                }
                if !can.looks {
                    (e.opacity, e.fade_in, e.fade_out, e.blend) = (1.0.into(), Fade::NONE, Fade::NONE, BlendMode::SourceAlpha);
                }
            });
            jobs.push(Picture { clip: e.id, name, over: mode.is_none() && beneath(i, e.start, e.end()), under: mode.is_some(), stage, frames });
        }
        if !own.is_empty() {
            texts.push((i, own));
        }
    }
    // What changed whole tracks, or all of them, is on their clips now.
    let everywhere = p.video_output_fx.iter().any(|r| r.enabled) || p.video_output_grade.as_ref().is_some_and(|g| !g.is_neutral());
    if everywhere {
        (out.video_output_fx, out.video_output_grade) = (Vec::new(), None);
    }
    for i in played() {
        let matte = out.video_tracks[i].matte.take().map(|m| m.track);
        let t = &mut out.video_tracks[i];
        (t.fx, t.grade) = (Vec::new(), None);
        if !can.looks {
            (t.opacity, t.blend) = (1.0.into(), BlendMode::SourceAlpha);
        } else if !(can.blend)(t.blend) {
            t.blend = BlendMode::SourceAlpha;
        }
        // It is still not one that is seen.
        out.video_tracks.iter_mut().filter(|t| Some(t.id) == matte).for_each(|t| t.muted = true);
    }
    // From the last one, for the places of the others to stay.
    for (i, events) in texts.into_iter().rev() {
        let id = out.new_id();
        let below = &out.video_tracks[i];
        let mut t = VideoTrack { opacity: below.opacity.clone(), blend: below.blend, solo: below.solo, ..VideoTrack::new(id, &below.name) };
        t.events = events;
        out.video_tracks.insert(i, t);
    }
    jobs
}

fn at(p: &mut Project, id: Id, f: impl FnOnce(&mut VideoEvent)) {
    if let Some(e) = crate::edit::video_event_mut(p, id) {
        f(e);
    }
}

/// A transparent picture of `size`, for texts.
fn nothing(p: &mut Project, (width, height): (u32, u32)) -> Id {
    let source = MediaSource::VideoGenerator { generator: PluginRef::new("rveg.gen.solid", [("color".to_owned(), ParamValue::Color([0.0; 4]))].into_iter().collect()), width, height };
    match p.media.iter().find(|m| m.source == source) {
        Some(m) => m.id,
        None => p.add_media("", source),
    }
}

/// The transitions of track `i` that these files have no word for: when, and the clips they are between.
fn passages(p: &Project, i: usize, can: &Skills) -> Vec<(Time, Time, Vec<Id>)> {
    let rate = p.settings.frame_rate;
    let events = &p.video_tracks[i].events;
    let mut found: Vec<(Time, Time, Vec<Id>)> = Vec::new();
    let unsaid = |r: &Option<PluginRef>, edge: bool| r.as_ref().is_some_and(|r| r.enabled && !(can.passage)(r, edge));
    for (k, e) in events.iter().enumerate() {
        let before = events[..k].iter().rfind(|a| a.end() > e.start);
        let after = events[k + 1..].iter().any(|n| n.start < e.end());
        match before {
            // One inside the other: there is no way out of it.
            Some(a) if unsaid(&e.transition, false) && e.end() > a.end() && a.start < e.start => found.push((e.start, a.end(), vec![a.id, e.id])),
            None if unsaid(&e.fade_in_transition, true) && !e.fade_in.is_none() => found.push((e.start, e.start + e.fade_in.length.min(e.length), vec![e.id])),
            _ => {}
        }
        if !after && unsaid(&e.fade_out_transition, true) && !e.fade_out.is_none() {
            found.push((e.end() - e.fade_out.length.min(e.length), e.end(), vec![e.id]));
        }
    }
    let mut last = Time::ZERO;
    found.retain_mut(|(from, to, _)| {
        let frames = covering(rate, *from, *to);
        // Whole frames, that no other one has.
        (*from, *to) = (rate.time_of_frame(frames.start), rate.time_of_frame(frames.end));
        let free = *from >= last;
        last = last.max(*to);
        free
    });
    found
}

/// Gives their blend mode to those of these clips of `t` that these files cannot say it of; whether there are some.
fn blended(t: &VideoTrack, shown: &mut [VideoEvent], can: &Skills) -> bool {
    let modes: Vec<Option<BlendMode>> = shown.iter().map(|e| unsaid(t, e, can)).collect();
    shown.iter_mut().zip(&modes).for_each(|(e, m)| e.blend = m.unwrap_or_default());
    modes.iter().any(Option::is_some)
}

/// The project with these clips of track `at` alone, and what changes their picture: the others wait on a track
/// that is not seen, for what goes with them. `under`: with what is beneath them too.
fn stage(p: &Project, at: usize, shown: &[VideoEvent], under: bool) -> Project {
    let mut s = p.clone();
    s.audio_tracks.clear();
    let matte: HashSet<Id> = s.video_tracks.iter().enumerate().filter(|(i, _)| *i == at || under && *i > at).filter_map(|(_, t)| Some(t.matte?.track)).collect();
    let mut aside = VideoTrack::new(s.new_id(), "");
    aside.muted = true;
    for (i, t) in s.video_tracks.iter_mut().enumerate() {
        if matte.contains(&t.id) || under && i > at {
            continue;
        }
        let (stay, go): (Vec<_>, Vec<_>) = std::mem::take(&mut t.events).into_iter().partition(|e| i < at && adjusts(p, e));
        t.events = stay.into_iter().map(|e| VideoEvent { fx: e.fx.iter().filter(|r| r.plugin != TITLE).cloned().collect(), ..e }).collect();
        aside.events.extend(go.into_iter().filter(|e| !shown.iter().any(|x| x.id == e.id)));
    }
    let own = &mut s.video_tracks[at];
    (own.events, own.opacity, own.blend) = (shown.to_vec(), 1.0.into(), BlendMode::SourceAlpha);
    aside.events.sort_by_key(|e| e.start);
    s.video_tracks.push(aside);
    s
}

/// The project with the media of `e` alone, whole, in a frame of its size.
fn bare(p: &Project, e: &VideoEvent, size: (u32, u32)) -> Project {
    let mut s = p.clone();
    (s.settings.width, s.settings.height) = size;
    s.audio_tracks.clear();
    let mut track = VideoTrack::new(s.new_id(), "");
    track.events.push(e.clone());
    s.video_tracks = vec![track];
    (s.video_output_fx, s.video_output_grade) = (Vec::new(), None);
    s
}

/// Puts the picture `job` in a file called `name`.
fn film(p: &Project, rt: &Runtime, job: &Picture, name: &str, how: &Baking, stop: &Stop) -> Result<(PathBuf, Facts), String> {
    let project = match &job.stage {
        Stage::Frame(track, shown) => {
            let mut s = stage(p, *track, shown, job.under);
            if !how.can.looks {
                s.video_tracks[*track].opacity = p.video_tracks[*track].opacity.clone();
            }
            s
        }
        Stage::Media(e, size) => bare(p, e, *size),
    };
    let clips: &[VideoEvent] = match &job.stage {
        Stage::Frame(_, shown) => shown,
        Stage::Media(e, _) => std::slice::from_ref(e),
    };
    let s = &project.settings;
    let (first, total) = (job.frames.start, job.frames.end - job.frames.start);
    let clear = match job.stage {
        Stage::Frame(..) => job.over && shows_through(&project, rt, job.frames.clone(), how, stop)?,
        // As it is.
        Stage::Media(..) => rt.decoder(clips[0].media).is_some_and(|d| d.info().has_alpha()),
    };
    let quality = Quality { clear, ..Quality::FULL };
    let size = output_size(s, quality);
    let codec = if clear { VideoCodec::ProRes } else { fitting(how.movie, s.hdr.is_some(), size) };
    let opts = EncodeOptions { codec, clear, crf: QUALITY, fast: true, hdr: s.hdr, ..Default::default() };
    let out = how.folder.join(format!("{name}.{}", codec.extension()));
    if is_a_source(p, rt, &out) {
        return Err(tr(IS_A_SOURCE).into());
    }
    let draft = Draft::new(&out, "partial", codec.extension());
    let may_stand = clips.iter().all(|e| rt.is_still(e.media) || p.is_adjustment(e.media));
    let reel = Reel { out: &draft.0, size, rate: s.frame_rate, opts, total, along: Default::default(), may_stand, shared: true };
    let plan = |i: i64| plan_frame(&project, rt, first + i, quality);
    let counted = std::cell::Cell::new(0);
    let step = |made: i64| how.progress.add(made - counted.replace(made));
    let length = s.frame_rate.time_of_frame(total);
    let facts = |size, still: bool| Facts { numbered: false, size: Some(size), rate: (!still).then_some(s.frame_rate), still, length: (!still).then_some(length), sounds: Vec::new(), timecode: None, alpha: clear };
    if film_of(&reel, &plan, &step, &|| stop.asked(), how.render)?.is_some() {
        return Ok((draft.settle(&out)?, facts(if clear { size } else { even(size) }, false)));
    }
    // The same picture from one end to the other.
    let coding = Coding { colors: Colors::Clear, ..opts.coding() };
    let out = out.with_extension("png");
    if is_a_source(p, rt, &out) {
        return Err(tr(IS_A_SOURCE).into());
    }
    let draft = Draft::new(&out, "partial", "png");
    write_picture(&(how.render)(&|| plan(0), &coding), size, &draft.0)?;
    Ok((draft.settle(&out)?, facts(size, true)))
}

/// What a film of `size` is encoded with, `wanted` if it can be: HDR needs a deeper one, and HEVC has no picture below
/// 16 pixels.
pub(super) fn fitting(wanted: VideoCodec, hdr: bool, (w, h): (u32, u32)) -> VideoCodec {
    match hdr && !wanted.supports_hdr() {
        true if w.min(h) < 16 => VideoCodec::ProRes,
        true => VideoCodec::Hevc,
        false => wanted,
    }
}

/// Whether something can be seen through the pictures of `project`, by a look at some of them.
fn shows_through(project: &Project, rt: &Runtime, frames: Range<i64>, how: &Baking, stop: &Stop) -> Result<bool, String> {
    /// Pixels in a thousand below which it is only the edge of the frame, which falls between two.
    const EDGE: usize = 2;
    let total = frames.end - frames.start;
    let looks = (total / 10).clamp(3, 16).min(total);
    let quality = Quality { scale: (240.0 / project.settings.height.max(1) as f32).min(1.0), motion_blur: false, whole: false, clear: true, copies: Copies::Any, ..Quality::FULL };
    let coding = Coding::CLEAR;
    let look = |k: i64| {
        if stop.asked() {
            return Vec::new();
        }
        (how.render)(&|| plan_frame(project, rt, frames.start + k * (total - 1) / (looks - 1).max(1), quality), &coding)
    };
    let mut found = false;
    let seen = in_order(looks, 8, &look, |_, pixels: Vec<u8>| {
        stop.go_on().map_err(Some)?;
        let clear = pixels.chunks_exact(8).filter(|p| u16::from_le_bytes([p[6], p[7]]) < 64_800).count();
        found = clear * 1000 > pixels.len() / 8 * EDGE;
        // It is known: the others say no more.
        if found { Err(None) } else { Ok(()) }
    });
    match seen {
        Err(Some(e)) => Err(e),
        _ => Ok(found),
    }
}

/// What is to be rendered of the sounds of `p`.
fn sounds(p: &Project, facts: &HashMap<Id, Facts>, poor: &Poor, how: &Baking) -> Vec<Sound> {
    let can = how.can;
    let heard = p.heard();
    let there = |media: Id| !matches!(p.media_item(media).map(|m| &m.source), Some(MediaSource::File { .. }) | None) || facts.contains_key(&media);
    let mut jobs = Vec::new();
    let filmed = filmed(p);
    // A picture has one sound of its own.
    let mut taken: HashSet<Id> = HashSet::new();
    for (n, t) in p.audio_tracks.iter().enumerate().filter(|(_, t)| heard(t)) {
        let all = t.events.first().map(|e| e.start).zip(t.events.iter().map(AudioEvent::end).max());
        if let Some((from, to)) = all.filter(|_| poor.tracks.contains(&t.id)) {
            jobs.push(Sound { name: file_name(&t.name), track: n, clip: None, span: (from, (to + TAIL).min(p.duration()).max(to)), louder: 0.0 });
            continue;
        }
        for e in t.events.iter().filter(|e| there(e.media)) {
            // A film whose picture is somewhere else, or is another file now.
            let film = facts.get(&e.media).is_some_and(|f| f.size.is_some()) || matches!(p.media_item(e.media).map(|m| &m.source), Some(MediaSource::Timeline));
            let alone = !can.films_heard && film && !rides(p, &filmed, t, e).is_some_and(|v| taken.insert(v));
            if poor.sounds.contains(&e.id) || alone {
                let most = |v: &Param| v.keys().iter().map(|k| k.value).fold(f32::MIN, f32::max);
                let bus: f32 = buses::path(&p.buses, t.bus).map(|b| most(&b.volume_db)).sum();
                let peak = e.volume.as_ref().map_or(e.gain_db, most) + most(&t.volume_db) + bus + most(&p.master_volume_db);
                let louder = (peak - 20.0 * can.loudest.log10() as f32 + 0.1).clamp(0.0, 40.0);
                jobs.push(Sound { name: called(p, e.media), track: n, clip: Some(e.id), span: (e.start, e.end()), louder: if can.looks { louder } else { 0.0 } });
            }
        }
    }
    jobs.sort_by_key(|j| j.span.0);
    jobs
}

/// The project with only the sound `job`, as it is before what the file can say of it.
fn heard_alone(p: &Project, job: &Sound, can: &Skills) -> Project {
    let mut s = p.clone();
    let id = s.audio_tracks[job.track].id;
    s.loudness = None;
    s.master_fx.clear();
    if job.clip.is_none() || !can.looks {
        // What lowers it is on the other tracks.
        duck::all_to_points(&mut s);
    }
    s.video_tracks.clear();
    if job.clip.is_none() {
        // By all its ways, those that are heard: the others say nothing, but some may be soloed.
        s.audio_tracks.iter_mut().filter(|t| t.id != id).for_each(|t| t.events.clear());
        s.master_volume_db = 0.0.into();
        return s;
    }
    let mut t = s.audio_tracks.swap_remove(job.track);
    let path: Vec<Id> = buses::path(&s.buses, t.bus).map(|b| b.id).collect();
    s.buses.retain(|b| path.contains(&b.id));
    (t.duck, t.muted, t.solo) = (None, false, false);
    t.sends.clear();
    for b in &mut s.buses {
        (b.duck, b.muted, b.solo) = (None, false, false);
        b.sends.clear();
    }
    if let Some(clip) = job.clip {
        t.events.retain(|e| e.id == clip);
        if can.looks {
            for e in &mut t.events {
                (e.gain_db, e.volume, e.fade_in, e.fade_out) = (job.louder, None, Fade::NONE, Fade::NONE);
            }
            t.volume_db = 0.0.into();
            s.buses.iter_mut().for_each(|b| b.volume_db = 0.0.into());
        }
        t.fx.clear();
        s.buses.iter_mut().for_each(|b| b.fx.clear());
        if can.pans {
            t.pan = 0.0.into();
            s.buses.iter_mut().for_each(|b| b.pan = 0.0.into());
        }
    }
    if can.looks {
        s.master_volume_db = 0.0.into();
    }
    // The other programs place their sounds themselves.
    s.settings.channels = s.settings.channels.min(2);
    s.audio_tracks = vec![t];
    s
}

/// Puts the sound `job` in a file called `name`.
fn record(p: &Project, rt: &Runtime, job: &Sound, name: &str, how: &Baking, stop: &Stop) -> Result<(PathBuf, Facts), String> {
    let project = heard_alone(p, job, how.can);
    let s = &project.settings;
    let (from, to) = job.span;
    let mix = unless(&|| stop.asked(), || {
        Mix::record(s.sample_rate, s.channels, |write| {
            render_audio_to(&project, rt, from, to, |block| {
                stop.go_on()?;
                write(block)
            })
        })
    })?;
    let out = how.folder.join(format!("{name}.wav"));
    if is_a_source(p, rt, &out) {
        return Err(tr(IS_A_SOURCE).into());
    }
    let draft = Draft::new(&out, "partial", "wav");
    write_sound(&mix, &Default::default(), &draft.0, SoundCodec::Wav, 0, &mut |_| !stop.asked())?;
    Ok((draft.settle(&out)?, Facts { length: Some(Time::from_seconds(mix.seconds())), sounds: vec![s.channels], ..Facts::default() }))
}

/// The clip, or the track, that `job` was made of plays `media` from now on.
fn played(p: &mut Project, job: &Sound, media: Id, can: &Skills) {
    let id = p.new_id();
    let soloed = p.audio_tracks.iter().any(|t| t.solo) || p.buses.iter().any(|b| b.solo);
    let t = &mut p.audio_tracks[job.track];
    let Some(clip) = job.clip else {
        let mut e = AudioEvent::new(id, media, job.span.0, job.span.1 - job.span.0);
        e.follows = false;
        t.events.retain(|e| e.off);
        t.add(e);
        (t.fx, t.volume_db, t.pan, t.bus, t.duck) = (Vec::new(), 0.0.into(), 0.0.into(), None, None);
        // It was heard, by a bus soloed perhaps, that it no longer goes to.
        t.solo = soloed;
        t.sends.clear();
        return;
    };
    let Some(e) = t.events.iter_mut().find(|e| e.id == clip) else { return };
    (e.media, e.stream, e.take_offset, e.playback_rate, e.velocity, e.follows) = (media, 0, Time::ZERO, 1.0, None, false);
    (e.pitch, e.semitones, e.natural, e.takes) = (Pitch::Kept, 0.0, false, None);
    e.fx.clear();
    if can.looks {
        e.gain_db -= job.louder;
        e.volume.iter_mut().for_each(|v| v.each_value(|v| *v -= job.louder));
    } else {
        (e.gain_db, e.volume, e.fade_in, e.fade_out) = (0.0, None, Fade::NONE, Fade::NONE);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::exchange::FCP7;
    use crate::render_audio::render_audio;
    use rveg_core::{Curve, Envelope, PluginRef};

    #[test]
    fn the_tracks_one_by_one_make_the_whole_by_all_their_ways() {
        let gain = |db: f32| PluginRef::new("rveg.gain", rveg_core::params::values([("gain", db.into())]));
        let mut p = crate::demo::build();
        p.master_volume_db = 0.0.into();
        p.master_fx.clear();
        let [music, sfx] = [0, 1].map(|i| p.audio_tracks[i].id);
        let first = buses::make(&mut p, &[music], "First");
        let room = buses::make(&mut p, &[], "Room");
        let all = buses::make(&mut p, &[first, sfx], "All");
        assert_eq!(buses::send(&mut p, &[music, sfx, first], room), 3);
        p.sends_mut(sfx).unwrap()[0].before = true;
        p.sends_mut(music).unwrap()[0].level_db = Envelope::ramp(Time::from_seconds(1.0), -30.0f32, Time::from_seconds(5.0), 0.0, Curve::Smooth);
        for (id, db, pan) in [(first, -3.0f32, 0.3f32), (room, 2.0, -0.5), (all, -4.0, 0.1)] {
            let b = p.bus_mut(id).unwrap();
            (b.fx, b.volume_db, b.pan) = (vec![gain(db)], (db / 2.0).into(), pan.into());
        }
        let rt = Runtime::for_project(&p);
        let to = Time::from_seconds(6.0);
        // All of it, the reverb alone, one of the buses alone, the room shut.
        for how in 0..4 {
            let mut p = p.clone();
            match how {
                1 => p.bus_mut(room).unwrap().solo = true,
                2 => p.bus_mut(first).unwrap().solo = true,
                3 => p.bus_mut(room).unwrap().muted = true,
                _ => {}
            }
            let whole = render_audio(&p, &rt, Time::ZERO, to);
            let mut sum = rveg_audio::AudioBuffer::new(whole.channels(), whole.frames());
            let heard = p.heard();
            for track in (0..p.audio_tracks.len()).filter(|i| heard(&p.audio_tracks[*i])) {
                let job = Sound { name: String::new(), track, clip: None, span: (Time::ZERO, to), louder: 0.0 };
                sum.add_from(&render_audio(&heard_alone(&p, &job, &FCP7), &rt, Time::ZERO, to), 1.0);
                // Once it is a file, it is still heard, and nothing changes it any more.
                let mut q = p.clone();
                let id = q.audio_tracks[track].id;
                played(&mut q, &job, music, &FCP7);
                let t = q.audio_tracks.iter().find(|t| t.id == id).unwrap();
                assert!(q.heard()(t) && t.bus.is_none() && t.sends.is_empty(), "{how}");
            }
            assert!(whole.peak() > 0.05, "{how}");
            let apart = (0..whole.channels()).flat_map(|ch| whole.channel(ch).iter().zip(sum.channel(ch)).map(|(a, b)| (a - b).abs()).collect::<Vec<_>>()).fold(0.0, f32::max);
            assert!(apart < 1e-4, "{how}: {apart}");
        }
    }
}
