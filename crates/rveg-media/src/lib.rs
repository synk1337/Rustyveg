//! Media import and export through FFmpeg, **out of process**.
//!
//! Rustyveg doesn't link the FFmpeg libraries: it launches `ffprobe` and `ffmpeg` and exchanges
//! raw frames through pipes. Consequences:
//! - a corrupt file or a crashing decoder can't bring the editor down;
//! - no licensing constraint tied to linking, and FFmpeg is updated separately;
//! - every format FFmpeg can read (MP4, MOV, MKV, AVCHD, images, MP3, FLAC…).

mod audio;
mod by_card;
pub mod cards;
pub mod convert;
pub mod copies;
mod encode;
mod exr;
mod feed;
mod input;
mod jpeg;
pub mod numbered;
mod pipe;
mod probe;
pub mod proxy;
pub mod shots;
pub mod speech;
mod store;
mod texture;
mod tools;
pub mod tracks;
mod video;
pub mod words;

use std::path::Path;
use std::sync::Arc;

use rveg_core::FrameRate;
use rveg_video::{Reading, VideoSource};

pub use audio::{Sound, heard, likely_sounds};
pub use by_card::allow as decode_on_card;
pub use cards::Device;
pub use encode::{Along, EncodeOptions, Encoder, Ender, Grade, Mix, NO_HDR_H264, SURROUND, Track, VideoCodec, even};
pub use feed::kills;
pub use numbered::Series;
pub use probe::{AudioInfo, MediaInfo, VideoInfo, Woven, probe, probe_as};
pub use proxy::Proxy;
pub use shots::find_shots;
pub use store::{forget_sounds, keep_sounds_in, kept_sounds};
pub use texture::texture;
pub use tools::{NO_FFMPEG, Tools, command, free_space, tools};
pub use video::{FfmpegVideo, StillImage};

/// An open file: its streams ready for the engine.
pub struct Opened {
    pub info: MediaInfo,
    pub video: Option<Arc<dyn VideoSource>>,
    /// The same, for a video decoded by FFmpeg: it can be given a proxy.
    pub decoder: Option<Arc<FfmpegVideo>>,
    /// All its sounds, in the order of the file.
    pub sounds: Vec<Sound>,
        /// Non-blocking problem (unreadable audio track while the picture is readable…).
    pub warning: Option<String>,
}

/// Opens a file: audio is decoded at `sample_rate` / `channels` (the project's), a still
/// image takes the project's frame rate `project_rate`.
pub fn open(path: &Path, sample_rate: u32, channels: usize, project_rate: FrameRate) -> Result<Opened, String> {
    open_with(path, Reading::default(), sample_rate, channels, project_rate, |_| ())
}

/// The same for a file read as the user says. `picture` is given the file without its sounds as soon as its picture can be read:
/// the sounds of a long recording take a few seconds, the first time.
pub fn open_with(path: &Path, reading: Reading, sample_rate: u32, channels: usize, project_rate: FrameRate, picture: impl FnOnce(Opened)) -> Result<Opened, String> {
    let info = probe_as(path, reading)?;
    let decoder = info.video.as_ref().filter(|v| !v.still).map(|v| Arc::new(FfmpegVideo::new(path, v.clone())));
    let video: Option<Arc<dyn VideoSource>> = match &info.video {
        Some(v) if v.still => Some(Arc::new(StillImage::load(path, v, project_rate)?)),
        _ => decoder.clone().map(|d| d as Arc<dyn VideoSource>),
    };
    if video.is_some() && !info.audio.is_empty() {
        picture(Opened { info: info.clone(), video: video.clone(), decoder: decoder.clone(), sounds: Vec::new(), warning: None });
    }
    let (sounds, warning) = match audio::decode_all(&store::Store::current(), path, &info.audio, sample_rate, channels) {
        Ok(sounds) => sounds,
        Err(e) if video.is_some() => (Vec::new(), Some(e)),
        Err(e) => return Err(e),
    };
    Ok(Opened { info, video, decoder, sounds, warning })
}

#[cfg(test)]
mod tests {
        //! End-to-end tests: they build real files with FFmpeg (ignored without it).

    use std::path::PathBuf;
    use std::process::Stdio;

    use super::*;
    use rveg_audio::AudioBuffer;
    use rveg_core::Time;
    use rveg_video::{Fields, Frame, Rgba};

    fn dir() -> Option<PathBuf> {
        tools()?;
        // The tests share it: the next run clears it.
        static CLEARED: std::sync::Once = std::sync::Once::new();
        CLEARED.call_once(|| {
            let old = |f: &std::fs::DirEntry| f.metadata().and_then(|m| m.modified()).is_ok_and(|t| t.elapsed().is_ok_and(|e| e.as_secs() > 1800));
            for f in std::fs::read_dir(std::env::temp_dir()).into_iter().flatten().flatten().filter(|f| f.file_name().to_string_lossy().starts_with("rustyveg-media-tests-") && old(f)) {
                let _ = std::fs::remove_dir_all(f.path());
            }
        });
        let d = std::env::temp_dir().join(format!("rustyveg-media-tests-{}", std::process::id()));
        std::fs::create_dir_all(&d).ok()?;
        Some(d)
    }

    fn ffmpeg(args: &[&str]) {
        let t = tools().unwrap();
        let ok = tools::command(&t.ffmpeg).args(["-v", "error", "-y"]).args(args).stdout(Stdio::null()).status().unwrap().success();
        assert!(ok, "ffmpeg {args:?}");
    }

        /// Frame no. n of the ramp: gray (16 + 3n) / 255 (3 levels per frame: the YUV round trip can shift it by 1).
    fn ramp_index(f: &Frame) -> i64 {
        let p = f.get(f.width() / 2, f.height() / 2);
        ((p.g * 255.0 - 16.0) / 3.0).round() as i64
    }

        /// Each seek, with a fresh decoder, lands on the right frame; thumbnails included.
    fn check_every_seek(path: &std::path::Path, frames: i64) {
        let info = probe(path).unwrap().video.unwrap();
        assert_eq!(info.frame_count(), frames, "{}", path.display());
        for n in (0..frames).step_by(3).chain([frames - 1]) {
            let fresh = FfmpegVideo::new(path, info.clone());
            assert_eq!(ramp_index(&fresh.frame(n)), n, "{}: frame {n}", path.display());
            assert_eq!(ramp_index(&fresh.thumbnail(n, 16, 12)), n, "{}: thumbnail {n}", path.display());
        }
    }

    #[test]
    fn seeking_lands_on_the_exact_frame_whatever_the_encoder() {
        let Some(d) = dir() else { return };
        // FFmpeg file (x264, B-frames) at 29.97 fps.
        let lavfi = d.join("rampe-2997.mp4");
        ffmpeg(&["-f", "lavfi", "-i", "color=c=black:s=64x48:r=30000/1001:d=2.5,format=gray,geq=lum='16+3*N'", "-c:v", "libx264", "-qp", "0", "-g", "12", "-bf", "3", "-pix_fmt", "yuv420p", lavfi.to_str().unwrap()]);
        check_every_seek(&lavfi, 75);
        // File from our own export (different timebase and edit list).
        let ours = d.join("rampe-export.mp4");
        let mut enc = Encoder::start(&ours, 64, 48, FrameRate::FPS_25, Vec::new(), &EncodeOptions { crf: 0, ..Default::default() }).unwrap();
        for n in 0..60 {
            let g = (16.0 + 3.0 * n as f32) / 255.0;
            enc.write_frame(&Frame::filled(64, 48, Rgba::rgb(g, g, g))).unwrap();
        }
        enc.finish().unwrap();
        check_every_seek(&ours, 60);
    }

    /// Those that do not say where their pictures are, and those whose first one comes late.
    #[test]
    fn seeking_is_exact_in_the_files_of_cameras_and_streams() {
        let Some(d) = dir() else { return };
        let h264 = ["-c:v", "libx264", "-crf", "4", "-g", "17", "-bf", "2"];
        let films: [(&str, &[&str]); 6] = [
            ("stream.ts", &h264),
            ("camera.m2ts", &["-c:v", "libx265", "-crf", "4", "-x265-params", "keyint=14:log-level=none"]),
            ("live.flv", &h264),
            ("old.asf", &h264),
            ("old.avi", &["-c:v", "mpeg4", "-q:v", "2", "-g", "12", "-bf", "2"]),
            ("dvd.mpg", &["-c:v", "mpeg2video", "-q:v", "2", "-g", "12", "-bf", "2"]),
        ];
        std::thread::scope(|all| {
            for (name, more) in films {
                let path = d.join(name);
                all.spawn(move || {
                    let source = "color=c=black:s=320x240:r=50:d=1.6,format=gray,geq=lum=16+3*N,format=yuv420p";
                    ffmpeg(&[&["-f", "lavfi", "-i", source][..], more, &[path.to_str().unwrap()]].concat());
                    let info = probe(&path).unwrap().video.unwrap();
                    let whole = FfmpegVideo::new(&path, info.clone());
                    // (Some of them start with their first picture twice.)
                    let all: Vec<i64> = (0..78).map(|n| ramp_index(&whole.frame(n))).collect();
                    assert!(whole.spawns() == 1 && all.windows(2).all(|w| (0..=1).contains(&(w[1] - w[0]))) && all[77] >= 74, "{name}: {all:?}");
                    for n in (1..78).step_by(4) {
                        let there = FfmpegVideo::new(&path, info.clone());
                        assert_eq!((ramp_index(&there.frame(n as i64)), ramp_index(&there.thumbnail(n as i64, 16, 12))), (all[n], all[n]), "{name}: frame {n}");
                    }
                });
            }
        });
    }

    #[test]
    fn a_thousand_frames_per_second_stay_exact() {
        let Some(d) = dir() else { return };
        // Very high frame rate recording (game, fast camera): 75 frames in 75 ms.
        let lavfi = d.join("rampe-1000.mp4");
        ffmpeg(&["-f", "lavfi", "-i", "color=c=black:s=64x48:r=1000:d=0.075,format=gray,geq=lum='16+3*N'", "-c:v", "libx264", "-qp", "0", "-g", "12", "-bf", "3", "-pix_fmt", "yuv420p", lavfi.to_str().unwrap()]);
        assert_eq!(probe(&lavfi).unwrap().video.unwrap().frame_rate, FrameRate::new(1000, 1));
        check_every_seek(&lavfi, 75);
        // Our export at 1000 fps reads back at 1000 fps, frame by frame.
        let ours = d.join("rampe-export-1000.mp4");
        let mut enc = Encoder::start(&ours, 64, 48, FrameRate::new(1000, 1), Vec::new(), &EncodeOptions { crf: 0, ..Default::default() }).unwrap();
        for n in 0..60 {
            let g = (16.0 + 3.0 * n as f32) / 255.0;
            enc.write_frame(&Frame::filled(64, 48, Rgba::rgb(g, g, g))).unwrap();
        }
        enc.finish().unwrap();
        assert_eq!(probe(&ours).unwrap().video.unwrap().frame_rate, FrameRate::new(1000, 1));
        check_every_seek(&ours, 60);
    }

    #[test]
    fn random_access_is_frame_exact() {
        let Some(d) = dir() else { return eprintln!("FFmpeg missing: test skipped") };
        let path = d.join("rampe.mp4");
        // 80 frames, a keyframe every 25, B-frames: the hard case for seeking.
        ffmpeg(&["-f", "lavfi", "-i", "color=c=black:s=64x48:r=30,format=gray,geq=lum='16+3*N'", "-c:v", "libx264", "-qp", "0", "-frames:v", "80", "-g", "25", "-bf", "2", "-pix_fmt", "yuv420p", path.to_str().unwrap()]);
        let opened = open(&path, 48_000, 2, FrameRate::FPS_30).unwrap();
        let info = opened.info.video.clone().unwrap();
        assert_eq!((info.width, info.height, info.frame_rate), (64, 48, FrameRate::FPS_30));
        assert_eq!(info.frame_count(), 80);
        assert!(opened.sounds.is_empty());
        let video = FfmpegVideo::new(&path, info);
        for n in [0, 1, 2, 3, 60, 61, 59, 24, 25, 26, 79, 10, 78, 5, 70] {
            assert_eq!(ramp_index(&video.frame(n)), n, "frame {n}");
        }
        // Past the end: the last frame.
        assert_eq!(ramp_index(&video.frame(500)), 79);
        // Forward playback: a single decoding process.
        let before = video.spawns();
        for n in 20..50 {
            assert_eq!(ramp_index(&video.frame(n)), n);
        }
        assert!(video.spawns() <= before + 1, "{} spawns", video.spawns() - before);
        // Two places in the same file read alternately (crossfade between two pieces of a clip):
        // one decoder each, not one launch per frame.
        let before = video.spawns();
        for k in 0..20 {
            assert_eq!(ramp_index(&video.frame(50 + k)), 50 + k);
            assert_eq!(ramp_index(&video.frame(5 + k)), 5 + k);
        }
        assert!(video.spawns() <= before + 2, "{} spawns", video.spawns() - before);
        // Thumbnail: separate decode, shrunk to the requested size.
        let thumb = video.thumbnail(33, 16, 12);
        assert_eq!(thumb.size(), (16, 12));
        assert_eq!(ramp_index(&thumb), 33);
    }

    /// Largest and mean difference between two pictures of the same size (0 to 1).
    fn difference(a: &Frame, b: &Frame) -> (f32, f32) {
        assert_eq!(a.size(), b.size());
        let d: Vec<f32> = a.pixels().iter().zip(b.pixels()).map(|(a, b)| (a.r - b.r).abs().max((a.g - b.g).abs()).max((a.b - b.b).abs())).collect();
        (d.iter().fold(0.0, |m: f32, d| m.max(*d)), d.iter().sum::<f32>() / d.len() as f32)
    }

    /// How much brighter `b` is than `a` on average, for the channel where it is the most.
    fn shift(a: &Frame, b: &Frame) -> f32 {
        let sum = |f: &Frame| f.pixels().iter().fold([0.0f64; 3], |s, p| [s[0] + f64::from(p.r), s[1] + f64::from(p.g), s[2] + f64::from(p.b)]);
        let (sa, sb) = (sum(a), sum(b));
        (0..3).map(|i| ((sb[i] - sa[i]) / a.pixels().len() as f64).abs()).fold(0.0, f64::max) as f32
    }

    /// Half a level out of 255.
    const HALF: f32 = 0.5 / 255.0;

    /// A picture with colors and gradients, that moves without noise.
    const PICTURE: &str = "gradients=s=640x360:r=30:d=2:c0=0x20408a:c1=0xe0a030:c2=0x30a060:c3=0xb03060:nb_colors=4:speed=0.05:seed=7";

    #[test]
    fn a_proxy_gives_the_frames_and_the_colors_of_its_video() {
        let Some(d) = dir() else { return };
        for (name, args) in [
            ("sd", vec!["-c:v", "libx264", "-crf", "8", "-pix_fmt", "yuv420p"]),
            ("bt709", vec!["-vf", "scale=out_color_matrix=bt709:out_range=tv,setparams=colorspace=bt709:color_primaries=bt709:color_trc=bt709", "-c:v", "libx264", "-crf", "8", "-pix_fmt", "yuv420p"]),
            ("bt2020", vec!["-vf", "scale=out_color_matrix=bt2020:out_range=tv,setparams=colorspace=bt2020nc:color_primaries=bt2020:color_trc=arib-std-b67", "-c:v", "libx265", "-crf", "8", "-pix_fmt", "yuv420p10le", "-x265-params", "log-level=error"]),
        ] {
            let path = d.join(format!("couleurs-{name}.mp4"));
            let mut all = vec!["-f", "lavfi", "-i", PICTURE];
            all.extend(args);
            all.push(path.to_str().unwrap());
            ffmpeg(&all);
            let info = probe(&path).unwrap().video.unwrap();
            let to = d.join(format!("{name}.{}", proxy::EXTENSION));
            let made = proxy::make(&path, &info, &to, |_| {}, || proxy::Pace::Go).unwrap().expect("made");
            assert!(made.is_complete());
            assert_eq!(made.frames(), info.frame_count());
            let video = FfmpegVideo::new(&path, info.clone());
            for n in [0, 17, 59] {
                let (original, copy) = (video.frame(n), made.frame(n).unwrap());
                let (most, mean) = difference(&original, &copy);
                assert!(most < 0.05 && mean < 0.008 && shift(&original, &copy) < 2.0 * HALF, "{name}, frame {n}: {most} at most, {mean} on average, {} shifted", shift(&original, &copy));
            }
            // Read smaller, the picture it would be once reduced.
            let whole = made.frame(17).unwrap();
            for by in [2, 4, 8] {
                let (w, h) = (whole.width() / by, whole.height() / by);
                let (small, reduced) = (made.frame_for(17, (w, h)).unwrap(), whole.downscale(w, h));
                let (most, mean) = difference(&small, &reduced);
                assert!(small.size() == (w, h) && most < 0.05 && mean < 0.004 && shift(&small, &reduced) < HALF, "{name}, {by} times smaller: {most} at most, {mean} on average, {} shifted", shift(&small, &reduced));
                assert_eq!(made.frame_for(17, (w + 1, h)).unwrap().size(), if by == 2 { whole.size() } else { (w * 2, h * 2) });
            }
            // Neither darker nor brighter than what went into the file (whose encoding, made by
            // FFmpeg, is itself off by half a level).
            let still = d.join("couleurs.png");
            ffmpeg(&["-f", "lavfi", "-i", PICTURE, "-frames:v", "1", still.to_str().unwrap()]);
            let source = open(&still, 48_000, 2, FrameRate::FPS_30).unwrap().video.unwrap().frame(0);
            assert!(shift(&source, &video.frame(0)) < 2.0 * HALF, "{name}: {}", shift(&source, &video.frame(0)));
            // Past the end, the last frame; opened again, the same.
            assert!(made.frame(500).is_some());
            assert_eq!(Proxy::open(&to, &info).unwrap().frames(), info.frame_count());
        }
    }

    /// Every layout of samples the engine turns into RGB itself gives the colors FFmpeg would.
    #[test]
    fn the_samples_of_a_file_give_its_colors() {
        let Some(d) = dir() else { return };
        let t = tools().unwrap();
        for (pix, tags, encoder) in [
            ("yuv420p", "", "ffv1"),
            ("yuv420p", "bt709", "ffv1"),
            ("yuv420p", "bt2020nc", "ffv1"),
            ("yuv422p", "bt709", "ffv1"),
            ("yuv444p", "smpte170m", "ffv1"),
            ("yuv420p10le", "bt2020nc", "ffv1"),
            ("yuv422p10le", "bt709", "ffv1"),
            ("yuv444p12le", "bt709", "ffv1"),
            ("yuvj420p", "bt709", "libx264"),
        ] {
            let name = format!("echantillons-{pix}-{tags}");
            let path = d.join(format!("{name}.mkv"));
            let range = if pix.starts_with("yuvj") { "pc" } else { "tv" };
            let matrix = if tags.is_empty() { "bt601" } else { tags.trim_end_matches("nc") };
            let mut filter = format!("scale=out_color_matrix={matrix}:out_range={range},format={pix}");
            if !tags.is_empty() {
                filter += &format!(",setparams=colorspace={tags}:range={range}");
            }
            ffmpeg(&["-f", "lavfi", "-i", PICTURE, "-frames:v", "12", "-vf", &filter, "-c:v", encoder, "-qp", "0", path.to_str().unwrap()]);
            let info = probe(&path).unwrap().video.unwrap();
            let layout = info.layout().unwrap_or_else(|| panic!("{name}: read through FFmpeg, {info:?}"));
            assert_eq!((layout.full, layout.bits), (range == "pc", if pix.contains("10") { 10 } else if pix.contains("12") { 12 } else { 8 }), "{name}");
            let info_bits = layout.bits;
            let video = FfmpegVideo::new(&path, info);
            let ours = video.frame(7);
            // FFmpeg's own, over 8 or 10 bits: it darkens what it turns into 16.
            let deep = info_bits > 8;
            let out = tools::command(&t.ffmpeg).args(["-v", "error", "-i"]).arg(&path).args(["-vf", "select=eq(n\\,7),scale=flags=bicubic+accurate_rnd+full_chroma_int", "-frames:v", "1", "-pix_fmt", if deep { "x2rgb10le" } else { "rgba" }, "-f", "rawvideo", "-"]).output().unwrap();
            let theirs = if deep { Frame::from_x2rgb10(640, 360, &out.stdout) } else { Frame::from_rgba8(640, 360, &out.stdout) };
            let (most, mean) = difference(&theirs, &ours);
            assert!(most < 0.02 && mean < 0.003 && shift(&theirs, &ours) < HALF, "{name}: {most} at most, {mean} on average, {} shifted", shift(&theirs, &ours));
            // Read smaller, the same picture smaller.
            let small = video.frame_for(9, (320, 180), false);
            assert_eq!(small.size(), (320, 180));
            let (most, mean) = difference(&small, &video.frame(9).downscale(320, 180));
            assert!(most < 0.03 && mean < 0.005, "{name}, reduced: {most} at most, {mean} on average");
        }
    }

    #[test]
    fn images_keep_their_exact_colors() {
        let Some(d) = dir() else { return };
        // Every level of 8 bits, then of 16 bits by steps of 257: the same colors.
        for (name, format) in [("niveaux-8.png", "rgb24"), ("niveaux-16.png", "rgb48be")] {
            let path = d.join(name);
            let wide = if format == "rgb24" { "format=gbrp,geq=r=X:g=255-X:b=X/2" } else { "format=gbrp16le,geq=r=X*257:g=(255-X)*257:b=floor(X/2)*257" };
            ffmpeg(&["-f", "lavfi", "-i", &format!("color=c=black:s=256x4,{wide}"), "-frames:v", "1", "-pix_fmt", format, path.to_str().unwrap()]);
            let image = open(&path, 48_000, 2, FrameRate::FPS_30).unwrap().video.unwrap().frame(0);
            for x in 0..256 {
                let p = image.pixels()[x];
                let level = |v: f32| v * 255.0;
                let off = (level(p.r) - x as f32).abs().max((level(p.g) - (255 - x) as f32).abs()).max((level(p.b) - (x / 2) as f32).abs());
                assert!(off < 0.001 && p.a == 1.0, "{name}, level {x}: {p:?}");
            }
        }
    }

    /// Timings, on the file `RUSTYVEG_TIMED` (a heavy video): to run by hand.
    #[test]
    #[ignore = "measures, on a file to give"]
    fn timings() {
        use std::time::Instant;
        let Some(path) = std::env::var_os("RUSTYVEG_TIMED").map(PathBuf::from) else { return };
        let info = probe(&path).unwrap().video.unwrap();
        let to = dir().unwrap().join(format!("timed.{}", proxy::EXTENSION));
        let ms = |t: Instant| t.elapsed().as_secs_f64() * 1000.0;
        let t = Instant::now();
        let proxy = proxy::make(&path, &info, &to, |_| {}, || proxy::Pace::Go).unwrap().unwrap();
        let n = proxy.frames();
        println!("{}x{} at {} fps: proxy {:?} made at {:.0} fps, {:.1} MB/s of video", info.width, info.height, info.frame_rate.fps(), proxy.size(), n as f64 / ms(t) * 1000.0, std::fs::metadata(&to).unwrap().len() as f64 / 1e6 / (n as f64 / info.frame_rate.fps()));
        let t = Instant::now();
        for k in 0..60 {
            proxy.frame(k * 7919 % n).unwrap();
        }
        println!("proxy, frames in any order, one thread: {:.1} ms", ms(t) / 60.0);
        for by in [2, 4, 8] {
            let (t, (w, h)) = (Instant::now(), proxy.size());
            for k in 0..60 {
                proxy.frame_for(k * 7919 % n, (w / by, h / by)).unwrap();
            }
            println!("the same, {by} times smaller: {:.1} ms", ms(t) / 60.0);
        }
        let (whole, half) = ((info.width, info.height), (info.width / 2, info.height / 2));
        for (name, size) in [("full size", whole), ("reduced", half)] {
            let video = FfmpegVideo::new(&path, info.clone());
            let t = Instant::now();
            video.picture_for(n / 2, size, false);
            let jump = ms(t);
            let t = Instant::now();
            for k in 1..=60 {
                video.picture_for(n / 2 + k, size, false);
            }
            println!("original, {name}: jump {jump:.0} ms, then {:.1} ms per frame", ms(t) / 60.0);
        }
    }

    #[test]
    fn a_proxy_is_exact_and_goes_on_after_an_interruption() {
        let Some(d) = dir() else { return };
        let path = d.join("rampe-proxy.mp4");
        ffmpeg(&["-f", "lavfi", "-i", "color=c=black:s=64x48:r=30000/1001:d=2.5,format=gray,geq=lum='16+3*N'", "-c:v", "libx264", "-qp", "0", "-g", "25", "-bf", "3", "-pix_fmt", "yuv420p", path.to_str().unwrap()]);
        let info = probe(&path).unwrap().video.unwrap();
        let to = d.join(format!("rampe.{}", proxy::EXTENSION));
        // Stopped after 20 frames: they can be read, and nothing has taken the final name.
        let mut left = 21;
        let mut early = None;
        let stopped = proxy::make(&path, &info, &to, |p| early = Some(p), || {
            left -= 1;
            if left == 0 { proxy::Pace::Stop } else { proxy::Pace::Go }
        });
        assert!(stopped.unwrap().is_none() && !to.exists());
        let early = early.unwrap();
        assert_eq!((early.frames(), early.is_complete()), (20, false));
        assert!((early.progress() - 20.0 / 75.0).abs() < 1e-3);
        assert_eq!(early.frame(19).map(|f| ramp_index(&f)), Some(19));
        assert!(early.frame(20).is_none(), "not there yet");
        drop(early);
        // The last frame half written, as when the power goes.
        let part = proxy::part_of(&to);
        let len = std::fs::metadata(&part).unwrap().len();
        std::fs::File::options().write(true).open(&part).unwrap().set_len(len - 5).unwrap();
        let mut asked = 0;
        let made = proxy::make(&path, &info, &to, |p| assert_eq!(p.frames(), 19), || {
            asked += 1;
            proxy::Pace::Go
        });
        let made = made.unwrap().unwrap();
        assert_eq!(asked, 75 - 19 + 1, "only what was missing");
        assert!(to.exists() && !part.exists());
        for n in 0..75 {
            assert_eq!(ramp_index(&made.frame(n).unwrap()), n, "frame {n}");
        }
        // Another file of that name, or another size: not its proxy.
        assert!(Proxy::open(&to, &VideoInfo { width: 128, ..info.clone() }).is_none());
        // Given to the video, it serves where a copy is allowed, without FFmpeg.
        let video = FfmpegVideo::new(&path, info);
        assert!(!video.at_hand(40, (64, 48)));
        video.set_proxy(Some(made));
        assert_eq!(video.copy_size(), Some((64, 48)));
        for n in [70, 3, 40, 39] {
            assert_eq!(ramp_index(&video.frame_for(n, (64, 48), true)), n);
        }
        assert_eq!(video.spawns(), 0);
        assert_eq!(ramp_index(&video.frame_for(40, (64, 48), false)), 40);
        assert_eq!(video.spawns(), 1, "the original");
        assert!(video.at_hand(40, (64, 48)) && video.at_hand(41, (64, 48)) && !video.at_hand(60, (64, 48)));
    }

    #[test]
    fn a_reduced_picture_is_decoded_reduced() {
        let Some(d) = dir() else { return };
        let path = d.join("reduite.mp4");
        ffmpeg(&["-f", "lavfi", "-i", PICTURE, "-c:v", "libx264", "-crf", "8", "-pix_fmt", "yuv420p", path.to_str().unwrap()]);
        let video = FfmpegVideo::new(&path, probe(&path).unwrap().video.unwrap());
        assert_eq!(video.frame_for(5, (320, 180), false).size(), (320, 180));
        assert_eq!(video.frame_for(30, (321, 180), false).size(), (640, 360), "never smaller than asked");
        assert_eq!(video.frame_for(45, (100, 50), false).size(), (160, 90));
        // A larger one already decoded serves only where speed comes first; a smaller one, never.
        assert_eq!(video.frame_for(30, (320, 180), true).size(), (640, 360));
        assert_eq!(video.frame_for(30, (320, 180), false).size(), (320, 180));
        assert_eq!(video.frame(5).size(), (640, 360));
        let (most, mean) = difference(&video.frame_for(20, (320, 180), false), &video.frame(20).downscale(320, 180));
        assert!(most < 0.03 && mean < 0.006 && shift(&video.frame_for(21, (320, 180), false), &video.frame(21).downscale(320, 180)) < HALF, "{most} at most, {mean} on average");
    }

    #[test]
    fn proxies_are_for_videos_that_need_them() {
        let info = |w, h, fps, codec: &str| VideoInfo { width: w, height: h, frame_rate: FrameRate::new(fps, 1), duration: Some(Time::from_seconds(10.0)), still: false, codec: codec.into(), transfer: String::new(), primaries: String::new(), matrix: String::new(), full_range: false, pix_fmt: "yuv420p".into(), bits: 8, stored: (w, h), woven: None, series: None, before: Vec::new(), lead: 0 };
        for (i, size, heavy) in [
            (info(3840, 2160, 30, "h264"), (1920, 1080), true),
            (info(2160, 3840, 30, "h264"), (1080, 1920), true),
            (info(7680, 4320, 24, "hevc"), (1920, 1080), true),
            (info(1920, 1080, 60, "h264"), (960, 540), false),
            (info(1920, 1080, 30, "hevc"), (960, 540), true),
            (info(1280, 720, 1000, "h264"), (1280, 720), true),
            (info(1366, 768, 30, "h264"), (683, 384), false),
            (info(640, 480, 25, "hevc"), (640, 480), false),
        ] {
            assert_eq!((proxy::size_for(&i), proxy::heavy(&i)), (size, heavy), "{i:?}");
            assert!(proxy::suits(&i));
        }
        assert!(!proxy::suits(&VideoInfo { still: true, ..info(64, 64, 30, "png") }));
        assert!(!proxy::suits(&VideoInfo { pix_fmt: "yuva444p10le".into(), ..info(64, 64, 30, "prores") }));
    }

    #[test]
    fn audio_is_resampled_to_the_project() {
        let Some(d) = dir() else { return };
        let path = d.join("tonalite.m4a");
        ffmpeg(&["-f", "lavfi", "-i", "sine=frequency=1000:sample_rate=44100:duration=1", "-c:a", "aac", "-b:a", "192k", path.to_str().unwrap()]);
        let opened = open(&path, 48_000, 2, FrameRate::FPS_30).unwrap();
        assert!(opened.video.is_none());
        let audio = opened.sounds[0].audio.clone();
        let d = audio.duration().unwrap().seconds();
        assert!((d - 1.0).abs() < 0.03, "length {d}");
        // A mono sound stays mono (the engine plays it on every channel), at its own level: a sine
        // of amplitude 1/8 (FFmpeg's).
        assert_eq!(audio.channels(), 1);
        let mut buf = AudioBuffer::new(1, 24_000);
        audio.read(12_000, &mut buf);
        let rms = buf.rms();
        assert!((rms - 0.125 / 2f32.sqrt()).abs() < 0.005, "rms {rms}");
    }

    /// A sound of another pitch for each speaker, in the files of each format: read again, each one is where it was.
    #[test]
    fn each_speaker_of_a_home_cinema_has_its_own_sound_in_every_format() {
        let Some(d) = dir() else { return };
        const RATE: u32 = 48_000;
        // The low one is under what its speaker keeps in the formats that shorten it.
        let pitch = [500.0, 900.0, 1300.0, 60.0, 2100.0, 2900.0f32];
        let tone = |ch: usize, i: i64| (std::f32::consts::TAU * pitch[ch] * i as f32 / RATE as f32).sin() * 0.25;
        let mut six = AudioBuffer::new(6, 2 * RATE as usize);
        for ch in 0..6 {
            six.channel_mut(ch).iter_mut().enumerate().for_each(|(i, s)| *s = tone(ch, i as i64));
        }
        let sound = Mix::record(RATE, 6, |write| write(&six)).unwrap();
        let films = |codec: VideoCodec, ac3: bool| EncodeOptions { codec, ac3, fast: false, ..Default::default() };
        let films = [("aac.mp4", films(VideoCodec::H264, false)), ("ac3.mp4", films(VideoCodec::H264, true)), ("opus.webm", films(VideoCodec::WebM, false)), ("pcm.mov", films(VideoCodec::DnxHr, false))];
        let mut made: Vec<PathBuf> = Vec::new();
        for (name, opts) in &films {
            let to = d.join(format!("six-{name}"));
            let mut enc = Encoder::start(&to, 256, 144, FrameRate::FPS_25, vec![Track::only(sound.clone())], opts).unwrap();
            for _ in 0..50 {
                enc.write_frame(&Frame::filled(256, 144, Rgba::rgb(0.2, 0.3, 0.4))).unwrap();
            }
            enc.finish().unwrap();
            made.push(to);
        }
        for (name, codec) in [("wav.wav", convert::SoundCodec::Wav), ("flac.flac", convert::SoundCodec::Flac), ("aac.m4a", convert::SoundCodec::Aac)] {
            let to = d.join(format!("six-{name}"));
            convert::write_sound(&sound, &Default::default(), &to, codec, 320, &mut |_| true).unwrap();
            made.push(to);
        }
        for path in &made {
            let audio = open(path, RATE, 6, FrameRate::FPS_25).unwrap().sounds[0].audio.clone();
            assert_eq!(audio.channels(), 6, "{}", path.display());
            let mut back = AudioBuffer::new(6, RATE as usize / 2);
            audio.read(i64::from(RATE / 2), &mut back);
            for ch in 0..6 {
                // How much of each pitch this speaker has.
                let heard = pitch.map(|f| {
                    let (mut re, mut im) = (0.0f64, 0.0f64);
                    for (i, s) in back.channel(ch).iter().enumerate() {
                        let a = std::f64::consts::TAU * f64::from(f) * i as f64 / f64::from(RATE);
                        re += f64::from(*s) * a.cos();
                        im += f64::from(*s) * a.sin();
                    }
                    2.0 * re.hypot(im) / back.frames() as f64
                });
                for (other, level) in heard.iter().enumerate() {
                    let wanted = if other == ch { 0.25 } else { 0.0 };
                    assert!((level - wanted).abs() < 0.02, "{}: speaker {ch}: {heard:?}", path.display());
                }
            }
        }
    }

    /// When the beeps of a sound start (seconds).
    fn beeps(src: &dyn rveg_audio::AudioSource) -> Vec<f64> {
        let mut all = AudioBuffer::new(src.channels(), (src.duration().unwrap().seconds() * 48_000.0) as usize);
        src.read(0, &mut all);
        let (mut found, mut last) = (Vec::new(), f64::MIN);
        for (i, _) in all.channel(0).iter().enumerate().filter(|(_, s)| s.abs() > 0.1) {
            let t = i as f64 / 48_000.0;
            if t - last > 0.1 {
                found.push(t);
            }
            last = t;
        }
        found
    }

    #[test]
    fn every_sound_of_a_recording_is_read_and_the_mix_is_known() {
        let Some(d) = dir() else { return };
        // As OBS records them: everything, then the game, the microphone and nothing at all.
        let path = d.join("obs.mkv");
        let game = "aevalsrc='0.5*sin(2*PI*(200+80*t)*t)*(0.3+0.7*lt(mod(t,1),0.4))|0.4*sin(2*PI*310*t)':s=48000:d=6";
        let mic = "aevalsrc='0.3*sin(2*PI*700*t)*lt(mod(t,2),0.8)|0.3*sin(2*PI*700*t)*lt(mod(t,2),0.8)':s=48000:d=6";
        ffmpeg(&[
            "-f", "lavfi", "-i", "color=c=gray:s=64x48:r=30:d=6", "-f", "lavfi", "-i", game, "-f", "lavfi", "-i", mic, "-f", "lavfi", "-i", "anullsrc=r=48000:cl=stereo:d=6",
            "-filter_complex", "[1:a]asplit[g][g2];[2:a]asplit[m][m2];[g2][m2]amix=inputs=2:normalize=0[all]", "-map", "0:v", "-map", "[all]", "-map", "[g]", "-map", "[m]", "-map", "3:a",
            "-metadata:s:a:0", "title=Track1", "-metadata:s:a:1", "title=Game", "-metadata:s:a:2", "title=Mic", "-metadata:s:a:3", "title=Track4", "-c:v", "libx264", "-c:a", "aac", "-b:a", "160k", path.to_str().unwrap(),
        ]);
        let opened = open(&path, 48_000, 2, FrameRate::FPS_30).unwrap();
        let found: Vec<_> = opened.sounds.iter().map(|s| (s.name.as_str(), s.aside)).collect();
        assert_eq!(found, [("", Some(rveg_audio::Aside::Mix)), ("Game", None), ("Mic", None), ("", Some(rveg_audio::Aside::Silent))]);
        assert_eq!(opened.warning, None);
        assert_eq!(beeps(opened.sounds[2].audio.as_ref()).iter().map(|t| t.round()).collect::<Vec<_>>(), [0.0, 2.0, 4.0]);
        let likely: Vec<usize> = likely_sounds(&path, &opened.info.audio).iter().map(|t| t.index).collect();
        assert_eq!(likely, [1, 2], "known before the file is open");
        // A file with one sound: no name, nothing left aside.
        let alone = d.join("alone.mkv");
        ffmpeg(&["-i", path.to_str().unwrap(), "-map", "0:a:2", "-c", "copy", alone.to_str().unwrap()]);
        let sounds = open(&alone, 48_000, 2, FrameRate::FPS_30).unwrap().sounds;
        assert_eq!((sounds.len(), sounds[0].name.as_str(), sounds[0].aside), (1, "", None));
    }

    #[test]
    fn a_sound_that_starts_after_the_picture_stays_in_time() {
        let Some(d) = dir() else { return };
        // A beep every second of the picture; the sound was recorded half a second later.
        let path = d.join("late.mkv");
        ffmpeg(&[
            "-f", "lavfi", "-i", "color=c=gray:s=64x48:r=30:d=4", "-itsoffset", "0.5", "-f", "lavfi", "-i", "aevalsrc='0.5*sin(2*PI*1000*t)*lt(mod(t+0.5,1),0.05)':s=48000:d=3.5",
            "-map", "0:v", "-map", "1:a", "-c:v", "libx264", "-c:a", "aac", path.to_str().unwrap(),
        ]);
        let sounds = open(&path, 48_000, 2, FrameRate::FPS_30).unwrap().sounds;
        let found = beeps(sounds[0].audio.as_ref());
        assert_eq!(found.len(), 3, "{found:?}");
        assert!(found.iter().zip([1.0, 2.0, 3.0]).all(|(a, b)| (a - b).abs() < 0.003), "{found:?}");
    }

    #[test]
    fn a_film_in_two_languages_brings_one() {
        let Some(d) = dir() else { return };
        let path = d.join("film.mkv");
        ffmpeg(&[
            "-f", "lavfi", "-i", "sine=frequency=300:duration=2", "-f", "lavfi", "-i", "sine=frequency=500:duration=2", "-map", "0:a", "-map", "1:a",
            "-metadata:s:a:0", "language=eng", "-metadata:s:a:1", "language=fre", "-c:a", "aac", path.to_str().unwrap(),
        ]);
        let sounds = open(&path, 48_000, 2, FrameRate::FPS_30).unwrap().sounds;
        let found: Vec<_> = sounds.iter().map(|s| (s.name.as_str(), s.aside)).collect();
        assert_eq!(found, [("ENG", None), ("FRE", Some(rveg_audio::Aside::Language))]);
        assert_eq!(likely_sounds(&path, &probe(&path).unwrap().audio).len(), 1);
    }

    #[test]
    fn a_photo_is_written_as_it_is() {
        use crate::convert::{PhotoKind, write_photo};
        let Some(d) = dir() else { return };
        // Fine stripes of two colors as light as each other, in a picture of odd size.
        let (w, h) = (33u32, 17u32);
        let rgb: Vec<u8> = (0..w * h).flat_map(|i| if i % w % 2 == 0 { [200, 40, 40] } else { [20, 110, 60] }).collect();
        for (file, kind, near) in [("written.png", PhotoKind::Png, 0.001), ("written.jpg", PhotoKind::Jpeg, 0.06)] {
            let path = d.join(file);
            write_photo(&rgb, (w, h), &path, kind).unwrap();
            let read = open(&path, 48_000, 2, FrameRate::FPS_30).unwrap().video.unwrap().frame(0);
            assert_eq!(read.size(), (w, h), "{file}");
            let off = rgb.chunks_exact(3).zip(read.pixels()).map(|(a, b)| (f32::from(a[0]) / 255.0 - b.r).abs().max((f32::from(a[1]) / 255.0 - b.g).abs())).fold(0.0, f32::max);
            assert!(off < near, "{file}: {off}");
        }
        // Refused, the file that was there is left as it was.
        let path = d.join("written.png");
        let before = std::fs::read(&path).unwrap();
        assert!(write_photo(&rgb[3..], (w, h), &path, PhotoKind::Png).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), before);
    }

    #[test]
    fn photos_are_read_no_larger_than_needed() {
        let Some(d) = dir() else { return };
        let file = d.join("photo.png");
        ffmpeg(&["-f", "lavfi", "-i", "testsrc2=s=480x320", "-frames:v", "1", file.to_str().unwrap()]);
        let photo = open(&file, 48_000, 2, FrameRate::FPS_30).unwrap().video.unwrap();
        let whole = photo.frame(0);
        // Twice, four and eight times smaller, never under what is asked.
        for (asked, given) in [((480, 320), (480, 320)), ((241, 100), (480, 320)), ((240, 160), (240, 160)), ((100, 70), (120, 80)), ((8, 8), (60, 40)), ((900, 600), (480, 320))] {
            assert_eq!((photo.read_size(asked), photo.frame_for(0, asked, false).size()), (given, given), "{asked:?}");
        }
        let small = photo.frame_for(0, (120, 80), false);
        assert!(small == whole.downscale(120, 80));
        // The same pixels each time, not a copy.
        assert_eq!(small.shared().0, photo.frame_for(9, (120, 80), false).shared().0);
        assert_eq!(whole.shared().0, photo.frame(3).shared().0);
    }

    #[test]
    fn a_smaller_picture_is_the_same_whatever_was_read_before() {
        let Some(d) = dir() else { return };
        let path = d.join("smaller.mp4");
        ffmpeg(&["-f", "lavfi", "-i", "testsrc2=s=320x240:r=30", "-frames:v", "40", "-c:v", "libx264", "-crf", "12", "-pix_fmt", "yuv420p", path.to_str().unwrap()]);
        let read = || open(&path, 48_000, 2, FrameRate::FPS_30).unwrap().video.unwrap();
        let (fresh, used) = (read(), read());
        let small = fresh.frame_for(12, (160, 120), false);
        assert_eq!((used.frame(12).size(), small.size()), ((320, 240), (160, 120)));
        assert!(used.frame_for(12, (160, 120), false) == small, "the whole picture had been read");
        assert!(!read().at_hand(12, (160, 120)) && used.at_hand(12, (160, 120)));
        // Where speed comes first, what is there will do.
        let (fresh, quick) = (read(), read());
        quick.frame(20);
        assert_eq!((quick.frame_for(20, (160, 120), true).size(), fresh.frame_for(20, (160, 120), true).size()), ((320, 240), (160, 120)));
    }

    #[test]
    fn a_picture_is_made_small_for_a_project() {
        let Some(d) = dir() else { return };
        let path = d.join("a flare.png");
        // Red, half transparent: over black, half as bright.
        ffmpeg(&["-f", "lavfi", "-i", "color=c=red@0.5:s=900x300,format=rgba", "-frames:v", "1", path.to_str().unwrap()]);
        let small = d.join("small.png");
        std::fs::write(&small, texture(&path, 512).unwrap()).unwrap();
        let info = probe(&small).unwrap().video.unwrap();
        assert!((info.width, info.height) == (512, 171) || (info.width, info.height) == (512, 170), "{} {}", info.width, info.height);
        let back = open(&small, 48_000, 2, FrameRate::FPS_25).unwrap().video.unwrap().frame(0).get(200, 80);
        assert!((back.r - 0.5).abs() < 0.02 && back.g < 0.02 && back.a > 0.99, "{back:?}");
        // One already small stays as it is.
        std::fs::write(&small, texture(&small, 512).unwrap()).unwrap();
        assert_eq!(probe(&small).unwrap().video.unwrap().width, 512);
        assert!(texture(&d.join("none.png"), 512).is_err());
    }

    #[test]
    fn still_images_keep_transparency() {
        let Some(d) = dir() else { return };
        let path = d.join("calque.png");
        ffmpeg(&["-f", "lavfi", "-i", "color=c=red@0.5:s=40x30,format=rgba", "-frames:v", "1", path.to_str().unwrap()]);
        let opened = open(&path, 48_000, 2, FrameRate::FPS_25).unwrap();
        let v = opened.video.unwrap();
        assert_eq!(v.size(), (40, 30));
        assert_eq!(v.duration(), None);
        let p = v.frame(1234).get(5, 5);
        assert!((p.a - 0.5).abs() < 0.01 && (p.r - 0.5).abs() < 0.01 && p.g < 0.01, "{p:?}");
    }

    #[test]
    fn shots_are_found_in_a_real_file() {
        let Some(d) = dir() else { return };
        let path = d.join("plans.mp4");
        let shots = "testsrc2=s=160x90:r=30:d=1.5[a];mandelbrot=s=160x90:r=30,trim=duration=1[b];smptebars=s=160x90:r=30:d=2[c];[a][b][c]concat=n=3";
        ffmpeg(&["-filter_complex", shots, "-c:v", "libx264", "-pix_fmt", "yuv420p", path.to_str().unwrap()]);
        let info = probe(&path).unwrap().video.unwrap();
        let mut last = 0.0;
        let found = find_shots(&path, &info, |p| {
            last = p;
            true
        });
        assert_eq!(found, Ok(Some(vec![45, 75])));
        assert!(last > 0.8, "{last}");
        assert_eq!(find_shots(&path, &info, |_| false), Ok(None), "stopped");
    }

    #[test]
    fn export_then_reimport() {
        let Some(d) = dir() else { return };
        for (codec, w, h) in [(VideoCodec::H264, 64, 48), (VideoCodec::H264, 63, 47), (VideoCodec::ProRes, 64, 48), (VideoCodec::WebM, 64, 48), (VideoCodec::DnxHr, 256, 120)] {
            let path = d.join(format!("export-{w}.{}", codec.extension()));
            let mut audio = AudioBuffer::new(2, 48_000);
            for (i, s) in audio.channel_mut(0).iter_mut().enumerate() {
                *s = 0.25 * (i as f32 * 440.0 * std::f32::consts::TAU / 48_000.0).sin();
            }
            let opts = EncodeOptions { codec, ..Default::default() };
            let mut enc = Encoder::start(&path, w, h, FrameRate::FPS_30, vec![Track::only(Mix::of(&audio, 48_000).unwrap())], &opts).unwrap();
            for n in 0..30 {
                let g = (16.0 + 6.0 * n as f32) / 255.0;
                enc.write_frame(&Frame::filled(w, h, Rgba::rgb(g, g, g))).unwrap();
            }
            enc.finish().unwrap();
            let info = probe(&path).unwrap();
            let v = info.video.clone().unwrap();
            assert_eq!((v.width, v.height), (w + w % 2, h + h % 2), "{codec:?}");
            assert_eq!(v.frame_count(), 30, "{codec:?}");
            assert_eq!(info.audio.len(), 1);
            let video = FfmpegVideo::new(&path, v);
            let p = video.frame(20).get(10, 10);
            assert!((p.g * 255.0 - 136.0).abs() < 4.0, "{codec:?}: {}", p.g * 255.0);
            let back = open(&path, 48_000, 2, FrameRate::FPS_30).unwrap().sounds[0].audio.clone();
            assert!((back.duration().unwrap() - Time::from_seconds(1.0)).seconds().abs() < 0.05);
        }
    }

    /// A picture that moves, with colors apart: what an encoder must give back.
    fn moving(w: u32, h: u32, n: i64) -> Frame {
        let mut f = Frame::new(w, h);
        for y in 0..h {
            for x in 0..w {
                let (u, v) = ((x as f32 + 6.0 * n as f32) / 90.0, y as f32 / 70.0);
                f.set(x, y, Rgba::rgb(0.45 + 0.25 * u.sin(), 0.45 + 0.25 * v.cos(), 0.45 + 0.2 * (u + v).sin()));
            }
        }
        f
    }

    #[test]
    fn every_encoder_here_gives_the_picture_back() {
        use rveg_video::color::{Hdr, HdrTransfer};
        let Some(d) = dir() else { return };
        let (w, h) = (641, 361);
        let pq = Hdr { transfer: HdrTransfer::Pq, peak: 1000.0 };
        let check = &|codec: VideoCodec, hdr: Option<Hdr>, maker: cards::Maker| {
            let what = format!("{codec:?} {:?} hdr {}", maker.device(), hdr.is_some());
            let path = d.join(format!("card-{codec:?}-{:?}-{}.{}", maker.device(), hdr.is_some(), codec.extension()));
            let mut enc = Encoder::start_with(maker, &path, w, h, FrameRate::FPS_30, Vec::new(), &EncodeOptions { codec, hdr, ..Default::default() }).unwrap();
            for n in 0..20 {
                enc.write_frame(&moving(w, h, n)).unwrap();
            }
            enc.finish().unwrap_or_else(|e| panic!("{what}: {e}"));
            let v = probe(&path).unwrap().video.unwrap();
            // Even sizes, where the colors are halved both ways.
            assert_eq!((v.width, v.height, v.frame_count()), (642, if codec.grades().is_empty() { 362 } else { 361 }, 20), "{what}");
            assert_eq!(v.deep(), hdr.is_some() || matches!(codec, VideoCodec::Av1 | VideoCodec::ProRes | VideoCodec::DnxHr), "{what}");
            let tags = if hdr.is_some() { ("smpte2084", "bt2020") } else { ("bt709", "bt709") };
            assert_eq!((v.transfer.as_str(), v.primaries.as_str(), v.full_range), (tags.0, tags.1, false), "{what}");
            let film = FfmpegVideo::new(&path, v);
            for n in [0, 7, 19] {
                let (got, want) = (film.frame(n), moving(w, h, n));
                let mut off = 0.0;
                for (y, x) in (0..h).flat_map(|y| (0..w).map(move |x| (y, x))) {
                    let (a, b) = (got.get(x, y), want.get(x, y));
                    // The file holds the HDR signal; the project it returns to decodes it.
                    let b = hdr.map_or([b.r, b.g, b.b], |h| h.encode([b.r, b.g, b.b]));
                    off += (a.r - b[0]).abs() + (a.g - b[1]).abs() + (a.b - b[2]).abs();
                }
                let off = off / (3 * w * h) as f32;
                assert!(off < 0.006, "{what}, frame {n}: {off} off on average");
            }
            what
        };
        let tested: Vec<String> = std::thread::scope(|s| {
            let all = VideoCodec::ALL.into_iter().filter(|c| *c != VideoCodec::Pictures).map(|codec| {
                s.spawn(move || {
                    let outputs = [None, Some(pq)].into_iter().filter(|h| h.is_none() || codec.supports_hdr());
                    outputs.flat_map(|hdr| cards::encoders(codec, hdr.is_some(), (1920, 1080), true, &|| false).into_iter().map(move |m| check(codec, hdr, m))).collect::<Vec<_>>()
                })
            });
            all.collect::<Vec<_>>().into_iter().flat_map(|t| t.join().expect("an encoder failed")).collect()
        });
        eprintln!("{}", tested.join("\n"));
        assert!(tested.len() >= 4, "{tested:?}");
    }

    #[test]
    fn a_format_to_go_on_editing_has_the_grade_and_the_weight_it_says() {
        let Some(d) = dir() else { return };
        let (w, h) = (640, 360);
        // Grain, for a weight like that of a film.
        let mut seed = 3u32;
        let frames: Vec<Frame> = (0..12)
            .map(|n| {
                let mut f = moving(w, h, n);
                for p in f.pixels_mut() {
                    seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                    let v = ((seed >> 16) as f32 / 65535.0 - 0.5) * 0.12;
                    (p.r, p.g, p.b) = (p.r + v, p.g + v, p.b + v);
                }
                f
            })
            .collect();
        let of = |codec: VideoCodec, grade: Grade| {
            let path = d.join(format!("grade-{codec:?}-{grade:?}.mov"));
            let opts = EncodeOptions { codec, grade, ..Default::default() };
            let mut enc = Encoder::start(&path, w, h, FrameRate::FPS_30, Vec::new(), &opts).unwrap();
            frames.iter().for_each(|f| enc.write_frame(f).unwrap());
            enc.finish().unwrap();
            let v = probe(&path).unwrap().video.unwrap();
            let t = tools().unwrap();
            let said = tools::command(&t.ffprobe).args(["-v", "error", "-show_entries", "stream=profile", "-of", "csv=p=0"]).arg(&path).output().unwrap().stdout;
            let film = FfmpegVideo::new(&path, v.clone());
            let (got, want) = (film.frame(5), &frames[5]);
            let off = got.pixels().iter().zip(want.pixels()).map(|(a, b)| (a.g - b.g).abs()).sum::<f32>() / (w * h) as f32;
            (String::from_utf8_lossy(&said).trim().to_uppercase(), v.pix_fmt, std::fs::metadata(&path).unwrap().len() as f64 / 0.4, off)
        };
        let all: Vec<_> = std::thread::scope(|s| {
            let work: Vec<_> = [VideoCodec::ProRes, VideoCodec::DnxHr].into_iter().flat_map(|c| c.grades().iter().map(move |g| (c, *g))).map(|(c, (g, name))| (c, g, name, s.spawn(move || of(c, g)))).collect();
            work.into_iter().map(|(c, g, name, t)| (c, g, name, t.join().unwrap())).collect()
        });
        for (codec, grade, name, (profile, format, weighs, off)) in &all {
            let what = format!("{codec:?} {name}: {profile}, {format}, {weighs:.0} bytes a second, {off:.4} off");
            eprintln!("{what}");
            let word = match (codec, *name) {
                (VideoCodec::ProRes, "422") => "STANDARD",
                (_, name) => name.trim_start_matches("422 "),
            };
            assert!(profile.ends_with(&word.to_uppercase()), "{what}");
            let layout = match (codec, grade) {
                (_, Grade::Full) => if codec == &VideoCodec::ProRes { "yuv444p12le" } else { "yuv444p10le" },
                (VideoCodec::DnxHr, Grade::Proxy | Grade::Light | Grade::Normal) => "yuv422p",
                _ => "yuv422p10le",
            };
            assert_eq!(format, layout, "{what}");
            let expected = codec.weight(*grade, (w, h), 30.0).unwrap();
            assert!((0.5..1.8).contains(&(weighs / expected)), "{what}: {expected:.0} expected");
            assert!(*off < 0.03, "{what}");
        }
        // Heavier and closer from one to the next.
        assert!(all.windows(2).all(|p| p[0].0 != p[1].0 || p[1].3.2 > p[0].3.2 * 0.99 && p[1].3.3 < p[0].3.3 * 1.01));
        assert_eq!((VideoCodec::H264.weight(Grade::High, (w, h), 30.0), VideoCodec::Pictures.weight(Grade::High, (w, h), 30.0)), (None, None));
        assert_eq!((VideoCodec::ProRes.grade(Grade::Proxy, false, true), VideoCodec::DnxHr.grade(Grade::Proxy, true, false), VideoCodec::Pictures.grade(Grade::Light, false, false)), (Grade::Full, Grade::High, Grade::High));
    }

    #[test]
    fn lossless_keeps_every_sample() {
        let Some(d) = dir() else { return };
        let path = d.join("lossless.mp4");
        let mut enc = Encoder::start(&path, 66, 50, FrameRate::FPS_30, Vec::new(), &EncodeOptions { crf: 0, ..Default::default() }).unwrap();
        let coded: Vec<Vec<u8>> = (0..5).map(|n| enc.coding().code(&moving(66, 50, n))).collect();
        for c in &coded {
            enc.write(c).unwrap();
        }
        assert!(enc.write(&coded[0][1..]).is_err(), "a frame cut short");
        enc.finish().unwrap();
        let t = tools().unwrap();
        let back = tools::command(&t.ffmpeg).args(["-v", "error", "-i"]).arg(&path).args(["-pix_fmt", "nv12", "-f", "rawvideo", "-"]).output().unwrap().stdout;
        assert!(back == coded.concat(), "{} bytes", back.len());
    }

    /// Gray pictures numbered as those of [`ramp_index`], from `from` on, as files of this kind.
    fn numbered(d: &std::path::Path, name: &str, from: usize, count: usize, more: &[&str]) -> PathBuf {
        std::fs::create_dir_all(d).unwrap();
        let lavfi = "color=c=black:s=64x48:r=25,format=gray,geq=lum='16+3*N'";
        let (from, count) = (from.to_string(), count.to_string());
        // A percent sign of its own is doubled, for FFmpeg.
        let to = PathBuf::from(d.to_str().unwrap().replace('%', "%%")).join(name);
        ffmpeg(&[&["-f", "lavfi", "-i", lavfi, "-frames:v", &count][..], more, &["-start_number", &from, to.to_str().unwrap()]].concat());
        let first = name.replace("%04d", &format!("{:04}", from.parse::<u32>().unwrap())).replace("%d", &from).replace("%%", "%");
        d.join(first)
    }

    fn series(path: &std::path::Path) -> VideoInfo {
        probe_as(path, Reading::pictures(FrameRate::FPS_24)).unwrap().video.unwrap()
    }

    #[test]
    fn numbered_pictures_are_one_video_whatever_their_format() {
        let Some(d) = dir() else { return };
        // A folder with what the patterns and the lists of FFmpeg give a meaning to.
        let d = d.join("suite 100% d'été %03d");
        for (name, from, more) in [("a_%04d.png", 1, &["-pix_fmt", "rgb24"][..]), ("b%d.tif", 8, &["-pix_fmt", "rgb48le"]), ("c.%04d.jpg", 0, &["-q:v", "1", "-pix_fmt", "yuvj420p"]), ("d_%04d.bmp", 995, &[])] {
            let first = numbered(&d, name, from, 30, more);
            assert!(probe(&first).unwrap().video.unwrap().still, "{name}: alone, it is a photo");
            let info = series(&first);
            assert_eq!((info.frame_count(), info.frame_rate, info.still), (30, FrameRate::FPS_24, false), "{name}");
            let video = FfmpegVideo::new(&first, info.clone());
            for n in [0, 1, 2, 12, 29, 5, 28, 40] {
                assert_eq!(ramp_index(&video.frame(n)), n.min(29), "{name}: {n}");
            }
            assert_eq!(video.spawns(), 1, "{name}");
            for n in [0, 7, 29] {
                assert_eq!(ramp_index(&FfmpegVideo::new(&first, info.clone()).thumbnail(n, 16, 12)), n, "{name}: thumbnail {n}");
            }
            // Its picture is that of the file alone.
            let alone = open(&first, 48_000, 2, FrameRate::FPS_24).unwrap().video.unwrap().frame(0);
            assert!(difference(&alone, &video.frame(0)).0 < 1.5 / 255.0, "{name}: {:?}", difference(&alone, &video.frame(0)));
        }
        let first = d.join("a_0001.png");
        let info = series(&first);
        assert_eq!(find_shots(&first, &info, |_| true), Ok(Some(Vec::new())));
        assert!(proxy::suits(&info));
        let to = d.join("a.rvproxy");
        let made = proxy::make(&first, &info, &to, |_| (), || proxy::Pace::Go).unwrap().unwrap();
        assert_eq!((made.frames(), ramp_index(&made.frame(17).unwrap())), (30, 17));
        // Another picture of the series rendered again: it is not its proxy any more.
        let named = proxy::name_for(&first, &info);
        std::fs::write(d.join("a_0020.png"), std::fs::read(d.join("a_0021.png")).unwrap()).unwrap();
        assert!(named.is_some() && proxy::name_for(&first, &info) != named);
    }

    #[test]
    fn a_series_with_missing_and_odd_pictures_keeps_its_time() {
        let Some(d) = dir() else { return };
        let d = d.join("suite trouée");
        let first = numbered(&d, "s_%04d.png", 1, 40, &["-pix_fmt", "rgb24"]);
        let file = |n: usize| d.join(format!("s_{:04}.png", n + 1));
        // Another size, another format, one that is damaged, one that was never written.
        let again = |n: usize, vf: &str, pix: &str| ffmpeg(&["-f", "lavfi", "-i", &format!("color=c=black:s=64x48:d=1,format=gray,geq=lum={},{vf}", 16 + 3 * n), "-frames:v", "1", "-update", "1", "-pix_fmt", pix, file(n).to_str().unwrap()]);
        again(5, "scale=20:30", "rgb24");
        again(7, "null", "gray");
        again(9, "null", "rgba");
        again(11, "scale=640:480", "gray16be");
        let whole = std::fs::read(file(20)).unwrap();
        std::fs::write(file(20), &whole[..whole.len() / 2]).unwrap();
        let seen = |n: i64| if n == 20 { 19 } else { n };
        let info = series(&first);
        assert_eq!((info.frame_count(), info.series.as_ref().unwrap().missing()), (40, 0));
        // Its transparency comes later: it is seen from the start.
        assert!(info.has_alpha() && !proxy::suits(&info));
        let video = FfmpegVideo::new(&first, info);
        for n in 0..40 {
            assert_eq!(ramp_index(&video.frame(n)), seen(n), "{n}");
        }
        assert_eq!(video.spawns(), 1);
        for n in [30, 21, 12, 6] {
            assert_eq!(ramp_index(&video.frame(n)), n);
        }
        // Holes: the picture before them stays.
        for n in [0, 15, 16, 17, 33] {
            std::fs::remove_file(file(n)).unwrap();
        }
        std::fs::write(file(25), b"").unwrap();
        let info = series(&first);
        assert_eq!((info.frame_count(), info.series.as_ref().unwrap().missing()), (40, 6));
        let seen = |n: i64| match n {
            0 => 1,
            15..=17 => 14,
            20 | 25 | 33 => n - 1,
            _ => n,
        };
        for start in [0, 3, 13, 16, 19, 25, 32, 39] {
            let video = FfmpegVideo::new(&first, info.clone());
            for n in start..(start + 6).min(40) {
                assert_eq!(ramp_index(&video.frame(n)), seen(n), "{n} from {start}");
            }
        }
        // None is left.
        (0..40).for_each(|n| drop(std::fs::remove_file(file(n))));
        assert!(probe_as(&first, Reading::pictures(FrameRate::FPS_24)).is_err());
    }

    /// A video whose frames are made of two moments: its first half-picture has the light of number 0, the
    /// second one that of number 1…
    fn woven(d: &std::path::Path, name: &str, size: &str, order: &str, more: &[&str]) -> PathBuf {
        std::fs::create_dir_all(d).unwrap();
        let to = d.join(name);
        let source = format!("color=c=black:s={size}:r=50:d=1.6,format=gray,geq=lum=16+3*N,format=yuv420p,interlace=scan={order}:lowpass=0");
        let mut args = vec!["-f", "lavfi", "-i", &source];
        args.extend(more);
        args.push(to.to_str().unwrap());
        ffmpeg(&args);
        to
    }

    #[test]
    fn each_half_of_an_interlaced_frame_is_a_picture_whatever_the_jump() {
        let Some(d) = dir() else { return };
        let d = d.join("entrelacé");
        let h264 = ["-c:v", "libx264", "-crf", "4", "-g", "12", "-bf", "2", "-flags", "+ildct+ilme"];
        let with = |more: &[&'static str]| -> Vec<&'static str> { h264.iter().copied().chain(more.iter().copied()).collect() };
        let films = [
            (woven(&d, "camera.mts", "320x240", "tff", &with(&["-x264-params", "tff=1"])), Reading::default()),
            (woven(&d, "film.mp4", "320x240", "bff", &with(&["-x264-params", "bff=1"])), Reading::default()),
            (woven(&d, "dvd.mpg", "720x576", "tff", &["-c:v", "mpeg2video", "-q:v", "2", "-g", "12", "-flags", "+ildct+ilme"]), Reading::default()),
            (woven(&d, "tape.avi", "720x576", "bff", &["-c:v", "dvvideo"]), Reading::default()),
            // Nothing says it: it is chosen.
            (woven(&d, "said.mkv", "320x240", "tff", &["-c:v", "ffv1", "-vf", "setfield=prog"]), Reading { fields: Fields::Top, ..Default::default() }),
            (woven(&d, "said too.mkv", "320x240", "bff", &["-c:v", "ffv1", "-vf", "setfield=prog"]), Reading { fields: Fields::Bottom, ..Default::default() }),
        ];
        std::thread::scope(|all| {
            for (path, reading) in &films {
                all.spawn(move || {
                    let info = probe_as(path, *reading).unwrap().video.unwrap();
                    assert!(info.woven.is_some(), "{path:?}");
                    assert_eq!((info.frame_rate, info.file_rate()), (FrameRate::FPS_50, FrameRate::FPS_25), "{path:?}");
                    // (An MPEG program stream only gives an estimate of its length.)
                    let frames = 80;
                    assert!((info.frame_count() - frames).abs() <= 2, "{path:?}: {}", info.frame_count());
                    let video = FfmpegVideo::new(path, info.clone());
                    for n in 0..frames {
                        assert_eq!(ramp_index(&video.frame(n)), n, "{path:?}");
                    }
                    assert_eq!(video.spawns(), 1, "{path:?}");
                    for n in [61, 60, 33, 2, 1, 0, 79, 78, 47] {
                        let there = FfmpegVideo::new(path, info.clone());
                        assert_eq!(ramp_index(&there.frame(n)), n, "{path:?}");
                        assert_eq!(ramp_index(&there.frame((n + 1).min(79))), (n + 1).min(79), "{path:?}");
                        assert_eq!(ramp_index(&video.frame(n)), n, "{path:?}");
                    }
                    // Read as it is written, both moments are in one picture.
                    let whole = probe_as(path, Reading { fields: Fields::Whole, ..Default::default() }).unwrap().video.unwrap();
                    assert_eq!((whole.frame_rate, whole.woven), (FrameRate::FPS_25, None), "{path:?}");
                });
            }
        });
    }

    #[test]
    fn what_moves_in_an_old_tape_has_no_comb_any_more() {
        let Some(d) = dir() else { return };
        let d = d.join("vieille cassette");
        std::fs::create_dir_all(&d).unwrap();
        // A bar that goes fast, filmed at 50 moments a second.
        let make = |name: &str, filter: &str, more: &[&str]| {
            let to = d.join(name);
            let source = format!("color=c=black:s=720x576:r=50:d=4,format=gray,geq=lum='16+219*between(mod(X-12*N\\,720)\\,0\\,90)',format=yuv422p{filter}");
            let mut args = vec!["-f", "lavfi", "-i", &source, "-c:v", "huffyuv"];
            args.extend(more);
            args.push(to.to_str().unwrap());
            ffmpeg(&args);
            to
        };
        let (tape, live, film) = (make("capture.avi", ",interlace=scan=tff:lowpass=0", &[]), make("live.avi", "", &[]), make("film.avi", ",fps=25", &[]));
        // Nothing says it in the file: it is seen.
        let info = probe(&tape).unwrap().video.unwrap();
        assert_eq!((info.woven, info.frame_rate), (Some(Woven::Top), FrameRate::FPS_50));
        assert_eq!(probe(&film).unwrap().video.unwrap().woven, None);
        // The edges of the bar are at the same place on two lines that follow each other.
        let comb = |f: &Frame| {
            let line = |y: u32| -> Vec<f32> { (0..f.width()).map(|x| f.get(x, y).g).collect() };
            (200..300).map(|y| line(y).iter().zip(line(y + 1)).map(|(a, b)| (a - b).abs()).sum::<f32>()).fold(0.0, f32::max)
        };
        let (tape, live) = (FfmpegVideo::new(&tape, info), FfmpegVideo::new(&live, probe(&live).unwrap().video.unwrap()));
        for n in [20, 21, 60, 61] {
            let (ours, true_one) = (tape.frame(n), live.frame(n));
            assert!(comb(&ours) < 2.5, "{n}: {}", comb(&ours));
            assert!(difference(&ours, &true_one).0 < 0.02, "{n}: {:?}", difference(&ours, &true_one));
        }
        let woven = FfmpegVideo::new(tape.path(), probe_as(tape.path(), Reading { fields: Fields::Whole, ..Default::default() }).unwrap().video.unwrap());
        assert!(comb(&woven.frame(10)) > 8.0, "{}", comb(&woven.frame(10)));
    }

    #[test]
    fn pixels_that_are_not_square_give_a_picture_as_it_was_filmed() {
        let Some(d) = dir() else { return };
        let to = d.join("anamorphic.mp4");
        // A round disc, in a film of 16:9 whose picture is written narrower.
        ffmpeg(&["-f", "lavfi", "-i", "color=c=black:s=1024x576:d=0.2,format=gray,geq=lum='16+219*lt(hypot(X-512\\,Y-288)\\,200)',scale=720:576,setsar=64/45", "-c:v", "libx264", "-crf", "8", "-pix_fmt", "yuv420p", to.to_str().unwrap()]);
        let info = probe(&to).unwrap().video.unwrap();
        assert_eq!(((info.width, info.height), info.stored), ((1024, 576), (720, 576)));
        let f = FfmpegVideo::new(&to, info).frame(0);
        assert_eq!((f.width(), f.height()), (1024, 576));
        let lit = |x: u32, y: u32| f.get(x, y).g > 0.5;
        let (wide, tall) = ((0..1024).filter(|x| lit(*x, 288)).count(), (0..576).filter(|y| lit(512, *y)).count());
        assert!(wide.abs_diff(tall) <= 3 && tall.abs_diff(400) <= 3, "{wide}×{tall}");
        // A photo is what its pixels are.
        let photo = d.join("scan.png");
        ffmpeg(&["-f", "lavfi", "-i", "color=c=red:s=200x100,setsar=2/1", "-frames:v", "1", "-update", "1", photo.to_str().unwrap()]);
        let info = probe(&photo).unwrap().video.unwrap();
        assert_eq!((info.width, info.height), (200, 100));
    }

    #[test]
    fn the_light_of_a_render_is_seen_as_its_png() {
        let Some(d) = dir() else { return };
        let d = d.join("rendu");
        std::fs::create_dir_all(&d).unwrap();
        let curve = |v: f32| if v > 0.003_130_8 { 1.055 * v.powf(1.0 / 2.4) - 0.055 } else { 12.92 * v };
        // The green goes from a quarter to more than white, the red is three times as bright as white; half
        // transparent.
        let write = |name: &str, format: &str, half: &str| {
            let (to, raw) = (d.join(name), d.join("light.raw"));
            let planes: &[f32] = if format == "gbrapf32le" { &[0.0, 0.1, 3.0, 0.5] } else { &[0.0, 0.1, 3.0] };
            let frame = |n: usize| planes.iter().enumerate().flat_map(move |(k, v)| [if k == 0 { 0.25 * (n + 1) as f32 } else { *v }; 16 * 8]);
            std::fs::write(&raw, (0..5).flat_map(frame).flat_map(f32::to_le_bytes).collect::<Vec<u8>>()).unwrap();
            ffmpeg(&["-f", "rawvideo", "-pix_fmt", format, "-s", "16x8", "-r", "25", "-i", raw.to_str().unwrap(), "-format", half, "-start_number", "1", to.to_str().unwrap()]);
            d.join(name.replace("%04d", "0001"))
        };
        for (name, format, half) in [("f.%04d.exr", "gbrpf32le", "float"), ("h.%04d.exr", "gbrpf32le", "half"), ("a.%04d.exr", "gbrapf32le", "float"), ("b.%04d.exr", "gbrapf32le", "half")] {
            let first = write(name, format, half);
            let alpha = format == "gbrapf32le";
            let k = if alpha { 0.5 } else { 1.0 };
            let info = series(&first);
            assert_eq!((info.has_alpha(), proxy::suits(&info)), (alpha, !alpha), "{name}: {}", info.pix_fmt);
            let still = open(&first, 48_000, 2, FrameRate::FPS_24).unwrap().video.unwrap();
            assert!(still.is_still());
            let video = FfmpegVideo::new(&first, info.clone());
            for (n, frame) in [(0, still.frame(0)), (0, video.frame(0)), (3, video.frame(3)), (4, FfmpegVideo::new(&first, info.clone()).thumbnail(4, 8, 4))] {
                let p = frame.get(3, 2);
                // (FFmpeg multiplies the light by the alpha when it writes it.)
                let (r, g) = (curve(3.0) * k, curve(0.25 * (n + 1) as f32) * k);
                assert!((p.r - r).abs() < 0.002 && (p.g - g).abs() < 0.002 && p.a == k, "{name} {n}: {p:?}, not {r} {g}");
            }
            if !alpha {
                let made = proxy::make(&first, &info, &d.join("p.rvproxy"), |_| (), || proxy::Pace::Go).unwrap().unwrap();
                let p = made.frame(1).unwrap().get(3, 2);
                assert!((p.g - curve(0.5)).abs() < 0.03 && p.r > 0.95, "{name}: {p:?}");
                std::fs::remove_file(d.join("p.rvproxy")).unwrap_or(());
            }
        }
    }
}
