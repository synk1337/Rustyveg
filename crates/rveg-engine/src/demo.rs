//! Demo project: 12 seconds that exercise the five priorities.
//!
//! | Time         | "Images" track                            | Audio                          |
//! |--------------|-------------------------------------------|--------------------------------|
//! | 0 – 0.5 s    | Flash out of black (played by the fade)   | Impact, music                  |
//! | 0 – 3.5 s    | 240 fps test pattern, velocity ramps      |                                |
//! | 3 – 3.5 s    | Iris transition                           | Whoosh                         |
//! | 3 – 6.5 s    | HD photo, Pan/Crop with 3 keyframes       |                                |
//! | 4.35 – 4.65 s| Smooth cut hiding a jump in the Pan/Crop  |                                |
//! | 6 – 6.5 s    | Linear wipe, strong ease                  | Whoosh                         |
//! | 6 – 9.5 s    | Plasma: animated blur, color, glow…       |                                |
//! | 9 – 9.5 s    | Zoom with radial blur                     | Whoosh                         |
//! | 9 – 12 s     | Test pattern + sepia, shake, flash, fade  | Impact at 10 s                 |
//!
//! All media are generators: the project depends on no file.

use rveg_core::params::values;
use rveg_core::{Curve, Envelope, FrameRate, Keyframe, PluginRef, Time};
use rveg_video::{CropRect, PanCrop};

use crate::model::*;

pub const WIDTH: u32 = 640;
pub const HEIGHT: u32 = 360;
pub const SAMPLE_RATE: u32 = 48_000;

fn s(x: f64) -> Time {
    Time::from_seconds(x)
}

fn hold(keys: &[(f64, f32)]) -> Envelope<f32> {
    Envelope::from_keys(keys.iter().map(|(t, v)| Keyframe::at(*t, *v, Curve::Hold)))
}

fn fx(id: &str, params: rveg_core::ParamValues) -> PluginRef {
    PluginRef::new(id, params)
}

/// Velocity envelope of the first sequence: normal → slow motion → 400 % speed-up
/// → reverse → resume.
pub fn velocity_envelope() -> Envelope<f64> {
    Envelope::from_keys([
        Keyframe::at(0.0, 1.0, Curve::Linear),
        Keyframe::at(0.6, 1.0, Curve::Smooth),
        Keyframe::at(1.0, 0.2, Curve::Linear),
        Keyframe::at(1.6, 0.2, Curve::Sharp),
        Keyframe::at(2.0, 4.0, Curve::Linear),
        Keyframe::at(2.3, 4.0, Curve::Smooth),
        Keyframe::at(2.6, -1.0, Curve::Linear),
        Keyframe::at(3.0, -1.0, Curve::Smooth),
        Keyframe::at(3.3, 1.0, Curve::Linear),
    ])
}

pub fn build() -> Project {
    let rate = FrameRate::FPS_30;
    let mut p = Project::new(ProjectSettings {
        width: WIDTH,
        height: HEIGHT,
        frame_rate: rate,
        sample_rate: SAMPLE_RATE,
        channels: 2,
        motion_blur: Some(MotionBlur { samples: 6, shutter: 0.5 }),
        hdr: None,
    });

    // --- Media ----------------------------------------------------------------------------
    let video = |p: &mut Project, name: &str, id: &str, params, w, h| {
        p.add_media(name, MediaSource::VideoGenerator { generator: PluginRef::new(id, params), width: w, height: h })
    };
    let clock = video(&mut p, "Test pattern 240 fps", "rveg.gen.clock", values([("accent", [1.0, 0.42, 0.21, 1.0].into())]), WIDTH, HEIGHT);
    let photo = video(&mut p, "HD photo", "rveg.gen.landscape", Default::default(), 1920, 1080);
    let plasma = video(&mut p, "Plasma", "rveg.gen.plasma", Default::default(), WIDTH, HEIGHT);
    let clock2 = video(&mut p, "Blue test pattern", "rveg.gen.clock", values([("accent", [0.25, 0.82, 1.0, 1.0].into())]), WIDTH, HEIGHT);
    let titles: Vec<Id> = ["1 / VELOCITY", "2 / PAN-CROP", "3 / VIDEO FX", "4 / TRANSITIONS + SFX"]
        .iter()
        .map(|t| video(&mut p, t, "rveg.gen.text", values([("text", (*t).into()), ("size", 3.0.into())]), WIDTH, HEIGHT))
        .collect();
    let audio = |p: &mut Project, name: &str, id: &str, params| p.add_media(name, MediaSource::AudioGenerator { generator: PluginRef::new(id, params) });
    let music = audio(&mut p, "Music", "rveg.gen.demo_song", values([("length", 12.0.into())]));
    let whoosh = audio(&mut p, "Whoosh", "rveg.gen.whoosh", values([("length", 0.9.into()), ("seed", 7.0.into())]));
    let impact = audio(&mut p, "Impact", "rveg.gen.impact", values([("length", 1.4.into()), ("seed", 11.0.into())]));

    // --- Titles track (foreground) ----------------------------------------------------------
    let text_id = p.new_id();
    let mut text = VideoTrack::new(text_id, "Titles");
    for (media, (from, to)) in titles.iter().zip([(0.15, 2.6), (3.6, 5.6), (6.6, 8.6), (9.6, 11.2)]) {
        let fade = Fade::new(s(0.25), Curve::Smooth);
        text.add(VideoEvent::new(p.new_id(), *media, s(from), s(to - from)).with_fades(fade, fade));
    }

    // --- Images track ------------------------------------------------------------------------
    let images_id = p.new_id();
    let mut images = VideoTrack::new(images_id, "Images");

    // 1. Velocity: test pattern at 240 fps (like a high-frame-rate game capture), out of black with
    //    a flash, on the impact at 0 s.
    let mut first = VideoEvent::new(p.new_id(), clock, s(0.0), s(3.5)).with_velocity(velocity_envelope()).with_fades(Fade::new(s(0.5), Curve::Smooth), Fade::NONE);
    first.fade_in_transition = Some(fx("rveg.flash", values([])));
    images.add(first);

    // 2. Pan/Crop: overview → lake → zoom on the sun with rotation. A jump cut takes 0.35 s out of
    //    the move at 4.5 s, hidden by a smooth cut (the framing glides instead of jumping).
    let full = CropRect::fill(1920, 1080, WIDTH as f64 / HEIGHT as f64);
    let path = Envelope::from_keys([
        Keyframe::at(0.0, full, Curve::Smooth),
        Keyframe::at(1.5, full.zoom(1.7).centered_at(760.0, 640.0), Curve::Smooth),
        Keyframe::at(3.5, full.zoom(3.4).centered_at(1402.0, 302.0).rotated(8.0), Curve::Linear),
    ]);
    images.add(
        VideoEvent::new(p.new_id(), photo, s(3.0), s(1.65))
            .with_pan_crop(PanCrop::new(path.clone()))
            .with_transition(fx("rveg.iris", values([("feather", 0.08.into())])), Curve::Smooth),
    );
    let resume = 1.35 + 0.35; // where the second part picks up the move and the picture
    images.add(
        VideoEvent::new(p.new_id(), photo, s(4.35), s(2.15))
            .with_take_offset(s(resume))
            .with_pan_crop(PanCrop::new(path.shifted(s(-resume))))
            .with_transition(fx("rveg.smooth_cut", values([])), Curve::Smooth),
    );

    // 3. Animated video effects: focus pull (blur → sharp), black and white → saturated colors. The
    //    wipe eases in and out strongly (a point on its progress).
    let mut wipe = VideoEvent::new(p.new_id(), plasma, s(6.0), s(3.5)).with_transition(fx("rveg.linear_wipe", values([("angle", 25.0.into()), ("feather", 0.12.into())])), Curve::Slow);
    wipe.transition_keys = vec![ProgressKey::new(0.5, 0.5, Curve::Fast)];
    images.add(
        wipe
            .with_fx(fx("rveg.gaussian_blur", values([("radius", Envelope::ramp(s(0.0), 18.0, s(1.2), 0.0, Curve::Smooth).into())])))
            .with_fx(fx(
                "rveg.color_corrector",
                values([
                    ("saturation", Envelope::ramp(s(1.3), 0.0, s(2.4), 1.6, Curve::Smooth).into()),
                    ("gamma", 1.1.into()),
                    ("tint", [1.0, 0.95, 0.85, 1.0].into()),
                ]),
            ))
            .with_fx(fx("rveg.glow", values([("threshold", 0.72.into()), ("intensity", 0.9.into()), ("radius", 14.0.into())])))
            .with_fx(fx("rveg.vignette", values([("amount", 0.65.into()), ("radius", 0.7.into()), ("softness", 0.6.into())]))),
    );

    // 4. Zoom transition + shake and flash on the impact at 10 s, final fade to black.
    let hit = 1.0; // local time of the impact
    images.add(
        VideoEvent::new(p.new_id(), clock2, s(9.0), s(3.0))
            .with_take_offset(s(2.0))
            .with_transition(fx("rveg.zoom", values([("amount", 1.4.into())])), Curve::Linear)
            .with_fades(Fade::NONE, Fade::new(s(1.0), Curve::Smooth))
            .with_fx(fx("rveg.sepia", values([("amount", 0.85.into())])))
            .with_fx(fx("rveg.invert", values([("amount", hold(&[(0.0, 0.0), (hit, 1.0), (hit + 2.0 / 30.0, 0.0)]).into())])))
            .with_fx(fx(
                "rveg.shake",
                values([
                    ("amplitude", Envelope::from_keys([Keyframe::at(0.0, 0.0, Curve::Hold), Keyframe::at(hit, 16.0, Curve::Fast), Keyframe::at(hit + 0.7, 0.0, Curve::Linear)]).into()),
                    ("rotation", Envelope::from_keys([Keyframe::at(0.0, 0.0, Curve::Hold), Keyframe::at(hit, 3.0, Curve::Fast), Keyframe::at(hit + 0.7, 0.0, Curve::Linear)]).into()),
                    ("frequency", 14.0.into()),
                    ("seed", 42.0.into()),
                ]),
            )),
    );

    p.video_tracks = vec![text, images];
    // Burned-in timecode: present but disabled, enabled in Project Properties.
    p.video_output_fx.push(PluginRef { enabled: false, ..fx("rveg.timecode", values([("size", 2.0.into())])) });

    // --- Audio --------------------------------------------------------------------------------
    let music_id = p.new_id();
    let mut music_track = AudioTrack::new(music_id, "Music");
    music_track.fx = vec![
        fx("rveg.eq", values([("low_gain", 3.0.into()), ("mid1_gain", (-2.0).into()), ("high_gain", 2.0.into())])),
        fx("rveg.compressor", values([("threshold", (-18.0).into()), ("ratio", 3.0.into()), ("makeup", 3.0.into())])),
        fx("rveg.reverb", values([("room_size", 0.55.into()), ("wet", 0.18.into()), ("dry", 0.9.into())])),
    ];
    music_track.volume_db = (-4.0).into();
    music_track.add(AudioEvent::new(p.new_id(), music, s(0.0), s(12.0)).with_fades(Fade::new(s(0.05), Curve::Linear), Fade::new(s(1.5), Curve::Smooth)));

    let sfx_id = p.new_id();
    let mut sfx_track = AudioTrack::new(sfx_id, "SFX");
    sfx_track.fx = vec![fx("rveg.delay", values([("time", 160.0.into()), ("feedback", 0.25.into()), ("mix", 0.2.into())]))];
    sfx_track.volume_db = (-2.0).into();
    for peak in [3.25, 6.25, 9.25] {
        sfx_track.add(AudioEvent::new(p.new_id(), whoosh, s(peak - 0.45), s(0.9)));
    }
    for at in [0.0, 10.0] {
        sfx_track.add(AudioEvent::new(p.new_id(), impact, s(at), s(1.4)).with_gain(-1.0));
    }

    p.audio_tracks = vec![music_track, sfx_track];
    p.master_fx.push(fx("rveg.compressor", values([("threshold", (-8.0).into()), ("ratio", 8.0.into()), ("attack", 1.0.into()), ("release", 80.0.into())])));
    p.master_volume_db = (-1.0).into();
    p.markers = vec![
        Marker { time: s(3.25), label: "Iris".into() },
        Marker { time: s(4.5), label: "Smooth cut".into() },
        Marker { time: s(6.25), label: "Wipe".into() },
        Marker { time: s(9.25), label: "Zoom".into() },
        Marker { time: s(10.0), label: "Impact".into() },
    ];
    p
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime::Runtime;

    #[test]
    fn demo_is_valid_and_survives_a_save() {
        let p = build();
        assert_eq!(p.validate(), Ok(()));
        let rt = Runtime::for_project(&p);
        for m in &p.media {
            assert!(rt.error(m.id).is_none(), "{}: {:?}", m.name, rt.error(m.id));
        }
        assert_eq!(crate::document::from_json(&crate::document::to_json(&p)).unwrap(), p);
    }
}
