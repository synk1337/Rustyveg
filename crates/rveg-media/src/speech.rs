//! Speech to text, on this computer: the `whisper` filter of FFmpeg (whisper.cpp, on the graphics
//! card when it can) fed with pieces of sound, and the models it needs, downloaded once.
//!
//! The filter cuts its input every so many seconds, wherever that falls, unless a voice detector
//! runs along; that one listens to the same sound over and over and makes the work twenty times
//! longer. Here the pieces are cut beforehand, in the silences ([`rveg_audio::speech::pieces`]), and
//! each is given the exact length of the filter's own, so that both always agree.

use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Stdio};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{RecvTimeoutError, channel};
use std::time::Duration;

use rveg_audio::speech::{PIECE, Phrase};
use rveg_core::i18n::{n_, tr};
use rveg_core::tr;

use crate::tools::{command, tools};

/// A speech model: a file to download once.
#[derive(Debug, PartialEq, Eq)]
pub struct Model {
    pub id: &'static str,
    pub name: &'static str,
    /// What it is good for.
    pub note: &'static str,
    pub file: &'static str,
    pub bytes: u64,
    pub sha256: &'static str,
}

/// The models offered, the best first: OpenAI's Whisper in whisper.cpp's format (MIT licence).
pub const MODELS: [Model; 2] = [
    Model {
        id: "precise",
        name: n_("Precise"),
        note: n_("The fewest mistakes, even over music and in a noisy game"),
        file: "ggml-large-v3-turbo-q5_0.bin",
        bytes: 574_041_195,
        sha256: "394221709cd5ad1f40c46e6031ca61bce88931e6e088c188294c6d5a55ffa7e2",
    },
    Model {
        id: "light",
        name: n_("Lightweight"),
        note: n_("For a modest computer: a few more mistakes"),
        file: "ggml-small-q5_1.bin",
        bytes: 190_085_487,
        sha256: "ae85e4a935d7a567bd102fe55afc16bb595bdb618e11b2fc7591bc08120411bb",
    },
];

impl Model {
    /// Where it is downloaded from: the models published by the author of whisper.cpp, at a version
    /// that does not change.
    pub fn url(&self) -> String {
        format!("https://huggingface.co/ggerganov/whisper.cpp/resolve/5359861c739e955e79d9a303bcbc70fb988958b1/{}", self.file)
    }

    /// Its file in `folder`, if it is there whole.
    pub fn in_folder(&self, folder: &Path) -> Option<PathBuf> {
        let path = folder.join(self.file);
        std::fs::metadata(&path).is_ok_and(|m| m.len() == self.bytes).then_some(path)
    }
}

/// The languages offered, by their codes; their names are those they give themselves.
pub const LANGUAGES: [(&str, &str); 30] = [
    ("en", "English"),
    ("fr", "Français"),
    ("es", "Español"),
    ("pt", "Português"),
    ("de", "Deutsch"),
    ("it", "Italiano"),
    ("nl", "Nederlands"),
    ("pl", "Polski"),
    ("cs", "Čeština"),
    ("sk", "Slovenčina"),
    ("hu", "Magyar"),
    ("ro", "Română"),
    ("sv", "Svenska"),
    ("da", "Dansk"),
    ("no", "Norsk"),
    ("fi", "Suomi"),
    ("el", "Ελληνικά"),
    ("tr", "Türkçe"),
    ("ru", "Русский"),
    ("uk", "Українська"),
    ("ar", "العربية"),
    ("he", "עברית"),
    ("hi", "हिन्दी"),
    ("id", "Bahasa Indonesia"),
    ("vi", "Tiếng Việt"),
    ("th", "ไทย"),
    ("ja", "日本語"),
    ("ko", "한국어"),
    ("zh", "中文"),
    ("ca", "Català"),
];

/// A sentence heard: in which piece, and in which language it seems to be.
#[derive(Clone, Debug, PartialEq)]
pub struct Heard {
    pub piece: usize,
    pub phrase: Phrase,
    pub language: String,
}

static CAN: OnceLock<bool> = OnceLock::new();

/// What [`can_hear`] answered, without waiting for FFmpeg: `None` if it was not asked yet.
pub fn known_to_hear() -> Option<bool> {
    CAN.get().copied()
}

/// Whether the FFmpeg found can write down speech: from its version 8, in the "full" builds.
pub fn can_hear() -> bool {
    *CAN.get_or_init(|| {
        let Some(t) = tools() else { return false };
        let out = command(&t.ffmpeg).args(["-hide_banner", "-h", "filter=whisper"]).output();
        out.is_ok_and(|o| String::from_utf8_lossy(&o.stdout).contains("whisper.cpp"))
    })
}

/// A program stopped if it is let go before its end.
struct Running(Child);

impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// Writes down the `pieces` (mono, at `rate`) with the model `model`, in `language` (`None`: each
/// piece in its own). `next` gives them one at a time, as the work goes on; `heard` gets the
/// sentences in order.
pub fn hear(model: &Path, language: Option<&str>, rate: u32, next: impl FnMut() -> Option<Vec<f32>> + Send, mut heard: impl FnMut(Heard), stop: &AtomicBool) -> Result<(), String> {
    let mut next = next;
    let mut gpu = true;
    let mut again = Vec::new().into_iter();
    loop {
        match run(model, language, rate, &mut || again.next().or_else(&mut next), &mut heard, stop, gpu) {
            Ok(()) => return Ok(()),
            // Some graphics cards or drivers refuse it: the processor does it, more slowly. Only
            // before anything is written down.
            Err(Failure { taken: Some(pieces), .. }) if gpu && !stop.load(Ordering::Relaxed) => {
                gpu = false;
                again = pieces.into_iter();
            }
            Err(f) => return Err(f.message),
        }
    }
}

struct Failure {
    message: String,
    /// The pieces it was given, when it failed on the first ones, to try again.
    taken: Option<Vec<Vec<f32>>>,
}

fn run(model: &Path, language: Option<&str>, rate: u32, next: &mut (dyn FnMut() -> Option<Vec<f32>> + Send), heard: &mut dyn FnMut(Heard), stop: &AtomicBool, gpu: bool) -> Result<(), Failure> {
    let fail = |message: String| Failure { message, taken: None };
    let t = tools().ok_or_else(|| fail(tr(crate::NO_FFMPEG).to_owned()))?;
    let (folder, file) = (model.parent().unwrap_or(Path::new(".")), model.file_name().unwrap_or_default().to_string_lossy());
    // Its own rate is 16 kHz; frames that divide its piece, so that it cuts right at the end of ours.
    let filter = format!(
        "aresample=16000,aformat=sample_fmts=fltp:channel_layouts=mono,asetnsamples=1600,whisper=model={file}:destination=-:format=json:queue={}:language={}:use_gpu={gpu}",
        PIECE as u32,
        language.unwrap_or("auto"),
    );
    let mut c = command(&t.ffmpeg);
    // The path of the model would have to be escaped twice: the program starts in its folder.
    c.current_dir(folder);
    c.args(["-hide_banner", "-loglevel", "error", "-nostats", "-f", "f32le", "-ar", &rate.to_string(), "-ac", "1", "-i", "pipe:0", "-af", &filter, "-f", "null", "-"]);
    let child = c.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().map_err(|e| fail(e.to_string()))?;
    let mut child = Running(child);
    let (Some(mut sound), Some(text), Some(errors)) = (child.0.stdin.take(), child.0.stdout.take(), child.0.stderr.take()) else {
        return Err(fail(tr(crate::NO_FFMPEG).to_owned()));
    };
    let length = (f64::from(rate) * PIECE) as usize;
    let mut any = false;
    let (taken, problem) = std::thread::scope(|s| {
        // All of them are read, or the program would wait; the first one says what went wrong.
        let errors = s.spawn(move || BufReader::new(errors).lines().map_while(Result::ok).filter(|l| !l.trim().is_empty()).fold(None, |first, l| first.or(Some(l))));
        let writer = s.spawn(move || {
            let mut taken = Some(Vec::new());
            let mut bytes = Vec::with_capacity(4 * length);
            while let Some(piece) = next() {
                bytes.clear();
                bytes.extend(piece.iter().take(length).flat_map(|x| x.clamp(-1.0, 1.0).to_le_bytes()));
                bytes.resize(4 * length, 0);
                // It is a piece or two ahead of the recognizer: past a few, the first ones went well.
                taken = taken.filter(|t: &Vec<_>| t.len() < 4);
                if let Some(t) = &mut taken {
                    t.push(piece);
                }
                if stop.load(Ordering::Relaxed) || sound.write_all(&bytes).is_err() {
                    break;
                }
            }
            taken
        });
        let (tx, rx) = channel();
        s.spawn(move || BufReader::new(text).lines().map_while(Result::ok).filter_map(|l| parse(&l)).try_for_each(|h| tx.send(h)));
        loop {
            match rx.recv_timeout(Duration::from_millis(50)) {
                Ok(h) => {
                    any = true;
                    heard(h);
                }
                Err(RecvTimeoutError::Timeout) if stop.load(Ordering::Relaxed) => {
                    let _ = child.0.kill();
                    break;
                }
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => break,
            }
        }
        (writer.join().unwrap_or(None), errors.join().unwrap_or(None))
    });
    let done = child.0.wait().map_err(|e| fail(e.to_string()))?;
    if done.success() || stop.load(Ordering::Relaxed) {
        return Ok(());
    }
    let message = problem.unwrap_or_else(|| tr!("the speech recognizer stopped").to_owned());
    Err(Failure { message, taken: taken.filter(|_| !any) })
}

/// A line of the filter: `{"start":0,"end":2980,"text":"…","language":"fr"}`, in milliseconds.
fn parse(line: &str) -> Option<Heard> {
    let v: serde_json::Value = serde_json::from_str(line.trim()).ok()?;
    let seconds = |k: &str| Some(v.get(k)?.as_f64()? / 1000.0);
    let (start, end) = (seconds("start")?, seconds("end")?);
    // Its clock counts whole milliseconds: a sentence may seem to start just before its piece.
    let piece = ((start + 0.02) / PIECE).floor().max(0.0);
    let from = piece * PIECE;
    let text = v.get("text")?.as_str()?.trim().to_owned();
    let language = v.get("language").and_then(|l| l.as_str()).unwrap_or_default().to_owned();
    Some(Heard { piece: piece as usize, phrase: Phrase { start: (start - from).max(0.0), end: (end - from).clamp(0.0, PIECE), text }, language })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_line_gives_its_sentence_and_its_piece() {
        let h = parse(r#"{"start":28400,"end":31000,"text":" Il a dit \"non\".","language":"fr"}"#).unwrap();
        assert_eq!((h.piece, h.language.as_str(), h.phrase.text.as_str()), (1, "fr", "Il a dit \"non\"."));
        assert!((h.phrase.start - 0.4).abs() < 1e-9 && (h.phrase.end - 3.0).abs() < 1e-9);
        assert_eq!(parse(r#"{"start":27995,"end":29000,"text":"a"}"#).map(|h| (h.piece, h.phrase.start)), Some((1, 0.0)));
        assert!(parse("").is_none() && parse("{}").is_none() && parse("not a line").is_none());
    }

    #[test]
    fn a_model_that_cannot_be_read_says_so() {
        if !can_hear() {
            return;
        }
        let dir = std::env::temp_dir().join(format!("rveg-bad-model-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("bad.bin"), [7u8; 4096]).unwrap();
        let mut left = 3;
        let next = || {
            left -= 1;
            (left >= 0).then(|| vec![0.0f32; 1000])
        };
        let mut heard = 0;
        let result = hear(&dir.join("bad.bin"), None, 8000, next, |_| heard += 1, &AtomicBool::new(false));
        std::fs::remove_dir_all(&dir).unwrap();
        assert!(result.is_err_and(|e| !e.is_empty()) && heard == 0);
    }

    #[test]
    fn models_are_whole_or_not_there() {
        let dir = std::env::temp_dir().join(format!("rveg-models-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        assert!(MODELS[0].in_folder(&dir).is_none());
        std::fs::write(dir.join(MODELS[0].file), b"half").unwrap();
        assert!(MODELS[0].in_folder(&dir).is_none(), "a download cut short does not count");
        std::fs::remove_dir_all(&dir).unwrap();
        assert!(MODELS.iter().all(|m| m.sha256.len() == 64 && m.url().starts_with("https://")));
    }
}
