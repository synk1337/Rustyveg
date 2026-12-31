//! Files dragged in from Explorer: their ghost on the timeline while hovering, then dropping them
//! where they are released (like Vegas).
//!
//! During a file drag, Windows does not send the mouse position to the window (winit only
//! reports the files entering and being dropped): it is read from the system. Each file's size
//! (image, sound, duration) comes from `ffprobe`, on a separate thread, so that hovering stays
//! smooth; meanwhile, the ghost takes the duration of a still image.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, Sender, channel};

use eframe::egui;
use rveg_core::tr;
use rveg_engine::document;
use rveg_engine::edit::{DEFAULT_STILL_LENGTH, Footprint};
use rveg_engine::streams::Stream;
use rveg_media::AudioInfo;

/// Files dragged over the window, at this frame.
pub struct FileDrag {
    /// Name and size of each file (`None`: still being read).
    pub items: Vec<(String, Option<Footprint>)>,
    /// Mouse position (interface points).
    pub pos: Option<egui::Pos2>,
}

pub struct Files {
    known: HashMap<PathBuf, Option<Footprint>>,
    tx: Sender<(PathBuf, Footprint)>,
    rx: Receiver<(PathBuf, Footprint)>,
}

impl Default for Files {
    fn default() -> Files {
        let (tx, rx) = channel();
        Files { known: HashMap::new(), tx, rx }
    }
}

/// A `.rveg` project (when dropped, it is opened instead of being placed), like the edits of other
/// programs.
pub fn is_project(path: &Path) -> bool {
    path.extension().and_then(|e| e.to_str()).is_some_and(|e| e.eq_ignore_ascii_case(document::EXTENSION))
}

impl Files {
    /// The media hovering over the window (none: `None`). `open`: the size of a file that is
    /// already a media of the project.
    pub fn hover(&mut self, ctx: &egui::Context, open: impl Fn(&Path) -> Option<Footprint>) -> Option<FileDrag> {
        while let Ok((path, footprint)) = self.rx.try_recv() {
            self.known.insert(path, Some(footprint));
        }
        let paths: Vec<PathBuf> = ctx.input(|i| i.raw.hovered_files.iter().filter_map(|f| f.path.clone()).filter(|p| !is_project(p) && !rveg_engine::exchange::is_edit(p)).collect());
        if paths.is_empty() {
            self.known.retain(|_, f| f.is_none());
            return None;
        }
        for path in &paths {
            if crate::app::is_photo(path) {
                // Their folder may have hundreds.
                self.known.insert(path.clone(), Some(Footprint { video: true, sounds: Vec::new(), length: DEFAULT_STILL_LENGTH }));
            } else if !self.known.contains_key(path) && open(path).is_none() {
                self.known.insert(path.clone(), None);
                let (tx, path, ctx) = (self.tx.clone(), path.clone(), ctx.clone());
                std::thread::spawn(move || {
                    probe_footprint(&path, |footprint| {
                        let _ = tx.send((path.clone(), footprint));
                        ctx.request_repaint();
                    });
                });
            }
        }
        // Windows sends nothing during the drag: we repaint to follow the mouse.
        ctx.request_repaint();
        let items = paths.iter().map(|p| (p.file_name().map_or(tr!("media").into(), |n| n.to_string_lossy().into_owned()), open(p).or_else(|| self.known.get(p).cloned().flatten()))).collect();
        Some(FileDrag { items, pos: pointer(ctx) })
    }
}

/// Tells what a file will become once placed, according to `ffprobe` (unreadable: a still image).
/// With several sounds, all of them first, then only those that will come.
pub fn probe_footprint(path: &Path, mut tell: impl FnMut(Footprint)) {
    let Ok(info) = rveg_media::probe(path) else {
        return tell(Footprint { video: true, sounds: Vec::new(), length: DEFAULT_STILL_LENGTH });
    };
    let length = match &info.video {
        Some(v) if v.still => None,
        Some(v) => v.duration.or(info.duration),
        None => info.audio.iter().filter_map(|a| a.duration).max().or(info.duration),
    };
    let several = info.audio.len() > 1;
    let stream = |a: &AudioInfo| Stream { index: a.index, name: if several { a.name.clone() } else { String::new() } };
    let mut footprint = Footprint { video: info.video.is_some() || info.audio.is_empty(), sounds: info.audio.iter().map(stream).collect(), length: length.unwrap_or(DEFAULT_STILL_LENGTH) };
    tell(footprint.clone());
    if several {
        footprint.sounds = rveg_media::likely_sounds(path, &info.audio).into_iter().map(stream).collect();
        tell(footprint);
    }
}

/// Mouse position in interface points, read from the system (during a file drag, egui's is
/// frozen); on platforms other than Windows, egui's last known one.
pub fn pointer(ctx: &egui::Context) -> Option<egui::Pos2> {
    let from_os = os::cursor().and_then(|(x, y)| {
        // Inner edge of the window, in points (interface zoom included, as here).
        let inner = ctx.input(|i| i.viewport().inner_rect)?;
        let ppp = ctx.pixels_per_point();
        Some(egui::pos2(x as f32 / ppp, y as f32 / ppp) - inner.min.to_vec2())
    });
    from_os.or_else(|| ctx.input(|i| i.pointer.latest_pos()))
}

#[cfg(windows)]
mod os {
    #[repr(C)]
    struct Point {
        x: i32,
        y: i32,
    }

    #[link(name = "user32")]
    unsafe extern "system" {
        fn GetCursorPos(point: *mut Point) -> i32;
    }

    /// Mouse position on the screen, in pixels.
    pub fn cursor() -> Option<(i32, i32)> {
        let mut p = Point { x: 0, y: 0 };
        // SAFETY: `p` is a valid POINT, which Windows fills in.
        (unsafe { GetCursorPos(&mut p) } != 0).then_some((p.x, p.y))
    }
}

#[cfg(not(windows))]
mod os {
    pub fn cursor() -> Option<(i32, i32)> {
        None
    }
}
