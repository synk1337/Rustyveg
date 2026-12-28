//! A file of several sounds that last the same time, each on a track of its own: what the voice, the music and
//! the effects of a recording become once taken apart.
//!
//! They are written as they come, without anything on the disk in between, and compressed without a loss (FLAC,
//! 16 bits: what rounding adds is a hundred thousand times quieter than the loudest sound).

use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Stdio};

use rveg_audio::AudioBuffer;
use rveg_core::i18n::tr;

use crate::tools::{NO_FFMPEG, command, first_error, tools};

/// The file being written. Taken away if it is not [finished](Tracks::finish).
pub struct Tracks {
    child: Option<Child>,
    stdin: Option<ChildStdin>,
    messages: Option<std::thread::JoinHandle<Vec<u8>>>,
    channels: usize,
    count: usize,
    to: PathBuf,
    /// Its name until it is whole.
    meanwhile: PathBuf,
    bytes: Vec<u8>,
}

impl Tracks {
    /// One track for each of `names`, at `sample_rate`, with `channels` channels (1 or 2).
    pub fn create(to: &Path, sample_rate: u32, channels: usize, names: &[&str]) -> Result<Tracks, String> {
        let tools = tools().ok_or_else(|| tr(NO_FFMPEG))?;
        let channels = channels.clamp(1, 2);
        let mut name = to.file_name().unwrap_or_default().to_owned();
        name.push(".part");
        let meanwhile = to.with_file_name(name);
        let mut cmd = command(&tools.ffmpeg);
        cmd.args(["-y", "-v", "error", "-f", "s16le", "-ar", &sample_rate.to_string(), "-ac", &(channels * names.len()).to_string(), "-i", "pipe:0"]);
        let copies: String = (0..names.len()).map(|i| format!("[a{i}]")).collect();
        let mut graph = format!("[0:a]asplit={}{copies}", names.len());
        for i in 0..names.len() {
            let layout = if channels == 1 { format!("mono|c0=c{i}") } else { format!("stereo|c0=c{}|c1=c{}", 2 * i, 2 * i + 1) };
            graph += &format!(";[a{i}]pan={layout}[o{i}]");
        }
        cmd.args(["-filter_complex", &graph]);
        for (i, name) in names.iter().enumerate() {
            cmd.args(["-map", &format!("[o{i}]"), &format!("-metadata:s:a:{i}"), &format!("title={name}")]);
        }
        cmd.args(["-c:a", "flac", "-f", "matroska"]).arg(&meanwhile);
        let mut child = cmd.stdin(Stdio::piped()).stdout(Stdio::null()).stderr(Stdio::piped()).spawn().map_err(|e| format!("ffmpeg: {e}"))?;
        let stdin = child.stdin.take();
        let messages = child.stderr.take().map(|mut e| {
            std::thread::spawn(move || {
                let mut v = Vec::new();
                let _ = e.read_to_end(&mut v);
                v
            })
        });
        Ok(Tracks { child: Some(child), stdin, messages, channels, count: names.len(), to: to.to_owned(), meanwhile, bytes: Vec::new() })
    }

    /// What follows of each sound: as many samples of all of them. Beyond 1, they are cut off.
    pub fn write(&mut self, sounds: &[AudioBuffer]) -> Result<(), String> {
        let frames = sounds.first().map_or(0, AudioBuffer::frames);
        debug_assert!(sounds.len() == self.count && sounds.iter().all(|s| s.frames() == frames && s.channels() == self.channels));
        let each = 2 * self.channels * self.count;
        self.bytes.clear();
        self.bytes.resize(each * frames, 0);
        for (k, line) in sounds.iter().flat_map(|s| (0..self.channels).map(|ch| s.channel(ch))).enumerate() {
            for (to, v) in self.bytes.chunks_exact_mut(each).zip(line) {
                to[2 * k..2 * k + 2].copy_from_slice(&((v * 32_768.0).round().clamp(-32_768.0, 32_767.0) as i16).to_le_bytes());
            }
        }
        let written = self.stdin.as_mut().map(|s| s.write_all(&self.bytes));
        if !matches!(written, Some(Ok(()))) {
            // FFmpeg stopped: it says why.
            return Err(self.wait().err().unwrap_or_else(|| tr("FFmpeg stopped").into()));
        }
        Ok(())
    }

    fn wait(&mut self) -> Result<(), String> {
        self.stdin = None;
        let status = self.child.take().map(|mut c| c.wait());
        let messages = self.messages.take().and_then(|m| m.join().ok()).unwrap_or_default();
        match status {
            Some(Ok(s)) if s.success() => Ok(()),
            Some(Err(e)) => Err(format!("FFmpeg: {e}")),
            _ => Err(format!("FFmpeg: {}", first_error(&messages))),
        }
    }

    /// The file is whole: it takes its name.
    pub fn finish(mut self) -> Result<(), String> {
        self.wait()?;
        std::fs::rename(&self.meanwhile, &self.to).map_err(|e| format!("{}: {e}", self.to.display()))
    }
}

impl Drop for Tracks {
    fn drop(&mut self) {
        self.stdin = None;
        if let Some(mut c) = self.child.take() {
            let _ = c.kill();
            let _ = c.wait();
        }
        let _ = std::fs::remove_file(&self.meanwhile);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn several_sounds_go_in_one_file_and_come_back() {
        if tools().is_none() {
            return;
        }
        let dir = std::env::temp_dir().join(format!("rustyveg-tracks-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        for channels in [1, 2] {
            let to = dir.join(format!("match ({channels}).mka"));
            let tone = |k: usize, ch: usize, i: usize| (i as f32 * (0.01 + 0.004 * (2 * k + ch) as f32)).sin() * 0.2 * (k + 1) as f32;
            let part = |k: usize, from: usize, len: usize| {
                let mut b = AudioBuffer::new(channels, len);
                (0..channels).for_each(|ch| b.channel_mut(ch).iter_mut().enumerate().for_each(|(i, v)| *v = tone(k, ch, from + i)));
                b
            };
            let mut file = Tracks::create(&to, 48_000, channels, &["Voice", "Music", "Effects"]).unwrap();
            for (from, len) in [(0, 30_000), (30_000, 1), (30_001, 0), (30_001, 65_999)] {
                file.write(&[0, 1, 2].map(|k| part(k, from, len))).unwrap();
            }
            assert!(!to.exists(), "not before it is whole");
            file.finish().unwrap();
            let read = crate::open(&to, 48_000, 2, rveg_core::FrameRate::FPS_30).unwrap();
            assert_eq!(read.sounds.iter().map(|s| (s.name.as_str(), s.audio.channels())).collect::<Vec<_>>(), [("Voice", channels), ("Music", channels), ("Effects", channels)]);
            for (k, s) in read.sounds.iter().enumerate() {
                assert_eq!(s.audio.duration(), Some(rveg_core::Time::from_seconds(2.0)));
                let mut got = AudioBuffer::new(channels, 96_000);
                s.audio.read(0, &mut got);
                let worst = (0..channels).flat_map(|ch| got.channel(ch).iter().enumerate().map(move |(i, v)| (v - tone(k, ch, i)).abs())).fold(0.0, f32::max);
                assert!(worst < 3e-5, "{worst}");
            }
        }
        // Given up: nothing is left of it.
        let to = dir.join("given up.mka");
        let mut file = Tracks::create(&to, 48_000, 2, &["Voice"]).unwrap();
        file.write(&[AudioBuffer::new(2, 4800)]).unwrap();
        drop(file);
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 2);
        // Nowhere to write it.
        let mut file = Tracks::create(&dir.join("nowhere").join("x.mka"), 48_000, 2, &["Voice"]).unwrap();
        let told = (0..200).find_map(|_| file.write(&[AudioBuffer::new(2, 48_000)]).err());
        assert!(told.is_some_and(|e| e.starts_with("FFmpeg: ")));
        std::fs::remove_dir_all(dir).ok();
    }
}
