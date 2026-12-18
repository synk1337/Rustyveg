//! Audio decoding: the whole track, as 32-bit float, at the project's sample rate and channel
//! count. FFmpeg resamples and downmixes multichannel; mono sound is copied as-is onto every
//! channel (FFmpeg would lower it by 3 dB).

use std::path::Path;
use std::process::Stdio;

use rveg_audio::AudioBuffer;
use rveg_audio::source::Clip;
use rveg_core::i18n::tr;

use crate::tools::{NO_FFMPEG, command, first_error, tools};

pub fn decode_audio(path: &Path, sample_rate: u32, channels: usize, source_channels: usize) -> Result<Clip, String> {
    let tools = tools().ok_or_else(|| tr(NO_FFMPEG))?;
    let out_channels = channels.max(1);
    let channels = if source_channels == 1 { 1 } else { out_channels };
    let out = command(&tools.ffmpeg)
        .args(["-v", "error", "-nostdin", "-i"])
        .arg(path)
        .args(["-map", "0:a:0", "-vn", "-sn", "-dn"])
        .args(["-ac", &channels.to_string(), "-ar", &sample_rate.to_string(), "-f", "f32le", "-"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .map_err(|e| format!("ffmpeg: {e}"))?;
    if !out.status.success() {
        return Err(rveg_core::tr!("unreadable audio ({error})", error = first_error(&out.stderr)));
    }
    let samples: Vec<f32> = out.stdout.chunks_exact(4).map(|b| f32::from_le_bytes([b[0], b[1], b[2], b[3]])).collect();
    let frames = samples.len() / channels;
    let mut data = AudioBuffer::new(out_channels, frames);
    for ch in 0..out_channels {
        let src = ch.min(channels - 1);
        let dst = data.channel_mut(ch);
        for (f, d) in dst.iter_mut().enumerate() {
            let v = samples[f * channels + src];
            *d = if v.is_finite() { v } else { 0.0 };
        }
    }
    Ok(Clip { sample_rate, data })
}
