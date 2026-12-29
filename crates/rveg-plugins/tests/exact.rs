//! What a plug-in is told of the music and of an export, and what an export keeps of one that falls on the way.

mod common;

use std::path::PathBuf;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use common::{RATE, apart, begin_with, both, noise, plugin, processor, set, through};
use rveg_audio::fx::{Pulse, listen, unless};
use rveg_audio::{AudioBuffer, AudioContext};
use rveg_core::{ParamValues, Params, Time};

static ALONE: Mutex<()> = Mutex::new(());

/// Once this file is there, the one that falls no longer does.
fn fallen() -> PathBuf {
    PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("it fell.txt")
}

fn start() {
    begin_with(vec![(rveg_plugins::TOY.into(), rveg_plugins::TELLS.into()), (rveg_plugins::ONCE.into(), fallen().into())]);
}

#[test]
fn it_knows_where_the_music_is_and_whether_it_has_its_time() {
    let _alone = ALONE.lock().unwrap_or_else(|e| e.into_inner());
    start();
    for f in both("Toy Gain") {
        let told = |live: bool| {
            let make = move || {
                if live {
                    listen();
                }
                let (mut fx, values) = (processor(f, 2), ParamValues::new());
                let p = Params::new(f.info.params, &values);
                let ctx = AudioContext { pulse: Pulse { tempo: 174.0, beat: 10.5, bar: 3 }, ..AudioContext::new(RATE, Time::from_seconds(2.0)) };
                // More than it takes at once.
                let (mut b, end) = (AudioBuffer::new(2, 6000), Instant::now() + Duration::from_secs(30));
                while b.channel(0)[0] == 0.0 {
                    assert!(Instant::now() < end);
                    fx.prepare(&p, &ctx);
                    fx.process(&mut b, &p, &ctx);
                }
                b.channel(1).to_vec()
            };
            std::thread::spawn(make).join().unwrap()
        };
        for live in [false, true] {
            let said = told(live);
            for i in [0, 256, 4096, 5996] {
                let beat = 10.5 + (i + 1) as f64 / f64::from(RATE) * 174.0 / 60.0;
                assert_eq!([said[i], said[i + 2], said[i + 3]], [174.0, 3.0, f32::from(u8::from(!live))], "{} at {i}", f.info.id);
                assert!((f64::from(said[i + 1]) - beat).abs() < 1e-3, "{} at {i}: {} and not {beat}", f.info.id, said[i + 1]);
            }
        }
    }
}

#[test]
fn one_that_falls_on_the_way_goes_on_as_if_it_had_not() {
    let _alone = ALONE.lock().unwrap_or_else(|e| e.into_inner());
    start();
    for f in both("Toy That Falls") {
        let _ = std::fs::remove_file(fallen());
        rveg_plugins::forgive(f.info.id);
        let (start, sound) = (Instant::now(), noise(2, 20_000));
        // What it holds back when it falls is lost with it, unless it hears it again.
        let values = ParamValues::from([set(f, "Look ahead", 1500.0), set(f, "Gain", -20.0)]);
        let out = through(f, &values, &sound, 512);
        assert!(fallen().exists(), "{} did not fall", f.info.id);
        let events = rveg_plugins::troubles_since(start);
        let off: Vec<usize> = (0..sound.frames()).filter(|i| (out.channel(0)[*i] - sound.channel(0)[*i] * 0.1).abs() > 1e-6).collect();
        assert!(apart(&out, &sound, 0.1) < 1e-6, "{}: {} samples, from {:?} to {:?}, {events:?}", f.info.id, off.len(), off.first(), off.last());
        assert!(events.iter().any(|e| e.id == f.info.id) && events.iter().all(|e| !e.out), "{events:?}");
        rveg_plugins::forgive(f.info.id);
    }
}

#[test]
fn nobody_waits_for_one_that_hangs_once_the_export_is_cancelled() {
    let _alone = ALONE.lock().unwrap_or_else(|e| e.into_inner());
    start();
    let f = plugin("clap:toy.hangs");
    let sound = noise(2, 4000);
    let begun = Instant::now();
    let out = unless(&|| begun.elapsed() > Duration::from_secs(3), || through(f, &ParamValues::new(), &sound, 512));
    let took = begun.elapsed();
    assert!(took > Duration::from_secs(2) && took < Duration::from_secs(8), "{took:?}");
    assert_eq!(out.frames(), sound.frames());
    // The program still hangs. It is ended, and whoever comes next, who sees it, gets another one.
    f.door().program(Duration::from_secs(1)).unwrap().unwrap().end();
    let mono = plugin("clap:toy.mono");
    assert_eq!(through(mono, &ParamValues::new(), &sound, 512), sound);
    rveg_plugins::forgive(f.info.id);
}
