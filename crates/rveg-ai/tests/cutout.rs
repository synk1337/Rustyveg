//! The cutout models, on pictures of one's own.

use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::time::Instant;

use rveg_ai::cutout::{Eye, Memory, PICTURE_SIDE, Told};
use rveg_ai::{Device, Engine};

#[test]
#[ignore = "a measure, on pictures given by CUTOUT_PICTURES (rgb24, 1024 x 1024) and CUTOUT_CLICKS (x,y;x,y from 0 to 1)"]
fn measure() {
    let var = |n: &str| std::env::var(n).unwrap_or_else(|_| panic!("{n} is not set"));
    let pictures = std::fs::read(var("CUTOUT_PICTURES")).unwrap();
    let pictures: Vec<&[u8]> = pictures.chunks_exact(PICTURE_SIDE * PICTURE_SIDE * 3).collect();
    let clicks = var("CUTOUT_CLICKS").split(';').map(|c| c.split_once(',').unwrap()).map(|(x, y)| ([x.parse().unwrap(), y.parse().unwrap()], true)).collect();
    let engine = Engine::new(PathBuf::from(env!("CARGO_BIN_EXE_rveg-ai-engine")), PathBuf::from(var("CUTOUT_ENGINE")));
    if std::env::var_os("CUTOUT_CPU").is_some() {
        engine.set_device(Device::Processor);
    }
    let start = Instant::now();
    let ms = |t: Instant| t.elapsed().as_secs_f64() * 1000.0;
    let all = engine.work(&AtomicBool::new(false), |job| {
        println!("{:?} after {:.0} ms", job.about(), ms(start));
        let mut eye = Eye::open(job, &PathBuf::from(var("CUTOUT_MODELS"))).inspect_err(|e| println!("{e}"))?;
        println!("read after {:.0} ms", ms(start));
        let (mut memory, mut out, mut times) = (Memory::default(), Vec::new(), Vec::new());
        let seen = eye.look(pictures[0]).inspect_err(|e| println!("{e}"))?;
        println!("first look after {:.0} ms", ms(start));
        let t = Instant::now();
        let guesses = eye.guess(&seen, &Told { clicks: std::clone::Clone::clone(&clicks), frame: None }).inspect_err(|e| println!("{e}"))?;
        println!("guessed in {:.0} ms: {:?}, there {:.2}", ms(t), guesses.iter().map(|g| g.score).collect::<Vec<_>>(), guesses[0].there);
        eye.remember(&mut memory, 0, &seen, &guesses[0])?;
        out.push(guesses[0].clone());
        if std::env::var_os("CUTOUT_PARTS").is_some() {
            let told = Told { clicks: std::clone::Clone::clone(&clicks), frame: None };
            for looks in [1, 1, 3] {
                let t = Instant::now();
                for _ in 0..10 {
                    let mut seen = None;
                    (0..looks).try_for_each(|_| eye.look(pictures[1]).map(|s| seen = Some(s)))?;
                    eye.guess(&seen.unwrap(), &told)?;
                }
                println!("{looks} looks and a guess: {:.1} ms", ms(t) / 10.0);
            }
            let t = Instant::now();
            (0..10).try_for_each(|_| eye.guess(&seen, &told).map(|_| ()))?;
            println!("a guess: {:.1} ms", ms(t) / 10.0);
        }
        for (i, p) in pictures.iter().enumerate().skip(1) {
            let t = Instant::now();
            let seen = eye.look(p)?;
            let looked = ms(t);
            out.push(eye.follow(&mut memory, i as i64, 1, &seen).inspect_err(|e| println!("{e}"))?);
            times.push((looked, ms(t)));
        }
        let mut sorted: Vec<f64> = times.iter().skip(times.len() / 2).map(|t| t.1).collect();
        sorted.sort_by(f64::total_cmp);
        println!("a picture: {:.1} ms (asked to look in {:.1}); the first ones {:?}", sorted[sorted.len() / 2], times.last().unwrap().0, times.iter().take(9).map(|t| t.1.round()).collect::<Vec<_>>());
        Ok(out)
    }).unwrap();
    println!("there: {}", all.iter().map(|f| format!("{:.0}/{:.2}", f.there, f.score)).collect::<Vec<_>>().join(" "));
    println!("{} pictures in {:.0} ms", all.len(), ms(start));
    let bytes: Vec<u8> = all.iter().flat_map(|f| f.mask.iter().flat_map(|v| v.to_le_bytes())).collect();
    std::fs::write(var("CUTOUT_OUT"), bytes).unwrap();
}

#[test]
#[ignore = "what each click may mean in the first picture: the same variables; all the masks go to CUTOUT_OUT"]
fn what_may_be_meant() {
    let var = |n: &str| std::env::var(n).unwrap_or_else(|_| panic!("{n} is not set"));
    let pictures = std::fs::read(var("CUTOUT_PICTURES")).unwrap();
    let engine = Engine::new(PathBuf::from(env!("CARGO_BIN_EXE_rveg-ai-engine")), PathBuf::from(var("CUTOUT_ENGINE")));
    let clicks: Vec<[f32; 2]> = var("CUTOUT_CLICKS").split(';').map(|c| c.split_once(',').unwrap()).map(|(x, y)| [x.parse().unwrap(), y.parse().unwrap()]).collect();
    let all = engine.work(&AtomicBool::new(false), |job| {
        let mut eye = Eye::open(job, &PathBuf::from(var("CUTOUT_MODELS")))?;
        let seen = eye.look(&pictures[..PICTURE_SIDE * PICTURE_SIDE * 3])?;
        clicks.iter().map(|at| eye.guess(&seen, &Told { clicks: vec![(*at, true)], frame: None })).collect::<Result<Vec<_>, _>>()
    }).unwrap();
    for (at, guesses) in clicks.iter().zip(&all) {
        let size = |m: &[f32]| 100.0 * m.iter().filter(|v| **v > 0.0).count() as f32 / m.len() as f32;
        println!("{at:?}: {}", guesses.iter().map(|g| format!("{:.2} ({:.1} %)", g.score, size(&g.mask))).collect::<Vec<_>>().join(", "));
    }
    let bytes: Vec<u8> = all.iter().flatten().flat_map(|f| f.mask.iter().flat_map(|v| v.to_le_bytes())).collect();
    std::fs::write(var("CUTOUT_OUT"), bytes).unwrap();
}
