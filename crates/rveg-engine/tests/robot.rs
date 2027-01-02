//! A robot that edits at random, to find what breaks before people do.
//!
//! It knows every operation the editor can ask of a project, and throws them one after another with
//! times on the edges of clips, a tick beside them, before zero or an hour away. After each one the
//! project must still make sense; now and then it is undone, saved and read again, played, rendered.
//! It also damages project files, opens them and goes on editing.
//! The same seed always gives the same session: a failure names the seed and the last operations.
//!
//! A short session runs with the tests. For a long one, on several threads:
//! `RUSTYVEG_ROBOT_MINUTES=480 cargo test --release -p rveg-engine --test robot -- --nocapture`,
//! and to see one again, `RUSTYVEG_ROBOT_SEED=1234`.

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use rveg_audio::AudioBuffer;
use rveg_core::outline::{Outline, SIDE};
use rveg_core::space::{Eye, Lens, Turn};
use rveg_core::window::Object;
use rveg_core::{Curve, Envelope, Fill, FrameRate, Keyframe, Lay, ParamKind, ParamSpec, ParamValue, ParamValues, PluginInfo, PluginRef, Time};
use rveg_engine::apart::{self, Apart, Split};
use rveg_engine::attaching::{self, Host, Thing};
use rveg_engine::attributes::{self, Attributes, How, Part};
use rveg_engine::beats::{self, Beats, Every, Lengths};
use rveg_engine::buses;
use rveg_engine::cameras;
use rveg_engine::changes;
use rveg_engine::cross::Cross;
use rveg_engine::cutout::{self, Change, Click, Cutout, Shown};
use rveg_engine::object::{self, Measured};
use rveg_engine::edit::{self, EditPoint, Ripple};
use rveg_engine::filming::{self, Filming, Spotted, Stance};
use rveg_engine::markers::{self, MarkerColor};
use rveg_engine::moves::{self, CAMERA_MOVES, MoveOptions};
use rveg_engine::own_moves::{Copied, OwnMove};
use rveg_engine::pieces::{self, Piece};
use rveg_engine::same_moment::{self, Clips, Clock, Moment, Recording};
use rveg_engine::slots::{self, Choice};
use rveg_engine::speed::{self, Place, SPEED_PRESETS, SpeedCurve, SpeedOptions};
use rveg_engine::starters::STARTERS;
use rveg_engine::subtitles::{self, Cue};
use rveg_engine::surface::Corners;
use rveg_engine::timelines;
use rveg_engine::*;
use rveg_engine::{folders, takes};
use rveg_video::blend::BlendMode;
use rveg_video::camera::{Camera, Kind, Spot};
use rveg_video::color::{Grade, Hdr, HdrTransfer, Wheel};
use rveg_video::flare;
use rveg_video::ground::{On, Under};
use rveg_video::pancrop::Bars;
use rveg_video::secondary::{Layer, Window, WindowKind, WindowShape};
use rveg_video::tracking::Motion;
use rveg_video::{CropRect, Fields, Frame, PanCrop, Reading};

/// Numbers drawn from a seed (SplitMix64).
struct Dice(u64);

impl Dice {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    fn below(&mut self, n: usize) -> usize {
        (self.next() % n.max(1) as u64) as usize
    }

    /// Once in `n`.
    fn once_in(&mut self, n: usize) -> bool {
        self.below(n) == 0
    }

    fn between(&mut self, a: f64, b: f64) -> f64 {
        a + (b - a) * (self.next() >> 11) as f64 / (1u64 << 53) as f64
    }

    fn pick<'a, T>(&mut self, all: &'a [T]) -> &'a T {
        &all[self.below(all.len())]
    }
}

/// What the robot is doing, for the report of a failure.
#[derive(Default)]
struct Journal {
    last: Mutex<VecDeque<String>>,
    steps: AtomicU64,
    seed: AtomicU64,
    /// Pictures whose print had not changed, and rightly so.
    same: AtomicU64,
    /// Nothing more to do.
    over: AtomicBool,
}

impl Journal {
    fn note(&self, what: String) {
        let mut last = self.last.lock().unwrap_or_else(|e| e.into_inner());
        if last.len() == 25 {
            last.pop_front();
        }
        last.push_back(what);
        self.steps.fetch_add(1, Ordering::Relaxed);
    }

    fn text(&self) -> String {
        self.last.lock().unwrap_or_else(|e| e.into_inner()).iter().map(|l| format!("  {l}\n")).collect()
    }
}

struct Robot<'a> {
    dice: Dice,
    doc: Document,
    rt: Runtime,
    journal: &'a Journal,
    files: &'a [PathBuf],
    folder: PathBuf,
    copied: Option<Copied>,
    settings: Option<Attributes>,
    own: Option<OwnMove>,
    curve: Option<SpeedCurve>,
    sound: AudioRenderer,
    /// Draws what [`Robot::watch`] looks at: the edits of a seed do not depend on it.
    eye: Dice,
    /// Those of what goes down while someone speaks.
    ear: Dice,
    /// Those of the loudness.
    level: Dice,
    /// Those of what is sent from a track or a bus to another.
    sent: Dice,
    /// Those of where a sound is around who listens.
    place: Dice,
    span: Dice,
    watched: Option<Watched>,
    /// The project some steps ago.
    former: Project,
}

/// A frame as it was: its number, the quality, its print and its picture.
type Watched = (i64, Quality, u64, Frame);

impl Robot<'_> {
    fn new<'a>(seed: u64, journal: &'a Journal, files: &'a [PathBuf], folder: &Path) -> Robot<'a> {
        let mut dice = Dice(seed);
        let project = if dice.once_in(3) { demo::build() } else { Project::new(ProjectSettings { width: 320, height: 180, ..Default::default() }) };
        let rt = Runtime::for_project(&project);
        let mut robot = Robot { dice, former: project.clone(), doc: Document::new(project), rt, journal, files, folder: folder.join(format!("s{seed}")), copied: None, settings: None, own: None, curve: None, sound: AudioRenderer::new(), eye: Dice(!seed), ear: Dice(seed.rotate_left(32) ^ 0x7a1c), level: Dice(seed.rotate_left(16) ^ 0x10ad), sent: Dice(seed.rotate_left(48) ^ 0x5e4d), place: Dice(seed.rotate_left(24) ^ 0xa20d), span: Dice(seed.rotate_left(40) ^ 0x3a9e), watched: None };
        let _ = std::fs::create_dir_all(&robot.folder);
        for _ in 0..4 {
            robot.new_media();
        }
        robot
    }

    /// Goes on with another project.
    fn take(&mut self, project: Project) {
        self.rt = Runtime::for_project(&project);
        self.sound = AudioRenderer::new();
        self.watched = None;
        self.doc = Document::new(project);
    }

    fn p(&self) -> &Project {
        &self.doc.project
    }

    fn frame(&self) -> Time {
        self.p().settings.frame_rate.frame_duration()
    }

    fn clips(&self) -> Vec<Id> {
        let p = self.p();
        p.video_tracks.iter().flat_map(|t| t.events.iter().map(|e| e.id)).chain(p.audio_tracks.iter().flat_map(|t| t.events.iter().map(|e| e.id))).collect()
    }

    fn pictures(&self) -> Vec<Id> {
        self.p().video_tracks.iter().flat_map(|t| t.events.iter().map(|e| e.id)).collect()
    }

    fn sounds(&self) -> Vec<Id> {
        self.p().audio_tracks.iter().flat_map(|t| t.events.iter().map(|e| e.id)).collect()
    }

    fn any_of(&mut self, ids: Vec<Id>) -> Id {
        // Sometimes one that is gone.
        if ids.is_empty() || self.dice.once_in(200) { Id(999_999) } else { *self.dice.pick(&ids) }
    }

    fn clip(&mut self) -> Id {
        let all = self.clips();
        self.any_of(all)
    }

    fn picture(&mut self) -> Id {
        let all = self.pictures();
        self.any_of(all)
    }

    /// A selection: a few clips, with what is grouped with them or not.
    fn selection(&mut self) -> Vec<Id> {
        let mut ids = Vec::new();
        for _ in 0..1 + self.dice.below(4) {
            let id = self.clip();
            let more = if self.dice.once_in(4) { vec![id] } else { edit::with_group(self.p(), id) };
            ids.extend(more);
        }
        if self.dice.once_in(30) {
            ids = self.clips();
        }
        if !self.dice.once_in(20) {
            let mut seen = std::collections::HashSet::new();
            ids.retain(|id| seen.insert(*id));
        }
        ids
    }

    /// An instant of the timeline: on an edge, a tick beside one, on a frame, anywhere, far away.
    fn time(&mut self) -> Time {
        let end = self.p().duration();
        let edge = |r: &mut Self| {
            let id = r.clip();
            let (a, b, _) = edit::span(r.p(), id).unwrap_or_default();
            if r.dice.once_in(2) { a } else { b }
        };
        match self.dice.below(12) {
            0 => Time::ZERO,
            1 | 2 => edge(self),
            3 => edge(self) + Time(self.dice.below(3) as i64 - 1),
            4 => edge(self) + self.short(),
            5 => Time(self.dice.next() as i64 % (end.0 + 1).max(1)).max(Time::ZERO),
            6 => Time::ZERO - self.short(),
            7 => Time::from_seconds(self.dice.between(0.0, 4000.0)),
            _ => {
                let n = self.p().settings.frame_rate.frame_at(end) + 60;
                self.p().settings.frame_rate.time_of_frame(self.dice.below(n.max(1) as usize) as i64)
            }
        }
    }

    /// An instant within clip `id`, most of the time.
    fn within(&mut self, id: Id) -> Time {
        let Some((a, b, _)) = edit::span(self.p(), id) else { return self.time() };
        match self.dice.below(8) {
            0 => self.time(),
            1 => a + Time(1),
            2 => b - Time(1),
            _ => a + (b - a).scale(self.dice.between(0.0, 1.0)),
        }
    }

    /// How far a gesture goes, one way or the other.
    fn shift(&mut self) -> Time {
        let t = self.short();
        if self.dice.once_in(2) { Time::ZERO - t } else { t }
    }

    fn short(&mut self) -> Time {
        let frame = self.frame();
        match self.dice.below(8) {
            0 => Time::ZERO,
            1 => Time(1),
            2 | 3 => frame.scale(self.dice.below(12) as f64),
            4 => Time::from_seconds(self.dice.between(0.0, 600.0)),
            _ => Time::from_seconds(self.dice.between(0.0, 3.0)),
        }
    }

    fn ripple(&mut self) -> Ripple {
        *self.dice.pick(&[Ripple::Off, Ripple::Off, Ripple::Tracks, Ripple::All])
    }

    fn every(&mut self) -> Every {
        *self.dice.pick(&Every::ALL)
    }

    fn any_curve(&mut self) -> Curve {
        if !self.dice.once_in(4) {
            return *self.dice.pick(&Curve::ALL);
        }
        // Drawn by hand: anywhere, upright and past its points too.
        let mut handle = || [*self.dice.pick(&[0.0, 0.2, 0.5, 0.8, 1.0]), self.dice.between(-1.0, 2.0)];
        Curve::Free(rveg_core::Handles::new(handle(), handle()))
    }

    fn envelope<T: rveg_core::Lerp>(&mut self, length: Time, mut value: impl FnMut(&mut Dice) -> T) -> Envelope<T> {
        if self.dice.once_in(3) {
            return Envelope::constant(value(&mut self.dice));
        }
        let n = 1 + self.dice.below(6);
        let keys: Vec<Keyframe<T>> = (0..n)
            .map(|_| {
                let t = length.scale(self.dice.between(-0.1, 1.2));
                let t = if self.dice.once_in(6) { length } else { t.max(Time::ZERO) };
                Keyframe::new(t, value(&mut self.dice), self.any_curve())
            })
            .collect();
        Envelope::from_keys(keys)
    }

    /// Settings of a plug-in, at their limits more often than not.
    fn values(&mut self, specs: &[ParamSpec]) -> ParamValues {
        let mut values = rveg_core::params::defaults(specs);
        for s in specs {
            if self.dice.once_in(2) {
                continue;
            }
            let v = match &s.kind {
                // Off then on, one choice after another.
                ParamKind::Toggle { .. } | ParamKind::Choice { .. } if self.dice.once_in(4) => {
                    let n = s.steps().unwrap_or(1) as usize;
                    let mut places = self.envelope(Time::from_seconds(3.0), |d| d.below(n) as f32).animated();
                    (0..places.keys().len()).for_each(|k| places.set_curve(k, Curve::Hold));
                    s.of_steps(places)
                }
                ParamKind::Float { min, max, .. } => {
                    let (min, max) = (f64::from(*min), f64::from(*max));
                    let one = move |d: &mut Dice| match d.below(4) {
                        0 => min as f32,
                        1 => max as f32,
                        _ => d.between(min, max) as f32,
                    };
                    if self.dice.once_in(4) { ParamValue::Float(self.envelope(Time::from_seconds(3.0), one)) } else { one(&mut self.dice).into() }
                }
                ParamKind::Toggle { .. } => ParamValue::Toggle(self.dice.once_in(2)),
                ParamKind::Color { .. } => ParamValue::Color(std::array::from_fn(|_| self.dice.between(0.0, 1.0) as f32)),
                ParamKind::Choice { options, .. } => ParamValue::Choice(self.dice.below(options.len()) as u32),
                ParamKind::Text { .. } => ParamValue::Text((*self.dice.pick(&["", "A", "Été 🎬\nligne 2", "00:00:01;02", "   ", "مرحبا 你好", "{\\an8}<b>x"])).into()),
                ParamKind::Picture => ParamValue::Text((*self.dice.pick(&["", "picture:0123456789abcdef"])).into()),
                ParamKind::Font { .. } => ParamValue::Text((*self.dice.pick(&["", "Arial", "No such font"])).into()),
            };
            values.insert(s.id.into(), v);
        }
        values
    }

    fn plugin(&mut self, infos: &[&'static PluginInfo]) -> PluginRef {
        let info = *self.dice.pick(infos);
        let mut p = PluginRef::new(info.id, self.values(info.params));
        if info.id == flare::ID && !self.dice.once_in(4) {
            let elements: Vec<_> = (0..self.dice.below(6))
                .map(|_| {
                    let kind = *self.dice.pick(&flare::Kind::ALL);
                    flare::Element { on: !self.dice.once_in(6), solo: self.dice.once_in(8), values: self.values(kind.specs()), ..flare::Element::new(kind) }
                })
                .collect();
            flare::set_elements(&mut p.params, &elements);
        }
        p.enabled = !self.dice.once_in(8);
        if self.dice.once_in(60) {
            p.plugin = "gone.plugin".into();
        }
        p
    }

    fn video_fx(&mut self) -> PluginRef {
        let all: Vec<_> = self.rt.registry.video_fx.iter().map(|f| f.info()).filter(|f| f.id == flare::ID || !self.dice.once_in(4)).collect();
        PluginRef { mask: self.windows(), ..self.plugin(&all) }
    }

    /// The windows of a mask: most often, none.
    fn windows(&mut self) -> Vec<Window> {
        if !self.dice.once_in(3) {
            return Vec::new();
        }
        let shape = WindowShape { x: self.dice.between(-1.0, 1.0) as f32, y: self.dice.between(-0.5, 0.5) as f32, width: 0.4, height: 0.3, angle: 20.0, soft: 0.05, grow: 0.0 };
        vec![Window { shape: Envelope::constant(shape), ..Window::new(*self.dice.pick(&[WindowKind::Ellipse, WindowKind::Rectangle, WindowKind::Polygon, WindowKind::Gradient])) }]
    }

    fn audio_fx(&mut self) -> PluginRef {
        let all: Vec<_> = self.rt.registry.audio_fx.iter().map(|f| f.info()).collect();
        self.plugin(&all)
    }

    fn transition(&mut self) -> Option<PluginRef> {
        let all: Vec<_> = self.rt.registry.transitions.iter().map(|f| f.info()).collect();
        (!self.dice.once_in(4)).then(|| self.plugin(&all))
    }

    fn grade(&mut self) -> Grade {
        let l = Time::from_seconds(2.0);
        let wheel = |r: &mut Self| r.envelope(l, |d| Wheel { x: d.between(-1.0, 1.0) as f32, y: d.between(-1.0, 1.0) as f32, master: d.between(-1.0, 1.0) as f32 });
        let (lift, gamma, gain) = (wheel(self), wheel(self), wheel(self));
        Grade {
            enabled: !self.dice.once_in(6),
            exposure: self.envelope(l, |d| d.between(-6.0, 6.0) as f32),
            temperature: self.envelope(l, |d| d.between(-1.0, 1.0) as f32),
            contrast: self.envelope(l, |d| d.between(0.0, 3.0) as f32),
            saturation: self.envelope(l, |d| d.between(0.0, 3.0) as f32),
            intensity: self.envelope(l, |d| d.between(0.0, 1.0) as f32),
            lift,
            gamma,
            gain,
            layers: Vec::from([Layer { windows: self.windows(), ..Layer::default() }]),
            ..Grade::default()
        }
    }

    /// Another way of reading a file: numbered pictures as a video or not, interlaced or not.
    fn reading(&mut self) -> Reading {
        let pictures = self.dice.once_in(2).then(|| *self.dice.pick(&[FrameRate::new(24, 1), FrameRate::FPS_30, FrameRate::new(50, 1), FrameRate::new(1, 1)]));
        Reading { pictures, fields: *self.dice.pick(&Fields::ALL) }
    }

    fn new_media(&mut self) {
        let reading = self.reading();
        if self.dice.once_in(6) && !self.p().media.is_empty() {
            let media = self.media();
            self.journal.note(format!("read media={media:?} reading={reading:?}"));
            self.doc.edit("Reading", |p| p.media.iter_mut().filter(|m| m.id == media).for_each(|m| m.reading = reading));
            self.rt.sync(&self.doc.project);
            return;
        }
        let (name, source) = match self.dice.below(4) {
            0 if !self.files.is_empty() => {
                let f = self.dice.pick(self.files).clone();
                (f.file_name().unwrap().to_string_lossy().into_owned(), MediaSource::File { path: f })
            }
            1 => {
                let all: Vec<_> = self.rt.registry.audio_generators.iter().map(|g| g.info()).collect();
                let generator = self.plugin(&all);
                (generator.plugin.clone(), MediaSource::AudioGenerator { generator })
            }
            _ => {
                let all: Vec<_> = self.rt.registry.video_generators.iter().map(|g| g.info()).collect();
                let generator = self.plugin(&all);
                let (width, height) = *self.dice.pick(&[(320, 180), (180, 320), (64, 64), (2, 2), (640, 100), (33, 17)]);
                (generator.plugin.clone(), MediaSource::VideoGenerator { generator, width, height })
            }
        };
        self.doc.edit("Media", |p| {
            let id = p.add_media(&name, source);
            p.media.last_mut().unwrap().reading = reading;
            // The tempo of a music, now and then.
            if id.0 % 3 == 0 {
                p.media.last_mut().unwrap().beats = Some(Beats { bpm: 60.0 + (id.0 % 140) as f64, first: Time::from_millis(id.0 as i64 % 700), free: Vec::new(), bar: 1 + (id.0 % 5) as u32, downbeat: 0 });
            }
        });
        self.rt.sync(&self.doc.project);
    }

    fn media(&mut self) -> Id {
        let all: Vec<Id> = self.p().media.iter().map(|m| m.id).collect();
        if all.is_empty() { Id(999_999) } else { *self.dice.pick(&all) }
    }

    /// Its clips get longer and longer: what goes past three hours is cut off (cutting a whole day on
    /// every half beat makes three hundred thousand clips).
    fn shorten(&mut self) {
        let most = Time::from_seconds(10_800.0);
        let video = self.p().video_tracks.iter().flat_map(|t| &t.events).map(|e| (e.id, e.end()));
        let audio = self.p().audio_tracks.iter().flat_map(|t| &t.events).map(|e| (e.id, e.end()));
        let mut all: Vec<(Id, Time)> = video.chain(audio).collect();
        all.sort_by_key(|(_, end)| *end);
        // One cut on the beat of a sped-up music makes hundreds of thousands of clips.
        let kept = all.partition_point(|(_, end)| *end <= most).min(20_000);
        if kept == all.len() {
            return;
        }
        self.journal.note("shorten".into());
        let gone: Vec<Id> = all[kept..].iter().map(|(id, _)| *id).collect();
        self.doc.edit("Robot", |p| edit::delete(p, &gone));
    }

    /// One operation, drawn at random.
    fn step(&mut self) {
        let frame = self.frame();
        let mode = self.ripple();
        let label = "Robot";
        macro_rules! act {
            ($what:literal, |$p:ident, $rt:ident| $do:expr $(, $arg:ident)*) => {{
                self.journal.note(format!(concat!($what $(, " ", stringify!($arg), "={:?}")*) $(, $arg)*));
                let $rt = &self.rt;
                self.doc.edit(label, |$p| { let _ = $do; });
            }};
        }
        match self.dice.below(84) {
            0..=4 => {
                let (media, at) = (self.media(), self.time().max(Time::ZERO));
                let (nv, na) = (self.p().video_tracks.len() + 1, self.p().audio_tracks.len() + 1);
                let tracks = (self.dice.below(nv), self.dice.below(na));
                let range = self.dice.once_in(3).then(|| (self.short(), self.short())).filter(|(a, b)| b > a);
                let rt = &self.rt;
                self.journal.note(format!("place media={media:?} at={at:?} tracks={tracks:?} range={range:?} mode={mode:?}"));
                self.doc.edit(label, |p| {
                    if range.is_none() && mode == Ripple::Off {
                        edit::place_media(p, rt, media, at, tracks.0, tracks.1);
                    } else {
                        pieces::insert(p, rt, &Piece::of(media, range), at, tracks, mode);
                    }
                });
            }
            5..=7 => {
                let id = self.clip();
                let t = self.within(id);
                act!("split", |p, _rt| edit::split(p, id, t), id, t);
            }
            8 | 9 => {
                let (ids, dt) = (self.selection(), self.shift());
                act!("move", |p, _rt| edit::move_ripple(p, &ids, dt, mode), ids, dt, mode);
            }
            10 => {
                let (id, n) = (self.clip(), self.p().video_tracks.len().max(self.p().audio_tracks.len()));
                let track = self.dice.below(n);
                act!("to track", |p, _rt| {
                    let n = edit::locate(p, id).map_or(0, |l| if l.kind == edit::Kind::Video { p.video_tracks.len() } else { p.audio_tracks.len() });
                    if track < n {
                        edit::move_to_track(p, id, track)
                    }
                }, id, track);
            }
            11..=13 => {
                let id = self.clip();
                let (t, left, stretch) = (self.within(id) + self.shift(), self.dice.once_in(2), self.dice.once_in(4));
                act!("trim", |p, _rt| if left { edit::trim_start_ripple(p, id, t, frame, mode) } else { edit::trim_end_ripple(p, id, t, frame, stretch, mode) }, id, t, left, stretch, mode);
            }
            14 => {
                let id = self.clip();
                let (t, left) = (self.within(id) + self.shift(), self.dice.once_in(2));
                act!("stretch", |p, _rt| if left && mode.is_on() { edit::stretch_start_ripple(p, id, t, frame, mode) } else { edit::stretch(p, id, left, t, frame) }, id, t, left, mode);
            }
            15 => {
                let (id, dt) = (self.clip(), self.shift());
                act!("slip", |p, rt| edit::slip(p, rt, id, dt), id, dt);
            }
            16 => {
                let id = self.clip();
                let (t, left) = (self.within(id) + self.shift(), self.dice.once_in(2));
                act!("slip trim", |p, rt| edit::slip_trim(p, rt, id, left, t, frame), id, t, left);
            }
            17 => {
                let (id, dt, left) = (self.clip(), self.shift(), self.dice.once_in(2));
                act!("roll", |p, _rt| edit::roll(p, id, left, dt, frame), id, dt, left);
            }
            18 => {
                let (id, dt) = (self.clip(), self.shift());
                act!("slide", |p, rt| edit::slide(p, rt, id, dt, frame), id, dt);
            }
            19 => {
                let ids = self.selection();
                let (anchor, t) = (self.any_of(ids.clone()), self.time());
                act!("shuffle", |p, _rt| edit::shuffle(p, &ids, anchor, t), ids, anchor, t);
            }
            20 => {
                let id = self.clip();
                let (at, to) = (self.within(id), self.time());
                act!("split trim", |p, _rt| edit::split_trim(p, id, at, to, frame, mode), id, at, to, mode);
            }
            21 | 22 => {
                let ids = self.selection();
                act!("delete", |p, _rt| edit::delete_ripple(p, &ids, mode), ids, mode);
            }
            23 | 24 => self.speed(),
            25..=27 => self.framing(),
            28..=30 => self.transitions(),
            31..=33 => self.effects(),
            34 => {
                let id = self.picture();
                let (opacity, blend) = (self.envelope(Time::from_seconds(3.0), |d| d.between(0.0, 1.0) as f32), BlendMode::GROUPS.concat());
                let blend = *self.dice.pick(&blend);
                let resample = *self.dice.pick(&[Resample::Nearest, Resample::Blend, Resample::OpticalFlow, Resample::Ai]);
                act!("opacity", |p, _rt| if let Some(e) = edit::video_event_mut(p, id) {
                    (e.opacity, e.blend, e.resample) = (opacity, blend, resample);
                }, id, blend, resample);
            }
            35 => {
                let (id, a, b, ca, cb) = (self.clip(), self.short(), self.short(), self.any_curve(), self.any_curve());
                act!("fades", |p, _rt| {
                    let length = edit::span(p, id).map_or(Time::ZERO, |(a, b, _)| b - a);
                    let (a, b) = (Fade::new(a.min(length), ca), Fade::new(b.min(length), cb));
                    if let Some(e) = edit::video_event_mut(p, id) {
                        (e.fade_in, e.fade_out) = (a, b);
                    }
                    if let Some(e) = edit::audio_event_mut(p, id) {
                        (e.fade_in, e.fade_out) = (a, b);
                    }
                }, id, a, b);
            }
            36 => {
                self.tracks();
                self.buses();
                self.sends();
                self.around();
                self.voices();
                self.loudness();
            }
            37 => {
                let (t, k, color) = (self.time(), self.dice.below(6), *self.dice.pick(&MarkerColor::ALL));
                let some: Vec<Id> = self.doc.project.markers.iter().map(|m| m.id).filter(|_| self.dice.below(3) == 0).collect();
                act!("marker", |p, _rt| match k {
                    0 => markers::remove(p, &some),
                    1 => { markers::shift(p, &some, t); },
                    2 => markers::paint(p, &some, color),
                    _ => { p.add_marker(Marker { color, ..Marker::new(t.max(Time::ZERO), if k == 3 { "" } else { "é" }) }); },
                }, some, t, k, color);
                self.passages();
            }
            38 | 39 => {
                let (ids, every, how) = (self.selection(), self.every(), self.dice.below(3));
                act!("beats", |p, rt| match how {
                    0 => drop(beats::cut(p, &ids, every)),
                    1 => drop(beats::lay(p, rt, &ids, every, Lengths::Same)),
                    _ => drop(beats::lay(p, rt, &ids, every, Lengths::Own)),
                }, ids, every, how);
            }
            40 => {
                let (media, a, b, gone) = (self.media(), self.short(), self.short(), self.dice.once_in(5));
                act!("piece", |p, _rt| {
                    let kept = pieces::keep(p, media, (a, b), "part");
                    if gone {
                        pieces::remove(p, &[kept.unwrap_or(media)]);
                    }
                }, media, a, b, gone);
                self.rt.sync(&self.doc.project);
            }
            41 => {
                let all = self.sounds();
                let id = self.any_of(all);
                let (semitones, gain, kept, follows) = (self.dice.between(-30.0, 30.0) as f32, self.dice.between(-60.0, 24.0) as f32, self.dice.once_in(2), self.dice.once_in(2));
                act!("sound", |p, _rt| {
                    edit::transpose(p, &[id], semitones);
                    if let Some(e) = edit::audio_event_mut(p, id) {
                        (e.gain_db, e.pitch) = (gain, if kept { Pitch::Kept } else { Pitch::Tape });
                    }
                    edit::set_follows(p, id, follows);
                }, id, semitones, gain, kept, follows);
            }
            46 | 47 => {
                let all = self.sounds();
                let id = self.any_of(all);
                let (how, louder) = (self.dice.below(5), self.dice.between(-40.0, 40.0) as f32);
                let points = self.envelope(Time::from_seconds(4.0), |d| if d.once_in(5) { -96.0 } else { d.between(-60.0, 12.0) as f32 });
                act!("volume", |p, _rt| if let Some(e) = edit::audio_event_mut(p, id) {
                    match how {
                        0 | 1 => e.volume = Some(points),
                        2 => edit::add_key_keeping_value(e.volume_mut(), Time::from_seconds(1.0)),
                        3 => e.louder(louder, -96.0..=12.0),
                        _ => e.set_gain(louder.min(24.0)),
                    }
                }, id, how, louder);
            }
            48 => {
                let (ids, by) = (self.selection(), self.dice.below(7) as i64 - 3);
                let kind = if self.dice.once_in(2) { edit::Kind::Video } else { edit::Kind::Audio };
                // Not too many: a project of hundreds of tracks is another matter.
                let by = if self.p().video_tracks.len() + self.p().audio_tracks.len() > 12 { by.signum() * i64::from(by < 0 && kind == edit::Kind::Audio) } else { by };
                act!("tracks", |p, _rt| edit::move_tracks(p, &ids, kind, by, &|n| format!("New {n}")), ids, by, kind);
            }
            42 => {
                let (id, stream, on) = (self.clip(), self.dice.below(3), self.dice.once_in(2));
                act!("clip sound", |p, rt| streams::set_clip_sound(p, rt, id, stream, on), id, stream, on);
            }
            43 => {
                let at = self.time().max(Time::ZERO);
                let cues: Vec<Cue> = (0..self.dice.below(4)).map(|k| Cue { start: at + Time::from_millis(700 * k as i64), end: at + Time::from_millis(700 * k as i64 + 600), text: "a\nb é".into() }).collect();
                act!("subtitles", |p, _rt| {
                    let rate = p.settings.frame_rate;
                    subtitles::place(p, &cues, rate, "Subtitles", "Subtitles", |_, text| vec![PluginRef::new("rveg.title", rveg_core::params::values([("text", ParamValue::Text(text.into()))]))])
                }, cues);
                self.rt.sync(&self.doc.project);
            }
            44 => self.settings(),
            51..=53 if self.dice.once_in(3) => self.cutting_out(),
            51..=53 if self.dice.once_in(3) => self.laying(),
            51..=53 if self.dice.once_in(3) => self.in_the_scene(),
            51..=53 => self.attaching(),
            54..=56 => self.templates(),
            57..=61 => self.timelines(),
            62 => self.same_moment(),
            63..=65 => self.cameras(),
            66..=69 => self.takes(),
            76..=78 => self.taking_apart(),
            70..=72 => self.folders(),
            79 | 80 => {
                let (ids, off) = (self.selection(), self.dice.once_in(2));
                act!("turn", |p, _rt| edit::turn(p, &ids, off), ids, off);
                // Off and on again, or on and off again: nothing else changed.
                let mut again = self.p().clone();
                edit::turn(&mut again, &ids, true);
                let off = again.clone();
                edit::turn(&mut again, &ids, false);
                edit::turn(&mut again, &ids, true);
                assert!(again == off, "turned off, on and off again");
            }
            81..=83 => self.some_settings(),
            45 => {
                self.new_media();
                self.journal.note("new media".into());
            }
            _ => self.history(),
        }
    }

    fn speed(&mut self) {
        let id = self.clip();
        let length = edit::span(self.p(), id).map_or(Time::from_seconds(1.0), |(a, b, _)| b - a);
        let how = self.dice.below(8);
        let env = self.envelope(length, |d| if d.once_in(6) { 0.0 } else { d.between(-4.0, 8.0) });
        // Made here, or in a project of before.
        let env = if self.dice.once_in(3) { env } else { env.even() };
        let (which, speed, shape) = (self.dice.below(6), self.dice.between(-1.0, 10.0), self.any_curve());
        let (preset, every, strength, cursor) = (self.dice.pick(SPEED_PRESETS), self.every(), self.dice.between(0.0, 2.0), self.within(id));
        let place = *self.dice.pick(&[Place::Start, Place::Cursor, Place::Whole]);
        self.journal.note(format!("speed how={how} id={id:?} env={env:?} preset={} every={every:?} strength={strength} cursor={cursor:?} place={place:?} which={which} speed={speed} shape={shape:?}", preset.id));
        if how == 5 {
            self.curve = SpeedCurve::of(self.p(), id).or(self.curve.take());
            return;
        }
        let (curve, frame, same_ends) = (self.curve.clone(), self.frame(), self.dice.once_in(2));
        self.doc.edit("Speed", |p| match how {
            0 | 1 => {
                let owner = edit::speed_owner(p, id);
                if let Some(v) = edit::velocity_mut(p, owner) {
                    *v = Some(env);
                }
            }
            2 => edit::restore_rate(p, id, frame),
            3 => {
                let through = beats_through(&env);
                speed::apply(p, id, preset, &SpeedOptions { every, strength, same_ends }, through);
            }
            4 => {
                if let Some(v) = edit::velocity(p, id).map(edit::smoothed)
                    && let Some(old) = edit::velocity_mut(p, id)
                {
                    *old = Some(v);
                }
            }
            7 => {
                // By hand: a point added, moved, the curve after it chosen.
                let owner = edit::speed_owner(p, id);
                let Some((start, end, _)) = edit::span(p, owner) else { return };
                if let Some(v) = edit::velocity_mut(p, owner) {
                    let v = v.get_or_insert_with(edit::normal_speed);
                    let at = (cursor - start).max(Time::ZERO).min(end - start);
                    let was = v.value_at(at);
                    edit::add_speed_point(v, at);
                    assert_eq!(v.value_at(at), was, "a new point changes the speed");
                    let i = edit::move_speed_point(v, which % v.keys().len(), at, speed);
                    edit::set_speed_curve(v, i, shape);
                }
            }
            _ => {
                if let Some(c) = &curve {
                    speed::give(p, id, c, place, cursor);
                }
            }
        });
    }

    fn framing(&mut self) {
        let id = self.picture();
        let Some((a, b, _)) = edit::span(self.p(), id) else { return };
        let how = self.dice.below(6);
        let src = edit::video_event(self.p(), id).and_then(|e| self.rt.video_format(e.media)).map_or((320.0, 180.0), |f| (f64::from(f.0), f64::from(f.1)));
        let rects = self.envelope(b - a, |d| CropRect {
            center_x: d.between(-src.0, 2.0 * src.0),
            center_y: d.between(-src.1, 2.0 * src.1),
            width: if d.once_in(8) { 1.0 } else { d.between(0.05, 4.0) * src.0 },
            height: if d.once_in(8) { 1.0 } else { d.between(0.05, 4.0) * src.1 },
            rotation: d.between(-720.0, 720.0),
        });
        let bars = *self.dice.pick(&[Bars::Empty, Bars::BLUR, Bars::Blur { blur: 1.0, dim: 1.0 }, Bars::Color([0.2, 0.9, 0.1])]);
        let (mv, strength, fill, blur) = (self.dice.pick(CAMERA_MOVES), self.dice.between(0.0, 2.0), self.dice.once_in(2), self.dice.once_in(2));
        let (every, whole) = (self.every(), self.dice.once_in(2));
        self.journal.note(format!("framing how={how} id={id:?} rects={rects:?} bars={bars:?} move={} strength={strength} fill={fill} every={every:?}", mv.id));
        let (rt, copied, own) = (&self.rt, &mut self.copied, &mut self.own);
        self.doc.edit("Framing", |p| match how {
            0 | 1 => {
                if let Some(e) = edit::video_event_mut(p, id) {
                    let mut pc = PanCrop::new(rects);
                    (pc.stretch_to_fill, pc.flip_h, pc.motion_blur, pc.bars) = (fill, blur, if whole { 0.5 } else { 0.0 }, bars);
                    e.pan_crop = Some(pc);
                }
            }
            2 | 3 => drop(moves::apply(p, rt, id, mv, &MoveOptions { every, strength, fill, blur }, None)),
            4 => match copied {
                Some(c) if whole => drop(c.paste(p, rt, id)),
                Some(c) => {
                    let times = c.paste_keys(p, rt, id, fill.then(|| Time::from_seconds(strength)));
                    // The next ones: some of these, or the whole of another.
                    *copied = if blur { Copied::of(p, rt, id).and_then(|c| c.keys(&times[..times.len().div_ceil(2)])) } else { None };
                }
                None => *copied = Copied::of(p, rt, id),
            },
            _ => match own {
                Some(m) => drop(own_moves::apply(p, rt, id, m, strength, whole, None)),
                None => {
                    let out = (p.settings.width, p.settings.height);
                    *own = edit::video_event(p, id).and_then(|e| OwnMove::of(e.pan_crop.as_ref()?, e.length, (src.0 as u32, src.1 as u32), out));
                }
            },
        });
    }

    /// Some of what a clip has, copied, pasted on others or taken away.
    fn some_settings(&mut self) {
        let (ids, from) = (self.selection(), self.clip());
        let parts: Vec<Part> = Part::ALL.into_iter().filter(|_| self.dice.once_in(2)).collect();
        let how = How { after: self.dice.once_in(2), stretched: self.dice.once_in(2) };
        let which = self.dice.below(4);
        self.journal.note(format!("settings which={which} from={from:?} ids={ids:?} parts={parts:?} how={how:?}"));
        if which == 0 {
            let present = attributes::present(self.p(), &ids);
            self.doc.edit("Robot", |p| _ = attributes::clear(p, &ids, &parts));
            // What was removed is no longer there, the rest still is.
            let left = attributes::present(self.p(), &ids);
            assert!(left.iter().all(|x| present.contains(x) && !parts.contains(x)), "{present:?} without {parts:?}: {left:?}");
            return;
        }
        if which == 1 || self.settings.is_none() {
            self.settings = Attributes::of(self.p(), &self.rt, from);
        }
        let Some(settings) = &self.settings else { return };
        let places = |p: &Project| ids.iter().map(|id| edit::span(p, *id)).collect::<Vec<_>>();
        let (rt, before) = (&self.rt, places(&self.doc.project));
        self.doc.edit("Robot", |p| _ = settings.give(p, rt, &ids, &parts, how));
        assert_eq!(places(&self.doc.project), before, "a clip moved");
    }

    fn transitions(&mut self) {
        let ids = self.selection();
        let points = edit::edit_points(self.p(), &ids);
        let overlaps: Vec<_> = self.pictures().into_iter().filter_map(|id| rveg_engine::transitions::overlap_of(self.p(), id)).collect();
        let (how, plugin, length, dt, curve) = (self.dice.below(6), self.transition(), self.short(), self.shift(), self.any_curve());
        let keys = (0..self.dice.below(4)).map(|_| ProgressKey::new(self.dice.between(-0.1, 1.1) as f32, self.dice.between(-0.1, 1.1) as f32, self.any_curve())).collect::<Vec<_>>();
        let frame = self.frame();
        let point = (!points.is_empty()).then(|| *self.dice.pick(&points));
        let overlap = (!overlaps.is_empty()).then(|| overlaps[self.dice.below(overlaps.len())]);
        self.journal.note(format!("transition how={how} point={point:?} overlap={overlap:?} plugin={:?} length={length:?} dt={dt:?}", plugin.as_ref().map(|p| &p.plugin)));
        let rt = &self.rt;
        self.doc.edit("Transition", |p| match (how, point, overlap) {
            (0..=2, Some(point), _) => drop(edit::put_transition(p, rt, point, plugin, length, frame)),
            (3, _, Some(o)) => drop(rveg_engine::transitions::move_overlap(p, rt, &o, dt, frame)),
            (4, _, Some(o)) => drop(rveg_engine::transitions::remove(p, o.outgoing, o.incoming, frame)),
            (5, Some(point), Some(o)) => {
                if let Some(e) = edit::video_event_mut(p, o.incoming) {
                    (e.transition_curve, e.transition_keys) = (curve, keys);
                }
                if let Some(look) = rveg_engine::transitions::look(p, &o) {
                    rveg_engine::transitions::give(p, rt, point, &look, frame);
                }
            }
            (_, Some(EditPoint::Cut(cut)), _) => drop(edit::overlap_cut(p, rt, &cut, length, frame)),
            (_, _, Some(o)) => drop(edit::resize_overlap(p, rt, o.outgoing, o.incoming, length, frame)),
            _ => {}
        });
    }

    fn effects(&mut self) {
        let (id, how, video, audio, grade, k) = (self.clip(), self.dice.below(8), self.video_fx(), self.audio_fx(), self.grade(), self.dice.below(5));
        self.journal.note(format!("effect how={how} id={id:?} video={video:?} audio={audio:?}"));
        self.doc.edit("Effect", |p| {
            let nv = p.video_tracks.len().max(1);
            let na = p.audio_tracks.len().max(1);
            match how {
                0..=2 => {
                    if let Some(e) = edit::video_event_mut(p, id) {
                        e.fx.insert(k.min(e.fx.len()), video);
                        e.fx.truncate(4);
                    }
                    if let Some(e) = edit::audio_event_mut(p, id) {
                        e.fx.insert(k.min(e.fx.len()), audio);
                        e.fx.truncate(4);
                    }
                }
                3 => {
                    if let Some(e) = edit::video_event_mut(p, id) {
                        e.fx.pop();
                    }
                }
                4 => {
                    if let Some(e) = edit::video_event_mut(p, id) {
                        e.grade = Some(grade);
                    }
                }
                5 => {
                    if let Some(t) = p.video_tracks.get_mut(k % nv) {
                        t.fx = vec![video];
                        t.grade = (k == 0).then_some(grade);
                    }
                }
                6 => {
                    if let Some(t) = p.audio_tracks.get_mut(k % na) {
                        t.fx = vec![audio];
                    }
                }
                _ => {
                    p.video_output_fx = if k == 0 { vec![video] } else { Vec::new() };
                    p.master_fx = if k == 1 { vec![audio] } else { Vec::new() };
                }
            }
        });
    }

    /// Buses, chosen with the other dice: the gestures of the seeds known before them are the same.
    fn buses(&mut self) {
        for _ in 0..self.eye.below(4) {
            let (how, a, b) = (self.eye.below(9), self.eye.below(8), self.eye.below(8));
            let (level, pan) = (self.eye.between(-60.0, 12.0) as f32, self.eye.between(-1.0, 1.0) as f32);
            let moves = self.eye.once_in(3);
            let fx = {
                let all: Vec<_> = self.rt.registry.audio_fx.iter().map(|f| f.info()).collect();
                PluginRef::with_defaults(all[self.eye.below(all.len())])
            };
            self.journal.note(format!("bus how={how} a={a} b={b} level={level} pan={pan} moves={moves} fx={}", fx.plugin));
            let value = |v: f32| if moves { Envelope::ramp(Time::from_seconds(1.0), 0.0, Time::from_seconds(4.0), v, Curve::Smooth) } else { v.into() };
            self.doc.edit("Bus", |p| {
                let ids: Vec<Id> = p.audio_tracks.iter().skip(a.min(b)).take(1 + a.abs_diff(b)).map(|t| t.id).collect();
                let bus = p.buses.get(a % p.buses.len().max(1)).map(|b| b.id);
                match how {
                    0 | 1 if p.buses.len() < 5 => {
                        let name = buses::free_name(p, &ids);
                        buses::make(p, &ids, &name);
                    }
                    2 | 3 => buses::route(p, &ids, bus.filter(|_| b > 1)),
                    4 => bus.into_iter().for_each(|id| buses::remove(p, id)),
                    _ => {
                        if let Some(bus) = bus.and_then(|id| p.bus_mut(id)) {
                            match how {
                                5 => bus.volume_db = value(level),
                                6 => bus.pan = value(pan),
                                7 => (bus.muted, bus.solo) = (b == 0, b == 1),
                                _ => bus.fx = vec![fx],
                            }
                        }
                    }
                }
            });
        }
    }

    /// What is sent to a bus besides, buses that go to others, and their order: with dice of their own again.
    fn sends(&mut self) {
        for _ in 0..self.sent.below(4) {
            let (how, a, b) = (self.sent.below(8), self.sent.below(12), self.sent.below(12));
            let (level, flag, moves) = (self.sent.between(-60.0, 24.0) as f32, self.sent.once_in(3), self.sent.once_in(3));
            self.journal.note(format!("sends how={how} a={a} b={b} level={level} flag={flag} moves={moves}"));
            self.doc.edit("Sends", |p| {
                let all: Vec<Id> = p.buses.iter().map(|b| b.id).chain(p.audio_tracks.iter().map(|t| t.id)).collect();
                let Some(to) = p.buses.get(b % p.buses.len().max(1)).map(|b| b.id) else { return };
                let from = all[a % all.len()];
                match how {
                    0..=2 => {
                        let free = buses::can_go(&p.buses, from, to);
                        assert!(buses::send(p, &[from], to) == 0 || free);
                    }
                    3 | 4 => buses::route(p, &[from], (b > 1).then_some(to)),
                    5 => buses::unsend(p, from, to),
                    6 => buses::place(p, to, a),
                    _ => {
                        for s in p.sends_mut(from).into_iter().flatten() {
                            s.level_db = if moves { Envelope::ramp(Time::from_seconds(1.0), -20.0, Time::from_seconds(4.0), level, Curve::Smooth) } else { level.into() };
                            (s.before, s.off) = (flag, flag && b == 0);
                        }
                    }
                }
            });
        }
    }

    /// Tracks and buses placed around who listens, in projects on two speakers and on six.
    fn around(&mut self) {
        for _ in 0..self.place.below(4) {
            let (how, a) = (self.place.below(6), self.place.below(12));
            let (amount, level, on, moves) = (self.place.between(0.0, 1.0) as f32, self.place.between(-60.0, 24.0) as f32, self.place.once_in(2), self.place.once_in(3));
            self.journal.note(format!("around how={how} a={a} amount={amount} level={level} on={on} moves={moves}"));
            self.doc.edit("Around", |p| {
                if how == 0 {
                    p.settings.channels = if on { 6 } else { 2 };
                    return;
                }
                let all: Vec<Id> = p.buses.iter().map(|b| b.id).chain(p.audio_tracks.iter().map(|t| t.id)).collect();
                let Some(id) = all.get(a % all.len().max(1)).copied() else { return };
                let around = match p.audio_tracks.iter_mut().find(|t| t.id == id) {
                    Some(t) => &mut t.around,
                    None => &mut p.bus_mut(id).unwrap().around,
                };
                match how {
                    1 | 2 => around.depth = if moves { Envelope::ramp(Time::from_seconds(1.0), 0.0, Time::from_seconds(4.0), amount, Curve::Smooth) } else { amount.into() },
                    3 => around.center = amount,
                    4 => (around.low, around.low_db) = (on, level),
                    _ => around.show = on,
                }
            });
        }
    }

    /// Markers that last, by one end or the other; tracks said to hold subtitles, or not.
    fn passages(&mut self) {
        use rveg_engine::markers::Edge;
        if self.span.once_in(3) {
            let (i, how) = (self.span.below(8), self.span.below(5));
            self.journal.note(format!("subtitles how={how} i={i}"));
            self.doc.edit("Subtitles", |p| {
                let count = p.video_tracks.len().max(1);
                if let Some(t) = p.video_tracks.get_mut(i % count) {
                    let said = |language: &str| Some(rveg_engine::SubtitleTrack { on: how != 1, language: language.into() });
                    t.subtitles = [None, said("fr"), said("fr"), said(""), said("xx")][how].clone();
                }
            });
        }
        for _ in 0..self.span.below(4) {
            let (how, a, to) = (self.span.below(6), self.span.below(12), Time::from_seconds(self.span.between(-1.0, 30.0)));
            let some: Vec<Id> = self.doc.project.markers.iter().map(|m| m.id).filter(|_| self.span.below(3) == 0).collect();
            let Some(id) = self.doc.project.markers.get(a % self.doc.project.markers.len().max(1)).map(|m| m.id) else { return };
            self.journal.note(format!("passage how={how} id={id:?} to={to:?} some={some:?}"));
            self.doc.edit("Passage", |p| match how {
                0 => markers::shorten(p, &some),
                1 => markers::until_next(p, &some),
                2 => markers::pull(p, id, Edge::Start, to),
                _ => markers::pull(p, id, Edge::End, to),
            });
        }
    }

    /// What goes down while someone speaks, and voices found here and there.
    fn voices(&mut self) {
        use rveg_engine::duck::{self, Duck, Talk};
        for _ in 0..self.ear.below(4) {
            let (how, a, b) = (self.ear.below(8), self.ear.below(8), self.ear.below(8));
            let mut time = |most: f64| Time::from_seconds(self.ear.between(0.0, most));
            let (down, up, pauses) = (time(3.0), time(3.0), time(5.0));
            let mut spans = Vec::new();
            let mut at = time(4.0);
            for _ in 0..12 {
                let end = at + time(3.0) + Time::from_millis(1);
                spans.push((at, end));
                at = end + time(4.0) + Time::from_millis(1);
            }
            let depth = self.ear.between(0.0, 60.0) as f32;
            self.journal.note(format!("voices how={how} a={a} b={b} depth={depth} down={down:?} up={up:?} pauses={pauses:?}"));
            let p = &self.doc.project;
            let all: Vec<Id> = p.audio_tracks.iter().map(|t| t.id).chain(p.buses.iter().map(|b| b.id)).collect();
            let Some(own) = all.get(a % all.len().max(1)).copied() else { return };
            if how < 3 {
                // What is found out is no step of the history.
                let Some(media) = p.media.get(b % p.media.len().max(1)).map(|m| m.id) else { continue };
                let talk = Talk { stream: 0, heard: vec![(spans[0].0, spans[11].1)], parts: rveg_engine::model::Shared::new(spans) };
                self.doc.note(|p| duck::learn(p, media, talk.clone()));
                continue;
            }
            self.doc.edit("Voices", |p| match how {
                3 | 4 => duck::turn(p, own, b > 1),
                5 => _ = duck::to_points(p, own),
                _ => {
                    let ignored = p.audio_tracks.get(b).map(|t| t.id).into_iter().collect();
                    if let Some(place) = duck::place(p, own) {
                        *place = Some(Duck { on: true, depth, down, up, pauses, ignored });
                    }
                }
            });
        }
        for (id, line) in duck::on_timeline(self.p(), self.p().open_timeline) {
            let wrong: Vec<String> = curve(&line, |v| (-60.0..=0.0).contains(v)).into_iter().collect();
            assert!(wrong.is_empty(), "{id:?} goes down: {wrong:?}");
        }
    }

    /// The loudness of the timeline, and what brings it there.
    fn loudness(&mut self) {
        use rveg_engine::loud::{self, CEILING, Found, LOUDNESS, Loudness};
        let how = self.level.below(6);
        let (target, ceiling) = (self.level.between(LOUDNESS.0 as f64, LOUDNESS.1 as f64) as f32, self.level.between(CEILING.0 as f64, CEILING.1 as f64) as f32);
        let (from, long) = (Time::from_seconds(self.level.between(0.0, 8.0)), Time::from_seconds(self.level.between(0.0, 2.0)));
        self.journal.note(format!("loudness how={how} target={target} ceiling={ceiling} from={from:?} long={long:?}"));
        match how {
            0..=2 => {
                self.doc.edit("Loudness", |p| match how {
                    0 => p.loudness = Some(Loudness { target, ceiling, ..Loudness::default() }),
                    1 => p.loudness.iter_mut().for_each(|l| (l.target, l.ceiling) = (target, ceiling)),
                    _ => p.loudness.iter_mut().for_each(|l| l.on = !l.on),
                });
            }
            _ => {
                let p = self.p();
                let print = loud::print(p, &self.rt);
                assert_eq!(print, loud::print(p, &self.rt), "the same sound, another print");
                let Some(l) = p.loudness.clone() else { return };
                let heard = loud::listen(p, &self.rt, from, from + long, &|_| true).expect("not stopped");
                let fitted = heard.fit(l.target, l.ceiling);
                if let Some(f) = &fitted {
                    let r = &f.after;
                    assert!(f.gain_db <= 30.0 && f.held_db >= -0.001 && r.loudness < l.target + 0.1 && r.peak < l.ceiling + 0.01, "{l:?}: {f:?}");
                }
                let gain_db = fitted.map_or(0.0, |f| f.gain_db);
                self.doc.note(|p| p.loudness.iter_mut().for_each(|l| l.found = Some(Found { print, target: l.target, ceiling: l.ceiling, gain_db })));
            }
        }
    }

    fn tracks(&mut self) {
        let (how, k, kind) = (self.dice.below(8), self.dice.below(6), self.dice.once_in(2));
        let level = self.envelope(Time::from_seconds(5.0), |d| d.between(-60.0, 12.0) as f32);
        let opacity = self.envelope(Time::from_seconds(5.0), |d| d.between(0.0, 1.0) as f32);
        self.journal.note(format!("track how={how} k={k} kind={kind}"));
        self.doc.edit("Track", |p| {
            let (nv, na) = (p.video_tracks.len(), p.audio_tracks.len());
            match how {
                0 | 1 if kind => drop(p.add_video_track("V")),
                0 | 1 => drop(p.add_audio_track("A")),
                2 if kind && nv > 1 => drop(p.video_tracks.remove(k % nv)),
                2 if na > 1 => drop(p.audio_tracks.remove(k % na)),
                3 if kind && nv > 1 => p.video_tracks.swap(k % nv, 0),
                3 if na > 1 => p.audio_tracks.swap(k % na, 0),
                4 | 5 => {
                    if let Some(t) = p.video_tracks.get_mut(k) {
                        (t.muted, t.solo) = (kind, k == 1);
                    }
                    if let Some(t) = p.audio_tracks.get_mut(k) {
                        (t.muted, t.solo) = (kind, k == 1);
                    }
                }
                6 => {
                    let other = p.video_tracks.get(k + 1).map(|t| t.id);
                    if let Some(t) = p.video_tracks.get_mut(k) {
                        t.opacity = opacity;
                        t.matte = other.map(|track| Matte { track, kind: if kind { MatteKind::Alpha } else { MatteKind::Luma }, invert: k == 2 });
                    }
                }
                _ => {
                    if let Some(t) = p.audio_tracks.get_mut(k) {
                        t.volume_db = level;
                    }
                }
            }
        });
    }

    fn settings(&mut self) {
        let (width, height) = *self.dice.pick(&[(320, 180), (180, 320), (2, 2), (128, 128), (426, 240)]);
        let frame_rate = *self.dice.pick(&[FrameRate::FPS_30, FrameRate::FPS_25, FrameRate::new(24_000, 1001), FrameRate::new(60, 1), FrameRate::new(1, 1), FrameRate::new(240, 1)]);
        let (sample_rate, channels) = *self.dice.pick(&[(48_000, 2), (44_100, 2), (8_000, 1), (96_000, 2), (48_000, 6)]);
        let mut motion_blur = self.dice.once_in(4).then(|| MotionBlur::new(self.dice.between(0.0, 1.0) as f32));
        if let Some(blur) = motion_blur.as_mut().filter(|_| self.eye.once_in(3)) {
            blur.turn(!blur.is_on());
        }
        let hdr = self.dice.once_in(4).then_some(Hdr { transfer: HdrTransfer::Hlg, peak: 1000.0 });
        let settings = ProjectSettings { width, height, frame_rate, sample_rate, channels, motion_blur, hdr };
        self.journal.note(format!("settings {settings:?}"));
        let (rt, resettled) = (&self.rt, self.dice.once_in(2));
        self.doc.edit("Settings", |p| {
            let before = p.clone();
            p.settings = settings;
            if resettled {
                attaching::resettle(&before, p, rt);
            }
        });
        self.rt.sync(&self.doc.project);
        self.sound.reset();
    }

    /// Crosses on a media, and what goes with them.
    /// Clips replaced in their places, another music, a template made and opened.
    fn templates(&mut self) {
        let label = "Robot";
        let places = slots::all(self.p(), &self.rt);
        let place = (!places.is_empty()).then(|| self.dice.pick(&places).clone());
        match (self.dice.below(12), place) {
            (0..=3, Some(place)) => {
                let media = self.media();
                let range = self.dice.once_in(2).then(|| (self.short(), self.short())).filter(|(a, b)| b > a);
                let best = self.dice.once_in(3).then(|| self.short());
                let choice = Choice { media, range, best };
                self.journal.note(format!("fill {:?} with {choice:?}", place.clips));
                let rt = &self.rt;
                self.doc.edit(label, |p| drop(slots::fill(p, rt, &place.clips, &choice)));
            }
            (4 | 5, Some(place)) => {
                let dt = self.shift();
                self.journal.note(format!("another passage {:?} {dt:?}", place.clips));
                let rt = &self.rt;
                self.doc.edit(label, |p| {
                    slots::slide(p, rt, &place.clips, dt);
                });
            }
            (6 | 7, Some(place)) => {
                self.journal.note(format!("empty {:?}", place.clips));
                let rt = &self.rt;
                self.doc.edit(label, |p| {
                    slots::empty(p, rt, &place.clips);
                    slots::number_cards(p, rt);
                });
            }
            (8, _) => {
                let (new, from) = (self.media(), self.short());
                let Some(old) = remusic::music(self.p(), &self.rt) else { return };
                self.journal.note(format!("music {new:?} from {from:?} instead of {old:?}"));
                let rt = &self.rt;
                self.doc.edit(label, |p| drop(remusic::change(p, rt, old, new, from)));
            }
            (9, _) => {
                // Not too many: a project of hundreds of tracks is another matter.
                if self.p().video_tracks.len() + self.p().audio_tracks.len() > 12 {
                    return;
                }
                let which = self.dice.below(STARTERS.len());
                self.journal.note(format!("starter {which}"));
                self.doc.edit(label, |p| template::pour(p, STARTERS[which].build()));
            }
            _ => {
                let without = template::brings(self.p(), &self.rt).into_iter().filter(|_| self.dice.once_in(2)).map(|(id, _)| id).collect();
                let taken = self.dice.once_in(4);
                self.journal.note(format!("template without {without:?}, taken {taken}"));
                let made = template::make(self.p(), &self.rt, &without);
                let path = self.folder.join("t.rvegt");
                let about = template::About::of(self.p(), &self.rt, "é");
                template::write(&path, &about, &made, None).expect("written");
                let (found, p) = template::open(&path, &self.folder.join("media")).expect("opened");
                assert_eq!((found.name, found.places), (about.name, about.places));
                let wrong = faults(&p);
                assert!(wrong.is_empty(), "the template: {wrong:?}");
                if taken {
                    self.take(p);
                }
            }
        }
        self.rt.sync(&self.doc.project);
    }

    fn attaching(&mut self) {
        let shown = self.picture();
        let media = if self.dice.once_in(20) { self.media() } else { edit::video_event(self.p(), shown).map_or(Id(999_999), |e| e.media) };
        let t = self.within(shown);
        let crosses: Vec<Id> = self.p().media_item(media).iter().flat_map(|m| &m.crosses).filter(|c| c.place.is_none()).map(|c| c.id).collect();
        let (cross, second) = (self.any_of(crosses.clone()), self.any_of(crosses.clone()));
        // Followed over a stretch, seen here and there.
        let (at, first) = (self.dice.below(400) as i64, [self.dice.between(-1.0, 1.0) as f32, self.dice.between(-0.6, 0.6) as f32]);
        let mut now = Motion { x: first[0], y: first[1], ..Motion::IDENTITY };
        let mut way = |n: usize| -> Vec<Option<Motion>> {
            let first = std::iter::once(Some(now));
            let mut then = Vec::new();
            for _ in 0..n {
                let d = &mut self.dice;
                (now.x, now.y) = (now.x + d.between(-0.01, 0.01) as f32, now.y + d.between(-0.01, 0.01) as f32);
                (now.scale, now.angle) = ((now.scale * d.between(0.97, 1.03) as f32).clamp(0.02, 50.0), now.angle + d.between(-2.0, 2.0) as f32);
                then.push((!d.once_in(9)).then_some(now));
            }
            first.chain(then).collect()
        };
        let (back, ahead) = (way(at.min(60) as usize), way(at as usize));
        // Something that is attached, or that can be.
        let mut things = attaching::all(self.p());
        if things.is_empty() || !self.dice.once_in(3) {
            let id = self.picture();
            things = vec![Thing::Clip(id), Thing::Frame(id)];
            let hosts = [Host::Clip(id), Host::Clip(shown), Host::Output].into_iter().chain(self.p().video_tracks.first().map(|t| Host::Track(t.id)));
            for host in hosts {
                things.push(Thing::Point { host, fx: self.dice.below(2), point: self.dice.pick(&["center", "?"]).to_string() });
                things.push(Thing::Mask { host, fx: self.dice.below(2), window: 0 });
                things.push(Thing::Window { host, layer: 0, window: 0 });
            }
        }
        let thing = self.dice.pick(&things).clone();
        let how = self.dice.below(17);
        let takes = [0; 4].map(|_| self.dice.once_in(2));
        let smooth = *self.dice.pick(&[0.0, 0.3, 2.0]);
        self.journal.note(format!("attaching how={how} media={media:?} crosses={crosses:?} {cross:?} {second:?} at={at} {thing:?} t={t:?} takes={takes:?} smooth={smooth}"));
        let rt = &self.rt;
        self.doc.edit("Attaching", |p| match how {
            0..=3 => {
                let id = p.new_id();
                let Some(m) = p.media.iter_mut().find(|m| m.id == media && m.crosses.len() < 5) else { return };
                let mut c = Cross::new(id, first, at);
                c.learn(at, &back, &ahead);
                m.crosses.push(c);
                thing.follow(p, rt, media, id, t, takes[0]);
            }
            4 => {
                if let Some(c) = p.media.iter_mut().flat_map(|m| &mut m.crosses).find(|c| c.id == cross) {
                    c.learn(at, &back, &ahead);
                }
            }
            5..=7 => drop(thing.follow(p, rt, media, cross, t, takes[0])),
            8 => thing.with_second(p, rt, takes[0].then_some(second), t),
            9 => thing.center(p, rt, t),
            10 => {
                if let Some(a) = thing.attach_mut(p) {
                    [a.position, a.size, a.rotation, a.hides] = takes;
                    a.smooth = smooth;
                }
            }
            11 => thing.leave(p, rt, t),
            12 => thing.to_keys(p, rt),
            // With a whole object that is cut out; put elsewhere on it; its way found again.
            13..=15 => {
                let id = p.new_id();
                let Some(m) = p.media.iter_mut().find(|m| m.id == media) else { return };
                if how == 13 && m.crosses.len() < 5 && let Some(c) = m.cutouts.last() {
                    m.crosses.push(Cross::on_object(id, c, 1.5));
                    thing.follow(p, rt, media, id, t, takes[0]);
                } else if let Some((cross, c)) = m.crosses.iter_mut().find_map(|x| Some((m.cutouts.iter().find(|c| Some(c.id) == x.cutout)?, x))).map(|(c, x)| (x, c)) {
                    if how == 14 { cross.put_on(at, first) } else { cross.goes_along(&object::path(c, &Measured::default(), 1.5, 25.0)) }
                }
            }
            _ => attaching::remove(p, rt, media, cross, t),
        });
    }

    /// Flat surfaces as if they had been followed, and clips laid on them.
    fn laying(&mut self) {
        let shown = self.picture();
        let media = if self.dice.once_in(20) { self.media() } else { edit::video_event(self.p(), shown).map_or(Id(999_999), |e| e.media) };
        let t = self.within(shown);
        let known: Vec<(Id, Id)> = self.p().media.iter().flat_map(|m| m.crosses.iter().filter(|c| c.surface.is_some() && c.place.is_none()).map(|c| (m.id, c.id))).collect();
        let (on, cross) = if known.is_empty() || self.dice.once_in(15) { (media, Id(999_998)) } else { *self.dice.pick(&known) };
        // Its corners go their own way, seen here and there; now and then they are those of nothing flat.
        let at = self.dice.below(400) as i64;
        let (x, y, w, h) = (self.dice.between(-1.0, 1.0), self.dice.between(-0.6, 0.6), self.dice.between(0.02, 0.8), self.dice.between(0.02, 0.8));
        let wild = if self.dice.once_in(6) { 1.0 } else { 0.25 };
        let first: Corners = [[-1.0, -1.0], [1.0, -1.0], [1.0, 1.0], [-1.0, 1.0]].map(|[a, b]: [f64; 2]| [x + w * (a + self.dice.between(-wild, wild)), y + h * (b + self.dice.between(-wild, wild))].map(|v| v as f32));
        let mut way = |n: usize| -> Vec<Option<Corners>> {
            let mut now = first;
            let mut all = vec![Some(first)];
            for _ in 0..n {
                let d = &mut self.dice;
                let by = [0, 1].map(|_| d.between(-0.01, 0.01));
                now = now.map(|p| [0, 1].map(|k| (f64::from(p[k]) + by[k] + 0.01 * w.min(h) * d.between(-1.0, 1.0)) as f32));
                all.push((!d.once_in(9)).then_some(now));
            }
            all
        };
        let (back, ahead) = (way(at.min(60) as usize), way(at as usize));
        let seen: Vec<Outline> = (0..6).map(|k| {
            let (x, y, radius) = (self.dice.between(0.0, 1.0) as f32, self.dice.between(0.0, 1.0) as f32, self.dice.between(0.0, 0.6) as f32);
            if k == 4 { Outline::nothing() } else { Outline::of(&(0..SIDE * SIDE).map(|i| ((i % SIDE) as f32 / SIDE as f32 - x).hypot((i / SIDE) as f32 / SIDE as f32 - y) - radius).collect::<Vec<_>>()) }
        }).collect();
        let (clip, how, yes) = (self.picture(), self.dice.below(22), [0; 2].map(|_| self.dice.once_in(2)));
        // A clip is laid on it, or a mask drawn.
        let masks: Vec<Thing> = attaching::masks(self.p());
        let thing = if masks.is_empty() || self.dice.once_in(2) { Thing::Clip(clip) } else { self.dice.pick(&masks).clone() };
        let fill = *self.dice.pick(&[Fill::Cover, Fill::Whole, Fill::Stretch]);
        let shape = (!self.dice.once_in(3)).then(|| *self.dice.pick(&[1.0f32, 16.0 / 9.0, 0.5, 0.01, 90.0]));
        let mut part = |most: f64| if self.dice.once_in(2) { 0.0 } else { self.dice.between(0.0, most) as f32 };
        let (soft, light, shine, round) = (part(0.5), part(1.0), part(1.0), part(1.0));
        let lay = Lay { fill, cut: yes[1], soft, front: self.dice.once_in(2), light, shine, ..Lay::default() };
        let (reach, moment) = (self.dice.below(40) as i64, at + self.dice.below(60) as i64 - 20);
        self.journal.note(format!("laying how={how} media={media:?} on={on:?} {cross:?} at={at} {first:?} {thing:?} t={t:?} {lay:?} {shape:?} {yes:?} round={round} moment={moment} reach={reach}"));
        let rt = &self.rt;
        self.doc.edit("Laying", |p| {
            if how < 4 {
                let id = p.new_id();
                let Some(m) = p.media.iter_mut().find(|m| m.id == media && m.crosses.len() < 5) else { return };
                let Some(mut c) = Cross::on_surface(id, &first, at) else { return };
                c.learn_surface(at, &back, &ahead);
                m.crosses.push(c);
                thing.lay_on(p, rt, media, id, t);
                return;
            }
            if let Some(c) = p.media.iter_mut().flat_map(|m| &mut m.crosses).find(|c| c.id == cross) {
                match how {
                    4 => c.learn_surface(at, &back, &ahead),
                    5 => drop(c.put_corners(at, &first.map(|q| q.map(f64::from)))),
                    6 => c.turn_surface(yes[0]),
                    7 => c.anchor_surface(),
                    8 => c.surface.iter_mut().for_each(|s| (s.shape, s.round) = (shape, round)),
                    14 | 15 => drop(c.put_moment(moment, &first.map(|q| q.map(f64::from)), reach)),
                    16 => c.edit_moments(|all| if yes[0] { all.clear() } else { all.truncate(1) }),
                    _ => {}
                }
            }
            match how {
                9 | 10 | 19 => drop(thing.lay_on(p, rt, on, cross, t)),
                20 => drop(attaching::all(p).into_iter().filter(|x| yes[0] || *x == thing).map(|x| x.take_surface(p)).count()),
                21 => {
                    let drawn: Vec<Thing> = attaching::all(p).into_iter().filter(|x| x.attach(p).is_some_and(|a| a.corners.is_some())).take(2).collect();
                    drawn.iter().for_each(|x| if yes[1] { x.to_keys(p, rt) } else { x.leave(p, rt, t) });
                }
                11 => drop(thing.follow(p, rt, on, cross, t, yes[0])),
                // What is seen of it, as if the engine had looked.
                17 | 18 => {
                    let id = p.new_id();
                    let m = p.media.iter_mut().find(|m| m.id == on && cutout::seen_of(&m.cutouts, cross).is_none());
                    if let Some(m) = m.filter(|m| m.crosses.iter().any(|c| c.id == cross)) {
                        let mut c = Cutout::new(id, Shown { picture: at, ..Shown::default() }, 1, seen[0].clone());
                        c.extend(true, seen[1..].iter().cloned());
                        c.surface = Some(cutout::Seen { cross, on: first });
                        m.cutouts.push(c);
                    }
                }
                12 => {
                    let laid = attaching::all(p).into_iter().find(|x| x.lay(p).is_some());
                    if let Some(a) = laid.and_then(|x| x.attach_mut(p)) {
                        a.lay = (!yes[0] || yes[1]).then_some(lay);
                    }
                }
                _ => {}
            }
        });
    }

    /// Cameras as if they had been worked out, and clips put in the place they filmed.
    fn in_the_scene(&mut self) {
        let shown = self.picture();
        let (media, t) = (edit::video_event(self.p(), shown).map_or(Id(999_999), |e| e.media), self.within(shown));
        let known: Vec<(Id, Id)> = self.p().media.iter().flat_map(|m| m.filmings.iter().map(|f| (m.id, f.id))).collect();
        let (on, filming) = if known.is_empty() || self.dice.once_in(15) { (media, Id(999_998)) } else { *self.dice.pick(&known) };
        let (clip, how, yes) = (self.picture(), self.dice.below(16), [0; 2].map(|_| self.dice.once_in(2)));
        // A walk, a turn of the head or nothing at all, among things on a ground and things in the air.
        let d = &mut self.dice;
        let kind = *d.pick(&[Kind::Moves, Kind::Moves, Kind::Turns, Kind::Still]);
        let lens = Lens { focal: d.between(0.3, 3.0), bend: if d.once_in(3) { d.between(-0.4, 0.1) } else { 0.0 } };
        let wild = if d.once_in(6) { 1.0 } else { 0.02 };
        let (mut at, mut axis) = ([d.between(-1.0, 1.0), d.between(-2.0, 0.5), 0.0], [0.0; 3]);
        let count = 1 + d.below(200);
        let eyes = (0..count).map(|_| {
            if kind == Kind::Moves { at = at.map(|v| v + d.between(-wild, wild)); at[2] += 0.05 }
            if kind != Kind::Still { axis = axis.map(|v| v + d.between(-wild, wild)) }
            (!d.once_in(20)).then(|| (Eye { turn: Turn::around(axis), at }, lens))
        }).collect();
        let spots = (0..d.below(80)).map(|k| {
            let first = d.below(count);
            Spot { at: [d.between(-6.0, 6.0), if k % 2 == 0 { 0.0 } else { d.between(-5.0, 1.0) }, d.between(0.5, 30.0)], first, end: first + 1 + d.below(60) }
        }).collect();
        let first = d.below(100) as i64;
        let camera = Camera { kind, eyes, zooms: d.once_in(5), spots, off: 0.0 };
        let (picture, q) = (first + d.below(count) as i64, [d.between(-0.9, 0.9), d.between(-0.5, 0.5)]);
        let stance = *d.pick(&[Stance::Standing, Stance::Flat, Stance::Facing]);
        let size = d.between(0.1, 8.0) as f32;
        let numbers = [d.between(-300.0, 300.0) as f32, d.between(-20.0, 200.0) as f32, d.between(-3.0, 3.0) as f32, 10f64.powf(d.between(-1.5, 2.0)) as f32];
        let part = [d.between(-0.9, 0.0), d.between(-0.5, 0.0), d.between(0.01, 0.9), d.between(0.01, 0.5)].map(|v| v as f32);
        let anywhere = Under { at: [d.between(-5.0, 5.0), d.between(-3.0, 0.0), d.between(-1.0, 20.0)], out: [0.0, 0.0, -1.0], on: *d.pick(&[On::Level, On::Wall, On::Slope, On::Air]) };
        self.journal.note(format!("in the scene how={how} media={media:?} on={on:?} {filming:?} {clip:?} {kind:?} {count} from {first} at={picture} {q:?} {stance:?} size={size} {numbers:?} {part:?} {anywhere:?} t={t:?} {yes:?}"));
        let rt = &self.rt;
        if how < 4 {
            // Learned in the background: no step of its own, then something is put there.
            let id = Id(self.doc.project.next_id.max(self.doc.baseline().next_id));
            let found = Filming::new(id, first, camera);
            self.doc.note(|p| {
                if let Some(m) = p.media.iter_mut().find(|m| m.id == media) {
                    filming::learn(m, found.clone());
                    p.next_id = p.next_id.max(id.0 + 1);
                }
            });
            let Some(under) = found.under(picture, q, 30.0) else { return };
            self.doc.edit("In the scene", |p| { filming::put(p, rt, clip, &Spotted { media, filming: id, picture, under, stance, size }, t); });
            return;
        }
        self.doc.edit("In the scene", |p| {
            let placed: Vec<Id> = p.video_tracks.iter().flat_map(|t| &t.events).map(|e| e.id).filter(|e| filming::place_of(p, *e).is_some()).collect();
            let clip = if yes[0] { clip } else { placed.first().copied().unwrap_or(clip) };
            let eye = p.media_item(on).and_then(|m| m.filmings.iter().find(|f| f.id == filming)).and_then(|f| f.eyes.iter().flatten().next().copied());
            match how {
                4..=6 => { filming::put(p, rt, clip, &Spotted { media: on, filming, picture, under: anywhere, stance, size }, t); }
                7..=10 => { filming::change(p, clip, |c| match how {
                    7 => (c.turned, c.raised) = (numbers[0], numbers[1]),
                    8 => (c.high, c.above) = (c.usual * size, numbers[2]),
                    9 => if let Some((eye, _)) = eye { if yes[1] { c.away(numbers[3], &eye) } else { c.onto(&anywhere, &eye) } },
                    _ => c.stand(stance),
                }); }
                11 => { filming::refit(p, clip, part); }
                12 => filming::leave(p, rt, clip, t),
                13 if yes[1] => filming::remove(p, rt, on, filming, t),
                _ => {}
            }
        });
    }

    /// Objects cut out as if the engine had found them: disks, seen here and there.
    fn cutting_out(&mut self) {
        let clip = self.picture();
        let media = if self.dice.once_in(10) { self.media() } else { edit::video_event(self.p(), clip).map_or(Id(999_999), |e| e.media) };
        let objects: Vec<Object> = self.p().media.iter().flat_map(|m| m.cutouts.iter().map(|c| Object { media: m.id, cutout: c.id })).collect();
        let object = if objects.is_empty() || self.dice.once_in(15) { Object { media, cutout: Id(999_998) } } else { *self.dice.pick(&objects) };
        let mut outlines = |n: usize| -> Vec<Outline> {
            let d = &mut self.dice;
            let (x, y, radius) = (d.between(-0.1, 1.1) as f32, d.between(-0.1, 1.1) as f32, d.between(0.0, 0.7) as f32);
            let disk = |k: usize| (0..SIDE * SIDE).map(|i| radius - ((i % SIDE) as f32 / SIDE as f32 - x - 0.01 * k as f32).hypot((i / SIDE) as f32 / SIDE as f32 - y)).collect::<Vec<_>>();
            (0..n).map(|k| if d.once_in(6) { Outline::nothing() } else { Outline::of(&disk(k)) }).collect()
        };
        let (first, ahead, back) = (outlines(1), outlines(5), outlines(3));
        let (picture, step, how) = (self.dice.below(200) as i64, 1 + self.dice.below(3) as i64, self.dice.below(11));
        let host = *self.dice.pick(&[Host::Clip(clip), Host::Clip(clip), Host::Output]);
        let (soft, grow, invert) = (self.dice.between(0.0, 0.5) as f32, self.dice.between(-0.2, 0.2) as f32, self.dice.once_in(4));
        self.journal.note(format!("cutting out how={how} media={media:?} {object:?} {host:?} picture={picture} step={step} soft={soft} grow={grow} invert={invert}"));
        self.doc.edit("Cut out an object", |p| {
            let window = |p: &mut Project, object: Object| {
                let around = Window::around(object);
                let shape = WindowShape { soft, grow, ..around.shape.value_at(Time::ZERO) };
                let mask = PluginRef { mask: vec![Window { invert, shape: Envelope::constant(shape), ..around }], ..PluginRef::new("rveg.mask", Default::default()) };
                match host {
                    Host::Clip(id) => edit::video_event_mut(p, id).into_iter().for_each(|e| e.fx.push(mask.clone())),
                    _ => p.video_output_fx.push(mask),
                }
            };
            match how {
                0..=2 => {
                    let id = p.new_id();
                    let Some(m) = p.media.iter_mut().find(|m| m.id == media && m.cutouts.len() < 5) else { return };
                    let shown = Shown { picture, clicks: vec![Click { at: [0.1, -0.2], out: false }], ..Shown::default() };
                    m.cutouts.push(Cutout::new(id, shown, step, first[0].clone()));
                    window(p, Object { media, cutout: id });
                }
                3 => window(p, object),
                4..=6 => {
                    if let Some(c) = p.media.iter_mut().flat_map(|m| &mut m.cutouts).find(|c| c.id == object.cutout && c.outlines.len() < 200) {
                        if how != 5 {
                            c.extend(true, ahead);
                        }
                        // There is nothing before the first picture of a file.
                        let room = (c.first / c.step).max(0) as usize;
                        c.extend(false, back.into_iter().take(room));
                        c.stopped = invert;
                    }
                }
                // Changed in a picture; what was changed gets to others, then to all of them.
                7..=9 => {
                    if let Some(c) = p.media.iter_mut().flat_map(|m| &mut m.cutouts).find(|c| c.id == object.cutout) {
                        let at = c.nearest(picture);
                        assert!(c.outline(at).is_some(), "no outline at {at}");
                        let change = Change { at: [0.1, -0.2], to: invert.then_some([0.3, 0.1]), out: how == 8, choice: step as usize };
                        match (how, c.pending().and_then(|s| Some((s.picture, s.carried?)))) {
                            (9, Some((of, [a, b]))) if !invert => {
                                let [a, b] = [a.min(at), b.max(at)];
                                c.put(a, first[0].clone());
                                c.put(b, first[0].clone());
                                c.carry(of, Some([a, b]));
                            }
                            (9, Some((of, _))) => c.carry(of, None),
                            _ => c.change(at, change, first[0].clone()),
                        }
                    }
                }
                _ => cutout::remove(p, object),
            }
        });
    }

    /// Clips put in time with each other as if their sounds had been compared, wherever they were found;
    /// or media, on a timeline of their own.
    fn same_moment(&mut self) {
        let ids: Vec<Id> = (0..1 + self.dice.below(5)).map(|_| self.clip()).collect();
        let few = self.p().timeline_names().len() < 5;
        let media: Vec<Id> = if self.dice.once_in(3) && few { (0..1 + self.dice.below(4)).map(|_| self.media()).collect() } else { Vec::new() };
        let media: Vec<Id> = media.iter().enumerate().filter(|(i, m)| !media[..*i].contains(m)).map(|(_, m)| *m).collect();
        let first = self.dice.once_in(2).then_some(ids[0]);
        let clips = Clips::of(self.p(), &self.rt, &ids, first);
        let recordings: Vec<Recording> = media.iter().filter_map(|m| Recording::of(&self.rt, *m)).collect();
        let count = if media.is_empty() { clips.recordings.len() } else { recordings.len() };
        let mut moments: Vec<Moment> = vec![Vec::new(); 2];
        for i in 0..count {
            let at = *self.dice.pick(&[0.0, 0.001, -0.02, 1.0, -3.7, 12.34, 3600.0]);
            let rate = 1.0 + *self.dice.pick(&[0.0, 0.0, 3e-6, -4e-5, 4e-4]);
            let k = self.dice.below(5).min(1);
            let clock = if moments[k].is_empty() { Clock::SAME } else { Clock { at, rate } };
            moments[k].push((i, clock));
        }
        moments.retain(|m| m.len() > 1);
        // The clips can change while their sounds are compared.
        let gone = self.dice.once_in(5).then(|| ids[self.dice.below(ids.len())]);
        self.journal.note(format!("same moment {ids:?} {media:?} {moments:?} gone={gone:?}"));
        let rt = &self.rt;
        self.doc.edit("Robot", |p| {
            if media.is_empty() {
                edit::delete(p, gone.as_slice());
                let done = clips.align(p, rt, &moments);
                assert!(done.moved < done.together.len().max(1), "{done:?}");
            } else {
                let _ = same_moment::multicam(p, rt, &media, &recordings, &moments, "Multicam");
            }
        });
        self.rt.sync(&self.doc.project);
    }

    /// Several versions in a clip: one more, another one played, clips stacked or spread again.
    fn takes(&mut self) {
        let with: Vec<Id> = self.clips().into_iter().filter(|id| !takes::list(self.p(), *id).is_empty()).collect();
        let how = self.dice.below(9);
        let id = if with.is_empty() || how < 3 { self.clip() } else { *self.dice.pick(&with) };
        let all = takes::list(self.p(), id);
        let take = if all.is_empty() || self.dice.once_in(12) { Id(self.dice.below(400) as u64) } else { self.dice.pick(&all).id };
        let rt = &self.rt;
        let span = edit::span(self.p(), id).map(|s| (s.0, s.1));
        match how {
            0 | 1 => {
                let media = self.media();
                let range = self.dice.once_in(2).then(|| (self.short(), self.short())).filter(|(a, b)| b > a);
                self.journal.note(format!("take of {id:?}: {media:?} {range:?}"));
                let rt = &self.rt;
                self.doc.edit("Robot", |p| if p.can_place(media) { let _ = takes::add(p, rt, id, &Piece::of(media, range), ""); });
            }
            2 => {
                let ids = self.selection();
                self.journal.note(format!("stack {ids:?}"));
                let rt = &self.rt;
                self.doc.edit("Robot", |p| { let _ = takes::stack(p, rt, &ids); });
            }
            3 => {
                self.journal.note(format!("spread the takes of {id:?}"));
                self.doc.edit("Robot", |p| drop(takes::spread(p, rt, id)));
            }
            4 => {
                self.journal.note(format!("remove take {take:?} of {id:?}"));
                self.doc.edit("Robot", |p| drop(takes::remove(p, rt, id, take)));
            }
            5 => {
                self.journal.note(format!("keep the take that plays of {id:?}"));
                self.doc.edit("Robot", |p| takes::keep_playing(p, id));
            }
            _ => {
                // To another one and back: what plays is the same again.
                let back = all.iter().find(|t| t.playing).map(|t| t.id);
                self.journal.note(format!("take {take:?} of {id:?}, back={}", how == 6));
                let before = self.p().clone();
                self.doc.edit("Robot", |p| {
                    drop(takes::play(p, rt, id, take));
                    if let Some(back) = back.filter(|_| how == 6) {
                        drop(takes::play(p, rt, id, back));
                    }
                });
                if how == 6 {
                    let place = |p: &Project| edit::video_event(p, id).map(|e| (e.media, e.take_offset, e.camera, e.pan_crop.clone(), e.takes.as_ref().map(|t| t.playing)));
                    assert_eq!(place(&before), place(self.p()), "there and back");
                }
                assert_eq!(span, edit::span(self.p(), id).map(|s| (s.0, s.1)), "a take changes no length");
            }
        }
        self.rt.sync(&self.doc.project);
    }

    /// A sound of a recording taken apart, played in parts, whole again; its file may be missing, or have too few sounds.
    fn taking_apart(&mut self) {
        let id = self.clip();
        let how = self.dice.below(12);
        let known = apart::recorded(self.p(), id);
        let of = if known.is_empty() { self.dice.below(3) } else { self.dice.pick(&known).0 };
        let split = *self.dice.pick(&Split::ALL);
        let media = streams::of_clip(self.p(), id).first().and_then(|s| edit::audio_event(self.p(), s.1)).map(|e| e.media);
        match (how, media) {
            (0..=7, Some(media)) => {
                let own = self.rt.own_sounds(media);
                let missing = split.kind().filter(|k| self.p().media_item(media).is_some_and(|m| m.taken_apart(of, *k).is_none()));
                if let Some(kind) = missing.filter(|_| of < own) {
                    let path = if self.dice.once_in(3) { self.folder.join("gone.mka") } else { self.folder.with_file_name("parts.mka") };
                    let span = self.dice.once_in(2).then(|| (self.time().max(Time::ZERO), self.short())).map(|(a, long)| (a, a + long.max(self.frame())));
                    let silent = kind.parts().iter().copied().filter(|_| self.dice.once_in(4)).collect();
                    let new = Apart { of, first: 0, kind, path, span, gain: *self.dice.pick(&[1.0, 1.7]), silent };
                    self.journal.note(format!("take {of} of {media:?} apart: {new:?}"));
                    self.doc.note(|p| { let _ = apart::add(p, media, own, new.clone()); });
                    self.rt.sync(&self.doc.project);
                }
                self.journal.note(format!("sound {of} of {id:?} as {split:?}"));
                let span = edit::span(self.p(), id).map(|s| (s.0, s.1));
                let rt = &self.rt;
                let mut changed = false;
                self.doc.edit("Robot", |p| changed = apart::play(p, rt, id, of, split));
                let still = edit::span(self.p(), id).map(|s| (s.0, s.1));
                assert!(still.is_none() || still == span, "its parts have its length");
                let any = self.p().audio_tracks.iter().flat_map(|t| &t.events).any(|e| e.media == media && self.p().media_item(media).is_some_and(|m| m.recorded(e.stream) == of));
                assert!(!changed || any, "a sound taken apart is still played");
                let _ = apart::lacking(self.p(), &self.rt);
            }
            (8..=10, _) => {
                let ids = self.selection();
                self.journal.note(format!("the original sound of {ids:?}"));
                let rt = &self.rt;
                self.doc.edit("Robot", |p| apart::put_back(p, rt, &ids));
                assert!(ids.iter().all(|id| apart::recorded(self.p(), *id).iter().all(|(of, _)| apart::split_of(self.p(), *id, *of) == Some(Split::Whole))), "every sound is whole again");
            }
            (_, Some(media)) => {
                self.journal.note(format!("forget the parts of {media:?}"));
                let rt = &self.rt;
                self.doc.edit("Robot", |p| apart::forget(p, rt, media));
            }
            _ => {}
        }
        self.rt.sync(&self.doc.project);
    }

    /// Folders of tracks: made, joined, left, moved, muted, taken away.
    fn folders(&mut self) {
        let kind = if self.dice.once_in(2) { edit::Kind::Video } else { edit::Kind::Audio };
        let every: Vec<Id> = [edit::Kind::Video, edit::Kind::Audio].into_iter().flat_map(|k| folders::lanes(self.p(), k)).map(|l| l.0).collect();
        let mut ids: Vec<Id> = every.iter().copied().filter(|_| self.dice.once_in(3)).collect();
        ids.extend(self.dice.once_in(6).then_some(Id(3)));
        let known: Vec<Id> = self.p().folders.iter().map(|f| f.id).collect();
        let folder = if known.is_empty() { Id(2) } else { *self.dice.pick(&known) };
        let (how, at) = (self.dice.below(9), self.dice.below(8));
        let into = self.dice.once_in(2).then_some(folder);
        self.journal.note(format!("folder how={how} {folder:?} {ids:?} {kind:?} at={at} into={into:?}"));
        let same = |p: &Project| {
            let mut all: Vec<Id> = [edit::Kind::Video, edit::Kind::Audio].into_iter().flat_map(|k| folders::lanes(p, k)).map(|l| l.0).collect();
            all.sort();
            all
        };
        let before = same(self.p());
        self.doc.edit("Robot", |p| match how {
            0 | 1 => { let _ = folders::make(p, &ids, "Folder"); }
            2 | 3 => folders::move_tracks(p, &ids, kind, at, into),
            4 => folders::join(p, &ids, folder),
            5 => folders::leave(p, &ids),
            6 => folders::dissolve(p, folder),
            7 => folders::toggle_mute(p, folder),
            _ => folders::toggle_solo(p, folder),
        });
        assert_eq!(before, same(self.p()), "no track is lost");
    }

    /// From one camera of a clip to another, or clips made one with cameras.
    fn cameras(&mut self) {
        let of = |s: &Self, id: Id| edit::video_event(s.p(), id).map(|e| (e.start, e.length, s.rt.cameras(e.media).iter().map(|c| c.track).collect::<Vec<Id>>())).filter(|e| e.2.len() > 1);
        let all: Vec<Id> = self.p().video_tracks.iter().flat_map(|t| &t.events).map(|e| e.id).filter(|id| of(self, *id).is_some()).collect();
        let few = self.p().timeline_names().len() < 5;
        let mut ids: Vec<Id> = self.p().video_tracks.iter().flat_map(|t| &t.events).map(|e| e.id).collect();
        ids.retain(|_| self.dice.once_in(3));
        let rt = &self.rt;
        if all.is_empty() || (few && self.dice.once_in(8)) {
            let can = cameras::can_gather(self.p(), rt, &ids);
            self.journal.note(format!("gather {ids:?} {can}"));
            if few && can {
                self.doc.edit("Robot", |p| assert!(cameras::gathered(p, rt, &ids, "Gathered").is_some()));
            }
        } else {
            // A few cuts one after the other, as while it plays.
            let mut id = *self.dice.pick(&all);
            for _ in 0..1 + self.dice.below(6) {
                let Some((start, length, cams)) = of(self, id) else { break };
                let camera = (!self.dice.once_in(6)).then(|| *self.dice.pick(&cams));
                let rate = self.p().settings.frame_rate;
                let t = rate.time_of_frame(rate.frame_at(start + length.scale(self.dice.between(-0.1, 1.1))));
                let whole = self.dice.once_in(4);
                self.journal.note(format!("camera {camera:?} of {id:?} at {t:?} whole={whole}"));
                let (before, end) = (self.p().clone(), start + length);
                let mut done = None;
                self.doc.edit("Robot", |p| done = if whole { cameras::show(p, &[id], camera).pop() } else { cameras::cut_to(p, id, camera, t) });
                match done.and_then(|id| edit::video_event(self.p(), id)) {
                    None => assert!(*self.p() == before, "nothing changes"),
                    Some(e) => {
                        let at = if whole { start } else { t.max(start) };
                        assert!(e.camera == camera && e.start <= at && e.end() >= end, "{e:?} from {at:?} to {end:?}");
                        id = e.id;
                    }
                }
            }
        }
        self.rt.sync(&self.doc.project);
    }

    /// Timelines: a new one, a part of this one in its own, a copy, another one opened or taken away.
    fn timelines(&mut self) {
        let names: Vec<Id> = self.p().timeline_names().into_iter().map(|t| t.0).collect();
        let which = (!names.is_empty()).then(|| *self.dice.pick(&names));
        let how = self.dice.below(12);
        // Never too many: the pictures would take forever.
        let few = names.len() < 5;
        let (ids, clip) = (self.selection(), self.clip());
        self.journal.note(format!("timelines {how} {which:?} {ids:?} {clip:?}"));
        match (how, which) {
            (0, _) if few => {
                let mut new = None;
                self.doc.edit("Robot", |p| new = Some(timelines::add(p, "New")));
                new.map(|id| self.doc.go_to(id));
            }
            (1..=3, _) if few => {
                self.doc.edit("Robot", |p| drop(timelines::nest(p, &ids, "Nested")));
            }
            (4, _) => {
                let rt = &self.rt;
                self.doc.edit("Robot", |p| drop(timelines::unnest(p, rt, clip)));
            }
            (5, Some(id)) if few => {
                self.doc.edit("Robot", |p| {
                    let _ = timelines::duplicate(p, id, "Copy");
                });
            }
            (6, Some(id)) => {
                self.doc.edit("Robot", |p| timelines::remove_media(p, &[id]));
            }
            (7, _) if few => {
                let mut other = self.p().clone();
                (other.settings.width, other.settings.height) = (90, 160);
                self.doc.edit("Robot", |p| {
                    let _ = timelines::version(p, "Upright", other);
                });
            }
            (_, Some(id)) => {
                let (before, dirty) = (self.p().clone(), self.doc.is_dirty());
                self.doc.go_to(id);
                assert_eq!(self.doc.is_dirty(), dirty, "nothing to save");
                before.open_timeline.map(|open| self.doc.go_to(open));
                assert!(*self.p() == before, "there and back");
                self.doc.go_to(id);
            }
            _ => {}
        }
        self.rt.sync(&self.doc.project);
    }

    /// Back and forth in the history, or through a file.
    fn history(&mut self) {
        match self.dice.below(5) {
            0..=2 => {
                let n = 1 + self.dice.below(6);
                self.journal.note(format!("undo and redo {n} times"));
                let before = self.doc.project.clone();
                let done = (0..n).take_while(|_| self.doc.undo().is_some()).count();
                self.check("after undoing");
                let again = (0..done).filter(|_| self.doc.redo().is_some()).count();
                assert_eq!(done, again, "as many steps redone as undone");
                // Seen where the last step was made: back where one was.
                before.open_timeline.map(|open| self.doc.go_to(open));
                assert!(self.doc.project == before, "redoing everything gives the project back");
                (0..self.dice.below(n)).for_each(|_| drop(self.doc.undo()));
            }
            _ => {
                self.journal.note("save and open again".into());
                if let Some(p) = settled(self.p()) {
                    self.take(p);
                }
                let file = self.folder.join("robot.rveg");
                self.doc.save_as(&file).unwrap();
                let again = Document::open(&file).unwrap();
                same(self.p(), &again.project, "saved and read again");
                assert_eq!(again.damage, None, "a project just saved");
                self.doc = again;
            }
        }
        self.rt.sync(&self.doc.project);
    }

    /// What must be true of any project.
    fn check(&self, when: &str) {
        let faults = faults(self.p());
        assert!(faults.is_empty(), "{when}: {faults:#?}");
        self.words(when);
    }

    /// The chapters and the subtitles that a movie would have, whatever part of it is made.
    fn words(&self, when: &str) {
        use rveg_engine::chapters::{self, Chapters};
        use rveg_engine::order::{Captions, Order};
        use rveg_engine::subtitles;
        let p = self.p();
        let end = p.duration().max(Time::from_seconds(1.0));
        for span in [(Time::ZERO, end), (end.scale(0.3), end.scale(0.6))] {
            let long = span.1 - span.0;
            for which in [Chapters::Named, Chapters::Color(MarkerColor::Red)] {
                let all = chapters::of(p, which, span);
                assert!(all.is_empty() || (all[0].from == Time::ZERO && all.last().is_some_and(|c| c.to == long)), "{when}: {all:?}");
                assert!(all.iter().all(|c| c.to > c.from && !c.title.is_empty()) && all.windows(2).all(|w| w[0].to == w[1].from), "{when}: {all:?}");
                let y = chapters::for_youtube(p, which, span);
                assert_eq!((y.text.lines().count(), y.kept == 0), (y.kept, all.is_empty()), "{when}: {y:?}");
            }
            let found = subtitles::streams(p, span);
            for s in &found {
                let cues = subtitles::parse(&s.text);
                assert!(cues.windows(2).all(|w| w[0].end <= w[1].start) && cues.iter().all(|c| c.start >= Time::ZERO && c.end <= long + Time::from_millis(1)), "{when}: {}", s.text);
            }
            let files = subtitles::files_beside(std::path::Path::new("a.mp4"), &found);
            let different: std::collections::HashSet<_> = files.iter().collect();
            assert_eq!((files.len(), different.len()), (found.len(), found.len()), "{when}: {files:?}");
        }
        let own = Order { captions: Captions::File, ..Order::default() }.project(p);
        assert!(subtitles::streams(&own, (Time::ZERO, end)).is_empty() && faults(&own).is_empty(), "{when}: without its subtitles");
    }

    /// What is said to have changed since the last time: something, if and only if something did, and
    /// clips that are there.
    fn compare(&mut self) {
        let p = self.p();
        for (a, b) in [(&self.former, p), (p, &self.former)] {
            let c = changes::between(a, b);
            assert_eq!(c.is_empty(), changes::same(a, b), "told and different: {:?}", c.all);
            let clips = |p: &Project| p.each_timeline().flat_map(|t| t.video.iter().flat_map(|t| &t.events).map(|e| e.id).chain(t.audio.iter().flat_map(|t| &t.events).map(|e| e.id))).collect::<HashSet<Id>>();
            let (was, is) = (clips(a), clips(b));
            assert!(c.before.keys().all(|id| was.contains(id)) && c.after.keys().all(|id| is.contains(id)), "clips that differ are there");
            // What is only on one side is said to be, unless the very same clip is in its place on the
            // other: taken away then put back, only its number is new.
            let gone: Vec<Id> = was.difference(&is).filter(|id| !c.before.contains_key(id)).copied().collect();
            let new: Vec<Id> = is.difference(&was).filter(|id| !c.after.contains_key(id)).copied().collect();
            let (left, put) = (without_numbers(a, &gone), without_numbers(b, &new));
            assert!(left == put, "clips that are gone: {gone:?} {left:#?}\nclips that are new: {new:?} {put:#?}\n{:?}", c.all);
            assert!(c.all.iter().all(|c| c.count > 0 || c.what == changes::What::MediaTidied), "{:?}", c.all);
        }
        self.former = p.clone();
    }

    fn look(&mut self) {
        let p = &self.doc.project;
        let t = self.dice.between(-0.5, p.duration().seconds() + 1.0);
        let scale = 90.0 / p.settings.height.max(1) as f32;
        let q = Quality { motion_blur: self.dice.once_in(3), ..Quality::preview(scale.min(1.0)) };
        self.journal.note(format!("look at {t} {q:?}"));
        let frame = render_at(&self.doc.project, &self.rt, Time::from_seconds(t), q);
        assert_eq!(frame.size(), output_size(&p.settings, q), "size of the picture");
        let wrong = frame.pixels().iter().filter(|p| ![p.r, p.g, p.b, p.a].iter().all(|v| v.is_finite())).count();
        assert_eq!(wrong, 0, "pixels that are no numbers");
    }

    /// A frame whose print has not changed since the last time has the same picture; from time to
    /// time, another frame.
    fn watch(&mut self) {
        let p = &self.doc.project;
        let print = |index: i64, q: Quality| frame_prints(p, &self.rt, q, index, 1, 1)[0];
        // The timeline that is open now may be much larger.
        let small = |q: Quality| output_size(&p.settings, q).1 <= 360;
        let again = self.watched.take().filter(|w| !self.eye.once_in(8) && small(w.1));
        let (index, q) = match again {
            Some((index, q, before, picture)) if print(index, q) == before => {
                self.journal.note(format!("frame {index} should be the same, {q:?}"));
                let now = render_frame(p, &self.rt, index, q);
                assert!(now == picture, "frame {index} has changed, its print has not ({q:?})");
                self.watched = Some((index, q, before, picture));
                self.journal.same.fetch_add(1, Ordering::Relaxed);
                return;
            }
            Some((index, q, ..)) => (index, q),
            None => {
                let t = self.eye.between(0.0, p.duration().seconds());
                let q = Quality { motion_blur: self.eye.once_in(3), ..Quality::preview((60.0 / p.settings.height.max(1) as f32).min(1.0)) };
                (p.settings.frame_rate.frame_at(Time::from_seconds(t)), q)
            }
        };
        self.journal.note(format!("watch frame {index}, {q:?}"));
        self.watched = Some((index, q, print(index, q), render_frame(p, &self.rt, index, q)));
    }

    /// Writes the edit for other programs, and opens what was written.
    fn send(&mut self) {
        use exchange::{Form, Program, Sending, send};
        // Only what is quickly made: what follows a detail does it at each frame.
        let p = self.p();
        let long = p.duration().seconds();
        if long * p.settings.frame_rate.fps() > 2e5 {
            return;
        }
        // Nothing is rendered without FFmpeg, which not every machine that runs the tests has.
        // A tiny picture takes its time all the same, and each clip may be a film of its own.
        let pixels = (p.settings.width * p.settings.height).max(10_000);
        let short = rveg_media::tools().is_some() && long * p.settings.frame_rate.fps() < 1e3 && long * f64::from(pixels) < 1.2e5;
        let forms = [(Form::Fcp7, "sent.xml"), (Form::Edl, "sent.edl"), (Form::Fcpx, "sent.fcpxml"), (Form::Otio, "sent.otio"), (Form::CapCut, "sent"), (Form::Clips, "clips")];
        let (form, name) = forms[self.eye.below(if short { 6 } else { 5 })];
        let program = Program::ALL[self.eye.below(Program::ALL.len())];
        let (render, texts) = (short && self.eye.once_in(2), self.eye.once_in(2));
        let to = Sending { program, form, to: self.folder.join(name), base: self.rt.base_dir.clone(), render, texts };
        self.journal.note(format!("send the edit: {to:?}"));
        let p = self.p();
        let settled = exchange::settled(p, &self.rt);
        assert!(!exchange::follows(&settled), "something still follows a cross");
        drop(settled);
        self.journal.note("  it is settled".into());
        let written = match send(p, &self.rt, &to, &Default::default(), &|_, _| {}, &rveg_engine::export::render_coded) {
            Ok(written) => written,
            Err(e) => {
                assert!(self.clips().is_empty(), "the edit could not be written: {e}");
                return;
            }
        };
        if form == Form::Clips {
            return;
        }
        let _ = written.left.lines();
        for file in &written.files {
            self.journal.note(format!("  it is written, open {file:?}"));
            match exchange::open(file, &[], &|_, _| {}) {
                Ok(o) => assert!(faults(&o.project).is_empty(), "{file:?}: {:#?}", faults(&o.project)),
                // What it holds may all have stayed behind.
                Err(e) => assert!(e.contains("no edit was found"), "{file:?}: {e}"),
            }
        }
    }

    fn listen(&mut self) {
        let s = &self.doc.project.settings;
        let mut at = (self.dice.between(-0.2, self.doc.project.duration().seconds() + 0.5) * f64::from(s.sample_rate)) as i64;
        self.journal.note(format!("listen from {at}"));
        let mut block = AudioBuffer::new(s.channels, 512);
        for _ in 0..6 {
            self.sound.render(&self.doc.project, &self.rt, at, &mut block);
            for c in 0..block.channels() {
                let loudest = block.channel(c).iter().fold(0.0f32, |m, v| if v.is_finite() { m.max(v.abs()) } else { f32::INFINITY });
                assert!(loudest < 1e6, "sound of channel {c}: {loudest}");
                let most = self.doc.project.loudness.as_ref().and_then(|l| l.level()).map_or(f32::MAX, |l| rveg_audio::db_to_gain(l.1));
                assert!(loudest <= most * 1.0001, "sound of channel {c}: {loudest} over {most}");
            }
            at += 512;
        }
    }
}

fn beats_through(env: &Envelope<f64>) -> f64 {
    env.value_at(Time::ZERO).abs()
}

/// The two projects are the same, down to the last digit of a number: reading one back from its text
/// may change it by a hair.
fn same(a: &Project, b: &Project, what: &str) {
    if a == b {
        return;
    }
    // What was put in a scene for something that is no more is not kept.
    let (mut a, mut b) = (a.clone(), b.clone());
    [&mut a, &mut b].into_iter().for_each(filming::sweep);
    let near = |x: &str, y: &str| {
        let number = |l: &str| l.rsplit([' ', ':']).next().and_then(|v| v.trim_end_matches(',').parse::<f64>().ok());
        x == y || number(x).zip(number(y)).is_some_and(|(x, y)| (x - y).abs() <= 1e-12 * x.abs().max(y.abs()))
    };
    let (a, b) = (format!("{a:#?}"), format!("{b:#?}"));
    let differs: Vec<_> = a.lines().zip(b.lines()).filter(|(x, y)| !near(x, y)).take(5).collect();
    assert!(differs.is_empty() && a.lines().count() == b.lines().count(), "{what}: {differs:#?}");
}

/// Slowed down again and again, a clip has hidden points years after its end: reading a file brings
/// them back. `None`: nothing is that far.
fn settled(p: &Project) -> Option<Project> {
    fn far(v: &Value) -> bool {
        match v {
            Value::Number(n) => n.as_i64().is_some_and(|i| i.unsigned_abs() >= Time::from_seconds(1e8).0 as u64),
            Value::Array(all) => all.iter().any(far),
            Value::Object(all) => all.values().any(far),
            _ => false,
        }
    }
    let text = document::to_json(p);
    far(&serde_json::from_str(&text).unwrap()).then(|| document::from_json(&text).unwrap())
}

fn read_again(p: &Project, what: &str) {
    let before = settled(p).unwrap_or_else(|| p.clone());
    same(&before, &document::from_json(&document::to_json(&before)).unwrap(), what);
}

/// These clips and their places, but for their numbers and those of their groups.
fn without_numbers(p: &Project, ids: &[Id]) -> Vec<String> {
    let mut all = Vec::new();
    for t in p.each_timeline() {
        for (track, e) in t.video.iter().flat_map(|t| t.events.iter().map(|e| (t.id, e))).filter(|(_, e)| ids.contains(&e.id)) {
            all.push(format!("{track:?} {:?}", VideoEvent { id: Id(0), group: None, ..e.clone() }));
        }
        for (track, e) in t.audio.iter().flat_map(|t| t.events.iter().map(|e| (t.id, e))).filter(|(_, e)| ids.contains(&e.id)) {
            all.push(format!("{track:?} {:?}", AudioEvent { id: Id(0), group: None, ..e.clone() }));
        }
    }
    all.sort_unstable();
    all
}

fn faults(p: &Project) -> Vec<String> {
    let mut all = p.validate().err().unwrap_or_default();
    for m in &p.media {
        all.extend(m.crosses.iter().filter_map(|c| {
            let place = c.place.as_ref()?;
            let Some(f) = m.filmings.iter().find(|f| f.id == place.filming) else { return Some(format!("{:?}: in a place without a camera", c.id)) };
            let first = (f.first..=f.last()).find(|i| f.eye(*i).is_some())?;
            (c.surface.is_none() || c.placed_at((first - c.first) as f64 + c.first as f64).is_none()).then(|| format!("{:?}: not where its camera sees it", c.id))
        }));
    }
    // A damaged project keeps instants up to three years; adding a few of them is allowed.
    let far = Time::from_seconds(2.1e9);
    let mut clip = |id: Id, start: Time, length: Time, offset: Time, rate: f64, velocity: &Option<Envelope<f64>>, fades: [&Fade; 2]| {
        if start < Time::ZERO || start > far || length > far || offset > far || offset < Time::ZERO - far {
            all.push(format!("{id:?}: starts at {}, lasts {}, from {}", start.seconds(), length.seconds(), offset.seconds()));
        }
        if !(1e-4..=1e4).contains(&rate) {
            all.push(format!("{id:?}: rate {rate}"));
        }
        if let Some(v) = velocity {
            all.extend(curve(v, |x| x.is_finite() && x.abs() < 1e4).map(|e| format!("{id:?}: speed {e}")));
        }
        if fades.iter().any(|f| f.length < Time::ZERO) {
            all.push(format!("{id:?}: fades {fades:?}"));
        }
    };
    for e in p.video_tracks.iter().flat_map(|t| &t.events) {
        clip(e.id, e.start, e.length, e.take_offset, e.playback_rate, &e.velocity, [&e.fade_in, &e.fade_out]);
    }
    for e in p.audio_tracks.iter().flat_map(|t| &t.events) {
        clip(e.id, e.start, e.length, e.take_offset, e.playback_rate, &e.velocity, [&e.fade_in, &e.fade_out]);
    }
    for e in p.video_tracks.iter().flat_map(|t| &t.events) {
        if let Some(pc) = &e.pan_crop {
            all.extend(curve(&pc.frame, |r| [r.center_x, r.center_y, r.width, r.height, r.rotation].iter().all(|v| v.is_finite()) && r.width > 0.0 && r.height > 0.0).map(|m| format!("{:?}: frame {m}", e.id)));
        }
        all.extend(curve(&e.opacity, |v| (0.0..=1.0).contains(v)).map(|m| format!("{:?}: opacity {m}", e.id)));
    }
    let sane = |m: &Motion| [m.x, m.y, m.angle].iter().all(|v| v.is_finite() && v.abs() < 1e6) && (1e-4..1e6).contains(&m.scale);
    for c in p.media.iter().flat_map(|m| &m.crosses) {
        if c.path.is_empty() || !c.path.iter().all(sane) || !c.fixes.is_sorted() || c.hidden.iter().any(|(a, b)| a > b) {
            all.push(format!("cross {:?}: {} pictures from {}, put at {:?}, hidden {:?}", c.id, c.path.len(), c.first, c.fixes, c.hidden));
        }
    }
    for m in &p.media {
        let lost = m.crosses.iter().filter(|c| c.cutout.is_some_and(|o| m.cutouts.iter().all(|c| c.id != o)));
        all.extend(lost.map(|c| format!("cross {:?} goes with an object that is not there: {:?}", c.id, c.cutout)));
    }
    for c in p.media.iter().flat_map(|m| &m.cutouts) {
        if c.outlines.is_empty() || c.step < 1 || c.shown.is_empty() {
            all.push(format!("cut-out object {:?}: {} outlines from {}, every {}, shown {:?}", c.id, c.outlines.len(), c.first, c.step, c.shown));
        }
    }
    for (i, b) in p.buses.iter().enumerate() {
        if p.buses[..i].iter().any(|o| o.id == b.id) {
            all.push(format!("bus {:?} is there twice", b.id));
        }
        all.extend(curve(&b.volume_db, |v| v.is_finite()).into_iter().chain(curve(&b.pan, |v| (-1.0..=1.0).contains(v))).map(|m| format!("bus {:?}: {m}", b.id)));
    }
    for (id, around) in p.audio_tracks.iter().map(|t| (t.id, &t.around)).chain(p.buses.iter().map(|b| (b.id, &b.around))) {
        all.extend(curve(&around.depth, |v| (0.0..=1.0).contains(v)).map(|m| format!("{id:?} around: {m}")));
        if !(0.0..=1.0).contains(&around.center) || !around.low_db.is_finite() {
            all.push(format!("{id:?} around: {around:?}"));
        }
    }
    if let Some(l) = &p.loudness
        && (!(-36.0..=-6.0).contains(&l.target) || !(-9.0..=0.0).contains(&l.ceiling) || l.found.is_some_and(|f| !f.gain_db.is_finite() || f.gain_db > 30.0))
    {
        all.push(format!("loudness: {l:?}"));
    }
    for d in p.audio_tracks.iter().filter_map(|t| t.duck.as_ref()).chain(p.buses.iter().filter_map(|b| b.duck.as_ref())) {
        if !(0.0..=60.0).contains(&d.depth) || [d.down, d.up, d.pauses].iter().any(|t| *t < Time::ZERO || *t > Time::from_seconds(10.0)) || d.ignored.iter().any(|id| p.audio_tracks.iter().all(|t| t.id != *id)) {
            all.push(format!("goes down while someone speaks: {d:?}"));
        }
    }
    for (id, bus, sends) in p.audio_tracks.iter().map(|t| (t.id, t.bus, &t.sends)).chain(p.buses.iter().map(|b| (b.id, b.bus, &b.sends))) {
        let to: Vec<Id> = bus.into_iter().chain(sends.iter().map(|s| s.to)).collect();
        all.extend(to.iter().filter(|b| p.bus(**b).is_none()).map(|b| format!("{id:?} goes to {b:?}, which is not there")));
        if to.iter().enumerate().any(|(i, b)| to[..i].contains(b)) {
            all.push(format!("{id:?} goes twice to the same bus: {to:?}"));
        }
        all.extend(sends.iter().flat_map(|s| curve(&s.level_db, |v| v.is_finite())).map(|m| format!("what {id:?} sends: {m}")));
        // Each of the buses it goes to would have it back.
        let mut without = p.clone();
        without.buses.iter_mut().filter(|b| b.id == id).for_each(|b| (b.bus, b.sends) = (None, Vec::new()));
        if p.bus(id).is_some() && !to.iter().all(|b| buses::can_go(&without.buses, id, *b)) {
            all.push(format!("{id:?} goes round in circles by {to:?}"));
        }
    }
    for thing in attaching::all(p) {
        if let Some(a) = thing.attach(p).filter(|a| !sane(&a.from) || !(0.0..=2.0).contains(&a.smooth)) {
            all.push(format!("{thing:?}: attached as {a:?}"));
        }
    }
    for takes in p.video_tracks.iter().flat_map(|t| &t.events).map(|e| &e.takes).chain(p.audio_tracks.iter().flat_map(|t| &t.events).map(|e| &e.takes)).flatten() {
        if takes.all.len() < 2 || !takes.all.iter().any(|t| t.id == takes.playing) || takes.all.iter().any(|t| t.id != takes.playing && p.media_item(t.media).is_none()) {
            all.push(format!("takes {takes:?}"));
        }
    }
    let lanes = [edit::Kind::Video, edit::Kind::Audio].map(|k| folders::lanes(p, k));
    for f in &p.folders {
        // Its tracks follow one another, and it has some.
        let split = lanes.iter().any(|l| l.iter().map(|t| t.1 == Some(f.id)).collect::<Vec<_>>().chunk_by(|a, b| a == b).filter(|c| c[0]).count() > 1);
        if split || folders::tracks(p, f.id).is_empty() {
            all.push(format!("folder {f:?}: {lanes:?}"));
        }
    }
    if lanes.iter().flatten().filter_map(|l| l.1).any(|f| folders::get(p, f).is_none()) {
        all.push(format!("tracks in a folder that is not there: {lanes:?}"));
    }
    if p.markers.iter().any(|m| m.time < Time::ZERO || m.length < Time::ZERO) || !p.markers.is_sorted_by_key(|m| m.time) {
        all.push(format!("markers {:?}", p.markers));
    }
    all
}

/// What is wrong with a curve, if anything.
fn curve<T: rveg_core::Lerp + std::fmt::Debug>(env: &Envelope<T>, good: impl Fn(&T) -> bool) -> Option<String> {
    let keys = env.keys();
    (keys.is_empty() || !keys.is_sorted_by_key(|k| k.time) || !keys.iter().all(|k| good(&k.value))).then(|| format!("{keys:?}"))
}

/// Edits for `steps` steps, or until `until`.
fn session(seed: u64, steps: usize, until: Option<Instant>, journal: &Journal, files: &[PathBuf], folder: &Path) {
    let mut robot = Robot::new(seed, journal, files, folder);
    for n in 0..steps {
        robot.step();
        robot.shorten();
        robot.check("after this");
        if n % 4 == 3 {
            robot.watch();
        }
        if n % 7 == 6 {
            robot.compare();
        }
        if n % 10 == 9 {
            robot.look();
            robot.listen();
        }
        if n % 50 == 49 {
            read_again(robot.p(), "written and read again");
            robot.send();
        }
        if until.is_some_and(|t| Instant::now() > t) {
            break;
        }
    }
    let _ = std::fs::remove_dir_all(&robot.folder);
}

/// Damages a value of a project file, somewhere: gone, of another kind, or a number that makes no
/// sense there. Says what it did.
fn wound(v: &mut Value, dice: &mut Dice) -> String {
    let deeper = !dice.once_in(25);
    match v {
        Value::Object(all) if deeper && !all.is_empty() => {
            let key = all.keys().nth(dice.below(all.len())).unwrap().clone();
            if dice.once_in(12) {
                all.remove(&key);
                return format!(".{key} gone");
            }
            return format!(".{key}{}", wound(all.get_mut(&key).unwrap(), dice));
        }
        Value::Array(all) if deeper && !all.is_empty() => {
            let k = dice.below(all.len());
            match dice.below(20) {
                0 => {
                    all.remove(k);
                    return format!("[{k}] gone");
                }
                1 => {
                    all.push(all[k].clone());
                    return format!("[{k}] twice");
                }
                _ => return format!("[{k}]{}", wound(&mut all[k], dice)),
            }
        }
        _ => {}
    }
    let numbers = [json!(0), json!(-1), json!(1), json!(0.5), json!(1e300), json!(-1e300), json!(1e-300), json!(i64::MAX), json!(i64::MIN), json!(u64::MAX), json!(4_000_000_000u32), json!(70_000)];
    let others = [Value::Null, json!(""), json!("x"), json!([]), json!({}), json!(true), json!("smooth")];
    // Another kind of value is refused at once: mostly numbers for numbers.
    let new = match v {
        Value::Number(n) if !dice.once_in(20) => match dice.below(16) {
            0 => json!(-n.as_f64().unwrap_or(1.0)),
            1 => json!(n.as_f64().unwrap_or(1.0) * 1000.0),
            2 => json!(n.as_i64().unwrap_or(1).wrapping_neg()),
            3 => json!(n.as_i64().unwrap_or(1).wrapping_mul(1000)),
            _ => dice.pick(&numbers).clone(),
        },
        Value::Bool(b) => json!(!*b),
        _ => dice.pick(&others).clone(),
    };
    let said = format!(" = {new}");
    *v = new;
    said
}

/// The ways to the values a file is made of: three of each kind (`.media[].name`), wherever they are.
fn values(v: &Value, at: String, kind: String, seen: &mut HashMap<String, usize>, all: &mut Vec<String>) {
    match v {
        Value::Object(list) => list.iter().for_each(|(k, v)| values(v, format!("{at}/{}", k.replace('~', "~0").replace('/', "~1")), format!("{kind}.{k}"), seen, all)),
        Value::Array(list) => list.iter().enumerate().for_each(|(i, v)| values(v, format!("{at}/{i}"), format!("{kind}[]"), seen, all)),
        _ => {}
    }
    let times = seen.entry(kind).or_default();
    *times += 1;
    if *times <= 3 {
        all.push(at);
    }
}

/// Damages project files, opens them, and goes on editing the ones that open.
fn wounded(seed: u64, steps: usize, until: Option<Instant>, journal: &Journal, files: &[PathBuf], folder: &Path) {
    let mut robot = Robot::new(seed, journal, files, folder);
    let mut whole = Value::Null;
    for n in 0..steps {
        if n % 20 == 0 {
            // Another project to damage.
            robot.take(if n % 40 == 0 { demo::build() } else { Project::new(ProjectSettings { width: 320, height: 180, ..Default::default() }) });
            (0..4).for_each(|_| robot.new_media());
            (0..60).for_each(|_| robot.step());
            robot.shorten();
            robot.check("before the damage");
            whole = serde_json::from_str(&document::to_json(robot.p())).unwrap();
        }
        let mut file = whole.clone();
        let wounds: Vec<String> = (0..1 + robot.dice.below(4)).map(|_| wound(&mut file["project"], &mut robot.dice)).collect();
        journal.last.lock().unwrap().clear();
        journal.note(format!("damaged: {}", wounds.join("  ")));
        match document::from_json(&file.to_string()) {
            Err(why) => assert!(why.len() > 10, "refused with “{why}”"),
            Ok(p) => {
                robot.take(p);
                robot.check("opened damaged");
                robot.look();
                robot.look();
                robot.listen();
                for _ in 0..5 {
                    robot.step();
                    robot.shorten();
                    robot.check("after this, on a damaged project");
                }
                robot.look();
                robot.listen();
                read_again(robot.p(), "a damaged project, written and read again");
                robot.send();
            }
        }
        if until.is_some_and(|t| Instant::now() > t) {
            break;
        }
    }
    let _ = std::fs::remove_dir_all(&robot.folder);
}

/// Small files to edit with: a video with two sounds, a photo, a music, an interlaced video, numbered pictures.
fn files(folder: &Path) -> Vec<PathBuf> {
    let Some(tools) = rveg_media::tools() else { return Vec::new() };
    let _ = std::fs::create_dir_all(folder);
    let make = |name: &str, args: &[&str]| {
        let path = folder.join(name);
        let ok = rveg_media::command(&tools.ffmpeg).args(["-v", "error", "-y"]).args(args).arg(&path).status().is_ok_and(|s| s.success());
        ok.then_some(path)
    };
    // The parts of a sound taken apart: a song has one more.
    let sines = [300, 500, 700, 900].map(|f| format!("sine={f}:d=4"));
    let mut parts: Vec<&str> = sines.iter().flat_map(|s| ["-f", "lavfi", "-i", s]).collect();
    parts.extend(["-map", "0", "-map", "1", "-map", "2", "-map", "3", "-c:a", "flac"]);
    make("parts.mka", &parts);
    make("shot_%02d.png", &["-f", "lavfi", "-i", "testsrc2=s=96x54:r=24:d=1,format=rgba"]);
    let _ = std::fs::remove_file(folder.join("shot_05.png"));
    [
        make("video.mp4", &["-f", "lavfi", "-i", "testsrc2=s=160x90:r=30:d=4", "-f", "lavfi", "-i", "sine=440:d=4", "-f", "lavfi", "-i", "sine=880:d=3", "-map", "0", "-map", "1", "-map", "2", "-pix_fmt", "yuv420p"]),
        make("photo.png", &["-f", "lavfi", "-i", "testsrc2=s=120x200,format=rgba", "-frames:v", "1"]),
        make("music.wav", &["-f", "lavfi", "-i", "sine=220:d=5"]),
        make("tape.avi", &["-f", "lavfi", "-i", "testsrc2=s=180x144:r=50:d=3", "-vf", "interlace=scan=tff:lowpass=0,setsar=16/15", "-flags", "+ildct+ilme", "-c:v", "mpeg4", "-q:v", "5"]),
        Some(folder.join("shot_01.png")),
    ]
    .into_iter()
    .flatten()
    .collect()
}

#[test]
fn a_robot_edits_at_random_without_breaking_anything() {
    bench("edits", 250, session);
}

#[test]
fn damaged_projects_open_repaired_or_say_why_not() {
    bench("damaged", 60, wounded);
}

/// One after the other, in projects that use a little of everything.
#[test]
fn whatever_value_is_damaged_a_project_opens_repaired_or_says_why_not() {
    let folder = std::env::temp_dir().join(format!("rustyveg-robot-values-{}", std::process::id()));
    let files = files(&folder);
    let journal = Arc::default();
    let first = std::env::var("RUSTYVEG_ROBOT_FIRST").ok().and_then(|v| v.parse::<u64>().ok()).unwrap_or(1);
    let mut wrong: BTreeMap<String, String> = BTreeMap::new();
    let mut seen = HashMap::new();
    for seed in first..first + 6 {
        let mut robot = Robot::new(seed, &journal, &files, &folder);
        robot.take(demo::build());
        (0..4).for_each(|_| robot.new_media());
        (0..90).for_each(|_| robot.step());
        robot.shorten();
        let whole: Value = serde_json::from_str(&document::to_json(robot.p())).unwrap();
        let mut all = Vec::new();
        values(&whole["project"], String::new(), String::new(), &mut seen, &mut all);
        let found = Mutex::new(Vec::new());
        let next = AtomicU64::new(0);
        std::thread::scope(|s| {
            for _ in 0..std::thread::available_parallelism().map_or(2, |n| (n.get() / 2).clamp(1, 12)) {
                s.spawn(|| {
                    while let Some(at) = all.get(next.fetch_add(1, Ordering::Relaxed) as usize) {
                        let news = [json!(0), json!(-1), json!(0.5), json!(1e300), json!(-1e300), json!(i64::MAX), json!(i64::MIN), Value::Null, json!(""), json!("x"), json!([]), json!({}), json!(true), json!(false)];
                        // And without it.
                        for new in news.into_iter().map(Some).chain([None]) {
                            let mut file = whole.clone();
                            let (parent, key) = at.rsplit_once('/').unwrap_or_default();
                            match (&new, file["project"].pointer_mut(parent)) {
                                (None, Some(Value::Object(all))) => drop(all.remove(key)),
                                (None, Some(Value::Array(all))) => drop(all.remove(key.parse().unwrap())),
                                _ => *file["project"].pointer_mut(at).unwrap() = new.clone().unwrap_or_default(),
                            }
                            // Refused, it says why: seen by the robots.
                            let Ok(p) = document::from_json(&file.to_string()) else { continue };
                            let faults = faults(&p);
                            if !faults.is_empty() {
                                let kind = at.split('/').map(|k| if k.parse::<usize>().is_ok() { "*" } else { k }).collect::<Vec<_>>().join("/");
                                found.lock().unwrap().push((format!("{kind} = {}", new.map_or("nothing".into(), |v| v.to_string())), format!("seed {seed}, {at}: {}", faults[0].chars().take(300).collect::<String>())));
                            }
                        }
                    }
                });
            }
        });
        wrong.extend(found.into_inner().unwrap());
        let _ = std::fs::remove_dir_all(&robot.folder);
    }
    let _ = std::fs::remove_dir_all(&folder);
    assert!(wrong.is_empty(), "{} kinds of damage\n{}", wrong.len(), wrong.iter().map(|(k, v)| format!("{k}\n    {v}")).collect::<Vec<_>>().join("\n"));
}

type Session = fn(u64, usize, Option<Instant>, &Journal, &[PathBuf], &Path);

fn bench(name: &str, usual: usize, session: Session) {
    let number = |name: &str| std::env::var(name).ok().and_then(|v| v.parse::<u64>().ok());
    let (minutes, only) = (number("RUSTYVEG_ROBOT_MINUTES"), number("RUSTYVEG_ROBOT_SEED"));
    let folder = std::env::temp_dir().join(format!("rustyveg-robot-{name}-{}", std::process::id()));
    let files = files(&folder);
    let until = minutes.map(|m| Instant::now() + Duration::from_secs(60 * m));
    let first = only.or(number("RUSTYVEG_ROBOT_FIRST")).unwrap_or(1);
    let (sessions, steps) = match (only, minutes) {
        (Some(_), _) => (1, 4000),
        (_, Some(_)) => (u64::MAX, 4000),
        _ => (6, usual),
    };
    let threads = if only.is_some() { 1 } else { std::thread::available_parallelism().map_or(2, |n| (n.get() / 4).clamp(1, 6)) };
    let (next, failures, total) = (AtomicU64::new(0), Mutex::new(Vec::new()), AtomicU64::new(0));
    let journals: Vec<Arc<Journal>> = (0..threads).map(|_| Arc::default()).collect();
    std::thread::scope(|s| {
        for journal in &journals {
            s.spawn(|| {
                while next.load(Ordering::Relaxed) < sessions && until.is_none_or(|t| Instant::now() < t) && failures.lock().unwrap().len() < 12 {
                    let k = next.fetch_add(1, Ordering::Relaxed);
                    if k >= sessions {
                        break;
                    }
                    journal.last.lock().unwrap().clear();
                    journal.seed.store(first + k, Ordering::Relaxed);
                    let before = journal.steps.load(Ordering::Relaxed);
                    let done = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| session(first + k, steps, until, journal, &files, &folder)));
                    total.fetch_add(journal.steps.load(Ordering::Relaxed) - before, Ordering::Relaxed);
                    if let Err(e) = done {
                        let why = e.downcast_ref::<String>().cloned().or_else(|| e.downcast_ref::<&str>().map(|s| (*s).to_owned())).unwrap_or_default();
                        failures.lock().unwrap().push(format!("seed {}: {why}\n{}", first + k, journal.text()));
                    }
                }
                journal.over.store(true, Ordering::Relaxed);
            });
        }
        // A step that never ends is a failure too: nothing else would tell. The longest ones, a clip with several effects
        // that look at the frames around rendered by the processor, take half a minute alone, more beside other robots.
        const NEVER: Duration = Duration::from_secs(180);
        let mut seen = vec![(0, Instant::now()); threads];
        let mut longest = (Duration::ZERO, String::new());
        while !journals.iter().all(|j| j.over.load(Ordering::Relaxed)) {
            std::thread::sleep(Duration::from_millis(50));
            for (journal, seen) in journals.iter().zip(&mut seen) {
                let steps = journal.steps.load(Ordering::Relaxed);
                if steps == seen.0 && seen.1.elapsed() > longest.0 {
                    let what = journal.last.lock().unwrap_or_else(|e| e.into_inner()).iter().rfind(|l| !l.starts_with(' ')).cloned().unwrap_or_default();
                    longest = (seen.1.elapsed(), format!("seed {}: {}", journal.seed.load(Ordering::Relaxed), what.chars().take(300).collect::<String>()));
                }
                if steps != seen.0 {
                    *seen = (steps, Instant::now());
                } else if seen.1.elapsed() > NEVER && !journal.over.load(Ordering::Relaxed) {
                    // Not `eprintln`: what the tests print that way is lost here.
                    let _ = writeln!(std::io::stderr(), "{}\nseed {}, stuck for three minutes:\n{}", failures.lock().unwrap().join("\n"), journal.seed.load(Ordering::Relaxed), journal.text());
                    std::process::exit(101);
                }
            }
        }
        println!("{name}: the longest took {:.1} s, {}", longest.0.as_secs_f64(), longest.1);
    });
    let _ = std::fs::remove_dir_all(&folder);
    let failures = failures.into_inner().unwrap();
    let same: u64 = journals.iter().map(|j| j.same.load(Ordering::Relaxed)).sum();
    println!("{name}: {} operations, {same} pictures found the same, {} sessions", total.load(Ordering::Relaxed), next.load(Ordering::Relaxed).min(sessions));
    assert!(failures.is_empty(), "{} failures\n{}", failures.len(), failures.join("\n"));
}
