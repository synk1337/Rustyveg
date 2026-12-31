//! What the name of an exported file says after that of the project: what the movie is for, the date, its size…
//! ("Night drive - YouTube - 2026-12-31 - 1440p60.mp4").

use rveg_core::i18n::{decimal, n_, tr};
use rveg_engine::ProjectSettings;
use rveg_engine::export::VideoCodec;
use rveg_engine::order::{Order, SoundCodec, What};
use serde_json::{Value, json};

/// A piece of a name.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Piece {
    /// The place it goes to, or the preset of the user's.
    Place,
    Date,
    Hour,
    /// "1080p60".
    Size,
    /// "HEVC".
    Format,
}

impl Piece {
    /// In the order they are written.
    pub const ALL: [Piece; 5] = [Piece::Place, Piece::Date, Piece::Hour, Piece::Size, Piece::Format];

    pub fn name(self) -> &'static str {
        tr(match self {
            Piece::Place => n_("What it is for"),
            Piece::Date => n_("Date"),
            Piece::Hour => n_("Time of day"),
            Piece::Size => n_("Size and frame rate"),
            Piece::Format => n_("Format"),
        })
    }

    fn key(self) -> &'static str {
        match self {
            Piece::Place => "place",
            Piece::Date => "date",
            Piece::Hour => "time",
            Piece::Size => "size",
            Piece::Format => "format",
        }
    }
}

/// What the names say, in every project.
#[derive(Clone, Debug, PartialEq)]
pub struct Naming {
    /// In the order of [`Piece::ALL`].
    pieces: Vec<Piece>,
    /// A file that is there stays: the new one gets a number.
    pub keep: bool,
}

impl Default for Naming {
    fn default() -> Naming {
        Naming { pieces: vec![Piece::Place], keep: false }
    }
}

/// What a name is made of.
pub struct Facts<'a> {
    /// "YouTube"; empty: nothing to say.
    pub place: &'a str,
    pub order: &'a Order,
    pub settings: &'a ProjectSettings,
    /// "2026-12-31 14:05:03".
    pub now: &'a str,
}

impl Naming {
    pub fn has(&self, piece: Piece) -> bool {
        self.pieces.contains(&piece)
    }

    pub fn set(&mut self, piece: Piece, on: bool) {
        self.pieces = Piece::ALL.into_iter().filter(|p| if *p == piece { on } else { self.has(*p) }).collect();
    }

    /// After the name of the project: " - YouTube - 2026-12-31".
    pub fn suffix(&self, facts: &Facts) -> String {
        let mut out = String::new();
        for &piece in &self.pieces {
            let text = said(piece, facts);
            if text.is_empty() {
                continue;
            }
            // The hour goes with its day, as in the files of recording programs.
            out += if piece == Piece::Hour && self.has(Piece::Date) { " " } else { " - " };
            out += &text;
        }
        out
    }

    pub fn to_json(&self) -> Value {
        let mut all: serde_json::Map<String, Value> = Piece::ALL.into_iter().map(|p| (p.key().to_owned(), json!(self.has(p)))).collect();
        all.insert("keep".to_owned(), json!(self.keep));
        Value::Object(all)
    }

    /// What is missing or unreadable is as at first.
    pub fn from_json(v: &Value) -> Naming {
        let mut n = Naming::default();
        for piece in Piece::ALL {
            n.set(piece, v[piece.key()].as_bool().unwrap_or(n.has(piece)));
        }
        n.keep = v["keep"].as_bool().unwrap_or(n.keep);
        n
    }
}

/// What `piece` says of an export; empty: nothing.
pub fn said(piece: Piece, f: &Facts) -> String {
    let picture = !matches!(f.order.what, What::Sound(_));
    match piece {
        Piece::Place => allowed(f.place),
        Piece::Date => f.now.get(..10).unwrap_or_default().to_owned(),
        // No file has ":" in its name.
        Piece::Hour => f.now.get(11..16).unwrap_or_default().replace(':', "-"),
        Piece::Size if picture => {
            let ((w, h), fps) = (f.order.size(f.settings), f.order.frame_rate(f.settings).fps());
            let whole = (fps - fps.round()).abs() < 0.005;
            format!("{}p{}", w.min(h), decimal(fps, if whole { 0 } else { 2 }))
        }
        Piece::Size => String::new(),
        Piece::Format => match f.order.what {
            What::Video(VideoCodec::H264) => "H.264",
            What::Video(VideoCodec::Hevc) => "HEVC",
            What::Video(VideoCodec::Av1) => "AV1",
            What::Video(VideoCodec::WebM) => "VP9",
            What::Video(VideoCodec::ProRes) => "ProRes",
            What::Video(VideoCodec::DnxHr) => "DNxHR",
            What::Video(VideoCodec::Pictures) => "PNG",
            What::Gif => "GIF",
            What::Sound(SoundCodec::Wav) => "WAV",
            What::Sound(SoundCodec::Flac) => "FLAC",
            What::Sound(SoundCodec::Mp3) => "MP3",
            What::Sound(SoundCodec::Aac) => "AAC",
        }
        .to_owned(),
    }
}

/// `text` without what no file can have in its name, and not too long.
pub fn allowed(text: &str) -> String {
    let kept: String = text.chars().map(|c| if c.is_control() || "\\/:*?\"<>|".contains(c) { '-' } else { c }).take(120).collect();
    kept.trim().trim_end_matches(['.', ' ']).to_owned()
}

#[cfg(test)]
mod tests {
    use rveg_core::FrameRate;
    use rveg_engine::order::Lines;

    use super::*;

    #[test]
    fn a_name_says_what_was_asked_in_the_same_order() {
        let s = ProjectSettings { width: 1920, height: 1080, frame_rate: FrameRate::FPS_60, ..Default::default() };
        let order = Order { what: What::Video(VideoCodec::Hevc), lines: Lines::Exactly(720), ..Default::default() };
        let facts = Facts { place: "YouTube", order: &order, settings: &s, now: "2026-12-31 14:05:03" };
        let mut n = Naming::default();
        assert_eq!(n.suffix(&facts), " - YouTube");
        for piece in [Piece::Format, Piece::Hour, Piece::Date, Piece::Size] {
            n.set(piece, true);
        }
        assert_eq!(n.suffix(&facts), " - YouTube - 2026-12-31 14-05 - 720p60 - HEVC");
        n.set(Piece::Date, false);
        n.set(Piece::Place, false);
        assert_eq!(n.suffix(&facts), " - 14-05 - 720p60 - HEVC");
        // A sound has no size; a place that says nothing leaves no gap.
        let sound = Order { what: What::Sound(SoundCodec::Mp3), ..order };
        n.set(Piece::Place, true);
        assert_eq!(n.suffix(&Facts { place: "", order: &sound, ..facts }), " - 14-05 - MP3");
        let film = ProjectSettings { frame_rate: FrameRate::FPS_23_976, ..s.clone() };
        assert_eq!(said(Piece::Size, &Facts { settings: &film, ..facts }), "720p23.98");
        n.keep = true;
        assert_eq!(Naming::from_json(&n.to_json()), n);
        assert_eq!(Naming::from_json(&json!({ "date": 7, "size": true })).suffix(&facts), " - YouTube - 720p60");
    }

    #[test]
    fn a_name_is_one_windows_takes() {
        assert_eq!(allowed(" Round 1: \"best\" / #3 🎬... "), "Round 1- -best- - #3 🎬");
        assert_eq!(allowed(&"é".repeat(500)).chars().count(), 120);
        assert_eq!((allowed("..."), allowed(" ")), (String::new(), String::new()));
    }
}
