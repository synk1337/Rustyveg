//! A timeline seen and heard from another one.
//!
//! [`Nested`] is what a timeline is made of once it is put away: a project of its own and the media
//! it shows. Rendering goes through it: the graph of a frame holds that of the timelines inside it,
//! on whichever engine renders, and a clip of a timeline is as sharp and as smooth as what is on it.
//! What reads the pictures of a media one by one, and what plays its sound, sees it as an ordinary
//! source.

use std::collections::{HashSet, VecDeque};
use std::fmt;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::sync::{Arc, Mutex, PoisonError};

use rveg_audio::{AudioBuffer, AudioSource};
use rveg_core::{FrameRate, Time};
use rveg_video::{Frame, VideoSource};

use crate::cameras::{self, Camera};
use crate::duck;
use crate::model::{Id, MediaItem, Project, Shared, Timeline};
use crate::render_audio::{AudioRenderer, BLOCK};
use crate::render_video::{Copies, is_at_hand, picture_of};
use crate::runtime::Runtime;
use crate::timelines::{DEEPEST, Tracks};

/// A timeline that is not open, ready to be rendered.
#[derive(Debug)]
pub struct Nested {
    content: Shared<Timeline>,
    project: Arc<Project>,
    rt: Runtime,
    print: u64,
    /// How many timelines there are one inside another, from this one.
    depth: usize,
    sound: Option<Arc<TimelineSound>>,
    cameras: Vec<Camera>,
}

/// What rendering needs to know of a media, without what is only for the editor: when someone speaks in it, if
/// something `ducks`.
fn bare(p: &Project, m: &MediaItem, ducks: bool) -> MediaItem {
    MediaItem { talk: if ducks { duck::known_inside(p, m.id) } else { Vec::new() }, sounds: m.sounds.clone(), crosses: m.crosses.clone(), filmings: m.filmings.clone(), cutouts: m.cutouts.clone(), reading: m.reading, ..MediaItem::new(m.id, &m.name, m.source.clone()) }
}

/// Whether something goes down on a timeline while someone speaks.
fn ducks(t: &Timeline) -> bool {
    t.audio_tracks.iter().map(|t| &t.duck).chain(t.buses.iter().map(|b| &b.duck)).any(|d| d.as_ref().is_some_and(|d| d.on))
}

impl Nested {
    /// Timeline `content` of `project`; its media come with [`Nested::with`].
    pub(crate) fn new(project: &Project, content: Shared<Timeline>, rt: Runtime) -> Nested {
        let shown: HashSet<Id> = Tracks { media: None, video: &content.video_tracks, audio: &content.audio_tracks }.plays().collect();
        let media = project.media.iter().filter(|m| shown.contains(&m.id)).map(|m| bare(project, m, ducks(&content))).collect();
        // Inside another one, it sounds as it was mixed.
        let project = Arc::new(Project { loudness: None, ..project.alone(&content, media) });
        Nested::made(content, project, rt)
    }

    fn made(content: Shared<Timeline>, project: Arc<Project>, rt: Runtime) -> Nested {
        let mut print = DefaultHasher::new();
        serde_json::to_string(&*project).unwrap_or_default().hash(&mut print);
        let mut media: Vec<Id> = rt.known().collect();
        media.sort_unstable();
        media.iter().for_each(|id| (id, rt.picture_print(*id)).hash(&mut print));
        let depth = 1 + media.iter().filter_map(|id| rt.nested_depth(*id)).max().unwrap_or(0);
        let sound = project.audio_tracks.iter().any(|t| !t.events.is_empty()).then(|| Arc::new(TimelineSound::new(project.clone(), rt.clone())));
        let cameras = cameras::of(&project, &rt);
        Nested { content, project, rt, print: print.finish(), depth, sound, cameras }
    }

    /// The same timeline with its media as they are in `rt`.
    pub(crate) fn with(&self, rt: Runtime) -> Nested {
        Nested::made(self.content.clone(), self.project.clone(), rt)
    }

    /// Whether it is still what timeline `content` of `project` shows, but for its media.
    pub(crate) fn still(&self, project: &Project, content: &Shared<Timeline>) -> bool {
        let (ours, theirs) = (&self.project.settings, &project.settings);
        let same = (ours.frame_rate, ours.sample_rate, ours.channels, ours.hdr) == (theirs.frame_rate, theirs.sample_rate, theirs.channels, theirs.hdr);
        let known = |m: &MediaItem| project.media_item(m.id).is_some_and(|now| (&now.source, &now.sounds, &now.crosses, &now.cutouts, &now.name) == (&m.source, &m.sounds, &m.crosses, &m.cutouts, &m.name));
        let voices = |m: &MediaItem| duck::known_inside(project, m.id).iter().map(|t| (t.stream, &*t.parts)).eq(m.talk.iter().map(|t| (t.stream, &*t.parts)));
        same && self.content == *content && self.project.media.iter().all(known) && (!ducks(content) || self.project.media.iter().all(voices))
    }

    /// The timeline alone, as if it were a project.
    pub fn project(&self) -> &Project {
        &self.project
    }

    /// Its media.
    pub fn rt(&self) -> &Runtime {
        &self.rt
    }

    pub(crate) fn media(&self) -> impl Iterator<Item = Id> + '_ {
        self.project.media.iter().map(|m| m.id)
    }

    /// The same number: the same pictures.
    pub(crate) fn print(&self) -> u64 {
        self.print
    }

    pub(crate) fn depth(&self) -> usize {
        self.depth
    }

    /// So many timelines one inside another that rendering would not end.
    pub(crate) fn is_too_deep(&self) -> bool {
        self.depth > DEEPEST
    }

    /// How long it lasts: a frame at least.
    pub fn length(&self) -> Time {
        self.project.duration().max(self.project.settings.frame_rate.frame_duration())
    }

    /// Its cameras, from the top track down.
    pub fn cameras(&self) -> &[Camera] {
        &self.cameras
    }

    /// Camera `wanted`, if there is still one.
    pub(crate) fn camera(&self, wanted: Option<Id>) -> Option<Id> {
        wanted.filter(|id| self.cameras.iter().any(|c| c.track == *id))
    }

    /// As the picture of a media; `None`: there is only sound on it.
    pub(crate) fn picture(self: &Arc<Nested>) -> Option<Arc<dyn VideoSource>> {
        let shows = self.sound.is_none() || self.project.video_tracks.iter().any(|t| !t.events.is_empty());
        shows.then(|| self.seen_by(None))
    }

    /// The same from one of its cameras.
    pub(crate) fn seen_by(self: &Arc<Nested>, camera: Option<Id>) -> Arc<dyn VideoSource> {
        Arc::new(TimelinePicture { of: self.clone(), camera })
    }

    pub(crate) fn sound(&self) -> Option<Arc<dyn AudioSource>> {
        self.sound.clone().map(|s| s as Arc<dyn AudioSource>)
    }
}

/// A timeline as the picture of a media, computed on the CPU.
#[derive(Debug)]
struct TimelinePicture {
    of: Arc<Nested>,
    camera: Option<Id>,
}

/// How much larger than its own size a timeline is computed, at most: a clip of it that is zoomed in
/// shows the pixels of what is on it.
const LARGEST: f64 = 2.0;

impl TimelinePicture {
    fn at(&self, index: i64) -> Time {
        self.frame_rate().time_of_frame(index)
    }
}

impl VideoSource for TimelinePicture {
    fn size(&self) -> (u32, u32) {
        let s = &self.of.project.settings;
        (s.width, s.height)
    }

    fn frame_rate(&self) -> FrameRate {
        self.of.project.settings.frame_rate
    }

    fn duration(&self) -> Option<Time> {
        Some(self.of.length())
    }

    fn is_continuous(&self) -> bool {
        true
    }

    fn any_size(&self) -> bool {
        true
    }

    fn frame(&self, index: i64) -> Frame {
        self.frame_for(index, self.size(), false)
    }

    fn frame_for(&self, index: i64, size: (u32, u32), copy: bool) -> Frame {
        let size = (size.0.max(2), size.1.max(2));
        picture_of(&self.of, self.camera, self.at(index), size, if copy { Copies::Any } else { Copies::Never }, false)
    }

    /// By eighths of its size, so that a slow zoom does not make it another one each time.
    fn read_size(&self, needed: (u32, u32)) -> (u32, u32) {
        let (w, h) = self.size();
        let k = (f64::from(needed.0) / f64::from(w)).max(f64::from(needed.1) / f64::from(h));
        let k = ((k * 8.0 - 1e-6).ceil() / 8.0).clamp(0.125, LARGEST);
        [w, h].map(|n| ((f64::from(n) * k).round() as u32).max(2)).into()
    }

    fn at_hand(&self, index: i64, size: (u32, u32)) -> bool {
        is_at_hand(&self.of, self.camera, self.at(index), size)
    }

    fn thumbnail(&self, index: i64, width: u32, height: u32) -> Frame {
        picture_of(&self.of, self.camera, self.at(index), (width.max(2), height.max(2)), Copies::Any, true)
    }
}

/// Samples computed together, and kept: a whole number of blocks.
const CHUNK: usize = 16 * BLOCK;
/// How many of them are kept: about twenty seconds.
const KEPT: usize = 128;
/// How far before what is asked for the effects start (chunks): a reverb is then under way.
const LEAD: i64 = 24;

/// A rendering of the sound, where it stopped.
struct Head {
    renderer: AudioRenderer,
    next: i64,
}

#[derive(Default)]
struct Rendered {
    /// Those that play the timeline at different places, the last used at the end.
    heads: Vec<Head>,
    chunks: VecDeque<(i64, Arc<AudioBuffer>)>,
}

/// A timeline as the sound of a media.
struct TimelineSound {
    project: Arc<Project>,
    rt: Runtime,
    rendered: Mutex<Rendered>,
    /// What is heard depends on what came before.
    remembers: bool,
}

impl fmt::Debug for TimelineSound {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "TimelineSound({:?})", self.project.duration())
    }
}

impl TimelineSound {
    fn new(project: Arc<Project>, rt: Runtime) -> TimelineSound {
        let events = || project.audio_tracks.iter().flat_map(|t| &t.events);
        let nested = |id: Id| rt.nested_depth(id).is_some();
        let remembers = !project.master_fx.is_empty() || project.audio_tracks.iter().any(|t| !t.fx.is_empty()) || project.buses.iter().any(|b| !b.fx.is_empty()) || events().any(|e| !e.fx.is_empty() || !e.at_own_speed() || !e.shift().is_none() || nested(e.media));
        TimelineSound { project, rt, rendered: Mutex::default(), remembers }
    }

    fn chunk(&self, index: i64) -> Arc<AudioBuffer> {
        let lock = || self.rendered.lock().unwrap_or_else(PoisonError::into_inner);
        let mut head = {
            let mut r = lock();
            if let Some(i) = r.chunks.iter().position(|(k, _)| *k == index) {
                return r.chunks[i].1.clone();
            }
            // The one that comes there next; otherwise a new one, or the one unused for longest.
            match r.heads.iter().position(|h| h.next == index) {
                Some(i) => r.heads.remove(i),
                None if r.heads.len() < 3 => Head { renderer: AudioRenderer::new(), next: i64::MIN },
                None => r.heads.remove(0),
            }
        };
        let mut from = index;
        if head.next != index {
            head.renderer.reset();
            from = if self.remembers { (index - LEAD).max(index.min(0)) } else { index };
        }
        // Without the lock: another one may read elsewhere meanwhile.
        let channels = self.project.settings.channels;
        let (mut block, mut out) = (AudioBuffer::new(channels, BLOCK), AudioBuffer::new(channels, CHUNK));
        for k in from..=index {
            for b in 0..CHUNK / BLOCK {
                head.renderer.render(&self.project, &self.rt, k * CHUNK as i64 + (b * BLOCK) as i64, &mut block);
                if k == index {
                    out.write_at(b * BLOCK, &block);
                }
            }
        }
        head.next = index + 1;
        let out = Arc::new(out);
        let mut r = lock();
        r.heads.push(head);
        r.chunks.push_back((index, out.clone()));
        while r.chunks.len() > KEPT {
            r.chunks.pop_front();
        }
        out
    }
}

impl AudioSource for TimelineSound {
    fn sample_rate(&self) -> u32 {
        self.project.settings.sample_rate
    }

    fn channels(&self) -> usize {
        self.project.settings.channels
    }

    fn duration(&self) -> Option<Time> {
        Some(self.project.duration())
    }

    fn read(&self, start: i64, out: &mut AudioBuffer) {
        out.clear();
        let (n, size) = (out.frames() as i64, CHUNK as i64);
        let last = self.project.duration().to_samples(self.sample_rate());
        let (from, to) = (start.max(0), (start + n).min(last));
        let mut at = from;
        while at < to {
            let index = at.div_euclid(size);
            let end = ((index + 1) * size).min(to);
            let chunk = self.chunk(index);
            for ch in 0..out.channels().min(chunk.channels()) {
                let source = &chunk.channel(ch)[(at - index * size) as usize..(end - index * size) as usize];
                out.channel_mut(ch)[(at - start) as usize..(end - start) as usize].copy_from_slice(source);
            }
            at = end;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::edit;
    use crate::model::{MediaSource, MotionBlur, Resample, VideoEvent};
    use crate::render_audio::render_audio;
    use crate::render_video::{Node, Quality, plan_at, render_frame};
    use crate::timelines;
    use rveg_core::params::values;
    use rveg_core::{Envelope, PluginRef};
    use rveg_video::Rgba;

    fn s(x: f64) -> Time {
        Time::from_seconds(x)
    }

    /// The layers of a frame, if it is a stack.
    fn layers(p: &Project, rt: &Runtime, at: f64) -> Vec<Node> {
        match plan_at(p, rt, s(at), Quality::FULL) {
            Node::Stack { layers, .. } => layers.into_iter().map(|l| l.0).collect(),
            _ => Vec::new(),
        }
    }

    #[test]
    fn a_timeline_shown_as_it_is_costs_nothing_more() {
        let mut p = crate::demo::build();
        let rt = Runtime::for_project(&p);
        let (at, n) = (2.0, layers(&p, &rt, 2.0).len());
        let flat = crate::render_video::render_at(&p, &rt, s(at), Quality::preview(0.25));
        let ids: Vec<Id> = p.video_tracks.iter().flat_map(|t| &t.events).map(|e| e.id).collect();
        timelines::nest(&mut p, &ids, "All").unwrap();
        let rt = Runtime::for_project(&p);
        // Its layers are those of the frame, without a picture of its own between them.
        let inside = layers(&p, &rt, at);
        assert!(n > 0 && inside.len() == n && !inside.iter().any(|l| matches!(l, Node::Stack { .. })), "{} for {n}", inside.len());
        assert_eq!(crate::render_video::render_at(&p, &rt, s(at), Quality::preview(0.25)), flat);
        // Smaller, it is one.
        let clip = p.video_tracks.iter_mut().find_map(|t| t.events.first_mut()).unwrap();
        clip.opacity = Envelope::constant(0.5);
        assert_eq!(layers(&p, &rt, at).len(), 1);
    }

    /// A number that grows at 240 pictures per second.
    #[derive(Debug)]
    struct Fast;
    impl VideoSource for Fast {
        fn size(&self) -> (u32, u32) {
            (64, 36)
        }
        fn frame_rate(&self) -> FrameRate {
            FrameRate { num: 240, den: 1 }
        }
        fn duration(&self) -> Option<Time> {
            Some(s(10.0))
        }
        fn frame(&self, index: i64) -> Frame {
            Frame::filled(64, 36, Rgba::rgb(index as f32 / 1000.0, 0.0, 0.0))
        }
    }

    /// A project of 64 × 36 at 30 pictures per second whose media is [`Fast`], and that media.
    fn fast() -> (Project, Runtime, Id) {
        let mut p = Project::default();
        (p.settings.width, p.settings.height, p.settings.motion_blur) = (64, 36, None);
        let media = p.add_media("fast", MediaSource::File { path: "Z:/nowhere/fast.mp4".into() });
        let mut rt = Runtime::for_project(&p);
        rt.set_video(media, Arc::new(Fast));
        (p, rt, media)
    }

    fn red(p: &Project, rt: &Runtime, frame: i64) -> f32 {
        render_frame(p, rt, frame, Quality::FULL).pixels()[64 * 18 + 32].r
    }

    #[test]
    fn slowed_down_it_shows_every_picture_of_what_is_on_it() {
        let (mut p, mut rt, media) = fast();
        p.add_video_track("V");
        let id = p.new_id();
        p.video_tracks[0].add(VideoEvent::new(id, media, Time::ZERO, s(4.0)));
        let made = timelines::nest(&mut p, &[id], "Slow").unwrap();
        rt.sync(&p);
        assert!((red(&p, &rt, 10) - 80.0 / 1000.0).abs() < 1e-4, "at its own speed, the same picture");
        // Eight times slower: a new one of the 240 at each frame, as if the file itself were slowed.
        edit::video_event_mut(&mut p, made.clips[0]).unwrap().playback_rate = 0.125;
        rt.sync(&p);
        let shown: Vec<i32> = (24..32).map(|f| (red(&p, &rt, f) * 1000.0).round() as i32).collect();
        assert_eq!(shown, (24..32).collect::<Vec<_>>());
        // Blended, it is what is between two of its own frames.
        edit::video_event_mut(&mut p, made.clips[0]).unwrap().resample = Resample::Blend;
        let half = red(&p, &rt, 28) * 1000.0;
        assert!((half - 28.0).abs() < 0.6, "{half}");
        // Backwards, and past its end: nothing, not its beginning again.
        let e = edit::video_event_mut(&mut p, made.clips[0]).unwrap();
        (e.resample, e.playback_rate, e.take_offset) = (Resample::Nearest, 1.0, s(1.0));
        e.velocity = Some(Envelope::constant(-1.0));
        assert_eq!((red(&p, &rt, 15) * 1000.0).round(), 120.0);
        let e = edit::video_event_mut(&mut p, made.clips[0]).unwrap();
        (e.velocity, e.take_offset) = (None, s(3.0));
        assert!(red(&p, &rt, 20) > 0.5 && red(&p, &rt, 40) == 0.0);
    }

    #[test]
    fn slowed_down_the_missing_pictures_of_what_is_on_it_are_made_from_the_media() {
        let (mut p, mut rt, media) = fast();
        p.add_video_track("V");
        let id = p.new_id();
        p.video_tracks[0].add(VideoEvent::new(id, media, Time::ZERO, s(8.0)));
        let made = timelines::nest(&mut p, &[id], "Slow").unwrap();
        // The numbers of the media shown one after the other, at 240 a second in a project at 30.
        let mut numbers = |rate: f64, inside: f64, resample: Resample| -> (Vec<f32>, bool) {
            let e = edit::video_event_mut(&mut p, made.clips[0]).unwrap();
            (e.playback_rate, e.resample) = (rate, resample);
            let timeline = p.timelines.iter_mut().find(|t| t.media == made.timeline).unwrap();
            timeline.make_mut().video_tracks[0].events[0].playback_rate = inside;
            rt.sync(&p);
            // And whether there is something to smooth, by the videos on it too.
            let repeats = crate::render_video::repeats_frames(&rt, edit::video_event(&p, made.clips[0]).unwrap(), 30.0);
            ((24..48).map(|f| red(&p, &rt, f) * 1000.0).collect(), repeats)
        };
        let whole = |all: &[f32]| all.iter().all(|n| (n - n.round()).abs() < 0.005);
        // Enough of them down to an eighth of the speed, whichever of the two slows it down.
        for (rate, inside) in [(1.0, 1.0), (0.125, 1.0), (0.25, 0.5), (0.5, 0.25), (2.0, 0.0625)] {
            let (all, repeats) = numbers(rate, inside, Resample::OpticalFlow);
            assert!(whole(&all) && !repeats, "{rate} × {inside}");
        }
        // Below, those that are missing are made, each at its instant.
        for (rate, inside) in [(0.05, 1.0), (0.1, 0.5), (0.5, 0.1), (1.0, 0.05)] {
            let (all, repeats) = numbers(rate, inside, Resample::OpticalFlow);
            assert!(!whole(&all) && repeats, "{rate} × {inside}");
            for (f, n) in (24..48).zip(&all) {
                let exact = f as f32 * 8.0 * (rate * inside) as f32;
                assert!((n - exact).abs() < 0.03, "{rate} × {inside}: {n} for {exact}");
            }
            // Not asked for, none is.
            assert!(whole(&numbers(rate, inside, Resample::Nearest).0), "{rate} × {inside}");
        }
    }

    #[test]
    fn it_is_transparent_where_nothing_is_and_sharp_when_zoomed_in() {
        let mut p = Project::default();
        (p.settings.width, p.settings.height, p.settings.motion_blur) = (64, 36, None);
        let blue = p.add_media("blue", MediaSource::VideoGenerator { generator: PluginRef::new("rveg.gen.solid", values([("color", [0.0, 0.0, 1.0, 1.0].into())])), width: 64, height: 36 });
        let photo = p.add_media("photo", MediaSource::VideoGenerator { generator: PluginRef::new("rveg.gen.landscape", Default::default()), width: 256, height: 144 });
        let mut rt = Runtime::for_project(&p);
        edit::place_media(&mut p, &rt, blue, Time::ZERO, 0, 0);
        p.add_video_track("top");
        p.video_tracks.swap(0, 1);
        let id = p.new_id();
        p.video_tracks[0].add(VideoEvent { opacity: Envelope::constant(0.5), ..VideoEvent::new(id, photo, s(1.0), s(1.0)) });
        let there = p.clone();
        let made = timelines::nest(&mut p, &[id], "Photo").unwrap();
        // It starts sooner than what is on it.
        let e = edit::video_event_mut(&mut p, made.clips[0]).unwrap();
        (e.start, e.length, e.take_offset) = (Time::ZERO, s(3.0), s(-1.0));
        rt.sync(&p);
        for frame in [15, 45, 75] {
            let (a, b) = (render_frame(&there, &rt, frame, Quality::FULL), render_frame(&p, &rt, frame, Quality::FULL));
            let far = a.pixels().iter().zip(b.pixels()).fold(0.0f32, |m, (a, b)| m.max((a.r - b.r).abs()).max((a.b - b.b).abs()));
            assert!(far < 2e-3, "frame {frame}: {far}");
        }
        // Zoomed in by two: the pixels of the photo, not those of the timeline made larger.
        let zoom = |p: &mut Project, id: Id| {
            let e = edit::video_event_mut(p, id).unwrap();
            e.opacity = Envelope::constant(1.0);
            let (w, h) = if e.media == photo { (256, 144) } else { (64, 36) };
            let whole = rveg_video::CropRect::full(w, h);
            e.pan_crop = Some(rveg_video::PanCrop::new(Envelope::constant(rveg_video::CropRect { width: 0.5 * whole.width, height: 0.5 * whole.height, ..whole })));
        };
        let (mut a, mut b) = (there.clone(), p.clone());
        zoom(&mut a, id);
        if let Some(t) = b.timelines.iter_mut().find(|t| t.media == made.timeline) {
            t.make_mut().video_tracks[0].events[0].opacity = Envelope::constant(1.0);
        }
        zoom(&mut b, made.clips[0]);
        rt.sync(&b);
        let (a, b) = (render_frame(&a, &rt, 45, Quality::FULL), render_frame(&b, &rt, 45, Quality::FULL));
        let mean = a.pixels().iter().zip(b.pixels()).map(|(a, b)| (a.g - b.g).abs()).sum::<f32>() / a.pixels().len() as f32;
        assert!(mean < 0.01, "{mean}");
    }

    #[test]
    fn what_moves_in_it_is_blurred_at_the_pace_of_its_clip() {
        let (mut p, mut rt, media) = fast();
        p.settings.motion_blur = Some(MotionBlur::new(1.0));
        p.add_video_track("V");
        let id = p.new_id();
        p.video_tracks[0].add(VideoEvent::new(id, media, Time::ZERO, s(8.0)));
        let direct = |p: &mut Project, rate: f64| edit::video_event_mut(p, id).map(|e| e.playback_rate = rate);
        let mut flat = p.clone();
        let made = timelines::nest(&mut p, &[id], "Blur").unwrap();
        for rate in [1.0, 2.0, 0.5] {
            direct(&mut flat, rate);
            edit::video_event_mut(&mut p, made.clips[0]).unwrap().playback_rate = rate;
            rt.sync(&p);
            let (a, b) = (red(&flat, &rt, 30), red(&p, &rt, 30));
            assert!((a - b).abs() < 2.5e-3, "{rate}: {a} {b}");
        }
    }

    #[test]
    fn its_media_are_followed() {
        let (mut p, mut rt, media) = fast();
        p.add_video_track("V");
        let id = p.new_id();
        p.video_tracks[0].add(VideoEvent::new(id, media, Time::ZERO, s(4.0)));
        let one = timelines::nest(&mut p, &[id], "One").unwrap();
        let two = timelines::nest(&mut p, &one.clips, "Two").unwrap();
        assert!(rt.sync(&p) && !rt.sync(&p), "nothing changed the second time");
        assert_eq!((rt.nested(two.timeline).unwrap().depth(), rt.nested(one.timeline).unwrap().depth()), (2, 1));
        assert!((red(&p, &rt, 30) - 0.24).abs() < 1e-4);
        let (print, inner) = (rt.picture_print(two.timeline), rt.nested(one.timeline).unwrap().print());
        // The file is another one now: seen through both.
        #[derive(Debug)]
        struct White;
        impl VideoSource for White {
            fn size(&self) -> (u32, u32) {
                (64, 36)
            }
            fn frame_rate(&self) -> FrameRate {
                FrameRate::FPS_30
            }
            fn duration(&self) -> Option<Time> {
                Some(s(10.0))
            }
            fn frame(&self, _: i64) -> Frame {
                Frame::filled(64, 36, Rgba::WHITE)
            }
        }
        rt.set_video(media, Arc::new(White));
        assert!(rt.sync(&p));
        assert!((red(&p, &rt, 30) - 1.0).abs() < 1e-4);
        // A clip changed in the innermost one.
        p.go_to(one.timeline);
        rt.sync(&p);
        p.video_tracks[0].events[0].opacity = Envelope::constant(0.25);
        rt.sync(&p);
        p.go_to(p.timeline_names()[0].0);
        assert!(rt.sync(&p));
        assert_ne!((rt.picture_print(two.timeline), rt.nested(one.timeline).unwrap().print()), (print, inner));
        let seen = red(&p, &rt, 30);
        assert!(seen > 0.1 && seen < 0.6, "{seen}");
    }

    #[test]
    fn its_sound_is_the_same_wherever_it_is_read_from() {
        let mut p = crate::demo::build();
        // What came before is heard: a reverb on the music.
        p.master_fx.clear();
        p.master_volume_db = 0.0.into();
        p.audio_tracks[0].fx = vec![PluginRef::new("rveg.reverb", Default::default())];
        let clips: Vec<Id> = p.audio_tracks.iter().flat_map(|t| t.events.iter().map(|e| e.id)).collect();
        let mut rt = Runtime::for_project(&p);
        let (flat, end) = (render_audio(&p, &rt, Time::ZERO, p.duration()), p.duration());
        let made = timelines::nest(&mut p, &clips, "Sound").unwrap();
        rt.sync(&p);
        let apart = |a: &AudioBuffer, from: usize, b: &AudioBuffer, at: usize, n: usize| (0..n).fold(0.0f32, |m, i| m.max((a.channel(0)[from + i] - b.channel(0)[at + i]).abs()));
        let nested = render_audio(&p, &rt, Time::ZERO, end);
        assert!(apart(&flat, 0, &nested, 0, flat.frames()) < 1e-4);
        // From anywhere, in any order, by pieces of any size, nothing being known of it yet.
        let sound = Runtime::for_project(&p).nested(made.timeline).unwrap().sound().unwrap();
        for (start, n) in [(200_000usize, 700usize), (90_000, 5_000), (200_700, 9_000), (8_191, 3), (0, 64)] {
            let mut out = AudioBuffer::new(2, n);
            sound.read(start as i64, &mut out);
            let d = apart(&flat, start, &out, 0, n);
            assert!(d < 0.02, "{n} from {start}: {d}");
        }
        let mut out = AudioBuffer::new(2, 100);
        sound.read(-50, &mut out);
        assert!(out.channel(0)[..50].iter().all(|v| *v == 0.0));
        sound.read(end.to_samples(48_000) + 10, &mut out);
        assert!(out.channel(0).iter().all(|v| *v == 0.0));
        // Placed again, it brings its sound; a timeline without any brings none.
        let quiet = timelines::add(&mut p, "Quiet");
        rt.sync(&p);
        assert_eq!((rt.has_audio(made.timeline), rt.has_audio(quiet), rt.has_video(quiet)), (true, false, true));
        assert_eq!(edit::footprint(&rt, quiet).length, s(5.0));
    }
}
