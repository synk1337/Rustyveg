//! Où trouver `ffmpeg` et `ffprobe`.
//!
//! Ordre de recherche : variable `RUSTYVEG_FFMPEG` (le programme ou son dossier), dossier de
//! l'exécutable (FFmpeg livré avec Rustyveg), `PATH`, puis les dossiers de winget. Ce dernier cas
//! couvre un FFmpeg installé pendant que l'éditeur ou le terminal tournait déjà (leur `PATH` date
//! d'avant l'installation).

use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::OnceLock;

#[derive(Clone, Debug)]
pub struct Tools {
    pub ffmpeg: PathBuf,
    pub ffprobe: PathBuf,
}

pub const NO_FFMPEG: &str = "FFmpeg introuvable : installez-le (winget install Gyan.FFmpeg) ou indiquez son dossier dans RUSTYVEG_FFMPEG";

/// Les outils FFmpeg, cherchés une fois pour toutes.
pub fn tools() -> Option<&'static Tools> {
    static TOOLS: OnceLock<Option<Tools>> = OnceLock::new();
    TOOLS.get_or_init(find).as_ref()
}

fn exe(name: &str) -> String {
    if cfg!(windows) { format!("{name}.exe") } else { name.to_owned() }
}

fn in_dir(dir: &Path) -> Option<Tools> {
    let (ffmpeg, ffprobe) = (dir.join(exe("ffmpeg")), dir.join(exe("ffprobe")));
    (ffmpeg.is_file() && ffprobe.is_file()).then(|| Tools { ffmpeg: resolve(ffmpeg), ffprobe: resolve(ffprobe) })
}

/// Suit les liens (winget installe des liens symboliques) sans garder le préfixe `\\?\`.
fn resolve(p: PathBuf) -> PathBuf {
    match fs::canonicalize(&p) {
        Ok(c) => {
            let s = c.to_string_lossy().into_owned();
            match s.strip_prefix(r"\\?\") {
                Some(rest) if !rest.starts_with("UNC") => PathBuf::from(rest),
                _ => c,
            }
        }
        Err(_) => p,
    }
}

fn find() -> Option<Tools> {
    let mut dirs: Vec<PathBuf> = Vec::new();
    if let Some(p) = env::var_os("RUSTYVEG_FFMPEG").map(PathBuf::from) {
        if p.is_dir() {
            dirs.push(p);
        } else if let Some(d) = p.parent() {
            dirs.push(d.to_path_buf());
        }
    }
    if let Some(d) = env::current_exe().ok().and_then(|e| e.parent().map(Path::to_path_buf)) {
        dirs.push(d.join("ffmpeg"));
        dirs.push(d);
    }
    if let Some(path) = env::var_os("PATH") {
        dirs.extend(env::split_paths(&path));
    }
    if let Some(local) = env::var_os("LOCALAPPDATA") {
        let winget = PathBuf::from(local).join("Microsoft").join("WinGet");
        dirs.push(winget.join("Links"));
        if let Ok(packages) = fs::read_dir(winget.join("Packages")) {
            for p in packages.flatten().filter(|p| p.file_name().to_string_lossy().to_lowercase().contains("ffmpeg")) {
                if let Ok(sub) = fs::read_dir(p.path()) {
                    dirs.extend(sub.flatten().map(|s| s.path().join("bin")));
                }
            }
        }
    }
    dirs.iter().find_map(|d| in_dir(d))
}

/// Commande sans fenêtre de console (l'éditeur est une application graphique).
pub(crate) fn command(program: &Path) -> Command {
    let mut c = Command::new(program);
    c.stdin(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        c.creation_flags(CREATE_NO_WINDOW);
    }
    c
}

/// Première ligne utile d'une sortie d'erreur FFmpeg.
pub(crate) fn first_error(stderr: &[u8]) -> String {
    let text = String::from_utf8_lossy(stderr);
    text.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or("erreur inconnue").chars().take(200).collect()
}
