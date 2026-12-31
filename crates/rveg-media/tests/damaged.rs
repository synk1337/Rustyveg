//! Files as people really have them: cut short by a crash, with holes, named by someone else, empty,
//! or not at all what their extension says. None may stop the program, hang it, or give a picture or
//! a sound that is no picture or sound: either it opens, or it says why not.
//!
//! A part of them runs with the tests, all of them with `RUSTYVEG_DAMAGED=all`, and other damage each
//! time with `RUSTYVEG_DAMAGED=1234` (a seed). Nothing runs without FFmpeg.

use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{RecvTimeoutError, channel};
use std::time::Duration;

use rveg_audio::AudioBuffer;
use rveg_core::{FrameRate, Time};
use rveg_media::{find_shots, open, probe, proxy, tools};
use rveg_video::{Frame, VideoSource};

/// The longest that opening and reading one of these small files may take.
const PATIENCE: Duration = Duration::from_secs(60);

fn dice(seed: &mut u64) -> usize {
    *seed ^= *seed << 13;
    *seed ^= *seed >> 7;
    *seed ^= *seed << 17;
    (*seed >> 11) as usize
}

struct Samples {
    dir: PathBuf,
}

impl Samples {
    fn new(name: &str) -> Option<Samples> {
        tools()?;
        let dir = std::env::temp_dir().join(format!("rustyveg-damaged-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).ok()?;
        Some(Samples { dir })
    }

    /// A small file made by FFmpeg, if it knows how.
    fn make(&self, name: &str, args: &str) -> Option<PathBuf> {
        let path = self.dir.join(name);
        let ok = rveg_media::command(&tools()?.ffmpeg).args(["-v", "error", "-y"]).args(args.split_whitespace()).arg(format!("file:{}", path.display())).status().is_ok_and(|s| s.success());
        ok.then_some(path)
    }
}

impl Drop for Samples {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

const PICTURE: &str = "-f lavfi -i testsrc2=s=96x64:r=25:d=1.2";
const SOUND: &str = "-f lavfi -i sine=440:d=1.2";

/// What people import, small.
fn kinds() -> Vec<(&'static str, String)> {
    let both = format!("{PICTURE} {SOUND}");
    vec![
        ("h264.mp4", format!("{both} -c:v libx264 -pix_fmt yuv420p -c:a aac")),
        ("hevc.mp4", format!("{both} -c:v libx265 -x265-params log-level=error -pix_fmt yuv420p10le -c:a aac")),
        ("av1.webm", format!("{both} -c:v libsvtav1 -preset 12 -c:a libopus")),
        ("vp9.webm", format!("{both} -c:v libvpx-vp9 -deadline realtime -c:a libvorbis")),
        ("obs.mkv", format!("{both} -map 0 -map 1 -map 1 -c:v libx264 -pix_fmt yuv420p -c:a aac")),
        ("prores.mov", format!("{both} -c:v prores_ks -c:a pcm_s16le")),
        ("alpha.mov", format!("{PICTURE} -c:v qtrle")),
        ("old.avi", format!("{both} -c:v mpeg4 -c:a mp3")),
        ("camera.mts", format!("{both} -c:v libx264 -pix_fmt yuv420p -c:a ac3 -f mpegts")),
        ("tape.avi", format!("{both} -vf interlace=scan=tff:lowpass=0,setsar=16/15 -flags +ildct+ilme -c:v mpeg4 -c:a mp3")),
        ("television.ts", format!("{both} -c:v libx265 -x265-params log-level=error -pix_fmt yuv420p10le -c:a aac")),
        ("disc.vob", format!("{both} -c:v mpeg2video -c:a mp2")),
        ("fragments.mp4", format!("{both} -c:v libx264 -pix_fmt yuv420p -c:a aac -movflags frag_keyframe+empty_moov")),
        ("anim.gif", PICTURE.into()),
        ("photo.png", format!("{PICTURE} -frames:v 1")),
        ("deep.png", format!("{PICTURE} -frames:v 1 -pix_fmt rgba64be")),
        ("photo.jpg", format!("{PICTURE} -frames:v 1")),
        ("photo.webp", format!("{PICTURE} -frames:v 1")),
        ("light.exr", format!("{PICTURE} -frames:v 1 -pix_fmt gbrapf32le")),
        ("light.hdr", format!("{PICTURE} -frames:v 1 -pix_fmt gbrpf32le")),
        ("photo.bmp", format!("{PICTURE} -frames:v 1")),
        ("photo.tiff", format!("{PICTURE} -frames:v 1")),
        ("voice.wav", SOUND.into()),
        ("music.mp3", SOUND.into()),
        ("music.flac", SOUND.into()),
        ("music.ogg", format!("{SOUND} -c:a libvorbis")),
        ("music.m4a", format!("{SOUND} -c:a aac")),
    ]
}

/// The file, damaged one way or another.
fn damage(whole: &[u8], how: usize, seed: &mut u64) -> Vec<u8> {
    let n = whole.len();
    let mut data = whole.to_vec();
    match how {
        0 => data.clear(),
        1 => data.truncate(n / 20),
        2 => data.truncate(n / 2),
        3 => data.truncate(n * 95 / 100),
        // The header gone.
        4 => data[..n.min(64)].fill(0),
        // A hole, as a full disk or a bad sector leaves.
        5 => data[n * 2 / 5..n * 3 / 5].fill(0),
        6 => data.drain(n / 3..n / 2).for_each(drop),
        // Bytes changed here and there, in the header for half of them.
        7 | 8 => {
            for _ in 0..if how == 7 { 4 } else { 60 } {
                let at = if dice(seed) % 2 == 0 { dice(seed) % n.min(600) } else { dice(seed) % n };
                data[at] = dice(seed) as u8;
            }
        }
        // Twice end to end; something else after it.
        9 => data.extend_from_slice(whole),
        10 => data.extend((0..5000).map(|k| (k * 7) as u8)),
        // Sizes and counts at their largest.
        _ => {
            let at = dice(seed) % n.min(400);
            let to = (at + 4).min(n);
            data[at..to].fill(0xff);
        }
    }
    data
}

fn sane(f: &Frame, what: &str) {
    assert!(f.width() > 0 && f.height() > 0, "{what}: {:?}", f.size());
    assert!(f.pixels().iter().all(|p| [p.r, p.g, p.b, p.a].iter().all(|v| v.is_finite())), "{what}: pixels that are no numbers");
}

/// Opens `path` as the editor does, and reads a bit of everything it gives.
fn use_file(path: &Path) -> Result<String, String> {
    let media = open(path, 48_000, 2, FrameRate::FPS_30)?;
    let mut said = String::new();
    if let Some(v) = &media.video {
        let (w, h) = v.size();
        assert!(w > 0 && h > 0 && w <= 65_536 && h <= 65_536, "size {w}×{h}");
        assert!((1.0..=1000.0).contains(&v.frame_rate().fps()), "{:?}", v.frame_rate());
        if let Some(d) = v.duration() {
            assert!(d > Time::ZERO && d.seconds() < 1e7, "lasts {}", d.seconds());
        }
        let last = media.info.video.as_ref().map_or(1, |i| i.frame_count()) - 1;
        for n in [0, last / 2, last, last + 1000, i64::MAX / 4, -5] {
            sane(&v.frame(n), &format!("frame {n}"));
        }
        sane(&v.frame_for(1, (24, 16), false), "small frame");
        assert_eq!(v.thumbnail(last / 2, 16, 12).size(), (16, 12));
        said = format!("{w}×{h}, {} frames", last + 1);
    }
    if let (Some(d), Some(info)) = (&media.decoder, &media.info.video) {
        let _ = find_shots(path, info, |_| true);
        let to = path.with_extension(format!("{}.{}", path.extension().unwrap_or_default().to_string_lossy(), proxy::EXTENSION));
        if let Ok(Some(p)) = proxy::make(path, info, &to, |_| {}, || proxy::Pace::Go) {
            d.set_proxy(Some(p));
            sane(&d.thumbnail(3, 8, 8), "thumbnail of the copy");
        }
        let _ = std::fs::remove_file(to);
    }
    for s in &media.sounds {
        let a = &s.audio;
        let mut out = AudioBuffer::new(a.channels(), 700);
        for start in [0, 20_000, -300, 10_000_000, i64::MAX / 4, i64::MIN / 4] {
            a.read(start, &mut out);
            for c in 0..out.channels() {
                assert!(out.channel(c).iter().all(|x| x.is_finite() && x.abs() < 1e3), "sound at {start}");
            }
        }
        assert!(a.duration().is_none_or(|d| d >= Time::ZERO && d.seconds() < 1e7), "sound of {:?}", a.duration());
        said += &format!(", {} channels", a.channels());
    }
    Ok(said)
}

/// More than the usual files, asked for by `RUSTYVEG_DAMAGED`.
fn asked() -> Option<String> {
    std::env::var("RUSTYVEG_DAMAGED").ok().filter(|v| !v.is_empty())
}

/// Runs `use_file` on each file, several at once, and lists the ones that broke something, then the
/// ones that were refused.
fn try_all(files: Vec<PathBuf>) -> (Vec<String>, Vec<String>) {
    // One test at a time: each file starts FFmpeg about ten times.
    static ALONE: Mutex<()> = Mutex::new(());
    let _alone = ALONE.lock().unwrap_or_else(|e| e.into_inner());
    let (next, wrong, refused) = (AtomicUsize::new(0), Mutex::new(Vec::new()), Mutex::new(Vec::new()));
    let threads = std::thread::available_parallelism().map_or(2, |n| (n.get() / 3).clamp(1, 8));
    std::thread::scope(|s| {
        for _ in 0..threads {
            s.spawn(|| {
                while let Some(path) = files.get(next.fetch_add(1, Ordering::Relaxed)) {
                    let name = path.file_name().unwrap().to_string_lossy().into_owned();
                    let (tell, told) = channel();
                    let file = path.clone();
                    let since = std::time::Instant::now();
                    // On its own thread: one that never ends does not stop the others.
                    std::thread::spawn(move || {
                        let r = std::panic::catch_unwind(|| use_file(&file));
                        let _ = tell.send(r.map_err(|e| e.downcast_ref::<String>().cloned().or_else(|| e.downcast_ref::<&str>().map(|s| (*s).to_owned())).unwrap_or_default()));
                    });
                    match told.recv_timeout(PATIENCE) {
                        Ok(Ok(Ok(said))) => println!("{name}: {said} ({:.1} s)", since.elapsed().as_secs_f32()),
                        Ok(Ok(Err(why))) => {
                            println!("{name}: refused, {why} ({:.1} s)", since.elapsed().as_secs_f32());
                            if why.trim().is_empty() || why.contains(" @ ") || why.contains("rustyveg-damaged") {
                                wrong.lock().unwrap().push(format!("{name}: refused with “{why}”"));
                            }
                            refused.lock().unwrap().push(format!("{name}: {why}"));
                        }
                        Ok(Err(panic)) => wrong.lock().unwrap().push(format!("{name}: {panic}")),
                        Err(RecvTimeoutError::Timeout) => wrong.lock().unwrap().push(format!("{name}: never ends")),
                        Err(e) => wrong.lock().unwrap().push(format!("{name}: {e}")),
                    }
                }
            });
        }
    });
    let refused = refused.into_inner().unwrap();
    println!("{} files, {} of them refused", files.len(), refused.len());
    (wrong.into_inner().unwrap(), refused)
}

#[test]
fn damaged_files_open_or_say_why_not() {
    let Some(samples) = Samples::new("files") else { return eprintln!("FFmpeg missing: test skipped") };
    let asked = asked();
    let first = asked.as_ref().and_then(|a| a.parse::<u64>().ok()).unwrap_or(20_261_223).max(1);
    let mut seed = first;
    let mut files = Vec::new();
    for (k, (name, args)) in kinds().iter().enumerate() {
        let Some(path) = samples.make(name, args) else {
            println!("{name}: not made by this FFmpeg");
            continue;
        };
        let whole = std::fs::read(&path).unwrap();
        files.push(path);
        for how in 0..12 {
            if asked.is_none() && (how + k) % 6 != 0 {
                continue;
            }
            let damaged = samples.dir.join(format!("{how:02}-{name}"));
            std::fs::write(&damaged, damage(&whole, how, &mut seed)).unwrap();
            files.push(damaged);
        }
    }
    let (wrong, _) = try_all(files);
    assert!(wrong.is_empty(), "{} files broke something (seed {first}):\n{}", wrong.len(), wrong.join("\n"));
}

/// Names that a command line, a filter or a list of pictures would take for something else.
#[test]
fn files_open_whatever_their_name() {
    let Some(samples) = Samples::new("names") else { return eprintln!("FFmpeg missing: test skipped") };
    let (Some(video), Some(photo), Some(sound)) = (samples.make("v.mp4", &kinds()[0].1), samples.make("p.png", &format!("{PICTURE} -frames:v 1")), samples.make("s.wav", SOUND)) else { return };
    let mut files = Vec::new();
    let long = "très long ".repeat(18);
    let names = ["-i", "photo%03d 100%", "a'b,c;d=e[x]", "été 🎬 你好", "#1 & 2 {x}~$y^!@", long.trim(), "concat", "pipe", "a  b", "nom.avec.points", "'a'", "x\u{301}=1:y"];
    for name in names.iter().take(if asked().is_some() { names.len() } else { 6 }).map(|n| n.replace(':', "")) {
        for (file, extension) in [(&video, "mp4"), (&photo, "png"), (&sound, "wav")] {
            let to = samples.dir.join(format!("{name}.{extension}"));
            std::fs::copy(file, &to).unwrap();
            files.push(to);
        }
    }
    let (wrong, refused) = try_all(files);
    assert!(wrong.is_empty() && refused.is_empty(), "{wrong:#?}\n{refused:#?}");
}

/// What is not a video, a picture or a sound, whatever it is called.
#[test]
fn what_is_no_media_is_refused() {
    let Some(samples) = Samples::new("others") else { return eprintln!("FFmpeg missing: test skipped") };
    let d = &samples.dir;
    let text = "Nothing to see here.\n".repeat(200);
    for (name, data) in [("text.mp4", text.as_bytes()), ("text.png", text.as_bytes()), ("list.m3u8", b"#EXTM3U\nhttp://127.0.0.1:9/x.ts\n"), ("list.txt", b"ffconcat version 1.0\nfile 'text.mp4'\n"), ("one.wav", b"R"), ("riff.wav", b"RIFF\xff\xff\xff\xffWAVEfmt ")] {
        std::fs::write(d.join(name), data).unwrap();
    }
    std::fs::create_dir(d.join("folder.mp4")).unwrap();
    let files: Vec<_> = ["text.mp4", "text.png", "list.m3u8", "list.txt", "one.wav", "riff.wav", "folder.mp4", "missing.mp4"].iter().map(|n| d.join(n)).collect();
    let (wrong, refused) = try_all(files.clone());
    assert!(wrong.is_empty(), "{wrong:#?}");
    assert_eq!(refused.len(), files.len(), "{refused:#?}");
}

/// Pictures at the limits: a single pixel, a single line, odd sizes, very long ones.
#[test]
fn odd_sizes_open() {
    let Some(samples) = Samples::new("sizes") else { return eprintln!("FFmpeg missing: test skipped") };
    let mut files = Vec::new();
    for size in ["1x1", "1x64", "63x1", "3x5", "4001x3", "2x2000"] {
        files.extend(samples.make(&format!("{size}.png"), &format!("-f lavfi -i color=c=red:s={size} -frames:v 1")));
        files.extend(samples.make(&format!("{size}.mkv"), &format!("-f lavfi -i color=c=red:s={size}:r=30:d=0.5 -c:v ffv1 -pix_fmt yuv444p")));
    }
    // A single frame, a very slow rate, a sound of a few samples, very fast, with many channels.
    files.extend(samples.make("one.mp4", "-f lavfi -i testsrc2=s=64x64:r=30 -frames:v 1 -pix_fmt yuv420p"));
    files.extend(samples.make("slow.mp4", "-f lavfi -i testsrc2=s=64x64:r=1/3:d=12 -pix_fmt yuv420p"));
    files.extend(samples.make("short.wav", "-f lavfi -i sine=440:d=1 -af atrim=end_sample=3"));
    files.extend(samples.make("fast.wav", "-f lavfi -i sine=440:r=192000:d=0.3"));
    files.extend(samples.make("eight.wav", "-f lavfi -i anoisesrc=d=0.3 -ac 8"));
    let (wrong, refused) = try_all(files);
    assert!(wrong.is_empty() && refused.is_empty(), "{wrong:#?}\n{refused:#?}");
}

/// The copies made for editing are read without FFmpeg: pictures and index of our own.
#[test]
fn damaged_copies_are_refused_or_read() {
    let Some(samples) = Samples::new("copies") else { return eprintln!("FFmpeg missing: test skipped") };
    let Some(video) = samples.make("v.mp4", &kinds()[0].1) else { return };
    let mut seed = 7;
    let info = probe(&video).unwrap().video.unwrap();
    let copy = samples.dir.join(format!("copy.{}", proxy::EXTENSION));
    drop(proxy::make(&video, &info, &copy, |_| {}, || proxy::Pace::Go).unwrap().unwrap());
    let whole = std::fs::read(&copy).unwrap();
    for how in (0..12).chain([7; 100]).chain([8; 100]).chain([11; 100]) {
        std::fs::write(&copy, damage(&whole, how, &mut seed)).unwrap();
        if let Some(p) = proxy::Proxy::open(&copy, &info) {
            for n in [0, 1, 14, 29, 30, 100_000, -1] {
                if let Some(f) = p.frame(n) {
                    sane(&f, "copy");
                }
            }
        }
    }
}
