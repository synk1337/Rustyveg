//! Export: rendered frames go into `ffmpeg`'s input pipe, audio into a temporary file; FFmpeg
//! encodes (H.264, HEVC or ProRes) and muxes.
//!
//! SDR: Rec.709, 8 bits (ProRes: 10 bits, fed as 16 bits). HDR: Rec.2020 PQ or HLG in 10 bits,
//! HEVC Main 10 or ProRes, with color tags; in PQ HEVC, the HDR10 metadata (mastering display,
//! MaxCLL) is written into the stream.

use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Stdio};
use std::thread::JoinHandle;

use rveg_audio::AudioBuffer;
use rveg_core::FrameRate;
use rveg_core::i18n::{n_, tr};
use rveg_video::color::{Hdr, HdrTransfer};
use rveg_video::{Frame, Rgba};

use crate::tools::{NO_FFMPEG, command, first_error, tools};

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum VideoCodec {
        /// H.264 (x264): plays everywhere.
    H264,
        /// HEVC (x265): files half the size at equal quality.
    Hevc,
        /// ProRes 422 HQ: to continue editing elsewhere (large files).
    ProRes,
}

impl VideoCodec {
    pub const ALL: [VideoCodec; 3] = [VideoCodec::H264, VideoCodec::Hevc, VideoCodec::ProRes];

    pub fn label(self) -> &'static str {
        match self {
            VideoCodec::H264 => "MP4 — H.264",
            VideoCodec::Hevc => "MP4 — HEVC (H.265)",
            VideoCodec::ProRes => "MOV — ProRes 422 HQ",
        }
    }

    pub fn extension(self) -> &'static str {
        match self {
            VideoCodec::ProRes => "mov",
            _ => "mp4",
        }
    }

        /// The codec carries HDR output (10 bits).
    pub fn supports_hdr(self) -> bool {
        self != VideoCodec::H264
    }
}

/// Message when HDR is requested with H.264.
pub const NO_HDR_H264: &str = n_("HDR exports to HEVC or ProRes (H.264 stays 8-bit SDR)");

#[derive(Copy, Clone, Debug, PartialEq)]
pub struct EncodeOptions {
    pub codec: VideoCodec,
        /// Constant quality factor (x264/x265: 0 = lossless, 18 ≈ transparent, 23 = default).
    pub crf: u8,
    pub audio_kbps: u32,
        /// HDR output (the project's); `None`: SDR Rec.709.
    pub hdr: Option<Hdr>,
}

impl Default for EncodeOptions {
    fn default() -> Self {
        EncodeOptions { codec: VideoCodec::H264, crf: 18, audio_kbps: 320, hdr: None }
    }
}

/// What the encoder receives for each frame.
#[derive(Copy, Clone, Debug, PartialEq)]
enum Feed {
    Rgb8,
    Rgb16,
    Hdr(Hdr),
}

pub struct Encoder {
    child: Option<Child>,
    stdin: Option<ChildStdin>,
    stderr: Option<JoinHandle<Vec<u8>>>,
    size: (u32, u32),
    feed: Feed,
    audio_tmp: Option<PathBuf>,
    out: PathBuf,
}

impl Encoder {
        /// Starts encoding `out`; `audio` is the full mix (or `None`: no sound).
    pub fn start(out: &Path, width: u32, height: u32, rate: FrameRate, audio: Option<(&AudioBuffer, u32)>, opts: &EncodeOptions) -> Result<Encoder, String> {
        let tools = tools().ok_or_else(|| tr(NO_FFMPEG))?;
        if opts.hdr.is_some() && !opts.codec.supports_hdr() {
            return Err(tr(NO_HDR_H264).into());
        }
        let feed = match opts.hdr {
            Some(h) => Feed::Hdr(h),
            None if opts.codec == VideoCodec::ProRes => Feed::Rgb16,
            None => Feed::Rgb8,
        };
        let audio_tmp = match audio {
            Some((buf, _)) => {
                let tmp = std::env::temp_dir().join(format!("rustyveg-export-{}-{}.f32", std::process::id(), out.file_stem().map_or("x".into(), |s| s.to_string_lossy().into_owned())));
                let bytes: Vec<u8> = buf.interleaved().iter().flat_map(|s| s.to_le_bytes()).collect();
                std::fs::write(&tmp, bytes).map_err(|e| rveg_core::tr!("temporary audio file: {error}", error = e))?;
                Some(tmp)
            }
            None => None,
        };
        let mut cmd = command(&tools.ffmpeg);
        cmd.args(["-y", "-v", "error"])
            .args(["-f", "rawvideo", "-pix_fmt", if feed == Feed::Rgb8 { "rgb24" } else { "rgb48le" }, "-s", &format!("{width}x{height}"), "-framerate", &format!("{}/{}", rate.num, rate.den), "-i", "-"]);
        if let (Some(tmp), Some((buf, sr))) = (&audio_tmp, audio) {
            cmd.args(["-f", "f32le", "-ar", &sr.to_string(), "-ac", &buf.channels().to_string(), "-i"]).arg(tmp);
        }
        cmd.args(["-map", "0:v:0"]);
        if audio_tmp.is_some() {
            cmd.args(["-map", "1:a:0"]);
        }
        // RGB → YUV conversion (BT.709, or BT.2020 in HDR), video range, even dimensions for
        // 4:2:0.
        let (pix, even) = match opts.codec {
            VideoCodec::ProRes => ("yuv422p10le", "pad=ceil(iw/2)*2:ih"),
            _ if opts.hdr.is_some() => ("yuv420p10le", "pad=ceil(iw/2)*2:ceil(ih/2)*2"),
            _ => ("yuv420p", "pad=ceil(iw/2)*2:ceil(ih/2)*2"),
        };
        let (matrix, primaries, trc, x265_trc) = match opts.hdr.map(|h| h.transfer) {
            None => ("bt709", "bt709", "bt709", "bt709"),
            Some(HdrTransfer::Pq) => ("bt2020nc", "bt2020", "smpte2084", "smpte2084"),
            Some(HdrTransfer::Hlg) => ("bt2020nc", "bt2020", "arib-std-b67", "arib-std-b67"),
        };
        let scale_matrix = if opts.hdr.is_some() { "bt2020" } else { "bt709" };
        // Color tags are set on the frames themselves (`setparams`): output options alone are
        // overridden by those of the filtered frames ("unknown").
        cmd.args([
            "-vf",
            &format!("{even},scale=out_color_matrix={scale_matrix}:out_range=tv,format={pix},setparams=color_primaries={primaries}:color_trc={trc}:colorspace={matrix}:range=tv"),
        ]);
        match opts.codec {
            VideoCodec::H264 => cmd.args(["-c:v", "libx264", "-preset", "medium", "-crf", &opts.crf.to_string()]),
            VideoCodec::Hevc => {
                let mut params = format!("log-level=error:colorprim={primaries}:transfer={x265_trc}:colormatrix={matrix}:range=limited");
                if let Some(h) = opts.hdr {
                    params.push_str(":repeat-headers=1");
                    if h.transfer == HdrTransfer::Pq {
                        // P3-D65 mastering display (units of 0.00002 and 0.0001 cd/m²); MaxCLL:
                        // the peak, which the picture never exceeds (it is clipped there).
                        let peak = h.peak.round() as u32;
                        params.push_str(&format!(":hdr10=1:master-display=G(13250,34500)B(7500,3000)R(34000,16000)WP(15635,16450)L({},1):max-cll={peak},0", peak * 10_000));
                    }
                }
                cmd.args(["-c:v", "libx265", "-preset", "medium", "-crf", &(opts.crf + 4).to_string(), "-tag:v", "hvc1", "-x265-params", &params])
            }
            VideoCodec::ProRes => cmd.args(["-c:v", "prores_ks", "-profile:v", "3", "-vendor", "apl0"]),
        };
        cmd.args(["-colorspace", matrix, "-color_primaries", primaries, "-color_trc", trc, "-color_range", "tv"]);
        if audio_tmp.is_some() {
            match opts.codec {
                VideoCodec::ProRes => cmd.args(["-c:a", "pcm_s24le"]),
                _ => cmd.args(["-c:a", "aac", "-b:a", &format!("{}k", opts.audio_kbps)]),
            };
        }
        if opts.codec != VideoCodec::ProRes {
            cmd.args(["-movflags", "+faststart"]);
        }
        cmd.arg(out).stdin(Stdio::piped()).stdout(Stdio::null()).stderr(Stdio::piped());
        let mut child = cmd.spawn().map_err(|e| format!("ffmpeg: {e}"))?;
        let stdin = child.stdin.take();
        let mut err = child.stderr.take().ok_or_else(|| rveg_core::tr!("ffmpeg: no error output"))?;
        // The error output is drained continuously, otherwise FFmpeg could block.
        let stderr = std::thread::spawn(move || {
            let mut v = Vec::new();
            let _ = err.read_to_end(&mut v);
            v
        });
        Ok(Encoder { child: Some(child), stdin, stderr: Some(stderr), size: (width, height), feed, audio_tmp, out: out.to_path_buf() })
    }

    pub fn write(&mut self, frame: &Frame) -> Result<(), String> {
        if frame.size() != self.size {
            return Err(rveg_core::tr!("frame of {got} instead of {expected}", got = format!("{:?}", frame.size()), expected = format!("{:?}", self.size)));
        }
        let bytes = match self.feed {
            Feed::Rgb8 => frame.to_rgb8(Rgba::BLACK),
            Feed::Rgb16 => frame.to_rgb16(Rgba::BLACK),
            Feed::Hdr(h) => h.rgb48(frame),
        };
        let stdin = self.stdin.as_mut().ok_or_else(|| rveg_core::tr!("encoder closed"))?;
        if stdin.write_all(&bytes).is_err() {
            // FFmpeg stopped: its error message says why.
            self.stdin = None;
            return Err(self.wait().err().unwrap_or_else(|| rveg_core::tr!("FFmpeg stopped").into()));
        }
        Ok(())
    }

    fn wait(&mut self) -> Result<(), String> {
        self.stdin = None;
        let status = self.child.take().map(|mut c| c.wait());
        let stderr = self.stderr.take().and_then(|h| h.join().ok()).unwrap_or_default();
        match status {
            Some(Ok(s)) if s.success() => Ok(()),
            Some(Ok(_)) => Err(format!("FFmpeg: {}", first_error(&stderr))),
            Some(Err(e)) => Err(format!("FFmpeg: {e}")),
            None => Err(rveg_core::tr!("encoder already closed").into()),
        }
    }

        /// Finishes the file.
    pub fn finish(mut self) -> Result<(), String> {
        self.wait()
    }

        /// Aborts: stops FFmpeg and deletes the incomplete file.
    pub fn cancel(mut self) {
        self.stdin = None;
        if let Some(mut c) = self.child.take() {
            let _ = c.kill();
            let _ = c.wait();
        }
        let _ = std::fs::remove_file(&self.out);
    }
}

impl Drop for Encoder {
    fn drop(&mut self) {
        self.stdin = None;
        if let Some(mut c) = self.child.take() {
            let _ = c.kill();
            let _ = c.wait();
        }
        if let Some(tmp) = &self.audio_tmp {
            let _ = std::fs::remove_file(tmp);
        }
    }
}
