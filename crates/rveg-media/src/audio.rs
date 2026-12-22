//! Audio decoding: whole tracks, as 32-bit float, at the project's sample rate and channel
//! count. FFmpeg resamples and downmixes multichannel; mono sound stays mono, for the engine to
//! play on every channel (FFmpeg would lower it by 3 dB).
//!
//! A recording may hold several tracks (the game, the microphone, the chat…): each is a sound of
//! its own, decoded at the same time as the others.

use std::io::Read;
use std::path::Path;
use std::process::Stdio;
use std::sync::Arc;

use rveg_audio::source::Clip;
use rveg_audio::{Aside, AudioBuffer, AudioSource, Together, together};
use rveg_core::i18n::tr;

use crate::probe::AudioInfo;
use crate::tools::{NO_FFMPEG, command, first_error, tools};

/// One of the sounds of a media.
#[derive(Clone, Debug)]
pub struct Sound {
    pub audio: Arc<dyn AudioSource>,
    /// The name it was given ("Mic"), empty if it has none of its own.
    pub name: String,
    /// Why it is not placed with the others.
    pub aside: Option<Aside>,
}

impl Sound {
    /// The only sound of a media.
    pub fn alone(audio: Arc<dyn AudioSource>) -> Sound {
        Sound { audio, name: String::new(), aside: None }
    }
}

/// What is heard of `sounds` when those of `chosen` play together.
pub fn heard(sounds: &[Sound], chosen: &[usize]) -> Option<Arc<dyn AudioSource>> {
    let mut playing: Vec<Arc<dyn AudioSource>> = chosen.iter().filter_map(|i| sounds.get(*i)).map(|s| s.audio.clone()).collect();
    if playing.len() > 1 { Some(Arc::new(Together(playing))) } else { playing.pop() }
}

/// Decodes the track `info` of a file. It starts with the file, as the pictures do: silence comes
/// first if the sound was recorded later, and fills its gaps.
pub fn decode_audio(path: &Path, info: &AudioInfo, sample_rate: u32, channels: usize) -> Result<Clip, String> {
    decode_part(path, info, sample_rate, channels, None)
}

/// [`decode_audio`], up to `end` seconds.
fn decode_part(path: &Path, info: &AudioInfo, sample_rate: u32, channels: usize, end: Option<f64>) -> Result<Clip, String> {
    let tools = tools().ok_or_else(|| tr(NO_FFMPEG))?;
    let channels = if info.channels == 1 { 1 } else { channels.max(1) };
    let mut child = command(&tools.ffmpeg)
        .args(["-v", "error", "-nostdin"])
        .args(end.map(|s| ["-t".to_owned(), s.to_string()]).into_iter().flatten())
        .arg("-i")
        .arg(path)
        .args(["-map", &format!("0:a:{}", info.index), "-vn", "-sn", "-dn", "-af", "aresample=async=1:first_pts=0"])
        .args(["-ac", &channels.to_string(), "-ar", &sample_rate.to_string(), "-f", "f32le", "-"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("ffmpeg: {e}"))?;
    let (mut out, mut err) = (child.stdout.take().expect("piped"), child.stderr.take().expect("piped"));
    let errors = std::thread::spawn(move || {
        let mut text = Vec::new();
        let _ = err.read_to_end(&mut text);
        text
    });
    // An hour takes more than a gigabyte: put in place as it comes, without a copy of it all.
    let seconds = info.duration.map_or(0.0, |d| d.seconds().min(end.unwrap_or(f64::MAX)));
    let expected = ((seconds + 1.0) * f64::from(sample_rate)) as usize;
    let mut data: Vec<Vec<f32>> = (0..channels).map(|ch| Vec::with_capacity(expected * if ch == 0 { channels } else { 1 })).collect();
    let (mut buf, mut held) = (vec![0u8; 1 << 18], 0);
    let frame = 4 * channels;
    loop {
        let n = match out.read(&mut buf[held..]) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => break,
        };
        held += n;
        let whole = held / frame * frame;
        for samples in buf[..whole].chunks_exact(frame) {
            for (ch, bytes) in samples.chunks_exact(4).enumerate() {
                let v = f32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
                data[ch].push(if v.is_finite() { v } else { 0.0 });
            }
        }
        buf.copy_within(whole..held, 0);
        held -= whole;
    }
    let status = child.wait().map_err(|e| format!("ffmpeg: {e}"))?;
    let errors = errors.join().unwrap_or_default();
    if !status.success() {
        return Err(rveg_core::tr!("unreadable audio ({error})", error = first_error(&errors)));
    }
    Ok(Clip { sample_rate, data: AudioBuffer::from_channels(data) })
}

/// The tracks of a file without those that say the same thing in another language than the one a
/// player plays (a film).
fn same_language(tracks: &[AudioInfo]) -> impl Iterator<Item = &AudioInfo> {
    let main = tracks.iter().find(|t| t.default).or(tracks.first()).map_or("", |t| t.language.as_str());
    tracks.iter().filter(move |t| main.is_empty() || t.language.is_empty() || t.language == main)
}

/// Which tracks do not come with the others, once decoded.
fn left_aside(tracks: &[AudioInfo], audio: &[Arc<dyn AudioSource>]) -> Vec<Option<Aside>> {
    let mut asides = together::asides(audio);
    let same: Vec<usize> = same_language(tracks).map(|t| t.index).collect();
    for (aside, track) in asides.iter_mut().zip(tracks) {
        if aside.is_none() && !same.contains(&track.index) {
            *aside = Some(Aside::Language);
        }
    }
    // At least one is placed, even silent.
    if let (true, Some(first)) = (asides.iter().all(Option::is_some), asides.first_mut()) {
        *first = None;
    }
    asides
}

/// The tracks of a file that will come together, by listening to its first seconds only: what is
/// shown while the file is dragged over the timeline.
pub fn likely_sounds<'a>(path: &Path, tracks: &'a [AudioInfo]) -> Vec<&'a AudioInfo> {
    const LISTENED: f64 = 40.0;
    if tracks.len() < 2 {
        return tracks.iter().collect();
    }
    let read = |t: &AudioInfo| decode_part(path, t, 48_000, 1, Some(LISTENED)).unwrap_or(Clip { sample_rate: 48_000, data: AudioBuffer::new(1, 0) });
    let audio: Vec<Arc<dyn AudioSource>> = std::thread::scope(|scope| {
        let jobs: Vec<_> = tracks.iter().map(|t| scope.spawn(|| read(t))).collect();
        jobs.into_iter().filter_map(|j| j.join().ok()).map(|c| Arc::new(c) as Arc<dyn AudioSource>).collect()
    });
    let asides = left_aside(tracks, &audio);
    tracks.iter().zip(asides).filter(|(_, a)| a.is_none()).map(|(t, _)| t).collect()
}

/// Decodes all the tracks of a file, at the same time, and says which ones are left aside. An
/// unreadable track is silent; `Err` if none can be read, and otherwise the first problem.
pub(crate) fn decode_all(path: &Path, tracks: &[AudioInfo], sample_rate: u32, channels: usize) -> Result<(Vec<Sound>, Option<String>), String> {
    if tracks.is_empty() {
        return Ok((Vec::new(), None));
    }
    let decoded: Vec<Result<Clip, String>> = std::thread::scope(|scope| {
        let jobs: Vec<_> = tracks.iter().map(|t| scope.spawn(|| decode_audio(path, t, sample_rate, channels))).collect();
        jobs.into_iter().map(|j| j.join().unwrap_or_else(|_| Err(rveg_core::tr!("unknown error").into()))).collect()
    });
    let problem = decoded.iter().find_map(|d| d.as_ref().err().cloned());
    if let (true, Some(problem)) = (decoded.iter().all(Result::is_err), &problem) {
        return Err(problem.clone());
    }
    let audio: Vec<Arc<dyn AudioSource>> =
        decoded.into_iter().map(|d| Arc::new(d.unwrap_or_else(|_| Clip { sample_rate, data: AudioBuffer::new(1, 0) })) as Arc<dyn AudioSource>).collect();
    let asides = left_aside(tracks, &audio);
    let languages = asides.contains(&Some(Aside::Language));
    let name = |t: &AudioInfo| match tracks.len() {
        1 => String::new(),
        _ if t.name.is_empty() && languages => t.language.to_uppercase(),
        _ => t.name.clone(),
    };
    let sounds = audio.into_iter().zip(tracks).zip(asides).map(|((audio, t), aside)| Sound { audio, name: name(t), aside }).collect();
    Ok((sounds, problem))
}
