//! Reading WAV files (8/16/24/32-bit PCM, 32/64-bit float, WAVE_FORMAT_EXTENSIBLE) and
//! high-quality resampling (windowed sinc).
//!
//! Sound-effect libraries are almost always WAV: it is the audio format to be able to read
//! without a dependency. Other formats will go through FFmpeg (step 3).

use std::f64::consts::PI;

use crate::AudioBuffer;
use crate::source::Clip;

fn u16_at(b: &[u8], i: usize) -> u16 {
    u16::from_le_bytes([b[i], b[i + 1]])
}

fn u32_at(b: &[u8], i: usize) -> u32 {
    u32::from_le_bytes([b[i], b[i + 1], b[i + 2], b[i + 3]])
}

/// Decodes a complete WAV file.
pub fn decode_wav(bytes: &[u8]) -> Result<Clip, String> {
    if bytes.len() < 12 || &bytes[0..4] != b"RIFF" || &bytes[8..12] != b"WAVE" {
        return Err(rveg_core::tr!("not a WAV file (RIFF/WAVE header missing)").into());
    }
    let mut fmt: Option<(u16, usize, u32, u16)> = None;
    let mut data: Option<&[u8]> = None;
    let mut pos = 12;
    while pos + 8 <= bytes.len() {
        let id = &bytes[pos..pos + 4];
        let size = u32_at(bytes, pos + 4) as usize;
        let body = &bytes[pos + 8..(pos + 8 + size).min(bytes.len())];
        match id {
            b"fmt " if body.len() >= 16 => {
                let mut format = u16_at(body, 0);
                if format == 0xFFFE && body.len() >= 26 {
                    format = u16_at(body, 24); // sub-format of WAVE_FORMAT_EXTENSIBLE
                }
                fmt = Some((format, u16_at(body, 2) as usize, u32_at(body, 4), u16_at(body, 14)));
            }
            b"data" => data = Some(body),
            _ => {}
        }
        pos += 8 + size + (size & 1); // chunks are 2-byte aligned
    }
    let (format, channels, sample_rate, bits) = fmt.ok_or_else(|| rveg_core::tr!("“fmt” chunk missing").to_owned())?;
    let data = data.ok_or_else(|| rveg_core::tr!("“data” chunk missing").to_owned())?;
    if channels == 0 || channels > 32 || sample_rate == 0 {
        return Err(rveg_core::tr!("inconsistent format: {channels} channels at {rate} Hz", channels = channels, rate = sample_rate));
    }
    let bytes_per_sample = (bits as usize).div_ceil(8);
    let decode: fn(&[u8]) -> f32 = match (format, bits) {
        (1, 8) => |b| (b[0] as f32 - 128.0) / 128.0,
        (1, 16) => |b| i16::from_le_bytes([b[0], b[1]]) as f32 / 32768.0,
        (1, 24) => |b| (i32::from_le_bytes([0, b[0], b[1], b[2]]) >> 8) as f32 / 8_388_608.0,
        (1, 32) => |b| i32::from_le_bytes([b[0], b[1], b[2], b[3]]) as f32 / 2_147_483_648.0,
        (3, 32) => |b| f32::from_le_bytes([b[0], b[1], b[2], b[3]]),
        (3, 64) => |b| f64::from_le_bytes([b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]]) as f32,
        _ => return Err(rveg_core::tr!("unsupported WAV format (code {format}, {bits} bits)", format = format, bits = bits)),
    };
    let frame_bytes = bytes_per_sample * channels;
    let frames = data.len() / frame_bytes;
    let mut buf = AudioBuffer::new(channels, frames);
    for ch in 0..channels {
        let out = buf.channel_mut(ch);
        for (i, s) in out.iter_mut().enumerate() {
            let at = i * frame_bytes + ch * bytes_per_sample;
            let v = decode(&data[at..at + bytes_per_sample]);
            *s = if v.is_finite() { v } else { 0.0 };
        }
    }
    Ok(Clip { sample_rate, data: buf })
}

/// Encodes to 16-bit WAV (with light triangular dither to avoid quantization distortion on
/// fades).
pub fn encode_wav16(buf: &AudioBuffer, sample_rate: u32) -> Vec<u8> {
    let channels = buf.channels();
    let data_len = buf.frames() * channels * 2;
    let mut out = Vec::with_capacity(44 + data_len);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(36 + data_len as u32).to_le_bytes());
    out.extend_from_slice(b"WAVEfmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&(channels as u16).to_le_bytes());
    out.extend_from_slice(&sample_rate.to_le_bytes());
    out.extend_from_slice(&(sample_rate * channels as u32 * 2).to_le_bytes());
    out.extend_from_slice(&(channels as u16 * 2).to_le_bytes());
    out.extend_from_slice(&16u16.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&(data_len as u32).to_le_bytes());
    let mut seed = 0x1234_5678u32;
    let mut rand = move || {
        seed ^= seed << 13;
        seed ^= seed >> 17;
        seed ^= seed << 5;
        seed as f32 / u32::MAX as f32
    };
    for i in 0..buf.frames() {
        for ch in 0..channels {
            let dither = (rand() - rand()) / 32768.0;
            let v = ((buf.channel(ch)[i] + dither).clamp(-1.0, 1.0) * 32767.0).round() as i16;
            out.extend_from_slice(&v.to_le_bytes());
        }
    }
    out
}

/// Resamples with a windowed sinc (Blackman, 32 points per side), with an anti-aliasing filter
/// when going down in frequency.
pub fn resample(clip: &Clip, target_rate: u32) -> Clip {
    if clip.sample_rate == target_rate || clip.data.frames() == 0 {
        return clip.clone();
    }
    const HALF: i64 = 32;
    let ratio = target_rate as f64 / clip.sample_rate as f64;
    let cutoff = ratio.min(1.0) * 0.97;
    let frames = (clip.data.frames() as f64 * ratio).round() as usize;
    let mut out = AudioBuffer::new(clip.data.channels(), frames);
    let kernel = |x: f64| {
        if x.abs() >= HALF as f64 {
            return 0.0;
        }
        let sinc = if x.abs() < 1e-9 { 1.0 } else { (PI * x * cutoff).sin() / (PI * x * cutoff) };
        let w = 0.42 + 0.5 * (PI * x / HALF as f64).cos() + 0.08 * (2.0 * PI * x / HALF as f64).cos();
        sinc * w * cutoff
    };
    for ch in 0..clip.data.channels() {
        let src = clip.data.channel(ch);
        let n = src.len() as i64;
        let dst = out.channel_mut(ch);
        for (i, d) in dst.iter_mut().enumerate() {
            let pos = i as f64 / ratio;
            let center = pos.floor() as i64;
            let mut acc = 0.0;
            for k in (center - HALF + 1)..=(center + HALF) {
                if (0..n).contains(&k) {
                    acc += src[k as usize] as f64 * kernel(pos - k as f64);
                }
            }
            *d = acc as f32;
        }
    }
    Clip { sample_rate: target_rate, data: out }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fx::sine;

    #[test]
    fn round_trip_16_bit() {
        let src = sine(44_100, 440.0, 0.5, 4410);
        let clip = decode_wav(&encode_wav16(&src, 44_100)).unwrap();
        assert_eq!((clip.sample_rate, clip.data.channels(), clip.data.frames()), (44_100, 2, 4410));
        for (a, b) in clip.data.channel(1).iter().zip(src.channel(1)) {
            assert!((a - b).abs() < 2.0 / 32768.0);
        }
    }

    #[test]
    fn rejects_garbage_without_panicking() {
        assert!(decode_wav(b"not a wav file at all").is_err());
        let mut truncated = encode_wav16(&sine(8000, 100.0, 0.5, 100), 8000);
        truncated.truncate(30);
        assert!(decode_wav(&truncated).is_err());
    }

    #[test]
    fn resampling_keeps_pitch_and_level() {
        let src = Clip { sample_rate: 44_100, data: sine(44_100, 1000.0, 0.5, 44_100) };
        let out = resample(&src, 48_000);
        assert_eq!(out.data.frames(), 48_000);
        let reference = sine(48_000, 1000.0, 0.5, 48_000);
        // Away from the edges, the error is negligible (< −60 dB).
        let err = out.data.channel(0)[1000..47_000]
            .iter()
            .zip(&reference.channel(0)[1000..47_000])
            .fold(0.0f32, |m, (a, b)| m.max((a - b).abs()));
        assert!(err < 0.0005, "error {err}");
    }
}
