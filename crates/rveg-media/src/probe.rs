//! Ce que contient un fichier (`ffprobe`).

use std::path::Path;
use std::process::Stdio;

use rveg_core::{FrameRate, Time};
use serde_json::Value;

use crate::tools::{NO_FFMPEG, command, first_error, tools};

#[derive(Clone, Debug, PartialEq)]
pub struct VideoInfo {
    /// Taille affichée (rotation des vidéos de téléphone déjà appliquée).
    pub width: u32,
    pub height: u32,
    pub frame_rate: FrameRate,
    pub duration: Option<Time>,
    /// Image fixe (PNG, JPEG…) plutôt que vidéo.
    pub still: bool,
    pub codec: String,
    /// Courbe de transfert déclarée (`color_transfer` de FFmpeg : « arib-std-b67 » = HLG…).
    pub transfer: String,
    /// Primaires déclarées (`color_primaries` : « bt2020 »…).
    pub primaries: String,
    /// Format des pixels décodés (`pix_fmt` : « yuv420p10le »…).
    pub pix_fmt: String,
    /// Bits par composante annoncés (0 : inconnu).
    pub bits: u32,
}

impl VideoInfo {
    /// Espace de couleur d'après les étiquettes du fichier (les log des caméras ne sont jamais
    /// étiquetés : on les choisit à la main dans le panneau Couleur).
    pub fn color_space(&self) -> rveg_video::color::ColorSpace {
        use rveg_video::color::ColorSpace;
        match (self.transfer.as_str(), self.primaries.as_str()) {
            ("arib-std-b67", _) => ColorSpace::Hlg,
            ("smpte2084", _) => ColorSpace::Pq,
            (_, "bt2020") => ColorSpace::Rec2020,
            _ => ColorSpace::Rec709,
        }
    }
}

impl VideoInfo {
    /// Plus de 8 bits par composante (log des caméras, HDR, ProRes) : à décoder sans les
    /// ramener à 8 bits, qui feraient des marches dans les dégradés une fois étalonnés.
    pub fn deep(&self) -> bool {
        let f = self.pix_fmt.as_str();
        let core = f.strip_suffix("le").or_else(|| f.strip_suffix("be"));
        let bits = core.map_or(0, |c| {
            let n = c.len() - c.trim_end_matches(|ch: char| ch.is_ascii_digit()).len();
            c[c.len() - n..].parse::<u32>().unwrap_or(0)
        });
        self.bits > 8 || (9..=64).contains(&bits) || ["p21", "p41", "y21", "xv3", "v210", "x2rgb10", "x2bgr10"].iter().any(|k| f.starts_with(k))
    }

    /// Le format porte une transparence.
    pub fn has_alpha(&self) -> bool {
        let f = self.pix_fmt.as_str();
        ["yuva", "gbrap", "ya", "rgba", "bgra", "argb", "abgr"].iter().any(|k| f.starts_with(k))
    }

    /// Nombre d'images (au moins 1).
    pub fn frame_count(&self) -> i64 {
        match self.duration {
            Some(d) if !self.still => ((d.seconds() * self.frame_rate.fps()).round() as i64).max(1),
            _ => 1,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct AudioInfo {
    pub sample_rate: u32,
    pub channels: usize,
    pub duration: Option<Time>,
    pub codec: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct MediaInfo {
    pub video: Option<VideoInfo>,
    pub audio: Option<AudioInfo>,
    pub duration: Option<Time>,
    pub format: String,
}

pub fn probe(path: &Path) -> Result<MediaInfo, String> {
    let tools = tools().ok_or(NO_FFMPEG)?;
    if !path.is_file() {
        return Err("fichier introuvable".into());
    }
    let out = command(&tools.ffprobe)
        .args(["-v", "error", "-print_format", "json", "-show_format", "-show_streams"])
        .arg(path)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .map_err(|e| format!("ffprobe : {e}"))?;
    if !out.status.success() {
        return Err(format!("fichier illisible ({})", first_error(&out.stderr)));
    }
    let v: Value = serde_json::from_slice(&out.stdout).map_err(|e| format!("réponse de ffprobe illisible : {e}"))?;
    parse(&v)
}

fn num(v: &Value) -> Option<f64> {
    match v {
        Value::Number(n) => n.as_f64(),
        Value::String(s) => s.trim().parse().ok(),
        _ => None,
    }
    .filter(|x: &f64| x.is_finite())
}

fn seconds(v: &Value) -> Option<Time> {
    num(v).filter(|s| *s > 0.0).map(Time::from_seconds)
}

/// « 30000/1001 » → cadence, si elle est plausible (1 à 1000 im/s).
fn rate(v: &Value) -> Option<FrameRate> {
    let s = v.as_str()?;
    let (n, d) = s.split_once('/').unwrap_or((s, "1"));
    FrameRate::reduced(n.trim().parse().ok()?, d.trim().parse().ok()?)
}

/// Cadence d'un flux vidéo. `r_frame_rate` est la cadence de base ; mais quand elle est très
/// haute et dépasse nettement la moyenne, c'est l'horloge du conteneur (1000 pour un WebM à
/// cadence variable, 90 000 pour un téléphone…) et non une vraie cadence : on prend la
/// moyenne. Une vraie vidéo à 1000 im/s a ses deux valeurs égales.
fn stream_rate(s: &Value) -> FrameRate {
    match (rate(&s["r_frame_rate"]), rate(&s["avg_frame_rate"])) {
        (Some(r), Some(avg)) if r.fps() > 240.0 && r.fps() > avg.fps() * 1.5 => avg,
        (Some(r), _) => r,
        (None, Some(avg)) => avg,
        (None, None) => FrameRate::FPS_30,
    }
}

const IMAGE_CODECS: [&str; 8] = ["png", "mjpeg", "jpegls", "bmp", "tiff", "webp", "targa", "jpeg2000"];

pub(crate) fn parse(v: &Value) -> Result<MediaInfo, String> {
    let format = &v["format"];
    let format_name = format["format_name"].as_str().unwrap_or("").to_owned();
    let duration = seconds(&format["duration"]);
    let streams = v["streams"].as_array().cloned().unwrap_or_default();

    let video = streams
        .iter()
        .find(|s| s["codec_type"] == "video" && s["disposition"]["attached_pic"].as_i64() != Some(1))
        .map(|s| {
            let codec = s["codec_name"].as_str().unwrap_or("?").to_owned();
            let (mut w, mut h) = (num(&s["width"]).unwrap_or(0.0) as u32, num(&s["height"]).unwrap_or(0.0) as u32);
            // Rotation des vidéos de téléphone : FFmpeg la corrige au décodage.
            let rotation = s["side_data_list"]
                .as_array()
                .and_then(|l| l.iter().find_map(|d| num(&d["rotation"])))
                .or_else(|| num(&s["tags"]["rotate"]))
                .unwrap_or(0.0);
            if (rotation.round() as i64).rem_euclid(180) == 90 {
                std::mem::swap(&mut w, &mut h);
            }
            let stream_duration = seconds(&s["duration"]).or(duration);
            let single = num(&s["nb_frames"]).is_some_and(|n| n <= 1.0);
            let still = format_name.contains("image2") || format_name.ends_with("_pipe") || (IMAGE_CODECS.contains(&codec.as_str()) && (single || stream_duration.is_none()));
            VideoInfo {
                width: w,
                height: h,
                frame_rate: stream_rate(s),
                duration: if still { None } else { stream_duration },
                still,
                codec,
                transfer: s["color_transfer"].as_str().unwrap_or("").to_owned(),
                primaries: s["color_primaries"].as_str().unwrap_or("").to_owned(),
                pix_fmt: s["pix_fmt"].as_str().unwrap_or("").to_owned(),
                bits: num(&s["bits_per_raw_sample"]).unwrap_or(0.0) as u32,
            }
        })
        .filter(|v| v.width > 0 && v.height > 0);

    let audio = streams.iter().find(|s| s["codec_type"] == "audio").map(|s| AudioInfo {
        sample_rate: num(&s["sample_rate"]).unwrap_or(48_000.0) as u32,
        channels: num(&s["channels"]).unwrap_or(2.0) as usize,
        duration: seconds(&s["duration"]).or(duration),
        codec: s["codec_name"].as_str().unwrap_or("?").to_owned(),
    });

    if video.is_none() && audio.is_none() {
        return Err("aucune piste vidéo ni audio".into());
    }
    Ok(MediaInfo { video, audio, duration, format: format_name })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn phone_video_is_rotated_and_vfr_rate_falls_back() {
        let v: Value = serde_json::from_str(
            r#"{"format":{"format_name":"mov,mp4,m4a,3gp,3g2,mj2","duration":"12.5"},
                "streams":[
                  {"codec_type":"video","codec_name":"hevc","width":1920,"height":1080,
                   "r_frame_rate":"90000/1","avg_frame_rate":"30000/1001","duration":"12.48",
                   "side_data_list":[{"side_data_type":"Display Matrix","rotation":-90}]},
                  {"codec_type":"audio","codec_name":"aac","sample_rate":"48000","channels":2}]}"#,
        )
        .unwrap();
        let info = parse(&v).unwrap();
        let video = info.video.unwrap();
        assert_eq!((video.width, video.height), (1080, 1920));
        assert_eq!(video.color_space(), rveg_video::color::ColorSpace::Rec709);
        assert_eq!(video.frame_rate, FrameRate::FPS_29_97);
        assert!(!video.still);
        assert_eq!(info.audio.unwrap().duration, Some(Time::from_seconds(12.5)));
    }

    #[test]
    fn high_frame_rates_are_kept_but_container_clocks_are_not() {
        let stream = |r: &str, avg: &str| -> FrameRate {
            let v: Value = serde_json::from_str(&format!(
                r#"{{"format":{{"format_name":"matroska,webm","duration":"2.0"}},"streams":[{{"codec_type":"video","codec_name":"h264","width":1280,"height":720,"r_frame_rate":"{r}","avg_frame_rate":"{avg}"}}]}}"#
            ))
            .unwrap();
            parse(&v).unwrap().video.unwrap().frame_rate
        };
        // Vraie cadence élevée : les deux valeurs concordent.
        assert_eq!(stream("1000/1", "1000/1"), FrameRate::new(1000, 1));
        assert_eq!(stream("600/1", "600/1"), FrameRate::new(600, 1));
        assert_eq!(stream("960/1", "0/0"), FrameRate::new(960, 1));
        // Horloge du conteneur (WebM à cadence variable) : on garde la moyenne.
        assert_eq!(stream("1000/1", "30/1"), FrameRate::FPS_30);
        // Cadence variable ordinaire : la cadence de base, comme avant.
        assert_eq!(stream("60/1", "24/1"), FrameRate::FPS_60);
        // Au-delà de 1000 im/s : pas une cadence plausible.
        assert_eq!(stream("90000/1", "0/0"), FrameRate::FPS_30);
    }

    #[test]
    fn images_and_cover_art() {
        let png: Value = serde_json::from_str(r#"{"format":{"format_name":"png_pipe"},"streams":[{"codec_type":"video","codec_name":"png","width":40,"height":30,"r_frame_rate":"25/1"}]}"#).unwrap();
        let info = parse(&png).unwrap();
        assert!(info.video.as_ref().unwrap().still);
        assert_eq!(info.video.unwrap().frame_count(), 1);
        // Une pochette d'album n'est pas une vidéo.
        let mp3: Value = serde_json::from_str(r#"{"format":{"format_name":"mp3","duration":"3.0"},"streams":[{"codec_type":"audio","codec_name":"mp3","sample_rate":"44100","channels":2},{"codec_type":"video","codec_name":"mjpeg","width":500,"height":500,"disposition":{"attached_pic":1}}]}"#).unwrap();
        let info = parse(&mp3).unwrap();
        assert!(info.video.is_none());
        assert_eq!(info.audio.unwrap().sample_rate, 44_100);
    }
}
