//! The engine as the editor uses it, falls included. One test needs its libraries, put beside it by
//! `packaging/ai-engine.ps1`; the others use an engine that has none.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use rveg_ai::{Checked, Device, Engine, Feed, Got, Job, Tensor, Trouble, Want, check};

fn toy(patience: u64) -> Engine {
    Engine::new(PathBuf::from(env!("CARGO_BIN_EXE_rveg-ai-engine")), PathBuf::new()).for_a_test(&[("RUSTYVEG_AI_TOY", "1")], Duration::from_millis(patience))
}

fn numbers() -> Tensor {
    Tensor::f32(&[2, 2], &[1.0, 2.0, 3.0, 4.0])
}

/// Runs the model of that name, once.
fn run(job: &mut Job, name: &str) -> Result<Tensor, Trouble> {
    let model = job.load(Path::new(name))?;
    let got = job.run(&model, &[("x", Feed::Data(&numbers()))], &[("y", Want::Back)])?;
    got.into_iter().next().and_then(Got::data).ok_or(Trouble::Stopped)
}

/// The number of the program that does the work.
fn who(job: &Job) -> String {
    job.about().version.clone()
}

static GO: AtomicBool = AtomicBool::new(false);

#[test]
fn numbers_go_and_come_back_whatever_is_printed_meanwhile() {
    let engine = toy(20_000);
    let first = engine.work(&GO, |j| Ok((run(j, "echo")?, run(j, "chatty")?, who(j)))).unwrap();
    assert_eq!((&first.0, &first.1), (&numbers(), &numbers()));
    let again = engine.work(&GO, |j| Ok(who(j))).unwrap();
    assert_eq!(first.2, again, "the same program, for the next work");
    engine.rest();
    assert_ne!(engine.work(&GO, |j| Ok(who(j))).unwrap(), again, "started again after a rest");
}

#[test]
fn it_can_be_asked_to_give_way_in_the_middle_of_its_work() {
    let engine = toy(20_000);
    std::thread::scope(|s| {
        let work = s.spawn(|| engine.work(&GO, |j| (0..200).try_for_each(|_| run(j, "echo").map(|r| assert_eq!(r, numbers())))));
        for k in 0.. {
            engine.give_way(Duration::from_secs(k % 2));
            if work.is_finished() {
                break;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        work.join().unwrap().unwrap();
    });
}

#[test]
fn a_large_picture_goes_through() {
    let engine = toy(20_000);
    let big = Tensor::f32(&[1, 3, 1024, 1024], &(0..3 << 20).map(|i| i as f32).collect::<Vec<_>>());
    let took = engine.work(&GO, |j| {
        let m = j.load(Path::new("echo"))?;
        let start = Instant::now();
        for _ in 0..20 {
            let back = j.run(&m, &[("x", Feed::Data(&big))], &[("y", Want::Back)])?.pop().and_then(Got::data);
            assert!(back.as_ref() == Some(&big));
        }
        Ok(start.elapsed() / 20)
    }).unwrap();
    println!("12 MB there and back: {took:?}");
}

#[test]
fn a_fall_is_told_and_the_next_work_starts_afresh() {
    let engine = toy(20_000);
    let mut tries = Vec::new();
    let fallen = engine.work(&GO, |j| {
        tries.push((who(j), j.about().card.is_some()));
        run(j, "abort")
    });
    let Err(Trouble::Fallen(why)) = fallen else { panic!("{fallen:?}") };
    assert!(why.contains("the driver of the graphics card failed"), "in its last words: {why}");
    // Twice on the card, once on the processor, each time another program.
    assert_eq!(tries.iter().map(|t| t.1).collect::<Vec<_>>(), [true, true, false]);
    assert!(tries[0].0 != tries[1].0 && tries[1].0 != tries[2].0);
    assert_eq!(engine.work(&GO, |j| run(j, "echo")).unwrap(), numbers());
}

#[test]
fn what_the_card_cannot_do_the_processor_does() {
    for name in ["abort on card", "refuse on card", "lost on card"] {
        let engine = toy(20_000);
        assert_eq!(engine.work(&GO, |j| run(j, name)).unwrap(), numbers(), "{name}");
        assert!(engine.about().unwrap().card.is_none(), "{name}");
        assert!(engine.work(&GO, |j| Ok(j.about().card.is_none())).unwrap(), "{name}: the card is left alone from then on");
        engine.set_device(Device::Automatic);
        assert!(engine.work(&GO, |j| Ok(j.about().card.is_some())).unwrap(), "{name}: until it is asked for again");
    }
    let engine = toy(20_000);
    assert_eq!(engine.work(&GO, |j| run(j, "refuse")), Err(Trouble::Refused("an input is missing".into())));
    assert!(engine.work(&GO, |j| Ok(j.about().card.is_some())).unwrap(), "a wrong request says nothing about the card");
}

#[test]
fn a_stop_is_obeyed_at_once_or_the_program_is_ended() {
    let engine = toy(20_000);
    let stopped = |name: &str| {
        let stop = AtomicBool::new(false);
        let mut start = Instant::now();
        std::thread::scope(|s| {
            let answer = engine.work(&stop, |j| {
                // On a busy computer, the model may take a while to be there: it is stopped at its work.
                j.load(Path::new(name))?;
                start = Instant::now();
                s.spawn(|| {
                    std::thread::sleep(Duration::from_millis(400));
                    stop.store(true, Ordering::Relaxed);
                });
                run(j, name)
            });
            assert_eq!(answer, Err(Trouble::Stopped), "{name}");
        });
        start.elapsed()
    };
    let before = engine.work(&GO, |j| Ok(who(j))).unwrap();
    assert!(stopped("slow") < Duration::from_secs(5));
    assert_eq!(engine.work(&GO, |j| Ok(who(j))).unwrap(), before, "it listened: nothing to start again");
    assert!(stopped("deaf") < Duration::from_secs(15));
    assert_ne!(engine.work(&GO, |j| Ok(who(j))).unwrap(), before, "it did not");
    assert_eq!(engine.work(&AtomicBool::new(true), |_| Ok(())), Err(Trouble::Stopped));
}

#[test]
fn what_is_asked_ahead_is_answered_in_its_turn() {
    let engine = toy(20_000);
    let one = |n: f32| Tensor::f32(&[1], &[n]);
    let who_did = engine.work(&GO, |j| {
        let echo = j.load(Path::new("echo"))?;
        let mut asked = Vec::new();
        for n in 0..5 {
            asked.push(j.ask(&echo, &[("x", Feed::Data(&one(n as f32)))], &[("y", Want::Back)])?);
        }
        // Nobody wants the first ones any more; those passed over are lost.
        let (last, passed) = (asked.pop().unwrap(), asked.pop().unwrap());
        let got = j.answer(last)?.swap_remove(0).data().unwrap();
        assert_eq!(got, one(4.0));
        assert!(matches!(j.answer(passed), Err(Trouble::Refused(_))));
        assert_eq!(run(j, "echo")?, numbers(), "and the next one gets its own");
        Ok(who(j))
    }).unwrap();
    // Stopped with something else asked for already: neither is answered, and the next work is as new.
    let stop = AtomicBool::new(false);
    let stopped = engine.work(&stop, |j| {
        let (slow, echo) = (j.load(Path::new("slow"))?, j.load(Path::new("echo"))?);
        let first = j.ask(&slow, &[("x", Feed::Data(&numbers()))], &[("y", Want::Back)])?;
        let _then = j.ask(&echo, &[("x", Feed::Data(&numbers()))], &[("y", Want::Back)])?;
        stop.store(true, Ordering::Relaxed);
        j.answer(first).map(drop)
    });
    assert_eq!(stopped, Err(Trouble::Stopped));
    assert_eq!(engine.work(&GO, |j| Ok((run(j, "echo")?, who(j)))).unwrap(), (numbers(), who_did), "by the same program");
}

#[test]
fn a_program_that_no_longer_answers_is_not_waited_for() {
    let engine = toy(700);
    engine.set_device(Device::Processor);
    let start = Instant::now();
    assert!(matches!(engine.work(&GO, |j| run(j, "deaf")), Err(Trouble::Fallen(_))));
    assert!(start.elapsed() < Duration::from_secs(20));
}

#[test]
fn two_works_take_turns() {
    let engine = toy(20_000);
    let inside = AtomicBool::new(false);
    std::thread::scope(|s| {
        for _ in 0..4 {
            s.spawn(|| engine.work(&GO, |j| {
                assert!(!inside.swap(true, Ordering::SeqCst), "someone else is at it");
                let r = run(j, "echo");
                inside.store(false, Ordering::SeqCst);
                r
            }).unwrap());
        }
    });
}

#[test]
fn a_program_that_is_not_an_engine_or_has_no_libraries_says_so() {
    let nobody = Engine::new(PathBuf::from("no-such-program.exe"), PathBuf::new());
    assert!(matches!(nobody.work(&GO, |_| Ok(())), Err(Trouble::Fallen(_))));
    let empty = Engine::new(PathBuf::from(env!("CARGO_BIN_EXE_rveg-ai-engine")), std::env::temp_dir().join("rveg-ai-nothing-there"));
    assert!(matches!(empty.work(&GO, |_| Ok(())), Err(Trouble::Refused(w)) if !w.is_empty()));
}

#[test]
fn the_libraries_give_the_answer_known_on_the_card_and_on_the_processor() {
    let engine = Engine::beside(PathBuf::from(env!("CARGO_BIN_EXE_rveg-ai-engine")));
    if !engine.ready() {
        return println!("no libraries here: skipped");
    }
    let folder = std::env::temp_dir().join(format!("rveg-ai-test-{}", std::process::id()));
    std::fs::create_dir_all(&folder).unwrap();
    for device in [Device::Automatic, Device::Processor] {
        engine.set_device(device);
        for _ in 0..2 {
            let Checked { about, took } = check(&engine, &GO).unwrap();
            println!("{about:?}, {took:?}");
            assert!(device == Device::Automatic || about.card.is_none());
        }
    }
    // A model that is not one, and one that is not given what it takes.
    std::fs::write(folder.join("bad.onnx"), b"not a model").unwrap();
    assert!(matches!(engine.work(&GO, |j| j.load(&folder.join("bad.onnx"))), Err(Trouble::Refused(_))));
    std::fs::remove_dir_all(folder).unwrap();
}
