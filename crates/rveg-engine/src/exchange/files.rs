//! Finding the files of an edit: where it says they are, otherwise by their names beside it. An edit
//! is often opened on another computer than the one it was made on.

use std::collections::HashMap;
use std::path::{Component, Path, PathBuf};

/// Folders one inside another below the edit, and files looked at in all: enough for a project, not
/// for a whole disk.
const DEEPEST: usize = 6;
const MOST: usize = 50_000;

/// The path in a URL: `file://localhost/D%3a/Videos/a.mp4`, `file:///Users/…`, or a path as it is.
pub fn of_url(url: &str) -> PathBuf {
    let url = url.trim();
    let Some(rest) = strip_scheme(url) else { return PathBuf::from(url) };
    let (host, path) = match rest.strip_prefix("//") {
        Some(rest) => rest.split_at(rest.find('/').unwrap_or(rest.len())),
        None => ("", rest),
    };
    let path = decoded(path);
    let drive = |p: &str| p.as_bytes().get(1) == Some(&b':') && p.as_bytes()[0].is_ascii_alphabetic();
    if host.len() == 2 && drive(host) {
        // "file://D:/…", as some write it.
        return PathBuf::from(format!("{host}{path}").replace('/', "\\"));
    }
    let bare = path.trim_start_matches('/');
    if drive(bare) {
        return PathBuf::from(bare.replace('/', "\\"));
    }
    if path.starts_with("//") {
        return PathBuf::from(path.replace('/', "\\"));
    }
    if host.is_empty() || host.eq_ignore_ascii_case("localhost") { PathBuf::from(path) } else { PathBuf::from(format!("\\\\{host}{}", path.replace('/', "\\"))) }
}

fn strip_scheme(url: &str) -> Option<&str> {
    let (scheme, rest) = url.split_at_checked(5)?;
    scheme.eq_ignore_ascii_case("file:").then_some(rest)
}

/// `%20` and the like, in UTF-8.
fn decoded(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let code = (bytes[i] == b'%').then(|| text.get(i + 1..i + 3)).flatten().and_then(|hex| u8::from_str_radix(hex, 16).ok());
        out.push(code.unwrap_or(bytes[i]));
        i += if code.is_some() { 3 } else { 1 };
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// The files beside an edit, by their names.
pub struct Beside {
    folder: PathBuf,
    /// Without case; with and without their extensions.
    named: HashMap<String, Vec<PathBuf>>,
}

impl Beside {
    /// Those in the folder of the file `edit`, in those chosen, and in all their folders.
    pub fn of(edit: &Path, chosen: &[PathBuf]) -> Beside {
        let folder = edit.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new(".")).to_owned();
        let mut named: HashMap<String, Vec<PathBuf>> = HashMap::new();
        // The last one chosen first: that is where they are.
        let mut todo: std::collections::VecDeque<(PathBuf, usize)> = chosen.iter().rev().chain([&folder]).map(|f| (f.clone(), 0)).collect();
        let mut seen = 0;
        while let Some((dir, deep)) = todo.pop_front() {
            for entry in std::fs::read_dir(&dir).into_iter().flatten().flatten() {
                seen += 1;
                if seen > MOST {
                    return Beside { folder, named };
                }
                let path = entry.path();
                // A link could go round in circles.
                match entry.file_type() {
                    Ok(t) if t.is_dir() && deep < DEEPEST && !entry.file_name().to_string_lossy().starts_with('.') => todo.push_back((path, deep + 1)),
                    Ok(t) if !t.is_dir() => {
                        let name = |n: Option<&std::ffi::OsStr>| n.map(|n| n.to_string_lossy().to_lowercase()).unwrap_or_default();
                        let (full, stem) = (name(path.file_name()), name(path.file_stem()));
                        if is_media(&path) {
                            if stem != full {
                                named.entry(stem).or_default().push(path.clone());
                            }
                            named.entry(full).or_default().push(path);
                        }
                    }
                    _ => {}
                }
            }
        }
        Beside { folder, named }
    }

    /// Where the file written as `path`, or only called `name`, is now.
    pub fn find(&self, path: &Path, name: &str) -> Option<PathBuf> {
        if !path.as_os_str().is_empty() {
            let there = if path.is_absolute() { path.to_owned() } else { self.folder.join(path) };
            if there.is_file() {
                return Some(there);
            }
        }
        // As its path was written, on whatever system.
        let written = path.to_string_lossy().replace('\\', "/").to_lowercase();
        let last = written.rsplit('/').next().unwrap_or_default();
        // The name it is given only counts for want of a better one: another file may have it.
        let called = name.trim().to_lowercase();
        let found = self.named.get(if last.is_empty() { called.as_str() } else { last })?;
        // Of several files of that name, the one whose folders are the most like those it was in.
        let alike = |p: &&PathBuf| {
            let folders: Vec<String> = p.components().filter_map(|c| if let Component::Normal(n) = c { Some(n.to_string_lossy().to_lowercase()) } else { None }).collect();
            folders.iter().rev().zip(written.rsplit('/')).take_while(|(a, b)| a == b).count()
        };
        // The first of them, that is the nearest to the edit, when all are the same.
        found.iter().rev().max_by_key(alike).cloned()
    }
}

/// By its extension: a file that is certainly not a video, a sound or a picture does not count.
fn is_media(path: &Path) -> bool {
    const NOT: [&str; 26] = ["xml", "edl", "fcpxml", "txt", "rveg", "rvegt", "prproj", "veg", "drp", "aep", "srt", "vtt", "xmp", "sfk", "sfl", "pek", "cfa", "ims", "json", "ini", "log", "zip", "rar", "pdf", "exe", "dll"];
    path.extension().and_then(|e| e.to_str()).is_some_and(|e| !NOT.iter().any(|n| n.eq_ignore_ascii_case(e)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls_of_every_program_become_paths() {
        let cases = [
            ("file://localhost/D%3a/My%20Videos/%c3%a9t%C3%A9.mp4", "D:\\My Videos\\été.mp4"),
            ("file:///C:/a+b/100%.mp4", "C:\\a+b\\100%.mp4"),
            ("FILE:///D:/x.mov", "D:\\x.mov"),
            ("file:///Volumes/Disk%201/x.mov", "/Volumes/Disk 1/x.mov"),
            ("file:/Users/me/x.mov", "/Users/me/x.mov"),
            ("file://localhost//server/share/x.wav", "\\\\server\\share\\x.wav"),
            ("file://server/share/x.wav", "\\\\server\\share\\x.wav"),
            ("file://D:/x.wav", "D:\\x.wav"),
            ("D:\\Videos\\x.wav", "D:\\Videos\\x.wav"),
            ("media/x.wav", "media/x.wav"),
            ("", ""),
        ];
        for (url, path) in cases {
            assert_eq!(of_url(url), PathBuf::from(path), "{url}");
        }
    }

    #[test]
    fn files_are_found_beside_the_edit_when_they_moved() {
        let dir = std::env::temp_dir().join(format!("rveg-beside-{}", std::process::id()));
        for f in ["edit.xml", "Day 1/A001.MP4", "Day 2/A001.mp4", "Day 2/deep/Voice.wav", "Day 2/A001.xmp", "clip.mov"] {
            let path = dir.join(f);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, b"x").unwrap();
        }
        let beside = Beside::of(&dir.join("edit.xml"), &[]);
        let find = |path: &str, name: &str| beside.find(Path::new(path), name).map(|p| p.strip_prefix(&dir).unwrap().to_string_lossy().replace('\\', "/"));
        assert_eq!(find("Z:\\Old disk\\Day 2\\a001.mp4", ""), Some("Day 2/A001.mp4".into()));
        assert_eq!(find("/Volumes/Old/Day 1/A001.MP4", ""), Some("Day 1/A001.MP4".into()));
        // By name alone, without its extension: that of an edit decision list.
        assert_eq!(find("", "VOICE"), Some("Day 2/deep/Voice.wav".into()));
        assert_eq!(find("", "clip.mov"), Some("clip.mov".into()));
        assert_eq!(find("Day 2/A001.mp4", ""), Some("Day 2/A001.mp4".into()));
        assert_eq!((find("Z:\\nowhere.mp4", ""), find("", ""), find("", "edit")), (None, None, None));
        assert_eq!(find("Z:\\rec_004.wav", "Voice"), None, "called like another file");
        // In a folder that was chosen, although the edit is elsewhere.
        let elsewhere = dir.join("Day 1/edit.xml");
        assert_eq!(Beside::of(&elsewhere, &[]).find(Path::new(""), "voice"), None);
        assert_eq!(Beside::of(&elsewhere, &[dir.join("Day 2")]).find(Path::new(""), "voice"), Some(dir.join("Day 2/deep/Voice.wav")));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
