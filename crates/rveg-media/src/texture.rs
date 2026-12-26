//! A picture of the user made small, to be kept in a project ([`rveg_core::pictures`]).

use std::path::Path;

use rveg_core::i18n::tr;

use crate::tools::{NO_FFMPEG, command, first_error, tools};

/// The picture `path` (or the first frame of a video) as a PNG file of at most `longest` pixels a
/// side, over black.
pub fn texture(path: &Path, longest: u32) -> Result<Vec<u8>, String> {
    let ffmpeg = &tools().ok_or_else(|| tr(NO_FFMPEG))?.ffmpeg;
    let fit = format!("scale='min({longest},iw)':'min({longest},ih)':force_original_aspect_ratio=decrease:flags=area+accurate_rnd+full_chroma_int");
    let out = command(ffmpeg)
        .args(["-v", "error", "-nostdin", "-i"])
        .arg(path)
        .args(["-map", "0:v:0", "-frames:v", "1", "-vf", &format!("format=rgba,premultiply=inplace=1,{fit},format=rgb24"), "-c:v", "png", "-f", "image2pipe", "-"])
        .output()
        .map_err(|e| e.to_string())?;
    if out.stdout.is_empty() {
        return Err(rveg_core::tr!("unreadable image ({error})", error = first_error(&out.stderr)));
    }
    Ok(out.stdout)
}
