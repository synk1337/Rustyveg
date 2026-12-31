//! An edit for a program: what its file cannot say is rendered, then the file is written.

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::{Instant, SystemTime};

use rveg_core::tr;
use rveg_media::VideoCodec;
use rveg_video::Reading;

use super::bake::{Baking, bake};
use super::build::{Facts, facts_of};
use super::describe::{Described, describe};
use super::program::{Form, Program, Skills};
use super::write::{self, Written, settled};
use super::{Media, Source, clips, write_capcut, write_fcp7, write_fcpx, write_otio};
use crate::document::write_atomic;
use crate::edit;
use crate::export::{Progress, Render};
use crate::model::{Id, MediaSource, Project};
use crate::plugins;
use crate::runtime::Runtime;

/// What to write, and where.
#[derive(Clone, Debug, PartialEq)]
pub struct Sending {
    pub program: Program,
    pub form: Form,
    /// The file, or the folder that is made.
    pub to: PathBuf,
    /// The folder the paths of the project start from.
    pub base: Option<PathBuf>,
    /// What the file cannot say is rendered.
    pub render: bool,
    /// The texts stay texts, to be changed there; otherwise they are in the pictures.
    pub texts: bool,
}

/// What the files of a project say, each looked at once.
#[derive(Default)]
struct Known(HashMap<(PathBuf, Reading), Option<Facts>>);

impl Known {
    /// Those of `p`, by their media, which `more` says already for some.
    fn of(&mut self, p: &Project, base: Option<&Path>, more: &HashMap<Id, Facts>, step: &(dyn Fn(usize, usize) + Sync)) -> HashMap<Id, Facts> {
        let seen = p.shown_in(p.open_timeline);
        let files: Vec<(Id, (PathBuf, Reading))> = p
            .media
            .iter()
            .filter(|m| seen.contains(&m.id) && !more.contains_key(&m.id))
            .filter_map(|m| if let MediaSource::File { path } = &m.source { Some((m.id, (base.filter(|_| path.is_relative()).map_or(path.clone(), |b| b.join(path)), m.reading))) } else { None })
            .collect();
        let new: Vec<&(PathBuf, Reading)> = files.iter().map(|f| &f.1).filter(|p| !self.0.contains_key(*p)).collect();
        let there: Vec<Option<(PathBuf, Reading)>> = new.iter().map(|p| Some((*p).clone()).filter(|(p, reading)| p.is_file() || reading.pictures.is_some())).collect();
        let found: Vec<((PathBuf, Reading), Option<Facts>)> = new.into_iter().cloned().zip(facts_of(&there, step)).collect();
        self.0.extend(found);
        files.into_iter().filter_map(|(id, path)| Some((id, self.0.get(&path)?.clone()?))).chain(more.iter().map(|(id, f)| (*id, f.clone()))).collect()
    }
}

/// Writes the timeline of `p` that is open for another program. `progress`: the pictures to render, by `render`;
/// `step`: how many of its files were looked at, of how many. When it is stopped, or fails, nothing is left of it.
pub fn send(p: &Project, rt: &Runtime, to: &Sending, progress: &Progress, step: &(dyn Fn(usize, usize) + Sync), render: &Render) -> Result<Written, String> {
    if p.shown_in(p.open_timeline).is_empty() {
        return Err(tr!("there is no clip to export").to_owned());
    }
    let folder = beside(to);
    let was: HashSet<_> = std::fs::read_dir(&folder).into_iter().flatten().flatten().map(|e| e.file_name()).collect();
    let there = to.to.exists();
    let written = make(p, rt, to, &folder, progress, step, render);
    if written.is_err() {
        for e in std::fs::read_dir(&folder).into_iter().flatten().flatten().filter(|e| !was.contains(&e.file_name())) {
            let _ = std::fs::remove_file(e.path());
        }
        // Those that are not empty stay.
        let _ = std::fs::remove_dir(&folder);
        if to.form.extension().is_none() && !there {
            let _ = std::fs::remove_dir(&to.to);
        }
    }
    written
}

fn make(p: &Project, rt: &Runtime, to: &Sending, folder: &Path, progress: &Progress, step: &(dyn Fn(usize, usize) + Sync), render: &Render) -> Result<Written, String> {
    let started = Instant::now();
    let p = settled(p, rt);
    progress.go_on()?;
    if to.form == Form::Clips {
        let files = clips::write(&p, rt, &to.to, to.texts, progress, render)?;
        return Ok(Written { rendered: files.len(), folder: Some(to.to.clone()), files, left: Default::default(), plugins: plugins::told_since(&p, started) });
    }
    // A list has no word for the clips that are off.
    let off = if to.form == Form::Edl { edit::how_many_off(&p) } else { 0 };
    let p = if off > 0 { Cow::Owned(p.playing().into_owned()) } else { p };
    let base = to.base.as_deref();
    let can = Skills { texts: to.form.skills().texts && to.texts, ..to.form.skills() };
    let mut known = Known::default();
    let mut said = |p: &Project, more: &HashMap<Id, Facts>, step: &(dyn Fn(usize, usize) + Sync)| {
        // What was taken apart of a sound is in a file of its own.
        let apart = crate::apart::as_files(p);
        let (q, of) = apart.as_ref().map_or((p, Default::default()), |(q, of)| (q, of.clone()));
        let facts = known.of(q, base, more, step);
        let own = if apart.is_some() { known.of(p, base, more, &|_, _| {}) } else { facts.clone() };
        (describe(q, &facts, &of, base, &can), own)
    };
    let (mut d, facts) = said(&p, &HashMap::new(), step);
    progress.go_on()?;
    let mut out = Written { files: Vec::new(), left: Default::default(), rendered: 0, folder: None, plugins: Vec::new() };
    if to.render && to.form.renders() {
        let how = Baking { can: &can, movie: to.program.movie(), folder, progress, render };
        let baked = bake(&p, rt, &facts, &d.poor, &how)?;
        if !baked.files.is_empty() {
            d = said(&baked.project, &baked.facts, &|_, _| {}).0;
            (out.rendered, out.folder) = (baked.files.len(), Some(folder.to_owned()));
            out.plugins = plugins::told_since(&p, started);
        }
    }
    // The blur of the whole project is on what is rendered only.
    let blurred = p.settings.motion_blur.is_some_and(|b| b.is_on());
    d.left.blur = blurred && to.form != Form::Edl;
    d.left.bare &= !to.render;
    d.left.off = off;
    let stem = to.to.file_stem().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let main = &mut d.edit.sequences[d.edit.main];
    if main.name.is_empty() {
        main.name.clone_from(&stem);
    }
    if !can.markers {
        d.left.markers = main.markers.len();
    }
    if !matches!(to.form, Form::Fcp7 | Form::Edl) {
        painted(&mut d, folder)?;
    }
    let save = |text: String| write_atomic(&to.to, text.as_bytes(), false).map(|()| vec![to.to.clone()]).map_err(|e| tr!("{path}: {error}", path = to.to.display(), error = e));
    out.files = match to.form {
        Form::Fcp7 => save(write_fcp7::write(&d))?,
        Form::Fcpx => save(write_fcpx::write(&d))?,
        Form::Otio => save(write_otio::write(&d, to.program != Program::Kdenlive))?,
        Form::Edl => write::lists(&d, &to.to, &stem)?,
        Form::CapCut | Form::Clips => {
            let name = to.to.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            d.left.muted = d.edit.sequences[d.edit.main].video.iter().chain(&d.edit.sequences[d.edit.main].audio).filter(|t| t.muted).count();
            write_capcut::write(&d, &name, &to.to, SystemTime::now())?;
            vec![to.to.clone()]
        }
    };
    out.left = d.left;
    Ok(out)
}

impl Program {
    /// What it reads best, of the pictures that hide all that is beneath.
    fn movie(self) -> VideoCodec {
        match self {
            Program::CapCut | Program::Filmora | Program::Vegas | Program::Other => VideoCodec::H264,
            _ => VideoCodec::ProRes,
        }
    }
}

/// Where the new files go: beside the edit, or in the project of CapCut. Never among files that are not such ones.
fn beside(to: &Sending) -> PathBuf {
    match to.form {
        Form::CapCut => return to.to.join("Resources"),
        Form::Clips => return to.to.clone(),
        _ => {}
    }
    let stem = to.to.file_stem().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let name = tr!("{name} media", name = stem);
    let names = std::iter::once(name.clone()).chain((2..100).map(|k| format!("{name} ({k})")));
    names.map(|n| to.to.with_file_name(n)).find(|f| is_ours(f)).unwrap_or_else(|| to.to.with_file_name(name))
}

/// Whether nothing is in `folder` that was not made for an edit.
fn is_ours(folder: &Path) -> bool {
    let made = |name: &str| name.len() > 4 && name.as_bytes()[..3].iter().all(u8::is_ascii_digit) && name.as_bytes()[3] == b' ' || name.starts_with("color ") && name.ends_with(".png");
    match std::fs::read_dir(folder) {
        Ok(all) => all.flatten().all(|e| e.file_name().to_str().is_some_and(made)),
        Err(_) => !folder.exists(),
    }
}

/// The plain colors of an edit as pictures, for the programs whose files have none.
fn painted(d: &mut Described, folder: &Path) -> Result<(), String> {
    let mut made: HashMap<[u8; 3], usize> = HashMap::new();
    let size = d.edit.sequences[d.edit.main].size.unwrap_or((1920, 1080));
    let mut new: Vec<([u8; 3], usize)> = Vec::new();
    let first = d.edit.media.len();
    for c in d.edit.sequences.iter_mut().flat_map(|s| s.video.iter_mut()).flat_map(|t| &mut t.clips) {
        let Source::Color(color) = c.source else { continue };
        let color = [0, 1, 2].map(|i| (color[i].clamp(0.0, 1.0) * 255.0).round() as u8);
        let at = *made.entry(color).or_insert_with(|| {
            new.push((color, first + new.len()));
            first + new.len() - 1
        });
        c.source = Source::File(at);
    }
    if new.is_empty() {
        return Ok(());
    }
    let failed = |path: &Path, e: std::io::Error| tr!("{path}: {error}", path = path.display(), error = e);
    std::fs::create_dir_all(folder).map_err(|e| failed(folder, e))?;
    for (color, _) in new {
        let path = folder.join(format!("color {:02x}{:02x}{:02x}.png", color[0], color[1], color[2]));
        let pixels = color.repeat(size.0 as usize * size.1 as usize);
        std::fs::write(&path, rveg_video::png::encode_rgb8(size.0, size.1, &pixels)).map_err(|e| failed(&path, e))?;
        let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        d.edit.media.push(Media { name, path, size: Some(size), ..Media::default() });
        d.facts.push(Some(Facts { size: Some(size), still: true, ..Facts::default() }));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::exchange::build::open;
    use crate::run;
    use crate::model::{AudioEvent, BlendMode, Fade, Marker, ProjectSettings, VideoEvent, VideoTrack};
    use crate::render_audio::render_audio;
    use crate::render_video::{Quality, plan_frame};
    use crate::subtitles::TITLE;
    use rveg_core::params::values;
    use rveg_core::{Curve, Envelope, FrameRate, Keyframe, Param, ParamValue, PluginRef, Time};
    use rveg_video::{CropRect, Frame, PanCrop};
    use std::sync::atomic::Ordering;

    fn s(x: f64) -> Time {
        Time::from_seconds(x)
    }

    struct Folder(PathBuf);

    impl Folder {
        fn new(name: &str) -> Folder {
            let dir = std::env::temp_dir().join(format!("rustyveg-{name}-{}", std::process::id()));
            std::fs::create_dir_all(&dir).unwrap();
            Folder(dir)
        }

        /// A file made by FFmpeg from these sources.
        fn make(&self, name: &str, args: &str) -> Option<PathBuf> {
            let out = self.0.join(name);
            let made = rveg_media::command(&rveg_media::tools()?.ffmpeg).args(["-v", "error", "-y"]).args(args.split(' ')).arg(&out).output().unwrap();
            assert!(made.status.success(), "{}", String::from_utf8_lossy(&made.stderr));
            Some(out)
        }
    }

    impl Drop for Folder {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    use crate::export::render_coded as render;

    fn text(words: &str, y: f32) -> PluginRef {
        PluginRef::new(TITLE, values([("text", ParamValue::Text(words.into())), ("size", 12.0.into()), ("center_y", y.into())]))
    }

    fn effect(id: &str) -> PluginRef {
        PluginRef::new(id, Default::default())
    }

    /// An edit with a bit of everything, on files of its own.
    fn edit(dir: &Folder) -> Option<Project> {
        let film = dir.make("film.mp4", "-f lavfi -i testsrc2=s=960x540:r=60:d=8 -f lavfi -i aevalsrc=0.2*sin(2*PI*(300+t*40)*t)|0.1*sin(2*PI*700*t):s=48000:d=8 -c:v libx264 -preset ultrafast -crf 12 -g 30 -pix_fmt yuv420p -c:a aac -b:a 256k")?;
        let tall = dir.make("tall.mp4", "-f lavfi -i mandelbrot=s=360x640:r=30 -t 6 -c:v libx264 -preset ultrafast -crf 12 -pix_fmt yuv420p")?;
        let photo = dir.make("photo.png", "-f lavfi -i testsrc=s=800x600:d=1 -frames:v 1")?;
        let music = dir.make("music.wav", "-f lavfi -i aevalsrc=0.15*sin(2*PI*220*t)*(1+sin(2*PI*2*t)):s=48000:d=12")?;
        let mut p = Project::new(ProjectSettings { width: 640, height: 360, frame_rate: FrameRate::FPS_30, ..Default::default() });
        let [film, tall, photo, music] = [film, tall, photo, music].map(|path| p.add_media(&path.file_name().unwrap().to_string_lossy(), MediaSource::File { path: path.clone() }));
        let solid = |p: &mut Project, c: [f32; 4]| p.add_media("Color", MediaSource::VideoGenerator { generator: PluginRef::new("rveg.gen.solid", values([("color", c.into())])), width: 640, height: 360 });
        let (blue, clear) = (solid(&mut p, [0.1, 0.2, 0.7, 1.0]), solid(&mut p, [0.0; 4]));
        let adjust = p.add_media("Adjustment", MediaSource::VideoGenerator { generator: effect(rveg_video::generator::ADJUSTMENT_ID), width: 640, height: 360 });
        for name in ["Words", "Over", "Films"] {
            p.add_video_track(name);
        }
        for name in ["Voice", "Music"] {
            p.add_audio_track(name);
        }
        let add = |p: &mut Project, track: usize, media: Id, from: f64, long: f64, set: &dyn Fn(&mut VideoEvent)| {
            let mut e = VideoEvent::new(p.new_id(), media, s(from), s(long));
            set(&mut e);
            p.video_tracks[track].add(e);
        };
        let group = p.new_id();
        // A film from its second second, that a crossfade ends.
        add(&mut p, 2, film, 0.0, 2.0, &|e| (e.take_offset, e.group, e.fade_in) = (s(1.0), Some(group), Fade::new(s(0.5), Curve::Smooth)));
        add(&mut p, 2, tall, 1.6, 1.4, &|e| (e.take_offset, e.playback_rate) = (s(0.5), 0.5));
        // Faster and faster, with a zoom.
        add(&mut p, 2, film, 3.0, 2.0, &|e| {
            e.velocity = Some(Envelope::from_keys([Keyframe::new(s(0.0), 0.5, Curve::Linear), Keyframe::new(s(1.0), 2.0, Curve::Smooth), Keyframe::new(s(2.0), 1.0, Curve::Linear)]));
            let rect = |x: f64, y: f64, w: f64, turn: f64| CropRect { center_x: x, center_y: y, width: w, height: w * 540.0 / 960.0, rotation: turn };
            e.pan_crop = Some(PanCrop::new(Envelope::from_keys([Keyframe::new(s(0.0), rect(480.0, 270.0, 960.0, 0.0), Curve::Linear), Keyframe::new(s(1.5), rect(600.0, 200.0, 480.0, 10.0), Curve::Linear)])));
        });
        // Backward, then a picture that stays, then what nothing else has.
        add(&mut p, 2, film, 5.0, 1.0, &|e| (e.take_offset, e.velocity) = (s(6.0) - Time(1000), Some(Envelope::constant(-1.0))));
        add(&mut p, 2, film, 6.0, 1.5, &|e| {
            (e.take_offset, e.fade_out) = (s(4.0), Fade::new(s(0.5), Curve::Linear));
            e.fx.push(effect("rveg.invert"));
        });
        add(&mut p, 1, photo, 0.5, 1.5, &|e| {
            let small = CropRect { center_x: 700.0, center_y: 500.0, width: 1600.0, height: 900.0, rotation: 0.0 };
            e.pan_crop = Some(PanCrop::new(Envelope::constant(small)));
            e.opacity = Param::from_keys([Keyframe::new(s(0.0), 0.2, Curve::Linear), Keyframe::new(s(1.0), 1.0, Curve::Linear)]);
        });
        add(&mut p, 1, film, 2.2, 1.0, &|e| {
            (e.blend, e.take_offset) = (BlendMode::Screen, s(3.0));
            e.pan_crop = Some(PanCrop::new(Envelope::constant(CropRect { center_x: 480.0, center_y: 270.0, width: 1920.0, height: 1080.0, rotation: 0.0 })));
        });
        // Over nothing but black.
        add(&mut p, 1, blue, 7.5, 0.5, &|_| {});
        add(&mut p, 0, clear, 0.3, 1.0, &|e| e.fx.push(text("Hello & you", -20.0)));
        add(&mut p, 0, adjust, 4.0, 0.5, &|e| e.fx.push(effect("rveg.sepia")));
        let hear = |p: &mut Project, track: usize, media: Id, from: f64, long: f64, set: &dyn Fn(&mut AudioEvent)| {
            let mut e = AudioEvent::new(p.new_id(), media, s(from), s(long));
            set(&mut e);
            p.audio_tracks[track].add(e);
        };
        hear(&mut p, 0, film, 0.0, 2.0, &|e| (e.take_offset, e.group) = (s(1.0), Some(group)));
        hear(&mut p, 0, film, 3.0, 1.0, &|e| (e.take_offset, e.gain_db, e.fade_out) = (s(2.0), -6.0, Fade::new(s(0.3), Curve::Linear)));
        hear(&mut p, 1, music, 0.0, 4.0, &|e| e.volume = Some(Param::from_keys([Keyframe::new(s(0.0), 0.0, Curve::Linear), Keyframe::new(s(2.0), -12.0, Curve::Linear)])));
        hear(&mut p, 1, music, 3.5, 4.0, &|e| (e.take_offset, e.fx) = (s(4.0), vec![effect("rveg.lowpass")]));
        let id = p.new_id();
        p.markers.push(Marker { id, time: s(2.0), label: "Here".into(), color: Default::default() });
        p.validate().unwrap();
        Some(p)
    }

    /// How far two pictures are, on average, on a scale of 255.
    fn apart(a: &Frame, b: &Frame) -> f64 {
        let (a, b) = (a.to_rgb8(rveg_video::Rgba::BLACK), b.to_rgb8(rveg_video::Rgba::BLACK));
        assert_eq!(a.len(), b.len());
        a.iter().zip(&b).map(|(a, b)| f64::from(a.abs_diff(*b))).sum::<f64>() / a.len() as f64
    }

    fn sent(p: &Project, rt: &Runtime, program: Program, form: Form, to: PathBuf, (render_too, texts): (bool, bool)) -> Written {
        let to = Sending { program, form, to, base: None, render: render_too, texts };
        let progress = Progress::default();
        let out = send(p, rt, &to, &progress, &|_, _| {}, &render).unwrap();
        assert!(!render_too || progress.done.load(Ordering::Relaxed) == progress.total.load(Ordering::Relaxed), "{form:?}: {} of {}", progress.done.load(Ordering::Relaxed), progress.total.load(Ordering::Relaxed));
        out
    }

    /// The frames of `p` at `at`, and its sound.
    fn played(p: &Project, at: &[i64]) -> (Vec<Frame>, rveg_audio::AudioBuffer) {
        let rt = Runtime::for_project(p);
        (at.iter().map(|i| run(plan_frame(p, &rt, *i, Quality::FULL))).collect(), render_audio(p, &rt, Time::ZERO, s(8.0)))
    }

    /// The largest difference of two sounds in each half of a second, in parts of what is heard.
    fn unlike(a: &rveg_audio::AudioBuffer, b: &rveg_audio::AudioBuffer) -> Vec<f32> {
        let power = |f: &dyn Fn(usize, usize) -> f32, k: usize| (0..2).map(|c| (k * 24_000..(k + 1) * 24_000).map(|i| f(c, i).powi(2)).sum::<f32>()).sum::<f32>();
        (0..16).map(|k| power(&|c, i| a.channel(c)[i] - b.channel(c)[i], k) / power(&|c, i| a.channel(c)[i], k).max(1.0)).collect()
    }

    #[test]
    fn what_goes_to_another_program_comes_back_the_same() {
        let dir = Folder::new("send");
        let Some(p) = edit(&dir) else { return eprintln!("FFmpeg missing: test skipped") };
        let rt = Runtime::for_project(&p);
        let frames: Vec<i64> = (0..p.frame_count()).step_by(6).collect();
        let was = played(&p, &frames);
        let check = |program: Program, form: Form, name: &str, made: usize| {
            let written = sent(&p, &rt, program, form, dir.0.join(name), (true, true));
            assert_eq!((written.rendered, written.left.lost()), (made, 0), "{form:?}: {:?}", written.left.lines());
            let back = open(&written.files[0], &[], &|_, _| {}).unwrap();
            let r = &back.report;
            assert!(r.missing == 0 && [&r.effects, &r.transitions, &r.generators].iter().all(|n| n.is_empty()), "{form:?}: {:?}", r.lines());
            let now = played(&back.project, &frames);
            for (i, (a, b)) in frames.iter().zip(was.0.iter().zip(&now.0)) {
                // The shape of a fade is not always the same.
                let most = if *i < 15 || (48..60).contains(i) { 15.0 } else { 2.0 };
                assert!(apart(a, b) < most, "{form:?}, frame {i}: {:.2}", apart(a, b));
            }
            for (k, d) in unlike(&was.1, &now.1).into_iter().enumerate() {
                assert!(d < if k == 7 { 0.2 } else { 0.02 }, "{form:?}, {} s: {d:.3}", k as f32 / 2.0);
            }
        };
        std::thread::scope(|s| {
            s.spawn(|| check(Program::CapCut, Form::CapCut, "cut", 6));
            s.spawn(|| check(Program::FinalCut, Form::Fcpx, "final.fcpxml", 3));
            s.spawn(|| check(Program::Premiere, Form::Fcp7, "premiere.xml", 3));
            s.spawn(|| check(Program::Kdenlive, Form::Otio, "kden.otio", 12));
        });
        // The same names again: over what was made before, not beside.
        let again = sent(&p, &rt, Program::Premiere, Form::Fcp7, dir.0.join("premiere.xml"), (true, true));
        assert_eq!(again.folder, Some(dir.0.join(tr!("{name} media", name = "premiere"))));
    }

    #[test]
    fn what_is_off_is_off_in_the_other_program() {
        let dir = Folder::new("off");
        let Some(mut p) = edit(&dir) else { return eprintln!("FFmpeg missing: test skipped") };
        // The first film and its sound, the photo, the title, what is inverted; the end of the music.
        let films = &p.video_tracks[2].events;
        let ids = [edit::with_group(&p, films[0].id), vec![films[4].id, p.video_tracks[1].events[0].id, p.video_tracks[0].events[0].id, p.audio_tracks[1].events[1].id]].concat();
        edit::turn(&mut p, &ids, true);
        let rt = Runtime::for_project(&p);
        let frames: Vec<i64> = (0..p.frame_count()).step_by(6).collect();
        let was = played(&p, &frames);
        let of = |p: &Project| {
            let place = |start: Time| (start.seconds() * 30.0).round() as i64;
            let mut all: Vec<(bool, i64, bool)> = p.video_tracks.iter().flat_map(|t| &t.events).map(|e| (true, place(e.start), e.off)).chain(p.audio_tracks.iter().flat_map(|t| &t.events).map(|e| (false, place(e.start), e.off))).collect();
            all.sort();
            all.into_iter().filter(|e| e.2).collect::<Vec<_>>()
        };
        let check = |program: Program, form: Form, name: &str, kept: usize| {
            let written = sent(&p, &rt, program, form, dir.0.join(name), (true, true));
            assert_eq!((written.left.lost(), written.left.off), (0, 0), "{form:?}: {:?}", written.left.lines());
            let mut back = open(&written.files[0], &[], &|_, _| {}).unwrap();
            // An OTIO file has no frame: that of its first picture is taken, which is upright here.
            (back.project.settings.width, back.project.settings.height) = (p.settings.width, p.settings.height);
            let there = of(&back.project);
            assert!(there.len() == kept && there.iter().all(|e| of(&p).contains(e)), "{form:?}: {there:?} for {:?}", of(&p));
            let now = played(&back.project, &frames);
            for (i, (a, b)) in frames.iter().zip(was.0.iter().zip(&now.0)) {
                assert!(apart(a, b) < 2.0, "{form:?}, frame {i}: {:.2}", apart(a, b));
            }
            for (k, d) in unlike(&was.1, &now.1).into_iter().enumerate() {
                // The shape of a fade is not always the same.
                assert!(d < if k == 7 { 0.05 } else { 0.02 }, "{form:?}, {} s: {d:.3}", k as f32 / 2.0);
            }
        };
        std::thread::scope(|s| {
            s.spawn(|| check(Program::CapCut, Form::CapCut, "cut", 6));
            s.spawn(|| check(Program::FinalCut, Form::Fcpx, "final.fcpxml", 6));
            s.spawn(|| check(Program::Premiere, Form::Fcp7, "premiere.xml", 6));
            // Its titles are pictures.
            s.spawn(|| check(Program::Kdenlive, Form::Otio, "kden.otio", 5));
        });
        // A list has no word for it, and finished clips are what is seen.
        let list = sent(&p, &rt, Program::Other, Form::Edl, dir.0.join("list.edl"), (false, true));
        assert_eq!(list.left.off, 5);
        let clips = sent(&p, &rt, Program::Other, Form::Clips, dir.0.join("out"), (true, true));
        assert!(!clips.files.iter().any(|f| f.extension().is_some_and(|e| e == "srt")), "{:?}", clips.files);
    }

    #[test]
    fn what_is_beneath_a_rendered_picture_is_still_seen() {
        let dir = Folder::new("clear");
        let Some(mut p) = edit(&dir) else { return eprintln!("FFmpeg missing: test skipped") };
        p.video_tracks[0].events.truncate(1);
        // Its words come one after the other: its pictures are not all the same.
        p.video_tracks[0].events[0].fx[0].params.insert("anim_in".into(), ParamValue::Choice(1));
        let rt = Runtime::for_project(&p);
        let written = sent(&p, &rt, Program::Other, Form::Fcp7, dir.0.join("clear.xml"), (true, false));
        let title = written.files.iter().chain(&std::fs::read_dir(written.folder.as_ref().unwrap()).unwrap().map(|e| e.unwrap().path()).collect::<Vec<_>>()).find(|f| f.to_string_lossy().contains("Color")).cloned().unwrap();
        assert_eq!(title.extension().unwrap(), "mov");
        assert!(rveg_media::probe(&title).unwrap().video.unwrap().has_alpha());
        let back = open(&written.files[0], &[], &|_, _| {}).unwrap();
        let frames: Vec<i64> = (6..42).step_by(4).collect();
        let (was, now) = (played(&p, &frames).0, played(&back.project, &frames).0);
        for (i, (a, b)) in frames.iter().zip(was.iter().zip(&now)) {
            let most = if *i < 15 { 15.0 } else { 2.0 };
            assert!(apart(a, b) < most, "frame {i}: {:.2}", apart(a, b));
        }
    }

    /// Another program opens the first picture only: it needs a movie of them all.
    #[test]
    fn numbered_pictures_are_given_as_a_movie() {
        let dir = Folder::new("numbered");
        let Some(tools) = rveg_media::tools() else { return eprintln!("FFmpeg missing: test skipped") };
        let made = rveg_media::command(&tools.ffmpeg)
            .args(["-v", "error", "-f", "lavfi", "-i", "testsrc2=s=320x180:r=30:d=2,format=rgb24", "-start_number", "1"])
            .arg(dir.0.join("shot_%03d.png"))
            .status();
        assert!(made.unwrap().success());
        let mut p = Project::new(ProjectSettings { width: 320, height: 180, frame_rate: FrameRate::FPS_30, ..Default::default() });
        let first = dir.0.join("shot_001.png");
        let render = p.add_media("shot_[001-060].png", MediaSource::File { path: first.clone() });
        p.media[0].reading = Reading::pictures(FrameRate::FPS_30);
        let photo = p.add_media("shot_001.png", MediaSource::File { path: first });
        let track = p.new_id();
        let mut track = VideoTrack::new(track, "V");
        for (at, media, from) in [(0.0, render, 0.5), (1.0, photo, 0.0)] {
            let mut e = VideoEvent::new(p.new_id(), media, s(at), s(1.0));
            e.take_offset = s(from);
            track.add(e);
        }
        p.video_tracks.push(track);
        let rt = Runtime::for_project(&p);
        let frames = [0, 7, 20, 29, 40];
        let was = played(&p, &frames).0;
        for (program, form, file) in [(Program::Premiere, Form::Fcp7, "premiere.xml"), (Program::CapCut, Form::CapCut, "cut"), (Program::Resolve, Form::Otio, "resolve.otio")] {
            let written = sent(&p, &rt, program, form, dir.0.join(file), (true, false));
            assert_eq!((written.left.numbered, written.left.missing), (0, 0), "{form:?}: {:?}", written.left);
            let back = open(&written.files[0], &[], &|_, _| {}).unwrap();
            for (n, (a, b)) in frames.iter().zip(was.iter().zip(&played(&back.project, &frames).0)) {
                assert!(apart(a, b) < 6.0, "{form:?}, frame {n}: {:.2}", apart(a, b));
            }
        }
        // Without any movie, it is said.
        let written = sent(&p, &rt, Program::Premiere, Form::Fcp7, dir.0.join("bare.xml"), (false, false));
        assert_eq!(written.left.numbered, 1);
    }

    #[test]
    fn a_folder_of_finished_clips_is_the_whole_timeline() {
        let dir = Folder::new("clips");
        let Some(p) = edit(&dir) else { return eprintln!("FFmpeg missing: test skipped") };
        let rt = Runtime::for_project(&p);
        let written = sent(&p, &rt, Program::Other, Form::Clips, dir.0.join("out"), (true, true));
        let named = |end: &str| written.files.iter().filter(|f| f.extension().is_some_and(|e| e == end)).collect::<Vec<_>>();
        // Five cuts, then what is alone at the end; two tracks of sound; the words.
        assert_eq!((named("mp4").len(), named("wav").len(), named("srt").len()), (6, 2, 1), "{:?}", written.files);
        assert!(std::fs::read_to_string(named("srt")[0]).unwrap().contains("Hello & you"));
        // One after the other, with the sounds from the beginning, they are the same.
        let mut q = Project::new(p.settings.clone());
        q.add_video_track("V");
        let mut at = Time::ZERO;
        let mut put = |q: &mut Project, path: &Path, track: Option<usize>| {
            let media = q.add_media("", MediaSource::File { path: path.to_owned() });
            let long = rveg_media::probe(path).unwrap();
            let length = long.video.as_ref().map_or(s(8.0), |v| p.settings.frame_rate.time_of_frame((v.duration.unwrap().seconds() * 30.0).round() as i64));
            let start = if track.is_none() { at } else { Time::ZERO };
            if long.video.is_some() {
                let e = VideoEvent::new(q.new_id(), media, at, length);
                q.video_tracks[0].add(e);
                at += length;
            }
            if !long.audio.is_empty() {
                let track = track.unwrap_or(0);
                while q.audio_tracks.len() <= track {
                    q.add_audio_track("A");
                }
                let e = AudioEvent::new(q.new_id(), media, start, length);
                q.audio_tracks[track].add(e);
            }
        };
        named("mp4").into_iter().for_each(|f| put(&mut q, f, None));
        named("wav").into_iter().enumerate().for_each(|(k, f)| put(&mut q, f, Some(k + 1)));
        assert_eq!(q.frame_count(), p.frame_count());
        let mut silent = p.clone();
        silent.video_tracks[0].events.retain(|e| !crate::subtitles::is_title_clip(&p, e));
        let frames: Vec<i64> = (0..p.frame_count()).step_by(9).collect();
        let (was, now) = (played(&silent, &frames), played(&q, &frames));
        for (i, (a, b)) in frames.iter().zip(was.0.iter().zip(&now.0)) {
            assert!(apart(a, b) < 3.0, "frame {i}: {:.2}", apart(a, b));
        }
        for (k, d) in unlike(&was.1, &now.1).into_iter().enumerate() {
            assert!(d < 0.02, "{} s: {d:.3}", k as f32 / 2.0);
        }
    }

    #[test]
    fn nothing_is_left_of_what_is_stopped_and_a_source_is_never_replaced() {
        let dir = Folder::new("stopped");
        let Some(p) = edit(&dir) else { return eprintln!("FFmpeg missing: test skipped") };
        let rt = Runtime::for_project(&p);
        let to = |form: Form, name: &str| Sending { program: Program::Other, form, to: dir.0.join(name), base: None, render: true, texts: true };
        let progress = Progress::default();
        progress.cancel.store(true, Ordering::Relaxed);
        for (form, name) in [(Form::Fcpx, "a.fcpxml"), (Form::CapCut, "b"), (Form::Clips, "c")] {
            assert_eq!(send(&p, &rt, &to(form, name), &progress, &|_, _| {}, &render).map(|w| w.rendered), Err(crate::export::CANCELLED.to_owned()));
        }
        // On the way too, once some of it was made.
        for (form, name) in [(Form::Fcpx, "a.fcpxml"), (Form::CapCut, "b"), (Form::Clips, "c")] {
            let (progress, asked) = (Progress::default(), std::sync::atomic::AtomicUsize::new(0));
            let begun = |plan: &dyn Fn() -> crate::Node, coding: &rveg_video::Coding| {
                progress.cancel.fetch_or(asked.fetch_add(1, Ordering::Relaxed) == 50, Ordering::Relaxed);
                render(plan, coding)
            };
            assert!(send(&p, &rt, &to(form, name), &progress, &|_, _| {}, &begun).is_err(), "{form:?}, {asked:?}");
        }
        assert_eq!(std::fs::read_dir(&dir.0).unwrap().count(), 4);
        // Not among files that are something else.
        let own = dir.0.join(tr!("{name} media", name = "a"));
        std::fs::create_dir_all(&own).unwrap();
        std::fs::write(own.join("mine.txt"), "x").unwrap();
        assert_ne!(beside(&to(Form::Fcpx, "a.fcpxml")), own);
        std::fs::rename(own.join("mine.txt"), own.join("012 film.mov")).unwrap();
        assert_eq!(beside(&to(Form::Fcpx, "a.fcpxml")), own);
    }
}
