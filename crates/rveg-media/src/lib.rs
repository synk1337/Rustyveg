//! Media import and export through FFmpeg, **out of process**.
//!
//! Rustyveg doesn't link the FFmpeg libraries: it launches `ffprobe` and `ffmpeg` and exchanges
//! raw frames through pipes. Consequences:
//! - a corrupt file or a crashing decoder can't bring the editor down;
//! - no licensing constraint tied to linking, and FFmpeg is updated separately;
//! - every format FFmpeg can read (MP4, MOV, MKV, AVCHD, images, MP3, FLAC…).

mod audio;
mod encode;
mod probe;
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
pub use shots::find_shots;
pub use tools::{NO_FFMPEG, Tools, tools};
pub use video::{FfmpegVideo, StillImage};

/// An open file: its streams ready for the engine.
pub struct Opened {
    pub info: MediaInfo,
    pub video: Option<Arc<dyn VideoSource>>,
    pub audio: Option<Arc<dyn AudioSource>>,
        /// Non-blocking problem (unreadable audio track while the picture is readable…).
    pub warning: Option<String>,
}

/// Opens a file: audio is decoded at `sample_rate` / `channels` (the project's), a still
/// image takes the project's frame rate `project_rate`.
pub fn open(path: &Path, sample_rate: u32, channels: usize, project_rate: FrameRate) -> Result<Opened, String> {
    let info = probe(path)?;
    let video: Option<Arc<dyn VideoSource>> = match &info.video {
        Some(v) if v.still => Some(Arc::new(StillImage::load(path, v, project_rate)?)),
        Some(v) => Some(Arc::new(FfmpegVideo::new(path, v.clone()))),
        None => None,
    };
    let (audio, warning) = match &info.audio {
        Some(a) => match decode_audio(path, sample_rate, channels, a.channels) {
            Ok(clip) => (Some(Arc::new(clip) as Arc<dyn AudioSource>), None),
            Err(e) if video.is_some() => (None, Some(e)),
            Err(e) => return Err(e),
        },
        None => (None, None),
    };
    Ok(Opened { info, video, audio, warning })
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
