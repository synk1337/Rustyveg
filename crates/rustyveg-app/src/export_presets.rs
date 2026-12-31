//! What an export is for: a file to keep, a site, a chat… Each place comes with its settings, which
//! can all be changed; they are remembered. The user's own presets, saved by name, start from one of
//! them. Kept in `exports.json` ([`crate::user_file`]).

use rveg_core::i18n::{n_, tr};
use rveg_core::{FrameRate, tr};
use rveg_engine::chapters::Chapters;
use rveg_engine::export::{Grade, VideoCodec};
use rveg_engine::order::{Captions, Framing, Lines, Order, Parts, Shape, SoundCodec, What};
use serde_json::{Value, json};

use crate::export_names::Naming;
use crate::{icons, user_file};

const FILE: &str = "exports.json";

/// Quality settings, from the most faithful to the lightest.
pub const QUALITY: std::ops::RangeInclusive<u8> = 12..=30;

/// A megabyte, as the sites count them.
pub const MB: u64 = 1_000_000;

#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub enum Place {
    #[default]
    File,
    YouTube,
    /// TikTok, Shorts, Reels: upright.
    Upright,
    Discord,
    /// Without its background.
    Overlay,
    Gif,
    Sound,
}

impl Place {
    pub const ALL: [Place; 7] = [Place::File, Place::YouTube, Place::Upright, Place::Discord, Place::Overlay, Place::Gif, Place::Sound];

    fn key(self) -> &'static str {
        match self {
            Place::File => "file",
            Place::YouTube => "youtube",
            Place::Upright => "upright",
            Place::Discord => "discord",
            Place::Overlay => "overlay",
            Place::Gif => "gif",
            Place::Sound => "sound",
        }
    }

    fn of_key(key: &str) -> Option<Place> {
        Place::ALL.into_iter().find(|p| p.key() == key)
    }

    pub fn icon(self) -> &'static str {
        match self {
            Place::File => icons::FILM,
            Place::YouTube => icons::SCREEN,
            Place::Upright => icons::PHONE,
            Place::Discord => icons::CHAT,
            Place::Overlay => icons::LAYERS,
            Place::Gif => icons::IMAGE,
            Place::Sound => icons::MUSIC,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Place::File => tr(n_("Video file")),
            Place::YouTube => "YouTube",
            Place::Upright => "TikTok, Shorts, Reels",
            Place::Discord => "Discord",
            Place::Overlay => tr(n_("Transparent overlay")),
            Place::Gif => tr(n_("Animated GIF")),
            Place::Sound => tr(n_("Sound only")),
        }
    }

    /// What its settings are chosen for.
    pub fn about(self) -> &'static str {
        tr(match self {
            Place::File => n_("The movie as it is, in the format of your choice."),
            Place::YouTube => n_("At least 1440p: YouTube keeps much more detail from it, even in a movie edited in 1080p."),
            Place::Upright => n_("Upright, for the three of them. Shorts stop at 3 minutes."),
            Place::Discord => n_("The best picture that fits in the size allowed: 20 MB without a subscription."),
            Place::Overlay => n_("A title or an animation without its background, to lay over a stream, a web page or another video."),
            Place::Gif => n_("Plays by itself, in a loop, without sound. For a few seconds."),
            Place::Sound => n_("The mix of the project, without its picture."),
        })
    }

    /// What the name of its files says of it, so that one export does not replace another.
    pub fn suffix(self) -> &'static str {
        match self {
            Place::File | Place::Overlay | Place::Gif | Place::Sound => "",
            Place::YouTube => "YouTube",
            Place::Upright => "TikTok",
            Place::Discord => "Discord",
        }
    }

    /// Its settings, before anything is changed.
    pub fn order(self) -> Order {
        let video = Order { fast: true, ..Order::default() };
        match self {
            Place::File => video,
            // Encoded again there: a little less than for a file to keep, and half as long to send.
            Place::YouTube => Order { quality: 20, lines: Lines::AtLeast(1440), audio_kbps: 384, chapters: Chapters::Named, ..video },
            Place::Upright => Order { shape: Shape::Tall, framing: Framing::Blur, lines: Lines::Exactly(1080), hdr: false, around: false, ..video },
            // The card first makes a movie of high quality; the processor makes it fit.
            Place::Discord => Order { lines: Lines::AtMost(1080), limit: Some(20 * MB), fast: false, hdr: false, ..video },
            // What streams and web pages read; a few seconds of it, that the processor makes in no time.
            Place::Overlay => Order { what: What::Video(VideoCodec::WebM), clear: true, hdr: false, ..video },
            Place::Gif => Order { what: What::Gif, lines: Lines::AtMost(360), rate: Some(FrameRate::FPS_25), hdr: false, ..video },
            Place::Sound => Order { what: What::Sound(SoundCodec::Mp3), ..video },
        }
    }

    /// Whether `order` is something this place takes.
    fn takes(self, order: &Order) -> bool {
        match self {
            Place::Gif => order.what == What::Gif,
            Place::Sound => matches!(order.what, What::Sound(_)),
            _ => matches!(order.what, What::Video(_)),
        }
    }
}

/// Sizes a movie is often held to: what they are for, and how many megabytes.
pub const LIMITS: [(&str, u64); 5] = [(n_("the former limit"), 10), (n_("free account"), 20), (n_("Nitro Basic, or a boosted server"), 50), (n_("very boosted server"), 100), (n_("Nitro"), 500)];

// ---------------------------------------------------------------------------------------------
// In a file

const CODECS: [(&str, What); 12] = [
    ("h264", What::Video(VideoCodec::H264)),
    ("hevc", What::Video(VideoCodec::Hevc)),
    ("av1", What::Video(VideoCodec::Av1)),
    ("prores", What::Video(VideoCodec::ProRes)),
    ("dnxhr", What::Video(VideoCodec::DnxHr)),
    ("webm", What::Video(VideoCodec::WebM)),
    ("pictures", What::Video(VideoCodec::Pictures)),
    ("gif", What::Gif),
    ("mp3", What::Sound(SoundCodec::Mp3)),
    ("aac", What::Sound(SoundCodec::Aac)),
    ("wav", What::Sound(SoundCodec::Wav)),
    ("flac", What::Sound(SoundCodec::Flac)),
];
const SHAPES: [(&str, Shape); 5] = [("project", Shape::Project), ("16:9", Shape::Wide), ("9:16", Shape::Tall), ("4:5", Shape::Portrait), ("1:1", Shape::Square)];
const GRADES: [(&str, Grade); 5] = [("proxy", Grade::Proxy), ("light", Grade::Light), ("normal", Grade::Normal), ("high", Grade::High), ("full", Grade::Full)];
const PARTS: [(&str, Parts); 3] = [("mix", Parts::None), ("buses", Parts::Buses), ("tracks", Parts::Tracks)];
const CAPTIONS: [(&str, Captions); 3] = [("picture", Captions::Picture), ("file", Captions::File), ("beside", Captions::Beside)];
const FRAMINGS: [(&str, Framing); 3] = [("fill", Framing::Fill), ("blur", Framing::Blur), ("black", Framing::Black)];

fn key_of<T: PartialEq>(all: &[(&'static str, T)], value: T) -> &'static str {
    all.iter().find(|(_, v)| *v == value).map_or("", |(k, _)| k)
}

fn of_key<T: Copy>(all: &[(&str, T)], key: &Value) -> Option<T> {
    let key = key.as_str()?;
    all.iter().find(|(k, _)| *k == key).map(|(_, v)| *v)
}

/// "project", "720", "1440+" (at least), "1080-" (at most).
fn lines_text(lines: Lines) -> String {
    match lines {
        Lines::Project => "project".into(),
        Lines::Exactly(n) => n.to_string(),
        Lines::AtLeast(n) => format!("{n}+"),
        Lines::AtMost(n) => format!("{n}-"),
    }
}

fn lines_of(text: &str) -> Option<Lines> {
    if text == "project" {
        return Some(Lines::Project);
    }
    let (digits, make): (&str, fn(u32) -> Lines) = match text.strip_suffix('+') {
        Some(n) => (n, Lines::AtLeast),
        None => text.strip_suffix('-').map_or((text, Lines::Exactly as fn(u32) -> Lines), |n| (n, Lines::AtMost)),
    };
    digits.parse().ok().filter(|n| (64..=4320).contains(n)).map(make)
}

fn to_json(o: &Order) -> Value {
    json!({
        "what": key_of(&CODECS, o.what),
        "quality": o.quality,
        "grade": key_of(&GRADES, o.grade),
        "transparent": o.clear,
        "fast": o.fast,
        "audio": o.audio_kbps,
        "surround": o.around,
        "ac3": o.ac3,
        "sounds": key_of(&PARTS, o.parts),
        "shape": key_of(&SHAPES, o.shape),
        "framing": key_of(&FRAMINGS, o.framing),
        "at": o.at,
        "lines": lines_text(o.lines),
        "rate": o.rate.map(|r| [r.num, r.den]),
        "limit": o.limit,
        "hdr": o.hdr,
        "chapters": o.chapters.key(),
        "subtitles": key_of(&CAPTIONS, o.captions),
    })
}

/// What is missing or unreadable is as in `first`.
fn from_json(v: &Value, first: Order) -> Order {
    let whole = |v: &Value| v.as_u64().and_then(|n| u32::try_from(n).ok());
    let rate = |v: &Value| Some(FrameRate::new(whole(&v[0]).filter(|n| *n > 0)?, whole(&v[1]).filter(|n| *n > 0)?));
    Order {
        what: of_key(&CODECS, &v["what"]).unwrap_or(first.what),
        quality: whole(&v["quality"]).map(|q| q as u8).filter(|q| QUALITY.contains(q)).unwrap_or(first.quality),
        grade: of_key(&GRADES, &v["grade"]).unwrap_or(first.grade),
        clear: v["transparent"].as_bool().unwrap_or(first.clear),
        fast: v["fast"].as_bool().unwrap_or(first.fast),
        audio_kbps: whole(&v["audio"]).filter(|k| (32..=512).contains(k)).unwrap_or(first.audio_kbps),
        around: v["surround"].as_bool().unwrap_or(first.around),
        ac3: v["ac3"].as_bool().unwrap_or(first.ac3),
        parts: of_key(&PARTS, &v["sounds"]).unwrap_or(first.parts),
        shape: of_key(&SHAPES, &v["shape"]).unwrap_or(first.shape),
        framing: of_key(&FRAMINGS, &v["framing"]).unwrap_or(first.framing),
        at: v["at"].as_f64().map_or(first.at, |a| a.clamp(0.0, 1.0) as f32),
        lines: v["lines"].as_str().and_then(lines_of).unwrap_or(first.lines),
        rate: if v["rate"].is_null() && v.get("rate").is_some() { None } else { rate(&v["rate"]).or(first.rate) },
        limit: if v["limit"].is_null() && v.get("limit").is_some() { None } else { v["limit"].as_u64().filter(|l| *l >= MB / 10).or(first.limit) },
        hdr: v["hdr"].as_bool().unwrap_or(first.hdr),
        chapters: v["chapters"].as_str().and_then(Chapters::of_key).unwrap_or(first.chapters),
        captions: of_key(&CAPTIONS, &v["subtitles"]).unwrap_or(first.captions),
    }
}

/// One of the user's presets.
#[derive(Clone, Debug, PartialEq)]
pub struct Own {
    pub name: String,
    pub place: Place,
    pub order: Order,
}

/// The settings of an export, by place, and the user's presets.
#[derive(Clone, Debug, PartialEq)]
pub struct Presets {
    /// As last left, in the order of [`Place::ALL`].
    orders: [Order; Place::ALL.len()],
    pub own: Vec<Own>,
    /// The place, or the preset of the user's, last chosen.
    pub place: Place,
    pub named: Option<String>,
    /// The settings on screen.
    pub order: Order,
    /// What the names of the files say, whatever is exported.
    pub naming: Naming,
}

impl Presets {
    /// `former`: the settings of the exports before there were presets ("h264,1,18").
    pub fn load(former: &str) -> Presets {
        let mut p = Presets { orders: Place::ALL.map(Place::order), own: Vec::new(), place: Place::File, named: None, order: Place::File.order(), naming: Naming::default() };
        p.apply(former);
        p.place = Place::File;
        p.orders[0] = p.order;
        if let Some(text) = user_file::read(FILE) {
            p.read(&text);
        }
        p
    }

    fn read(&mut self, text: &str) {
        let Ok(v) = serde_json::from_str::<Value>(text) else { return };
        for (place, order) in Place::ALL.into_iter().zip(&mut self.orders) {
            let kept = from_json(&v["places"][place.key()], *order);
            if place.takes(&kept) {
                *order = kept;
            }
        }
        let own = |v: &Value| {
            let place = Place::of_key(v["place"].as_str()?)?;
            let order = from_json(&v["order"], place.order());
            Some(Own { name: v["name"].as_str()?.to_owned(), place, order }).filter(|o| place.takes(&o.order))
        };
        self.naming = Naming::from_json(&v["name"]);
        self.own = v["presets"].as_array().map(|l| l.iter().filter_map(own).collect()).unwrap_or_default();
        self.choose(v["last"].as_str().and_then(Place::of_key).unwrap_or_default());
        if let Some(name) = v["last_preset"].as_str() {
            self.choose_own(name);
        }
    }

    fn text(&self) -> String {
        let places: serde_json::Map<String, Value> = Place::ALL.into_iter().zip(&self.orders).map(|(p, o)| (p.key().to_owned(), to_json(o))).collect();
        let own: Vec<Value> = self.own.iter().map(|o| json!({ "name": o.name, "place": o.place.key(), "order": to_json(&o.order) })).collect();
        serde_json::to_string_pretty(&json!({ "places": places, "presets": own, "last": self.place.key(), "last_preset": self.named, "name": self.naming.to_json() })).unwrap_or_default()
    }

    pub fn save(&self) {
        user_file::save(FILE, &self.text());
    }

    /// Settings in one line: a place, then a format, 0 or 1 for the card, a quality or a grade, what goes with the
    /// mix, "clear", "stereo" or "ac3", "chapters:named", where the subtitles are, or a limit in bytes ("h264,1,18", "discord,3000000", "prores,clear,tracks").
    pub fn apply(&mut self, text: &str) {
        let mut parts = text.trim().split(',').peekable();
        if let Some(place) = parts.peek().and_then(|k| Place::of_key(k)) {
            parts.next();
            self.choose(place);
        }
        let o = &mut self.order;
        for (i, part) in parts.enumerate() {
            match (of_key(&CODECS, &json!(part)), part.parse::<u64>()) {
                (Some(what), _) if self.place.takes(&Order { what, ..*o }) => o.what = what,
                _ if part == "clear" => o.clear = true,
                _ if part == "stereo" => o.around = false,
                _ if part == "ac3" => (o.around, o.ac3) = (true, true),
                _ if of_key(&GRADES, &json!(part)).is_some() => o.grade = of_key(&GRADES, &json!(part)).unwrap_or_default(),
                _ if part.strip_prefix("chapters:").and_then(Chapters::of_key).is_some() => o.chapters = part.strip_prefix("chapters:").and_then(Chapters::of_key).unwrap_or_default(),
                _ if of_key(&CAPTIONS, &json!(part)).is_some() => o.captions = of_key(&CAPTIONS, &json!(part)).unwrap_or_default(),
                _ if of_key(&PARTS, &json!(part)).is_some() => o.parts = of_key(&PARTS, &json!(part)).unwrap_or_default(),
                (_, Ok(n)) if n >= MB / 10 => o.limit = Some(n),
                (_, Ok(n)) if n < 2 && i < 2 => o.fast = n == 1,
                (_, Ok(n)) if n <= 51 && QUALITY.contains(&(n as u8)) => o.quality = n as u8,
                _ => {}
            }
        }
    }

    /// What is chosen, in one word.
    pub fn key(&self) -> String {
        self.named.as_ref().map_or_else(|| self.place.key().to_owned(), |n| format!("own {n}"))
    }

    pub fn choose(&mut self, place: Place) {
        (self.place, self.named, self.order) = (place, None, self.orders[Place::ALL.iter().position(|p| *p == place).unwrap_or(0)]);
    }

    pub fn choose_own(&mut self, name: &str) {
        if let Some(own) = self.own.iter().find(|o| o.name == name) {
            (self.place, self.named, self.order) = (own.place, Some(own.name.clone()), own.order);
        }
    }

    /// The settings on screen were changed: those of a place are remembered, those of a preset only
    /// change when it is saved again.
    pub fn changed(&mut self) {
        if self.named.is_none() {
            self.orders[Place::ALL.iter().position(|p| *p == self.place).unwrap_or(0)] = self.order;
        }
    }

    /// The settings of what is chosen, before these changes.
    pub fn first(&self) -> Order {
        self.named.as_ref().and_then(|n| self.own.iter().find(|o| o.name == *n)).map_or_else(|| self.place.order(), |o| o.order)
    }

    /// Keeps the settings on screen as `name`, instead of the preset of that name if there is one.
    pub fn keep(&mut self, name: &str) {
        let own = Own { name: name.trim().to_owned(), place: self.place, order: self.order };
        self.named = Some(own.name.clone());
        match self.own.iter_mut().find(|o| o.name == own.name) {
            Some(o) => *o = own,
            None => self.own.push(own),
        }
        self.save();
    }

    pub fn remove(&mut self, name: &str) {
        self.own.retain(|o| o.name != name);
        if self.named.as_deref() == Some(name) {
            self.choose(self.place);
        }
        self.save();
    }

    /// The name offered to save the settings on screen.
    pub fn suggestion(&self) -> String {
        let taken = |name: &str| self.own.iter().any(|o| o.name == name);
        self.named.clone().unwrap_or_else(|| (1..).map(|n| tr!("My {place} {n}", place = self.place.name(), n = n)).find(|n| !taken(n)).unwrap_or_default())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_settings_of_a_place_and_the_presets_are_kept() {
        let mut p = Presets::load("av1,0,24");
        assert_eq!((p.place, p.order), (Place::File, Order { what: What::Video(VideoCodec::Av1), fast: false, quality: 24, ..Order::default() }), "from before the presets");
        p.choose(Place::Discord);
        p.order.limit = Some(50 * MB);
        p.changed();
        p.choose(Place::Upright);
        p.order = Order { framing: Framing::Fill, at: 0.25, rate: Some(FrameRate::FPS_29_97), lines: Lines::Exactly(720), chapters: Chapters::Color(rveg_engine::markers::MarkerColor::Blue), captions: Captions::Beside, ..p.order };
        p.changed();
        p.keep(" Clips ");
        p.order.at = 0.75;
        p.changed();
        assert_eq!((p.named.as_deref(), p.first().at), (Some("Clips"), 0.25), "a preset changes when it is saved");
        p.choose(Place::Overlay);
        p.order = Order { what: What::Video(VideoCodec::ProRes), grade: Grade::Light, clear: false, parts: Parts::Buses, ..p.order };
        p.changed();
        p.choose(Place::Sound);
        p.choose_own("Clips");
        assert_eq!(p.order.at, 0.25);
        p.naming.keep = true;
        p.naming.set(crate::export_names::Piece::Date, true);

        let mut q = Presets::load("");
        q.read(&p.text());
        assert_eq!(q, p);
        q.choose(Place::Discord);
        assert_eq!(q.order.limit, Some(50 * MB));
        q.choose(Place::Overlay);
        assert_eq!((q.order.grade, q.order.clear, q.order.parts), (Grade::Light, false, Parts::Buses));
        q.choose_own("Clips");
        q.remove("Clips");
        assert!(q.own.is_empty() && q.named.is_none() && q.place == Place::Upright);
        assert_eq!((q.order.at, q.order.framing), (0.25, Framing::Fill), "the place has its own settings");
    }

    #[test]
    fn a_damaged_file_gives_the_settings_as_at_first() {
        let first = Presets::load("");
        for text in ["", "{", "[]", r#"{"places":{"gif":{"what":"h264"},"sound":{"what":7,"audio":-1}},"presets":[{},{"name":"x","place":"mars"}],"last":"mars","last_preset":"gone"}"#] {
            let mut p = Presets::load("");
            p.read(text);
            assert_eq!(p, first, "{text}");
        }
        for lines in [Lines::Project, Lines::Exactly(720), Lines::AtLeast(1440), Lines::AtMost(1080)] {
            assert_eq!(lines_of(&lines_text(lines)), Some(lines));
        }
        assert_eq!((lines_of("0"), lines_of("-"), lines_of("99999")), (None, None, None));
        for place in Place::ALL {
            assert!(place.takes(&place.order()));
        }
    }

    #[test]
    fn settings_fit_in_one_line() {
        let mut p = Presets::load("");
        p.apply("discord,3000000");
        assert_eq!((p.place, p.order.limit), (Place::Discord, Some(3_000_000)));
        p.apply("sound,wav");
        assert_eq!(p.order.what, What::Sound(SoundCodec::Wav));
        p.apply("file,hevc,0,20");
        assert_eq!((p.order.what, p.order.fast, p.order.quality), (What::Video(VideoCodec::Hevc), false, 20));
        p.apply("file,dnxhr,light,tracks,clear");
        assert_eq!((p.order.what, p.order.grade, p.order.parts, p.order.clear), (What::Video(VideoCodec::DnxHr), Grade::Light, Parts::Tracks, true));
        p.apply("gif,h264");
        assert_eq!(p.order.what, What::Gif, "not in a GIF");
    }
}
