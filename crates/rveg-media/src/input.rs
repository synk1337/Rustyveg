//! How FFmpeg is given the pictures of a video from any of its frames on: those of a film, of an
//! interlaced film (two for each of its frames), or numbered pictures.

use std::io::{self, Write};
use std::path::Path;
use std::process::{Child, Command, Stdio};

use rveg_core::FrameRate;

use crate::probe::{VideoInfo, Woven};

/// The rate at which numbered pictures are read: their frames are counted, whatever the rate they are
/// shown at.
const COUNTED: u32 = 25;

/// Seek to frame `index`, plus a frame-rate filter that makes the first output frame exactly
/// that one.
///
/// The seek aims ¼ frame before the target (FFmpeg then shifts the timestamps so that this point
/// becomes 0) and the output grid is anchored on the target (`start_time` = ¼ frame): grid slot
/// *k* is the file's time (index + k) / rate, as with decoding from the start. Aiming half a
/// frame would leave the filter's rounding hesitating between two frames.
pub(crate) fn seek_args(cmd: &mut Command, index: i64, rate: FrameRate) -> String {
    let frame = 1.0 / rate.fps();
    if index > 0 {
        cmd.args(["-ss", &format!("{:.6}", (index as f64 - 0.25) * frame)]);
        format!("fps={}/{}:start_time={:.6}", rate.num, rate.den, 0.25 * frame)
    } else {
        format!("fps={}/{}:start_time=0", rate.num, rate.den)
    }
}

/// What a command of FFmpeg reads, once [given](Input::of) to it.
pub(crate) struct Input {
    /// The filters that come first: the frame asked for is the first that comes out of them.
    pub filter: String,
    /// The list of the pictures to read, for its standard input.
    list: Option<String>,
}

impl Input {
    /// Adds to `cmd` what reads the video `path` from its frame `index` on, `-i` included.
    pub fn of(cmd: &mut Command, path: &Path, info: &VideoInfo, index: i64) -> Input {
        let index = index.max(0);
        cmd.args(&info.before);
        if let Some(series) = &info.series {
            // One of another size or another format, in the middle: FFmpeg would start its filters again, and
            // count from zero.
            cmd.args(["-reinit_filter", "0"]);
            let filter = format!("fps={COUNTED}:start_time=0");
            if let Some((pattern, number)) = series.pattern(index) {
                cmd.args(["-f", "image2", "-pattern_type", "sequence", "-framerate", &COUNTED.to_string(), "-start_number", &number.to_string(), "-i", &pattern]);
                return Input { filter, list: None };
            }
            cmd.args(["-f", "concat", "-safe", "0", "-protocol_whitelist", "file,pipe,fd,crypto,data", "-i", "pipe:0"]);
            return Input { filter, list: Some(series.list(index, 1_000_000 / u64::from(COUNTED)).unwrap_or_default()) };
        }
        // The frame to go to for this one: near the beginning, the very first, some files cannot go to those
        // after it.
        let lead = i64::from(info.lead);
        let near = if lead > 0 { (info.file_rate().fps() * 0.25) as i64 } else { 0 };
        let go = |n: i64| if n - lead <= near { 0 } else { n - lead };
        let filter = match info.woven {
            None => {
                let first = go(index);
                let start = seek_args(cmd, first, info.frame_rate);
                if index > first { format!("{start},trim=start_frame={},setpts=PTS-STARTPTS", index - first) } else { start }
            }
            Some(woven) => {
                // What the lines of a moment are filled with depends on the frames around: one more before it.
                let first = go(index / 2 - 1);
                let start = seek_args(cmd, first, info.file_rate());
                let (order, which) = match woven {
                    Woven::Flagged => ("auto", "interlaced"),
                    Woven::Top => ("tff", "all"),
                    Woven::Bottom => ("bff", "all"),
                };
                let FrameRate { num, den } = info.frame_rate;
                format!("{start},bwdif=mode=send_field:parity={order}:deint={which},fps={num}/{den}:start_time=0,trim=start_frame={},setpts=PTS-STARTPTS", index - first * 2)
            }
        };
        cmd.arg("-i").arg(path);
        Input { filter, list: None }
    }

    /// Starts the command.
    pub fn start(self, cmd: &mut Command) -> io::Result<Child> {
        let Some(list) = self.list else { return cmd.spawn() };
        let mut child = cmd.stdin(Stdio::piped()).spawn()?;
        if let Some(mut to) = child.stdin.take() {
            // FFmpeg reads all of it before anything else, unless it has given up already.
            let _ = to.write_all(list.as_bytes());
        }
        Ok(child)
    }
}
