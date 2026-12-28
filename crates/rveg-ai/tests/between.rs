//! The model of the slow motion, run for real. It needs the engine and its model: ignored, asked for by
//! hand, with its variables.

use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::time::Instant;

use rveg_ai::between::find;
use rveg_ai::{Device, Engine};

/// Tiles whose colors have no order, moved.
fn picture(w: usize, h: usize, by: [usize; 2]) -> Vec<u8> {
    let at = |x: usize, y: usize, c: usize| {
        let (x, y) = (x + 400 - by[0], y + 400 - by[1]);
        let tile = |side: usize| (((x / side * 73_856_093) ^ (y / side * 19_349_663) ^ (c * 83_492_791)) * 2_654_435_761) >> 20 & 127;
        (tile(24) + tile(7)) as u8
    };
    (0..h).flat_map(|y| (0..w).flat_map(move |x| (0..3).map(move |c| at(x, y, c)))).collect()
}

#[test]
#[ignore = "BETWEEN_MODELS: the model; BETWEEN_ENGINE: the folder of the engine; BETWEEN_SIZE: 1920x1080"]
fn the_ways_follow_what_moves() {
    let var = |n: &str| std::env::var(n).unwrap_or_else(|_| panic!("{n} is not set"));
    let (w, h) = var("BETWEEN_SIZE").split_once('x').map(|(w, h)| (w.parse().unwrap(), h.parse().unwrap())).unwrap();
    let (a, b) = (picture(w, h, [0, 0]), picture(w, h, [12, 6]));
    for device in [Device::Automatic, Device::Processor] {
        let engine = Engine::new(PathBuf::from(env!("CARGO_BIN_EXE_rveg-ai-engine")), PathBuf::from(var("BETWEEN_ENGINE")));
        engine.set_device(device);
        let models = PathBuf::from(var("BETWEEN_MODELS"));
        for t in [0.5, 0.25, 0.75] {
            let start = Instant::now();
            let found = engine.work(&AtomicBool::new(false), |job| {
                find(job, &models, (w, h), [&a, &b], t).inspect_err(|e| println!("{e}"))
            }).unwrap();
            let took = start.elapsed();
            // Away from the edges, where what comes in is not in both.
            let (gw, gh) = (found.width, found.height);
            let middle: Vec<&[f32]> = found.places.chunks_exact(5).enumerate().filter(|(i, _)| (20..gw - 20).contains(&(i % gw)) && (20..gh - 20).contains(&(i / gw))).map(|(_, p)| p).collect();
            let mean = |k: usize| middle.iter().map(|p| p[k]).sum::<f32>() / middle.len() as f32;
            let card = engine.about().and_then(|a| a.card);
            println!("{w} × {h} at {t}: {took:.1?} on {card:?}, {:?}", [0, 1, 2, 3, 4].map(mean));
            assert!(card.is_some() || device == Device::Processor, "the card cannot");
            for (k, want) in [-6.0 * t, -3.0 * t, 6.0 * (1.0 - t), 3.0 * (1.0 - t)].into_iter().enumerate() {
                assert!((mean(k) - want).abs() < 0.3, "{} for {want}", mean(k));
            }
        }
    }
}
