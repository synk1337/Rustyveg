//! Export: the timeline rendered at full quality (motion blur included) and encoded by FFmpeg.
//!
//! Audio is mixed first, into a file. Then frames are rendered by several threads at once while another
//! feeds them, in order, to the encoder in its own process: neither waits for the other as long as
//! there is work ahead ([`in_order`]). The export reads a copy of the project: you can keep editing
//! while it runs. [`export_with`] renders the frames with another engine (the editor passes the GPU).

use std::path::Path;
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::{Condvar, Mutex, MutexGuard};
use std::time::Instant;

use rveg_core::Time;
use rveg_core::i18n::{n_, tr};
use rveg_media::{Encoder, Mix};
pub use rveg_media::{Device, EncodeOptions, VideoCodec, cards};
use rveg_video::Coding;

use crate::render_audio::render_audio_to;
use crate::render_video::output_size;
use crate::{MediaSource, Project, Quality, Runtime, render_frame};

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
    /// Who encoded: a card asked for may have failed.
    pub device: Device,
}

pub const CANCELLED: &str = n_("export canceled");

/// Message when the export would replace a file the project is made of.
pub const IS_A_SOURCE: &str = n_("this file is used in the project, the export would erase it: choose another name");

/// `out` is one of the media of the project.
fn is_a_source(project: &Project, rt: &Runtime, out: &Path) -> bool {
    let Ok(out) = out.canonicalize() else { return false };
    let files = project.media.iter().filter_map(|m| if let MediaSource::File { path } = &m.source { Some(rt.resolve(path)) } else { None });
    files.filter_map(|f| f.canonicalize().ok()).any(|f| f == out)
}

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
    export_with(project, rt, out, opts, range, progress, &|index, coding| coding.code(&render_frame(project, rt, index, Quality::FULL)))
}

/// Memory of the frames rendered ahead of the encoder (bytes).
const AHEAD: usize = 512 << 20;

/// Makes `total` items with `make` on several threads, and hands them in order to `take` on this
/// one, at the same time. At most `ahead` of them wait or are being made. Stops at the first error of
/// `take`.
fn in_order<T: Send, E>(total: i64, ahead: usize, make: &(dyn Fn(i64) -> T + Sync), mut take: impl FnMut(i64, T) -> Result<(), E>) -> Result<(), E> {
    #[derive(Default)]
    struct Line<T> {
        ready: BTreeMap<i64, T>,
        /// Next item to make, and to take.
        next: i64,
        taken: i64,
        over: bool,
    }
    let line = (Mutex::new(Line { ready: BTreeMap::new(), next: 0, taken: 0, over: false }), Condvar::new());
    fn lock<T>(line: &(Mutex<Line<T>>, Condvar)) -> MutexGuard<'_, Line<T>> {
        line.0.lock().unwrap_or_else(|e| e.into_inner())
    }
    /// Ends the work for everyone, even when a thread panics.
    struct Over<'a, T>(&'a (Mutex<Line<T>>, Condvar));
    impl<T> Drop for Over<'_, T> {
        fn drop(&mut self) {
            lock(self.0).over = true;
            self.0.1.notify_all();
        }
    }
    let ahead = ahead.max(1);
    let threads = std::thread::available_parallelism().map_or(8, |n| n.get()).min(ahead);
    std::thread::scope(|s| {
        for _ in 0..threads {
            s.spawn(|| {
                loop {
                    let i = {
                        let mut l = lock(&line);
                        while !l.over && l.next < total && l.next >= l.taken + ahead as i64 {
                            l = line.1.wait(l).unwrap_or_else(|e| e.into_inner());
                        }
                        if l.over || l.next >= total {
                            return;
                        }
                        l.next += 1;
                        l.next - 1
                    };
                    let crash = Over(&line);
                    let made = make(i);
                    std::mem::forget(crash);
                    lock(&line).ready.insert(i, made);
                    line.1.notify_all();
                }
            });
        }
        let _end = Over(&line);
        for i in 0..total {
            let item = {
                let mut l = lock(&line);
                loop {
                    if let Some(item) = l.ready.remove(&i) {
                        break item;
                    }
                    if l.over {
                        // A thread panicked: the scope passes it on.
                        return Ok(());
                    }
                    l = line.1.wait(l).unwrap_or_else(|e| e.into_inner());
                }
            };
            take(i, item)?;
            lock(&line).taken = i + 1;
            line.1.notify_all();
        }
        Ok(())
    })
}

/// Frames after which the failure of an encoder is no longer a refusal of the movie itself, for
/// which the next one is tried.
const SURE: i64 = 200;

/// Like [`export`], with the (full-quality) frames rendered by `render`, in the coding it is given:
/// the same graph run by another engine. Called in parallel from several threads.
pub fn export_with(project: &Project, rt: &Runtime, out: &Path, opts: &EncodeOptions, range: Option<(Time, Time)>, progress: &Progress, render: &(dyn Fn(i64, &Coding) -> Vec<u8> + Sync)) -> Result<Report, String> {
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
    if is_a_source(project, rt, out) {
        return Err(tr(IS_A_SOURCE).into());
    }
    let cancelled = || if progress.cancel.load(Ordering::Relaxed) { Err(tr(CANCELLED).to_owned()) } else { Ok(()) };
    let (w, h) = output_size(s, Quality::FULL);
    let coding = opts.codec.coding(opts.hdr);
    let ahead = (AHEAD / coding.bytes(w, h).max(1)).clamp(4, 3 * std::thread::available_parallelism().map_or(8, |n| n.get()));
    let mut encoders = cards::encoders(opts.codec, opts.hdr.is_some(), opts.fast).into_iter();
    let mut encoder = encoders.next().ok_or_else(|| tr(cards::NO_AV1))?;
    let (from, to) = (s.frame_rate.time_of_frame(frames.start), s.frame_rate.time_of_frame(frames.end));
    let sound = Mix::record(s.sample_rate, s.channels, |write| {
        render_audio_to(project, rt, from, to, |block| {
            cancelled()?;
            write(block)
        })
    })?;
    loop {
        let mut enc = Encoder::start_with(encoder, out, w, h, s.frame_rate, Some(sound.clone()), opts)?;
        let result = in_order(total, ahead, &|i| render(first + i, &coding), |i, frame| {
            cancelled()?;
            enc.write(&frame)?;
            progress.done.store(i + 1, Ordering::Relaxed);
            Ok(())
        });
        let result = match result {
            Ok(()) => enc.finish(),
            Err(e) => {
                enc.cancel();
                Err(e)
            }
        };
        let Err(e) = result else { break };
        let _ = std::fs::remove_file(out);
        // A card that refuses this size, or is busy elsewhere, says so at once: the next one.
        let sure = progress.cancel.load(Ordering::Relaxed) || progress.done.load(Ordering::Relaxed) >= SURE;
        encoder = encoders.next().filter(|_| !sure).ok_or(e)?;
        progress.done.store(0, Ordering::Relaxed);
    }
    let bytes = std::fs::metadata(out).map(|m| m.len()).unwrap_or(0);
    Ok(Report { frames: total, seconds: started.elapsed().as_secs_f64(), bytes, device: encoder.device() })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::*;
    use rveg_core::PluginRef;
    use rveg_core::params::values;

    #[test]
    fn items_made_at_once_are_taken_in_order() {
        use std::sync::atomic::AtomicUsize;
        let (making, most) = (AtomicUsize::new(0), AtomicUsize::new(0));
        let taken = Mutex::new(0i64);
        let make = |i: i64| {
            most.fetch_max(making.fetch_add(1, Ordering::SeqCst) + 1, Ordering::SeqCst);
            // Never more than 6 ahead of what is taken.
            assert!(i < *taken.lock().unwrap() + 6, "item {i} made too early");
            std::thread::sleep(std::time::Duration::from_micros((i as u64 * 7919) % 900));
            making.fetch_sub(1, Ordering::SeqCst);
            i * i
        };
        let mut got = Vec::new();
        let all = in_order(300, 6, &make, |i, v| {
            got.push((i, v));
            *taken.lock().unwrap() = i + 1;
            Ok::<(), ()>(())
        });
        assert_eq!((all, got), (Ok(()), (0..300).map(|i| (i, i * i)).collect()));
        assert!(most.load(Ordering::SeqCst) > 1, "one at a time");
        // An error stops everything; a crash in a thread is passed on, it does not hang.
        assert_eq!(in_order(1000, 4, &|i| i, |i, _| if i == 7 { Err("full") } else { Ok(()) }), Err("full"));
        let crash = std::panic::catch_unwind(|| in_order(100, 4, &|i| assert!(i != 20), |_, ()| Ok::<(), ()>(())));
        assert!(crash.is_err());
        assert_eq!(in_order(0, 4, &|i| i, |_, _| Err("nothing to take")), Ok(()));
    }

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
        // It is now a source: no export may replace it, however its path is written.
        let before = std::fs::metadata(&out).unwrap().len();
        for path in [out.clone(), dir.join(".").join("film.mp4")] {
            assert_eq!(export(&q, &rt2, &path, &EncodeOptions::default(), None, &Progress::default()), Err(IS_A_SOURCE.into()));
        }
        assert_eq!(std::fs::metadata(&out).unwrap().len(), before);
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
        for (transfer, codec, fast, file, trc, pix) in [
            (HdrTransfer::Pq, VideoCodec::Hevc, false, "pq.mp4", "smpte2084", "yuv420p10le"),
            (HdrTransfer::Pq, VideoCodec::Hevc, true, "pq-fast.mp4", "smpte2084", "yuv420p10le"),
            (HdrTransfer::Pq, VideoCodec::Av1, false, "pq-av1.mp4", "smpte2084", "yuv420p10le"),
            (HdrTransfer::Pq, VideoCodec::Av1, true, "pq-av1-fast.mp4", "smpte2084", "yuv420p10le"),
            (HdrTransfer::Hlg, VideoCodec::ProRes, false, "hlg.mov", "arib-std-b67", "yuv422p10le"),
        ] {
            if cards::encoders(codec, true, fast).is_empty() {
                eprintln!("{codec:?}: no encoder here");
                continue;
            }
            let hdr = Some(Hdr { transfer, peak: 1000.0 });
            let settings = ProjectSettings { width: 256, height: 144, hdr, ..Default::default() };
            let mut p = Project::new(settings.clone());
            let solid = p.add_media("Grey", MediaSource::VideoGenerator { generator: PluginRef::new("rveg.gen.solid", values([("color", grey.into())])), width: 256, height: 144 });
            p.add_video_track("V");
            let id = p.new_id();
            p.video_tracks[0].add(VideoEvent::new(id, solid, Time::ZERO, Time::from_seconds(0.5)));
            let rt = Runtime::for_project(&p);
            let out = dir.join(file);
            // H.264 can't carry HDR: refused before any rendering.
            let h264 = EncodeOptions { codec: VideoCodec::H264, ..Default::default() };
            assert_eq!(export(&p, &rt, &out, &h264, None, &Progress::default()), Err(rveg_media::NO_HDR_H264.into()));
            export(&p, &rt, &out, &EncodeOptions { codec, fast, ..Default::default() }, None, &Progress::default()).unwrap();
            // Color tags and 10-bit.
            let info = rveg_media::probe(&out).unwrap().video.unwrap();
            assert_eq!((info.transfer.as_str(), info.primaries.as_str(), info.pix_fmt.as_str()), (trc, "bt2020", pix));
            assert!(info.deep());
            // HDR10: mastering display and MaxCLL in the stream.
            if transfer == HdrTransfer::Pq {
                let side = std::process::Command::new(&tools.ffprobe)
                    .args(["-v", "error", "-select_streams", "v:0", "-read_intervals", "%+#1", "-show_frames", "-show_entries", "frame=side_data_list", "-of", "json"])
                    .arg(&out)
                    .output()
                    .unwrap();
                let text = String::from_utf8_lossy(&side.stdout);
                assert!(text.contains("Mastering display metadata"), "{text}");
                assert!(text.contains("\"max_content\": 1000"), "{file}: {text}");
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
    fn a_movie_too_wide_for_the_card_goes_to_the_processor() {
        if rveg_media::tools().is_none() {
            return eprintln!("FFmpeg missing: test skipped");
        }
        // No card takes H.264 beyond 4096 pixels.
        let mut p = Project::new(ProjectSettings { width: 4160, height: 160, ..Default::default() });
        let red = p.add_media("R", MediaSource::VideoGenerator { generator: PluginRef::new("rveg.gen.solid", Default::default()), width: 16, height: 16 });
        p.add_video_track("V");
        let id = p.new_id();
        p.video_tracks[0].add(VideoEvent::new(id, red, Time::ZERO, Time::from_seconds(1.0)));
        let out = std::env::temp_dir().join(format!("rustyveg-wide-{}.mp4", std::process::id()));
        let progress = Progress::default();
        let report = export(&p, &Runtime::for_project(&p), &out, &EncodeOptions { fast: true, ..Default::default() }, None, &progress).unwrap();
        assert_eq!((report.device, report.frames, progress.fraction()), (Device::Processor, 30, 1.0));
        let film = rveg_media::probe(&out).unwrap().video.unwrap();
        assert_eq!((film.width, film.height, film.frame_count()), (4160, 160, 30));
        std::fs::remove_file(out).ok();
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
