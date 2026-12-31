//! From the description of an edit to a project.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

use rveg_core::{Curve, Envelope, FrameRate, Keyframe, MAX_VELOCITY, MIN_VELOCITY, Param, ParamValue, PluginRef, Time, tr};
use rveg_video::{CropRect, PanCrop, Reading};

use super::bends::{bent, follow, piece};
use super::files::Beside;
use super::report::{Report, count};
use super::{Basis, Clip, Edit, Framing, Keys, MIDDLE_DB, Media, Pace, Passage, Source, Title, Track, Unit, edl, fcp7};
use crate::edit::{MAX_RATE, MIN_RATE};
use crate::model::{AudioEvent, AudioTrack, Fade, Id, Marker, MediaSource, Project, ProjectSettings, Shared, Timeline, VideoEvent, VideoTrack};
use crate::subtitles::TITLE;

/// What a file of the edit says of itself, once it is open.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Facts {
    pub size: Option<(u32, u32)>,
    pub rate: Option<FrameRate>,
    pub still: bool,
    pub length: Option<Time>,
    /// How many channels each of its sounds has.
    pub sounds: Vec<usize>,
    /// The timecode it starts at.
    pub timecode: Option<String>,
    /// Its picture has transparent parts.
    pub alpha: bool,
    /// It is numbered pictures: other programs open only the first one.
    pub numbered: bool,
}

impl Facts {
    pub fn of(info: &rveg_media::MediaInfo) -> Facts {
        let v = info.video.as_ref();
        Facts {
            size: v.map(|v| (v.width, v.height)),
            rate: v.filter(|v| !v.still).map(|v| v.file_rate()),
            still: v.is_some_and(|v| v.still),
            length: v.and_then(|v| v.duration).or(info.duration),
            sounds: info.audio.iter().map(|a| a.channels.max(1)).collect(),
            timecode: info.timecode.clone(),
            alpha: v.is_some_and(|v| v.has_alpha()),
            numbered: v.is_some_and(|v| v.series.is_some()),
        }
    }
}

/// A file of the edit where it is now, and what it says; `None`: nowhere, or it cannot be read.
pub type Found = (Option<PathBuf>, Option<Facts>);

/// An edit of another program, opened.
#[derive(Clone, Debug, PartialEq)]
pub struct Opened {
    pub project: Project,
    pub report: Report,
}

/// Opens the edit in the file at `path`: reads it, finds its files, makes it a project. `folders`:
/// where they are looked for too, besides the folder of the edit. `step`: how many of them were
/// looked at, of how many.
pub fn open(path: &Path, folders: &[PathBuf], step: &(dyn Fn(usize, usize) + Sync)) -> Result<Opened, String> {
    let mut edit = super::read(path, None)?;
    let found = look(&edit.media, &Beside::of(path, folders), step);
    // Its files may say better how many frames there are in a second.
    if let Some(rate) = edit.report.guessed_rate.and_then(|guess| better(guess, &edit, &found)) {
        edit = super::read(path, Some(rate))?;
    }
    let project = project(edit, &found);
    project.project.validate().map_err(|e| e.join("\n"))?;
    Ok(project)
}

/// Where the files `media` are, and what they say.
fn look(media: &[Media], beside: &Beside, step: &(dyn Fn(usize, usize) + Sync)) -> Vec<Found> {
    let found: Vec<Option<PathBuf>> = media.iter().map(|m| beside.find(&m.path, &m.name)).collect();
    let files: Vec<Option<(PathBuf, Reading)>> = found.iter().map(|f| Some((f.clone()?, Reading::default()))).collect();
    let facts = facts_of(&files, step);
    found.into_iter().zip(facts).collect()
}

/// What each of these files says, read as the project does; `None`: there is none, or it cannot be read.
pub fn facts_of(files: &[Option<(PathBuf, Reading)>], step: &(dyn Fn(usize, usize) + Sync)) -> Vec<Option<Facts>> {
    let out: Vec<Mutex<Option<Facts>>> = files.iter().map(|_| Mutex::new(None)).collect();
    let (next, done) = (AtomicUsize::new(0), AtomicUsize::new(0));
    std::thread::scope(|s| {
        for _ in 0..std::thread::available_parallelism().map_or(4, |n| n.get().clamp(2, 8)).min(files.len()) {
            s.spawn(|| {
                loop {
                    let i = next.fetch_add(1, Ordering::Relaxed);
                    let Some(file) = files.get(i) else { break };
                    let facts = file.as_ref().and_then(|(f, reading)| rveg_media::probe_as(f, *reading).ok()).map(|i| Facts::of(&i));
                    *out[i].lock().unwrap_or_else(|e| e.into_inner()) = facts;
                    step(done.fetch_add(1, Ordering::Relaxed) + 1, files.len());
                }
            });
        }
    });
    out.into_iter().map(|facts| facts.into_inner().unwrap_or_else(|e| e.into_inner())).collect()
}

/// The rate of the videos of an edit whose own was guessed, if the numbers of its frames go nearly
/// that far: 23.976 for 24, 30 where few cuts are past the 24th frame.
fn better(guess: f64, edit: &Edit, found: &[Found]) -> Option<FrameRate> {
    let mut rates: HashMap<FrameRate, usize> = HashMap::new();
    let used = edit.sequences.iter().flat_map(|s| &s.video).flat_map(|t| &t.clips).filter_map(|c| if let Source::File(i) = c.source { found.get(i)?.1.as_ref()?.rate } else { None });
    used.for_each(|r| *rates.entry(r).or_default() += 1);
    let (rate, _) = rates.into_iter().max_by(|a, b| a.1.cmp(&b.1).then(b.0.fps().total_cmp(&a.0.fps())))?;
    let base = rate.fps().ceil();
    (base >= guess && guess > 0.6 * base).then_some(rate)
}

/// The project that `edit` describes, with its files where they were `found`.
pub fn project(edit: Edit, found: &[Found]) -> Opened {
    let mut report = edit.report.clone();
    let main = &edit.sequences[edit.main];
    let facts = |c: &Clip| if let Source::File(i) = c.source { found.get(i).and_then(|f| f.1.as_ref()) } else { None };
    // What the edit does not say is that of its first video.
    let first = || main.video.iter().rev().flat_map(|t| &t.clips).filter_map(facts).find(|f| f.size.is_some() && !f.still);
    let rate = main.rate.unwrap_or_else(|| {
        let rate = first().and_then(|f| f.rate).unwrap_or(FrameRate::FPS_30);
        report.guessed_rate = first().and_then(|f| f.rate).is_none().then(|| rate.fps());
        rate
    });
    let usual = first().and_then(|f| f.size).unwrap_or((1920, 1080));
    let size = |s: Option<(u32, u32)>| {
        let even = |x: u32| x.clamp(16, 16_384).next_multiple_of(2);
        s.map_or((even(usual.0), even(usual.1)), |(w, h)| (even(w), even(h)))
    };
    let (width, height) = size(main.size);
    let sample_rate = main.sample_rate.filter(|r| (8_000..=384_000).contains(r)).unwrap_or(ProjectSettings::default().sample_rate);
    let mut p = Project::new(ProjectSettings { width, height, frame_rate: rate, sample_rate, ..ProjectSettings::default() });
    let files: Vec<Id> = edit
        .media
        .iter()
        .enumerate()
        .map(|(i, m)| {
            let place = found.get(i).and_then(|f| f.0.clone());
            report.missing += usize::from(place.is_none());
            let path = place.unwrap_or_else(|| if m.path.as_os_str().is_empty() { PathBuf::from(&m.name) } else { m.path.clone() });
            p.add_media(&m.name, MediaSource::File { path })
        })
        .collect();
    let alone = edit.sequences.len() == 1;
    let sequences: Vec<Id> = if alone { Vec::new() } else { edit.sequences.iter().map(|s| p.add_media(&s.name, MediaSource::Timeline)).collect() };
    let cameras: Vec<Vec<Id>> = edit.sequences.iter().map(|s| s.video.iter().map(|_| p.new_id()).collect()).collect();
    for (i, s) in edit.sequences.iter().enumerate() {
        let out = size(s.size);
        let mut b = Builder { p: &mut p, report: &mut report, edit: &edit, found, files: &files, sequences: &sequences, cameras: &cameras, out, rate, drawn: HashMap::new(), groups: HashMap::new() };
        let (video, audio) = b.tracks(i);
        // Named by its number, it has no name: that is how the others are told of it.
        let named = |i: usize, label: &str| if label == (i + 1).to_string() { String::new() } else { label.to_owned() };
        let markers = s.markers.iter().enumerate().map(|(i, m)| Marker { id: p.new_id(), length: m.lasts.max(Time::ZERO), color: m.color, ..Marker::new(m.at, named(i, &m.label)) }).collect();
        if i == edit.main {
            (p.video_tracks, p.audio_tracks, p.markers) = (video, audio, markers);
            p.open_timeline = sequences.get(i).copied();
        } else {
            p.timelines.push(Shared::new(Timeline {
                media: sequences[i],
                width: out.0,
                height: out.1,
                motion_blur: None,
                video_tracks: video,
                audio_tracks: audio,
                buses: Vec::new(),
                video_output_fx: Vec::new(),
                video_output_grade: None,
                master_fx: Vec::new(),
                master_volume_db: 0.0.into(),
                show_master: false,
                loudness: None,
                markers,
                folders: Vec::new(),
            }));
        }
    }
    Opened { project: p, report }
}

struct Builder<'a> {
    p: &'a mut Project,
    report: &'a mut Report,
    edit: &'a Edit,
    found: &'a [Found],
    files: &'a [Id],
    sequences: &'a [Id],
    /// The tracks of the pictures of each sequence.
    cameras: &'a [Vec<Id>],
    out: (u32, u32),
    rate: FrameRate,
    /// The pictures drawn for this sequence: by their colors, and that of the adjustments.
    drawn: HashMap<Option<[u32; 4]>, Id>,
    groups: HashMap<u64, (Id, usize)>,
}

impl Builder<'_> {
    fn tracks(&mut self, sequence: usize) -> (Vec<VideoTrack>, Vec<AudioTrack>) {
        let s = &self.edit.sequences[sequence];
        for c in s.video.iter().chain(&s.audio).flat_map(|t| &t.clips) {
            if let Some(link) = c.link {
                let id = self.groups.get(&link).map(|g| g.0).unwrap_or_else(|| self.p.new_id());
                self.groups.entry(link).or_insert((id, 0)).1 += 1;
            }
        }
        // Those that are off are where they were, among the others. One that has another in its place is on
        // a track of its own, above.
        let parted = |t: &Track| {
            let (off, on): (Vec<Clip>, Vec<Clip>) = t.clips.iter().cloned().partition(|c| c.off);
            let mut here = in_turn(on);
            let holds = |a: &Clip, b: &Clip| a.start <= b.start && b.end() <= a.end();
            let (over, among): (Vec<Clip>, Vec<Clip>) = in_turn(off).into_iter().partition(|c| here.iter().any(|o| holds(o, c) || holds(c, o)));
            here.extend(among);
            here.sort_by_key(|c| c.start);
            [(over, true), (here, false)].into_iter().filter(|(clips, _)| !clips.is_empty()).collect::<Vec<_>>()
        };
        let called = |name: &str, usual: String, over: bool| {
            let name = if name.is_empty() { usual } else { name.to_owned() };
            if over { tr!("{track} (off)", track = name) } else { name }
        };
        let mut video = Vec::new();
        for (n, (t, id)) in s.video.iter().zip(&self.cameras[sequence]).enumerate() {
            let parts = parted(t);
            // A camera with nothing on it is a camera still.
            if parts.is_empty() {
                video.push(VideoTrack::new(*id, &called(&t.name, tr!("Video {n}", n = n + 1), false)));
            }
            for (clips, over) in parts {
                let own = if over { self.p.new_id() } else { *id };
                let mut track = VideoTrack::new(own, &called(&t.name, tr!("Video {n}", n = n + 1), over));
                (track.muted, track.opacity) = (t.muted, t.level.map_or(1.0, |l| l.clamp(0.0, 1.0)).into());
                track.events = clips.iter().map(|c| self.picture(c)).collect();
                video.push(track);
            }
        }
        let mut audio = Vec::new();
        for (n, t) in s.audio.iter().enumerate() {
            let pan = t.clips.first().map_or(Some(0.0), |c| Some(c.pan)).filter(|p| t.clips.iter().all(|c| c.pan == *p));
            if pan.is_none() {
                count(&mut self.report.effects, tr!("Pan"));
            }
            for (clips, over) in parted(t) {
                // The other channels of its clips, each on a track of its own.
                let mut beside: Vec<Vec<AudioEvent>> = Vec::new();
                for c in &clips {
                    for (k, e) in self.sounds(c).into_iter().enumerate() {
                        if beside.len() <= k {
                            beside.push(Vec::new());
                        }
                        beside[k].push(e);
                    }
                }
                for events in beside {
                    let mut track = AudioTrack::new(self.p.new_id(), &called(&t.name, tr!("Audio {n}", n = n + 1), over));
                    track.muted = t.muted;
                    track.volume_db = t.level.unwrap_or(0.0).clamp(SILENCE, LOUDEST).into();
                    track.pan = (t.pan + pan.unwrap_or(0.0)).clamp(-1.0, 1.0).into();
                    track.events = events;
                    audio.push(track);
                }
            }
        }
        if video.is_empty() {
            video.push(VideoTrack::new(self.p.new_id(), &tr!("Video {n}", n = 1)));
        }
        if audio.is_empty() {
            audio.push(AudioTrack::new(self.p.new_id(), &tr!("Audio {n}", n = 1)));
        }
        (video, audio)
    }

    fn group(&self, c: &Clip) -> Option<Id> {
        self.groups.get(&c.link?).filter(|g| g.1 > 1).map(|g| g.0)
    }

    fn facts(&self, c: &Clip) -> Option<&Facts> {
        if let Source::File(i) = c.source { self.found.get(i)?.1.as_ref() } else { None }
    }

    /// A picture of one color, the size of the frame; `None`: what is beneath, for its effects.
    fn solid(&mut self, color: Option<[f32; 4]>) -> Id {
        let key = color.map(|c| c.map(f32::to_bits));
        if let Some(id) = self.drawn.get(&key) {
            return *id;
        }
        let (name, generator) = match color {
            None => (tr!("Adjustment clip"), PluginRef::new(rveg_video::generator::ADJUSTMENT_ID, Default::default())),
            Some(c) => (if c[3] == 0.0 { tr!("Title") } else { tr!("Solid color") }, PluginRef::new("rveg.gen.solid", [("color".to_owned(), ParamValue::Color(c))].into())),
        };
        let id = self.p.add_media(name, MediaSource::VideoGenerator { generator, width: self.out.0, height: self.out.1 });
        self.drawn.insert(key, id);
        id
    }

    fn media(&mut self, c: &Clip) -> Id {
        match &c.source {
            Source::File(i) => self.files[*i],
            Source::Sequence(i) => self.sequences[*i],
            Source::Color(color) => self.solid(Some(*color)),
            Source::Titles(_) | Source::Unknown(_) => self.solid(Some([0.0; 4])),
            Source::Adjustment => self.solid(None),
        }
    }

    /// Where `c` starts in its media.
    fn take(&self, c: &Clip) -> Time {
        let Source::File(i) = c.source else { return c.take };
        let media = &self.edit.media[i];
        let Some(hour) = media.by_timecode else { return c.take };
        let facts = self.facts(c);
        let rate = facts.and_then(|f| f.rate).unwrap_or(self.rate);
        let code = facts.and_then(|f| f.timecode.as_deref()).and_then(|t| edl::start_of(t, rate)).unwrap_or_default();
        let inside = |t: &Time| *t >= Time::ZERO && facts.and_then(|f| f.length).is_none_or(|l| *t < l);
        // Without a word on it in the file, the hour is that of the tape.
        let of_hour = Time(c.take.0.rem_euclid(hour.0));
        // Nothing is known of a file that is not there.
        let told = facts.is_some().then_some(c.take - code);
        told.filter(inside).or(Some(of_hour).filter(inside)).unwrap_or(c.take.max(Time::ZERO))
    }

    fn picture(&mut self, c: &Clip) -> VideoEvent {
        let media = self.media(c);
        let (size, still) = match &c.source {
            Source::File(i) => {
                let facts = self.found.get(*i).and_then(|f| f.1.as_ref());
                (self.edit.media[*i].size.or(facts.and_then(|f| f.size)), facts.is_some_and(|f| f.still))
            }
            Source::Sequence(i) => (self.edit.sequences[*i].size, false),
            _ => (Some(self.out), true),
        };
        let mut e = VideoEvent::new(self.p.new_id(), media, c.start, c.length);
        (e.off, e.loop_media) = (c.off, c.looped);
        e.group = self.group(c);
        if let (Some(k), Source::Sequence(i)) = (c.camera, &c.source) {
            e.camera = self.cameras[*i].get(k).copied();
        }
        if !still {
            let (rate, velocity, backward) = pace(&c.pace);
            e.playback_rate = rate;
            e.velocity = velocity;
            e.take_offset = back(self.take(c), backward);
        }
        // A black that covers all has no place.
        let drawn = matches!(c.source, Source::Color(_) | Source::Titles(_) | Source::Unknown(_) | Source::Adjustment);
        if let Some(size) = size
            && !(drawn && c.framing.scale.is_empty() && c.framing.place.is_empty() && c.framing.turn.is_empty())
        {
            let larger = size.0 > self.out.0 || size.1 > self.out.1;
            let framing = if larger && c.framing.basis == Basis::Native && c.framing.is_plain() {
                self.report.fitted += 1;
                None
            } else {
                framed(&c.framing, size, self.out, c.length)
            };
            // The same picture in another size than the edit knew it.
            let real = self.facts(c).and_then(|f| f.size).map_or(1.0, |r| f64::from(r.0) / f64::from(size.0));
            e.pan_crop = framing.map(|mut f| {
                if real != 1.0 {
                    f.frame.each_value(|r| *r = r.scaled(real));
                }
                f
            });
        }
        if c.crop.iter().any(|k| k.iter().any(|k| k.1 != 0.0)) {
            e.fx.push(fcp7::cropped([0, 1, 2, 3].map(|side| ParamValue::Float(envelope(&c.crop[side], c.length, 0.0, |v| v.clamp(0.0, 100.0))))));
        }
        if let Source::Titles(titles) = &c.source {
            e.fx.extend(titles.iter().map(|t| title(t, self.out)));
        }
        e.fx.extend(c.fx.iter().cloned());
        e.opacity = envelope(&c.opacity, c.length, 1.0, |v| v.clamp(0.0, 1.0));
        e.blend = c.blend;
        let fade = |p: &Option<Passage>| p.as_ref().map(|p| (Fade::new(p.length.min(c.length), p.curve), p.look.clone())).unwrap_or((Fade::NONE, None));
        (e.fade_in, e.fade_in_transition) = fade(&c.fade_in);
        (e.fade_out, e.fade_out_transition) = fade(&c.fade_out);
        if let Some(p) = &c.into {
            (e.transition, e.transition_curve) = (p.look.clone(), p.curve);
        }
        e
    }

    /// The sounds of `c`: one, or one for each of the channels of its file that are apart.
    fn sounds(&mut self, c: &Clip) -> Vec<AudioEvent> {
        if !matches!(c.source, Source::File(_) | Source::Sequence(_)) {
            return Vec::new();
        }
        let mut streams = vec![0];
        let mut middle = false;
        match (self.facts(c).map(|f| f.sounds.clone()), c.channels) {
            (Some(sounds), _) if sounds.is_empty() => return Vec::new(),
            (Some(sounds), Some((first, n))) => {
                let of = |channel: usize| {
                    let mut before = 0;
                    sounds.iter().position(|s| {
                        before += s;
                        channel < before
                    })
                };
                streams = (first..first + n).filter_map(of).collect();
                streams.dedup();
                if streams.is_empty() {
                    streams.push(0);
                }
                middle = n == 1 && sounds[streams[0]] == 2;
            }
            // Counted by two, as most files have them.
            (None, Some((first, _))) if matches!(c.source, Source::File(_)) => streams = vec![first / 2],
            _ => {}
        }
        self.report.sides += usize::from(middle);
        let media = self.media(c);
        let take = self.take(c);
        let (gain_db, volume, fades) = volume(&c.gain, c.length);
        let mono = |stream: usize| self.facts(c).is_some_and(|f| f.sounds.get(stream) == Some(&1));
        let low: Vec<bool> = streams.iter().map(|s| self.edit.mono_low && matches!(c.source, Source::File(_)) && mono(*s)).collect();
        let make = |(stream, low): (usize, bool)| {
            let mut e = AudioEvent::new(self.p.new_id(), media, c.start, c.length);
            (e.stream, e.off, e.group) = (stream, c.off, self.group(c));
            let (rate, velocity, backward) = pace(&c.pace);
            (e.playback_rate, e.velocity, e.take_offset) = (rate, velocity, back(take, backward));
            (e.gain_db, e.volume) = (gain_db, volume.clone());
            if low {
                // To the hundredth: what was turned up for it, sent from here, is back where it was.
                let lower = |db: f32| ((db - MIDDLE_DB) * 100.0).round() / 100.0;
                e.gain_db = lower(gain_db);
                e.volume = e.volume.map(|v| Param::from_keys(v.keys().iter().map(|k| Keyframe { value: lower(k.value), ..*k })));
            }
            let fade = |p: &Option<Passage>, own: Option<Time>| p.as_ref().map(|p| Fade::new(p.length.min(c.length), p.curve)).or(own.map(|l| Fade::new(l, Curve::Linear))).unwrap_or(Fade::NONE);
            (e.fade_in, e.fade_out) = (fade(&c.fade_in, fades.0), fade(&c.fade_out, fades.1));
            if let Some(p) = &c.into {
                e.transition_curve = p.curve;
            }
            if middle {
                e.fx.push(PluginRef::new("rveg.stereo", [("width".to_owned(), 0.0.into())].into()));
            }
            e
        };
        streams.into_iter().zip(low).map(make).collect()
    }
}

/// The clips of a track in order. Two of them overlap for a transition, on purpose; otherwise the
/// one before is cut where the next one starts.
fn in_turn(mut clips: Vec<Clip>) -> Vec<Clip> {
    clips.retain(|c| c.length > Time::ZERO);
    clips.sort_by_key(|c| c.start);
    let mut out: Vec<Clip> = Vec::with_capacity(clips.len());
    for mut c in clips {
        // Hidden as a whole.
        while out.last().is_some_and(|last| last.start == c.start) {
            out.pop();
        }
        if let Some(last) = out.last_mut() {
            let over = last.end() - c.start;
            if over > Time::ZERO && c.into.is_none() {
                last.length = c.start - last.start;
            }
            // The fades that made the transition are now it.
            let over = (last.end() - c.start).max(Time::ZERO);
            let is_it = |p: &mut Passage| p.length > over + over.scale(0.05);
            if over > Time::ZERO {
                last.fade_out = last.fade_out.take_if(is_it);
                c.fade_in = c.fade_in.take_if(is_it);
            }
        }
        out.push(c);
    }
    out
}

/// Speed and velocity of a clip that goes at `pace`, and whether it starts backward.
fn pace(pace: &Pace) -> (f64, Option<Envelope<f64>>, bool) {
    // What the rate of a clip cannot do alone, its velocity does with it.
    match pace {
        Pace::Steady(s) if s.abs() > 1e-4 => {
            let speed = s.clamp(MIN_VELOCITY * MAX_RATE, MAX_VELOCITY * MAX_RATE);
            let rate = speed.abs().clamp(MIN_RATE, MAX_RATE);
            let velocity = speed / rate;
            (rate, ((velocity - 1.0).abs() > 1e-9).then(|| Envelope::constant(velocity)), speed < 0.0)
        }
        Pace::Steady(_) => (1.0, Some(Envelope::constant(0.0)), false),
        Pace::Changing(keys) => {
            // A velocity goes from −100 % to 1000 %: beyond, the whole clip is faster.
            let most = keys.iter().map(|k| (k.1 / MAX_VELOCITY).max(-k.1)).fold(1.0, f64::max).min(MAX_RATE);
            let backward = keys.first().is_some_and(|k| k.1 < 0.0);
            (most, Some(Envelope::from_keys(keys.iter().map(|(t, v, c)| Keyframe::new(*t, (v / most).clamp(MIN_VELOCITY, MAX_VELOCITY), *c)))), backward)
        }
    }
}

/// A clip that goes backward from the end of a picture shows that picture first, not the next one.
fn back(take: Time, backward: bool) -> Time {
    if backward { (take - Time(1000)).max(Time::ZERO) } else { take.max(Time::ZERO) }
}

/// The value of a setting at `t`.
pub(super) fn value<T: Copy>(keys: &Keys<T>, t: Time, usual: T, between: impl Fn(T, T, f64) -> T) -> T {
    let i = keys.partition_point(|k| k.0 <= t);
    match (i.checked_sub(1).map(|b| &keys[b]), keys.get(i)) {
        (Some(a), Some(b)) => between(a.1, b.1, a.2.shape((t - a.0).0 as f64 / (b.0 - a.0).0.max(1) as f64)),
        (Some(k), None) | (None, Some(k)) => k.1,
        (None, None) => usual,
    }
}

/// The points of a setting that are within a clip of `length`, and its value at its edges when it
/// moves there.
pub(super) fn within<T: Copy + PartialEq>(keys: &Keys<T>, length: Time, usual: T, between: impl Fn(T, T, f64) -> T + Copy) -> Keys<T> {
    let mut keys = keys.clone();
    keys.sort_by_key(|k| k.0);
    keys.dedup_by_key(|k| k.0);
    let mut cut: Vec<(Time, Curve)> = Vec::new();
    // What is left of a curve that starts before, or ends after.
    let ends: Vec<Time> = keys.iter().map(|k| k.0).collect();
    for (k, to) in keys.iter_mut().zip(ends.into_iter().skip(1)) {
        let part = |t: Time| (t - k.0).0 as f64 / (to - k.0).0.max(1) as f64;
        if k.0 < length && to > Time::ZERO && (k.0 < Time::ZERO || to > length) {
            cut.push((k.0, piece(k.2, part(Time::ZERO), part(length))));
        }
    }
    let left = |t: Time, usual: Curve| cut.iter().find(|c| c.0 == t).map_or(usual, |c| c.1);
    let before = keys.iter().rev().find(|k| k.0 < Time::ZERO).map(|k| left(k.0, k.2));
    let (moves_in, moves_out) = (before.is_some() && keys.iter().any(|k| k.0 > Time::ZERO), keys.iter().any(|k| k.0 > length) && keys.iter().any(|k| k.0 < length));
    let mut out: Keys<T> = keys.iter().copied().filter(|k| (Time::ZERO..=length).contains(&k.0)).map(|k| (k.0, k.1, left(k.0, k.2))).collect();
    if moves_in && out.first().is_none_or(|k| k.0 > Time::ZERO) {
        out.insert(0, (Time::ZERO, value(&keys, Time::ZERO, usual, between), before.unwrap_or_default()));
    }
    if moves_out && out.last().is_none_or(|k| k.0 < length) {
        out.push((length, value(&keys, length, usual, between), Curve::Linear));
    }
    // It moves before or after, not in it.
    if out.is_empty() && !keys.is_empty() {
        out.push((Time::ZERO, value(&keys, Time::ZERO, usual, between), Curve::Linear));
    }
    if out.iter().all(|k| k.1 == out[0].1) {
        out.truncate(1);
        out.iter_mut().for_each(|k| k.0 = Time::ZERO);
    }
    out
}

fn mixed(a: f32, b: f32, x: f64) -> f32 {
    a + (b - a) * x as f32
}

fn envelope(keys: &Keys<f32>, length: Time, usual: f32, bound: impl Fn(f32) -> f32) -> Param {
    let keys = within(keys, length, usual, mixed);
    if keys.is_empty() {
        return Param::constant(usual);
    }
    // Here, a handle is so much above its keyframe.
    let rise = |i: usize| keys.get(i + 1).map_or(0.0, |k| f64::from(bound(k.1) - bound(keys[i].1)));
    let own = |i: usize, c: Curve| if let Curve::Free(h) = c { Curve::Free(h.scaled(rise(i))) } else { c };
    Param::from_keys(keys.iter().enumerate().map(|(i, (t, v, c))| Keyframe::new(*t, bound(*v), own(i, *c))))
}

/// The bounds of a volume, in dB.
const SILENCE: f32 = -96.0;
const LOUDEST: f32 = 24.0;

fn decibels(level: f32) -> f32 {
    (20.0 * level.max(1e-6).log10()).clamp(SILENCE, LOUDEST)
}

/// The gain, the volume and the fades of a sound multiplied by `levels`. A rise from silence at its
/// start, a fall to it at its end, are fades.
fn volume(levels: &Keys<f32>, length: Time) -> (f32, Option<Param>, (Option<Time>, Option<Time>)) {
    const NONE: f32 = 0.002;
    let mut keys = within(levels, length, 1.0, mixed);
    let mut fades = (None, None);
    if keys.len() > 1 && keys[0].0 == Time::ZERO && keys[0].1 < NONE && keys[1].1 > 0.01 && keys[0].2 != Curve::Hold {
        fades.0 = Some(keys[1].0);
        keys.remove(0);
    }
    if let [.., a, b] = keys[..]
        && b.0 >= length - Time::from_millis(50)
        && b.1 < NONE
        && a.1 > 0.01
        && a.2 != Curve::Hold
        && fades.0.is_none_or(|f| f <= a.0)
    {
        fades.1 = Some(length - a.0);
        keys.pop();
    }
    let Some(first) = keys.first().copied() else { return (0.0, None, fades) };
    if keys.iter().all(|k| (k.1 - first.1).abs() < 1e-5) {
        return (decibels(first.1), None, fades);
    }
    let mut out = Vec::new();
    for (k, a) in keys.iter().enumerate() {
        let next = keys.get(k + 1);
        // Its curve is one of levels: the one that says it in decibels.
        if let (Curve::Free(_), Some(b)) = (a.2, next) {
            let times: Vec<Time> = (0..=60).map(|n| a.0 + (b.0 - a.0).scale(f64::from(n) / 60.0)).collect();
            let level = |t: Time| [f64::from(decibels((mixed(a.1, b.1, a.2.shape((t - a.0).0 as f64 / (b.0 - a.0).0.max(1) as f64))).max(NONE)))];
            let points = bent(&times, &[], level, |a, b| (a[0] - b[0]).abs() / 0.25);
            let last = points.len() - usize::from(points.len() > 1);
            out.extend(points.into_iter().take(last).map(|(t, [v], h)| Keyframe::new(t, v as f32, h.map_or(Curve::Linear, |h| Curve::Free(h[0])))));
            continue;
        }
        out.push(Keyframe::new(a.0, decibels(a.1), a.2));
        let Some(b) = next.filter(|_| a.2 != Curve::Hold) else { continue };
        // They move the level evenly, not its decibels: a point each time it is halved, or doubled.
        let (low, high) = (a.1.min(b.1), a.1.max(b.1));
        let mut points: Vec<f32> = (1..=7).map(|n| high / 2f32.powi(n)).take_while(|v| *v > low * 1.4 && *v > NONE).collect();
        if a.1 < b.1 {
            points.reverse();
        }
        for v in points {
            let x = f64::from((v - a.1) / (b.1 - a.1));
            out.push(Keyframe::new(a.0 + (b.0 - a.0).scale(x), decibels(v), Curve::Linear));
        }
    }
    (0.0, Some(Param::from_keys(out)), fades)
}

/// The frame of a picture of `src` pixels placed as `f` says in an output of `out`; `None`: whole,
/// in the middle, as a clip is without one.
fn framed(f: &Framing, src: (u32, u32), out: (u32, u32), length: Time) -> Option<PanCrop> {
    // As close as pictures ever are to look at a movement.
    let frame = Time::from_seconds(1.0 / 60.0);
    let (w, h) = (f64::from(out.0), f64::from(out.1));
    let (sw, sh) = (f64::from(src.0), f64::from(src.1));
    let two = |a: (f64, f64), b: (f64, f64), x: f64| (a.0 + (b.0 - a.0) * x, a.1 + (b.1 - a.1) * x);
    let one = |a: f64, b: f64, x: f64| a + (b - a) * x;
    let four = |a: [f64; 4], b: [f64; 4], x: f64| std::array::from_fn(|i| one(a[i], b[i], x));
    let part = within(&f.part, length, [0.0, 0.0, 1.0, 1.0], four);
    let (scale, place, turn, anchor) = (within(&f.scale, length, (1.0, 1.0), two), within(&f.place, length, (0.0, 0.0), two), within(&f.turn, length, 0.0, one), within(&f.anchor, length, (0.0, 0.0), two));
    let mut times: Vec<(Time, Curve)> = part.iter().map(|k| (k.0, k.2)).chain(scale.iter().map(|k| (k.0, k.2))).chain(place.iter().map(|k| (k.0, k.2))).chain(turn.iter().map(|k| (k.0, k.2))).chain(anchor.iter().map(|k| (k.0, k.2))).collect();
    times.sort_by_key(|t| t.0);
    times.dedup_by_key(|t| t.0);
    if times.is_empty() {
        times.push((Time::ZERO, Curve::Linear));
    }
    let seen = std::cell::Cell::new((false, false, false));
    let rect = |t: Time| {
        let (mut stretched, mut flips) = (seen.get().0, (seen.get().1, seen.get().2));
        let [l, u, r, d] = value(&part, t, [0.0, 0.0, 1.0, 1.0], four);
        let (pw, ph) = (((r - l) * sw).abs().max(1.0), ((d - u) * sh).abs().max(1.0));
        let base = match f.basis {
            Basis::Native => (w, h),
            Basis::Fit | Basis::Fill if (pw / ph > w / h) == (f.basis == Basis::Fit) => (pw, pw * h / w),
            _ => (ph * w / h, ph),
        };
        let (mut sx, mut sy) = value(&scale, t, (1.0, 1.0), two);
        flips = (flips.0 || sx < 0.0, flips.1 || sy < 0.0);
        (sx, sy) = (sx.abs().max(1e-4), sy.abs().max(1e-4));
        stretched |= (sx - sy).abs() > 1e-4 * sx.max(sy);
        seen.set((stretched, flips.0, flips.1));
        // Pixels of the output for one of the source.
        let own = w / base.0;
        let (kx, ky) = (own * sx, own * sy);
        let ((dx, dy), (ax, ay)) = (value(&place, t, (0.0, 0.0), two), value(&anchor, t, (0.0, 0.0), two));
        let ((dx, dy), (ax, ay)) = match f.unit {
            Unit::Sources => ((dx * sw, dy * sh), (ax * sw, ay * sh)),
            Unit::Pixels => ((dx, dy), (ax / own, ay / own)),
        };
        let angle = value(&turn, t, 0.0, one);
        let (sin, cos) = angle.to_radians().sin_cos();
        // Turned back, the way from its anchor to the center of the output.
        let (bx, by) = (dx * cos + dy * sin, -dx * sin + dy * cos);
        let (mx, my) = (sw * (l + r) / 2.0, sh * (u + d) / 2.0);
        CropRect { center_x: mx + ax - bx / kx, center_y: my + ay - by / ky, width: base.0 / sx, height: base.1 / sy, rotation: -angle }
    };
    // A picture that grows evenly is not a frame that shrinks evenly: between two points, what the other program showed.
    let mut found = Vec::new();
    for k in times.windows(2) {
        follow((k[0].0, rect(k[0].0)), (k[1].0, rect(k[1].0)), k[0].1, frame, &rect, &mut found);
    }
    let last = times[times.len() - 1];
    found.push((last.0, rect(last.0), last.1));
    let (stretched, flips) = (seen.get().0, (seen.get().1, seen.get().2));
    let keys: Vec<Keyframe<CropRect>> = found.into_iter().map(|(t, r, c)| Keyframe::new(t, r, c)).collect();
    let whole = CropRect::fit(src.0, src.1, w / h);
    let near = |a: f64, b: f64| (a - b).abs() < 0.02 + 1e-4 * b.abs();
    let same = |r: &CropRect| near(r.center_x, whole.center_x) && near(r.center_y, whole.center_y) && near(r.width, whole.width) && near(r.height, whole.height) && r.rotation == 0.0;
    if flips == (false, false) && keys.iter().all(|k| same(&k.value)) {
        return None;
    }
    let still = keys.len() == 1;
    Some(PanCrop { stretch_to_fill: stretched, flip_h: flips.0, flip_v: flips.1, still, ..PanCrop::new(Envelope::from_keys(keys)) })
}

/// The title effect of a text.
fn title(t: &Title, out: (u32, u32)) -> PluginRef {
    let family = t.font.clone().filter(|f| !f.is_empty()).unwrap_or_else(|| "Segoe UI".to_owned());
    let size = (100.0 * t.size).clamp(1.0, 60.0);
    let (mut x, mut y) = t.place;
    if t.by_line {
        let style = rveg_video::title::TextStyle { family: family.clone(), weight: t.weight, italic: t.italic, size: size / 100.0 * out.1 as f32, tracking: t.tracking, leading: t.leading, align: t.align };
        let l = rveg_video::title::layout(&t.text, &style);
        let wide = 100.0 * l.half[0] / out.0 as f32;
        x += [wide, 0.0, -wide][t.align.min(2) as usize];
        y -= l.glyphs.first().map_or(0.0, |g| 100.0 * g.y / out.1 as f32);
    }
    let params = [
        ("text", ParamValue::Text(t.text.clone())),
        ("font", ParamValue::Text(family)),
        ("size", size.into()),
        ("weight", ParamValue::Choice(u32::from((t.weight + 50) / 100).clamp(1, 9) - 1)),
        ("italic", t.italic.into()),
        ("tracking", (100.0 * t.tracking).clamp(-20.0, 100.0).into()),
        ("leading", (100.0 * t.leading).clamp(50.0, 300.0).into()),
        ("align", ParamValue::Choice(t.align.min(2))),
        ("color", t.color.into()),
        ("center_x", x.clamp(-50.0, 50.0).into()),
        ("center_y", y.clamp(-50.0, 50.0).into()),
    ];
    PluginRef::new(TITLE, params.into_iter().map(|(n, v)| (n.to_owned(), v)).collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::exchange::{Sequence, of_text};

    fn s(x: f64) -> Time {
        Time::from_seconds(x)
    }

    fn media(name: &str, size: (u32, u32)) -> Media {
        Media { name: name.to_owned(), path: PathBuf::from(format!("D:/{name}")), size: Some(size), ..Media::default() }
    }

    fn there(size: (u32, u32), sounds: &[usize]) -> Found {
        (Some(PathBuf::from("E:/there.mp4")), Some(Facts { size: Some(size), rate: Some(FrameRate::FPS_30), length: Some(s(60.0)), sounds: sounds.to_vec(), ..Facts::default() }))
    }

    fn edit(clips: Vec<Clip>, sounds: Vec<Clip>) -> Edit {
        let sequence = Sequence { size: Some((1920, 1080)), rate: Some(FrameRate::FPS_30), video: vec![Track { clips, ..Track::default() }], audio: vec![Track { clips: sounds, ..Track::default() }], ..Sequence::default() };
        Edit { sequences: vec![sequence], media: vec![media("a.mp4", (1280, 720))], ..Edit::default() }
    }

    fn made(edit: Edit) -> Opened {
        let found: Vec<Found> = edit.media.iter().map(|m| there(m.size.unwrap(), &[2])).collect();
        let opened = project(edit, &found);
        opened.project.validate().expect("a sound project");
        opened
    }

    fn clip(start: f64, length: f64) -> Clip {
        Clip::new("a", Source::File(0), s(start), s(length))
    }

    /// Where a point of the output comes from in the source.
    fn from(r: &CropRect, out: (f64, f64), x: f64, y: f64) -> (f64, f64) {
        let (dx, dy) = ((x / out.0 - 0.5) * r.width, (y / out.1 - 0.5) * r.height);
        let (sin, cos) = r.rotation.to_radians().sin_cos();
        (r.center_x + dx * cos - dy * sin, r.center_y + dx * sin + dy * cos)
    }

    #[test]
    fn a_framing_puts_the_picture_where_the_other_program_did() {
        let out = (1920.0, 1080.0);
        let rect = |f: &Framing, src: (u32, u32)| framed(f, src, (1920, 1080), s(5.0)).map(|p| p.frame.keys()[0].value);
        // Fitted, whatever its size: as a clip is by itself.
        assert_eq!(rect(&Framing::new(Basis::Fit), (1280, 720)), None);
        assert_eq!(rect(&Framing::new(Basis::Native), (1920, 1080)), None);
        // Pixel for pixel: the middle of the picture in the middle of the frame, 1280 of its pixels in 1280.
        let r = rect(&Framing::new(Basis::Native), (1280, 720)).unwrap();
        let near = |a: (f64, f64), b: (f64, f64)| (a.0 - b.0).abs() < 1e-6 && (a.1 - b.1).abs() < 1e-6;
        assert!(near(from(&r, out, 960.0, 540.0), (640.0, 360.0)) && near(from(&r, out, 320.0, 180.0), (0.0, 0.0)));
        // 200 pixels to the right and 100 down, twice as big: its middle is there.
        let f = Framing { scale: vec![(Time::ZERO, (2.0, 2.0), Curve::Linear)], place: vec![(Time::ZERO, (200.0, 100.0), Curve::Linear)], ..Framing::new(Basis::Native) };
        let r = rect(&f, (1280, 720)).unwrap();
        assert!(near(from(&r, out, 1160.0, 640.0), (640.0, 360.0)) && near(from(&r, out, 1160.0 + 20.0, 640.0), (650.0, 360.0)));
        // A quarter turn clockwise, moved: what is above its middle goes to the right.
        let f = Framing { turn: vec![(Time::ZERO, 90.0, Curve::Linear)], place: vec![(Time::ZERO, (200.0, 0.0), Curve::Linear)], ..Framing::new(Basis::Native) };
        let r = rect(&f, (1280, 720)).unwrap();
        assert!(near(from(&r, out, 1160.0, 540.0), (640.0, 360.0)) && near(from(&r, out, 1260.0, 540.0), (640.0, 260.0)), "{r:?}");
        // Turned around another point than its middle: that point stays where the place says.
        let f = Framing { turn: vec![(Time::ZERO, 90.0, Curve::Linear)], anchor: vec![(Time::ZERO, (100.0, 0.0), Curve::Linear)], ..Framing::new(Basis::Native) };
        assert!(near(from(&rect(&f, (1280, 720)).unwrap(), out, 960.0, 540.0), (740.0, 360.0)));
        // In parts of its own size.
        let f = Framing { unit: Unit::Sources, place: vec![(Time::ZERO, (0.5, 0.0), Curve::Linear)], ..Framing::new(Basis::Native) };
        assert!(near(from(&rect(&f, (1280, 720)).unwrap(), out, 960.0 + 640.0, 540.0), (640.0, 360.0)));
        // Filled: nothing is seen beside a square one.
        let r = rect(&Framing::new(Basis::Fill), (1000, 1000)).unwrap();
        assert!(near(from(&r, out, 0.0, 540.0), (0.0, 500.0)));
    }

    #[test]
    fn a_picture_larger_than_the_frame_is_shown_whole_and_it_is_said() {
        let mut e = edit(vec![clip(0.0, 5.0)], vec![]);
        e.sequences[0].video[0].clips[0].framing = Framing::new(Basis::Native);
        e.media[0].size = Some((3840, 2160));
        let o = made(e);
        assert_eq!((o.report.fitted, o.project.video_tracks[0].events[0].pan_crop.is_none()), (1, true));
    }

    #[test]
    fn paces_become_speeds_and_velocities_within_their_bounds() {
        assert_eq!(pace(&Pace::Steady(2.0)), (2.0, None, false));
        assert_eq!(pace(&Pace::Steady(-0.5)), (0.5, Some(Envelope::constant(-1.0)), true));
        assert_eq!(pace(&Pace::Steady(0.0)), (1.0, Some(Envelope::constant(0.0)), false));
        // Twenty times as fast: beyond what a velocity can do.
        let (rate, velocity, _) = pace(&Pace::Changing(vec![(s(0.0), 1.0, Curve::Linear), (s(1.0), 20.0, Curve::Linear)]));
        let v = velocity.unwrap();
        assert!((rate - 2.0).abs() < 1e-9 && (v.keys()[1].value - MAX_VELOCITY).abs() < 1e-9 && (v.keys()[0].value - 0.5).abs() < 1e-9);
    }

    #[test]
    fn volumes_keep_their_shape_and_fades_are_fades() {
        let key = |t: f64, v: f32| (s(t), v, Curve::Linear);
        assert_eq!(volume(&vec![], s(5.0)), (0.0, None, (None, None)));
        let (gain, none, _) = volume(&vec![key(0.0, 0.5)], s(5.0));
        assert!((gain + 6.02).abs() < 0.01 && none.is_none());
        // From silence, then to silence.
        let (gain, none, fades) = volume(&vec![key(0.0, 0.0), key(1.0, 1.0), key(4.0, 1.0), key(5.0, 0.0)], s(5.0));
        assert_eq!((gain, none, fades), (0.0, None, (Some(s(1.0)), Some(s(1.0)))));
        // A line of levels is not a line of decibels: half way, it is still within half a decibel.
        let (_, v, _) = volume(&vec![key(1.0, 1.0), key(3.0, 0.1)], s(5.0));
        let v = v.unwrap();
        for (t, level) in [(1.0, 1.0f32), (1.5, 0.775), (2.0, 0.55), (2.5, 0.325), (3.0, 0.1), (4.0, 0.1)] {
            assert!((v.value_at(s(t)) - 20.0 * level.log10()).abs() < 0.8, "{t}: {}", v.value_at(s(t)));
        }
    }

    #[test]
    fn a_whole_edit_becomes_a_project() {
        let mut over = clip(4.0, 5.0);
        over.into = Some(Passage { length: s(1.0), look: None, curve: Curve::Linear });
        over.fade_in = over.into.clone();
        over.link = Some(1);
        let first = Clip { link: Some(7), take: s(2.0), ..clip(0.0, 5.0) };
        let off = Clip { off: true, ..clip(4.5, 2.0) };
        let title = Title { text: "Hi".to_owned(), size: 0.1, align: 1, color: [1.0; 4], ..Title::default() };
        let words = Clip::new("t", Source::Titles(vec![title]), s(10.0), s(2.0));
        let sound = Clip { link: Some(1), channels: Some((0, 1)), ..clip(4.0, 5.0) };
        let o = made(edit(vec![first, over, off, words], vec![sound]));
        let p = &o.project;
        // The one that is off, in the place of another one, is on a track of its own.
        assert_eq!(p.video_tracks.iter().map(|t| (t.muted, t.events.iter().map(|e| e.off).collect())).collect::<Vec<_>>(), [(false, vec![true]), (false, vec![false; 3])]);
        let [a, b, t] = &p.video_tracks[1].events[..] else { panic!() };
        assert_eq!((a.take_offset, a.end(), b.start, b.fade_in.length), (s(2.0), s(5.0), s(4.0), Time::ZERO));
        // A group of one is none.
        assert!(a.group.is_none() && b.group.is_some() && b.group == p.audio_tracks[0].events[0].group);
        assert_eq!((t.fx[0].plugin.as_str(), t.fx[0].params.get("text")), (TITLE, Some(&ParamValue::Text("Hi".to_owned()))));
        // One side of a stereo sound: in the middle.
        assert_eq!((p.audio_tracks[0].events[0].fx[0].plugin.as_str(), o.report.sides), ("rveg.stereo", 1));
        assert_eq!(p.media[0].source, MediaSource::File { path: PathBuf::from("E:/there.mp4") });
    }

    #[test]
    fn sequences_become_timelines_and_cameras_are_their_tracks() {
        let camera = |k: usize| Track { name: format!("Camera {k}"), clips: vec![clip(0.0, 20.0)], ..Track::default() };
        let mut e = edit(vec![Clip { camera: Some(1), take: s(3.0), ..Clip::new("c", Source::Sequence(1), s(0.0), s(5.0)) }], vec![]);
        e.sequences.push(Sequence { name: "Cameras".to_owned(), size: Some((1280, 720)), video: vec![camera(0), Track::default(), camera(2)], inner: true, ..Sequence::default() });
        let o = made(e);
        let p = &o.project;
        let t = &p.timelines[0];
        // One that shows nothing is there still: they are counted.
        assert_eq!((p.timelines.len(), t.width, t.video_tracks.len()), (1, 1280, 3));
        assert_eq!(p.video_tracks[0].events[0].camera, Some(t.video_tracks[1].id));
        assert!(p.open_timeline.is_some());
    }

    #[test]
    fn a_list_takes_its_times_from_the_timecodes_of_its_files() {
        let text = "1 AX V C 10:00:05:00 10:00:07:00 01:00:00:00 01:00:02:00\n* FROM CLIP NAME: a.mov\n2 AX V C 01:00:03:00 01:00:04:00 01:00:02:00 01:00:03:00\n* FROM CLIP NAME: b.mov\n3 AX V C 00:00:09:00 00:00:10:12 01:00:03:00 01:00:04:12\n* FROM CLIP NAME: gone.mov\n";
        let e = of_text(text, "x", None).unwrap();
        let facts = |code: Option<&str>| Facts { size: Some((1920, 1080)), rate: Some(FrameRate::FPS_23_976), length: Some(s(30.0)), timecode: code.map(str::to_owned), ..Facts::default() };
        let found: Vec<Found> = vec![(Some("a.mov".into()), Some(facts(Some("10:00:00:00")))), (Some("b.mov".into()), Some(facts(None))), (None, None)];
        // It counts by 24, its files are at 23.976: so is it.
        assert_eq!(better(24.0, &e, &found), Some(FrameRate::FPS_23_976));
        let e = of_text(text, "x", Some(FrameRate::FPS_23_976)).unwrap();
        let o = project(e, &found);
        o.project.validate().unwrap();
        let takes: Vec<i64> = o.project.video_tracks[0].events.iter().map(|e| FrameRate::FPS_23_976.frame_at(e.take_offset + Time(10))).collect();
        assert_eq!(takes, [5 * 24, 3 * 24, 9 * 24]);
        assert_eq!((o.report.missing, o.report.guessed_rate, o.project.settings.frame_rate), (1, None, FrameRate::FPS_23_976));
    }
}
