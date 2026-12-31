//! What a file says besides its picture and its sounds: its chapters, and the subtitles that whoever watches it
//! shows or hides.

use std::path::PathBuf;
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

use rveg_core::Time;

use crate::convert::SoundCodec;
use crate::encode::VideoCodec;

/// A part of a movie, to go to by its name.
#[derive(Clone, Debug, PartialEq)]
pub struct Chapter {
    pub from: Time,
    pub to: Time,
    pub title: String,
}

/// Subtitles that are not in the picture.
#[derive(Clone, Debug, PartialEq)]
pub struct Subtitles {
    /// What the menu of a player calls them.
    pub name: String,
    /// The code of their language ("fr"); empty: nobody said it.
    pub language: String,
    /// Their text, in SubRip.
    pub text: String,
}

/// What FFmpeg reads of them, in files that go with it.
#[derive(Debug, Default)]
pub struct Words {
    chapters: Option<PathBuf>,
    subtitles: Vec<(PathBuf, Subtitles)>,
}

impl Words {
    /// For a file whose sound has this many samples a second: some players count the chapters in it.
    pub fn write(chapters: &[Chapter], subtitles: &[Subtitles], sample_rate: u32) -> Result<Arc<Words>, String> {
        static NUMBER: AtomicU32 = AtomicU32::new(0);
        let file = |text: &str, extension: &str| {
            let path = std::env::temp_dir().join(format!("rustyveg-export-{}-{}.{extension}", std::process::id(), NUMBER.fetch_add(1, Ordering::Relaxed)));
            std::fs::write(&path, text).map(|()| path.clone()).map_err(|e| format!("{}: {e}", path.display()))
        };
        // Each is deleted with it, even if the next one cannot be written.
        let mut words = Words::default();
        if !chapters.is_empty() {
            words.chapters = Some(file(&metadata(chapters, sample_rate.max(1)), "txt")?);
        }
        for s in subtitles {
            words.subtitles.push((file(&s.text, "srt")?, s.clone()));
        }
        Ok(Arc::new(words))
    }

    /// Gives them to FFmpeg, as its next inputs.
    pub(crate) fn inputs(&self, cmd: &mut Command) {
        for (path, _) in &self.subtitles {
            cmd.args(["-f", "srt", "-i"]).arg(path);
        }
        if let Some(path) = &self.chapters {
            cmd.args(["-f", "ffmetadata", "-i"]).arg(path);
        }
    }

    /// Puts them in a movie; `first`: the number of the first of their inputs.
    pub(crate) fn outputs(&self, cmd: &mut Command, first: usize, codec: VideoCodec) {
        for (i, (_, s)) in self.subtitles.iter().enumerate() {
            cmd.args(["-map", &format!("{}:s:0", first + i)]);
            // Some programs read one of them, some the other.
            cmd.args([format!("-metadata:s:s:{i}"), format!("title={}", s.name), format!("-metadata:s:s:{i}"), format!("handler_name={}", s.name)]);
            if let Some(code) = long_code(&s.language) {
                cmd.args([format!("-metadata:s:s:{i}"), format!("language={code}")]);
            }
            cmd.args([format!("-disposition:s:{i}"), if i == 0 { "default" } else { "0" }.to_owned()]);
        }
        if !self.subtitles.is_empty() {
            cmd.args(["-c:s", if codec == VideoCodec::WebM { "webvtt" } else { "mov_text" }]);
        }
        self.mark(cmd, first + self.subtitles.len());
    }

    /// Puts its chapters alone in a file; `input`: the number of theirs.
    pub(crate) fn mark(&self, cmd: &mut Command, input: usize) {
        if self.chapters.is_some() {
            cmd.args(["-map_chapters", &input.to_string()]);
        }
    }

    /// The number of their inputs before that of the chapters.
    pub(crate) fn before_chapters(&self) -> usize {
        self.subtitles.len()
    }
}

impl Drop for Words {
    fn drop(&mut self) {
        for path in self.chapters.iter().chain(self.subtitles.iter().map(|s| &s.0)) {
            let _ = std::fs::remove_file(path);
        }
    }
}

impl VideoCodec {
    /// Whether its files hold chapters, and subtitles that can be hidden.
    pub fn has_words(self) -> bool {
        self != VideoCodec::Pictures
    }
}

impl SoundCodec {
    /// Whether its files hold chapters.
    pub fn has_chapters(self) -> bool {
        matches!(self, SoundCodec::Mp3 | SoundCodec::Aac)
    }
}

/// `chapters` as FFmpeg reads them.
fn metadata(chapters: &[Chapter], rate: u32) -> String {
    let mut out = String::from(";FFMETADATA1\n");
    for c in chapters {
        let mut title = String::new();
        for l in c.title.chars() {
            if matches!(l, '=' | ';' | '#' | '\\') {
                title.push('\\');
            }
            title.push(if l.is_control() { ' ' } else { l });
        }
        out += &format!("[CHAPTER]\nTIMEBASE=1/{rate}\nSTART={}\nEND={}\ntitle={title}\n", c.from.to_samples(rate), c.to.to_samples(rate));
    }
    out
}

/// The three letters that movies say a language with.
pub fn long_code(short: &str) -> Option<&'static str> {
    const CODES: [(&str, &str); 30] = [
        ("en", "eng"), ("fr", "fra"), ("es", "spa"), ("pt", "por"), ("de", "deu"), ("it", "ita"), ("nl", "nld"), ("pl", "pol"), ("cs", "ces"), ("sk", "slk"),
        ("hu", "hun"), ("ro", "ron"), ("sv", "swe"), ("da", "dan"), ("no", "nor"), ("fi", "fin"), ("el", "ell"), ("tr", "tur"), ("ru", "rus"), ("uk", "ukr"),
        ("ar", "ara"), ("he", "heb"), ("hi", "hin"), ("id", "ind"), ("vi", "vie"), ("th", "tha"), ("ja", "jpn"), ("ko", "kor"), ("zh", "zho"), ("ca", "cat"),
    ];
    CODES.iter().find(|c| c.0 == short).map(|c| c.1)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_language_that_is_offered_has_its_three_letters() {
        for (code, name) in crate::speech::LANGUAGES {
            assert!(long_code(code).is_some_and(|c| c.len() == 3), "{name}");
        }
        assert_eq!(long_code(""), None);
    }

    #[test]
    fn a_title_says_nothing_to_what_reads_it() {
        let s = Time::from_seconds;
        let chapters = [Chapter { from: s(0.0), to: s(1.5), title: "a=b; #1 \\o/\n[CHAPTER]".into() }];
        assert_eq!(metadata(&chapters, 48_000), ";FFMETADATA1\n[CHAPTER]\nTIMEBASE=1/48000\nSTART=0\nEND=72000\ntitle=a\\=b\\; \\#1 \\\\o/ [CHAPTER]\n");
    }

    #[test]
    fn its_files_go_with_it() {
        let s = Time::from_seconds;
        let words = Words::write(&[Chapter { from: s(0.0), to: s(1.0), title: "One".into() }], &[Subtitles { name: "Français".into(), language: "fr".into(), text: "1\r\n".into() }], 48_000).unwrap();
        let paths: Vec<PathBuf> = words.chapters.iter().chain(words.subtitles.iter().map(|s| &s.0)).cloned().collect();
        assert!(paths.len() == 2 && paths.iter().all(|p| p.is_file()));
        drop(words);
        assert!(paths.iter().all(|p| !p.exists()));
    }
}
