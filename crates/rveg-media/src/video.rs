//! Décodage vidéo à accès aléatoire par un processus `ffmpeg`.
//!
//! Le moteur demande l'image *n* dans n'importe quel ordre. On garde des processus de décodage
//! ouverts tant que les demandes avancent (lecture, rendu) ; une demande en arrière ou loin devant
//! lance FFmpeg avec un saut précis (`-ss` avant `-i` : saut à l'image clé puis décodage jusqu'à
//! l'image voulue). Jusqu'à [`MAX_DECODERS`] décodeurs par fichier : un même fichier est souvent lu
//! à plusieurs endroits à la fois (clip coupé en deux avec une transition entre les morceaux, export
//! pendant que l'aperçu tourne). Les images décodées restent dans un petit cache : en 8 bits, ou
//! en 10 bits pour les sources qui en ont plus (log des caméras, HDR, ProRes), au même débit.
//!
//! La cadence est rendue constante (`fps`) : l'image *n* est toujours celle de l'instant n / cadence,
//! même pour une vidéo de téléphone à cadence variable.

use std::collections::VecDeque;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdout, Stdio};
use std::sync::{Arc, Mutex};

use rveg_core::{FrameRate, Time};
use rveg_video::{Frame, VideoSource};

use crate::probe::VideoInfo;
use crate::tools::{NO_FFMPEG, command, first_error, tools};

/// Mémoire maximale du cache d'images d'un média.
const CACHE_BYTES: usize = 384 << 20;
/// Au-delà de cet écart vers l'avant, relancer avec un saut coûte moins que décoder.
const MAX_FORWARD: i64 = 90;
/// Images décodées avant celle demandée lors d'un saut.
const PREROLL: i64 = 8;
/// Positions de lecture simultanées d'un même fichier.
pub const MAX_DECODERS: usize = 4;

/// Saut vers l'image `index` et filtre de cadence qui fait de la première image sortie exactement
/// celle-là.
///
/// Le saut vise ¼ d'image avant la cible (FFmpeg décale alors les horodatages pour que ce point
/// devienne 0) et la grille de sortie est ancrée sur la cible (`start_time` = ¼ d'image) : la case
/// *k* de la grille est l'instant (index + k) / cadence du fichier, comme pour un décodage depuis
/// le début. Viser une demi-image laisserait l'arrondi du filtre hésiter entre deux images.
fn seek_args(cmd: &mut std::process::Command, index: i64, rate: FrameRate) -> String {
    let frame = 1.0 / rate.fps();
    if index > 0 {
        cmd.args(["-ss", &format!("{:.6}", (index as f64 - 0.25) * frame)]);
        format!("fps={}/{}:start_time={:.6}", rate.num, rate.den, 0.25 * frame)
    } else {
        format!("fps={}/{}:start_time=0", rate.num, rate.den)
    }
}

struct Decoder {
    child: Child,
    out: ChildStdout,
    next: i64,
    /// Dernière utilisation (le plus ancien est fermé en premier).
    used: u64,
}

impl Drop for Decoder {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[derive(Default)]
struct State {
    decoders: Vec<Decoder>,
    clock: u64,
    cache: VecDeque<(i64, Arc<Vec<u8>>)>,
    /// Dernière image réellement présente (la durée annoncée peut être un peu optimiste).
    end: Option<i64>,
    error: Option<String>,
    spawns: u32,
}

/// Pixels demandés à FFmpeg : 8 bits, ou 10 bits tassés dans 32 (même débit, sans
/// transparence), ou 16 bits avec transparence.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Pixels {
    Rgba8,
    Rgb10,
    Rgba16,
}

impl Pixels {
    fn of(info: &VideoInfo) -> Pixels {
        match (info.deep(), info.has_alpha()) {
            (false, _) => Pixels::Rgba8,
            (true, false) => Pixels::Rgb10,
            (true, true) => Pixels::Rgba16,
        }
    }

    fn ffmpeg(self) -> &'static str {
        match self {
            Pixels::Rgba8 => "rgba",
            Pixels::Rgb10 => "x2rgb10le",
            Pixels::Rgba16 => "rgba64le",
        }
    }

    fn bytes(self) -> usize {
        match self {
            Pixels::Rgba8 | Pixels::Rgb10 => 4,
            Pixels::Rgba16 => 8,
        }
    }

    fn frame(self, width: u32, height: u32, data: &[u8]) -> Frame {
        match self {
            Pixels::Rgba8 => Frame::from_rgba8(width, height, data),
            Pixels::Rgb10 => Frame::from_x2rgb10(width, height, data),
            Pixels::Rgba16 => Frame::from_rgba16(width, height, data),
        }
    }
}

pub struct FfmpegVideo {
    path: PathBuf,
    info: VideoInfo,
    pixels: Pixels,
    frames: i64,
    cache_frames: usize,
    state: Mutex<State>,
}

impl std::fmt::Debug for FfmpegVideo {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FfmpegVideo").field("path", &self.path).field("info", &self.info).finish()
    }
}

impl FfmpegVideo {
    pub fn new(path: &Path, info: VideoInfo) -> FfmpegVideo {
        let pixels = Pixels::of(&info);
        let bytes = info.width as usize * info.height as usize * pixels.bytes();
        FfmpegVideo {
            path: path.to_path_buf(),
            pixels,
            frames: info.frame_count(),
            cache_frames: (CACHE_BYTES / bytes.max(1)).clamp(4, 240),
            info,
            state: Mutex::new(State::default()),
        }
    }

    pub fn info(&self) -> &VideoInfo {
        &self.info
    }

    /// Nombre de lancements de FFmpeg (pour les tests de performance).
    pub fn spawns(&self) -> u32 {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).spawns
    }

    /// Dernière erreur de décodage, s'il y en a eu une.
    pub fn error(&self) -> Option<String> {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).error.clone()
    }

    fn frame_bytes(&self) -> usize {
        self.info.width as usize * self.info.height as usize * self.pixels.bytes()
    }

    fn spawn(&self, index: i64) -> Result<Decoder, String> {
        let tools = tools().ok_or(NO_FFMPEG)?;
        let rate = self.info.frame_rate;
        let mut cmd = command(&tools.ffmpeg);
        cmd.args(["-v", "error", "-nostdin"]);
        let filter = seek_args(&mut cmd, index, rate);
        cmd.arg("-i")
            .arg(&self.path)
            .args(["-map", "0:v:0", "-an", "-sn", "-dn"])
            .args(["-vf", &filter])
            .args(["-pix_fmt", self.pixels.ffmpeg(), "-f", "rawvideo", "-"])
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        let mut child = cmd.spawn().map_err(|e| format!("ffmpeg : {e}"))?;
        let out = child.stdout.take().ok_or("ffmpeg : pas de sortie")?;
        Ok(Decoder { child, out, next: index, used: 0 })
    }

    /// Pixels RVBA de l'image `n` (déjà bornée).
    fn rgba(&self, n: i64) -> Option<Arc<Vec<u8>>> {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let n = st.end.map_or(n, |end| n.min(end));
        if let Some((_, data)) = st.cache.iter().find(|(i, _)| *i == n) {
            return Some(data.clone());
        }
        st.clock += 1;
        let clock = st.clock;
        // Le décodeur le plus proche en amont de l'image voulue, sinon un nouveau.
        let best = st.decoders.iter().enumerate().filter(|(_, d)| d.next <= n && n - d.next <= MAX_FORWARD).max_by_key(|(_, d)| d.next).map(|(i, _)| i);
        let mut decoder = match best {
            Some(i) => st.decoders.swap_remove(i),
            None => {
                if st.decoders.len() >= MAX_DECODERS {
                    if let Some(oldest) = st.decoders.iter().enumerate().min_by_key(|(_, d)| d.used).map(|(i, _)| i) {
                        st.decoders.swap_remove(oldest);
                    }
                }
                // Quelques images d'avance : les fils de rendu demandent les images dans le désordre.
                match self.spawn((n - PREROLL).max(0)) {
                    Ok(d) => {
                        st.spawns += 1;
                        d
                    }
                    Err(e) => {
                        st.error = Some(e);
                        return None;
                    }
                }
            }
        };
        decoder.used = clock;
        let size = self.frame_bytes();
        loop {
            let mut buf = vec![0u8; size];
            match decoder.out.read_exact(&mut buf) {
                Ok(()) => {
                    let i = decoder.next;
                    decoder.next += 1;
                    let data = Arc::new(buf);
                    if !st.cache.iter().any(|(j, _)| *j == i) {
                        st.cache.push_back((i, data.clone()));
                        while st.cache.len() > self.cache_frames {
                            st.cache.pop_front();
                        }
                    }
                    if i >= n {
                        st.decoders.push(decoder);
                        return Some(data);
                    }
                }
                Err(_) => {
                    // Fin du fichier avant l'image voulue : la vidéo est plus courte qu'annoncé.
                    let last = decoder.next - 1;
                    drop(decoder);
                    if last < 0 {
                        st.error.get_or_insert_with(|| "décodage impossible".into());
                        return None;
                    }
                    let end = st.end.map_or(last, |e| e.min(last));
                    st.end = Some(end);
                    drop(st);
                    return self.rgba(end);
                }
            }
        }
    }
}

impl VideoSource for FfmpegVideo {
    fn size(&self) -> (u32, u32) {
        (self.info.width, self.info.height)
    }

    fn frame_rate(&self) -> FrameRate {
        self.info.frame_rate
    }

    fn duration(&self) -> Option<Time> {
        Some(self.info.frame_rate.time_of_frame(self.frames))
    }

    fn color_space(&self) -> rveg_video::color::ColorSpace {
        self.info.color_space()
    }

    fn frame(&self, index: i64) -> Frame {
        let n = index.clamp(0, self.frames - 1);
        match self.rgba(n) {
            Some(data) => self.pixels.frame(self.info.width, self.info.height, &data),
            None => Frame::new(self.info.width, self.info.height),
        }
    }

    fn thumbnail(&self, index: i64, width: u32, height: u32) -> Frame {
        let (width, height) = (width.max(1), height.max(1));
        let n = index.clamp(0, self.frames - 1);
        // Déjà décodée pour la lecture : on la réduit.
        let cached = self.state.lock().unwrap_or_else(|e| e.into_inner()).cache.iter().find(|(i, _)| *i == n).map(|(_, d)| d.clone());
        if let Some(data) = cached {
            return self.pixels.frame(self.info.width, self.info.height, &data).downscale(width, height);
        }
        // Sinon, un décodage à part, réduit par FFmpeg : la lecture n'est pas dérangée.
        let Some(tools) = tools() else { return Frame::new(width, height) };
        let mut cmd = command(&tools.ffmpeg);
        cmd.args(["-v", "error", "-nostdin"]);
        let filter = seek_args(&mut cmd, n, self.info.frame_rate);
        let out = cmd
            .arg("-i")
            .arg(&self.path)
            .args(["-map", "0:v:0", "-an", "-frames:v", "1"])
            .args(["-vf", &format!("{filter},scale={width}:{height}:flags=area")])
            .args(["-pix_fmt", "rgba", "-f", "rawvideo", "-"])
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .output();
        match out {
            Ok(o) if o.stdout.len() == width as usize * height as usize * 4 => Frame::from_rgba8(width, height, &o.stdout),
            _ => Frame::new(width, height),
        }
    }
}

/// Image fixe (PNG, JPEG…), transparence comprise.
#[derive(Debug)]
pub struct StillImage {
    frame: Frame,
    rate: FrameRate,
}

impl StillImage {
    pub fn load(path: &Path, info: &VideoInfo, rate: FrameRate) -> Result<StillImage, String> {
        let tools = tools().ok_or(NO_FFMPEG)?;
        let out = command(&tools.ffmpeg)
            .args(["-v", "error", "-nostdin", "-i"])
            .arg(path)
            .args(["-map", "0:v:0", "-frames:v", "1", "-pix_fmt", "rgba64le", "-f", "rawvideo", "-"])
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .output()
            .map_err(|e| format!("ffmpeg : {e}"))?;
        let expected = info.width as usize * info.height as usize * 8;
        if !out.status.success() || out.stdout.len() != expected {
            return Err(format!("image illisible ({})", first_error(&out.stderr)));
        }
        Ok(StillImage { frame: Frame::from_rgba16(info.width, info.height, &out.stdout), rate })
    }
}

impl VideoSource for StillImage {
    fn size(&self) -> (u32, u32) {
        self.frame.size()
    }

    fn frame_rate(&self) -> FrameRate {
        self.rate
    }

    fn duration(&self) -> Option<Time> {
        None
    }

    fn frame(&self, _: i64) -> Frame {
        self.frame.clone()
    }
}
