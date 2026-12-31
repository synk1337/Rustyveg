//! Numbered pictures through the whole engine: saved, gathered, given in a template and exported.

use std::path::{Path, PathBuf};

use rveg_core::{FrameRate, Time};
use rveg_media::Series;
use rveg_video::{Fields, Reading};

use crate::archive::tests::folder;
use crate::document::{self, View};
use crate::model::{MediaSource, Project, ProjectSettings, VideoEvent};
use crate::{Id, Runtime, gather, template};

fn s(x: f64) -> Time {
    Time::from_seconds(x)
}

/// Pictures that are not some, for what does not open them.
fn written(dir: &Path, numbers: impl IntoIterator<Item = u32>) -> PathBuf {
    std::fs::create_dir_all(dir).unwrap();
    let file = |n: u32| dir.join(format!("shot {n:03}.png"));
    let all: Vec<u32> = numbers.into_iter().collect();
    all.iter().for_each(|n| std::fs::write(file(*n), format!("picture {n}")).unwrap());
    file(all[0])
}

/// A project that shows these pictures as one video, at 24 pictures a second, and their first one as a photo.
fn project(first: &Path) -> (Project, [Id; 2]) {
    let mut p = Project::new(ProjectSettings { width: 64, height: 48, frame_rate: FrameRate::FPS_24, ..Default::default() });
    let file = || MediaSource::File { path: first.to_owned() };
    let ids = [p.add_media("Render", file()), p.add_media("Photo", file())];
    p.media[0].reading = Reading::pictures(FrameRate::FPS_24);
    p.add_video_track("V");
    for (n, media) in ids.into_iter().enumerate() {
        let id = p.new_id();
        p.video_tracks[0].events.push(VideoEvent::new(id, media, s(n as f64), s(1.0)));
    }
    (p, ids)
}

fn path(p: &Project, id: Id) -> PathBuf {
    match &p.media_item(id).unwrap().source {
        MediaSource::File { path } => path.clone(),
        other => panic!("{other:?}"),
    }
}

fn names(files: impl IntoIterator<Item = PathBuf>) -> Vec<String> {
    files.into_iter().map(|f| f.file_name().unwrap().to_string_lossy().into_owned()).collect()
}

#[test]
fn how_a_media_is_read_is_in_the_project() {
    let (mut p, ids) = project(Path::new("C:/render/shot 001.png"));
    let text = document::to_json(&p);
    assert!(text.contains("\"version\": 12"));
    assert_eq!(document::from_json(&text).unwrap(), p);
    p.media[0].reading = Reading { fields: Fields::Bottom, ..Default::default() };
    assert_eq!(document::from_json(&document::to_json(&p)).unwrap(), p);
    // Read as everyone does: an older Rustyveg can open it.
    p.media[0].reading = Reading::default();
    let text = document::to_json(&p);
    assert!(!text.contains("\"version\": 12") && !text.contains("reading"));

    // A damaged frame rate.
    for rate in [(0, 1), (24, 0), (4_000_000_000, 1)] {
        let mut p = project(Path::new("shot 001.png")).0;
        p.media[0].reading.pictures = Some(FrameRate { num: rate.0, den: rate.1 });
        let read = document::from_json(&document::to_json(&p)).unwrap();
        assert_eq!(read.media_item(ids[0]).unwrap().reading.pictures, Some(FrameRate::FPS_25), "{rate:?}");
        assert_eq!(read.validate(), Ok(()));
    }
}

#[test]
fn a_gathered_project_has_all_the_pictures() {
    let dir = folder("gather-series");
    // The third one is missing.
    let first = written(&dir.join("render"), [1, 2, 4, 5]);
    let (p, ids) = project(&first);
    let rt = Runtime::new(Default::default());
    let found = gather::look(&p, &rt);
    assert!(found.missing.is_empty(), "{:?}", found.missing);
    let to = dir.join("Mine");
    let made = gather::gather(&p, &View::default(), &rt, &found, &Default::default(), &to, &Default::default()).unwrap();
    // The photo too: it is a file of its own.
    assert_eq!((made.files, made.left.len()), (5, 0));
    let mut read = Runtime::new(Default::default());
    read.base_dir = Some(to.clone());
    let q = document::load(&made.project).unwrap();
    let series = q.media_item(ids[0]).unwrap().series(&read).unwrap();
    assert_eq!(names(series.files()), ["shot 001.png", "shot 002.png", "shot 004.png", "shot 005.png"]);
    assert!(series.first().starts_with(to.join("Media")) && std::fs::read(series.files().last().unwrap()).unwrap() == b"picture 5");
    let photo = read.resolve(&path(&q, ids[1]));
    assert!(photo.is_file() && photo != series.first(), "{photo:?}");
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_template_brings_all_the_pictures_of_an_animated_logo() {
    let dir = folder("template-series");
    let first = written(&dir.join("logo 2"), [8, 9, 10, 12]);
    let (mut p, ids) = project(&first);
    p.media.iter_mut().for_each(|m| m.stays = Some(true));
    let rt = Runtime::new(Default::default());
    let made = template::make(&p, &rt, &Default::default());
    assert_eq!(made.files.len(), 5, "{:?}", made.files);
    let file = dir.join("mine.rvegt");
    template::write(&file, &template::About::of(&made.project, &rt, "Mine"), &made, None).unwrap();
    let media = dir.join("media");
    let (_, q) = template::open(&file, &media).unwrap();
    let series = Series::from(&path(&q, ids[0])).unwrap();
    assert_eq!((series.pictures(), series.frames(), series.missing()), (4, 5, 1), "{series:?}");
    assert_eq!(series.files().map(|f| std::fs::read_to_string(f).unwrap()).collect::<Vec<_>>(), ["picture 8", "picture 9", "picture 10", "picture 12"]);
    assert_eq!(std::fs::read(path(&q, ids[1])).unwrap(), b"picture 8");
    assert_eq!(q.media_item(ids[0]).unwrap().reading, Reading::pictures(FrameRate::FPS_24));
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn numbered_pictures_are_seen_at_their_time() {
    let Some(tools) = rveg_media::tools() else { return eprintln!("FFmpeg missing: test skipped") };
    let dir = folder("open-series");
    let made = rveg_media::command(&tools.ffmpeg)
        .args(["-v", "error", "-f", "lavfi", "-i", "color=c=black:s=64x48:r=24:d=1,format=gray,geq=lum=16+8*N", "-pix_fmt", "rgb24", "-start_number", "1"])
        .arg(dir.join("shot %03d.png"))
        .status();
    assert!(made.unwrap().success());
    let (mut p, ids) = project(&dir.join("shot 001.png"));
    let mut rt = Runtime::for_project(&p);
    assert_eq!((rt.duration(ids[0]), rt.duration(ids[1])), (Some(s(1.0)), None));
    let seen = |rt: &Runtime, frame: i64| (rt.video(ids[0]).frame(frame).get(32, 24).g * 255.0 - 16.0) / 8.0;
    assert!((0..24).all(|n| (seen(&rt, n) - n as f32).abs() < 0.3));
    // Shown twice as slowly: the same pictures, in twice the time.
    p.media[0].reading = Reading::pictures(FrameRate::new(12, 1));
    rt.sync(&p);
    assert_eq!((rt.duration(ids[0]), rt.video_format(ids[0])), (Some(s(2.0)), Some((64, 48, FrameRate::new(12, 1)))));
    assert!((seen(&rt, 23) - 23.0).abs() < 0.3);
    // One more picture: the project sees it when it opens again.
    std::fs::copy(dir.join("shot 024.png"), dir.join("shot 025.png")).unwrap();
    rt = Runtime::for_project(&p);
    assert_eq!(rt.duration(ids[0]), Some(FrameRate::new(12, 1).time_of_frame(25)));
    std::fs::remove_dir_all(dir).unwrap();
}
