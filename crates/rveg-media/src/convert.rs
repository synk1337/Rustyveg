//! Conversions of a finished movie or of its sound, FFmpeg from one end to the other: a movie that
//! must fit in a given size, a GIF, a file of sound alone.

use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use rveg_core::i18n::{n_, tr};
use rveg_core::{FrameRate, tr};

use crate::cards::Maker;
use crate::encode::{EncodeOptions, Mix, VideoCodec, ending, filters, video_args};
use crate::tools::{NO_FFMPEG, command, first_error, tools};
use crate::words::Words;

/// Told how far along a conversion is, from 0 to 1; it stops when this returns `false`.
pub type Tell<'a> = &'a mut dyn FnMut(f32) -> bool;

/// Returned by a conversion that was stopped.
pub const STOPPED: &str = n_("export canceled");

/// Message when even the smallest picture would be too large.
pub const TOO_LONG: &str = n_("too long for this size: export a shorter part, or allow a larger file");

/// Runs FFmpeg with what `args` adds, over `seconds` of film.
pub(crate) fn run(seconds: f64, tell: Tell, args: impl FnOnce(&mut Command)) -> Result<(), String> {
    let tools = tools().ok_or_else(|| tr(NO_FFMPEG))?;
    let mut cmd = command(&tools.ffmpeg);
    cmd.env("SVT_LOG", "1").args(["-y", "-v", "error", "-nostdin", "-nostats", "-stats_period", "0.1", "-progress", "pipe:1"]);
    args(&mut cmd);
    let mut child = cmd.stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().map_err(|e| format!("ffmpeg: {e}"))?;
    let (out, err) = (child.stdout.take(), child.stderr.take());
    // Its messages are read apart: a full pipe would block it.
    let messages = std::thread::spawn(move || {
        let mut text = Vec::new();
        if let Some(mut e) = err {
            let _ = e.read_to_end(&mut text);
        }
        text
    });
    let mut go = tell(0.0);
    if let Some(out) = out {
        for line in BufReader::new(out).lines().map_while(Result::ok) {
            if let Some(us) = line.strip_prefix("out_time_us=").and_then(|v| v.trim().parse::<f64>().ok()) {
                go = go && tell((us / 1e6 / seconds.max(1e-3)).clamp(0.0, 1.0) as f32);
            }
            if !go {
                let _ = child.kill();
                break;
            }
        }
    }
    let status = child.wait();
    let messages = messages.join().unwrap_or_default();
    match status {
        _ if !go => Err(tr(STOPPED).into()),
        Ok(s) if s.success() => Ok(()),
        Ok(_) => Err(format!("FFmpeg: {}", first_error(&messages))),
        Err(e) => Err(format!("FFmpeg: {e}")),
    }
}

// ---------------------------------------------------------------------------------------------
// Sound alone

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum SoundCodec {
    /// WAV, 24 bits: nothing is lost.
    Wav,
    /// FLAC, 24 bits: nothing is lost either, half the size.
    Flac,
    /// MP3: plays everywhere.
    Mp3,
    /// AAC in an M4A file: better than MP3 at the same size.
    Aac,
}

impl SoundCodec {
    pub const ALL: [SoundCodec; 4] = [SoundCodec::Mp3, SoundCodec::Aac, SoundCodec::Wav, SoundCodec::Flac];

    pub fn label(self) -> &'static str {
        match self {
            SoundCodec::Wav => "WAV",
            SoundCodec::Flac => "FLAC",
            SoundCodec::Mp3 => "MP3",
            SoundCodec::Aac => "M4A — AAC",
        }
    }

    pub fn extension(self) -> &'static str {
        match self {
            SoundCodec::Wav => "wav",
            SoundCodec::Flac => "flac",
            SoundCodec::Mp3 => "mp3",
            SoundCodec::Aac => "m4a",
        }
    }

    /// It keeps every sample: no bitrate to choose.
    pub fn is_exact(self) -> bool {
        matches!(self, SoundCodec::Wav | SoundCodec::Flac)
    }
}

/// Writes `mix` to `to`, on its own, with the chapters of `words` if such a file holds some.
pub fn write_sound(mix: &Mix, words: &Words, to: &Path, codec: SoundCodec, kbps: u32, tell: Tell) -> Result<(), String> {
    run(mix.seconds(), tell, |cmd| {
        mix.input(cmd);
        if codec.has_chapters() {
            words.inputs(cmd);
            cmd.args(["-map", "0:a:0"]);
            words.mark(cmd, 1 + words.before_chapters());
        }
        match codec {
            SoundCodec::Wav => cmd.args(["-c:a", "pcm_s24le"]),
            SoundCodec::Flac => cmd.args(["-c:a", "flac", "-sample_fmt", "s32", "-bits_per_raw_sample", "24"]),
            SoundCodec::Mp3 => cmd.args(["-c:a", "libmp3lame", "-b:a", &format!("{}k", kbps.min(320))]),
            SoundCodec::Aac => cmd.args(["-c:a", "aac", "-b:a", &format!("{kbps}k"), "-movflags", "+faststart"]),
        };
        // MP3 goes no higher.
        if codec == SoundCodec::Mp3 && mix.sample_rate() > 48_000 {
            cmd.args(["-ar", "48000"]);
        }
        cmd.arg(to);
    })
}

// ---------------------------------------------------------------------------------------------
// A picture

/// Writes a picture of `size` to `to`, in PNG: `pixels`, as a [`Coding`](rveg_video::Coding) with its
/// transparency gives them. Without any, it has none in the file.
pub fn write_picture(pixels: &[u8], size: (u32, u32), to: &Path) -> Result<(), String> {
    if size.0 == 0 || size.1 == 0 || pixels.len() != 8 * size.0 as usize * size.1 as usize {
        return Err(rveg_core::tr!("frame of {got} instead of {expected}", got = pixels.len(), expected = 8 * u64::from(size.0) * u64::from(size.1)));
    }
    let whole = pixels.chunks_exact(8).all(|p| p[6..8] == [255, 255]);
    one_picture("rgba64le", pixels, size, to, &["-vf", &format!("format={}", if whole { "rgb24" } else { "rgba" }), "-c:v", "png"])
}

/// What a photo is written as.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum PhotoKind {
    Png,
    Jpeg,
}

/// Writes a picture of `size` to `to`; `rgb`: its pixels, in 8 bits.
pub fn write_photo(rgb: &[u8], size: (u32, u32), to: &Path, kind: PhotoKind) -> Result<(), String> {
    let expected = 3 * u64::from(size.0) * u64::from(size.1);
    if expected == 0 || rgb.len() as u64 != expected {
        return Err(rveg_core::tr!("frame of {got} instead of {expected}", got = rgb.len(), expected = expected));
    }
    match kind {
        // Larger without FFmpeg, but there.
        PhotoKind::Png if tools().is_none() => {
            let draft = Draft(beside(to, "partial"));
            std::fs::write(&draft.0, rveg_video::png::encode_rgb8(size.0, size.1, rgb)).and_then(|_| std::fs::rename(&draft.0, to)).map_err(|e| e.to_string())
        }
        PhotoKind::Png => one_picture("rgb24", rgb, size, to, &["-c:v", "png"]),
        // Its best quality, and the colors as fine as the light: a red title stays sharp.
        PhotoKind::Jpeg => one_picture("rgb24", rgb, size, to, &["-pix_fmt", "yuvj444p", "-c:v", "mjpeg", "-q:v", "2", "-huffman", "optimal"]),
    }
}

/// Writes `to` from the raw pixels of one picture; the file that was there stays until this one is whole.
fn one_picture(layout: &str, pixels: &[u8], size: (u32, u32), to: &Path, args: &[&str]) -> Result<(), String> {
    let tools = tools().ok_or_else(|| tr(NO_FFMPEG))?;
    let draft = Draft(beside(to, "partial"));
    let mut child = command(&tools.ffmpeg)
        .args(["-y", "-v", "error", "-f", "rawvideo", "-pix_fmt", layout, "-s", &format!("{}x{}", size.0, size.1), "-i", "-", "-frames:v", "1", "-update", "1"])
        .args(args)
        .args(["-f", "image2"])
        .arg(&draft.0)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("ffmpeg: {e}"))?;
    if let Some(mut input) = child.stdin.take() {
        // Refused, its message says why.
        let _ = std::io::Write::write_all(&mut input, pixels);
    }
    let done = child.wait_with_output().map_err(|e| format!("FFmpeg: {e}"))?;
    if !done.status.success() {
        return Err(format!("FFmpeg: {}", first_error(&done.stderr)));
    }
    std::fs::rename(&draft.0, to).map_err(|e| e.to_string())
}

// ---------------------------------------------------------------------------------------------
// A movie that fits

/// A picture size and a frame rate, relative to those asked for.
#[derive(Copy, Clone, Debug, PartialEq)]
pub struct Rung {
    /// Lines of its short side.
    pub lines: u32,
    /// One frame out of two.
    pub halved: bool,
}

/// The last quality at which a larger picture is worth it (on the scale of x264): beyond, the same
/// weight spent on a smaller picture looks better. Measured (VMAF, once back to 1080p) on an action
/// clip and on photos moved, whipped and shaken: at 1 Mb/s, 540 lines at 27 beat 720 at 32, which
/// beat 1080; at 3 Mb/s, 900 at 27 are as good as 1080 at 29.
const WORTH: f32 = 28.0;

/// The levels an attempt may ask for.
const BEST: f32 = 14.0;
const WORST: f32 = 48.0;

/// How much of the size is used at least, before being satisfied with it.
const ENOUGH: f64 = 0.86;

/// Attempts, when each one fits better than the last.
const ATTEMPTS: u32 = 6;

/// The pictures to try for a movie of `lines` at `fps`, from the best.
fn rungs(lines: u32, fps: f64) -> Vec<Rung> {
    let mut all = vec![Rung { lines, halved: false }];
    let smaller = || [1440, 1080, 900, 720, 540, 480, 360, 240].into_iter().filter(|l| *l < lines);
    // Smoothness counts more than sharpness, until the picture gets really small.
    let fast = fps > 40.0;
    all.extend(smaller().filter(|l| !fast || *l >= 540).map(|lines| Rung { lines, halved: false }));
    if fast {
        all.extend(smaller().filter(|l| *l <= 540).map(|lines| Rung { lines, halved: true }));
    }
    all
}

/// How the weight goes from one picture to another at the same quality.
fn weight(from: Rung, to: Rung) -> f64 {
    let half = |r: Rung| if r.halved { 0.65 } else { 1.0 };
    (f64::from(to.lines) / f64::from(from.lines)).powf(1.6) * half(to) / half(from)
}

/// Looks for the best movie of `room` bytes at most: `attempt` makes one, and says what it weighs.
/// The best that fits is the last one for which `attempt` was followed by `keep`.
fn search(rungs: &[Rung], room: f64, mut attempt: impl FnMut(Rung, f32) -> Result<f64, String>, mut keep: impl FnMut(Rung, f32) -> Result<(), String>) -> Result<(Rung, f32), String> {
    let (mut at, mut quality) = (0, WORTH);
    // What was measured on this picture.
    let mut seen: Vec<(f32, f64)> = Vec::new();
    let mut best: Option<(Rung, f32, f64)> = None;
    for turn in 0.. {
        let rung = rungs[at];
        let weighs = attempt(rung, quality)?.max(1.0);
        if weighs <= room && best.is_none_or(|(.., w)| weighs > w) {
            keep(rung, quality)?;
            best = Some((rung, quality, weighs));
        }
        seen.push((quality, weighs));
        let full = weighs <= room && (weighs >= room * ENOUGH || quality <= BEST);
        if full || (turn + 1 >= ATTEMPTS && best.is_some()) {
            break;
        }
        // Levels for twice the weight: measured between the two closest attempts, usual otherwise.
        let mut near = seen.clone();
        near.sort_by(|a, b| (a.1 / room).ln().abs().total_cmp(&(b.1 / room).ln().abs()));
        let slope = match near[..] {
            [a, b, ..] if (a.1 / b.1).log2().abs() > 0.02 => (f64::from(b.0 - a.0) / (a.1 / b.1).log2()).clamp(2.0, 9.0),
            _ => 5.5,
        };
        let wanted = |weighs: f64| slope * (weighs / (room * 0.95)).log2();
        // A smaller picture as long as this one would look poor.
        let mut next = at;
        let mut now = f64::from(near[0].0) + wanted(near[0].1);
        while now > f64::from(WORTH) + if turn == 0 { 0.5 } else { 3.0 } && next + 1 < rungs.len() {
            next += 1;
            now = f64::from(near[0].0) + wanted(near[0].1 * weight(rungs[at], rungs[next]));
        }
        if next != at {
            (at, seen) = (next, Vec::new());
        }
        let mut level = (now as f32).clamp(BEST, WORST);
        // Never the same thing twice.
        if let Some((q, w)) = seen.iter().find(|(q, _)| (q - level).abs() < 0.25) {
            level = q + if *w > room { 1.0 } else { -0.5 };
        }
        if seen.iter().any(|(q, w)| *q >= WORST && *w > room) || turn >= 2 * ATTEMPTS {
            break;
        }
        quality = level.clamp(BEST, WORST);
    }
    best.map(|(r, q, _)| (r, q)).ok_or_else(|| tr(TOO_LONG).into())
}

/// A movie to bring under a size.
pub struct Fit<'a> {
    /// The movie as exported, at a high quality.
    pub from: &'a Path,
    pub to: &'a Path,
    pub sound: &'a Mix,
    pub words: &'a Words,
    /// Bytes, at most.
    pub limit: u64,
    pub size: (u32, u32),
    pub rate: FrameRate,
    pub codec: VideoCodec,
    pub maker: Maker,
}

/// What came out: the size of its picture and its frame rate.
#[derive(Copy, Clone, Debug, PartialEq)]
pub struct Fitted {
    pub size: (u32, u32),
    pub rate: FrameRate,
}

/// Share of a file left to the sound, in kb/s; `None`: nothing would be left for the picture.
fn sound_share(limit: u64, seconds: f64) -> Option<u32> {
    let all = limit as f64 * 8.0 / 1000.0 / seconds.max(0.1);
    [(3000.0, 192), (1500.0, 160), (800.0, 128), (400.0, 96), (110.0, 48)].into_iter().find(|(from, _)| all >= *from).map(|(_, kbps)| kbps)
}

/// Whether `seconds` of film can fit in `limit` bytes at all.
pub fn can_fit(limit: u64, seconds: f64) -> bool {
    sound_share(limit, seconds).is_some()
}

/// `size` brought to `lines` on its short side, on whole pairs of pixels.
fn scaled(size: (u32, u32), lines: u32) -> (u32, u32) {
    let k = f64::from(lines) / f64::from(size.0.min(size.1).max(1));
    let even = |v: u32| ((f64::from(v) * k / 2.0).round() as u32 * 2).max(2);
    (even(size.0), even(size.1))
}

/// A file beside `path` for what is not finished yet.
fn beside(path: &Path, what: &str) -> PathBuf {
    let ext = path.extension().map_or_else(String::new, |e| format!(".{}", e.to_string_lossy()));
    path.with_file_name(format!("{}.{what}{ext}", path.file_stem().unwrap_or_default().to_string_lossy()))
}

/// Deleted on every way out, unless it was moved.
struct Draft(PathBuf);

impl Drop for Draft {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

fn weight_of(path: &Path) -> Result<f64, String> {
    std::fs::metadata(path).map(|m| m.len() as f64).map_err(|e| e.to_string())
}

/// Makes the best movie that weighs `limit` bytes at most, whatever it takes: quality first, then a
/// smaller picture, then half the frames. An average bitrate would be simpler, but no encoder keeps
/// to it on a short movie (x264 in two passes went up to three times beyond); a constant quality,
/// tried again until it fits, does not depend on their promises.
pub fn fit(f: &Fit, tell: Tell) -> Result<Fitted, String> {
    let seconds = f.sound.seconds();
    let kbps = sound_share(f.limit, seconds).ok_or_else(|| tr(TOO_LONG))?;
    let draft = Draft(beside(f.to, "try"));
    let opts = EncodeOptions { codec: f.codec, audio_kbps: kbps, ..Default::default() };
    let rate = |r: Rung| if r.halved { FrameRate::new(f.rate.num, f.rate.den * 2) } else { f.rate };
    let lines = f.size.0.min(f.size.1);
    let mut turn = 0;
    let attempt = |r: Rung, quality: f32| {
        let (size, fps) = (scaled(f.size, r.lines), rate(r));
        // Three attempts most of the time; each one is worth half of what is left.
        let (from, share) = (1.0 - 0.6f32.powi(turn), 0.4 * 0.6f32.powi(turn));
        turn += 1;
        run(seconds, &mut |p| tell(from + share * p), |cmd| {
            cmd.arg("-i").arg(f.from);
            f.sound.input(cmd);
            f.words.inputs(cmd);
            let mut vf = String::new();
            if r.halved {
                vf += &format!("fps={}/{},", fps.num, fps.den);
            }
            if size != f.size {
                vf += &format!("scale={}:{}:flags=lanczos,", size.0, size.1);
            }
            vf += &filters(&opts, f.maker);
            cmd.args(["-map", "0:v:0", "-map", "1:a:0", "-vf", &vf]);
            cmd.args(video_args(&opts, f.maker, quality, size, fps.fps()));
            cmd.args(["-colorspace", "bt709", "-color_primaries", "bt709", "-color_trc", "bt709", "-color_range", "tv"]);
            cmd.args(opts.sound_args(f.sound.channels()));
            f.words.outputs(cmd, 2, f.codec);
            cmd.args(ending(f.codec)).arg(&draft.0);
        })?;
        weight_of(&draft.0)
    };
    let keep = |_: Rung, _: f32| std::fs::rename(&draft.0, f.to).map_err(|e| e.to_string());
    let (rung, _) = search(&rungs(lines, f.rate.fps()), f.limit as f64, attempt, keep)?;
    tell(1.0);
    Ok(Fitted { size: scaled(f.size, rung.lines), rate: rate(rung) })
}

// ---------------------------------------------------------------------------------------------
// GIF

/// Frame rates a GIF can keep exactly: it counts in hundredths of a second.
pub const GIF_RATES: [u32; 4] = [10, 20, 25, 50];

/// Smallest side of a GIF brought under a size.
const GIF_LEAST: u32 = 96;

/// Turns `from`, a movie of `seconds`, into a GIF of `size` that plays in a loop; smaller if it must
/// weigh `limit` bytes at most. Returns its size.
pub fn gif(from: &Path, to: &Path, size: (u32, u32), limit: Option<u64>, seconds: f64, tell: Tell) -> Result<(u32, u32), String> {
    let (palette, draft) = (Draft(beside(to, "palette").with_extension("png")), Draft(beside(to, "try")));
    let mut size = size;
    let mut turn = 0;
    loop {
        let (start, share) = (1.0 - 0.5f32.powi(turn), if limit.is_some() { 0.5f32.powi(turn + 1) } else { 1.0 });
        turn += 1;
        // In RGB from there on, computed exactly: a pure green came out yellowish otherwise.
        let scale = format!("scale={}:{}:flags=lanczos+accurate_rnd+full_chroma_int,format=gbrp", size.0, size.1);
        // One palette for the whole. Made for what moves only, it lost the colors of the rest; one
        // for each frame is finer, for twice the weight.
        run(seconds, &mut |p| tell(start + share * 0.4 * p), |cmd| {
            cmd.arg("-i").arg(from).args(["-an", "-vf", &format!("{scale},palettegen=stats_mode=full"), "-frames:v", "1", "-update", "1"]).arg(&palette.0);
        })?;
        run(seconds, &mut |p| tell(start + share * (0.4 + 0.6 * p)), |cmd| {
            cmd.arg("-i").arg(from).arg("-i").arg(&palette.0);
            // Only what changes is drawn again, in a pattern that stays still: lighter by half.
            cmd.args(["-an", "-lavfi", &format!("{scale}[v];[v][1:v]paletteuse=dither=bayer:bayer_scale=4:diff_mode=rectangle"), "-loop", "0"]).arg(&draft.0);
        })?;
        let weighs = weight_of(&draft.0)?;
        let Some(limit) = limit.map(|l| l as f64).filter(|l| weighs > *l) else { break };
        let least = size.0.min(size.1);
        if least <= GIF_LEAST || turn >= 12 {
            return Err(tr(TOO_LONG).into());
        }
        let k = ((limit / weighs).sqrt() * 0.96).min(0.95);
        size = scaled(size, ((f64::from(least) * k) as u32).max(GIF_LEAST));
    }
    std::fs::rename(&draft.0, to).map_err(|e| tr!("the file could not be written ({error})", error = e))?;
    tell(1.0);
    Ok(size)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A film whose weight halves every `slope` levels.
    fn look(lines: u32, fps: f64, room: f64, at_28: f64, slope: f64, power: f64) -> (Result<(Rung, f32), String>, u32, f64) {
        let all = rungs(lines, fps);
        let weighs = |r: Rung, q: f32| at_28 * 2f64.powf((28.0 - f64::from(q)) / slope) * (f64::from(r.lines) / f64::from(lines)).powf(power) * if r.halved { 0.7 } else { 1.0 };
        let (mut tries, mut kept) = (0, 0.0);
        let found = search(
            &all,
            room,
            |r, q| {
                tries += 1;
                Ok(weighs(r, q))
            },
            |r, q| {
                kept = weighs(r, q);
                Ok(())
            },
        );
        (found, tries, kept)
    }

    #[test]
    fn a_movie_fits_and_uses_the_room_it_has() {
        for slope in [2.5, 4.0, 6.0, 8.0] {
            for power in [1.1, 1.6, 2.1] {
                for too_much in [0.02, 0.3, 0.9, 1.0, 1.3, 2.0, 4.0, 9.0, 20.0] {
                    let (found, tries, kept) = look(1080, 60.0, 100.0, 100.0 * too_much, slope, power);
                    let (rung, q) = found.unwrap_or_else(|e| panic!("{too_much} {slope} {power}: {e}"));
                    let what = format!("×{too_much}, slope {slope}, power {power}: {rung:?} at {q}, {kept:.0} % in {tries}");
                    assert!(kept <= 100.0 && tries <= 7, "{what}");
                    assert!(kept >= 80.0 || q <= BEST, "{what}");
                    assert!(q <= WORTH + 4.0 || rung == *rungs(1080, 60.0).last().unwrap(), "{what}");
                    // A picture is not made smaller than it has to.
                    assert!(too_much > 1.0 || rung.lines == 1080, "{what}");
                }
            }
        }
        // Impossible: said, rather than a file too large.
        assert_eq!(look(1080, 60.0, 1.0, 1e9, 6.0, 1.6).0, Err(TOO_LONG.into()));
    }

    #[test]
    fn a_picture_gets_smaller_before_it_gets_jerky() {
        let all = rungs(1080, 60.0);
        assert_eq!(all[0], Rung { lines: 1080, halved: false });
        let first_halved = all.iter().position(|r| r.halved).unwrap();
        assert!(all[..first_halved].iter().all(|r| r.lines >= 540) && all[first_halved..].iter().all(|r| r.halved && r.lines <= 540));
        assert!(rungs(1080, 30.0).iter().all(|r| !r.halved));
        assert_eq!(rungs(200, 60.0), [Rung { lines: 200, halved: false }], "small already");
        assert_eq!((scaled((1920, 1080), 720), scaled((1080, 1920), 540), scaled((1998, 1080), 480)), ((1280, 720), (540, 960), (888, 480)));
    }

    #[test]
    fn the_sound_leaves_room_for_the_picture() {
        assert_eq!((sound_share(20_000_000, 30.0), sound_share(20_000_000, 180.0), sound_share(20_000_000, 600.0)), (Some(192), Some(128), Some(48)));
        assert!(can_fit(20_000_000, 1200.0) && !can_fit(20_000_000, 3600.0));
    }
}
