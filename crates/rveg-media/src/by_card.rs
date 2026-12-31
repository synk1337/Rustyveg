//! Who decodes: the processor, or the graphics card for the videos that weigh on it (4:2:2 of the
//! cameras, HEVC, AV1 and VP9 in 4K).
//!
//! The picture must be the same, to the last bit, whoever decodes it: a clip cannot change color because
//! another program took the card. So for each kind of video, the card and the processor are first asked for
//! the same few frames, once, away from what is waiting; until then, and whenever the card has no room left
//! or gives up, the processor decodes.

use std::path::Path;
use std::process::Stdio;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use crate::cards::{Device, wanted};
use crate::probe::VideoInfo;
use crate::tools::command;
use crate::video::reader;

/// How a card is reached.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Way {
    /// NVIDIA.
    Cuda,
    /// Any card, through Windows.
    Direct3d,
}

impl Way {
    /// What FFmpeg is told before the file. (More threads would only take more of its memory.)
    pub fn args(self) -> Vec<String> {
        let args: &[&str] = match self {
            Way::Cuda => &["-hwaccel", "cuda", "-hwaccel_output_format", "cuda", "-threads", "2"],
            Way::Direct3d => &["-hwaccel", "d3d11va", "-hwaccel_device", "card", "-hwaccel_output_format", "d3d11", "-threads", "2"],
        };
        let mut all: Vec<String> = args.iter().map(|a| (*a).to_owned()).collect();
        if self == Way::Direct3d {
            // The one Windows prefers, unless another one is asked for.
            let of = [(Device::Nvidia, "0x10de"), (Device::Amd, "0x1002"), (Device::Intel, "0x8086")].into_iter().filter(|(d, _)| wanted(*d)).collect::<Vec<_>>();
            let one = if let [(_, vendor)] = of[..] { format!("d3d11va=card:,vendor_id={vendor}") } else { "d3d11va=card".into() };
            all.splice(0..0, ["-init_hw_device".to_owned(), one]);
        }
        all
    }
}

/// How the card gives the samples of a video, and whether it is Windows that can ask it for them.
fn given(pix_fmt: &str) -> Option<(&'static str, bool)> {
    Some(match pix_fmt {
        "yuv420p" | "yuvj420p" => ("nv12", true),
        "yuv420p10le" => ("p010le", true),
        "yuv422p" | "yuvj422p" => ("nv16", false),
        "yuv422p10le" => ("p210le", false),
        "yuv444p" | "yuvj444p" => ("yuv444p", false),
        "yuv444p10le" => ("yuv444p16le", false),
        _ => return None,
    })
}

/// The filter that brings a frame back from the card.
pub(crate) fn back(info: &VideoInfo) -> String {
    given(&info.pix_fmt).map_or(String::new(), |(format, _)| format!(",hwdownload,format={format}"))
}

/// Videos that the processor finds heavy, and that a card may know.
fn suits(info: &VideoInfo) -> bool {
    /// Pixels a second: those of a video in HD at 60 frames a second, and of one in 4K at 24.
    const HD: f64 = 120e6;
    const UHD: f64 = 190e6;
    if info.still || info.series.is_some() || info.woven.is_some() || info.has_alpha() {
        return false;
    }
    let Some((_, ordinary)) = given(&info.pix_fmt) else { return false };
    let speed = f64::from(info.stored.0) * f64::from(info.stored.1) * info.frame_rate.fps();
    match info.codec.as_str() {
        "h264" => !ordinary && speed >= HD,
        "hevc" | "av1" | "vp9" => speed >= if ordinary { UHD } else { HD },
        _ => false,
    }
}

/// Videos the answer is the same for.
type Class = (String, String, (u32, u32));

#[derive(Clone, Copy, Debug, PartialEq)]
enum Answer {
    Asking,
    Card(Way),
    Processor,
}

static ANSWERS: Mutex<Vec<(Class, Answer)>> = Mutex::new(Vec::new());
static OFF: AtomicBool = AtomicBool::new(false);
/// Decoders on the card now.
static TAKEN: AtomicUsize = AtomicUsize::new(0);
/// And at most: each takes more than half a gigabyte of its memory. A game that starts takes it, and gives it back
/// when it ends, so this is looked at again from time to time.
static SEATS: Mutex<(usize, Option<Instant>)> = Mutex::new((2, None));

/// How many decoders the card has room for, as last seen. Looks again, for the next ones, when it was long ago.
fn room() -> usize {
    const AGAIN: Duration = Duration::from_secs(20);
    let mut seats = SEATS.lock().unwrap_or_else(|e| e.into_inner());
    if seats.1.is_none_or(|t| t.elapsed() > AGAIN) {
        seats.1 = Some(Instant::now());
        let _ = std::thread::Builder::new().name("room on the card".into()).spawn(look);
    }
    seats.0
}

fn look() {
    // A card that does not say how much it has left is not asked for much.
    let most = free_seats().map_or(2, |free| (TAKEN.load(Ordering::Acquire) + free).min(4));
    *SEATS.lock().unwrap_or_else(|e| e.into_inner()) = (most, Some(Instant::now()));
}

fn class(info: &VideoInfo) -> Class {
    (info.codec.clone(), info.pix_fmt.clone(), info.stored)
}

fn note(class: &Class, answer: Option<Answer>) {
    let mut all = ANSWERS.lock().unwrap_or_else(|e| e.into_inner());
    all.retain(|(c, _)| c != class);
    all.extend(answer.map(|a| (class.clone(), a)));
}

/// Whether the card may decode; those that decode already go on as they are.
pub fn allow(on: bool) {
    OFF.store(!on, Ordering::Relaxed);
}

/// The place of a decoder on the card, given back when it closes.
#[derive(Debug)]
pub(crate) struct Seat(pub Way);

impl Drop for Seat {
    fn drop(&mut self) {
        TAKEN.fetch_sub(1, Ordering::AcqRel);
    }
}

/// Whether the card is known to decode this kind of video well, and may.
pub(crate) fn knows(info: &VideoInfo) -> bool {
    !OFF.load(Ordering::Relaxed) && suits(info) && matches!(answer(&class(info)), Some(Answer::Card(_)))
}

fn answer(class: &Class) -> Option<Answer> {
    ANSWERS.lock().unwrap_or_else(|e| e.into_inner()).iter().find(|(c, _)| c == class).map(|(_, a)| *a)
}

/// The card, if it is to decode this video now; the first time for a kind of video, it is asked, and the
/// processor decodes meanwhile.
pub(crate) fn seat(path: &Path, info: &VideoInfo) -> Option<Seat> {
    if OFF.load(Ordering::Relaxed) || !suits(info) {
        return None;
    }
    let class = class(info);
    match answer(&class) {
        Some(Answer::Card(way)) => {
            let (mut taken, most) = (TAKEN.load(Ordering::Acquire), room());
            while taken < most {
                match TAKEN.compare_exchange_weak(taken, taken + 1, Ordering::AcqRel, Ordering::Acquire) {
                    Ok(_) => return Some(Seat(way)),
                    Err(now) => taken = now,
                }
            }
            None
        }
        Some(_) => None,
        None => {
            note(&class, Some(Answer::Asking));
            let (path, info) = (path.to_owned(), info.clone());
            let asked = std::thread::Builder::new().name("who decodes".into()).spawn(move || note(&self::class(&info), ask(&path, &info)));
            if asked.is_err() {
                note(&class, None);
            }
            None
        }
    }
}

/// Who decodes this kind of video. `None`: this very one says nothing about it, another will.
fn ask(path: &Path, info: &VideoInfo) -> Option<Answer> {
    // One at a time.
    static ASKING: Mutex<()> = Mutex::new(());
    let _one = ASKING.lock().unwrap_or_else(|e| e.into_inner());
    // What is waited for now comes first.
    std::thread::sleep(Duration::from_millis(300));
    let (true_ones, by_processor) = frames(path, info, None)?;
    let ordinary = given(&info.pix_fmt).is_some_and(|g| g.1);
    let ways = [(Way::Cuda, wanted(Device::Nvidia)), (Way::Direct3d, cfg!(windows) && ordinary && Device::CARDS.into_iter().any(wanted))];
    for (way, _) in ways.into_iter().filter(|(_, there)| *there) {
        let Some((same, time)) = frames(path, info, Some(way)) else { continue };
        // Through Windows, it may be a small card that is slower than the processor.
        if same == true_ones && (way == Way::Cuda || time < by_processor * 5 / 4) {
            look();
            return Some(Answer::Card(way));
        }
    }
    Some(Answer::Processor)
}

/// What a few frames of the middle of a video are, by their print, and how long it took.
fn frames(path: &Path, info: &VideoInfo, way: Option<Way>) -> Option<(Vec<String>, Duration)> {
    const FRAMES: &str = "4";
    let start = Instant::now();
    let (mut cmd, input) = reader(path, info, (info.frame_count() / 2, 1), way, &["-frames:v", FRAMES, "-f", "framemd5", "-"])?;
    let out = input.start(cmd.stdout(Stdio::piped()).stderr(Stdio::null())).ok()?.wait_with_output().ok()?;
    let text = String::from_utf8_lossy(&out.stdout).into_owned();
    let prints: Vec<String> = text.lines().filter(|l| !l.starts_with('#')).filter_map(|l| Some(l.rsplit_once(',')?.1.trim().to_owned())).collect();
    (!prints.is_empty()).then(|| (prints, start.elapsed()))
}

/// How many more decoders the memory of an NVIDIA card has room for, the preview and the other programs left with
/// theirs. `None`: it does not say.
fn free_seats() -> Option<usize> {
    /// Megabytes: what one takes, and what is left free.
    const EACH: usize = 700;
    const FREE: usize = 1500;
    let out = command(Path::new("nvidia-smi")).args(["--query-gpu=memory.free", "--format=csv,noheader,nounits"]).output().ok()?;
    let free: usize = String::from_utf8_lossy(&out.stdout).lines().next()?.trim().parse().ok()?;
    Some(free.saturating_sub(FREE) / EACH)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{FfmpegVideo, probe, tools};
    use rveg_video::VideoSource;

    /// Waits for the answer about the kind of this video.
    fn said(info: &VideoInfo) -> Option<Answer> {
        let start = Instant::now();
        while start.elapsed() < Duration::from_secs(60) {
            match answer(&class(info)) {
                Some(Answer::Asking) => std::thread::sleep(Duration::from_millis(20)),
                other => return other,
            }
        }
        None
    }

    #[test]
    fn only_the_videos_that_weigh_go_to_the_card() {
        let info = |codec: &str, pix_fmt: &str, (w, h): (u32, u32), fps: u32| VideoInfo { codec: codec.into(), pix_fmt: pix_fmt.into(), stored: (w, h), width: w, height: h, frame_rate: rveg_core::FrameRate::new(fps, 1), ..VideoInfo::for_tests() };
        let (hd, uhd) = ((1920, 1080), (3840, 2160));
        for (codec, pix_fmt, size, fps, on) in [
            ("hevc", "yuv422p10le", uhd, 24, true),
            ("h264", "yuv422p10le", uhd, 60, true),
            ("h264", "yuv422p10le", hd, 60, true),
            ("h264", "yuv422p10le", hd, 25, false),
            ("h264", "yuv420p", uhd, 60, false),
            ("hevc", "yuv420p10le", uhd, 60, true),
            ("av1", "yuv420p", uhd, 30, true),
            ("hevc", "yuv420p", hd, 60, false),
            ("prores", "yuv422p10le", uhd, 60, false),
            ("hevc", "gray", uhd, 60, false),
        ] {
            assert_eq!(suits(&info(codec, pix_fmt, size, fps)), on, "{codec} {pix_fmt} {size:?} {fps}");
        }
        let woven = VideoInfo { woven: Some(crate::Woven::Top), ..info("h264", "yuv422p10le", uhd, 60) };
        assert!(!suits(&woven));
    }

    /// How long a jump and the next frames take, by the one and by the other: `RUSTYVEG_TIMED=FILE`.
    #[test]
    #[ignore = "measures, on a file to give"]
    fn who_is_faster() {
        let Some(path) = std::env::var_os("RUSTYVEG_TIMED").map(std::path::PathBuf::from) else { return };
        let info = probe(&path).unwrap().video.unwrap();
        FfmpegVideo::new(&path, info.clone()).frame(0);
        println!("{} {} {:?}: {:?}, {} at once at most", info.codec, info.pix_fmt, info.stored, said(&info), room());
        let sizes = [("whole", (info.width, info.height)), ("half", (info.width / 2, info.height / 2))];
        for (who, card) in [("processor", false), ("card", true)] {
            allow(card);
            for (name, size) in sizes {
                let (mut jump, mut next) = (f64::MAX, f64::MAX);
                for k in 1..4 {
                    let video = FfmpegVideo::new(&path, info.clone());
                    let from = info.frame_count() * k / 5;
                    let start = Instant::now();
                    video.picture_for(from, size, false);
                    jump = jump.min(start.elapsed().as_secs_f64() * 1e3);
                    let start = Instant::now();
                    (1..=80).for_each(|n| drop(video.picture_for(from + n, size, false)));
                    next = next.min(start.elapsed().as_secs_f64() * 1e3 / 80.0);
                    assert_eq!(video.on_card(), card && suits(&info));
                }
                println!("  {who}, {name}: jump {jump:.0} ms, then {next:.1} ms per frame");
            }
        }
        allow(true);
    }

    #[test]
    fn the_card_gives_the_pictures_of_the_processor_and_gives_way_to_it() {
        let Some(tools) = tools() else { return eprintln!("FFmpeg missing: test skipped") };
        let dir = std::env::temp_dir().join(format!("rustyveg-card-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("camera.mp4");
        let made = command(&tools.ffmpeg)
            .args(["-v", "error", "-y", "-f", "lavfi", "-i", "testsrc2=s=1920x1080:r=60:d=1.5,noise=alls=8:allf=t,format=yuv422p10le", "-c:v", "libx265", "-preset", "ultrafast", "-x265-params", "log-level=none:keyint=30"])
            .arg(&path)
            .status();
        assert!(made.unwrap().success());
        let info = probe(&path).unwrap().video.unwrap();
        assert_eq!(info.pix_fmt, "yuv422p10le");
        // The first ones come from the processor: nobody waits for the card.
        let first = FfmpegVideo::new(&path, info.clone());
        let ours: Vec<_> = [0, 1, 50, 51, 89].map(|n| (n, first.frame(n), first.frame_for(n, (480, 270), false))).into();
        assert!(!first.on_card());
        match said(&info) {
            Some(Answer::Card(_)) if room() > 0 => {}
            other => {
                let _ = std::fs::remove_dir_all(dir);
                return eprintln!("no card here decodes this video now ({other:?}, room for {}): test cut short", room());
            }
        }
        let same = |video: &FfmpegVideo, what: &str| {
            for (n, whole, small) in &ours {
                assert!(video.frame(*n) == *whole && video.frame_for(*n, (480, 270), false) == *small, "{what}: frame {n}");
            }
        };
        let second = FfmpegVideo::new(&path, info.clone());
        assert_eq!(second.frame(20).size(), (1920, 1080));
        assert!(second.on_card() && second.for_card());
        same(&second, "the card");
        // The end of the file, and beyond what was announced.
        let long = FfmpegVideo::new(&path, VideoInfo { duration: Some(rveg_core::Time::from_seconds(3.0)), ..info.clone() });
        assert_eq!(long.frame(170), second.frame(89));
        drop((second, long));
        // Someone takes the card: the processor goes on from there.
        let second = FfmpegVideo::new(&path, info.clone());
        second.frame(20);
        assert!(second.on_card());
        second.lose_the_card();
        assert_eq!(second.frame(60), first.frame(60));
        assert!(!second.on_card() && !second.for_card());
        same(&second, "without the card");
        // No room left, then not allowed.
        drop(second);
        *SEATS.lock().unwrap() = (0, Some(Instant::now()));
        let third = FfmpegVideo::new(&path, info.clone());
        same(&third, "no room");
        assert!(!third.on_card());
        *SEATS.lock().unwrap() = (2, Some(Instant::now()));
        allow(false);
        let fourth = FfmpegVideo::new(&path, info);
        fourth.frame(3);
        assert!(!fourth.on_card());
        allow(true);
        assert_eq!(TAKEN.load(Ordering::Relaxed), 0);
        let _ = std::fs::remove_dir_all(dir);
    }
}
