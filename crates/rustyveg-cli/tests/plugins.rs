//! The plug-ins of others in a whole project: mixed by the engine, each in its program, and through the
//! command line. They are made up ([`rveg_plugins::TOY`]).

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Once;
use std::time::{Duration, Instant};

use rveg_audio::AudioBuffer;
use rveg_core::{Envelope, Keyframe, ParamKind, ParamValue, PluginRef, Time};
use rveg_engine::render_audio::AudioRenderer;
use rveg_engine::{AudioEvent, MediaSource, Project, Runtime, document, plugins, render_audio};
use rveg_plugins::{Known, Place};

const PROGRAM: &str = env!("CARGO_BIN_EXE_rustyveg-render");

/// A folder of this test, with the two made up libraries.
fn begin() -> PathBuf {
    let folder = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("plug-ins of a project");
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        rveg_plugins::set_place(Place { program: PROGRAM.into(), vars: vec![(rveg_plugins::TOY.into(), "1".into())] });
        let inside = folder.join("libraries/toy.vst3/Contents/x86_64-win");
        std::fs::create_dir_all(&inside).unwrap();
        for file in [folder.join("libraries/toy.clap"), inside.join("toy.vst3")] {
            std::fs::write(file, "made up").unwrap();
        }
        let known = rveg_plugins::search(&[folder.join("libraries")], &Known::default(), false, &Default::default());
        rveg_plugins::publish(&known);
    });
    folder
}

/// A project of two seconds: two tones, each on its track.
fn project() -> Project {
    let mut p = Project::default();
    for (name, pitch) in [("One", 220.0), ("Two", 660.0)] {
        let tone = p.add_media(name, MediaSource::AudioGenerator { generator: PluginRef::new("rveg.gen.tone", [("frequency".to_owned(), ParamValue::from(pitch)), ("length".to_owned(), 2.0.into())].into()) });
        let id = p.new_id();
        p.add_audio_track(name).add(AudioEvent::new(id, tone, Time::ZERO, Time::from_seconds(2.0)));
    }
    p
}

/// One of the made up effects, with a setting: `share` of the way from its least value to its most.
fn toy(id: &str, settings: &[(&str, f32)]) -> PluginRef {
    let found = rveg_plugins::found(id).unwrap_or_else(|| panic!("{id} is not there"));
    let mut fx = plugins::fresh(&found.info);
    for (name, share) in settings {
        let spec = found.info.params.iter().find(|s| s.label == *name).unwrap();
        let ParamKind::Float { min, max, .. } = spec.kind else { panic!("{name} is not a number") };
        fx.params.insert(spec.id.to_owned(), (min + (max - min) * share).into());
    }
    fx
}

fn vst3(name: &str) -> &'static str {
    rveg_plugins::all().into_iter().find(|f| f.info.name == name && f.info.id.starts_with("vst3:")).unwrap().info.id
}

fn whole(p: &Project) -> AudioBuffer {
    render_audio(p, &Runtime::for_project(p), Time::ZERO, Time::from_seconds(2.0))
}

/// The largest difference between two sounds, `b` times `gain`.
fn apart(a: &AudioBuffer, b: &AudioBuffer, gain: f32) -> f32 {
    assert_eq!((a.channels(), a.frames()), (b.channels(), b.frames()));
    (0..a.channels()).flat_map(|ch| a.channel(ch).iter().zip(b.channel(ch))).fold(0.0, |m, (a, b)| m.max((a - b * gain).abs()))
}

/// `b` times `gain`, or where it is not.
fn same(a: &AudioBuffer, b: &AudioBuffer, gain: f32, what: &str) {
    let off: Vec<usize> = (0..a.frames()).filter(|i| (0..a.channels()).any(|ch| (a.channel(ch)[*i] - b.channel(ch)[*i] * gain).abs() > 1e-4)).collect();
    assert!(off.is_empty(), "{what}: {} samples from {:?} to {:?}, by {}, {:?}", off.len(), off.first(), off.last(), apart(a, b, gain), rveg_plugins::troubles_since(Instant::now() - Duration::from_secs(5)));
}

/// Where 0 dB is between the least and the most gain.
const PLAIN: f32 = 60.0 / 84.0;

#[test]
fn a_plug_in_of_a_track_a_clip_or_the_master_is_heard_in_its_place() {
    begin();
    let p = project();
    let plain = whole(&p);
    assert!(plain.peak() > 0.05);
    // −20 dB, however late it answers, wherever it is.
    for id in ["clap:toy.gain", vst3("Toy Gain")] {
        let quiet = toy(id, &[("Gain", 40.0 / 84.0), ("Look ahead", 0.25)]);
        let mut q = p.clone();
        q.master_fx.push(quiet.clone());
        same(&whole(&q), &plain, 0.1, &format!("{id} on the master"));
        let mut q = p.clone();
        q.audio_tracks.iter_mut().for_each(|t| t.fx.push(quiet.clone()));
        same(&whole(&q), &plain, 0.1, &format!("{id} on the tracks"));
        let mut q = p.clone();
        q.audio_tracks.iter_mut().for_each(|t| t.events[0].fx.push(quiet.clone()));
        same(&whole(&q), &plain, 0.1, &format!("{id} on the clips"));
    }
}

#[test]
fn a_setting_that_moves_follows_its_keyframes() {
    begin();
    let p = project();
    let plain = whole(&p);
    let mut fx = toy("clap:toy.gain", &[]);
    let gain = rveg_plugins::found("clap:toy.gain").unwrap().info.params.iter().find(|s| s.label == "Gain").unwrap().id;
    let mut env = Envelope::constant(0.0f32);
    env.insert(Keyframe::new(Time::from_seconds(1.0), -40.0, rveg_core::Curve::Hold));
    fx.params.insert(gain.to_owned(), ParamValue::Float(env));
    let mut q = p.clone();
    q.master_fx.push(fx);
    let out = whole(&q);
    let peak = |b: &AudioBuffer, from: usize, to: usize| b.channel(0)[from..to].iter().fold(0.0f32, |m, x| m.max(x.abs()));
    // It goes down by 40 dB on the way to one second, whatever the shape of the way.
    assert!((peak(&out, 0, 2000) / peak(&plain, 0, 2000) - 1.0).abs() < 0.2);
    assert!((peak(&out, 50_000, 90_000) / peak(&plain, 50_000, 90_000) - 0.01).abs() < 1e-3, "{}", peak(&out, 50_000, 90_000));
}

#[test]
fn a_chain_that_stays_goes_on_while_the_others_change() {
    begin();
    let mut p = project();
    p.master_fx.push(toy(vst3("Toy Gain"), &[("Gain", PLAIN), ("Look ahead", 0.5)]));
    let rt = Runtime::for_project(&p);
    let mut live = AudioRenderer::new();
    let mut heard = AudioBuffer::new(p.settings.channels, 96_000);
    let mut block = AudioBuffer::new(p.settings.channels, 512);
    for i in 0..187 {
        // Another effect comes on a track, moves after another one, and goes: the master's never starts again.
        match i {
            40 => p.audio_tracks[1].fx.push(toy("clap:toy.gain", &[])),
            80 => p.audio_tracks[1].fx.insert(0, PluginRef::new("rveg.gain", Default::default())),
            120 => p.audio_tracks[1].fx.clear(),
            _ => {}
        }
        live.render(&p, &rt, i * 512, &mut block);
        heard.write_at(i as usize * 512, &block);
    }
    let end = 186 * 512;
    let plain = whole(&project());
    let worst = (0..end).fold(0.0f32, |m, i| m.max((heard.channel(0)[i] - plain.channel(0)[i]).abs()));
    assert!(worst < 1e-3, "{worst}");
}

fn command_line(folder: &Path, project: &Path, out: &Path) -> String {
    let done = Command::new(PROGRAM).arg(project).arg("--out").arg(out).envs([("APPDATA", folder.join("settings").into_os_string()), (rveg_plugins::TOY, "1".into()), ("RUSTYVEG_LANG", "en".into())]).output().unwrap();
    let said = format!("{}{}", String::from_utf8_lossy(&done.stdout), String::from_utf8_lossy(&done.stderr));
    assert!(done.status.success(), "{said}");
    said
}

#[test]
fn the_command_line_finds_them_and_says_what_is_missing() {
    let folder = begin();
    // The editor left there where the user has some.
    let mut known = Known::default();
    known.folders = vec![folder.join("libraries")];
    known.write(&folder.join("settings/Rustyveg").join(rveg_plugins::KNOWN_FILE)).unwrap();
    let mut p = project();
    (p.settings.width, p.settings.height) = (64, 36);
    p.master_fx.push(toy("clap:toy.gain", &[("Gain", 40.0 / 84.0)]));
    p.audio_tracks[0].fx.push(PluginRef { name: "Big Hall".into(), ..PluginRef::new("vst3:0123456789ABCDEF0123456789ABCDEF", Default::default()) });
    let (file, out) = (folder.join("project.rveg"), folder.join("out"));
    document::save(&p, &file).unwrap();
    let said = command_line(&folder, &file, &out);
    assert!(said.contains("“Big Hall”") && !said.contains("Toy"), "{said}");
    let wav = std::fs::read_dir(&out).unwrap().flatten().map(|e| e.path()).find(|p| p.extension().is_some_and(|e| e == "wav")).expect("the sound");
    let sound = rveg_audio::wav::decode_wav(&std::fs::read(wav).unwrap()).unwrap();
    assert_eq!(sound.sample_rate, p.settings.sample_rate);
    assert!(apart(&sound.data, &whole(&project()), 0.1) < 1e-3, "{}", apart(&sound.data, &whole(&project()), 0.1));
    // One that falls is told about, and the sound is there all the same.
    p.audio_tracks[0].fx = vec![toy("clap:toy.falls", &[])];
    document::save(&p, &file).unwrap();
    let said = command_line(&folder, &file, &out);
    assert!(said.contains("“Toy That Falls”"), "{said}");
}

/// What only the window of a plug-in changes: here half as loud. In the file, then heard.
#[test]
fn what_a_plug_in_keeps_goes_through_the_file_and_is_heard() {
    let folder = begin();
    let plain = whole(&project());
    // Its settings, one after the other; the last one is the hidden one.
    let hidden: Vec<u8> = [0.0f64, 0.0, 0.0, 0.0, 1.0].iter().flat_map(|v| v.to_le_bytes()).collect();
    let both = [b"vst3".as_slice(), &(hidden.len() as u32).to_le_bytes(), &hidden].concat();
    for (id, bytes) in [("clap:toy.gain", hidden), (vst3("Toy Gain"), both)] {
        let mut p = project();
        let mut fx = toy(id, &[]);
        fx.state = Some(rveg_core::Chunk::new(bytes));
        // On two tracks: one with a setting that says another thing than what is kept.
        p.audio_tracks[0].fx.push(fx.clone());
        p.audio_tracks[1].fx.push(PluginRef { params: toy(id, &[("Gain", 40.0 / 84.0)]).params, ..fx });
        let file = folder.join(format!("kept {}.rveg", &id[..4]));
        document::save(&p, &file).unwrap();
        let text = std::fs::read_to_string(&file).unwrap();
        assert!(text.contains("\"version\": 9") || text.contains("\"version\":9"), "{}", &text[..200]);
        let q = document::load(&file).unwrap();
        assert_eq!(q.audio_tracks, p.audio_tracks);
        let mut wanted = project();
        for (t, gain) in wanted.audio_tracks.iter_mut().zip([0.5, 0.05]) {
            t.volume_db = Envelope::constant(20.0 * f32::log10(gain));
        }
        same(&whole(&q), &whole(&wanted), 1.0, id);
        // One that was damaged is left out, and the project opens.
        let k = text.find("\"state\"").unwrap() + 12;
        let mut damaged = text.into_bytes();
        damaged[k] = b'?';
        std::fs::write(&file, damaged).unwrap();
        let q = document::load(&file).unwrap();
        assert!(q.audio_tracks[0].fx[0].state.is_none() && q.audio_tracks[1].fx[0].state.is_some());

        // Changed while it plays, and taken away: it is not started again.
        let mut p = project();
        p.master_fx.push(toy(id, &[]));
        let (rt, mut live) = (Runtime::for_project(&p), AudioRenderer::new());
        let mut block = AudioBuffer::new(p.settings.channels, 512);
        for i in 0..150usize {
            match i {
                50 => p.master_fx[0].state = q.audio_tracks[1].fx[0].state.clone(),
                100 => p.master_fx[0].state = None,
                _ => {}
            }
            live.render(&p, &rt, i as i64 * 512, &mut block);
            let gain = if (50..100).contains(&i) { 0.5 } else { 1.0 };
            let off = (0..512).fold(0.0f32, |m, k| m.max((block.channel(0)[k] - plain.channel(0)[i * 512 + k] * gain).abs()));
            // It has a block or two to come.
            assert!(off < 1e-3 || [50, 51, 100, 101].contains(&i), "{id}, block {i}: {off}");
        }
    }
}
