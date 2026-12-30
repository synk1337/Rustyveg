//! The templates that come with the editor: montages of empty places, on a metronome until a music
//! is chosen. Built here rather than read from files, so that their texts are in the language of
//! the interface.
//!
//! Nothing is heard in them but the metronome and the clips themselves: no sound effect comes that
//! was not asked for.

use rveg_audio::source::METRONOME_ID;
use rveg_core::i18n::n_;
use rveg_core::params::values;
use rveg_core::{Curve, Envelope, FrameRate, Keyframe, ParamValue, PluginRef, Time, tr};
use rveg_video::color::Grade;
use rveg_video::looks;

use crate::beats::{Beats, Every, on_frame};
use crate::model::{AudioEvent, Fade, Id, InSlot, MediaSource, MotionBlur, Project, ProjectSettings, VideoEvent};
use crate::moves::{self, MoveOptions};
use crate::runtime::Runtime;
use crate::speed::{self, SpeedOptions};
use crate::{edit, slots, subtitles};

/// A template that comes with the editor.
pub struct Starter {
    pub id: &'static str,
    pub name: &'static str,
    pub about: &'static str,
    make: fn() -> Project,
}

impl Starter {
    pub fn build(&self) -> Project {
        (self.make)()
    }
}

pub const STARTERS: [Starter; 6] = [
    Starter { id: "gaming", name: n_("Gaming montage"), about: n_("Speed ramps that hit on the beat, zooms and flashes: for your best plays"), make: gaming },
    Starter { id: "short", name: n_("Vertical short"), about: n_("Quick cuts and a hook at the top: for TikTok, Shorts and Reels"), make: short },
    Starter { id: "top", name: n_("Top 5"), about: n_("Five moments counted down, each with its number"), make: top },
    Starter { id: "beats", name: n_("One clip per beat"), about: n_("A new picture on every beat, then a last one that stays"), make: beats },
    Starter { id: "cinema", name: n_("Short film"), about: n_("Wide frame, slow moves and long dissolves, a title that breathes"), make: cinema },
    Starter { id: "album", name: n_("Photo album"), about: n_("Photos that come to life one after another, softly"), make: album },
];

/// A clip of a montage, one after another.
struct Shot {
    beats: f64,
    speed: Option<(&'static str, f64)>,
    camera: Option<(&'static str, f64)>,
    /// How it comes in over the previous one: the transition (none: a crossfade), and seconds.
    enters: Option<(Option<PluginRef>, f64)>,
    fx: Vec<PluginRef>,
}

fn shot(beats: f64) -> Shot {
    Shot { beats, speed: None, camera: None, enters: None, fx: Vec::new() }
}

impl Shot {
    fn speed(mut self, id: &'static str, strength: f64) -> Shot {
        self.speed = Some((id, strength));
        self
    }
    fn camera(mut self, id: &'static str, strength: f64) -> Shot {
        self.camera = Some((id, strength));
        self
    }
    fn enters(mut self, transition: PluginRef, seconds: f64) -> Shot {
        self.enters = Some((Some(transition), seconds));
        self
    }
    fn dissolves(mut self, seconds: f64) -> Shot {
        self.enters = Some((None, seconds));
        self
    }
    fn with(mut self, fx: PluginRef) -> Shot {
        self.fx.push(fx);
        self
    }
}

fn fx<const N: usize>(id: &str, params: [(&str, ParamValue); N]) -> PluginRef {
    PluginRef::new(id, values(params))
}

/// A montage being built: its tracks are the titles, the clips, their sounds and the music.
struct Builder {
    p: Project,
    rt: Runtime,
    beat: f64,
}

const TITLES: usize = 0;
const CLIPS: usize = 1;

impl Builder {
    fn new((width, height): (u32, u32), rate: FrameRate, bpm: f64) -> Builder {
        let mut p = Project::new(ProjectSettings { width, height, frame_rate: rate, motion_blur: Some(MotionBlur::new(0.5)), ..Default::default() });
        p.add_video_track(tr!("Titles"));
        p.add_video_track(tr!("Clips"));
        p.add_audio_track(tr!("Sound of the clips"));
        p.add_audio_track(tr!("Music"));
        let generator = PluginRef::new(METRONOME_ID, values([("bpm", (bpm as f32).into()), ("bar", 4.0.into())]));
        let music = p.add_media(tr!("Metronome"), MediaSource::AudioGenerator { generator });
        p.media[0].beats = Some(Beats { bpm, first: Time::ZERO, free: Vec::new(), bar: 4, downbeat: 0 });
        let id = p.new_id();
        // Its length is given at the end; its beats are needed before.
        p.audio_tracks[1].add(AudioEvent::new(id, music, Time::ZERO, Time::from_seconds(600.0)));
        Builder { rt: Runtime::for_project(&p), p, beat: 60.0 / bpm }
    }

    fn at(&self, beats: f64) -> Time {
        on_frame(Time::from_seconds(beats * self.beat), self.p.settings.frame_rate)
    }

    /// An empty place from a beat to another, `early` and `late` seconds around them.
    fn place(&mut self, track: usize, (from, to): (f64, f64), early: f64, late: f64) -> Id {
        let (w, h) = (self.p.settings.width, self.p.settings.height);
        let media = slots::card(&mut self.p, (w, h));
        let slot = self.p.new_id();
        self.rt.sync(&self.p);
        self.show(track, media, slot, (from, to), early, late)
    }

    /// A clip of the place `slot`.
    fn show(&mut self, track: usize, media: Id, slot: Id, (from, to): (f64, f64), early: f64, late: f64) -> Id {
        let rate = self.p.settings.frame_rate;
        let start = on_frame(self.at(from) - Time::from_seconds(early), rate).max(Time::ZERO);
        let end = on_frame(self.at(to) + Time::from_seconds(late), rate);
        let id = self.p.new_id();
        let mut e = VideoEvent::new(id, media, start, end - start);
        e.slot = Some(InSlot { id: slot, slowed: 1.0 });
        self.p.video_tracks[track].add(e);
        id
    }

    /// The sound of a clip, under the music.
    fn heard(&mut self, clip: Id, db: f32) {
        let (id, group) = (self.p.new_id(), self.p.new_id());
        let Some(e) = edit::video_event_mut(&mut self.p, clip) else { return };
        e.group = Some(group);
        let mut sound = AudioEvent::new(id, e.media, e.start, e.length).with_gain(db);
        (sound.group, sound.velocity) = (Some(group), e.velocity.clone());
        let ends = Fade::new(Time::from_millis(60).min(sound.length.scale(0.25)), Curve::Smooth);
        self.p.audio_tracks[0].add(sound.with_fades(ends, ends));
    }

    /// Clips one after another from the beat `from`. Returns them, and the beat they end on.
    fn shots(&mut self, mut from: f64, shots: Vec<Shot>, sound: Option<f32>) -> (Vec<Id>, f64) {
        let mut out = Vec::new();
        let around: Vec<f64> = shots.iter().map(|s| s.enters.as_ref().map_or(0.0, |e| e.1 / 2.0)).chain([0.0]).collect();
        for (n, shot) in shots.into_iter().enumerate() {
            let to = from + shot.beats;
            let id = self.place(CLIPS, (from, to), around[n], around[n + 1]);
            if let Some(e) = edit::video_event_mut(&mut self.p, id) {
                e.fx = shot.fx;
                if let Some((transition, _)) = shot.enters {
                    e.transition = transition;
                }
            }
            if let Some((name, strength)) = shot.speed {
                let options = SpeedOptions { every: Every::Beat, strength, same_ends: true };
                let through = speed::advance(&self.p, id).unwrap_or(0.0);
                speed::preset(name).map(|preset| speed::apply(&mut self.p, id, preset, &options, through));
            }
            if let Some((name, strength)) = shot.camera {
                let options = MoveOptions { strength, ..Default::default() };
                moves::camera_move(name).map(|mv| moves::apply(&mut self.p, &self.rt, id, mv, &options, None));
            }
            if let Some(db) = sound {
                self.heard(id, db);
            }
            out.push(id);
            from = to;
        }
        (out, from)
    }

    /// A title from a beat to another, with these settings over the usual ones.
    fn title<const N: usize>(&mut self, text: &str, (from, to): (f64, f64), params: [(&str, ParamValue); N]) -> Id {
        let picture = subtitles::title_picture(&mut self.p, tr!("Title"));
        let (start, end) = (self.at(from), self.at(to));
        let id = self.p.new_id();
        let mut e = VideoEvent::new(id, picture, start, end - start);
        let mut title = PluginRef::new(subtitles::TITLE, values(params));
        title.params.insert("text".into(), text.into());
        e.fx.push(title);
        self.p.video_tracks[TITLES].add(e);
        id
    }

    fn look(&mut self, name: &str, strength: f32) {
        let mut g = Grade::default();
        if let Some(look) = looks::LOOKS.iter().find(|l| l.name == name) {
            looks::apply(&mut g, look);
        }
        g.layers.iter_mut().for_each(|l| l.opacity.each_scaled(strength.into(), |v| *v *= strength));
        self.p.video_tracks[CLIPS].grade = Some(g);
    }

    /// Out of black, and back to it.
    fn fades(&mut self, first: Id, last: Id, seconds: (f64, f64)) {
        if let Some(e) = edit::video_event_mut(&mut self.p, first) {
            e.fade_in = Fade::new(Time::from_seconds(seconds.0), Curve::Smooth);
        }
        if let Some(e) = edit::video_event_mut(&mut self.p, last) {
            e.fade_out = Fade::new(Time::from_seconds(seconds.1), Curve::Smooth);
        }
    }

    /// The montage, which ends on this beat.
    fn done(mut self, end: f64) -> Project {
        let end = self.at(end);
        let out = Fade::new(Time::from_seconds(1.0), Curve::Smooth);
        for e in &mut self.p.audio_tracks[1].events {
            (e.length, e.fade_out) = (end, out);
        }
        slots::number_cards(&mut self.p, &self.rt);
        self.p
    }
}

const FULL_HD: (u32, u32) = (1920, 1080);

/// Words that hit: heavy letters that slam in, with a glow.
fn punch(size: f32, color: [f32; 4]) -> [(&'static str, ParamValue); 9] {
    [
        ("weight", ParamValue::Choice(8)),
        ("size", size.into()),
        ("tracking", 2.0.into()),
        ("color", [1.0, 1.0, 1.0, 1.0].into()),
        ("glow", 55.0.into()),
        ("glow_color", color.into()),
        ("anim_in", ParamValue::Choice(6)),
        ("in_duration", 0.5.into()),
        ("anim_out", ParamValue::Choice(2)),
    ]
}

/// A burst of `id` on the first beat of a clip, gone within `seconds`.
fn burst(id: &str, setting: &str, from: f32, seconds: f64) -> PluginRef {
    let keys = [Keyframe::at(0.0, from, Curve::Fast), Keyframe::at(seconds, 0.0, Curve::Hold)];
    fx(id, [(setting, Envelope::from_keys(keys).into())])
}

fn gaming() -> Project {
    let mut b = Builder::new(FULL_HD, FrameRate::FPS_60, 140.0);
    let flash = || fx("rveg.flash", []);
    let whip = |to: u32| fx("rveg.whip_pan", [("direction", ParamValue::Choice(to))]);
    let shaken = |s: Shot| s.with(burst("rveg.shake", "amplitude", 26.0, 0.35)).with(burst("rveg.chromatic_aberration", "amount", 14.0, 0.4));
    let shots = vec![
        // The calm before.
        shot(8.0).speed("speed.fast_out", 1.0).camera("move.push_in", 0.8),
        shaken(shot(4.0).speed("speed.slow_middle", 1.0).camera("move.landing", 0.8).enters(flash(), 0.2)),
        shot(4.0).speed("speed.slow_middle", 1.0).camera("move.beat_hits", 0.7).enters(whip(0), 0.25),
        shot(2.0).camera("move.beat_cuts", 0.8),
        shot(2.0).camera("move.beat_cuts", 0.8),
        shaken(shot(4.0).speed("speed.beat_hit", 1.0).camera("move.beat_hits", 0.7).enters(flash(), 0.2)),
        shot(4.0).speed("speed.slow_middle", 1.2).camera("move.crash", 0.7).enters(fx("rveg.zoom", []), 0.3),
        // The rush.
        shot(1.0).camera("move.landing", 0.6),
        shot(1.0).camera("move.landing", 0.6),
        shot(1.0).camera("move.landing", 0.6),
        shot(1.0).camera("move.landing", 0.6),
        shaken(shot(4.0).speed("speed.beat_slow", 1.0).camera("move.beat_shakes", 0.6).enters(flash(), 0.2)),
        // The best for the end.
        shaken(shot(12.0).speed("speed.slow_middle", 1.4).camera("move.push_in", 1.2).enters(whip(1), 0.25)),
    ];
    let (clips, end) = b.shots(0.0, shots, Some(-12.0));
    b.look("Pop colors", 0.8);
    b.fades(clips[0], clips[clips.len() - 1], (0.6, 1.2));
    b.title(tr!("Your name"), (2.0, 7.0), punch(15.0, [0.35, 0.65, 1.0, 1.0]));
    b.title(tr!("Thanks for watching"), (end - 6.0, end - 0.5), punch(9.0, [0.35, 0.65, 1.0, 1.0]));
    b.done(end)
}

fn short() -> Project {
    let mut b = Builder::new((1080, 1920), FrameRate::FPS_60, 128.0);
    let shots = vec![
        shot(4.0).speed("speed.fast_in", 0.8).camera("move.push_in", 1.0),
        shot(2.0).camera("move.landing", 0.8).enters(fx("rveg.zoom", []), 0.2),
        shot(2.0).camera("move.beat_cuts", 0.7),
        shot(4.0).speed("speed.slow_middle", 1.0).camera("move.beat_hits", 0.7).enters(fx("rveg.flash", []), 0.15),
        shot(2.0).camera("move.landing", 0.8).enters(fx("rveg.whip_pan", [("direction", ParamValue::Choice(2))]), 0.2),
        shot(2.0).camera("move.beat_cuts", 0.7),
        shot(4.0).speed("speed.beat_hit", 0.9).camera("move.beat_steps", 0.6).enters(fx("rveg.flash", []), 0.15),
        shot(8.0).speed("speed.slow_middle", 1.2).camera("move.push_in", 1.2).enters(fx("rveg.zoom", []), 0.25),
    ];
    let (_, end) = b.shots(0.0, shots, Some(-8.0));
    b.look("Pop colors", 0.7);
    let words = |size: f32| -> [(&'static str, ParamValue); 9] {
        [
            ("weight", ParamValue::Choice(8)),
            ("size", size.into()),
            ("center_y", (-34.0).into()),
            ("color", [1.0, 1.0, 1.0, 1.0].into()),
            ("outline", 7.0.into()),
            ("shadow", 70.0.into()),
            ("anim_in", ParamValue::Choice(5)),
            ("anim_by", ParamValue::Choice(1)),
            ("in_duration", 0.5.into()),
        ]
    };
    b.title(tr!("Wait for the end"), (0.0, 12.0), words(4.4));
    b.title(tr!("Here it comes…"), (16.0, 20.0), words(4.4));
    b.title(tr!("Follow for more"), (end - 4.0, end), words(4.4));
    b.done(end)
}

fn top() -> Project {
    let mut b = Builder::new(FULL_HD, FrameRate::FPS_60, 110.0);
    let gold = [1.0, 0.76, 0.2, 1.0];
    let mut from = 4.0;
    // The opening: the first of all, seen from afar.
    let opening = b.place(CLIPS, (0.0, 4.0), 0.0, 0.0);
    if let Some(e) = edit::video_event_mut(&mut b.p, opening) {
        e.fx = vec![fx("rveg.gaussian_blur", [("radius", 16.0.into())]), fx("rveg.brightness_contrast", [("brightness", (-0.12).into())])];
        e.fade_in = Fade::new(Time::from_seconds(0.5), Curve::Smooth);
    }
    if let Some(mv) = moves::camera_move("move.push_in") {
        moves::apply(&mut b.p, &b.rt, opening, mv, &Default::default(), None);
    }
    b.title(tr!("My top 5"), (0.0, 4.0), punch(16.0, gold));
    let mut last = opening;
    for n in (1..=5).rev() {
        let lasts = if n == 1 { 12.0 } else { 8.0 };
        // Its number over the start of the clip, blurred; then the clip.
        let shots = vec![
            shot(2.0).camera("move.pull_out", 0.8).enters(fx("rveg.push", []), 0.25).with(fx("rveg.gaussian_blur", [("radius", 18.0.into())])).with(fx("rveg.brightness_contrast", [("brightness", (-0.15).into())])),
        ];
        let (number, at) = b.shots(from, shots, None);
        let (media, slot) = edit::video_event(&b.p, number[0]).map_or((Id(0), Id(0)), |e| (e.media, e.slot.map_or(Id(0), |s| s.id)));
        let clip = b.show(CLIPS, media, slot, (at, at + lasts - 2.0), 0.1, 0.0);
        if let Some(e) = edit::video_event_mut(&mut b.p, clip) {
            e.transition = Some(fx("rveg.flash", []));
            // What follows what the number was over.
            e.take_offset = Time::from_seconds(0.4);
        }
        if let Some(end) = edit::span(&b.p, clip).map(|s| s.0 + Time::from_seconds(0.1)) {
            edit::trim_end(&mut b.p, number[0], end, Time::from_millis(20));
        }
        b.heard(clip, -8.0);
        let text = n.to_string();
        b.title(&text, (from, from + 2.0), punch(45.0, gold));
        b.title(&text, (from + 2.5, from + lasts), [("weight", ParamValue::Choice(8)), ("size", 11.0.into()), ("center_x", (-42.0).into()), ("center_y", (-36.0).into()), ("color", gold.into()), ("shadow", 60.0.into()), ("anim_in", ParamValue::Choice(5)), ("in_duration", 0.4.into())]);
        from += lasts;
        last = clip;
    }
    b.fades(opening, last, (0.5, 1.5));
    b.look("Pop colors", 0.5);
    b.done(from)
}

fn beats() -> Project {
    let mut b = Builder::new(FULL_HD, FrameRate::FPS_60, 120.0);
    let in_turn = ["move.landing", "move.pan_right", "move.push_in", "move.pan_left"];
    let mut shots: Vec<Shot> = (0..15).map(|n| shot(1.0).camera(in_turn[n % 4], 0.7)).collect();
    shots.push(shot(1.0).camera("move.crash", 0.8));
    shots.push(shot(8.0).speed("speed.fast_in", 0.8).camera("move.push_in", 1.0).enters(fx("rveg.flash", []), 0.2));
    let (clips, end) = b.shots(0.0, shots, None);
    b.look("Summer", 0.7);
    b.fades(clips[0], clips[clips.len() - 1], (0.25, 1.0));
    b.title(tr!("Your title"), (17.0, 23.5), punch(14.0, [1.0, 0.6, 0.25, 1.0]));
    b.done(end)
}

fn cinema() -> Project {
    // The wide frame of the big screen, in the picture itself.
    let mut b = Builder::new((1920, 804), FrameRate::FPS_24, 80.0);
    let shots = vec![
        shot(8.0).camera("move.push_in", 0.7),
        shot(8.0).camera("move.pan_right", 0.5).dissolves(1.2),
        shot(4.0).camera("move.pull_out", 0.6).dissolves(0.8),
        shot(4.0).camera("move.tilt_up", 0.4),
        shot(8.0).camera("move.push_in", 0.8).enters(fx("rveg.light_leak", []), 1.4),
        shot(4.0).camera("move.pan_left", 0.4),
        shot(4.0).camera("move.push_in", 0.6),
        shot(8.0).camera("move.pull_out", 0.8).enters(fx("rveg.dip_to_color", []), 1.2),
    ];
    let (clips, end) = b.shots(0.0, shots, Some(-10.0));
    b.look("Soft cinema", 1.0);
    b.p.video_tracks[CLIPS].fx = vec![fx("rveg.film_grain", [("amount", 0.12.into())]), fx("rveg.vignette", [("amount", 0.3.into())])];
    b.fades(clips[0], clips[clips.len() - 1], (2.0, 2.5));
    let words = |size: f32| -> [(&'static str, ParamValue); 8] {
        [
            ("weight", ParamValue::Choice(3)),
            ("size", size.into()),
            ("tracking", 40.0.into()),
            ("anim_in", ParamValue::Choice(8)),
            ("in_duration", 2.2.into()),
            ("anim_out", ParamValue::Choice(2)),
            ("out_duration", 1.2.into()),
            ("anim_order", ParamValue::Choice(2)),
        ]
    };
    b.title(tr!("A film by you"), (2.0, 7.5), words(9.0));
    b.title(tr!("The end"), (end - 6.0, end - 0.5), words(10.0));
    b.done(end)
}

fn album() -> Project {
    let mut b = Builder::new(FULL_HD, FrameRate::FPS_30, 90.0);
    let in_turn = ["move.ken_burns", "move.push_in", "move.pan_right", "move.pull_out", "move.ken_burns", "move.pan_left"];
    let mut shots: Vec<Shot> = (0..11).map(|n| shot(4.0).camera(in_turn[n % 6], 0.8)).enumerate().map(|(n, s)| if n > 0 { s.dissolves(0.9) } else { s }).collect();
    shots.push(shot(8.0).camera("move.pull_out", 0.9).enters(fx("rveg.light_leak", []), 1.2));
    let (clips, end) = b.shots(0.0, shots, None);
    b.look("Warm film", 0.7);
    b.fades(clips[0], clips[clips.len() - 1], (1.0, 2.0));
    let words = |size: f32| -> [(&'static str, ParamValue); 6] { [("weight", ParamValue::Choice(4)), ("size", size.into()), ("shadow", 55.0.into()), ("anim_in", ParamValue::Choice(3)), ("in_duration", 1.2.into()), ("anim_out", ParamValue::Choice(2))] };
    b.title(tr!("Our memories"), (0.5, 4.0), words(13.0));
    b.title(tr!("To be continued…"), (end - 6.0, end - 0.5), words(9.0));
    b.done(end)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::render_video::{Quality, render_at};
    use crate::slots::Choice;
    use crate::{remusic, template};

    /// A sheet of pictures of each, to look at them: `RUSTYVEG_SHEET` is a folder.
    #[test]
    #[ignore = "to look at"]
    fn sheets() {
        use crate::render_video::render_frames;
        use rveg_video::Frame;
        let dir = std::path::PathBuf::from(std::env::var("RUSTYVEG_SHEET").unwrap());
        for s in &STARTERS {
            let p = s.build();
            let rt = Runtime::for_project(&p);
            let end = template::montage_end(&p, &rt);
            let times: Vec<i64> = (0..30).map(|k| p.settings.frame_rate.frame_at(end.scale((f64::from(k) + 0.5) / 30.0))).collect();
            let frames = render_frames(&p, &rt, &times, Quality::preview(320.0 / p.settings.width.max(p.settings.height) as f32));
            let (w, h) = frames[0].size();
            let sheet = Frame::from_fn(w * 6, h * 5, |x, y| frames[(y / h * 6 + x / w) as usize].get(x % w, y % h));
            std::fs::write(dir.join(format!("{}.png", s.id)), rveg_video::png::png(&sheet)).unwrap();
        }
    }

    #[test]
    fn every_starter_is_ready_to_be_filled() {
        for s in &STARTERS {
            let mut p = s.build();
            assert_eq!(p.validate(), Ok(()), "{}", s.id);
            assert_eq!(p.repair(), 0, "{}", s.id);
            let rt = Runtime::for_project(&p);
            assert!(p.media.iter().all(|m| rt.error(m.id).is_none()), "{}: everything in it exists", s.id);
            for r in p.video_tracks.iter().flat_map(|t| t.fx.iter().chain(t.events.iter().flat_map(|e| e.fx.iter().chain(&e.transition)))) {
                assert!(rt.registry.info(&r.plugin).is_some_and(|i| r.params.keys().all(|k| i.params.iter().any(|s| s.id == k))), "{}: {}", s.id, r.plugin);
            }
            let places = slots::all(&p, &rt);
            assert!(places.len() >= 6 && places.iter().all(|s| s.empty && !s.stays && s.needs() > 0.2), "{}: {}", s.id, places.len());
            // Its cuts fall on the beat, and its music is known.
            assert!(remusic::music(&p, &rt).is_some());
            let about = template::About::of(&p, &rt, s.name);
            assert!(about.bpm.is_some() && (8.0..60.0).contains(&about.seconds), "{}: {}", s.id, about.seconds);
            // Nothing heard but the metronome and the clips.
            let heard = p.audio_tracks.iter().flat_map(|t| &t.events).filter(|e| edit::linked_picture(&p, e).is_none()).count();
            assert_eq!(heard, 1, "{}", s.id);
            let mid = render_at(&p, &rt, places[places.len() / 2].start + Time::from_millis(300), Quality::preview(0.1));
            assert!(mid.pixels().iter().any(|p| p.r + p.g + p.b > 0.5), "{}", s.id);
            // Filled from end to end.
            let film = p.add_media("film", MediaSource::VideoGenerator { generator: PluginRef::new("rveg.gen.plasma", Default::default()), width: 320, height: 180 });
            let mut rt = Runtime::for_project(&p);
            for place in &places {
                assert!(slots::fill(&mut p, &rt, &place.clips, &Choice::whole(film)).is_some());
            }
            rt.sync(&p);
            assert!(!p.media.iter().any(|m| m.is_empty_slot()) && p.validate().is_ok());
        }
    }
}
