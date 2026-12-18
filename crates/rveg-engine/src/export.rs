//! Export: the timeline rendered at full quality (motion blur included) and encoded by FFmpeg.
//!
//! Audio is mixed first, in full; frames are rendered in parallel batches and sent in order to
//! the encoder, which works in its own process while the next batch renders. The export reads a
//! copy of the project: you can keep editing while it runs.
//! [`export_with`] renders the frames with another engine (the editor passes the GPU).

use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::time::Instant;

use rveg_core::Time;
use rveg_core::i18n::{n_, tr};
use rveg_media::Encoder;
pub use rveg_media::{EncodeOptions, VideoCodec};

use crate::render_video::output_size;
use crate::{Project, Quality, Runtime, render_audio, render_frame, render_frames_with};

/// Progress shared with the interface (read from another thread).
#[derive(Debug, Default)]
pub struct Progress {
    pub done: AtomicI64,
    pub total: AtomicI64,
    pub cancel: AtomicBool,
}

impl Progress {
    pub fn fraction(&self) -> f32 {
        let total = self.total.load(Ordering::Relaxed);
        if total <= 0 { 0.0 } else { self.done.load(Ordering::Relaxed) as f32 / total as f32 }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Report {
    pub frames: i64,
    pub seconds: f64,
    pub bytes: u64,
}

pub const CANCELLED: &str = n_("export canceled");

/// Frames to export: the whole project, or the frames covering `range` (start, end).
pub fn frame_range(project: &Project, range: Option<(Time, Time)>) -> std::ops::Range<i64> {
    let rate = project.settings.frame_rate;
    match range {
        Some((a, b)) => {
            let (a, b) = (a.min(b).max(Time::ZERO), a.max(b).max(Time::ZERO));
            let first = rate.frame_at(a);
            let mut last = rate.frame_at(b);
            if rate.time_of_frame(last) < b {
                last += 1;
            }
            first..last.max(first + 1)
        }
        None => 0..project.frame_count().max(1),
    }
}

/// Exports the whole project to `out`, or only `range` (the render region drawn on the
/// timeline). On failure or cancellation, the incomplete file is deleted.
pub fn export(project: &Project, rt: &Runtime, out: &Path, opts: &EncodeOptions, range: Option<(Time, Time)>, progress: &Progress) -> Result<Report, String> {
    export_with(project, rt, out, opts, range, progress, &|index| render_frame(project, rt, index, Quality::FULL))
}

/// Like [`export`], with the (full-quality) frames rendered by `render`: the same graph
/// run by another engine. Called in parallel from several threads.
pub fn export_with(project: &Project, rt: &Runtime, out: &Path, opts: &EncodeOptions, range: Option<(Time, Time)>, progress: &Progress, render: &(dyn Fn(i64) -> rveg_video::Frame + Sync)) -> Result<Report, String> {
    let started = Instant::now();
    let s = &project.settings;
    let frames = frame_range(project, range);
    let (first, total) = (frames.start, frames.end - frames.start);
    progress.total.store(total, Ordering::Relaxed);
    progress.done.store(0, Ordering::Relaxed);
    // The output (SDR or HDR) is the project's.
    let opts = &EncodeOptions { hdr: s.hdr, ..*opts };
    if opts.hdr.is_some() && !opts.codec.supports_hdr() {
        return Err(tr(rveg_media::NO_HDR_H264).into());
    }
    let audio = render_audio(project, rt, s.frame_rate.time_of_frame(frames.start), s.frame_rate.time_of_frame(frames.end));
    let (w, h) = output_size(s, Quality::FULL);
    let mut enc = Encoder::start(out, w, h, s.frame_rate, Some((&audio, s.sample_rate)), opts)?;
    drop(audio);
    let batch = std::thread::available_parallelism().map_or(8, |n| n.get() * 2) as i64;
    let mut next = 0;
    while next < total {
        if progress.cancel.load(Ordering::Relaxed) {
            enc.cancel();
            return Err(tr(CANCELLED).into());
        }
        let indices: Vec<i64> = (first + next..first + (next + batch).min(total)).collect();
        for frame in render_frames_with(&indices, render) {
            if let Err(e) = enc.write(&frame) {
                enc.cancel();
                return Err(e);
            }
        }
        next += indices.len() as i64;
        progress.done.store(next, Ordering::Relaxed);
    }
    enc.finish()?;
    let bytes = std::fs::metadata(out).map(|m| m.len()).unwrap_or(0);
    Ok(Report { frames: total, seconds: started.elapsed().as_secs_f64(), bytes })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::*;
    use rveg_core::PluginRef;
    use rveg_core::params::values;

    #[test]
    fn a_project_exports_to_mp4_and_reimports() {
        if rveg_media::tools().is_none() {
            return eprintln!("FFmpeg missing: test skipped");
        }
        // 1 s red then 1 s blue, a beep in the middle.
        let mut p = Project::new(ProjectSettings { width: 96, height: 54, ..Default::default() });
        let solid = |c: [f32; 4]| MediaSource::VideoGenerator { generator: PluginRef::new("rveg.gen.solid", values([("color", c.into())])), width: 96, height: 54 };
        let red = p.add_media("Red", solid([1.0, 0.0, 0.0, 1.0]));
        let blue = p.add_media("Blue", solid([0.0, 0.0, 1.0, 1.0]));
        let beep = p.add_media("Beep", MediaSource::AudioGenerator { generator: PluginRef::new("rveg.gen.tone", Default::default()) });
        p.add_video_track("V");
        p.add_audio_track("A");
        let (a, b, c) = (p.new_id(), p.new_id(), p.new_id());
        p.video_tracks[0].add(VideoEvent::new(a, red, Time::ZERO, Time::from_seconds(1.0)));
        p.video_tracks[0].add(VideoEvent::new(b, blue, Time::from_seconds(1.0), Time::from_seconds(1.0)));
        p.audio_tracks[0].add(AudioEvent::new(c, beep, Time::from_seconds(0.5), Time::from_seconds(1.0)));
        let rt = Runtime::for_project(&p);
        let dir = std::env::temp_dir().join(format!("rustyveg-export-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let out = dir.join("film.mp4");
        let progress = Progress::default();
        let report = export(&p, &rt, &out, &EncodeOptions::default(), None, &progress).unwrap();
        assert_eq!(report.frames, p.frame_count());
        assert_eq!(progress.fraction(), 1.0);

        // The file re-imports like any other video.
        let mut q = Project::new(ProjectSettings { width: 96, height: 54, ..Default::default() });
        let film = q.add_media("Film", MediaSource::File { path: out.clone() });
        let rt2 = Runtime::for_project(&q);
        assert!(rt2.error(film).is_none(), "{:?}", rt2.error(film));
        assert!((rt2.duration(film).unwrap().seconds() - 2.0).abs() < 0.05);
        let v = rt2.video(film);
        assert_eq!(v.size(), (96, 54));
        // Tagged BT.709 end to end (otherwise players guess).
        let info = rveg_media::probe(&out).unwrap().video.unwrap();
        assert_eq!((info.transfer.as_str(), info.primaries.as_str(), info.pix_fmt.as_str()), ("bt709", "bt709", "yuv420p"));
        let px = |n: i64| v.frame(n).get(48, 27);
        assert!(px(10).r > 0.8 && px(10).b < 0.2, "red: {:?}", px(10));
        assert!(px(50).b > 0.8 && px(50).r < 0.2, "blue: {:?}", px(50));
        // The beep is there (between 0.5 and 1.5 s), silence around it.
        let audio = rt2.audio(film).unwrap();
        let mut buf = rveg_audio::AudioBuffer::new(2, 4800);
        audio.read(48_000, &mut buf);
        assert!(buf.rms() > 0.01, "beep missing");
        audio.read(4_800, &mut buf);
        assert!(buf.rms() < 0.001, "no silence before the beep");

        // Cancellation: nothing is left on disk.
        let cancelled = dir.join("annule.mp4");
        let progress = Progress::default();
        progress.cancel.store(true, Ordering::Relaxed);
        assert_eq!(export(&p, &rt, &cancelled, &EncodeOptions::default(), None, &progress), Err(CANCELLED.into()));
        assert!(!cancelled.exists());

        // Render region from 0.5 to 1.5 s: one second, half red then half blue, beep throughout.
        let part = dir.join("region.mp4");
        let report = export(&p, &rt, &part, &EncodeOptions::default(), Some((Time::from_seconds(1.5), Time::from_seconds(0.5))), &Progress::default()).unwrap();
        assert_eq!(report.frames, 30);
        let mut q = Project::new(ProjectSettings { width: 96, height: 54, ..Default::default() });
        let film = q.add_media("Region", MediaSource::File { path: part.clone() });
        let rt3 = Runtime::for_project(&q);
        assert!((rt3.duration(film).unwrap().seconds() - 1.0).abs() < 0.05);
        let v = rt3.video(film);
        let px = |n: i64| v.frame(n).get(48, 27);
        assert!(px(5).r > 0.8 && px(5).b < 0.2, "red at the start: {:?}", px(5));
        assert!(px(14).r > 0.8, "frame 14 = 0.966 s, still red: {:?}", px(14));
        assert!(px(15).b > 0.8, "frame 15 = 1.0 s, already blue: {:?}", px(15));
        assert!(px(25).b > 0.8 && px(25).r < 0.2, "blue at the end: {:?}", px(25));
        let audio = rt3.audio(film).unwrap();
        audio.read(2_400, &mut buf);
        assert!(buf.rms() > 0.01, "the beep starts with the region");
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn an_hdr_project_exports_10_bit_pq_and_hlg_with_its_metadata_and_reimports() {
        use rveg_video::color::{ColorSpace, Hdr, HdrTransfer};
        let Some(tools) = rveg_media::tools() else {
            return eprintln!("FFmpeg missing: test skipped");
        };
        let dir = std::env::temp_dir().join(format!("rustyveg-hdr-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let grey = [0.5, 0.35, 0.65, 1.0];
        for (transfer, codec, file, trc, pix) in [
            (HdrTransfer::Pq, VideoCodec::Hevc, "pq.mp4", "smpte2084", "yuv420p10le"),
            (HdrTransfer::Hlg, VideoCodec::ProRes, "hlg.mov", "arib-std-b67", "yuv422p10le"),
        ] {
            let hdr = Some(Hdr { transfer, peak: 1000.0 });
            let settings = ProjectSettings { width: 128, height: 72, hdr, ..Default::default() };
            let mut p = Project::new(settings.clone());
            let solid = p.add_media("Grey", MediaSource::VideoGenerator { generator: PluginRef::new("rveg.gen.solid", values([("color", grey.into())])), width: 128, height: 72 });
            p.add_video_track("V");
            let id = p.new_id();
            p.video_tracks[0].add(VideoEvent::new(id, solid, Time::ZERO, Time::from_seconds(0.5)));
            let rt = Runtime::for_project(&p);
            let out = dir.join(file);
            // H.264 can't carry HDR: refused before any rendering.
            let h264 = EncodeOptions { codec: VideoCodec::H264, ..Default::default() };
            assert_eq!(export(&p, &rt, &out, &h264, None, &Progress::default()), Err(rveg_media::NO_HDR_H264.into()));
            export(&p, &rt, &out, &EncodeOptions { codec, ..Default::default() }, None, &Progress::default()).unwrap();
            // Color tags and 10-bit.
            let info = rveg_media::probe(&out).unwrap().video.unwrap();
            assert_eq!((info.transfer.as_str(), info.primaries.as_str(), info.pix_fmt.as_str()), (trc, "bt2020", pix));
            assert!(info.deep());
            // HDR10: mastering display and MaxCLL in the HEVC stream.
            if transfer == HdrTransfer::Pq {
                let side = std::process::Command::new(&tools.ffprobe)
                    .args(["-v", "error", "-select_streams", "v:0", "-read_intervals", "%+#1", "-show_frames", "-show_entries", "frame=side_data_list", "-of", "json"])
                    .arg(&out)
                    .output()
                    .unwrap();
                let text = String::from_utf8_lossy(&side.stdout);
                assert!(text.contains("Mastering display metadata"), "{text}");
                assert!(text.contains("\"max_content\": 1000"), "{text}");
            }
            // Re-imported into a project with the same output, it comes out as it went in.
            let mut q = Project::new(settings);
            let film = q.add_media("Film", MediaSource::File { path: out.clone() });
            q.add_video_track("V");
            let id = q.new_id();
            q.video_tracks[0].add(VideoEvent::new(id, film, Time::ZERO, Time::from_seconds(0.5)));
            let rt2 = Runtime::for_project(&q);
            let expected = if transfer == HdrTransfer::Pq { ColorSpace::Pq } else { ColorSpace::Hlg };
            assert_eq!(rt2.video(film).color_space(), expected);
            let px = crate::render_at(&q, &rt2, Time::from_seconds(0.2), Quality::FULL).get(64, 36);
            for (got, want) in [px.r, px.g, px.b].into_iter().zip(grey) {
                assert!((got - want).abs() < 0.012, "{transfer:?}: {px:?} instead of {grey:?}");
            }
        }
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn export_ranges_cover_whole_frames() {
        let mut p = Project::new(ProjectSettings::default());
        let red = p.add_media("R", MediaSource::VideoGenerator { generator: PluginRef::new("rveg.gen.solid", Default::default()), width: 16, height: 16 });
        p.add_video_track("V");
        let id = p.new_id();
        p.video_tracks[0].add(VideoEvent::new(id, red, Time::ZERO, Time::from_seconds(2.0)));
        let s = Time::from_seconds;
        assert_eq!(frame_range(&p, None), 0..60);
        assert_eq!(frame_range(&p, Some((s(0.5), s(1.5)))), 15..45);
        // Reversed bounds, mid-frame, or outside the project: we cover the whole frame.
        assert_eq!(frame_range(&p, Some((s(1.5), s(0.5)))), 15..45);
        assert_eq!(frame_range(&p, Some((s(0.51), s(0.52)))), 15..16);
        assert_eq!(frame_range(&p, Some((s(-1.0), s(0.1)))), 0..3);
        assert_eq!(frame_range(&p, Some((s(1.0), s(1.0)))), 30..31);
    }
}
