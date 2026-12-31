//! Copies of the files of a project, to put them all in one folder: whole, or only some parts of a
//! long video. What a part shows and lets hear stays at the same time in the copy, with nothing
//! between the parts: a project made on the whole file plays the same on its copy. Nothing is encoded
//! again, and the copy is compared with the file it comes from before it is trusted.

use std::fs::{self, File};
use std::io::{ErrorKind, Read, Write};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicUsize, Ordering};

use rveg_core::i18n::tr;
use rveg_core::{FrameRate, Time};

pub use crate::convert::Tell;
use crate::convert::run;
use crate::probe::{MediaInfo, probe};
use crate::tools::{command, tools};
use crate::input::seek_args;

/// Why a file was not copied.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Failed {
    Stopped,
    /// No room left on the disk.
    Full,
    Other(String),
}

impl From<std::io::Error> for Failed {
    fn from(e: std::io::Error) -> Failed {
        if e.kind() == ErrorKind::StorageFull { Failed::Full } else { Failed::Other(e.to_string()) }
    }
}

/// A file being written: gone if it is not finished.
struct Unfinished<'a> {
    path: &'a Path,
    kept: bool,
}

impl Drop for Unfinished<'_> {
    fn drop(&mut self) {
        if !self.kept {
            let _ = fs::remove_file(self.path);
        }
    }
}

/// Copies `from` to `to`, where there is nothing yet, with its date.
pub fn copy(from: &Path, to: &Path, tell: Tell) -> Result<(), Failed> {
    let mut source = File::open(from)?;
    let about = source.metadata()?;
    let mut out = File::options().write(true).create_new(true).open(to)?;
    let mut copy = Unfinished { path: to, kept: false };
    let mut block = vec![0u8; 4 << 20];
    let mut done = 0u64;
    loop {
        if !tell((done as f64 / about.len().max(1) as f64).min(1.0) as f32) {
            drop(out);
            return Err(Failed::Stopped);
        }
        let n = match source.read(&mut block) {
            Ok(n) => n,
            Err(e) if e.kind() == ErrorKind::Interrupted => continue,
            Err(e) => {
                drop(out);
                return Err(e.into());
            }
        };
        if n == 0 {
            break;
        }
        if let Err(e) = out.write_all(&block[..n]) {
            drop(out);
            return Err(e.into());
        }
        done += n as u64;
    }
    if let Ok(date) = about.modified() {
        let _ = out.set_modified(date);
    }
    // What the disk could not take is known now.
    let written = out.sync_all();
    drop(out);
    written?;
    if fs::metadata(to)?.len() != about.len() {
        return Err(Failed::Other(rveg_core::tr!("it changed while it was being copied").into()));
    }
    copy.kept = true;
    Ok(())
}

/// Two parts closer than this are only one: a video can only be cut where a whole picture is, and
/// there may be ten seconds between two of them.
const APART: f64 = 12.0;
/// Its start and its end, always kept: they say when it begins and how long it is.
const EDGE: f64 = 1.0;

/// The parts of a media of this duration that a copy keeps for `parts`: sorted, joined when they are
/// close, with its two ends.
pub fn kept_parts(parts: &[(Time, Time)], duration: Time) -> Vec<(Time, Time)> {
    let edge = Time::from_seconds(EDGE);
    let mut all: Vec<(Time, Time)> = parts.iter().map(|(a, b)| ((*a).max(Time::ZERO), (*b).min(duration))).filter(|(a, b)| b > a).collect();
    all.extend([(Time::ZERO, edge.min(duration)), ((duration - edge).max(Time::ZERO), duration)]);
    all.sort();
    let mut kept: Vec<(Time, Time)> = Vec::new();
    for (a, b) in all {
        match kept.last_mut() {
            Some(last) if (a - last.1).seconds() < APART => last.1 = last.1.max(b),
            _ => kept.push((a, b)),
        }
    }
    kept
}

/// Writes in `to` (a `.mkv`) the `parts` of the video `from`, as [`kept_parts`] gives them. An
/// error: it cannot be done exactly with this file, which must be copied whole.
pub fn copy_parts(from: &Path, info: &MediaInfo, to: &Path, parts: &[(Time, Time)], tell: Tell) -> Result<(), Failed> {
    let other = |what: &str| Failed::Other(what.into());
    let (Some(video), Some(duration)) = (&info.video, info.duration) else { return Err(other("not a video")) };
    if fs::exists(to)? {
        return Err(other("already there"));
    }
    let list = Unfinished { path: &to.with_extension("parts.txt"), kept: false };
    let mut copy = Unfinished { path: to, kept: false };
    fs::write(list.path, script(from, parts).ok_or_else(|| other("its name"))?)?;
    // The comparison is the last tenth.
    run(duration.seconds(), &mut |done| tell(done * 0.9), |cmd| {
        cmd.args(["-f", "concat", "-safe", "0", "-copyts", "-i"]).arg(list.path).arg("-i").arg(from);
        cmd.args(["-map", "0:v:0", "-map", "0:a?", "-map_metadata", "1", "-map_chapters", "-1", "-c", "copy"]);
        // What it says of itself, not what is found of its moments: a recording has small gaps.
        let rate = video.file_rate();
        cmd.arg("-r:v").arg(format!("{}/{}", rate.num, rate.den));
        for (n, sound) in info.audio.iter().enumerate().filter(|(_, s)| !s.name.is_empty()) {
            cmd.arg(format!("-metadata:s:a:{n}")).arg(format!("title={}", sound.name));
        }
        if let Some(code) = &info.timecode {
            cmd.arg("-metadata").arg(format!("timecode={code}"));
        }
        cmd.args(["-f", "matroska"]).arg(to);
    })
    .map_err(|e| if e == tr(crate::convert::STOPPED) { Failed::Stopped } else { Failed::Other(e) })?;
    let made = probe(to).map_err(Failed::Other)?;
    if !same_kind(info, &made) {
        return Err(other("its description"));
    }
    if !tell(0.92) {
        return Err(Failed::Stopped);
    }
    if !same_pictures(from, to, video.file_rate(), parts) {
        return Err(other("its pictures"));
    }
    if !tell(0.97) {
        return Err(Failed::Stopped);
    }
    if !same_sounds(from, to, info.audio.len(), parts) {
        return Err(other("its sounds"));
    }
    if let Ok(date) = fs::metadata(from).and_then(|m| m.modified()) {
        let _ = File::options().write(true).open(to).and_then(|f| f.set_modified(date));
    }
    tell(1.0);
    copy.kept = true;
    Ok(())
}

/// Taken before a part, in seconds: the first pictures after a key picture may need those before it.
const LEAD: f64 = 1.0;

/// The parts of a file one after the other, each lasting until the next one starts.
fn script(from: &Path, parts: &[(Time, Time)]) -> Option<String> {
    let from = std::path::absolute(from).ok()?;
    let name = from.to_str()?.replace('\'', r"'\''");
    let mut text = String::from("ffconcat version 1.0\n");
    let start = |a: &Time| (a.seconds() - LEAD).max(0.0);
    for (n, (a, b)) in parts.iter().enumerate() {
        text += &format!("file '{name}'\n");
        if start(a) > 0.0 {
            text += &format!("inpoint {:.6}\n", start(a));
        }
        if let Some((next, _)) = parts.get(n + 1) {
            text += &format!("outpoint {:.6}\nduration {:.6}\n", b.seconds(), start(next) - start(a));
        }
    }
    Some(text)
}

/// Does the copy describe itself as its file does? The project counts on it.
fn same_kind(a: &MediaInfo, b: &MediaInfo) -> bool {
    let close = |a: Option<Time>, b: Option<Time>| a.zip(b).is_some_and(|(a, b)| (a - b).seconds().abs() < 0.1);
    let picture = match (&a.video, &b.video) {
        (Some(a), Some(b)) => {
            let words = |v: &crate::VideoInfo| [v.codec.clone(), v.transfer.clone(), v.primaries.clone(), v.matrix.clone(), v.pix_fmt.clone()];
            (a.width, a.height, a.frame_rate, a.full_range, a.bits) == (b.width, b.height, b.frame_rate, b.full_range, b.bits) && words(a) == words(b) && (a.frame_count() - b.frame_count()).abs() <= 2
        }
        _ => false,
    };
    let sounds = a.audio.len() == b.audio.len() && a.audio.iter().zip(&b.audio).all(|(a, b)| (a.sample_rate, a.channels, &a.name) == (b.sample_rate, b.channels, &b.name));
    picture && sounds && close(a.duration, b.duration) && a.timecode == b.timecode
}

/// How many moments of a file are compared, at most.
const LOOKS: usize = 24;

/// Runs `check` on each of `all`, a few at a time: does it hold for all of them?
fn all_hold<T: Sync>(all: &[T], check: impl Fn(&T) -> bool + Sync) -> bool {
    let (next, bad) = (AtomicUsize::new(0), AtomicUsize::new(0));
    std::thread::scope(|s| {
        for _ in 0..4 {
            s.spawn(|| {
                while let Some(one) = all.get(next.fetch_add(1, Ordering::Relaxed)).filter(|_| bad.load(Ordering::Relaxed) == 0) {
                    if !check(one) {
                        bad.fetch_add(1, Ordering::Relaxed);
                    }
                }
            });
        }
    });
    bad.into_inner() == 0
}

/// Are the pictures at the start, in the middle and at the end of the parts the same in both files?
fn same_pictures(from: &Path, to: &Path, rate: FrameRate, parts: &[(Time, Time)]) -> bool {
    let mut at: Vec<i64> = parts.iter().flat_map(|(a, b)| [*a, *a + (*b - *a).scale(0.5), *b - Time::from_seconds(0.2)]).map(|t| rate.frame_at(t.max(Time::ZERO)) + 1).collect();
    at.dedup();
    let every = at.len().div_ceil(LOOKS);
    let at: Vec<i64> = at.into_iter().step_by(every.max(1)).collect();
    let seen = |path: &Path, n: i64| -> Option<Vec<u8>> {
        let mut cmd = command(&tools()?.ffmpeg);
        cmd.args(["-v", "error", "-nostdin"]);
        let filter = seek_args(&mut cmd, n, rate);
        cmd.arg("-i").arg(path).args(["-map", "0:v:0", "-an", "-sn", "-dn", "-vf", &filter, "-frames:v", "1", "-f", "md5", "-"]);
        cmd.stderr(Stdio::null()).output().ok().filter(|o| o.status.success() && !o.stdout.is_empty()).map(|o| o.stdout)
    };
    !at.is_empty() && all_hold(&at, |n| seen(from, *n).is_some_and(|a| Some(a) == seen(to, *n)))
}

const HZ: usize = 48_000;
/// How long the sounds are compared.
const LISTEN: f64 = 0.25;
/// How far a sound may move without anyone hearing it: a millisecond.
const SHIFT: usize = HZ / 1000;

/// Are the sounds in the middle of the parts the same in both files, to within a millisecond?
fn same_sounds(from: &Path, to: &Path, tracks: usize, parts: &[(Time, Time)]) -> bool {
    let every = parts.len().div_ceil(LOOKS / 2).max(1);
    let at: Vec<f64> = parts.iter().step_by(every).map(|(a, b)| (*a + (*b - *a).scale(0.5)).seconds() - LISTEN / 2.0).filter(|t| *t >= 0.0).collect();
    let tracks: Vec<usize> = (0..tracks).collect();
    all_hold(&tracks, |track| {
        // As the editor reads them: the copy from its start, silence where there is nothing.
        let Some(copy) = heard(to, *track, &at) else { return false };
        at.iter().zip(&copy).all(|(t, copy)| heard_from(from, *track, *t).is_some_and(|file| alike(&file, copy)))
    })
}

fn listen(path: &Path, track: usize, from: Option<f64>) -> Option<std::process::Command> {
    let mut cmd = command(&tools()?.ffmpeg);
    cmd.args(["-v", "error", "-nostdin"]);
    if let Some(t) = from {
        cmd.args(["-ss", &format!("{t:.6}")]);
    }
    cmd.arg("-i").arg(path).args(["-map", &format!("0:a:{track}"), "-vn", "-sn", "-dn", "-af", "aresample=async=1:first_pts=0"]);
    cmd.args(["-ac", "1", "-ar", &HZ.to_string()]);
    Some(cmd)
}

fn samples(bytes: &[u8]) -> Vec<f32> {
    bytes.chunks_exact(2).map(|b| f32::from(i16::from_le_bytes([b[0], b[1]]))).collect()
}

/// A little sound from `t` on, by a jump there.
fn heard_from(path: &Path, track: usize, t: f64) -> Option<Vec<f32>> {
    let mut cmd = listen(path, track, Some(t))?;
    cmd.args(["-t", &LISTEN.to_string(), "-f", "s16le", "-"]);
    cmd.stderr(Stdio::null()).output().ok().map(|o| samples(&o.stdout))
}

/// The sound at each moment of `at`, reading the file from its start.
fn heard(path: &Path, track: usize, at: &[f64]) -> Option<Vec<Vec<f32>>> {
    let mut child = listen(path, track, None)?.args(["-f", "s16le", "-"]).stdout(Stdio::piped()).stderr(Stdio::null()).spawn().ok()?;
    let mut out = child.stdout.take()?;
    let (mut found, mut here) = (vec![Vec::new(); at.len()], 0usize);
    let mut block = vec![0u8; 2 * HZ];
    loop {
        // Whole samples: a second at a time.
        let mut n = 0;
        while n < block.len() {
            match out.read(&mut block[n..]) {
                Ok(0) => break,
                Ok(more) => n += more,
                Err(e) if e.kind() == ErrorKind::Interrupted => {}
                Err(_) => return None,
            }
        }
        if n == 0 {
            break;
        }
        for (t, found) in at.iter().zip(&mut found) {
            let (a, b) = ((t * HZ as f64) as usize, ((t + LISTEN) * HZ as f64) as usize);
            let (a, b) = (a.max(here), b.min(here + n / 2));
            if b > a {
                found.extend(samples(&block[2 * (a - here)..2 * (b - here)]));
            }
        }
        here += n / 2;
    }
    let _ = child.wait();
    Some(found)
}

/// The same sound, at most [`SHIFT`] sooner or later?
fn alike(a: &[f32], b: &[f32]) -> bool {
    // Nothing on either side: the end of the file, or a track that stops before the picture.
    if a.is_empty() || b.is_empty() {
        return a.iter().chain(b).all(|v| v.abs() < 200.0);
    }
    let n = a.len().min(b.len());
    // The first instants depend on where the reading began.
    let (first, last) = (HZ / 25 + SHIFT, n.saturating_sub(SHIFT + 1));
    if last <= first {
        return true;
    }
    let loud: f32 = a[first..last].iter().map(|v| v.abs()).sum::<f32>() / (last - first) as f32;
    let apart = |shift: usize| {
        let b = &b[first + shift - SHIFT..];
        a[first..last].iter().zip(b).map(|(x, y)| (x - y).abs()).sum::<f32>() / (last - first) as f32
    };
    (0..=2 * SHIFT).map(apart).fold(f32::MAX, f32::min) <= 6.0 + 0.2 * loud
}

/// Where a copy named `name` can go in `folder`: `film (2).mp4` when `film.mp4` is taken.
pub fn free_name(name: &str, taken: impl Fn(&str) -> bool) -> String {
    if !taken(name) {
        return name.to_owned();
    }
    let path = PathBuf::from(name);
    let (stem, extension) = (path.file_stem().unwrap_or_default().to_string_lossy(), path.extension().map(|e| format!(".{}", e.to_string_lossy())).unwrap_or_default());
    (2..).map(|n| format!("{stem} ({n}){extension}")).find(|name| !taken(name)).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(t: f64) -> Time {
        Time::from_seconds(t)
    }

    fn folder(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("rustyveg-copies-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn parts_are_joined_when_they_are_close() {
        let parts = [(s(40.0), s(50.0)), (s(300.0), s(310.0)), (s(55.0), s(60.0)), (s(595.0), s(700.0)), (s(9.0), s(9.0))];
        assert_eq!(kept_parts(&parts, s(600.0)), [(s(0.0), s(1.0)), (s(40.0), s(60.0)), (s(300.0), s(310.0)), (s(595.0), s(600.0))]);
        assert_eq!(kept_parts(&[], s(8.0)), [(s(0.0), s(8.0))]);
        assert_eq!(kept_parts(&[(s(5.0), s(2.0))], s(100.0)), [(s(0.0), s(1.0)), (s(99.0), s(100.0))]);
    }

    #[test]
    fn a_copy_is_the_same_or_is_not_there() {
        let dir = folder("whole");
        let (from, to) = (dir.join("a.bin"), dir.join("b.bin"));
        let bytes: Vec<u8> = (0..9_000_000u32).map(|n| (n % 251) as u8).collect();
        fs::write(&from, &bytes).unwrap();
        let date = std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_500_000_000);
        File::options().write(true).open(&from).unwrap().set_modified(date).unwrap();
        // Stopped on the way: nothing is left.
        let mut asked = 0;
        assert_eq!(copy(&from, &to, &mut |_| { asked += 1; asked < 3 }), Err(Failed::Stopped));
        assert!(!to.exists());
        let mut last = 0.0;
        copy(&from, &to, &mut |f| { assert!(f >= last); last = f; true }).unwrap();
        assert_eq!((last, fs::read(&to).unwrap() == bytes, fs::metadata(&to).unwrap().modified().unwrap()), (1.0, true, date));
        // What is there stays there.
        assert!(matches!(copy(&dir.join("a.bin"), &to, &mut |_| true), Err(Failed::Other(_))));
        assert!(to.exists() && matches!(copy(&dir.join("none"), &dir.join("c"), &mut |_| true), Err(Failed::Other(_))));
        assert!(!dir.join("c").exists());
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn a_name_that_is_taken_gets_a_number() {
        let taken = ["a.mp4", "a (2).mp4", "b"];
        let free = |n: &str| free_name(n, |x| taken.contains(&x));
        assert_eq!([free("a.mp4"), free("b"), free("c.d.mp4"), free("a.mov")], ["a (3).mp4", "b (2)", "c.d.mp4", "a.mov"]);
    }

    /// A minute and a half of film, with two sounds that never repeat.
    fn film(dir: &Path, name: &str, coding: &[&str]) -> PathBuf {
        let path = dir.join(name);
        let mut cmd = command(&tools().unwrap().ffmpeg);
        cmd.args(["-v", "error", "-y", "-f", "lavfi", "-i", "testsrc2=s=160x90:r=30:d=90"]);
        for hz in [200, 700] {
            cmd.args(["-f", "lavfi", "-i", &format!("aevalsrc=0.3*sin(2*PI*({hz}+t*11)*t):s=48000:d=90")]);
        }
        cmd.args(["-map", "0:v", "-map", "1:a", "-map", "2:a", "-metadata:s:a:0", "title=Game", "-metadata:s:a:1", "title=Mic", "-metadata", "timecode=10:00:00:00", "-g", "60"]);
        assert!(cmd.args(coding).arg(&path).stdout(Stdio::null()).status().unwrap().success(), "{name}");
        path
    }

    #[test]
    fn the_parts_of_a_film_stay_where_they_are() {
        if tools().is_none() {
            return;
        }
        let dir = folder("parts");
        let x264 = ["-c:v", "libx264", "-preset", "ultrafast", "-bf", "2", "-pix_fmt", "yuv420p"];
        let files = [
            ("It's été.mp4", [&x264[..], &["-c:a", "aac"]].concat()),
            ("a.mkv", [&x264[..], &["-c:a", "libopus"]].concat()),
            ("b.mov", [&x264[..], &["-c:a", "pcm_s16le"]].concat()),
        ];
        std::thread::scope(|scope| {
            for (n, (name, coding)) in files.iter().enumerate() {
                let dir = &dir;
                scope.spawn(move || {
                    let from = film(dir, name, coding);
                    let info = probe(&from).unwrap();
                    let parts = kept_parts(&[(s(20.3), s(24.7)), (s(50.0), s(55.5))], info.duration.unwrap());
                    assert_eq!(parts.len(), 4);
                    let to = dir.join(format!("copy {n}.mkv"));
                    copy_parts(&from, &info, &to, &parts, &mut |_| true).unwrap_or_else(|e| panic!("{name}: {e:?}"));
                    let (a, b) = (fs::metadata(&from).unwrap().len(), fs::metadata(&to).unwrap().len());
                    assert!(b < a / 2, "{name}: {b} of {a}");
                    assert!(!dir.join(format!("copy {n}.parts.txt")).exists());
                    // The comparison knows two files apart: pictures and sounds of elsewhere.
                    let rate = info.video.as_ref().unwrap().frame_rate;
                    assert!(!same_pictures(&from, &to, rate, &[(s(35.0), s(40.0))]), "{name}");
                    assert!(!same_sounds(&from, &to, 2, &[(s(35.0), s(40.0))]), "{name}");
                    // Stopped: nothing is left.
                    let stopped = dir.join(format!("stopped {n}.mkv"));
                    assert_eq!(copy_parts(&from, &info, &stopped, &parts, &mut |f| f < 0.95), Err(Failed::Stopped));
                    assert!(!stopped.exists());
                });
            }
        });
        let _ = fs::remove_dir_all(dir);
    }

    /// With a file of one's own: `RUSTYVEG_TRY=FILE cargo test … try_a_file -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn try_a_file() {
        let Some(from) = std::env::var_os("RUSTYVEG_TRY").map(PathBuf::from) else { return };
        let dir = folder("try");
        let info = probe(&from).unwrap();
        let d = info.duration.unwrap();
        for (n, around) in [(1, 0.1), (2, 0.35), (3, 0.62)] {
            let at = d.scale(around);
            let parts = kept_parts(&[(at, at + d.scale(0.05))], d);
            let to = dir.join(format!("{n}.mkv"));
            let begun = std::time::Instant::now();
            let made = copy_parts(&from, &info, &to, &parts, &mut |_| true);
            println!("{parts:?}: {made:?} in {:?}, {:?} of {} bytes", begun.elapsed(), fs::metadata(&to).map(|m| m.len()).ok(), fs::metadata(&from).unwrap().len());
        }
        let _ = fs::remove_dir_all(dir);
    }
}
