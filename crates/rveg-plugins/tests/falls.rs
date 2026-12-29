//! Plug-ins that do wrong: they fall, or no longer answer. One at a time, for they take each other with them.

mod common;

use std::sync::Mutex;
use std::time::{Duration, Instant};

use common::{RATE, apart, begin, both, noise, plugin, processor, set, through};
use rveg_audio::AudioContext;
use rveg_core::{ParamValues, Params, Time};

static ALONE: Mutex<()> = Mutex::new(());

#[test]
fn one_that_falls_takes_nothing_with_it() {
    let _alone = ALONE.lock();
    begin();
    let gain = both("Toy Gain");
    for (k, f) in both("Toy That Falls").into_iter().enumerate() {
        let start = Instant::now();
        let sound = noise(2, 20_000);
        // It falls, is started again, falls again, and the sound goes on without it.
        let out = through(f, &ParamValues::new(), &sound, 512);
        assert_eq!(apart(&out, &sound, 1.0), 0.0);
        let events = rveg_plugins::troubles_since(start);
        assert!(events.iter().any(|e| e.id == f.info.id && e.out), "{events:?}");
        assert!(rveg_plugins::trouble(f.info.id).is_some());
        assert!(start.elapsed() < Duration::from_secs(20), "{:?}", start.elapsed());
        // Another one of the same library: given up with it, until someone asks.
        assert!(apart(&through(gain[k], &ParamValues::from([set(gain[k], "Gain", -20.0)]), &sound, 512), &sound, 1.0) < 1e-6);
        rveg_plugins::forgive(f.info.id);
        assert!(rveg_plugins::trouble(f.info.id).is_none());
        assert!(apart(&through(gain[k], &ParamValues::from([set(gain[k], "Gain", -20.0)]), &sound, 512), &sound, 0.1) < 1e-6);
        rveg_plugins::forgive(gain[k].info.id);
    }
}

#[test]
fn someone_who_listens_never_waits_for_one_that_hangs() {
    let _alone = ALONE.lock();
    begin();
    let f = plugin("clap:toy.hangs");
    rveg_audio::fx::listen();
    let (mut fx, values) = (processor(f, 2), ParamValues::new());
    let (p, sound) = (Params::new(f.info.params, &values), noise(2, 512));
    let ctx = AudioContext { sample_rate: RATE, time: Time::ZERO };
    let (mut longest, start) = (Duration::ZERO, Instant::now());
    // It hangs after 2000 samples; five seconds later its program is ended.
    while start.elapsed() < Duration::from_secs(6) {
        let (mut b, one) = (sound.clone(), Instant::now());
        fx.prepare(&p, &ctx);
        fx.process(&mut b, &p, &ctx);
        longest = longest.max(one.elapsed());
        assert_eq!(apart(&b, &sound, 1.0), 0.0);
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(longest < Duration::from_millis(600), "{longest:?}");
    rveg_plugins::forgive(f.info.id);
}
