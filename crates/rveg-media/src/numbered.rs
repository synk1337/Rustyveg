//! Numbered pictures: `shot_0001.png`, `shot_0002.png`… A renderer or a time-lapse writes one file for
//! each frame, and they are read as one video.
//!
//! The number of a picture is its place: where one is missing, the one before it stays, and those after
//! it come at their time.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::SystemTime;

/// The pictures FFmpeg reads as a series.
pub const EXTENSIONS: [&str; 17] = ["png", "jpg", "jpeg", "exr", "tif", "tiff", "dpx", "tga", "bmp", "webp", "hdr", "jp2", "cin", "sgi", "ppm", "pgm", "pnm"];

/// Longest number of a file name: more digits are a date, or an identifier.
const DIGITS: usize = 18;
/// Fewer pictures than this in as many frames are not a series: a photo taken now and then.
const SPARSE: u64 = 30;

/// The pictures of a series, those of one folder whose names differ by their number only.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Series {
    dir: PathBuf,
    /// What comes before and after the number.
    before: String,
    after: String,
    /// How many digits the numbers have at least, filled with zeros (1: as they come).
    digits: usize,
    /// Those there, in order.
    numbers: Arc<Vec<u64>>,
    /// That of the first frame.
    start: u64,
}

/// `shot_0012_final.png` → `shot_`, `0012`, `_final.png`: the last number of the name counts.
fn split(name: &str) -> Option<(&str, &str, &str)> {
    let stem = name.rfind('.').filter(|dot| *dot > 0)?;
    let end = name[..stem].rfind(|c: char| c.is_ascii_digit())? + 1;
    let from = name[..end].rfind(|c: char| !c.is_ascii_digit()).map_or(0, |i| i + name[i..].chars().next().map_or(1, char::len_utf8));
    (end - from <= DIGITS).then(|| (&name[..from], &name[from..end], &name[end..]))
}

/// The same name for the system.
fn same(a: &str, b: &str) -> bool {
    if cfg!(windows) { a.eq_ignore_ascii_case(b) } else { a == b }
}

fn folder_of(path: &Path) -> &Path {
    path.parent().filter(|d| !d.as_os_str().is_empty()).unwrap_or(Path::new("."))
}

fn is_picture(name: &str) -> bool {
    name.rsplit_once('.').is_some_and(|(_, e)| EXTENSIONS.iter().any(|x| e.eq_ignore_ascii_case(x)))
}

/// `path` may be one of the pictures of a series: a picture with a number in its name. Its folder is
/// not looked at.
pub fn has_number(path: &Path) -> bool {
    path.file_name().and_then(|n| n.to_str()).is_some_and(|n| is_picture(n) && split(n).is_some())
}

/// The name of a numbered picture, whatever its number: the same for all those of a series.
pub fn without_number(path: &Path) -> Option<String> {
    let (before, _, after) = path.file_name().and_then(|n| n.to_str()).filter(|n| is_picture(n)).and_then(split)?;
    Some(format!("{before}\0{after}").to_lowercase())
}

fn plain(s: &str) -> String {
    s.replace('%', "%%")
}

/// The names of new numbered pictures, as FFmpeg is told them: "Trip_0001.png" and those that follow, in `dir`.
pub fn names(dir: &Path, stem: &str, digits: usize) -> PathBuf {
    PathBuf::from(plain(&dir.to_string_lossy())).join(format!("{}_%0{digits}d.png", plain(stem)))
}

impl Series {
    /// The whole series `path` is one of; `None`: it is alone, or its neighbors are too few for their
    /// numbers to be those of frames.
    pub fn around(path: &Path) -> Option<Series> {
        let all = Series::read(path)?;
        let first = *all.numbers.first()?;
        let series = Series { start: first, ..all };
        (series.pictures() > 1 && series.frames() / SPARSE < series.pictures() as u64).then_some(series)
    }

    /// The series whose first frame is `path`, even if this very picture is missing. `None`: there is
    /// none any more.
    pub fn from(path: &Path) -> Option<Series> {
        let mut all = Series::read(path)?;
        Arc::make_mut(&mut all.numbers).retain(|n| *n >= all.start);
        (!all.numbers.is_empty()).then_some(all)
    }

    /// Those of the folder of `path` named as it is, starting at its number.
    fn read(path: &Path) -> Option<Series> {
        let own = path.file_name()?.to_str().filter(|n| is_picture(n))?;
        let (before, number, after) = split(own)?;
        let dir = folder_of(path);
        // `0012`: four digits, filled with zeros; `112` may be one of those, or go with `9`.
        let filled = |n: &str| n.len() > 1 && n.starts_with('0');
        let mut found: Vec<String> = Vec::new();
        for file in std::fs::read_dir(dir).ok()?.flatten() {
            let Ok(name) = file.file_name().into_string() else { continue };
            // An empty one was never written: it is missing.
            if let Some((b, n, a)) = split(&name)
                && same(b, before)
                && same(a, after)
                && file.metadata().is_ok_and(|m| m.is_file() && m.len() > 0)
            {
                found.push(n.to_owned());
            }
        }
        let widths = found.iter().filter(|n| filled(n)).map(String::len);
        let digits = if filled(number) { number.len() } else { widths.filter(|w| *w <= number.len()).max().unwrap_or(1) };
        let fits = |n: &str| if digits == 1 { !filled(n) } else { n.len() == digits || n.len() > digits && !filled(n) };
        let numbers: BTreeMap<u64, ()> = found.iter().filter(|n| fits(n)).filter_map(|n| Some((n.parse().ok()?, ()))).collect();
        Some(Series { dir: dir.to_owned(), before: before.into(), after: after.into(), digits, numbers: Arc::new(numbers.into_keys().collect()), start: number.parse().ok()? })
    }

    /// How many frames it lasts, those whose picture is missing included.
    pub fn frames(&self) -> u64 {
        self.numbers.last().map_or(0, |last| last - self.start + 1)
    }

    /// How many pictures are there.
    pub fn pictures(&self) -> usize {
        self.numbers.len()
    }

    /// How many are missing among them.
    pub fn missing(&self) -> u64 {
        self.frames() - self.pictures() as u64
    }

    fn name_of(&self, number: u64) -> String {
        format!("{}{number:0digits$}{}", self.before, self.after, digits = self.digits)
    }

    fn path_of(&self, number: u64) -> PathBuf {
        self.dir.join(self.name_of(number))
    }

    /// Its first picture: the file of the media.
    pub fn first(&self) -> PathBuf {
        self.path_of(self.start)
    }

    /// The first of those that are there.
    pub(crate) fn any(&self) -> Option<PathBuf> {
        self.numbers.first().map(|n| self.path_of(*n))
    }

    /// All those that are there, in order.
    pub fn files(&self) -> impl Iterator<Item = PathBuf> + '_ {
        self.numbers.iter().map(|n| self.path_of(*n))
    }

    /// What comes before the number in their names.
    pub fn prefix(&self) -> &str {
        &self.before
    }

    /// All those that are there, and what they are called after another prefix.
    pub fn files_named(&self, prefix: &str) -> impl Iterator<Item = (PathBuf, String)> + '_ {
        let ending = self.after.rsplit_once('.').map_or(String::new(), |(_, e)| format!(".{e}"));
        let prefix = prefix.to_owned();
        self.numbers.iter().map(move |n| (self.path_of(*n), format!("{prefix}{n:0digits$}{ending}", digits = self.digits)))
    }

    /// A name for all of them: `shot_[0001-0240].png`.
    pub fn name(&self) -> String {
        let last = self.numbers.last().copied().unwrap_or(self.start);
        format!("{}[{:0digits$}-{last:0digits$}]{}", self.before, self.start, self.after, digits = self.digits)
    }

    /// What they weigh, and when the last one was written. Changed: other pictures.
    pub fn stamp(&self) -> (u64, Option<SystemTime>) {
        self.files().filter_map(|f| f.metadata().ok()).fold((0, None), |(bytes, date), m| (bytes + m.len(), date.max(m.modified().ok())))
    }

    /// Whether `path` is one of them.
    pub fn holds(&self, path: &Path) -> bool {
        let name = path.file_name().and_then(|n| n.to_str());
        let number = name.and_then(split).and_then(|(_, n, _)| n.parse().ok()).filter(|n| self.numbers.binary_search(n).is_ok());
        folder_of(path) == self.dir && name.zip(number).is_some_and(|(name, n)| same(name, &self.name_of(n)))
    }

    /// The pattern of their names for FFmpeg and the number of frame `n`, if it can read them that way:
    /// none is missing. It is much faster than one after the other.
    pub(crate) fn pattern(&self, n: i64) -> Option<(String, u64)> {
        const MOST: u64 = i32::MAX as u64;
        let last = *self.numbers.last()?;
        if self.missing() > 0 || last > MOST || self.numbers.first() != Some(&self.start) {
            return None;
        }
        let name = format!("{}%0{}d{}", plain(&self.before), self.digits, plain(&self.after));
        Some((format!("{}{}{name}", plain(self.dir.to_str()?), std::path::MAIN_SEPARATOR), (self.start + n.max(0) as u64).min(last)))
    }

    /// The same as a list for FFmpeg, from frame `n` on: each picture and how long it stays, in frames of
    /// `frame` microseconds.
    pub(crate) fn list(&self, n: i64, frame: u64) -> Option<String> {
        let at = self.start + n.max(0) as u64;
        // The one that is seen then: before the first of them, that one.
        let k = self.numbers.partition_point(|x| *x <= at).saturating_sub(1);
        let dir = std::path::absolute(&self.dir).ok()?;
        let mut text = String::from("ffconcat version 1.0\n");
        for (i, number) in self.numbers.iter().enumerate().skip(k) {
            let from = if i == k { at } else { *number };
            let until = self.numbers.get(i + 1).copied().unwrap_or(number + 1);
            let path = dir.join(self.name_of(*number));
            let micros = until.saturating_sub(from).max(1) * frame;
            text += &format!("file 'file:{}'\nduration {}.{:06}\n", path.to_str()?.replace('\'', r"'\''"), micros / 1_000_000, micros % 1_000_000);
        }
        Some(text)
    }
}

/// What the pictures of a series have to be read as, when the first one, whose pixels are `first`, does
/// not say it: a PNG without transparency, or in 256 colors, may be followed by others that have more.
pub(crate) fn common_format(series: &Series, first: &str) -> Option<&'static str> {
    /// Pictures looked at.
    const LOOKS: usize = 256;
    let step = series.pictures().div_ceil(LOOKS).max(1);
    let kinds: Vec<(bool, bool)> = series.files().step_by(step).chain(series.files().last()).filter_map(|f| png_kind(&f)).collect();
    let (clear, deep) = (kinds.iter().any(|k| k.0), kinds.iter().any(|k| k.1));
    let already = ["rgba", "bgra", "argb", "abgr", "ya", "gbrap"].iter().any(|k| first.starts_with(k));
    match (clear && !already, deep) {
        (true, true) => Some("rgba64be"),
        (true, false) => Some("rgba"),
        (false, true) if !already => Some("rgb48be"),
        _ => None,
    }
}

/// Whether a PNG has transparency, and more than 8 bits.
fn png_kind(path: &Path) -> Option<(bool, bool)> {
    use std::io::Read;
    let mut head = Vec::new();
    std::fs::File::open(path).ok()?.take(16 << 10).read_to_end(&mut head).ok()?;
    let (depth, colors) = (*head.get(24)?, *head.get(25)?);
    if !head.starts_with(b"\x89PNG\r\n\x1a\n") {
        return None;
    }
    // The transparency of a palette, or of one color, is said before the pixels.
    let (mut at, mut one_clear) = (8usize, false);
    while let Some(chunk) = head.get(at..at + 8).filter(|c| c[4..] != *b"IDAT") {
        one_clear |= chunk[4..] == *b"tRNS";
        at += 12 + u32::from_be_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]) as usize;
    }
    Some((colors & 4 != 0 || one_clear, depth == 16))
}

/// The series that these files are, if they were chosen all together: each of them with at least
/// `least` pictures, and what is left.
pub fn series_among(paths: &[PathBuf], least: usize) -> (Vec<Series>, Vec<PathBuf>) {
    let (mut found, mut left): (Vec<Series>, Vec<PathBuf>) = (Vec::new(), paths.to_vec());
    // Those named alike in each folder, in the order they come.
    let mut alike: HashMap<(&Path, String), Vec<&PathBuf>> = HashMap::new();
    let mut order = Vec::new();
    for path in paths {
        let Some(name) = without_number(path) else { continue };
        let key = (folder_of(path), name);
        let all = alike.entry(key.clone()).or_default();
        if all.is_empty() {
            order.push(key);
        }
        all.push(path);
    }
    for all in order.iter().filter_map(|key| alike.get(key)).filter(|all| all.len() >= least.max(1)) {
        let Some(series) = Series::around(all[0]).filter(|s| s.pictures() >= least) else { continue };
        // Only a few of them were chosen: those are photos.
        let chosen: HashSet<&PathBuf> = all.iter().copied().collect();
        if series.files().all(|f| chosen.contains(&f)) {
            left.retain(|p| !series.holds(p));
            found.push(series);
        }
    }
    (found, left)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn folder(name: &str, files: &[&str]) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("rustyveg-numbered-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        files.iter().for_each(|f| std::fs::write(dir.join(f), f).unwrap());
        dir
    }

    #[test]
    fn a_name_is_cut_at_its_last_number() {
        assert_eq!(split("shot_0012.png"), Some(("shot_", "0012", ".png")));
        assert_eq!(split("v2/é03 final.exr"), Some(("v2/é", "03", " final.exr")));
        assert_eq!(split("0001.png"), Some(("", "0001", ".png")));
        assert_eq!(split("take2.render.0100.exr"), Some(("take2.render.", "0100", ".exr")));
        for alone in ["photo.png", "1234567890123456789.png", ".png", "12"] {
            assert_eq!(split(alone), None, "{alone}");
        }
        assert!(has_number(Path::new("a/IMG_01.JPG")) && !has_number(Path::new("a/film_01.mp4")) && !has_number(Path::new("a/logo.png")));
    }

    #[test]
    #[cfg(windows)]
    fn the_pictures_of_a_series_are_found_by_their_names() {
        let dir = folder("names", &["shot_0098.png", "shot_0099.png", "shot_0100.PNG", "shot_10.png", "Shot_0101.png", "shot_0099.jpg", "other_0099.png", "shot_0100_mask.png", "logo.png"]);
        let s = Series::around(&dir.join("shot_0100.PNG")).unwrap();
        assert_eq!((s.frames(), s.pictures(), s.missing(), s.name().as_str()), (4, 4, 0, "shot_[0098-0101].PNG"));
        assert_eq!(s.first(), dir.join("shot_0098.PNG"));
        assert_eq!(Series::around(&dir.join("shot_0099.jpg")), None, "alone");
        assert_eq!(Series::around(&dir.join("logo.png")), None);
        // From one of them on, as the project says; that one may be gone.
        assert_eq!(Series::from(&dir.join("shot_0100.png")).unwrap().frames(), 2);
        std::fs::remove_file(dir.join("shot_0099.png")).unwrap();
        let s = Series::from(&dir.join("shot_0099.png")).unwrap();
        assert_eq!((s.frames(), s.pictures(), s.missing()), (3, 2, 1));
        assert_eq!(Series::from(&dir.join("shot_0102.png")), None);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn numbers_without_zeros_go_past_ten() {
        let names: Vec<String> = (8..=12).map(|n| format!("f{n}.tif")).collect();
        let dir = folder("plain", &names.iter().map(String::as_str).collect::<Vec<_>>());
        let s = Series::around(&dir.join("f12.tif")).unwrap();
        assert_eq!((s.frames(), s.name().as_str()), (5, "f[8-12].tif"));
        assert_eq!(s.pattern(3).map(|p| p.1), Some(11));
        assert_eq!(s.pattern(99).map(|p| p.1), Some(12));
        // And those with zeros past their digits.
        let dir2 = folder("over", &["a98.png", "a99.png", "a100.png", "a01.png", "a001.png"]);
        let s = Series::around(&dir2.join("a99.png")).unwrap();
        assert_eq!(s.files().map(|f| f.file_name().unwrap().to_string_lossy().into_owned()).collect::<Vec<_>>(), ["a01.png", "a98.png", "a99.png", "a100.png"]);
        [dir, dir2].into_iter().for_each(|d| drop(std::fs::remove_dir_all(d)));
    }

    #[test]
    fn a_missing_picture_leaves_the_others_at_their_time() {
        let dir = folder("holes", &["it's 1.png", "it's 2.png", "it's 5.png", "it's 6.png"]);
        let s = Series::around(&dir.join("it's 1.png")).unwrap();
        assert_eq!((s.frames(), s.missing(), s.pattern(0)), (6, 2, None));
        let stays = |n: i64| -> Vec<(String, String)> {
            let text = s.list(n, 40_000).unwrap();
            let lines: Vec<&str> = text.lines().skip(1).collect();
            lines.chunks(2).map(|l| (l[0].rsplit(' ').next().unwrap().to_owned(), l[1].to_owned())).collect()
        };
        let of = |n: &str, t: &str| (format!("{n}.png'"), format!("duration {t}"));
        assert_eq!(stays(0), [of("1", "0.040000"), of("2", "0.120000"), of("5", "0.040000"), of("6", "0.040000")]);
        assert_eq!(stays(3), [of("2", "0.040000"), of("5", "0.040000"), of("6", "0.040000")]);
        assert_eq!(stays(50), [of("6", "0.040000")]);
        assert!(s.list(0, 40_000).unwrap().contains(r"it'\''s 1.png'"));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn photos_taken_now_and_then_are_not_a_series() {
        let dir = folder("photos", &["IMG_0001.jpg", "IMG_0400.jpg", "20261230_101112.jpg", "20261230_185959.jpg"]);
        assert_eq!(Series::around(&dir.join("IMG_0001.jpg")), None);
        assert_eq!(Series::around(&dir.join("20261230_101112.jpg")), None);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn only_a_series_chosen_whole_is_one() {
        let names: Vec<String> = (1..=6).map(|n| format!("s_{n:03}.png")).chain(["logo.png".into(), "x1.png".into(), "x2.png".into()]).collect();
        let dir = folder("among", &names.iter().map(String::as_str).collect::<Vec<_>>());
        let all: Vec<PathBuf> = names.iter().map(|n| dir.join(n)).collect();
        let (found, left) = series_among(&all, 3);
        assert_eq!((found.len(), found[0].pictures(), left), (1, 6, all[6..].to_vec()));
        let (found, left) = series_among(&all[1..], 3);
        assert_eq!((found.len(), left.len()), (0, 8));
        let _ = std::fs::remove_dir_all(dir);
    }
}
