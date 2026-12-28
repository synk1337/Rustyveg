//! The models that take a sound apart, run for real. They need the engine and their file: ignored, asked for by hand,
//! with their variables.

use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::time::Instant;

use rveg_ai::apart::{Apart, Kind, RATE, Sample};
use rveg_ai::{Device, Engine};

#[test]
#[ignore = "APART_MODELS: the models; APART_ENGINE: the folder of the engine; APART_SOUND: samples at 44.1 kHz (two sides, 32 bits); APART_KIND: video or song; APART_DEVICE: card or processor; RUSTYVEG_AI_LOSES: a file, taken away by the engine, which then loses the card once: the result is the same"]
fn a_sound_is_taken_apart() {
    let var = |n: &str| std::env::var(n).unwrap_or_else(|_| panic!("{n} is not set"));
    let sound: Vec<Sample> = std::fs::read(var("APART_SOUND")).unwrap().chunks_exact(8).map(|b| [0, 4].map(|k| f32::from_le_bytes(b[k..k + 4].try_into().unwrap()))).collect();
    let kind = if var("APART_KIND") == "song" { Kind::Song } else { Kind::Video };
    let device = if var("APART_DEVICE") == "processor" { Device::Processor } else { Device::Automatic };
    let engine = Engine::new(PathBuf::from(env!("CARGO_BIN_EXE_rveg-ai-engine")), PathBuf::from(var("APART_ENGINE")));
    engine.set_device(device);
    let models = PathBuf::from(var("APART_MODELS"));
    let mut parts: Vec<Vec<Sample>> = vec![Vec::new(); kind.parts().len()];
    let mut apart = Apart::new(kind, sound.len());
    let start = Instant::now();
    let mut first = None;
    engine.work(&AtomicBool::new(false), |job| {
        println!("on {:?}", job.about().card);
        apart.go(job, &models, &mut |from, to| sound[from..to].to_vec(), &mut |ready| {
            first.get_or_insert_with(|| start.elapsed());
            parts.iter_mut().zip(ready).for_each(|(all, more)| all.extend(more));
            Ok(())
        }).inspect_err(|e| println!("{e}"))
    }).unwrap();
    let long = sound.len() as f32 / RATE as f32;
    println!("{long:.1} s of sound in {:.1?}, the first window in {:.1?}", start.elapsed(), first.unwrap());
    let card = engine.about().and_then(|a| a.card);
    assert!(card.is_some() || device == Device::Processor, "the card cannot");
    assert!(parts.iter().all(|p| p.len() == sound.len()));
    if let Ok(to) = std::env::var("APART_OUT") {
        std::fs::write(to, parts.iter().flatten().flatten().flat_map(|v| v.to_le_bytes()).collect::<Vec<u8>>()).unwrap();
    }
}
