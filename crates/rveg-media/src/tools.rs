//! Where to find `ffmpeg` and `ffprobe`.
//!
//! Search order: the `RUSTYVEG_FFMPEG` variable (the program or its folder), the executable's
//! folder (FFmpeg shipped with Rustyveg), `PATH`, then the winget folders. The last case covers an
//! FFmpeg installed while the editor or terminal was already running (their `PATH` predates the
//! installation).

use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::OnceLock;

use rveg_core::i18n::n_;
use rveg_core::tr;

#[derive(Clone, Debug)]
pub struct Tools {
    pub ffmpeg: PathBuf,
    pub ffprobe: PathBuf,
}

pub const NO_FFMPEG: &str = n_("FFmpeg not found: install it (winget install Gyan.FFmpeg) or set its folder in RUSTYVEG_FFMPEG");

/// The FFmpeg tools, looked up once and for all.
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

/// Follows links (winget installs symbolic links) without keeping the `\\?\` prefix.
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

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Command without a console window (the editor is a graphical application): each one would open a
/// terminal on the screen.
pub fn command(program: &Path) -> Command {
    let mut c = Command::new(program);
    c.stdin(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        c.creation_flags(CREATE_NO_WINDOW);
    }
    c
}

/// [`command`] for a long work: the editor and its decoders go before it.
pub(crate) fn background(program: &Path) -> Command {
    let mut c = command(program);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const BELOW_NORMAL_PRIORITY_CLASS: u32 = 0x4000;
        c.creation_flags(CREATE_NO_WINDOW | BELOW_NORMAL_PRIORITY_CLASS);
    }
    c
}

/// Room left on the disk of a folder (bytes); `None` if it is not known.
#[cfg(windows)]
pub fn free_space(dir: &Path) -> Option<u64> {
    use std::os::windows::ffi::OsStrExt;
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetDiskFreeSpaceExW(dir: *const u16, available: *mut u64, total: *mut u64, free: *mut u64) -> i32;
    }
    let wide: Vec<u16> = dir.as_os_str().encode_wide().chain([0]).collect();
    let (mut available, mut total, mut free) = (0, 0, 0);
    // SAFETY: a zero-terminated path and three valid integers, as Windows requires.
    (unsafe { GetDiskFreeSpaceExW(wide.as_ptr(), &mut available, &mut total, &mut free) } != 0).then_some(available)
}

#[cfg(not(windows))]
pub fn free_space(_: &Path) -> Option<u64> {
    None
}

/// First useful line of an FFmpeg error output.
pub(crate) fn first_error(stderr: &[u8]) -> String {
    let text = String::from_utf8_lossy(stderr);
    let said = |l: &str| {
        // "[mov,mp4,m4a @ 0000023c] moov atom not found", "C:\\a folder\\file.mp4: Invalid data found".
        let mut l = l.trim();
        while let Some((_, said)) = l.strip_prefix('[').and_then(|l| l.split_once("] ")) {
            l = said;
        }
        match l.rsplit_once(": ") {
            Some((file, said)) if file.contains(['/', '\\']) => said.trim().to_owned(),
            _ => l.trim().to_owned(),
        }
    };
    text.lines().map(said).find(|l| !l.is_empty()).unwrap_or_else(|| tr!("unknown error").to_string()).chars().take(200).collect()
}
