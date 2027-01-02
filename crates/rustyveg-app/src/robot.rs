//! The bench of the interface: a robot that clicks, drags, types and drops files at random in the
//! real editor, for hours if asked, to find the crashes and the freezes before people do.
//!
//! `RUSTYVEG_ROBOT=SEED,MINUTES` starts it. It lives in a folder of its own (`RUSTYVEG_ROBOT_FOLDER`,
//! else one in the temporary folder), where the editor also finds its settings, its caches and its
//! exports: nothing of the user's is read or written. Its window stays off the screen, silent
//! ([`crate::outside`]), and the real mouse and keyboard do not reach it.
//!
//! `robot.log`, in that folder, holds its gestures, each written before it is made: after a crash
//! (exit code 101, with the report `robot.crash.txt`) or a freeze (102), the last lines say what led
//! to it. A frame that took long is noted too.

use std::collections::VecDeque;
use std::fs::File;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use eframe::egui::{self, Event, Key, Modifiers, PointerButton, Pos2, Rect, Vec2, pos2, vec2};
use rveg_engine::exchange::Program;
use rveg_engine::{Project, document};

static FOLDER: OnceLock<PathBuf> = OnceLock::new();
/// Frames begun: a thread of its own watches that they go on.
static FRAMES: AtomicU64 = AtomicU64::new(0);
/// For what the file dialogs answer.
static ANSWERS: Mutex<Dice> = Mutex::new(Dice(1));
static LOG: Mutex<Option<File>> = Mutex::new(None);
/// What can be held without being a widget of its own: the flags of the markers.
static SPOTS: Mutex<Vec<Rect>> = Mutex::new(Vec::new());

/// A frame longer than this is noted.
const LONG: Duration = Duration::from_millis(700);

/// Where a CapCut would keep its projects.
const CAPCUT: &str = "CapCut/User Data/Projects/com.lveditor.draft";

/// A window that no longer answers.
const FROZEN: Duration = Duration::from_secs(120);

pub fn is_on() -> bool {
    FOLDER.get().is_some()
}

struct Dice(u64);

impl Dice {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    fn below(&mut self, n: usize) -> usize {
        (self.next() % n.max(1) as u64) as usize
    }

    fn once_in(&mut self, n: usize) -> bool {
        self.below(n) == 0
    }

    fn between(&mut self, a: f32, b: f32) -> f32 {
        a + (b - a) * (self.next() >> 40) as f32 / (1 << 24) as f32
    }

    fn pick<'a, T>(&mut self, all: &'a [T]) -> &'a T {
        &all[self.below(all.len())]
    }
}

pub fn note(line: &str) {
    if let Some(log) = LOG.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
        let _ = writeln!(log, "{line}");
    }
}

// ---- What the system's dialogs answer -----------------------------------------------------------

/// A file of the robot's folder, of any kind (people do choose the wrong one); `None`: cancelled.
pub fn some_file() -> Option<PathBuf> {
    let mut dice = ANSWERS.lock().unwrap_or_else(|e| e.into_inner());
    let files: Vec<PathBuf> = std::fs::read_dir(FOLDER.get()?.join("files")).ok()?.flatten().map(|f| f.path()).filter(|f| f.is_file()).collect();
    let file = (!files.is_empty() && !dice.once_in(5)).then(|| dice.pick(&files).clone());
    note(&format!("  the dialog answers {file:?}"));
    file
}

pub fn folder() -> Option<PathBuf> {
    Some(FOLDER.get()?.join("files"))
}

pub fn new_file(extension: &str) -> Option<PathBuf> {
    let mut dice = ANSWERS.lock().unwrap_or_else(|e| e.into_inner());
    let file = (!dice.once_in(5)).then(|| dice.below(4)).and_then(|n| Some(FOLDER.get()?.join("files").join(format!("written {n}.{extension}"))));
    note(&format!("  the dialog answers {file:?}"));
    file
}

// ---- Start --------------------------------------------------------------------------------------

/// Says where they are, for a robot to aim at them too.
pub fn spots(all: impl Iterator<Item = Rect>) {
    if FOLDER.get().is_some() {
        *SPOTS.lock().unwrap_or_else(|e| e.into_inner()) = all.collect();
    }
}

/// Reads `RUSTYVEG_ROBOT` and moves the editor into the robot's folder. First thing in `main`: no
/// other thread runs yet.
pub fn prepare() {
    let Ok(asked) = std::env::var("RUSTYVEG_ROBOT") else { return };
    let seed = asked.split(',').next().and_then(|s| s.trim().parse().ok()).unwrap_or(1u64);
    // FFmpeg is looked for with the user's own folders.
    let tools = rveg_media::tools();
    let folder = std::env::var_os("RUSTYVEG_ROBOT_FOLDER").map_or_else(|| std::env::temp_dir().join(format!("rustyveg-robot-ui-{seed}")), PathBuf::from);
    let (home, files) = (folder.join("home"), folder.join("files"));
    if std::fs::create_dir_all(home.join("Videos")).and_then(|()| std::fs::create_dir_all(&files)).is_err() {
        eprintln!("robot: can't write in {}", folder.display());
        std::process::exit(2);
    }
    for (name, value) in [("APPDATA", home.as_path()), ("LOCALAPPDATA", &home), ("USERPROFILE", &home), ("HOME", &home), ("RUSTYVEG_CAPTURE", &folder.join("robot.png"))] {
        // SAFETY: a single thread runs, the one of `main`.
        unsafe { std::env::set_var(name, value) };
    }
    if let Some(tools) = tools {
        make_files(&tools.ffmpeg, &files);
    }
    // Its audio plug-ins are made up: some crash, and someone else is at work in their windows.
    let plugins = folder.join("plug-ins");
    let inside = plugins.join("toy.vst3/Contents/x86_64-win");
    let _ = std::fs::create_dir_all(&inside);
    for file in [plugins.join("toy.clap"), inside.join("toy.vst3"), plugins.join("broken.clap")] {
        let _ = std::fs::write(file, "made up");
    }
    for (name, value) in [(crate::plugins_ui::GIVEN, plugins.as_os_str()), (rveg_plugins::TOY, rveg_plugins::RESTLESS.as_ref())] {
        // SAFETY: the same.
        unsafe { std::env::set_var(name, value) };
    }
    // Two computers in three have a CapCut.
    if seed % 3 != 0 {
        let _ = std::fs::create_dir_all(home.join(CAPCUT));
    }
    *LOG.lock().unwrap_or_else(|e| e.into_inner()) = File::create(folder.join("robot.log")).ok();
    damage(&home.join("Rustyveg"), &mut Dice(seed ^ 0xbad));
    ANSWERS.lock().unwrap_or_else(|e| e.into_inner()).0 = seed ^ 0x5eed;
    let _ = FOLDER.set(folder);
    note(&format!("robot {asked}, Rustyveg {}", env!("CARGO_PKG_VERSION")));
    std::thread::spawn(watch);
}

/// Damages a third of what a former session left there: settings, autosaves, proxies, thumbnails.
/// The editor must open all the same.
fn damage(folder: &Path, dice: &mut Dice) {
    for file in std::fs::read_dir(folder).into_iter().flatten().flatten().map(|f| f.path()) {
        if file.is_dir() {
            damage(&file, dice);
            continue;
        }
        let Some(mut bytes) = dice.once_in(3).then(|| std::fs::read(&file).ok()).flatten().filter(|b| !b.is_empty()) else { continue };
        let what = match dice.below(4) {
            0 => {
                bytes.truncate(dice.below(bytes.len()));
                "cut short"
            }
            1 => {
                bytes.fill(0);
                "zeroed"
            }
            2 => {
                for _ in 0..1 + bytes.len() / 200 {
                    let at = dice.below(bytes.len());
                    bytes[at] = dice.below(256) as u8;
                }
                "changed here and there"
            }
            _ => {
                // The digits, so that a text stays readable and its numbers are absurd.
                bytes.iter_mut().filter(|b| b.is_ascii_digit()).for_each(|b| *b = b'0' + dice.below(10) as u8);
                "with other numbers"
            }
        };
        note(&format!("left by the former session, {what}: {}", file.display()));
        let _ = std::fs::write(&file, bytes);
    }
}

/// Media of every kind, small, and files that are not what they seem.
fn make_files(ffmpeg: &Path, folder: &Path) {
    let make = |name: &str, args: &str| {
        let path = folder.join(name);
        if !path.exists() {
            let _ = rveg_media::command(ffmpeg).args(["-v", "error", "-y"]).args(args.split_whitespace()).arg(&path).status();
        }
    };
    make("video.mp4", "-f lavfi -i testsrc2=s=640x360:r=30:d=6 -f lavfi -i sine=440:d=6 -pix_fmt yuv420p");
    make("recording.mkv", "-f lavfi -i mandelbrot=s=320x240:r=60 -f lavfi -i sine=440 -f lavfi -i sine=880 -map 0 -map 1 -map 2 -t 4 -pix_fmt yuv420p");
    make("tall été.mov", "-f lavfi -i testsrc=s=180x320:r=25:d=3 -c:v prores_ks");
    make("photo.png", "-f lavfi -i testsrc2=s=500x700,format=rgba -frames:v 1");
    make("music.wav", "-f lavfi -i aevalsrc=0.4*sin(2*PI*110*t)*lt(mod(t\\,0.5)\\,0.1):d=12");
    make("old tape.avi", "-f lavfi -i testsrc2=s=720x576:r=50:d=3 -vf interlace=scan=tff:lowpass=0,setsar=16/15 -flags +ildct+ilme -c:v mpeg4 -q:v 5");
    // Numbered pictures, one of which is missing.
    let _ = std::fs::create_dir_all(folder.join("Render"));
    make("Render/shot_%03d.png", "-f lavfi -i testsrc2=s=320x180:r=24:d=0.6,format=rgba");
    let _ = std::fs::remove_file(folder.join("Render/shot_007.png"));
    // A folder with another in it, to be dropped whole.
    let day = folder.join("Day 1");
    let _ = std::fs::create_dir_all(day.join("Été 2"));
    let _ = std::fs::copy(folder.join("music.wav"), day.join("noise.wav"));
    let _ = std::fs::copy(folder.join("photo.png"), day.join("Été 2/map.png"));
    if let Ok(whole) = std::fs::read(folder.join("video.mp4")) {
        let _ = std::fs::write(folder.join("cut short.mp4"), &whole[..whole.len() / 2]);
    }
    let _ = std::fs::write(folder.join("words.srt"), "1\n00:00:00,500 --> 00:00:02,000\nHello\n\n2\n00:00:02,100 --> 00:00:01,000\n<i>Été 🎬</i>\n");
    let _ = std::fs::write(folder.join("look.cube"), "LUT_3D_SIZE 2\n0 0 0\n1 0 0\n0 1 0\n1 1 0\n0 0 1\n1 0 1\n0 1 1\n1 1 1\n");
    // Edits of other programs: files that are there, one that is not, one that is cut short.
    let edit = "TITLE: Mine\nFCM: NON-DROP FRAME\n001 AX AA/V C 00:00:00:00 00:00:03:00 01:00:00:00 01:00:03:00\n* FROM CLIP NAME: video.mp4\n002 AX V C 00:00:03:00 00:00:03:00 01:00:03:00 01:00:03:00\n002 AX V D 012 00:00:01:00 00:00:03:00 01:00:03:00 01:00:05:00\n* FROM CLIP NAME: video.mp4\n* TO CLIP NAME: recording.mkv\n003 AX V C 00:00:00:00 00:00:02:00 01:00:05:00 01:00:07:00\n* FROM CLIP NAME: gone.mov\n";
    let _ = std::fs::write(folder.join("edit.edl"), edit);
    let rate = "<rate><timebase>25</timebase><ntsc>FALSE</ntsc></rate>";
    let clip = |name: &str, from: u32, to: u32| format!("<clipitem><name>{name}</name>{rate}<start>{from}</start><end>{to}</end><in>5</in><out>{}</out><file id=\"{name}\"><name>{name}</name></file><filter><effect><effectid>basic</effectid><parameter><parameterid>scale</parameterid><value>140</value></parameter></effect></filter></clipitem>", 5 + to - from);
    let edit = format!("<!DOCTYPE xmeml><xmeml version=\"5\"><sequence><name>Mine</name>{rate}<media><video><format><samplecharacteristics><width>1280</width><height>720</height></samplecharacteristics></format><track>{}{}</track><track>{}</track></video><audio><track>{}</track></audio></media></sequence></xmeml>", clip("video.mp4", 0, 80), clip("tall été.mov", 80, 140), clip("photo.png", 20, 60), clip("music.wav", 0, 200));
    let _ = std::fs::write(folder.join("edit.xml"), &edit);
    let _ = std::fs::write(folder.join("cut short.xml"), &edit[..edit.len() / 2]);
    let _ = std::fs::write(folder.join("nothing.png"), "");
    let demo = document::to_json(&rveg_engine::demo::build());
    let _ = std::fs::write(folder.join("project.rveg"), &demo);
    let _ = std::fs::write(folder.join("spoken.rveg"), document::to_json(&spoken()));
    let _ = std::fs::write(folder.join("filmed.rveg"), document::to_json(&filmed()));
    let _ = std::fs::write(folder.join("walked.rveg"), document::to_json(&walked()));
    let _ = std::fs::write(folder.join("damaged.rveg"), demo.replacen("\"height\": 1080", "\"height\": 0", 1).replacen("\"num\": 30", "\"num\": 0", 1));
    let _ = std::fs::write(folder.join("cut short.rveg"), &demo[..demo.len() / 3]);
}

/// The demo, whose sounds say something: a text to edit. In 5.1, its sounds all around.
fn spoken() -> rveg_engine::Project {
    use rveg_core::Time;
    use rveg_engine::speech::{EDITION, Sound, Transcript, Word};
    let mut p = rveg_engine::demo::build();
    let ms = Time::from_millis;
    for m in &mut p.media {
        let words = (0..100).filter(|k| k % 7 != 3 && k % 13 < 10).map(|k| Word { start: ms(k * 300), end: ms(k * 300 + 260), text: format!("word{k}{}", if k % 9 == 8 { "." } else { "" }), glued: false }).collect();
        let sounds = (0..14).map(|k| Sound { start: ms(k * 2100 + 920), end: ms(k * 2100 + 1150), hesitation: k % 3 != 0 }).collect();
        m.transcripts.push(Transcript { stream: 0, language: "en".into(), model: "precise".into(), from: Time::ZERO, to: ms(30_000), words, sounds, edition: EDITION });
        let parts = (0..7).map(|k| (ms(k * 4000 + 500), ms(k * 4000 + 2500))).collect();
        m.talk.push(rveg_engine::duck::Talk { stream: 0, heard: vec![(Time::ZERO, ms(30_000))], parts: rveg_engine::model::Shared::new(parts) });
    }
    // One of them goes down while someone speaks on the others.
    if let Some(id) = p.audio_tracks.last().map(|t| t.id) {
        rveg_engine::duck::turn(&mut p, id, true);
    }
    p.settings.channels = rveg_audio::around::AROUND;
    for (k, t) in p.audio_tracks.iter_mut().enumerate() {
        t.around.depth = if k % 2 == 0 { rveg_core::Envelope::ramp(Time::ZERO, 0.0, Time::from_seconds(6.0), 1.0, rveg_core::Curve::Smooth) } else { 0.5.into() };
        (t.around.center, t.around.low, t.around.show) = (0.3, k % 2 == 0, true);
    }
    p
}

/// Three cameras and a sound in one clip, cut from one to another.
fn filmed() -> rveg_engine::Project {
    use rveg_core::{PluginRef, Time};
    use rveg_engine::{MediaSource, Runtime, cameras, edit, pieces};
    let mut p = rveg_engine::Project::new(Default::default());
    let s = Time::from_seconds;
    let picture = |id: &str| MediaSource::VideoGenerator { generator: PluginRef::new(id, Default::default()), width: 640, height: 360 };
    let mut media = ["rveg.gen.plasma", "rveg.gen.clock", "rveg.gen.plasma"].map(|id| p.add_media(id, picture(id))).to_vec();
    media.push(p.add_media("Recorder", MediaSource::AudioGenerator { generator: rveg_audio::sounds::library()[0].generator.clone() }));
    let rt = Runtime::for_project(&p);
    let mut clips = Vec::new();
    for (k, m) in media.iter().enumerate() {
        if k > 0 && k < 3 {
            p.add_video_track("");
        }
        clips.extend(pieces::place(&mut p, &rt, &pieces::Piece::whole(*m), s(k as f64), k % 3, 0));
    }
    p.video_tracks.iter_mut().flat_map(|t| &mut t.events).for_each(|e| e.length = s(20.0));
    p.audio_tracks.iter_mut().flat_map(|t| &mut t.events).for_each(|e| e.length = s(20.0));
    let made = cameras::gathered(&mut p, &rt, &clips, "Multicam");
    let rt = Runtime::for_project(&p);
    if let Some(mut clip) = made.and_then(|m| m.clips.first().copied()) {
        let all: Vec<_> = edit::video_event(&p, clip).map(|e| rt.cameras(e.media).iter().map(|c| c.track).collect()).unwrap_or_default();
        for (k, c) in all.iter().cycle().take(8).enumerate() {
            clip = cameras::cut_to(&mut p, clip, Some(*c), s(2.0 * k as f64)).unwrap_or(clip);
        }
    }
    p
}

/// Two shots whose camera is known, one that walks and one that only turns, with a clip and a title over them.
fn walked() -> rveg_engine::Project {
    use rveg_core::space::{Eye, Lens, Turn};
    use rveg_core::{PluginRef, Time};
    use rveg_engine::filming::{Filming, learn};
    use rveg_engine::{MediaSource, Runtime, pieces};
    use rveg_video::camera::{Camera, Kind, Spot};
    let mut p = rveg_engine::Project::new(Default::default());
    let s = Time::from_seconds;
    let picture = |id: &str| MediaSource::VideoGenerator { generator: PluginRef::new(id, Default::default()), width: 640, height: 360 };
    let media = ["rveg.gen.plasma", "rveg.gen.plasma", "rveg.gen.clock"].map(|id| p.add_media(id, picture(id)));
    for (m, kind) in media.into_iter().zip([Kind::Moves, Kind::Turns]) {
        let eyes = (0..400).map(|i| {
            let k = f64::from(i) / 100.0;
            let at = if kind == Kind::Moves { [0.3 * k.sin(), -1.6, k] } else { [0.0, -1.6, 0.0] };
            // Not known all along.
            (i % 97 != 50).then(|| (Eye { turn: Turn::around([0.05 * k.cos(), 0.3 * k.sin(), 0.02 * k.sin()]), at }, Lens { focal: 1.0, bend: -0.1 }))
        }).collect();
        // A ground, and a wall on the right.
        let spots = (0..300).map(|i| {
            let (a, b) = (f64::from(i % 17) - 8.0, 1.0 + f64::from(i / 17));
            let at = if i % 3 == 0 { [3.0, -0.3 * (a + 8.0), b] } else { [a, 0.0, b] };
            Spot { at, first: 0, end: 400 }
        }).collect();
        let found = Filming::new(rveg_core::Id(p.next_id), 0, Camera { kind, eyes, zooms: false, spots, off: 0.0 });
        p.next_id += 1;
        p.media.iter_mut().filter(|x| x.id == m).for_each(|x| learn(x, found.clone()));
    }
    let rt = Runtime::for_project(&p);
    (0..2).for_each(|_| { p.add_video_track(""); });
    let film = p.video_tracks.len() - 1;
    for (m, at, track) in [(media[0], 0.0, film), (media[1], 10.0, film), (media[2], 1.0, 0), (media[2], 8.0, 1)] {
        pieces::place(&mut p, &rt, &pieces::Piece::whole(m), s(at), track, 0);
    }
    p.video_tracks.iter_mut().flat_map(|t| &mut t.events).for_each(|e| e.length = s(9.0));
    p
}

/// Follows the frames; one that never ends stops everything.
fn watch() {
    let (mut seen, mut since, mut said) = (0, Instant::now(), false);
    loop {
        std::thread::sleep(Duration::from_millis(500));
        let frames = FRAMES.load(Ordering::Relaxed);
        if frames != seen || frames == 0 {
            (seen, since, said) = (frames, Instant::now(), false);
        } else if since.elapsed() > FROZEN {
            note("FROZEN: given up");
            std::process::exit(102);
        } else if since.elapsed() > FROZEN / 10 && !said {
            note("no answer for 12 s");
            said = true;
        }
    }
}

// ---- Gestures -----------------------------------------------------------------------------------

/// What only the editor can do for the robot.
pub enum Wish {
    Demo,
    Empty,
    Open(PathBuf),
    /// `all`: the edit on its way to another program too.
    StopExports { all: bool },
    /// The window that gathers the project, which has no key.
    Gather,
    /// The window of the earlier versions, after one is kept or not: no key either.
    Versions { keep: bool },
    /// The window that exports to another program: no key either.
    Send(Program),
    /// One of the audio plug-ins, by a number, on what is chosen.
    Plugin(usize),
    /// Something done to the labels and folders of the media, by a number.
    Labels(usize),
    /// A clip that goes in the scene, or is about to, by a number.
    Scene(usize),
    /// Its window as it is, to see what became of it.
    Picture(PathBuf),
    Close,
}

pub struct Robot {
    dice: Dice,
    until: Instant,
    began: Instant,
    /// The rest of the gesture under way: the events of each frame.
    steps: VecDeque<Vec<Event>>,
    /// Files held over the window, dropped when `true`.
    files: Option<(Vec<PathBuf>, bool)>,
    /// This gesture is for the window where the picture is alone, if there is one.
    pub elsewhere: bool,
    at: Pos2,
    frame: Option<Instant>,
    last: String,
    gestures: usize,
    long: usize,
}

const TEXTS: [&str; 16] = ["1", "0", "-1", "12.5", "1e9", "99999999999999999999", "abc", "", "00:00:05;00", "50%", "Été 🎬 你好 مرحبا", "a/b", "1/0", " ", "0.0000001", "The quick brown fox jumps over the lazy dog"];

const KEYS: [Key; 30] = [Key::E, Key::V, Key::A, Key::N, Key::PageUp, Key::PageDown, Key::Space, Key::S, Key::Delete, Key::Escape, Key::Enter, Key::Tab, Key::ArrowLeft, Key::ArrowRight, Key::ArrowUp, Key::ArrowDown, Key::Home, Key::End, Key::T, Key::M, Key::B, Key::J, Key::K, Key::L, Key::I, Key::O, Key::G, Key::Z, Key::D, Key::Backspace];

impl Robot {
    pub fn new() -> Option<Robot> {
        FOLDER.get()?;
        let asked = std::env::var("RUSTYVEG_ROBOT").ok()?;
        let mut numbers = asked.split(',').map(|n| n.trim().parse::<f64>().unwrap_or(1.0));
        let (seed, minutes) = (numbers.next().unwrap_or(1.0), numbers.next().unwrap_or(5.0));
        let now = Instant::now();
        Some(Robot { dice: Dice(seed as u64), until: now + Duration::from_secs_f64(minutes * 60.0), began: now, steps: VecDeque::new(), files: None, elsewhere: false, at: pos2(500.0, 400.0), frame: None, last: String::new(), gestures: 0, long: 0 })
    }

    /// The input of the next frame. `modal` or not, everything on the screen can be reached.
    pub fn play(&mut self, ctx: &egui::Context, raw: &mut egui::RawInput, project: &Project) -> Option<Wish> {
        FRAMES.fetch_add(1, Ordering::Relaxed);
        let now = Instant::now();
        if let Some(took) = self.frame.map(|f| now - f).filter(|t| *t > LONG) {
            self.long += 1;
            note(&format!("  long: {:.1} s", took.as_secs_f32()));
        }
        // Off the screen nothing slows the frames down: no more than a screen would show.
        if let Some(left) = self.frame.and_then(|f| Duration::from_millis(6).checked_sub(now - f)) {
            std::thread::sleep(left);
        }
        self.frame = Some(Instant::now());
        if FRAMES.load(Ordering::Relaxed) < 30 {
            return None;
        }
        if now > self.until {
            note(&format!("done: {} gestures, {} frames, {} long ones, in {:.0} s", self.gestures, FRAMES.load(Ordering::Relaxed), self.long, self.began.elapsed().as_secs_f32()));
            return Some(Wish::Close);
        }
        if self.steps.is_empty() && self.files.is_none() {
            self.gestures += 1;
            if self.gestures % 40 == 0 {
                self.check(project);
            }
            if let Some(wish) = self.wish(project) {
                return Some(wish);
            }
            self.choose(ctx);
            self.elsewhere = self.files.is_none() && self.dice.once_in(3);
        }
        if let Some((files, dropped)) = &mut self.files {
            if *dropped {
                raw.dropped_files = std::mem::take(files).into_iter().map(|p| std::sync::Arc::new(crate::app::ScriptedFile(p)) as egui::DroppedFileHandle).collect();
                self.files = None;
            } else {
                raw.hovered_files = files.iter().map(|p| egui::HoveredFile { path: Some(p.clone()), ..Default::default() }).collect();
                *dropped = self.steps.is_empty();
            }
        }
        raw.events.extend(self.steps.pop_front().unwrap_or_default());
        for e in &raw.events {
            if let Event::PointerMoved(p) = e {
                self.at = *p;
            }
        }
        None
    }

    /// Where the mouse is, for the files held over the window.
    pub fn pointer(&self) -> Option<Pos2> {
        self.files.as_ref().map(|_| self.at)
    }

    fn check(&mut self, project: &Project) {
        if let Err(errors) = project.validate() {
            panic!("the project no longer makes sense: {errors:#?}");
        }
        if let Err(e) = document::from_json(&document::to_json(project)) {
            panic!("the project could not be read again: {e}");
        }
        note(&format!("{:.0} s, {} clips, {:.0} s long", self.began.elapsed().as_secs_f32(), project.video_tracks.iter().map(|t| t.events.len()).chain(project.audio_tracks.iter().map(|t| t.events.len())).sum::<usize>(), project.duration().seconds()));
    }

    /// Now and then, another project, before this one gets too long or too poor.
    fn wish(&mut self, project: &Project) -> Option<Wish> {
        if self.gestures % 500 == 499 {
            // The last twenty.
            return Some(Wish::Picture(FOLDER.get()?.join(format!("seen {:02}.png", self.gestures / 500 % 20))));
        }
        if self.gestures % 150 == 0 {
            // Exports of random projects can last hours and fill the disk.
            for f in FOLDER.get().and_then(|f| std::fs::read_dir(f.join("home").join("Videos")).ok()).into_iter().flatten().flatten() {
                let _ = std::fs::remove_file(f.path());
            }
            // Most often, a short edit is left the time to get to the other program.
            let all = project.duration().seconds() > 60.0 || self.dice.once_in(4);
            for f in FOLDER.get().filter(|_| all).and_then(|f| std::fs::read_dir(f.join("home").join(CAPCUT)).ok()).into_iter().flatten().flatten() {
                let _ = std::fs::remove_dir_all(f.path());
            }
            note(if all { "everything on its way is stopped" } else { "exports stopped" });
            return Some(Wish::StopExports { all });
        }
        if self.gestures % 100 == 50 {
            // One of the projects gathered so far, now and then; no more of them than the disk can take.
            let inside = |d: PathBuf| std::fs::read_dir(d).into_iter().flatten().flatten().map(|f| f.path());
            let made: Vec<PathBuf> = inside(folder()?).filter(|d| d.is_dir()).filter_map(|d| inside(d).find(|f| f.extension().is_some_and(|x| x == "rveg"))).collect();
            if !made.is_empty() && (made.len() > 20 || self.dice.once_in(3)) {
                note("another project: one that was gathered");
                return Some(Wish::Open(self.dice.pick(&made).clone()));
            }
            note("the project is to be gathered");
            return Some(Wish::Gather);
        }
        if self.gestures % 50 == 40 {
            note("the earlier versions");
            return Some(Wish::Versions { keep: !self.dice.once_in(3) });
        }
        if self.gestures % 50 == 10 && self.dice.once_in(2) {
            note("a plug-in is added");
            return Some(Wish::Plugin(self.dice.next() as usize));
        }
        if self.gestures % 25 == 15 {
            note("the media are put in order");
            return Some(Wish::Labels(self.dice.next() as usize));
        }
        if self.gestures == 3 && self.dice.once_in(2) {
            note("another project: where the camera is known");
            return Some(Wish::Open(FOLDER.get()?.join("files").join("walked.rveg")));
        }
        if self.gestures % 25 == 5 && self.dice.once_in(2) {
            note("something goes in the scene");
            return Some(Wish::Scene(self.dice.next() as usize));
        }
        if self.gestures % 50 == 25 {
            let program = if self.dice.once_in(3) { Program::CapCut } else { *self.dice.pick(&Program::ALL) };
            note(&format!("the edit is for {}", program.name()));
            // Changed first by the gestures that follow, or left as it is; most often the editing goes on
            // while it is made.
            if !self.dice.once_in(3) {
                self.pause(8);
                self.key(Key::Enter, Modifiers::NONE);
                if !self.dice.once_in(4) {
                    self.pause(8);
                    self.key(Key::Escape, Modifiers::NONE);
                }
            }
            return Some(Wish::Send(program));
        }
        let clips: usize = project.video_tracks.iter().map(|t| t.events.len()).sum();
        let poor = clips == 0 && self.dice.once_in(60);
        if !(poor || self.dice.once_in(900) || clips > 300 || project.duration().seconds() > 7200.0) {
            return None;
        }
        let files = FOLDER.get()?.join("files");
        let wish = match self.dice.below(10) {
            8 | 9 => Wish::Open(files.join("walked.rveg")),
            7 => Wish::Open(files.join("filmed.rveg")),
            0 => Wish::Empty,
            1 => Wish::Open(files.join("project.rveg")),
            2 => Wish::Open(files.join("damaged.rveg")),
            3 => Wish::Open(files.join("cut short.rveg")),
            4 => Wish::Open(files.join("spoken.rveg")),
            _ => Wish::Demo,
        };
        note(match &wish {
            Wish::Empty => "another project: empty",
            Wish::Open(_) => "another project: from a file",
            _ => "another project: the demo",
        });
        Some(wish)
    }

    /// The widget that is aimed at: what it is and where.
    fn aim(&mut self, ctx: &egui::Context) -> (String, Pos2) {
        let screen = ctx.viewport_rect();
        if self.dice.once_in(4) {
            let p = pos2(self.dice.between(screen.left(), screen.right()), self.dice.between(screen.top(), screen.bottom()));
            return ("anywhere".into(), p);
        }
        if self.dice.once_in(6) {
            let p = self.at + vec2(self.dice.between(-60.0, 60.0), self.dice.between(-60.0, 60.0));
            return ("nearby".into(), p.clamp(screen.min, screen.max));
        }
        let spots = SPOTS.lock().unwrap_or_else(|e| e.into_inner()).clone();
        if !spots.is_empty() && self.dice.once_in(8) {
            let rect = *self.dice.pick(&spots);
            return ("a flag".into(), pos2(self.dice.between(rect.left(), rect.right()), self.dice.between(rect.top(), rect.bottom())));
        }
        let (mut above, mut all): (Vec<Rect>, Vec<_>) = Default::default();
        ctx.viewport(|v| {
            for (layer, widgets) in v.prev_pass.widgets.layers() {
                for w in widgets.iter().filter(|w| w.enabled && w.visible && w.sense.interactive() && w.interact_rect.is_positive() && screen.intersects(w.interact_rect)) {
                    all.push(w.interact_rect);
                    if layer.order > egui::Order::Middle {
                        above.push(w.interact_rect);
                    }
                }
            }
        });
        // A menu or a window that is open: most often, people go on with it.
        let from = if !above.is_empty() && !self.dice.once_in(4) { above } else { all };
        if from.is_empty() {
            return ("nothing".into(), screen.center());
        }
        let rect = *self.dice.pick(&from);
        let at = |d: &mut Dice, a: f32, b: f32| if d.once_in(2) { (a + b) / 2.0 } else { d.between(a, b) };
        let p = pos2(at(&mut self.dice, rect.left(), rect.right()), at(&mut self.dice, rect.top(), rect.bottom()));
        (format!("{:.0}×{:.0}", rect.width(), rect.height()), p)
    }

    fn modifiers(&mut self) -> Modifiers {
        let ctrl = self.dice.once_in(5);
        Modifiers { ctrl, command: ctrl, shift: self.dice.once_in(6), alt: self.dice.once_in(8), ..Modifiers::NONE }
    }

    fn do_it(&mut self, what: String) {
        note(&what);
        self.last = what;
    }

    fn button(&mut self, pos: Pos2, button: PointerButton, pressed: bool, modifiers: Modifiers) {
        self.steps.push_back(vec![Event::PointerMoved(pos), Event::PointerButton { pos, button, pressed, modifiers }]);
    }

    fn key(&mut self, key: Key, modifiers: Modifiers) {
        // The system turns these three into events of their own.
        let special = match key {
            Key::C if modifiers.ctrl => Some(Event::Copy),
            Key::X if modifiers.ctrl => Some(Event::Cut),
            Key::V if modifiers.ctrl => Some(Event::Paste("12".into())),
            _ => None,
        };
        let event = |pressed| Event::Key { key, physical_key: None, pressed, repeat: false, modifiers };
        self.steps.push_back(vec![Event::ModifiersChanged(modifiers), special.unwrap_or(event(true))]);
        self.steps.push_back(vec![event(false), Event::ModifiersChanged(Modifiers::NONE)]);
    }

    fn pause(&mut self, frames: usize) {
        self.steps.extend(std::iter::repeat_with(Vec::new).take(frames));
    }

    fn choose(&mut self, ctx: &egui::Context) {
        let typing = ctx.memory(|m| m.focused()).is_some();
        if typing && !self.dice.once_in(3) {
            let text = *self.dice.pick(&TEXTS);
            let end = *self.dice.pick(&[Key::Enter, Key::Enter, Key::Tab, Key::Escape]);
            self.do_it(format!("type “{text}” {end:?}"));
            if self.dice.once_in(2) {
                self.key(Key::A, Modifiers::COMMAND | Modifiers::CTRL);
            }
            self.steps.push_back(vec![Event::Text(text.into())]);
            self.key(end, Modifiers::NONE);
            return;
        }
        let (target, p) = self.aim(ctx);
        let modifiers = self.modifiers();
        let with = format!("{}{}{}", if modifiers.ctrl { " ctrl" } else { "" }, if modifiers.shift { " shift" } else { "" }, if modifiers.alt { " alt" } else { "" });
        let place = format!("{:.0} {:.0} ({target}){with}", p.x, p.y);
        self.steps.push_back(vec![Event::ModifiersChanged(modifiers), Event::PointerMoved(p)]);
        match self.dice.below(100) {
            0..=43 => {
                self.do_it(format!("click {place}"));
                self.button(p, PointerButton::Primary, true, modifiers);
                self.button(p, PointerButton::Primary, false, modifiers);
            }
            44..=49 => {
                self.do_it(format!("double click {place}"));
                for pressed in [true, false, true, false] {
                    self.button(p, PointerButton::Primary, pressed, modifiers);
                }
            }
            50..=57 => {
                self.do_it(format!("right click {place}"));
                self.button(p, PointerButton::Secondary, true, modifiers);
                self.button(p, PointerButton::Secondary, false, modifiers);
                self.pause(3);
            }
            58..=79 => {
                let to = match self.dice.below(3) {
                    0 => self.aim(ctx).1,
                    1 => p + vec2(self.dice.between(-300.0, 300.0), self.dice.between(-20.0, 20.0)),
                    _ => p + vec2(self.dice.between(-80.0, 80.0), self.dice.between(-80.0, 80.0)),
                };
                let (n, button) = (2 + self.dice.below(12), *self.dice.pick(&[PointerButton::Primary, PointerButton::Primary, PointerButton::Primary, PointerButton::Primary, PointerButton::Secondary, PointerButton::Middle]));
                let interrupted = self.dice.once_in(10).then(|| *self.dice.pick(&[Key::Escape, Key::Delete, Key::Space, Key::Z, Key::S]));
                self.do_it(format!("drag {button:?} {place} to {:.0} {:.0}{}", to.x, to.y, interrupted.map_or(String::new(), |k| format!(", {k:?} on the way"))));
                self.button(p, button, true, modifiers);
                for k in 1..=n {
                    let q = p + (to - p) * (k as f32 / n as f32);
                    self.steps.push_back(vec![Event::PointerMoved(q)]);
                    if let Some(key) = interrupted.filter(|_| k == n / 2 + 1) {
                        self.key(key, if key == Key::Z { Modifiers::COMMAND | Modifiers::CTRL } else { Modifiers::NONE });
                    }
                }
                self.button(to, button, false, modifiers);
            }
            80..=86 => {
                let notches = self.dice.between(-4.0, 4.0).round();
                self.do_it(format!("wheel {notches} {place}"));
                for _ in 0..1 + self.dice.below(4) {
                    self.steps.push_back(vec![Event::MouseWheel { unit: egui::MouseWheelUnit::Line, delta: vec2(0.0, notches), modifiers, phase: egui::TouchPhase::Move, source: egui::MouseWheelSource::Wheel }]);
                }
            }
            87..=95 => {
                let key = if self.dice.once_in(3) { *self.dice.pick(Key::ALL) } else { *self.dice.pick(&KEYS) };
                let times = if self.dice.once_in(4) { 1 + self.dice.below(6) } else { 1 };
                self.do_it(format!("key {key:?}{with} ×{times}"));
                (0..times).for_each(|_| self.key(key, modifiers));
            }
            96 => {
                let folder = FOLDER.get().map(|f| f.join("files")).unwrap_or_default();
                let all: Vec<PathBuf> = std::fs::read_dir(folder).into_iter().flatten().flatten().map(|f| f.path()).collect();
                let n = if all.is_empty() { 0 } else { 1 + self.dice.below(3) };
                let files: Vec<PathBuf> = (0..n).map(|_| self.dice.pick(&all).clone()).collect();
                let names: Vec<_> = files.iter().filter_map(|f| f.file_name()).map(|n| n.to_string_lossy()).collect();
                self.do_it(format!("drop {names:?} at {place}"));
                self.files = Some((files, false));
                self.pause(4);
            }
            97 if self.dice.once_in(2) => {
                // A voice: the bar, then the recording, then anything at all until something ends it.
                self.do_it("voice".into());
                for _ in 0..2 {
                    self.key(Key::R, Modifiers::COMMAND | Modifiers::CTRL);
                    self.pause(12);
                }
            }
            98 if self.dice.once_in(2) => {
                // The picture alone, over the editor or elsewhere, and photos of it.
                let ctrl = Modifiers::COMMAND | Modifiers::CTRL;
                let (key, modifiers) = *self.dice.pick(&[(Key::F11, Modifiers::NONE), (Key::F11, Modifiers::NONE), (Key::Num4, Modifiers::ALT | Modifiers::SHIFT), (Key::P, ctrl | Modifiers::ALT), (Key::P, ctrl | Modifiers::ALT | Modifiers::SHIFT)]);
                self.do_it(format!("alone: {key:?} {modifiers:?}"));
                self.key(key, modifiers);
                self.pause(6);
            }
            97 => {
                let (ctrl, alt) = (Modifiers::COMMAND | Modifiers::CTRL, Modifiers::ALT);
                let (key, modifiers) = *self.dice.pick(&[(Key::N, ctrl | alt), (Key::N, alt), (Key::N, alt), (Key::PageUp, ctrl), (Key::PageDown, ctrl), (Key::PageDown, ctrl), (Key::D, ctrl | Modifiers::SHIFT), (Key::D, ctrl | Modifiers::SHIFT), (Key::Num1, Modifiers::NONE), (Key::Num2, Modifiers::NONE), (Key::Num3, Modifiers::NONE), (Key::F, ctrl), (Key::F, ctrl | Modifiers::SHIFT), (Key::F, alt), (Key::T, Modifiers::SHIFT), (Key::T, ctrl | Modifiers::SHIFT)]);
                self.do_it(format!("timelines: {key:?} {modifiers:?}"));
                if self.dice.once_in(4) {
                    self.key(Key::A, ctrl);
                }
                self.key(key, modifiers);
            }
            _ => {
                let frames = self.dice.below(80);
                self.do_it(format!("wait {frames} over {place}"));
                self.pause(frames);
            }
        }
        self.steps.push_back(vec![Event::ModifiersChanged(Modifiers::NONE)]);
    }
}

/// The robot, or an automated capture: nothing is to be seen on the screens of the user.
pub fn unseen() -> bool {
    is_on() || std::env::var_os("RUSTYVEG_CAPTURE").is_some()
}

/// Where its window goes, and that of an automated capture: past every screen, larger than them if asked, without
/// taking the keyboard from the user.
pub fn hidden(window: egui::ViewportBuilder) -> egui::ViewportBuilder {
    if unseen() { window.with_position(pos2(-20_000.0, 200.0)).with_active(false).with_taskbar(false).with_clamp_size_to_monitor_size(false) } else { window }
}

/// What the interface asked of the system at the end of a frame (text to the clipboard, links to
/// open) goes nowhere.
pub fn keep_in(ctx: &egui::Context) {
    if is_on() {
        ctx.output_mut(|o| o.commands.clear());
    }
}

/// A size of window among those people have.
pub fn size() -> Option<Vec2> {
    let seed = std::env::var("RUSTYVEG_ROBOT").ok()?.split(',').next()?.trim().parse::<usize>().ok()?;
    Some([vec2(1500.0, 920.0), vec2(1200.0, 800.0), vec2(1920.0, 1040.0), vec2(900.0, 600.0)][seed % 4])
}
