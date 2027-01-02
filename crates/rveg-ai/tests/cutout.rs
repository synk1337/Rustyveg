//! The cutout models, on pictures of one's own.

use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::time::Instant;

use rveg_ai::bare::Look;
use rveg_ai::cutout::{Eye, Memory, PICTURE_SIDE, Told};
use rveg_ai::{Device, Engine};

#[test]
#[ignore = "a measure, on pictures given by CUTOUT_PICTURES (rgb24, 1024 x 1024) and CUTOUT_CLICKS (x,y;x,y from 0 to 1), or CUTOUT_CORNERS for a flat surface"]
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
        let mut guesses = eye.guess(&seen, &Told { clicks: std::clone::Clone::clone(&clicks), frame: None }).inspect_err(|e| println!("{e}"))?;
        // What is seen of a flat surface, rather than what is clicked: its four corners in each picture.
        let corners: Vec<[[f32; 2]; 4]> = std::env::var("CUTOUT_CORNERS").map_or_else(|_| Vec::new(), |all| {
            let all: Vec<f32> = all.split([',', ';']).map(|v| v.parse().unwrap()).collect();
            all.chunks_exact(8).map(|c| std::array::from_fn(|k| [c[2 * k], c[2 * k + 1]])).collect()
        });
        let mut surface = Look::default();
        if let Some(corners) = corners.first() {
            guesses[0].mask = eye.bare(&seen, pictures[0], corners, &mut surface)?;
        }
        println!("guessed in {:.0} ms: {:?}, there {:.2}", ms(t), guesses.iter().map(|g| g.score).collect::<Vec<_>>(), guesses[0].there);
        eye.know(&mut memory, 0, &seen, &guesses[0].mask)?;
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
        let mut seen = eye.look(pictures[1])?;
        let mut mended = 0;
        for i in 1..pictures.len() {
            let t = Instant::now();
            let (mut found, next) = eye.follow(&mut memory, i as i64, 1, &seen, pictures.get(i + 1).copied()).inspect_err(|e| println!("{e}"))?;
            if let Some(corners) = corners.get(i).filter(|_| found.there > 0.0) {
                let changed = eye.mend(&seen, pictures[i], corners, &mut found.mask, &mut surface)?;
                mended += usize::from(changed);
                if changed {
                    eye.amend(&mut memory, &seen, &found.mask)?;
                }
            }
            out.push(found);
            times.push(ms(t));
            next.into_iter().for_each(|next| seen = next);
        }
        println!("pieces found in {mended} pictures");
        let mut sorted: Vec<f64> = times[times.len() / 2..].to_vec();
        sorted.sort_by(f64::total_cmp);
        println!("a picture: {:.1} ms; the first ones {:?}", sorted[sorted.len() / 2], times.iter().take(9).map(|t| t.round()).collect::<Vec<_>>());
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

#[test]
#[ignore = "an object clicked in the first picture (CUTOUT_CHOICE), followed to picture CUTOUT_AT, changed there by CUTOUT_THEN (x,y;x,y or a frame x,y,x,y), then followed both ways: the same variables; all that each click may do goes to CUTOUT_PARTS"]
fn what_is_changed_in_a_picture_is_followed_too() {
    let var = |n: &str| std::env::var(n).unwrap_or_else(|_| panic!("{n} is not set"));
    let pictures = std::fs::read(var("CUTOUT_PICTURES")).unwrap();
    let pictures: Vec<&[u8]> = pictures.chunks_exact(PICTURE_SIDE * PICTURE_SIDE * 3).collect();
    let places = |n: &str| -> Vec<Vec<f32>> { var(n).split(';').filter(|c| !c.is_empty()).map(|c| c.split(',').map(|v| v.parse().unwrap()).collect()).collect() };
    let told = |c: &[f32]| match c {
        [x, y, x2, y2] => Told { frame: Some([[*x, *y], [*x2, *y2]]), ..Told::default() },
        _ => Told { clicks: vec![([c[0], c[1]], true)], frame: None },
    };
    let (choice, at): (usize, usize) = (var("CUTOUT_CHOICE").parse().unwrap(), var("CUTOUT_AT").parse().unwrap());
    let engine = Engine::new(PathBuf::from(env!("CARGO_BIN_EXE_rveg-ai-engine")), PathBuf::from(var("CUTOUT_ENGINE")));
    let (parts, all) = engine.work(&AtomicBool::new(false), |job| {
        let mut eye = Eye::open(job, &PathBuf::from(var("CUTOUT_MODELS")))?;
        let mut seen = eye.look(pictures[0])?;
        let mut mask = eye.guess(&seen, &told(&places("CUTOUT_CLICKS")[0]))?.swap_remove(choice).mask;
        let mut memory = Memory::default();
        eye.know(&mut memory, 0, &seen, &mask)?;
        for (i, p) in pictures.iter().enumerate().take(at + 1).skip(1) {
            seen = eye.look(p)?;
            mask = eye.follow(&mut memory, i as i64, 1, &seen, None)?.0.mask;
        }
        // Each click alone, then one after the other.
        let mut parts = vec![mask.clone()];
        let known = mask.clone();
        for c in places("CUTOUT_THEN") {
            let inside = c.len() == 2 && known[(c[1] * 256.0) as usize * 256 + (c[0] * 256.0) as usize] > 0.0;
            let found = eye.change(&seen, &known, &told(&c), (c.len() == 2).then_some(inside))?;
            println!("{c:?}: {:?}", found.iter().map(|p| (p.choice, p.out)).collect::<Vec<_>>());
            parts.extend((0..4).map(|k| found.get(k).map_or_else(|| known.clone(), |p| p.mask.clone())));
            if let Some(p) = eye.change(&seen, &mask, &told(&c), (c.len() == 2).then_some(inside))?.into_iter().next() {
                mask = p.mask;
            }
        }
        let mut memory = Memory::default();
        eye.know(&mut memory, at as i64, &seen, &mask)?;
        let mut all = vec![Vec::new(); pictures.len()];
        all[at] = mask;
        let ways: [(i64, Vec<usize>); 2] = [(1, (at + 1..pictures.len()).collect()), (-1, (0..at).rev().collect())];
        for (way, order) in ways {
            memory.restart();
            for i in order {
                let seen = eye.look(pictures[i])?;
                all[i] = eye.follow(&mut memory, i as i64, way, &seen, None)?.0.mask;
            }
        }
        Ok((parts, all))
    }).unwrap();
    let bytes = |all: &[Vec<f32>]| -> Vec<u8> { all.iter().flatten().flat_map(|v| v.to_le_bytes()).collect() };
    std::fs::write(var("CUTOUT_OUT"), bytes(&all)).unwrap();
    std::fs::write(var("CUTOUT_PARTS"), bytes(&parts)).unwrap();
}
