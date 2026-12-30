//! The versions of a project: what it was at several moments, to look at and to go back to.
//!
//! They are in `%APPDATA%\Rustyveg\autosaves`, in a folder for each project, written by the thread of
//! the [autosaves](crate::autosave). A version is a project file like any other, whose name is its date.
//! Beside it, under the same name, what is said of it (`.json`: why it was kept, the name the user gave
//! it) and its picture (`.png`). Without them it is a version all the same: Rustyveg 0.12 and before
//! wrote neither.
//!
//! **When one is kept**: every few minutes while the project changes, at each save, before what
//! would lose the state of now (closing without saving, going back), when it is opened if it
//! is not as its last version ([`Why`]), and whenever the user asks.
//!
//! **Which ones stay** ([`spare`]): all of the last hours, then fewer and fewer: the last one of each
//! hour, of each day, of each week. The evening before is always there, and so is last month. Those
//! that have a name, or were asked for, stay for good.
//!
//! **Under another name.** A project saved as `match_02` has the past of `match_01`: its folder says
//! where it comes from, and since when ([`follow`]). A montage never saved has a folder of its own, that
//! the project takes over the first time it is saved.

use std::collections::HashSet;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use rveg_core::i18n::{n_, tr};
use rveg_core::{Time, tr};
use rveg_engine::document::{Autosave, View, write_atomic};
use rveg_engine::order::Order;
use rveg_engine::{Project, Runtime};
use rveg_video::png;
use serde_json::{Value, json};

use crate::{crash, gpu};

/// Lines of a picture: twice as many as the list shows, for fine screens.
const LINES: u32 = 144;

/// Montages never saved whose versions are kept.
const UNTITLED: usize = 20;

/// The versions of a project take no more than this, but for those that stay for good (bytes).
const ROOM: u64 = 400_000_000;
/// The last ones stay, whatever their size.
const LAST: usize = 20;

const HOUR: i64 = 3600;
const DAY: i64 = 24 * HOUR;

/// Why a version was kept.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum Why {
    /// Some minutes had passed.
    Timed,
    Saved,
    /// As it was when it was opened, before anything changed.
    Opened,
    /// Closed without being saved, or not recovered after a crash.
    GivenUp,
    /// Before going back to an earlier one.
    Before,
    /// The user asked for it.
    Asked,
}

impl Why {
    const ALL: [(Why, &'static str, &'static str); 6] = [
        (Why::Timed, "timed", ""),
        (Why::Saved, "saved", n_("Saved")),
        (Why::Opened, "opened", n_("As it was opened")),
        (Why::GivenUp, "given up", n_("Closed without saving")),
        (Why::Before, "before", n_("Before going back")),
        (Why::Asked, "asked", n_("Kept by you")),
    ];

    fn id(self) -> &'static str {
        Why::ALL.iter().find(|w| w.0 == self).map_or("", |w| w.1)
    }

    /// What the list says of it; nothing for the usual ones.
    pub fn text(self) -> &'static str {
        Why::ALL.iter().find(|w| w.0 == self && !w.2.is_empty()).map_or("", |w| tr(w.2))
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Version {
    pub file: PathBuf,
    /// When, in local time (`2026-12-30 17:39:00`).
    pub at: String,
    pub why: Why,
    /// The name the user gave it.
    pub name: String,
}

impl Version {
    pub fn read(file: PathBuf) -> Version {
        let stem = file.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
        let at = stem.split_once(' ').map_or(stem.clone(), |(day, time)| format!("{day} {}", time.split(' ').next().unwrap_or("").replace('-', ":")));
        let said = fs::read_to_string(file.with_extension("json")).ok().and_then(|t| serde_json::from_str::<Value>(&t).ok()).unwrap_or(Value::Null);
        let why = Why::ALL.iter().find(|w| Some(w.1) == said["why"].as_str()).map_or(Why::Timed, |w| w.0);
        Version { file, at, why, name: said["name"].as_str().unwrap_or("").to_owned() }
    }

    /// Writes what is said of it.
    pub fn say(&self) -> io::Result<()> {
        let file = self.file.with_extension("json");
        if self.why == Why::Timed && self.name.is_empty() {
            return match fs::remove_file(file) {
                Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
                _ => Ok(()),
            };
        }
        write_atomic(&file, json!({ "why": self.why.id(), "name": self.name }).to_string().as_bytes(), false)
    }

    /// It is never taken away by itself.
    pub fn stays(&self) -> bool {
        self.why == Why::Asked || !self.name.is_empty()
    }

    pub fn picture(&self) -> PathBuf {
        self.file.with_extension("png")
    }

    /// Takes it away, for good.
    pub fn remove(&self) -> io::Result<()> {
        fs::remove_file(&self.file)?;
        for beside in ["json", "png"] {
            let _ = fs::remove_file(self.file.with_extension(beside));
        }
        Ok(())
    }

    /// The project as it was, for whoever edits it now at `now`.
    pub fn open(&self, now: Option<&Path>) -> Result<(Project, View), String> {
        Autosave::open(&self.file, now)
    }

    fn moment(&self) -> i64 {
        moment(&self.at).unwrap_or(0)
    }
}

/// Days since 1970 of a date of our calendar.
fn days(y: i64, m: i64, d: i64) -> i64 {
    // The year starts in March: its last day is then the one that comes and goes.
    let y = if m <= 2 { y - 1 } else { y };
    let (era, of_era) = (y.div_euclid(400), y.rem_euclid(400));
    let of_year = (153 * ((m + 9) % 12) + 2) / 5 + d - 1;
    era * 146_097 + of_era * 365 + of_era / 4 - of_era / 100 + of_year - 719_468
}

/// The seconds since 1970 of `2026-12-30 17:39:00`, on the clock of whoever wrote it.
pub fn moment(at: &str) -> Option<i64> {
    let (day, time) = at.split_once(' ')?;
    let of = |s: &str, sep: char| -> Option<[i64; 3]> { s.split(sep).map(|n| n.parse::<i64>().ok()).collect::<Option<Vec<_>>>()?.try_into().ok() };
    let ([y, m, d], [h, min, s]) = (of(day, '-')?, of(time, ':')?);
    ((1..=12).contains(&m) && (1..=31).contains(&d)).then(|| days(y, m, d) * DAY + h * HOUR + min * 60 + s)
}

/// The day of a version as the list says it, and its time.
pub fn when(at: &str, now: &str) -> (String, String) {
    const WEEK: [&str; 7] = [n_("Thursday"), n_("Friday"), n_("Saturday"), n_("Sunday"), n_("Monday"), n_("Tuesday"), n_("Wednesday")];
    let (day, time) = at.split_once(' ').unwrap_or((at, ""));
    let time = time.rsplit_once(':').map_or(time, |t| t.0).to_owned();
    let (Some(then), Some(today)) = (moment(at), moment(now)) else { return (day.to_owned(), time) };
    let day = match today.div_euclid(DAY) - then.div_euclid(DAY) {
        0 => tr!("Today").to_owned(),
        1 => tr!("Yesterday").to_owned(),
        2..=6 => format!("{} {day}", tr(WEEK[then.div_euclid(DAY).rem_euclid(7) as usize])),
        _ => day.to_owned(),
    };
    (day, time)
}

/// "Yesterday, 22:14".
pub fn date(at: &str, now: &str) -> String {
    let (day, time) = when(at, now);
    if time.is_empty() { day } else { tr!("{day}, {time}", day = day, time = time) }
}

/// The folder of the versions of the project at `of`: its name, and what tells it from another one of
/// the same name elsewhere.
pub fn folder(dir: &Path, of: &Path) -> PathBuf {
    let name = of.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    // On what Windows takes for the same path.
    dir.join(format!("{name} ({:08x})", hash(&of.to_string_lossy().to_lowercase())))
}

/// That of a montage never saved, told from the others by `key`.
pub fn untitled(dir: &Path, key: &str) -> PathBuf {
    dir.join(format!("Untitled {:08x}", hash(key)))
}

/// A folder made by [`untitled`]: those of the projects end with a parenthesis.
pub fn is_untitled(folder: &Path) -> bool {
    folder.file_name().is_some_and(|n| n.to_string_lossy().strip_prefix("Untitled").is_some_and(|rest| !rest.ends_with(')')))
}

/// FNV-1a.
fn hash(text: &str) -> u32 {
    text.bytes().fold(0x811c_9dc5_u32, |h, b| (h ^ u32::from(b)).wrapping_mul(0x0100_0193))
}

fn projects_in(folder: &Path) -> Vec<PathBuf> {
    let mut files: Vec<PathBuf> = fs::read_dir(folder).into_iter().flatten().flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|x| x == "rveg")).collect();
    files.sort_unstable_by(|a, b| b.cmp(a));
    files
}

/// Where the project of a folder comes from, and until when (`from.json`).
fn origin(folder: &Path) -> Option<(PathBuf, String)> {
    let v: Value = serde_json::from_str(&fs::read_to_string(folder.join("from.json")).ok()?).ok()?;
    Some((folder.parent()?.join(Path::new(v["folder"].as_str()?).file_name()?), v["until"].as_str()?.to_owned()))
}

/// The versions in `folder` alone, the most recent first.
fn own(folder: &Path) -> Vec<Version> {
    let mut all: Vec<Version> = projects_in(folder).into_iter().map(Version::read).collect();
    all.sort_by(newer);
    all
}

/// The order of the list. (Dates written this way are in the order of their letters.)
fn newer(a: &Version, b: &Version) -> std::cmp::Ordering {
    // Those of the same second are numbered: "… 17-39-00 (2)".
    let nth = |v: &Version| v.file.file_stem().and_then(|s| s.to_str()?.rsplit_once('(')?.1.trim_end_matches(')').parse::<u32>().ok()).unwrap_or(1);
    b.at.cmp(&a.at).then_with(|| nth(b).cmp(&nth(a)))
}

/// The versions of the project of `folder`, the most recent first: those it had under its former names too.
pub fn list(folder: &Path) -> Vec<Version> {
    let mut all = own(folder);
    let (mut seen, mut at) = (HashSet::from([folder.to_owned()]), folder.to_owned());
    let mut until: Option<String> = None;
    while let Some((from, since)) = origin(&at) {
        if !seen.insert(from.clone()) {
            break;
        }
        let last = until.filter(|u| *u < since).unwrap_or(since);
        all.extend(own(&from).into_iter().filter(|v| v.at <= last));
        (at, until) = (from, Some(last));
    }
    all.sort_by(newer);
    all
}

/// A new file for a version of `at`, in `folder`. Those there is no use for any more go.
pub fn room(folder: &Path, at: &str) -> io::Result<PathBuf> {
    fs::create_dir_all(folder)?;
    thin(folder, at);
    let stem = at.replace(':', "-");
    let mut names = std::iter::once(stem.clone()).chain((2..).map(|n| format!("{stem} ({n})")));
    let free = names.find(|n| !folder.join(format!("{n}.rveg")).exists()).unwrap_or(stem);
    Ok(folder.join(format!("{free}.rveg")))
}

/// Takes away the versions in `folder` that are spare, and what was beside those that are gone.
fn thin(folder: &Path, now: &str) {
    let all = own(folder);
    let sizes: Vec<(i64, bool, u64)> = all.iter().map(|v| (v.moment(), v.stays(), fs::metadata(&v.file).map_or(0, |m| m.len()))).collect();
    let Some(now) = moment(now) else { return };
    for i in spare(&sizes, now) {
        let _ = all[i].remove();
    }
    for e in fs::read_dir(folder).into_iter().flatten().flatten().map(|e| e.path()) {
        let beside = e.extension().is_some_and(|x| x == "png" || x == "json") && Version::read(e.clone()).moment() != 0;
        if beside && !e.with_extension("rveg").exists() {
            let _ = fs::remove_file(e);
        }
    }
}

/// Which versions can go: their moments, whether they stay for good and their sizes, the most recent first.
fn spare(all: &[(i64, bool, u64)], now: i64) -> Vec<usize> {
    let mut slots = HashSet::new();
    let (mut out, mut size) = (Vec::new(), 0);
    for (i, (at, stays, bytes)) in all.iter().enumerate() {
        if *stays {
            continue;
        }
        let (age, day) = (now - at, at.div_euclid(DAY));
        let slot = match age {
            ..=10_799 => (0, i as i64),
            10_800..=604_799 => (1, at.div_euclid(HOUR)),
            604_800..=7_775_999 => (2, day),
            // (From Monday to Sunday.)
            _ => (3, (day + 3).div_euclid(7)),
        };
        size += bytes;
        if (!slots.insert(slot) || size > ROOM) && i >= LAST {
            size -= bytes;
            out.push(i);
        }
    }
    out
}

/// The project of `from` is now that of `to`. A montage never saved gives its versions; a project
/// keeps them, and `to` says where it comes from: both may go on, each its own way.
pub fn follow(from: &Path, to: &Path, now: &str) -> io::Result<()> {
    if from == to || !from.is_dir() {
        return Ok(());
    }
    fs::create_dir_all(to)?;
    if !is_untitled(from) {
        let name = from.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        return write_atomic(&to.join("from.json"), json!({ "folder": name, "until": now }).to_string().as_bytes(), false);
    }
    for v in own(from) {
        let there = room(to, &v.at)?;
        for beside in ["json", "png"] {
            let _ = fs::rename(v.file.with_extension(beside), there.with_extension(beside));
        }
        fs::rename(&v.file, there)?;
    }
    // (Only if nothing else is there.)
    let _ = fs::remove_dir(from);
    Ok(())
}

/// Montages that were never saved, too many of them: the oldest go.
pub fn thin_untitled(dir: &Path) {
    let mut all: Vec<(String, PathBuf, Vec<Version>)> = fs::read_dir(dir).into_iter().flatten().flatten().map(|e| e.path()).filter(|p| p.is_dir() && is_untitled(p)).map(|p| {
        let versions = own(&p);
        (versions.first().map(|v| v.at.clone()).unwrap_or_default(), p, versions)
    }).collect();
    all.sort_by(|a, b| b.0.cmp(&a.0));
    for (_, folder, versions) in all.into_iter().skip(UNTITLED) {
        if versions.iter().any(Version::stays) {
            continue;
        }
        for v in &versions {
            let _ = v.remove();
        }
        let _ = fs::remove_dir(folder);
    }
}

/// A project that has versions.
#[derive(Clone, Debug, PartialEq)]
pub struct Source {
    pub folder: PathBuf,
    /// Where it was last known to be; `None`: it was never saved.
    pub of: Option<PathBuf>,
}

/// Every project with versions in `dir`, but for the folder of the work in progress.
pub fn sources(dir: &Path, but: &str) -> Vec<Source> {
    let folders = fs::read_dir(dir).into_iter().flatten().flatten().map(|e| e.path()).filter(|p| p.is_dir() && p.file_name().is_some_and(|n| n != but));
    folders
        .filter_map(|folder| {
            let last = projects_in(&folder).into_iter().next()?;
            let of = if is_untitled(&folder) { None } else { Autosave::read(&last).and_then(|a| a.of().map(Path::to_path_buf)) };
            Some(Source { folder, of })
        })
        .collect()
}

/// What draws the picture of a version.
#[derive(Clone)]
pub struct Eye {
    pub rt: Arc<Runtime>,
    pub gpu: gpu::Shared,
}

/// The instant that shows the project best: where one was, if there is something to see there.
pub fn telling(p: &Project, at: Time) -> Option<Time> {
    let solo = p.video_tracks.iter().any(|t| t.solo);
    let all = || p.video_tracks.iter().filter(|t| t.plays(solo)).flat_map(|t| t.on());
    if all().any(|e| e.start <= at && at < e.end()) {
        return Some(at);
    }
    let far = |e: &&rveg_engine::VideoEvent| (e.start - at).0.abs().min((e.end() - at).0.abs());
    all().min_by_key(far).map(|e| e.start + e.length.scale(0.5))
}

/// The picture of a project at `at`: its size, and its pixels. `None`: there is nothing to see.
pub fn paint(p: &Project, at: Time, rt: &Runtime, gpu: &gpu::Shared) -> Option<(u32, u32, Vec<u8>)> {
    let order = Order { hdr: true, ..Order::default() };
    let first = telling(p, at)?;
    let mut image = gpu.picture(&|| order.glimpse(p, rt, first, LINES), p.settings.hdr.as_ref());
    // In the black before a fade, or between two clips: every version would look the same.
    let elsewhere = [0.3, 0.5, 0.7].into_iter().filter_map(|share| telling(p, p.duration().scale(share)));
    for at in elsewhere {
        if !is_black(image.pixels()) {
            break;
        }
        image = gpu.picture(&|| order.glimpse(p, rt, at, LINES), p.settings.hdr.as_ref());
    }
    let [w, h] = image.resolution();
    Some((w as u32, h as u32, image.pixels().iter().flat_map(|c| [c.r(), c.g(), c.b()]).collect()))
}

/// Nothing can be told in it.
fn is_black(pixels: &[eframe::egui::Color32]) -> bool {
    let light: u64 = pixels.iter().map(|c| u64::from(c.r().max(c.g()).max(c.b()))).sum();
    light < 4 * pixels.len() as u64
}

/// Draws the picture of the version `file` and puts it beside it.
pub fn picture(file: &Path, p: &Project, at: Time, eye: &Eye) -> Option<(u32, u32, Vec<u8>)> {
    let (w, h, rgb) = paint(p, at, &eye.rt, &eye.gpu)?;
    // (Gone meanwhile: no picture is left alone.)
    if file.exists() {
        let _ = write_atomic(&file.with_extension("png"), &png::encode_rgb8(w, h, &rgb), false);
    }
    Some((w, h, rgb))
}

pub fn now() -> String {
    crash::now()
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Folder(PathBuf);

    impl Folder {
        fn new(name: &str) -> Folder {
            let dir = std::env::temp_dir().join(format!("rveg-versions-{name}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir).unwrap();
            Folder(dir)
        }
    }

    impl Drop for Folder {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    /// A version of `at`, as the autosaves write it.
    fn put(folder: &Path, at: &str, why: Why, name: &str) -> Version {
        let file = room(folder, at).unwrap();
        Autosave::new(None, at.into()).write(&Project::default(), &View::default(), &file).unwrap();
        let v = Version { file, at: at.into(), why, name: name.into() };
        v.say().unwrap();
        v
    }

    fn at(moment: i64) -> String {
        let (day, s) = (moment.div_euclid(DAY), moment.rem_euclid(DAY));
        // The calendar, the long way.
        let y = (1970..).find(|y| days(y + 1, 1, 1) > day).unwrap();
        let m = (1..=12).rev().find(|m| days(y, *m, 1) <= day).unwrap();
        format!("{y:04}-{m:02}-{:02} {:02}:{:02}:{:02}", day - days(y, m, 1) + 1, s / HOUR, s / 60 % 60, s % 60)
    }

    #[test]
    fn dates_are_counted_as_the_calendar_does() {
        assert_eq!(moment("1970-01-01 00:00:01"), Some(1));
        assert_eq!(moment("2000-03-01 00:00:00"), Some(951_868_800));
        assert_eq!(moment("2026-12-30 17:39:00"), Some(1_798_652_340));
        assert_eq!(days(2028, 3, 1) - days(2028, 2, 28), 2);
        assert_eq!(days(2027, 3, 1) - days(2027, 2, 28), 1);
        for broken in ["", "2026", "17 s after 1970", "2026-13-01 00:00:00", "2026-12-30"] {
            assert_eq!(moment(broken), None, "{broken}");
        }
        for m in [0, 951_868_800, 1_798_652_340, 1_835_395_199] {
            assert_eq!(moment(&at(m)), Some(m));
        }
        let now = "2026-12-30 09:00:00";
        assert_eq!(when("2026-12-30 08:12:40", now), ("Today".into(), "08:12".into()));
        assert_eq!(when("2026-12-29 22:14:00", now), ("Yesterday".into(), "22:14".into()));
        assert_eq!(when("2026-12-28 22:14:00", now).0, "Monday 2026-12-28");
        assert_eq!(when("2026-12-23 22:14:00", now).0, "2026-12-23");
        assert_eq!(date("2026-12-29 22:14:00", now), "Yesterday, 22:14");
    }

    #[test]
    fn the_older_the_fewer_and_the_evening_before_is_always_there() {
        // Four months of montage, two hours each evening and one the day after at noon, a version every
        // 5 minutes, thinned as each one comes.
        let start = moment("2026-09-01 00:00:00").unwrap();
        let mut all: Vec<(i64, bool, u64)> = Vec::new();
        for day in 0..120 {
            for from in [12, 20] {
                for n in 0..if from == 12 { 12 } else { 24 } {
                    let now = start + day * DAY + from * HOUR + n * 300;
                    for i in spare(&all, now).into_iter().rev() {
                        all.remove(i);
                    }
                    all.insert(0, (now, false, 50_000));
                    // What one did last yesterday, and the days before.
                    for back in 1..=day.min(80) {
                        let evening = start + (day - back) * DAY + 21 * HOUR + 55 * 60;
                        assert!(all.iter().any(|v| v.0 == evening), "day {day}, {back} days before");
                    }
                }
            }
        }
        let now = all[0].0;
        let within = |from: i64, to: i64| all.iter().filter(|v| (from..to).contains(&(now - v.0))).count();
        assert_eq!(within(0, 3 * HOUR), 24, "all of this evening");
        assert_eq!(within(3 * HOUR, 7 * DAY), 1 + 6 * 3, "one an hour this week");
        assert!((80..=84).contains(&within(7 * DAY, 90 * DAY)), "one a day: {}", within(7 * DAY, 90 * DAY));
        assert!((4..=6).contains(&within(90 * DAY, 200 * DAY)), "one a week: {}", within(90 * DAY, 200 * DAY));
        // Those that stay do.
        let old: Vec<(i64, bool, u64)> = (0..50).map(|i| (now - 100 * DAY - i, true, 1)).collect();
        assert!(spare(&old, now).is_empty());
        // Heavy ones: the last twenty, and what fits.
        let heavy: Vec<(i64, bool, u64)> = (0..100).map(|i| (now - i * 60, false, 10_000_000)).collect();
        assert_eq!(spare(&heavy, now), (40..100).collect::<Vec<_>>());
        let heavier: Vec<(i64, bool, u64)> = heavy.iter().map(|v| (v.0, false, 100_000_000)).collect();
        assert_eq!(spare(&heavier, now), (20..100).collect::<Vec<_>>());
    }

    #[test]
    fn a_version_keeps_what_is_said_of_it() {
        let dir = Folder::new("said");
        let a = put(&dir.0, "2026-12-30 17:39:00", Why::Timed, "");
        let b = put(&dir.0, "2026-12-30 17:39:00", Why::Saved, "");
        let c = put(&dir.0, "2026-12-30 17:40:00", Why::Timed, "Before the music");
        assert!(!a.file.with_extension("json").exists());
        assert_ne!(a.file, b.file, "two in the same second");
        fs::write(c.picture(), "a picture").unwrap();
        assert_eq!(list(&dir.0), [c.clone(), b.clone(), a.clone()]);
        assert!(c.stays() && !b.stays());
        // Nothing to say any more.
        Version { name: String::new(), ..c.clone() }.say().unwrap();
        assert!(!c.file.with_extension("json").exists());
        c.remove().unwrap();
        assert_eq!(fs::read_dir(&dir.0).unwrap().count(), 3, "two versions, and what is said of one");
        // What an older Rustyveg took away leaves nothing beside.
        fs::remove_file(&b.file).unwrap();
        thin(&dir.0, "2026-12-30 18:00:00");
        assert_eq!(fs::read_dir(&dir.0).unwrap().count(), 1);
        // One written by an older Rustyveg.
        assert_eq!(list(&dir.0), [a]);
    }

    #[test]
    fn versions_follow_the_project_under_its_new_name() {
        let dir = Folder::new("follow");
        let (first, second, third) = (folder(&dir.0, Path::new("C:/a/match_01.rveg")), folder(&dir.0, Path::new("C:/a/match_02.rveg")), folder(&dir.0, Path::new("C:/a/match_03.rveg")));
        let low = |p: PathBuf| p.to_string_lossy().to_lowercase();
        assert_eq!(low(first.clone()), low(folder(&dir.0, Path::new("c:/A/Match_01.rveg"))), "the same path");
        assert_ne!(first, folder(&dir.0, Path::new("D:/a/match_01.rveg")), "the same name elsewhere");
        // Never saved, then saved: they are its own.
        let new = untitled(&dir.0, "17");
        assert!(is_untitled(&new) && is_untitled(&dir.0.join("Untitled")));
        assert!(!is_untitled(&folder(&dir.0, Path::new("C:/a/Untitled.rveg"))));
        put(&new, "2026-12-30 10:00:00", Why::Timed, "");
        fs::write(put(&new, "2026-12-30 10:05:00", Why::Saved, "Intro").picture(), "p").unwrap();
        follow(&new, &first, "2026-12-30 10:06:00").unwrap();
        assert!(!new.exists());
        assert_eq!(list(&first).iter().map(|v| (v.at.as_str(), v.name.as_str(), v.picture().exists())).collect::<Vec<_>>(), [("2026-12-30 10:05:00", "Intro", true), ("2026-12-30 10:00:00", "", false)]);
        // Saved under other names: each has the past of the one before, up to then.
        put(&second, "2026-12-30 11:01:00", Why::Saved, "");
        follow(&first, &second, "2026-12-30 11:00:00").unwrap();
        put(&first, "2026-12-30 11:30:00", Why::Timed, "");
        follow(&second, &third, "2026-12-30 12:00:00").unwrap();
        put(&second, "2026-12-30 12:30:00", Why::Timed, "");
        let dates = |f: &Path| list(f).iter().map(|v| v.at[11..16].to_owned()).collect::<Vec<_>>();
        assert_eq!(dates(&first), ["11:30", "10:05", "10:00"]);
        assert_eq!(dates(&second), ["12:30", "11:01", "10:05", "10:00"]);
        assert_eq!(dates(&third), ["11:01", "10:05", "10:00"]);
        // Saved again as the first one: it goes round, once.
        follow(&third, &first, "2026-12-30 13:00:00").unwrap();
        assert_eq!(dates(&first), ["11:30", "11:01", "10:05", "10:00"], "without what the second one became since");
        // Nothing to follow.
        follow(&dir.0.join("nowhere"), &third, "2026-12-30 14:00:00").unwrap();
        assert_eq!(dates(&third).len(), 3);
    }

    #[test]
    fn a_version_has_a_picture_that_tells_something() {
        let gpu = gpu::Shared::default();
        let mut p = rveg_engine::demo::build();
        let light = |p: &Project, at: f64| {
            let (w, h, rgb) = paint(p, Time::from_seconds(at), &Runtime::for_project(p), &gpu).unwrap();
            assert_eq!((w, h, rgb.len()), (256, 144, 256 * 144 * 3));
            rgb.iter().map(|v| f64::from(*v)).sum::<f64>() / rgb.len() as f64
        };
        assert!(light(&p, 2.0) > 10.0);
        // Where one was, there is nothing: after the end, and in the black before a long fade.
        assert!(light(&p, 900.0) > 10.0);
        for e in p.video_tracks.iter_mut().flat_map(|t| &mut t.events) {
            e.fade_in.length = e.length.scale(0.5);
        }
        assert!(light(&p, 0.0) > 10.0);
        // Nothing to see at all.
        p.video_tracks.clear();
        assert_eq!(paint(&p, Time::ZERO, &Runtime::for_project(&p), &gpu), None);
    }

    #[test]
    fn only_the_last_montages_never_saved_stay() {
        let dir = Folder::new("untitled");
        for i in 0..UNTITLED + 3 {
            put(&untitled(&dir.0, &i.to_string()), &format!("2026-12-{:02} 10:00:00", i + 1), Why::Timed, if i == 1 { "Mine" } else { "" });
        }
        put(&folder(&dir.0, Path::new("C:/old.rveg")), "2020-01-01 10:00:00", Why::Timed, "");
        thin_untitled(&dir.0);
        let left = sources(&dir.0, "open");
        assert_eq!(left.iter().filter(|s| is_untitled(&s.folder)).count(), UNTITLED + 1, "the last ones, and the one with a name");
        assert_eq!(left.len(), UNTITLED + 2);
    }
}
