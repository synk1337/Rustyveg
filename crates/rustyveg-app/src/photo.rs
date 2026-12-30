//! The picture shown, as a photo: written to a file, or copied for another program to paste.
//!
//! It is the picture of the project (or of the media looked at in the source viewer) at the cursor,
//! rendered again apart: at the size of the project and from the original files, with everything an
//! export has, whatever the quality of the preview, and without what the editor draws on it. An HDR
//! project gives what its preview shows: a photo is seen on ordinary screens.
//!
//! PNG loses nothing, and may keep what is transparent; JPEG is lighter.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::{Receiver, Sender, channel};

use eframe::egui;
use rveg_core::Time;
use rveg_core::i18n::tr;
use rveg_engine::{Project, Quality, Runtime, plan_frame};
use rveg_media::convert::{PhotoKind, write_photo, write_picture};
use rveg_video::Coding;

use crate::gpu;

/// The choices of the user, kept from one start to the next.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Options {
    /// Where no clip covers the frame, the photo is transparent (PNG) instead of black.
    pub clear: bool,
    /// The photo also joins the media of the project.
    pub keep: bool,
    /// The last one was a JPEG: the next one is offered as such.
    pub jpeg: bool,
}

/// The picture to take.
pub struct Shot {
    pub project: Arc<Project>,
    pub rt: Arc<Runtime>,
    pub frame: i64,
    /// Name of the file offered, without its extension.
    pub name: String,
}

/// What became of one.
pub enum Done {
    Saved(PathBuf),
    Copied(egui::ColorImage),
    Failed(String),
}

pub struct Photos {
    pub options: Options,
    /// Where the last one went, since the start.
    pub folder: Option<PathBuf>,
    /// Those being made.
    left: usize,
    tx: Sender<Done>,
    rx: Receiver<Done>,
}

impl Photos {
    pub fn new(options: Options) -> Photos {
        let (tx, rx) = channel();
        Photos { options, folder: None, left: 0, tx, rx }
    }

    pub fn is_busy(&self) -> bool {
        self.left > 0
    }

    /// Makes the photo in the background: in the file `to`, or to be copied.
    pub fn take(&mut self, shot: Shot, to: Option<PathBuf>, gpu: &gpu::Shared, ctx: &egui::Context) {
        self.left += 1;
        let (tx, gpu, ctx, clear) = (self.tx.clone(), gpu.clone(), ctx.clone(), self.options.clear);
        std::thread::spawn(move || {
            let done = match &to {
                Some(to) => match save(&shot, to, clear, &gpu) {
                    Ok(()) => Done::Saved(to.clone()),
                    Err(e) => Done::Failed(e),
                },
                None => Done::Copied(seen(&shot, &gpu)),
            };
            let _ = tx.send(done);
            ctx.request_repaint();
        });
    }

    /// Those done since the last time (`wait`: all of them, for captures).
    pub fn poll(&mut self, wait: bool) -> Vec<Done> {
        let mut out = Vec::new();
        while self.left > 0 {
            let Some(done) = (if wait { self.rx.recv().ok() } else { self.rx.try_recv().ok() }) else { break };
            self.left -= 1;
            out.push(done);
        }
        out
    }
}

/// The picture as the preview shows it, in full quality.
fn seen(shot: &Shot, gpu: &gpu::Shared) -> egui::ColorImage {
    gpu.picture(&|| plan_frame(&shot.project, &shot.rt, shot.frame, Quality::FULL), shot.project.settings.hdr.as_ref())
}

fn save(shot: &Shot, to: &Path, clear: bool, gpu: &gpu::Shared) -> Result<(), String> {
    if rveg_engine::export::is_a_source(&shot.project, &shot.rt, to) {
        return Err(tr(rveg_engine::export::IS_A_SOURCE).into());
    }
    let kind = kind_of(to);
    if clear && kind == PhotoKind::Png {
        let quality = Quality { clear: true, ..Quality::FULL };
        let coding = Coding { deep: false, tall: false, hdr: None, alpha: true };
        let pixels = gpu.render_coded(&|| plan_frame(&shot.project, &shot.rt, shot.frame, quality), &coding);
        let s = &shot.project.settings;
        return write_picture(&pixels, (s.width, s.height), to);
    }
    let picture = seen(shot, gpu);
    let rgb: Vec<u8> = picture.pixels().iter().flat_map(|p| [p.r(), p.g(), p.b()]).collect();
    let [w, h] = picture.resolution();
    write_photo(&rgb, (w as u32, h as u32), to, kind)
}

/// What the name of a file asks for.
pub fn kind_of(path: &Path) -> PhotoKind {
    let jpeg = path.extension().is_some_and(|e| ["jpg", "jpeg", "jpe", "jfif"].iter().any(|j| e.eq_ignore_ascii_case(j)));
    if jpeg { PhotoKind::Jpeg } else { PhotoKind::Png }
}

/// The name of a photo of `what` at `t`: "Night drive 00-00-12-05". The system refuses some characters
/// in the name of a file.
pub fn name(what: &str, rate: rveg_core::FrameRate, t: Time) -> String {
    let clean: String = format!("{what} {}", rate.timecode(t)).chars().map(|c| if c.is_control() || "<>:\"/\\|?*;".contains(c) { '-' } else { c }).collect();
    clean.trim_start_matches(['.', ' ']).trim_end().to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use rveg_core::{FrameRate, ParamValue, PluginRef};
    use rveg_engine::{MediaSource, ProjectSettings, VideoEvent};

    /// A red square in the middle of a wide frame, and nothing on its sides.
    fn square() -> Shot {
        let mut p = Project::new(ProjectSettings { width: 64, height: 36, ..Default::default() });
        let params = [("color".to_owned(), ParamValue::Color([1.0, 0.0, 0.0, 1.0]))].into_iter().collect();
        let red = p.add_media("red", MediaSource::VideoGenerator { generator: PluginRef::new("rveg.gen.solid", params), width: 36, height: 36 });
        let id = p.new_id();
        p.add_video_track("V").add(VideoEvent::new(id, red, Time::ZERO, Time::from_seconds(2.0)));
        let rt = Arc::new(Runtime::for_project(&p));
        Shot { project: Arc::new(p), rt, frame: 3, name: "square".into() }
    }

    #[test]
    fn a_photo_is_the_picture_of_the_project() {
        if rveg_media::tools().is_none() {
            return;
        }
        let folder = std::env::temp_dir().join(format!("rustyveg-photos-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let (shot, cpu) = (square(), gpu::Shared::default());
        let read = |file: &Path| rveg_media::open(file, 48_000, 2, FrameRate::FPS_30).unwrap().video.unwrap().frame(0);
        // Red in the middle; on the sides, black, or nothing if asked.
        for (file, clear, side) in [("a.png", false, 1.0), ("b.png", true, 0.0), ("c.jpg", true, 1.0)] {
            let to = folder.join(file);
            save(&shot, &to, clear, &cpu).unwrap();
            let f = read(&to);
            assert_eq!(f.size(), (64, 36), "{file}");
            let (middle, edge) = (f.get(32, 18), f.get(2, 18));
            assert!(middle.r > 0.97 && middle.g < 0.03 && middle.a == 1.0, "{file}: {middle:?}");
            assert!((edge.a - side).abs() < 0.01 && edge.r < 0.03, "{file}: {edge:?}");
        }
        // Copied, it is the same.
        let copied = seen(&shot, &cpu);
        assert_eq!((copied.resolution(), copied.pixels()[18 * 64 + 32], copied.pixels()[0]), ([64, 36], egui::Color32::RED, egui::Color32::BLACK));
        let _ = std::fs::remove_dir_all(&folder);
    }

    #[test]
    fn a_photo_never_replaces_a_media_of_the_project() {
        let folder = std::env::temp_dir().join(format!("rustyveg-photos-source-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let file = folder.join("mine.png");
        std::fs::write(&file, rveg_video::png::encode_rgb8(1, 1, &[9, 9, 9])).unwrap();
        let mut shot = square();
        Arc::make_mut(&mut shot.project).add_media("mine", MediaSource::File { path: file.clone() });
        let before = std::fs::read(&file).unwrap();
        assert!(save(&shot, &file, false, &gpu::Shared::default()).is_err());
        assert_eq!(std::fs::read(&file).unwrap(), before);
        let _ = std::fs::remove_dir_all(&folder);
    }

    #[test]
    fn the_name_of_a_photo_says_where_it_was_taken() {
        assert_eq!(name("Night drive", FrameRate::new(30, 1), Time::from_seconds(12.0)), "Night drive 00-00-12-00");
        assert_eq!(name("a/b: \"c\"?", FrameRate::new(30, 1), Time::ZERO), "a-b- -c-- 00-00-00-00");
        assert_eq!(name("..", FrameRate::new(30, 1), Time::ZERO), "00-00-00-00");
    }

    #[test]
    fn the_extension_says_what_is_written() {
        for (file, kind) in [("a.png", PhotoKind::Png), ("a.JPG", PhotoKind::Jpeg), ("a.jpeg", PhotoKind::Jpeg), ("a", PhotoKind::Png), ("a.b.jpg", PhotoKind::Jpeg)] {
            assert_eq!(kind_of(Path::new(file)), kind, "{file}");
        }
    }
}
