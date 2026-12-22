//! Media import and export through FFmpeg, **out of process**.
//!
//! Rustyveg doesn't link the FFmpeg libraries: it launches `ffprobe` and `ffmpeg` and exchanges
//! raw frames through pipes. Consequences:
//! - a corrupt file or a crashing decoder can't bring the editor down;
//! - no licensing constraint tied to linking, and FFmpeg is updated separately;
//! - every format FFmpeg can read (MP4, MOV, MKV, AVCHD, images, MP3, FLAC…).

mod audio;
mod encode;
mod jpeg;
mod probe;
pub mod proxy;
mod shots;
mod tools;
mod video;

use std::path::Path;
use std::sync::Arc;

use rveg_audio::AudioSource;
use rveg_core::FrameRate;
use rveg_video::VideoSource;

pub use audio::decode_audio;
pub use encode::{EncodeOptions, Encoder, NO_HDR_H264, VideoCodec};
pub use probe::{AudioInfo, MediaInfo, VideoInfo, probe};
pub use proxy::Proxy;
pub use shots::find_shots;
pub use tools::{NO_FFMPEG, Tools, tools};
pub use video::{FfmpegVideo, StillImage};

/// An open file: its streams ready for the engine.
pub struct Opened {
    pub info: MediaInfo,
    pub video: Option<Arc<dyn VideoSource>>,
    /// The same, for a video decoded by FFmpeg: it can be given a proxy.
    pub decoder: Option<Arc<FfmpegVideo>>,
    pub audio: Option<Arc<dyn AudioSource>>,
        /// Non-blocking problem (unreadable audio track while the picture is readable…).
    pub warning: Option<String>,
}

/// Opens a file: audio is decoded at `sample_rate` / `channels` (the project's), a still
/// image takes the project's frame rate `project_rate`.
pub fn open(path: &Path, sample_rate: u32, channels: usize, project_rate: FrameRate) -> Result<Opened, String> {
    let info = probe(path)?;
    let decoder = info.video.as_ref().filter(|v| !v.still).map(|v| Arc::new(FfmpegVideo::new(path, v.clone())));
    let video: Option<Arc<dyn VideoSource>> = match &info.video {
        Some(v) if v.still => Some(Arc::new(StillImage::load(path, v, project_rate)?)),
        _ => decoder.clone().map(|d| d as Arc<dyn VideoSource>),
    };
    let (audio, warning) = match &info.audio {
        Some(a) => match decode_audio(path, sample_rate, channels, a.channels) {
            Ok(clip) => (Some(Arc::new(clip) as Arc<dyn AudioSource>), None),
            Err(e) if video.is_some() => (None, Some(e)),
            Err(e) => return Err(e),
        },
        None => (None, None),
    };
    Ok(Opened { info, video, decoder, audio, warning })
}

#[cfg(test)]
mod tests {
        //! End-to-end tests: they build real files with FFmpeg (ignored without it).

    use std::path::PathBuf;
    use std::process::Stdio;

    use super::*;
    use rveg_audio::AudioBuffer;
    use rveg_core::Time;
    use rveg_video::{Frame, Rgba};

    fn dir() -> Option<PathBuf> {
        tools()?;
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
        let mut enc = Encoder::start(&ours, 64, 48, FrameRate::FPS_25, None, &EncodeOptions { crf: 0, ..Default::default() }).unwrap();
        for n in 0..60 {
            let g = (16.0 + 3.0 * n as f32) / 255.0;
            enc.write(&Frame::filled(64, 48, Rgba::rgb(g, g, g))).unwrap();
        }
        enc.finish().unwrap();
        check_every_seek(&ours, 60);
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
        let mut enc = Encoder::start(&ours, 64, 48, FrameRate::new(1000, 1), None, &EncodeOptions { crf: 0, ..Default::default() }).unwrap();
        for n in 0..60 {
            let g = (16.0 + 3.0 * n as f32) / 255.0;
            enc.write(&Frame::filled(64, 48, Rgba::rgb(g, g, g))).unwrap();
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
        assert!(opened.audio.is_none());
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
        let video = FfmpegVideo::new(&path, info);
        let half = (video.info().width / 2, video.info().height / 2);
        for (name, size) in [("full size", (video.info().width, video.info().height)), ("reduced", half)] {
            let t = Instant::now();
            video.frame_for(n / 2, size, false);
            let jump = ms(t);
            let t = Instant::now();
            for k in 1..=60 {
                video.frame_for(n / 2 + k, size, false);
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
        // A larger one already decoded serves; not a smaller one.
        assert_eq!(video.frame_for(30, (320, 180), false).size(), (640, 360));
        assert_eq!(video.frame(5).size(), (640, 360));
        let (most, mean) = difference(&video.frame_for(20, (320, 180), false), &video.frame(20).downscale(320, 180));
        assert!(most < 0.03 && mean < 0.006 && shift(&video.frame_for(21, (320, 180), false), &video.frame(21).downscale(320, 180)) < HALF, "{most} at most, {mean} on average");
    }

    #[test]
    fn proxies_are_for_videos_that_need_them() {
        let info = |w, h, fps, codec: &str| VideoInfo { width: w, height: h, frame_rate: FrameRate::new(fps, 1), duration: Some(Time::from_seconds(10.0)), still: false, codec: codec.into(), transfer: String::new(), primaries: String::new(), pix_fmt: "yuv420p".into(), bits: 8 };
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
        let audio = opened.audio.unwrap();
        let d = audio.duration().unwrap().seconds();
        assert!((d - 1.0).abs() < 0.03, "length {d}");
        let mut buf = AudioBuffer::new(2, 24_000);
        audio.read(12_000, &mut buf);
        let rms = buf.rms();
        // Sine of amplitude 1/8 (FFmpeg's), at the same level on both channels.
        assert!((rms - 0.125 / 2f32.sqrt()).abs() < 0.005, "rms {rms}");
        assert!((buf.channel(0)[100] - buf.channel(1)[100]).abs() < 1e-6);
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
        for (codec, w, h) in [(VideoCodec::H264, 64, 48), (VideoCodec::H264, 63, 47), (VideoCodec::ProRes, 64, 48)] {
            let path = d.join(format!("export-{w}.{}", codec.extension()));
            let mut audio = AudioBuffer::new(2, 48_000);
            for (i, s) in audio.channel_mut(0).iter_mut().enumerate() {
                *s = 0.25 * (i as f32 * 440.0 * std::f32::consts::TAU / 48_000.0).sin();
            }
            let opts = EncodeOptions { codec, ..Default::default() };
            let mut enc = Encoder::start(&path, w, h, FrameRate::FPS_30, Some((&audio, 48_000)), &opts).unwrap();
            for n in 0..30 {
                let g = (16.0 + 6.0 * n as f32) / 255.0;
                enc.write(&Frame::filled(w, h, Rgba::rgb(g, g, g))).unwrap();
            }
            enc.finish().unwrap();
            let info = probe(&path).unwrap();
            let v = info.video.clone().unwrap();
            assert_eq!((v.width, v.height), (w + w % 2, h + h % 2), "{codec:?}");
            assert_eq!(v.frame_count(), 30, "{codec:?}");
            assert!(info.audio.is_some());
            let video = FfmpegVideo::new(&path, v);
            let p = video.frame(20).get(10, 10);
            assert!((p.g * 255.0 - 136.0).abs() < 4.0, "{codec:?}: {}", p.g * 255.0);
            let back = open(&path, 48_000, 2, FrameRate::FPS_30).unwrap().audio.unwrap();
            assert!((back.duration().unwrap() - Time::from_seconds(1.0)).seconds().abs() < 0.05);
        }
    }
}
