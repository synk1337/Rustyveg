//! What the tests of the plug-ins share: the made up libraries, and a sound sent through one of them.
#![allow(dead_code)]

#[cfg(windows)]
pub mod hand;

use std::ffi::OsString;
use std::path::PathBuf;
use std::sync::Once;

use rveg_audio::{AudioBuffer, AudioContext, AudioProcessor};
use rveg_core::{ParamKind, ParamValue, ParamValues, Params, Time};
use rveg_plugins::{Found, Known, Place, Progress};

pub const RATE: u32 = 48_000;

/// The program of the plug-ins, and a folder with the two made up libraries and one that is not one.
pub fn begin() -> PathBuf {
    begin_with(vec![(rveg_plugins::TOY.into(), "1".into())])
}

/// The same, its program told other things.
pub fn begin_with(vars: Vec<(OsString, OsString)>) -> PathBuf {
    let folder = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(env!("CARGO_CRATE_NAME"));
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        rveg_plugins::set_place(Place { program: env!("CARGO_BIN_EXE_rveg-plugin-host").into(), vars });
        let inside = folder.join("some maker/toy.vst3/Contents/x86_64-win");
        std::fs::create_dir_all(&inside).unwrap();
        for file in [folder.join("toy.clap"), inside.join("toy.vst3"), folder.join("broken.clap")] {
            std::fs::write(file, "not a library").unwrap();
        }
        let known = rveg_plugins::search(std::slice::from_ref(&folder), &Known::default(), false, &Progress::default());
        std::fs::write(folder.join("known.txt"), format!("{known:#?}")).unwrap();
        rveg_plugins::publish(&known);
    });
    folder
}

pub fn plugin(id: &str) -> &'static Found {
    rveg_plugins::found(id).unwrap_or_else(|| panic!("{id} is not there"))
}

/// The toy of this name, of both kinds.
pub fn both(name: &str) -> [&'static Found; 2] {
    let all = rveg_plugins::all();
    let of = |prefix: &str| *all.iter().find(|f| f.info.name == name && f.info.id.starts_with(prefix)).unwrap_or_else(|| panic!("no {prefix} {name}"));
    [of("clap:"), of("vst3:")]
}

pub fn processor(f: &Found, channels: usize) -> Box<dyn AudioProcessor> {
    rveg_plugins::effect(f.info.id).unwrap().instantiate(RATE, channels)
}

/// The value of a setting, given as it is in CLAP: those of VST 3 go from 0 to 1.
pub fn set(f: &Found, name: &str, value: f32) -> (String, ParamValue) {
    let spec = f.info.params.iter().find(|p| p.label == name).unwrap_or_else(|| panic!("no {name} in {:?}", f.info.params));
    let v = match &spec.kind {
        ParamKind::Float { min, max, .. } if f.info.id.starts_with("vst3:") => {
            let (from, to) = if name == "Gain" { (-60.0, 24.0) } else { (0.0, 2048.0) };
            ParamValue::from((min + (max - min) * (value - from) / (to - from)).clamp(*min, *max))
        }
        ParamKind::Float { .. } => value.into(),
        ParamKind::Toggle { .. } => (value > 0.5).into(),
        _ => ParamValue::Choice(value as u32),
    };
    (spec.id.to_owned(), v)
}

/// A sound that is never twice the same, on two channels.
pub fn noise(channels: usize, frames: usize) -> AudioBuffer {
    let mut seed = 7u32;
    let mut one = || {
        seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        (seed >> 8) as f32 / 16_777_216.0 - 0.5
    };
    AudioBuffer::from_channels((0..channels).map(|_| (0..frames).map(|_| one()).collect()).collect())
}

/// `sound` through a plug-in, by blocks, each asked for as late as the plug-in is: as the mixer does.
pub fn through(f: &Found, values: &ParamValues, sound: &AudioBuffer, block: usize) -> AudioBuffer {
    let (mut fx, p) = (processor(f, sound.channels()), Params::new(f.info.params, values));
    let mut out = AudioBuffer::new(sound.channels(), sound.frames());
    let ctx = |at: i64| AudioContext::new(RATE, Time::from_samples(at, RATE));
    fx.prepare(&p, &ctx(0));
    let late = fx.latency();
    let mut from = 0;
    while from < sound.frames() + late {
        let mut b = AudioBuffer::new(sound.channels(), block);
        for ch in 0..sound.channels() {
            for (i, x) in b.channel_mut(ch).iter_mut().enumerate() {
                *x = sound.channel(ch).get(from + i).copied().unwrap_or(0.0);
            }
        }
        fx.process(&mut b, &p, &ctx(from as i64 - late as i64));
        for ch in 0..sound.channels() {
            for (i, x) in b.channel(ch).iter().enumerate() {
                if let Some(to) = (from + i).checked_sub(late).filter(|to| *to < sound.frames()) {
                    out.channel_mut(ch)[to] = *x;
                }
            }
        }
        from += block;
    }
    out
}

/// The largest difference between two sounds, `b` times `gain`.
pub fn apart(a: &AudioBuffer, b: &AudioBuffer, gain: f32) -> f32 {
    assert_eq!((a.channels(), a.frames()), (b.channels(), b.frames()));
    (0..a.channels()).flat_map(|ch| a.channel(ch).iter().zip(b.channel(ch))).fold(0.0, |m, (a, b)| m.max((a - b * gain).abs()))
}
