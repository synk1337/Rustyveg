//! Fichiers glissés depuis l'Explorateur : leur fantôme sur la timeline pendant le survol, puis
//! leur pose là où on les lâche (comme Vegas).
//!
//! Pendant un glisser de fichiers, Windows n'envoie pas la position de la souris à la fenêtre
//! (winit ne signale que l'entrée des fichiers et leur dépôt) : on la lit au système. La place de
//! chaque fichier (image, son, durée) vient de `ffprobe`, sur un fil à part, pour que le survol
//! reste fluide ; en attendant, le fantôme prend la durée d'une image fixe.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, Sender, channel};

use eframe::egui;
use rveg_engine::document;
use rveg_engine::edit::{DEFAULT_STILL_LENGTH, Footprint};

/// Fichiers glissés au-dessus de la fenêtre, à cette image.
pub struct FileDrag {
    /// Nom et place de chaque fichier (`None` : encore en lecture).
    pub items: Vec<(String, Option<Footprint>)>,
    /// Position de la souris (points de l'interface).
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

/// Un projet `.rveg` (glissé, il s'ouvre au lieu d'être posé).
pub fn is_project(path: &Path) -> bool {
    path.extension().and_then(|e| e.to_str()).is_some_and(|e| e.eq_ignore_ascii_case(document::EXTENSION))
}

impl Files {
    /// Les médias qui survolent la fenêtre (aucun : `None`).
    pub fn hover(&mut self, ctx: &egui::Context) -> Option<FileDrag> {
        while let Ok((path, footprint)) = self.rx.try_recv() {
            self.known.insert(path, Some(footprint));
        }
        let paths: Vec<PathBuf> = ctx.input(|i| i.raw.hovered_files.iter().filter_map(|f| f.path.clone()).filter(|p| !is_project(p)).collect());
        if paths.is_empty() {
            self.known.retain(|_, f| f.is_none());
            return None;
        }
        for path in &paths {
            if !self.known.contains_key(path) {
                self.known.insert(path.clone(), None);
                let (tx, path, ctx) = (self.tx.clone(), path.clone(), ctx.clone());
                std::thread::spawn(move || {
                    let footprint = probe_footprint(&path);
                    let _ = tx.send((path, footprint));
                    ctx.request_repaint();
                });
            }
        }
        // Windows n'envoie rien pendant le glisser : on redessine pour suivre la souris.
        ctx.request_repaint();
        let items = paths.iter().map(|p| (p.file_name().map_or("média".into(), |n| n.to_string_lossy().into_owned()), self.known[p])).collect();
        Some(FileDrag { items, pos: pointer(ctx) })
    }
}

/// Ce que donnera un fichier une fois posé, d'après `ffprobe` (illisible : une image fixe).
pub fn probe_footprint(path: &Path) -> Footprint {
    let Ok(info) = rveg_media::probe(path) else {
        return Footprint { video: true, audio: false, length: DEFAULT_STILL_LENGTH };
    };
    let audio = info.audio.is_some();
    let length = match &info.video {
        Some(v) if v.still => None,
        Some(v) => v.duration.or(info.duration),
        None => info.audio.as_ref().and_then(|a| a.duration).or(info.duration),
    };
    Footprint { video: info.video.is_some() || !audio, audio, length: length.unwrap_or(DEFAULT_STILL_LENGTH) }
}

/// Position de la souris en points de l'interface, lue au système (pendant un glisser de
/// fichiers, celle d'egui est figée) ; ailleurs qu'à Windows, la dernière connue d'egui.
pub fn pointer(ctx: &egui::Context) -> Option<egui::Pos2> {
    let from_os = os::cursor().and_then(|(x, y)| {
        // Bord intérieur de la fenêtre, en points (zoom de l'interface compris, comme ici).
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

    /// Position de la souris sur l'écran, en pixels.
    pub fn cursor() -> Option<(i32, i32)> {
        let mut p = Point { x: 0, y: 0 };
        // SAFETY : `p` est un POINT valide, que Windows remplit.
        (unsafe { GetCursorPos(&mut p) } != 0).then_some((p.x, p.y))
    }
}

#[cfg(not(windows))]
mod os {
    pub fn cursor() -> Option<(i32, i32)> {
        None
    }
}
