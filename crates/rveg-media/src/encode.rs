//! Export : les images rendues partent dans le tube d'entrée de `ffmpeg`, le son dans un fichier
//! temporaire ; FFmpeg encode (H.264, HEVC ou ProRes) et multiplexe.
//!
//! SDR : Rec.709, 8 bits (ProRes : 10 bits, nourri en 16 bits). HDR : Rec.2020 PQ ou HLG en
//! 10 bits, HEVC Main 10 ou ProRes, avec les étiquettes de couleur ; en HEVC PQ, les
//! métadonnées HDR10 (écran de mastering, MaxCLL) sont écrites dans le flux.

use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Stdio};
use std::thread::JoinHandle;

use rveg_audio::AudioBuffer;
use rveg_core::FrameRate;
use rveg_video::color::{Hdr, HdrTransfer};
use rveg_video::{Frame, Rgba};

use crate::tools::{NO_FFMPEG, command, first_error, tools};

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum VideoCodec {
    /// H.264 (x264) : lisible partout.
    H264,
    /// HEVC (x265) : fichiers deux fois plus petits à qualité égale.
    Hevc,
    /// ProRes 422 HQ : pour reprendre le montage ailleurs (fichiers lourds).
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

    /// Le codec porte une sortie HDR (10 bits).
    pub fn supports_hdr(self) -> bool {
        self != VideoCodec::H264
    }
}

/// Message quand on demande du HDR en H.264.
pub const NO_HDR_H264: &str = "le HDR s'exporte en HEVC ou en ProRes (H.264 reste en SDR 8 bits)";

#[derive(Copy, Clone, Debug, PartialEq)]
pub struct EncodeOptions {
    pub codec: VideoCodec,
    /// Facteur de qualité constante (x264/x265 : 0 = sans perte, 18 ≈ transparent, 23 = défaut).
    pub crf: u8,
    pub audio_kbps: u32,
    /// Sortie HDR (celle du projet) ; `None` : SDR Rec.709.
    pub hdr: Option<Hdr>,
}

impl Default for EncodeOptions {
    fn default() -> Self {
        EncodeOptions { codec: VideoCodec::H264, crf: 18, audio_kbps: 320, hdr: None }
    }
}

/// Ce que l'encodeur reçoit pour chaque image.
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
    /// Démarre l'encodage de `out` ; `audio` est le mixage complet (ou `None` : sans son).
    pub fn start(out: &Path, width: u32, height: u32, rate: FrameRate, audio: Option<(&AudioBuffer, u32)>, opts: &EncodeOptions) -> Result<Encoder, String> {
        let tools = tools().ok_or(NO_FFMPEG)?;
        if opts.hdr.is_some() && !opts.codec.supports_hdr() {
            return Err(NO_HDR_H264.into());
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
                std::fs::write(&tmp, bytes).map_err(|e| format!("fichier son temporaire : {e}"))?;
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
        // Conversion RVB → YUV (BT.709, ou BT.2020 en HDR), plage vidéo, dimensions paires pour le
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
        // Les étiquettes de couleur sont posées sur les images elles-mêmes (`setparams`) : les
        // options de sortie seules sont écrasées par celles des images filtrées (« unknown »).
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
                        // Écran de mastering P3-D65 (unités de 0,00002 et de 0,0001 cd/m²) ; MaxCLL :
                        // la crête, que l'image ne dépasse jamais (elle y est écrêtée).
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
        let mut child = cmd.spawn().map_err(|e| format!("ffmpeg : {e}"))?;
        let stdin = child.stdin.take();
        let mut err = child.stderr.take().ok_or("ffmpeg : pas de sortie d'erreur")?;
        // La sortie d'erreur est vidée en continu, sinon FFmpeg pourrait se bloquer.
        let stderr = std::thread::spawn(move || {
            let mut v = Vec::new();
            let _ = err.read_to_end(&mut v);
            v
        });
        Ok(Encoder { child: Some(child), stdin, stderr: Some(stderr), size: (width, height), feed, audio_tmp, out: out.to_path_buf() })
    }

    pub fn write(&mut self, frame: &Frame) -> Result<(), String> {
        if frame.size() != self.size {
            return Err(format!("image de {:?} au lieu de {:?}", frame.size(), self.size));
        }
        let bytes = match self.feed {
            Feed::Rgb8 => frame.to_rgb8(Rgba::BLACK),
            Feed::Rgb16 => frame.to_rgb16(Rgba::BLACK),
            Feed::Hdr(h) => h.rgb48(frame),
        };
        let stdin = self.stdin.as_mut().ok_or("encodeur fermé")?;
        if stdin.write_all(&bytes).is_err() {
            // FFmpeg s'est arrêté : son message d'erreur dit pourquoi.
            self.stdin = None;
            return Err(self.wait().err().unwrap_or_else(|| "FFmpeg s'est arrêté".into()));
        }
        Ok(())
    }

    fn wait(&mut self) -> Result<(), String> {
        self.stdin = None;
        let status = self.child.take().map(|mut c| c.wait());
        let stderr = self.stderr.take().and_then(|h| h.join().ok()).unwrap_or_default();
        match status {
            Some(Ok(s)) if s.success() => Ok(()),
            Some(Ok(_)) => Err(format!("FFmpeg : {}", first_error(&stderr))),
            Some(Err(e)) => Err(format!("FFmpeg : {e}")),
            None => Err("encodeur déjà fermé".into()),
        }
    }

    /// Termine le fichier.
    pub fn finish(mut self) -> Result<(), String> {
        self.wait()
    }

    /// Abandonne : arrête FFmpeg et supprime le fichier incomplet.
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
