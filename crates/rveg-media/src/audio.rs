//! Audio decoding: whole tracks, as 32-bit float, at the project's sample rate and channel
//! count. FFmpeg resamples and downmixes multichannel; mono sound stays mono, for the engine to
//! play on both sides (FFmpeg would lower it by 3 dB). In a project on six speakers, stereo stays stereo too.
//!
//! A recording may hold several tracks (the game, the microphone, the chat…): each is a sound of
//! its own, decoded at the same time as the others.

use std::io::Read;
use std::path::Path;
use std::process::Stdio;
use std::sync::Arc;
use std::sync::mpsc::sync_channel;

use rveg_audio::{Aside, AudioSource, Together, together};
use rveg_core::i18n::tr;

use crate::probe::AudioInfo;
use crate::store::{Keeper, Kept, Store};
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

/// The channels a track is decoded to: a mono sound stays so, and a stereo one, for the engine to place it.
fn channels_for(info: &AudioInfo, channels: usize) -> usize {
    match info.channels {
        1 => 1,
        2 if channels > 2 => 2,
        _ => channels.max(1),
    }
}

/// Decodes the track `info` of a file, up to `end` seconds, on `channels` channels. It starts with
/// the file, as the pictures do: silence comes first if the sound was recorded later, and fills its
/// gaps. The samples go to the disk as they come: an hour of them takes more than a gigabyte.
fn decode(path: &Path, info: &AudioInfo, sample_rate: u32, channels: usize, end: Option<f64>, mut to: Keeper) -> Result<Kept, String> {
    let tools = tools().ok_or_else(|| tr(NO_FFMPEG))?;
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
    // Written on another thread: FFmpeg goes on meanwhile.
    let frame = 4 * channels;
    let written = std::thread::scope(|scope| {
        let (tx, rx) = sync_channel::<Vec<u8>>(16);
        let writer = scope.spawn(move || {
            rx.into_iter().for_each(|samples| to.push(&samples));
            to
        });
        let (mut buf, mut held) = (vec![0u8; 1 << 18], 0);
        loop {
            let n = match out.read(&mut buf[held..]) {
                Ok(0) => break,
                Ok(n) => n,
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(_) => break,
            };
            held += n;
            let whole = held / frame * frame;
            if whole < buf.len() / 2 {
                continue;
            }
            if tx.send(buf[..whole].to_vec()).is_err() {
                break;
            }
            buf.copy_within(whole..held, 0);
            held -= whole;
        }
        let _ = tx.send(buf[..held / frame * frame].to_vec());
        drop(tx);
        writer.join()
    });
    // Closed first: FFmpeg would wait forever to give the rest.
    drop(out);
    let status = child.wait().map_err(|e| format!("ffmpeg: {e}"))?;
    let errors = errors.join().unwrap_or_default();
    if !status.success() {
        return Err(rveg_core::tr!("unreadable audio ({error})", error = first_error(&errors)));
    }
    written.map(Keeper::finish).map_err(|_| rveg_core::tr!("unknown error").into())
}

/// A track that says nothing.
fn nothing(sample_rate: u32) -> Kept {
    Keeper::for_now(sample_rate, 1).finish()
}

/// The tracks of a file without those that say the same thing in another language than the one a
/// player plays (a film).
fn same_language(tracks: &[AudioInfo]) -> impl Iterator<Item = &AudioInfo> {
    let main = tracks.iter().find(|t| t.default).or(tracks.first()).map_or("", |t| t.language.as_str());
    tracks.iter().filter(move |t| main.is_empty() || t.language.is_empty() || t.language == main)
}

/// Which tracks do not come with the others, once decoded: found by listening, unless that is
/// noted with them.
fn left_aside(tracks: &[AudioInfo], kept: &[Kept]) -> Vec<Option<Aside>> {
    let known: Option<Vec<_>> = kept.iter().map(Kept::aside).collect();
    let mut asides = known.unwrap_or_else(|| {
        let asides = together::asides(&kept.iter().map(Kept::source).collect::<Vec<_>>());
        kept.iter().zip(&asides).for_each(|(k, a)| k.note_aside(*a));
        asides
    });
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
    let read = |t: &AudioInfo| decode(path, t, 48_000, 1, Some(LISTENED), Keeper::for_now(48_000, 1)).unwrap_or_else(|_| nothing(48_000));
    let kept: Vec<Kept> = std::thread::scope(|scope| {
        let jobs: Vec<_> = tracks.iter().map(|t| scope.spawn(|| read(t))).collect();
        jobs.into_iter().filter_map(|j| j.join().ok()).collect()
    });
    let asides = left_aside(tracks, &kept);
    tracks.iter().zip(asides).filter(|(_, a)| a.is_none()).map(|(t, _)| t).collect()
}

/// Decodes all the tracks of a file, at the same time, and says which ones are left aside. Those
/// `store` has already are taken from there. An unreadable track is silent; `Err` if none can be
/// read, and otherwise the first problem.
pub(crate) fn decode_all(store: &Store, path: &Path, tracks: &[AudioInfo], sample_rate: u32, channels: usize) -> Result<(Vec<Sound>, Option<String>), String> {
    if tracks.is_empty() {
        return Ok((Vec::new(), None));
    }
    let read = |t: &AudioInfo| {
        let channels = channels_for(t, channels);
        match store.find(path, t, sample_rate, channels) {
            Some(found) => Ok(Kept::Stored(found)),
            None => decode(path, t, sample_rate, channels, None, store.keeper(path, t, sample_rate, channels)),
        }
    };
    let decoded: Vec<Result<Kept, String>> = std::thread::scope(|scope| {
        let jobs: Vec<_> = tracks.iter().map(|t| scope.spawn(|| read(t))).collect();
        jobs.into_iter().map(|j| j.join().unwrap_or_else(|_| Err(rveg_core::tr!("unknown error").into()))).collect()
    });
    let problem = decoded.iter().find_map(|d| d.as_ref().err().cloned());
    if let (true, Some(problem)) = (decoded.iter().all(Result::is_err), &problem) {
        return Err(problem.clone());
    }
    let kept: Vec<Kept> = decoded.into_iter().map(|d| d.unwrap_or_else(|_| nothing(sample_rate))).collect();
    let asides = left_aside(tracks, &kept);
    let languages = asides.contains(&Some(Aside::Language));
    let name = |t: &AudioInfo| match tracks.len() {
        1 => String::new(),
        _ if t.name.is_empty() && languages => t.language.to_uppercase(),
        _ => t.name.clone(),
    };
    let sounds = kept.iter().zip(tracks).zip(asides).map(|((kept, t), aside)| Sound { audio: kept.source(), name: name(t), aside }).collect();
    Ok((sounds, problem))
}
