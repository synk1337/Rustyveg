//! The plug-ins in their own programs, as the editor uses them: made up ones ([`rveg_plugins::TOY`]), of both
//! kinds, that do what they are told. Those that do not are in `falls.rs`: they would take these with them.

mod common;

use std::path::PathBuf;
use std::time::{Duration, Instant};

use common::{RATE, apart, begin, both, noise, processor, set, through};
use rveg_audio::{AudioBuffer, AudioContext};
use rveg_core::{Curve, Envelope, Keyframe, ParamKind, ParamValue, ParamValues, Params, Time, params};
use rveg_plugins::{Known, Place, Progress};

#[test]
fn a_folder_of_plug_ins_is_searched_without_risk() {
    let folder = begin();
    let known = rveg_plugins::search(std::slice::from_ref(&folder), &Known::default(), false, &Progress::default());
    assert_eq!(known.libraries.len(), 3, "{known:#?}");
    for l in &known.libraries {
        let names: Vec<&str> = l.cards.iter().map(|c| c.name.as_str()).collect();
        if l.path.ends_with("broken.clap") {
            assert!(names.is_empty() && matches!(&l.troubles[..], [(None, _)]), "{l:?}");
            continue;
        }
        // The one that falls while it is described does not take the others with it; one that makes a sound
        // of nothing is not an effect.
        assert_eq!(names, ["Toy Gain", "Toy Mono", "Toy Side", "Toy Nonsense", "Toy That Falls", "Toy That Hangs"], "{l:?}");
        assert!(matches!(&l.troubles[..], [(Some(n), _)] if n == "Toy Too Fragile"), "{:?}", l.troubles);
        assert_eq!((l.cards[0].vendor.as_str(), l.cards[0].version.as_str()), ("Rustyveg", "1.0"));
    }
    // Kept in a file, nothing is asked again of a library that did not change: it would give its name back.
    let mut known = known;
    known.libraries.iter_mut().flat_map(|l| &mut l.cards).for_each(|c| c.vendor = "Someone".into());
    let file = folder.join("known.json");
    known.write(&file).unwrap();
    assert_eq!(Known::read(&file), known);
    assert_eq!(rveg_plugins::search(std::slice::from_ref(&folder), &known, false, &Progress::default()), known);
    std::fs::write(&file, "{").unwrap();
    assert_eq!(Known::read(&file), Known::default());
    assert_eq!(rveg_plugins::find(&[folder.join("some maker"), folder.join("SOME MAKER"), folder.join("nowhere")]).len(), 1);
}

#[test]
fn settings_are_declared_like_those_of_the_editor() {
    begin();
    for f in both("Toy Gain") {
        let labels: Vec<&str> = f.info.params.iter().map(|p| p.label).collect();
        assert_eq!(labels, ["Gain", "Look ahead", "Shape", "Muted"], "the hidden one is not there");
        assert!(matches!(f.info.params[0].kind, ParamKind::Float { step: 0.0, .. }), "{:?}", f.info.params[0]);
        assert!(matches!(f.info.params[1].kind, ParamKind::Float { step, .. } if step > 0.0), "{:?}", f.info.params[1]);
        assert!(matches!(f.info.params[2].kind, ParamKind::Choice { options: ["Plain", "Upside down", "Silent"], default: 0 }), "{:?}", f.info.params[2]);
        assert!(matches!(f.info.params[3].kind, ParamKind::Toggle { default: false }), "{:?}", f.info.params[3]);
        assert_eq!(f.info.category, "Rustyveg");
        // Its values, as it writes them itself.
        let (id, value) = set(f, "Gain", -6.0);
        let ParamValue::Float(v) = value else { panic!() };
        let until = Instant::now() + Duration::from_secs(20);
        let text = loop {
            match rveg_plugins::text(f.info.id, &id, v.value_at(Time::ZERO)) {
                Some(t) => break t,
                None => assert!(Instant::now() < until),
            }
            std::thread::sleep(Duration::from_millis(5));
        };
        assert_eq!(text, "-6.00 dB");
        let back = rveg_plugins::value(f.info.id, &id, "-6 dB").unwrap();
        assert!((back - v.value_at(Time::ZERO)).abs() < 1e-5, "{back}");
        assert_eq!(rveg_plugins::value(f.info.id, &id, "loud"), None);
    }
}

#[test]
fn the_sound_goes_through_and_comes_back_in_time() {
    begin();
    for name in ["Toy Gain", "Toy Mono", "Toy Side"] {
        for f in both(name) {
            for channels in [1, 2] {
                let sound = noise(channels, 6000);
                let out = through(f, &ParamValues::new(), &sound, 512);
                assert_eq!(apart(&out, &sound, 1.0), 0.0, "{}: as it is", f.info.id);
                let values = ParamValues::from([set(f, "Gain", -20.0), set(f, "Look ahead", 777.0), set(f, "Shape", 1.0)]);
                // From blocks of a few samples to more than a plug-in takes at once.
                for block in [64, 512, 3000] {
                    let out = through(f, &values, &sound, block);
                    assert!(apart(&out, &sound, -0.1) < 1e-6, "{} with blocks of {block}: {}", f.info.id, apart(&out, &sound, -0.1));
                }
            }
        }
    }
}

#[test]
fn a_setting_moves_during_the_block() {
    begin();
    let sound = AudioBuffer::from_channels(vec![vec![1.0; 4800]; 2]);
    for f in both("Toy Gain") {
        let (id, _) = set(f, "Gain", 0.0);
        let edge = |v: f32| match set(f, "Gain", v).1 {
            ParamValue::Float(e) => e.value_at(Time::ZERO),
            _ => panic!(),
        };
        let ramp = Envelope::ramp(Time::ZERO, edge(-60.0), Time::from_samples(4800, RATE), edge(0.0), Curve::Linear);
        let out = through(f, &ParamValues::from([(id, ramp.into())]), &sound, 512);
        for i in [0, 100, 700, 2400, 4700] {
            let wanted = -60.0 + 60.0 * (i / 64 * 64) as f32 / 4800.0;
            let got = 20.0 * out.channel(0)[i].log10();
            assert!((got - wanted).abs() < 0.02, "{} at {i}: {got} dB, not {wanted}", f.info.id);
        }
    }
}

#[test]
fn what_is_on_or_chosen_changes_at_the_very_sample_of_its_keyframes() {
    begin();
    let at = |n: i64| Time::from_samples(n, RATE);
    let steps = |keys: &[(i64, f32)]| ParamValue::Float(Envelope::from_keys(keys.iter().map(|(n, v)| Keyframe::new(at(*n), *v, Curve::Hold))).animated());
    for f in both("Toy Gain") {
        let id = |name: &str| set(f, name, 0.0).0;
        let values = ParamValues::from([(id("Muted"), steps(&[(0, 0.0), (1001, 1.0), (1700, 0.0)])), (id("Shape"), steps(&[(0, 0.0), (2500, 1.0), (3000, 2.0), (3100, 0.0)]))]);
        let out = through(f, &values, &AudioBuffer::from_channels(vec![vec![0.5; 4000]; 2]), 512);
        for (i, x) in out.channel(0).iter().enumerate() {
            let wanted = match i { 1001..1700 | 3000..3100 => 0.0, 2500..3000 => -0.5, _ => 0.5 };
            assert_eq!(*x, wanted, "{} at {i}", f.info.id);
        }
    }
}

#[test]
fn settings_changed_while_it_plays_are_followed() {
    begin();
    for f in both("Toy Gain") {
        let mut fx = processor(f, 2);
        let mut hear = |values: &ParamValues| {
            let ctx = AudioContext::new(RATE, Time::ZERO);
            let (p, mut b) = (Params::new(f.info.params, values), AudioBuffer::from_channels(vec![vec![0.5; 512]; 2]));
            fx.prepare(&p, &ctx);
            fx.process(&mut b, &p, &ctx);
            (b.channel(1)[511], fx.latency())
        };
        assert_eq!(hear(&ParamValues::new()), (0.5, 0));
        assert_eq!(hear(&ParamValues::from([set(f, "Muted", 1.0)])).0, 0.0);
        assert_eq!(hear(&ParamValues::new()).0, 0.5, "back to what it is by itself");
        // Later by another time, it is started again, and says so.
        let ahead = ParamValues::from([set(f, "Look ahead", 256.0)]);
        let until = Instant::now() + Duration::from_secs(10);
        while hear(&ahead).1 != 256 && f.info.id.starts_with("clap:") {
            assert!(Instant::now() < until, "{}", f.info.id);
        }
    }
}

#[test]
fn what_is_not_a_number_does_not_get_out() {
    begin();
    for f in both("Toy Nonsense") {
        let out = through(f, &ParamValues::new(), &noise(2, 2000), 512);
        assert!((0..2).all(|ch| out.channel(ch).iter().all(|x| x.is_finite())));
    }
}

/// `RUSTYVEG_PLUGINS`: a folder of real plug-ins. Says what they are, and sends a sound through each one.
#[test]
#[ignore = "needs real plug-ins"]
fn real_plug_ins() {
    rveg_plugins::set_place(Place { program: env!("CARGO_BIN_EXE_rveg-plugin-host").into(), vars: Vec::new() });
    let folder = PathBuf::from(std::env::var_os("RUSTYVEG_PLUGINS").expect("RUSTYVEG_PLUGINS"));
    let start = Instant::now();
    let known = rveg_plugins::search(&[folder], &Known::default(), false, &Progress::default());
    println!("{} libraries in {:?}", known.libraries.len(), start.elapsed());
    known.libraries.iter().filter(|l| !l.troubles.is_empty()).for_each(|l| println!("  {}: {:?}", l.path.display(), l.troubles));
    rveg_plugins::publish(&known);
    let rms = |b: &AudioBuffer| ((0..b.channels()).flat_map(|c| b.channel(c)).map(|x| f64::from(x * x)).sum::<f64>() / (b.channels() * b.frames()) as f64).sqrt();
    for f in rveg_plugins::all() {
        let kinds = f.info.params.iter().fold([0; 3], |mut n, p| {
            n[match p.kind { ParamKind::Float { .. } => 0, ParamKind::Toggle { .. } => 1, _ => 2 }] += 1;
            n
        });
        let sound = noise(2, 48_000);
        let one = Instant::now();
        let out = through(f, &ParamValues::new(), &sound, 512);
        let took = one.elapsed();
        let whole = through(f, &params::defaults(f.info.params), &sound, 512);
        let mono = through(f, &ParamValues::new(), &noise(1, 48_000), 512);
        let mut fx = processor(f, 2);
        let values = ParamValues::new();
        let p = Params::new(f.info.params, &values);
        let ctx = AudioContext::new(RATE, Time::ZERO);
        fx.prepare(&p, &ctx);
        let (mut b, blocks) = (noise(2, 512), Instant::now());
        for _ in 0..500 {
            fx.process(&mut b, &p, &ctx);
        }
        let each = blocks.elapsed() / 500;
        println!("{:<46} {:<24} {:>3} sliders {:>2} switches {:>2} lists, late {:>5}, {:.3} → {:.3} (all set {:.3}, mono {:.3}), {took:.0?} then {each:.0?} a block", f.info.id.chars().take(46).collect::<String>(), f.info.name, kinds[0], kinds[1], kinds[2], fx.latency(), rms(&sound), rms(&out), rms(&whole), rms(&mono));
        f.info.params.iter().take(4).for_each(|p| {
            let ParamKind::Float { default, .. } = p.kind else { return println!("      {}: {:?}", p.label, p.kind) };
            let until = Instant::now() + Duration::from_secs(5);
            while rveg_plugins::text(f.info.id, p.id, default).is_none() && Instant::now() < until {
                std::thread::sleep(Duration::from_millis(2));
            }
            println!("      {}: {:?}, {:?}", p.label, rveg_plugins::text(f.info.id, p.id, default), p.kind);
        });
    }
    println!("{:?}", rveg_plugins::troubles_since(start));
}

/// The same ones with every setting moving at once: twice, they give the same sound.
#[test]
#[ignore = "needs real plug-ins"]
fn real_plug_ins_move() {
    rveg_plugins::set_place(Place { program: env!("CARGO_BIN_EXE_rveg-plugin-host").into(), vars: Vec::new() });
    let folder = PathBuf::from(std::env::var_os("RUSTYVEG_PLUGINS").expect("RUSTYVEG_PLUGINS"));
    let start = Instant::now();
    rveg_plugins::publish(&rveg_plugins::search(&[folder], &Known::default(), false, &Progress::default()));
    let at = |s: f64| Time::from_seconds(s);
    for f in rveg_plugins::all() {
        let mut moving = ParamValues::new();
        for s in f.info.params {
            let (a, b, curve) = match (&s.kind, s.steps()) {
                (ParamKind::Float { min, max, default, .. }, _) => (*default, default + (max - min) * if *default > (min + max) / 2.0 { -0.25 } else { 0.25 }, Curve::Linear),
                (_, Some(n)) => (0.0, (n - 1) as f32, Curve::Hold),
                _ => continue,
            };
            moving.insert(s.id.into(), ParamValue::Float(Envelope::from_keys([(0.0, a), (0.4, b), (0.7, a)].map(|(t, v)| Keyframe::new(at(t), v, curve))).animated()));
        }
        let sound = noise(2, 48_000);
        let still = through(f, &ParamValues::new(), &sound, 512);
        let one = Instant::now();
        let moved = through(f, &moving, &sound, 512);
        let took = one.elapsed();
        let (again, others) = (through(f, &moving, &sound, 512), through(f, &moving, &sound, 480));
        let finite = (0..2).all(|ch| moved.channel(ch).iter().all(|x| x.is_finite()));
        println!("{:<40} {:<24} {:>3} moving: {:.3} from the still one, {:.6} from itself, {:.6} by other blocks, finite {finite}, {took:.0?}", f.info.id.chars().take(40).collect::<String>(), f.info.name, moving.len(), apart(&moved, &still, 1.0), apart(&moved, &again, 1.0), apart(&moved, &others, 1.0));
    }
    println!("{:?}", rveg_plugins::troubles_since(start));
}
