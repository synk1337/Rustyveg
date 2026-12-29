//! The windows of the plug-ins, as the editor uses them: those of the made up ones, far from the screens, which
//! are sent what a mouse would.
#![cfg(windows)]

mod common;

use std::collections::HashMap;
use std::sync::{Mutex, mpsc};
use std::time::{Duration, Instant};

use common::{RATE, apart, begin, both, hand, noise, processor, set, through};
use hand::{DOWN, Hand, MENU, MENU_ENDS, MIDDLE_UP, MOVE, RIGHT_UP, UP, WIDER};
use rveg_audio::{AudioBuffer, AudioContext};
use rveg_core::{Chunk, ParamValues, Params, Time};
use rveg_plugins::seats::{self, News};
use rveg_plugins::{Found, Known, Moved, Place, Progress};

/// The news of all the windows come together: each test takes its own.
fn news_of(seat: u32) -> Vec<News> {
    static ALL: Mutex<Option<HashMap<u32, Vec<News>>>> = Mutex::new(None);
    let mut all = ALL.lock().unwrap();
    let all = all.get_or_insert_default();
    for (n, one) in seats::news() {
        all.entry(n).or_default().push(one);
    }
    all.remove(&seat).unwrap_or_default()
}

/// Waits for one of its news, and gives it with those before.
fn until(seat: u32, mut last: impl FnMut(&News) -> bool) -> Vec<News> {
    let (end, mut all) = (Instant::now() + Duration::from_secs(30), Vec::new());
    loop {
        let some = news_of(seat);
        let done = some.iter().any(&mut last);
        all.extend(some);
        if done {
            return all;
        }
        assert!(Instant::now() < end, "still waiting after {all:?}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn is_kept(n: &News) -> bool {
    matches!(n, News::Kept { .. })
}

/// Opens the window of a plug-in, and gives the hand that plays with it.
fn open(f: &Found, owner: u64, values: &ParamValues, state: Option<&Chunk>, name: &str) -> (u32, Hand) {
    // Those of another run of the tests are not ours.
    let title = format!("{name} {} {}", f.info.id, std::process::id());
    let seat = seats::open(owner, 0, f.info.id, &Params::new(f.info.params, values).with(state), Time::ZERO, &title, 0).unwrap();
    let end = Instant::now() + Duration::from_secs(30);
    loop {
        if let Some(hand) = Hand::on(&title) {
            return (seat, hand);
        }
        let news = news_of(seat);
        assert!(Instant::now() < end && news.is_empty(), "{news:?}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn close(seat: u32) -> Vec<News> {
    seats::close(seat);
    let news = until(seat, |n| matches!(n, News::Closed(_)));
    assert_eq!(news.last(), Some(&News::Closed(None)), "{news:?}");
    news
}

/// The number that a setting is worth, in decibels for the gain.
fn worth(f: &Found, name: &str, moved: Moved) -> f32 {
    let Moved::Number(v) = moved else { panic!("{moved:?}") };
    assert_eq!(name, "Gain");
    if f.info.id.starts_with("vst3:") { -60.0 + 84.0 * v } else { v }
}

#[test]
fn what_is_done_in_a_window_is_told() {
    begin();
    for f in both("Toy Gain") {
        let gain = f.info.params[0].id;
        assert!(seats::has_window(f.info.id));
        let (seat, hand) = open(f, 1, &ParamValues::default(), None, "told");
        let [w, _] = hand.size();
        hand.does(DOWN, 1, [0, 5]);
        hand.does(MOVE, 1, [w / 2, 5]);
        hand.does(MOVE, 1, [w * 3 / 4, 5]);
        hand.does(UP, 0, [w * 3 / 4, 5]);
        let news = until(seat, is_kept);
        assert_eq!(news[0], News::Begin(gain));
        let News::Value(id, last) = news[news.len() - 3] else { panic!("{news:?}") };
        assert!(id == gain && (worth(f, "Gain", last) - 3.0).abs() < 0.5, "{news:?}");
        assert_eq!(news[news.len() - 2], News::End(gain));
        assert!(matches!(news.last(), Some(News::Kept { state: Some(_), values, acted: false }) if values.is_empty()), "{news:?}");
        // Nothing more happens, and a key is for the editor.
        hand.key(b' ');
        assert_eq!(until(seat, |n| matches!(n, News::Key(_))), [News::Key(rveg_plugins::Key::Space)]);
        assert_eq!(close(seat), [News::Closed(None)]);
        assert!(!hand.is_there());
    }
}

#[test]
fn what_is_not_a_setting_is_kept_and_played_elsewhere() {
    begin();
    for f in both("Toy Gain") {
        let values = ParamValues::from([set(f, "Gain", -12.0)]);
        let (seat, hand) = open(f, 2, &values, None, "kept");
        hand.does(RIGHT_UP, 0, [5, 5]);
        let news = until(seat, is_kept);
        let [News::Kept { state: Some(state), values: moved, acted: true }] = &news[..] else { panic!("{news:?}") };
        assert!(moved.is_empty());
        close(seat);
        // Half as loud, at -12 dB, in a render that never saw the window.
        let sound = noise(2, 4000);
        let render = |state: Option<&Chunk>, values: &ParamValues| {
            let mut fx = processor(f, 2);
            let p = Params::new(f.info.params, values).with(state);
            let ctx = AudioContext { sample_rate: RATE, time: Time::ZERO };
            fx.prepare(&p, &ctx);
            let mut b = sound.clone();
            fx.process(&mut b, &p, &ctx);
            b
        };
        let quarter = 10f32.powf(-12.0 / 20.0);
        assert!(apart(&render(None, &values), &sound, quarter) < 1e-4);
        assert!(apart(&render(Some(state), &values), &sound, quarter / 2.0) < 1e-4);
        // Its settings are those of the project, not those that it had when it was kept.
        assert!(apart(&render(Some(state), &ParamValues::default()), &sound, 0.5) < 1e-4);
        // Damaged, it does as if there was none.
        assert!(apart(&render(Some(&Chunk::new(vec![1, 2, 3])), &values), &sound, quarter) < 1e-4);
        assert!(apart(&through(f, &values, &sound, 512), &sound, quarter) < 1e-4);
    }
}

#[test]
fn many_settings_change_at_once() {
    begin();
    for f in both("Toy Gain") {
        let (seat, hand) = open(f, 3, &ParamValues::default(), None, "preset");
        hand.does(MIDDLE_UP, 0, [5, 5]);
        let mut all = HashMap::new();
        for n in until(seat, is_kept) {
            match n {
                News::Value(id, v) => drop(all.insert(id, v)),
                News::Kept { values, state, .. } => {
                    assert!(state.is_some());
                    all.extend(values);
                }
                _ => {}
            }
        }
        assert_eq!((all.len(), all[f.info.params[2].id]), (2, Moved::Choice(1)), "{all:?}");
        assert!((worth(f, "Gain", all[f.info.params[0].id]) + 6.0).abs() < 1e-3);
        close(seat);
    }
}

#[test]
fn a_window_follows_the_project() {
    begin();
    for f in both("Toy Gain") {
        let values = ParamValues::from([set(f, "Gain", -12.0)]);
        let (seat, hand) = open(f, 4, &values, None, "follows");
        // What it kept says what it has: its first number is the gain.
        let has = |news: &[News]| match news.last() {
            Some(News::Kept { state: Some(state), .. }) => {
                let bytes = state.bytes();
                let at = if f.info.id.starts_with("vst3:") { 8 } else { 0 };
                f64::from_le_bytes(bytes[at..at + 8].try_into().unwrap())
            }
            _ => panic!("{news:?}"),
        };
        hand.does(RIGHT_UP, 0, [5, 5]);
        let news = until(seat, is_kept);
        assert!((has(&news) + 12.0).abs() < 1e-3);
        let Some(News::Kept { state, .. }) = news.last().cloned() else { panic!() };
        let follow = |values: &ParamValues, state: Option<&Chunk>| seats::follow(seat, &Params::new(f.info.params, values).with(state), Time::ZERO);
        // The slider of the editor moves.
        let louder = ParamValues::from([set(f, "Gain", 6.0)]);
        follow(&louder, state.as_ref());
        std::thread::sleep(Duration::from_millis(150));
        hand.does(RIGHT_UP, 0, [5, 5]);
        assert!((has(&until(seat, is_kept)) - 6.0).abs() < 1e-3);
        // All is undone: what it kept as well as its setting.
        follow(&ParamValues::default(), None);
        std::thread::sleep(Duration::from_millis(150));
        hand.does(RIGHT_UP, 0, [5, 5]);
        let news = until(seat, is_kept);
        let Some(News::Kept { state: Some(last), .. }) = news.last() else { panic!("{news:?}") };
        assert_eq!((has(&news), last.bytes()[last.bytes().len() - 8..].to_vec()), (0.0, 1f64.to_le_bytes().to_vec()));
        close(seat);
    }
}

/// A sound that someone listens to, one thread for each, as in the editor.
struct Player {
    to: mpsc::Sender<(ParamValues, Option<Chunk>)>,
    loud: mpsc::Receiver<f32>,
}

impl Player {
    /// Plays a constant sound through a plug-in at this place, and tells how loud it comes out.
    fn new(f: &'static Found, owner: u64) -> Player {
        let (to, from) = mpsc::channel::<(ParamValues, Option<Chunk>)>();
        let (tell, loud) = mpsc::channel();
        std::thread::spawn(move || {
            rveg_audio::fx::listen();
            let (mut fx, mut now, mut at) = (processor(f, 2), (ParamValues::default(), None), 0);
            loop {
                match from.try_recv() {
                    Ok(next) => now = next,
                    Err(mpsc::TryRecvError::Empty) => {}
                    Err(mpsc::TryRecvError::Disconnected) => return,
                }
                let p = Params::new(f.info.params, &now.0).with(now.1.as_ref());
                let ctx = AudioContext { sample_rate: RATE, time: Time::from_samples(at, RATE) };
                fx.placed(owner, 0);
                fx.prepare(&p, &ctx);
                let mut b = AudioBuffer::from_channels(vec![vec![0.1; 480]; 2]);
                fx.process(&mut b, &p, &ctx);
                let _ = tell.send(b.channel(0)[479] / 0.1);
                at += 480;
                std::thread::sleep(Duration::from_millis(5));
            }
        });
        Player { to, loud }
    }

    fn wait_for(&self, level: f32) {
        let _ = self.loud.try_iter().count();
        let (end, mut last) = (Instant::now() + Duration::from_secs(20), 0.0);
        while Instant::now() < end {
            last = self.loud.recv_timeout(Duration::from_secs(20)).unwrap();
            if (last - level).abs() < 1e-3 {
                return;
            }
        }
        panic!("{last} rather than {level}");
    }

    /// It stays that loud for a while.
    fn stays(&self, level: f32) {
        let end = Instant::now() + Duration::from_millis(700);
        while Instant::now() < end {
            let now = self.loud.recv_timeout(Duration::from_secs(20)).unwrap();
            assert!((now - level).abs() < 1e-3, "{now} rather than {level}");
        }
    }
}

#[test]
fn what_is_seen_is_what_is_heard() {
    begin();
    // The window first, then the sound; and the other way round.
    std::thread::scope(|s| for (k, f) in both("Toy Gain").into_iter().enumerate() {
        for first in [true, false] {
            std::thread::Builder::new().name(format!("{} {first}", f.info.id)).spawn_scoped(s, move || seen_and_heard(f, 100 + 10 * k as u64 + u64::from(first), first)).unwrap();
        }
    });
}

fn seen_and_heard(f: &'static Found, owner: u64, first: bool) {
    let half = ParamValues::from([set(f, "Gain", -6.0206)]);
    let opened = first.then(|| open(f, owner, &half, None, "heard first"));
    let player = Player::new(f, owner);
    player.to.send((half.clone(), None)).unwrap();
    player.wait_for(0.5);
    let (seat, hand) = opened.unwrap_or_else(|| open(f, owner, &half, None, "heard after"));
    player.wait_for(0.5);
    // Heard at once, before the project knows.
    let [w, _] = hand.size();
    let place = |x: i32| 10f32.powf((-60.0 + 84.0 * x as f32 / w as f32) / 20.0);
    hand.does(DOWN, 1, [w * 5 / 8, 5]);
    player.wait_for(place(w * 5 / 8));
    // The project is late: it must not take the knob back from the hand.
    // Should the two cross each other, it is put right a moment later.
    player.to.send((ParamValues::from([set(f, "Gain", -30.0)]), None)).unwrap();
    std::thread::sleep(Duration::from_millis(200));
    player.wait_for(place(w * 5 / 8));
    player.stays(place(w * 5 / 8));
    hand.does(UP, 0, [w * 5 / 8, 5]);
    let news = until(seat, is_kept);
    let gain = news.iter().rev().find_map(|n| if let News::Value(_, v) = n { Some(worth(f, "Gain", *v)) } else { None }).unwrap();
    let Some(News::Kept { state, .. }) = news.last().cloned() else { panic!() };
    player.to.send((ParamValues::from([set(f, "Gain", gain)]), state.clone())).unwrap();
    player.wait_for(place(w * 5 / 8));
    player.stays(place(w * 5 / 8));
    // Something that is not a setting, heard too.
    hand.does(RIGHT_UP, 0, [5, 5]);
    player.wait_for(place(w * 5 / 8) / 2.0);
    // Another window that is touched may make this one say, meanwhile, what it had.
    let Some(News::Kept { state: Some(more), .. }) = until(seat, |n| matches!(n, News::Kept { acted: true, .. })).pop() else { panic!() };
    player.to.send((ParamValues::from([set(f, "Gain", gain)]), Some(more.clone()))).unwrap();
    player.stays(place(w * 5 / 8) / 2.0);
    // Undone by the project: the editor gives it to the window, and the sound follows.
    let p = Params::new(f.info.params, &half);
    seats::follow(seat, &p, Time::ZERO);
    player.to.send((half.clone(), None)).unwrap();
    player.wait_for(0.5);
    // Closed, the sound goes on, with what the project says.
    close(seat);
    player.stays(0.5);
    player.to.send((half.clone(), Some(more))).unwrap();
    player.wait_for(0.25);
}

#[test]
fn a_menu_does_not_stop_the_rest() {
    begin();
    for f in both("Toy Gain") {
        let (seat, hand) = open(f, 5, &ParamValues::default(), None, "menu");
        hand.does(MENU, 0, [0, 0]);
        std::thread::sleep(Duration::from_millis(100));
        // Its program answers, and plays.
        let sound = noise(2, 2000);
        assert!(apart(&through(f, &ParamValues::default(), &sound, 512), &sound, 1.0) < 1e-4);
        // Closed meanwhile, it waits for the menu to be over: taking its plug-in away would make it fall.
        seats::close(seat);
        std::thread::sleep(Duration::from_millis(300));
        assert!(news_of(seat).is_empty() && hand.is_there());
        hand.does(MENU_ENDS, 0, [0, 0]);
        assert_eq!(until(seat, |n| matches!(n, News::Closed(_))).last(), Some(&News::Closed(None)));
    }
}

#[test]
fn a_window_takes_the_size_that_its_plug_in_asks_for() {
    begin();
    for f in both("Toy Gain") {
        let (seat, hand) = open(f, 6, &ParamValues::default(), None, "size");
        let [w, h] = hand.size();
        assert_eq!((hand.frame(), w >= 320), ([w, h], true));
        hand.does(WIDER, 0, [0, 0]);
        let end = Instant::now() + Duration::from_secs(20);
        while hand.frame() != [w + 40, h + 20] || hand.size() != [w + 40, h + 20] {
            assert!(Instant::now() < end, "{:?} in {:?}", hand.size(), hand.frame());
            std::thread::sleep(Duration::from_millis(5));
        }
        close(seat);
    }
}

#[test]
fn one_without_a_window_says_so() {
    begin();
    for f in both("Toy Side") {
        let seat = seats::open(7, 0, f.info.id, &Params::new(f.info.params, &ParamValues::default()), Time::ZERO, "none", 0).unwrap();
        let news = until(seat, |n| matches!(n, News::Closed(_)));
        assert!(matches!(&news[..], [News::Closed(Some(why))] if why.contains("no window")), "{}: {news:?}", f.info.id);
        assert!(!seats::has_window(f.info.id));
    }
}

/// `RUSTYVEG_PLUGINS`: a folder of real plug-ins. Opens the window of each, far from the screens, pulls what is
/// in the middle, and writes what it looked like in `RUSTYVEG_PICTURES`.
#[test]
#[ignore = "needs real plug-ins"]
fn real_windows() {
    rveg_plugins::set_place(Place { program: env!("CARGO_BIN_EXE_rveg-plugin-host").into(), vars: vec![(rveg_plugins::UNSEEN.into(), "1".into())] });
    let folder = |name: &str| std::path::PathBuf::from(std::env::var_os(name).expect(name));
    let pictures = folder("RUSTYVEG_PICTURES");
    rveg_plugins::publish(&rveg_plugins::search(&[folder("RUSTYVEG_PLUGINS")], &Known::default(), false, &Progress::default()));
    let start = Instant::now();
    for f in rveg_plugins::all() {
        let title = format!("real {} {}", f.info.id, std::process::id());
        let (before, values) = (Instant::now(), ParamValues::default());
        let seat = seats::open(9, 0, f.info.id, &Params::new(f.info.params, &values), Time::ZERO, &title, 0).unwrap();
        let mut news = Vec::new();
        while !seats::is_ready(seat) && !news.iter().any(|n| matches!(n, News::Closed(_))) && before.elapsed() < Duration::from_secs(20) {
            std::thread::sleep(Duration::from_millis(5));
            news.extend(news_of(seat));
        }
        let took = before.elapsed();
        let Some(hand) = hand::frame_of(&title) else {
            println!("{} {}: {news:?}", f.info.id, f.info.name);
            continue;
        };
        std::thread::sleep(Duration::from_millis(700));
        let [w, h] = hand.size();
        // Pulls whatever is there, up.
        for (k, x) in [w / 4, w / 2, w * 3 / 4].into_iter().enumerate() {
            let y = h * (k as i32 + 1) / 4;
            hand.does(MOVE, 0, [x, y]);
            hand.does(DOWN, 1, [x, y]);
            for d in 1..=8 {
                hand.does(MOVE, 1, [x, y - 4 * d]);
                std::thread::sleep(Duration::from_millis(10));
            }
            hand.does(UP, 0, [x, y - 32]);
            std::thread::sleep(Duration::from_millis(60));
        }
        std::thread::sleep(Duration::from_millis(450));
        news.extend(news_of(seat));
        hand.picture(&pictures.join(format!("{}.bmp", f.info.id.replace([':', '.', '/'], "_"))));
        let kept: Vec<usize> = news.iter().filter_map(|n| if let News::Kept { state: Some(s), .. } = n { Some(s.bytes().len()) } else { None }).collect();
        let short: Vec<String> = news.iter().filter(|n| !is_kept(n)).map(|n| format!("{n:?}")).collect();
        println!("{} {}: {w} × {h} in a frame of {:?} after {took:.0?}, kept {kept:?}, {short:?}", f.info.id, f.info.name, hand.frame());
        let closing = Instant::now();
        close(seat);
        println!("    closed in {:.0?}", closing.elapsed());
    }
    println!("{:?}", rveg_plugins::given_up_since(start));
}
