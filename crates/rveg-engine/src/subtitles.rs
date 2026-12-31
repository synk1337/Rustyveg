//! Subtitles: SubRip (`.srt`) and WebVTT (`.vtt`) files read into title clips on a track of
//! their own, and title clips written back as SubRip, as Premiere Pro's and DaVinci Resolve's
//! caption tracks do. A subtitle is an ordinary title clip: styled, moved, animated and cut like
//! any other.
//!
//! A movie shows them in its picture, or keeps them apart ([`streams`]): whoever watches it then shows or hides
//! them, and picks their language if there are several.

use std::path::{Path, PathBuf};

use rveg_core::i18n::tr;
use rveg_core::{FrameRate, ParamValue, PluginRef, Time};
pub use rveg_media::words::Subtitles;

use crate::{Id, MediaItem, MediaSource, Project, SubtitleTrack, VideoEvent, VideoTrack};

/// A subtitle: its words and when they show.
#[derive(Clone, Debug, PartialEq)]
pub struct Cue {
    pub start: Time,
    pub end: Time,
    pub text: String,
}

/// The extensions of the files read.
pub const EXTENSIONS: [&str; 2] = ["srt", "vtt"];

/// The effect a title clip is made of.
pub const TITLE: &str = "rveg.title";

/// Whether `path` is a subtitles file (by its extension).
pub fn is_subtitles(path: &Path) -> bool {
    path.extension().and_then(|e| e.to_str()).is_some_and(|e| EXTENSIONS.iter().any(|x| e.eq_ignore_ascii_case(x)))
}

/// The text of a subtitles file: UTF-8 (with or without its byte order mark), UTF-16 with its
/// mark, otherwise Windows-1252, as most older SubRip files are.
pub fn decode(bytes: &[u8]) -> String {
    if let Some(rest) = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]) {
        return String::from_utf8_lossy(rest).into_owned();
    }
    let utf16 = |rest: &[u8], le: bool| {
        let units: Vec<u16> = rest.chunks_exact(2).map(|c| if le { u16::from_le_bytes([c[0], c[1]]) } else { u16::from_be_bytes([c[0], c[1]]) }).collect();
        String::from_utf16_lossy(&units)
    };
    if let Some(rest) = bytes.strip_prefix(&[0xFF, 0xFE]) {
        return utf16(rest, true);
    }
    if let Some(rest) = bytes.strip_prefix(&[0xFE, 0xFF]) {
        return utf16(rest, false);
    }
    if let Ok(s) = std::str::from_utf8(bytes) {
        return s.to_owned();
    }
    // Windows-1252: Latin-1, with typographic signs in 0x80–0x9F.
    const HIGH: [char; 32] = [
        '€', '\u{81}', '‚', 'ƒ', '„', '…', '†', '‡', 'ˆ', '‰', 'Š', '‹', 'Œ', '\u{8D}', 'Ž', '\u{8F}', '\u{90}', '‘', '’', '“', '”', '•', '–', '—', '˜', '™', 'š', '›', 'œ', '\u{9D}', 'ž', 'Ÿ',
    ];
    bytes.iter().map(|&b| if (0x80..0xA0).contains(&b) { HIGH[(b - 0x80) as usize] } else { b as char }).collect()
}

/// A time stamp: `HH:MM:SS,mmm` (SubRip), `HH:MM:SS.mmm` or `MM:SS.mmm` (WebVTT).
fn timestamp(s: &str) -> Option<Time> {
    let s = s.trim();
    let (clock, frac) = s.rsplit_once([',', '.']).unwrap_or((s, "0"));
    let parts: Vec<&str> = clock.split(':').collect();
    if !(2..=3).contains(&parts.len()) || parts.iter().any(|p| p.is_empty() || !p.bytes().all(|b| b.is_ascii_digit())) {
        return None;
    }
    let n: Vec<i64> = parts.iter().map(|p| p.parse().unwrap_or(0)).collect();
    let (h, m, sec) = if n.len() == 3 { (n[0], n[1], n[2]) } else { (0, n[0], n[1]) };
    let digits: String = frac.chars().take_while(char::is_ascii_digit).take(3).collect();
    let ms = format!("{digits:0<3}").parse::<i64>().ok()?;
    Some(Time::from_millis(((h * 60 + m) * 60 + sec) * 1000 + ms))
}

/// A line without its markup: HTML-like tags (`<i>`, `<b>`, `<font …>`, WebVTT's `<c.x>` and
/// `<00:01.000>`) and SubStation overrides (`{\an8}`).
fn plain(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let mut skip: Option<char> = None;
    for c in line.chars() {
        match (skip, c) {
            (None, '<') => skip = Some('>'),
            (None, '{') => skip = Some('}'),
            (Some(end), c) if c == end => skip = None,
            (Some(_), _) => {}
            (None, c) => out.push(c),
        }
    }
    out.replace("&amp;", "&").replace("&lt;", "<").replace("&gt;", ">").replace("&nbsp;", "\u{a0}").trim().to_owned()
}

/// The cues of a SubRip or WebVTT text, in time order: their lines joined by line breaks,
/// without markup; a cue with no words is left out.
pub fn parse(text: &str) -> Vec<Cue> {
    let mut cues = Vec::new();
    let lines: Vec<&str> = text.lines().map(|l| l.trim_end_matches('\r')).collect();
    let mut i = 0;
    while i < lines.len() {
        let Some((a, b)) = lines[i].split_once("-->") else {
            i += 1;
            continue;
        };
        // WebVTT puts its settings after the end time ("00:04.000 align:start").
        let (start, end) = (timestamp(a), b.split_whitespace().next().and_then(timestamp));
        i += 1;
        let mut words = Vec::new();
        while i < lines.len() && !lines[i].trim().is_empty() {
            if lines[i].contains("-->") {
                break;
            }
            let line = plain(lines[i]);
            if !line.is_empty() {
                words.push(line);
            }
            i += 1;
        }
        if let (Some(start), Some(end), false) = (start, end, words.is_empty())
            && end > start
        {
            cues.push(Cue { start, end, text: words.join("\n") });
        }
    }
    cues.sort_by_key(|c| c.start);
    cues
}

/// `t` as SubRip writes it.
fn srt_time(t: Time) -> String {
    let ms = (t.seconds() * 1000.0).round().max(0.0) as i64;
    format!("{:02}:{:02}:{:02},{:03}", ms / 3_600_000, ms / 60_000 % 60, ms / 1000 % 60, ms % 1000)
}

/// The SubRip text of `cues` (Windows line ends, as most tools write them).
pub fn to_srt(cues: &[Cue]) -> String {
    let mut out = String::new();
    for (n, c) in cues.iter().enumerate() {
        let text = c.text.lines().map(str::trim_end).filter(|l| !l.is_empty()).collect::<Vec<_>>().join("\r\n");
        out += &format!("{}\r\n{} --> {}\r\n{}\r\n\r\n", n + 1, srt_time(c.start), srt_time(c.end), text);
    }
    out
}

/// The words of an event's first title, if it has one.
pub fn title_text(e: &VideoEvent) -> Option<&str> {
    e.fx.iter().find(|f| f.plugin == TITLE).and_then(words_of)
}

/// The words of a title effect.
pub fn words_of(fx: &PluginRef) -> Option<&str> {
    match fx.params.get("text").filter(|_| fx.plugin == TITLE) {
        Some(ParamValue::Text(t)) => Some(t),
        _ => None,
    }
}

/// The title clips of video tracks `tracks` as cues, in time order.
pub fn cues_of(p: &Project, tracks: &[usize]) -> Vec<Cue> {
    let mut cues: Vec<Cue> = tracks
        .iter()
        .filter_map(|&i| p.video_tracks.get(i))
        .flat_map(|t| t.on())
        .filter_map(|e| Some(Cue { start: e.start, end: e.end(), text: title_text(e)?.trim().to_owned() }))
        .filter(|c| !c.text.is_empty())
        .collect();
    cues.sort_by_key(|c| c.start);
    cues
}

/// Whether `m` is a transparent picture the size of the project's frame, on which titles are
/// written.
fn clear(m: &MediaItem, width: u32, height: u32) -> bool {
    match &m.source {
        MediaSource::VideoGenerator { generator, width: w, height: h } => {
            generator.plugin == "rveg.gen.solid" && (*w, *h) == (width, height) && matches!(generator.params.get("color"), Some(ParamValue::Color(c)) if c[3] == 0.0)
        }
        _ => false,
    }
}

/// The transparent picture titles are written on (one for the whole project, made the first
/// time, named `name`).
pub fn title_picture(p: &mut Project, name: &str) -> Id {
    let (width, height) = (p.settings.width, p.settings.height);
    if let Some(m) = p.media.iter().find(|m| clear(m, width, height)) {
        return m.id;
    }
    let mut generator = PluginRef::new("rveg.gen.solid", Default::default());
    generator.params.insert("color".to_owned(), ParamValue::Color([0.0; 4]));
    p.add_media(name, MediaSource::VideoGenerator { generator, width, height })
}

/// Whether `e` is a title clip: a title on the transparent picture.
pub fn is_title_clip(p: &Project, e: &VideoEvent) -> bool {
    let (w, h) = (p.settings.width, p.settings.height);
    e.fx.iter().any(|f| f.plugin == TITLE) && p.media_item(e.media).is_some_and(|m| clear(m, w, h))
}

/// Whether `e` is a title on a transparent picture, of any size: a project may have changed its own.
fn is_written(p: &Project, e: &VideoEvent) -> bool {
    let transparent = |m: &MediaItem| match &m.source {
        MediaSource::VideoGenerator { width, height, .. } => clear(m, *width, *height),
        _ => false,
    };
    title_text(e).is_some() && p.media_item(e.media).is_some_and(transparent)
}

/// Whether the titles of `t` are subtitles: it was said, or else it is named so and has nothing else.
pub fn holds_them(p: &Project, t: &VideoTrack) -> bool {
    match &t.subtitles {
        Some(s) => s.on,
        None => ["Subtitles", tr("Subtitles")].iter().any(|n| t.name.starts_with(n)) && !t.events.is_empty() && t.events.iter().all(|e| is_written(p, e)),
    }
}

/// Their language, as it calls itself.
pub fn language_name(code: &str) -> Option<&'static str> {
    rveg_media::speech::LANGUAGES.iter().find(|l| l.0 == code).map(|l| l.1)
}

/// The language that the name of a file says ("Trip.fr.srt", "Trip_eng.srt"); empty: none.
pub fn language_of(file: &str) -> String {
    let stem = Path::new(file).file_stem().unwrap_or_default().to_string_lossy().to_lowercase();
    let said = |piece: &str| rveg_media::speech::LANGUAGES.iter().find(|(code, _)| *code == piece || rveg_media::words::long_code(code) == Some(piece)).map(|l| l.0);
    // "pt-br", "zh-cn": the first half says it.
    let piece = stem.rsplit_once(['.', '_']).map(|(_, p)| p.split('-').next().unwrap_or(p));
    piece.and_then(said).unwrap_or_default().to_owned()
}

/// Whether a track may be said to hold subtitles: some of it is written.
pub fn may_hold_them(p: &Project, t: &VideoTrack) -> bool {
    t.subtitles.is_some() || t.events.iter().any(|e| is_written(p, e))
}

/// The subtitles of the tracks that are shown, from `from` to `to` and counted from there: those of each track apart.
pub fn streams(p: &Project, (from, to): (Time, Time)) -> Vec<Subtitles> {
    let solo = p.video_tracks.iter().any(|t| t.solo);
    let mut out: Vec<Subtitles> = Vec::new();
    for t in p.video_tracks.iter().filter(|t| t.plays(solo) && holds_them(p, t)) {
        let mut cues: Vec<Cue> = t.on().filter(|e| is_written(p, e)).filter_map(|e| Some(Cue { start: e.start.max(from) - from, end: e.end().min(to) - from, text: title_text(e)?.trim().to_owned() })).collect();
        cues.sort_by_key(|c| c.start);
        // One at a time: a player would show both, one over the other.
        for i in 1..cues.len() {
            let next = cues[i].start;
            cues[i - 1].end = cues[i - 1].end.min(next);
        }
        cues.retain(|c| c.end > c.start && !c.text.is_empty());
        if cues.is_empty() {
            continue;
        }
        // One that is not known would go in the name of a file.
        let language = t.subtitles.as_ref().map(|s| s.language.clone()).filter(|l| language_name(l).is_some()).unwrap_or_default();
        let own = language_name(&language).map(str::to_owned).filter(|n| out.iter().all(|o| o.name != *n));
        let name = own.unwrap_or_else(|| if t.name.trim().is_empty() { tr("Subtitles").to_owned() } else { t.name.trim().to_owned() });
        out.push(Subtitles { name, language, text: to_srt(&cues) });
    }
    out
}

/// Takes them out of the picture.
pub(crate) fn hide(p: &mut Project) {
    let tracks: Vec<usize> = (0..p.video_tracks.len()).filter(|&i| holds_them(p, &p.video_tracks[i])).collect();
    for i in tracks {
        let gone: Vec<Id> = p.video_tracks[i].events.iter().filter(|e| is_written(p, e)).map(|e| e.id).collect();
        p.video_tracks[i].events.retain(|e| !gone.contains(&e.id));
    }
}

/// The files `streams` go to beside the movie `out`: under its name, which players look for.
pub fn files_beside(out: &Path, streams: &[Subtitles]) -> Vec<PathBuf> {
    let stem = out.file_stem().unwrap_or_default().to_string_lossy().into_owned();
    let mut files: Vec<PathBuf> = Vec::new();
    for s in streams {
        let own = if s.language.is_empty() || streams.iter().filter(|o| o.language == s.language).count() > 1 { crate::template::clean(&s.name) } else { s.language.clone() };
        let name = |n: usize| match (streams.len(), n) {
            (1, _) => format!("{stem}.srt"),
            (_, 1) => format!("{stem}.{own}.srt"),
            _ => format!("{stem}.{own} {n}.srt"),
        };
        let free = (1..).map(|n| out.with_file_name(name(n))).find(|f| !files.contains(f));
        files.extend(free);
    }
    files
}

/// `cues` placed on a new track named `track_name` at the top of the project, on frames of
/// `rate`: a title clip each, whose effects `chain` makes from its number and its words, cut where the next one
/// starts (two subtitles never overlap into a crossfade). The new track, which says that it holds subtitles, has the
/// index that is returned (0).
pub fn place(p: &mut Project, cues: &[Cue], rate: FrameRate, picture: &str, track_name: &str, chain: impl Fn(usize, &str) -> Vec<PluginRef>) -> usize {
    let media = title_picture(p, picture);
    let snap = |t: Time| rate.time_of_frame(rate.frame_at(t + rate.frame_duration().scale(0.5)));
    let id = p.new_id();
    let mut track = VideoTrack { subtitles: Some(SubtitleTrack { on: true, language: String::new() }), ..VideoTrack::new(id, track_name) };
    for (k, c) in cues.iter().enumerate() {
        let start = snap(c.start);
        let mut end = snap(c.end);
        if let Some(next) = cues.get(k + 1) {
            end = end.min(snap(next.start));
        }
        if end <= start {
            continue;
        }
        let id = p.new_id();
        let mut e = VideoEvent::new(id, media, start, end - start);
        e.fx = chain(k, &c.text);
        track.add(e);
    }
    p.video_tracks.insert(0, track);
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    const SRT: &str = "1\r\n00:00:01,000 --> 00:00:03,500\r\n<i>Hello</i> there,\r\nGeneral.\r\n\r\n2\r\n00:00:04,250 --> 00:00:06,000\r\n{\\an8}Up top &amp; <b>bold</b>\r\n\r\n3\r\n00:00:07,000 --> 00:00:07,000\r\nNo time\r\n";

    #[test]
    fn subrip_and_webvtt_cues_are_read_without_their_markup() {
        let cues = parse(SRT);
        assert_eq!(cues.len(), 2, "a cue that lasts nothing is left out");
        assert_eq!(cues[0], Cue { start: Time::from_millis(1000), end: Time::from_millis(3500), text: "Hello there,\nGeneral.".into() });
        assert_eq!(cues[1].text, "Up top & bold");
        let vtt = "WEBVTT\n\nNOTE a comment\n\nintro\n00:01.500 --> 00:02.250 align:start\n<c.yellow>First</c>\n\n01:00:00.000 --> 01:00:01.000\n<v Roger>Second\n";
        let cues = parse(vtt);
        assert_eq!(cues.len(), 2);
        assert_eq!((cues[0].start, cues[0].end, cues[0].text.as_str()), (Time::from_millis(1500), Time::from_millis(2250), "First"));
        assert_eq!(cues[1].start, Time::from_millis(3_600_000));
        assert_eq!(cues[1].text, "Second");
    }

    #[test]
    fn a_file_is_read_in_its_encoding_and_written_back_as_subrip() {
        assert_eq!(decode("\u{feff}Été".as_bytes()), "Été");
        assert_eq!(decode(&[0x93, b'H', b'i', 0x94, b' ', 0xE9]), "“Hi” é");
        let utf16: Vec<u8> = [0xFF, 0xFE].into_iter().chain("Ça".encode_utf16().flat_map(u16::to_le_bytes)).collect();
        assert_eq!(decode(&utf16), "Ça");
        let cues = parse(SRT);
        let written = to_srt(&cues);
        assert!(written.starts_with("1\r\n00:00:01,000 --> 00:00:03,500\r\nHello there,\r\nGeneral.\r\n\r\n2\r\n"));
        assert_eq!(parse(&written), cues);
    }

    #[test]
    fn the_name_of_a_file_says_its_language() {
        for (file, code) in [("Trip.fr.srt", "fr"), ("Trip_ENG.vtt", "en"), ("a.b.pt-BR.srt", "pt"), ("Trip.srt", ""), ("Trip-no.srt", ""), ("no.srt", ""), ("Trip.draft.srt", "")] {
            assert_eq!(language_of(file), code, "{file}");
        }
    }

    #[test]
    fn subtitles_leave_the_picture_for_a_file_one_track_at_a_time() {
        let s = Time::from_seconds;
        let mut p = Project::new(Default::default());
        p.add_video_track("Video");
        let cue = |a: f64, b: f64, text: &str| Cue { start: s(a), end: s(b), text: text.into() };
        let chain = |_: usize, text: &str| {
            let mut t = PluginRef::new(TITLE, Default::default());
            t.params.insert("text".to_owned(), ParamValue::Text(text.to_owned()));
            vec![t]
        };
        let rate = p.settings.frame_rate;
        for (name, language) in [("Subtitles", "fr"), ("Traduction", "en"), ("Titles", "")] {
            place(&mut p, &[cue(1.0, 3.0, name), cue(4.0, 6.0, "again")], rate, "Title", name, chain);
            p.video_tracks[0].subtitles.as_mut().unwrap().language = language.into();
        }
        // From the last one placed: titles that are said not to be subtitles, those in English, those in French.
        p.video_tracks[0].subtitles = Some(SubtitleTrack::default());
        assert_eq!(p.video_tracks.iter().map(|t| holds_them(&p, t)).collect::<Vec<_>>(), [false, true, true, false]);
        let found = streams(&p, (s(2.0), s(5.0)));
        assert_eq!(found.iter().map(|f| (f.name.as_str(), f.language.as_str())).collect::<Vec<_>>(), [("English", "en"), ("Français", "fr")]);
        assert_eq!(parse(&found[0].text), [cue(0.0, 1.0, "Traduction"), cue(2.0, 3.0, "again")]);
        assert_eq!(files_beside(Path::new("d/Trip.mp4"), &found), [Path::new("d/Trip.en.srt"), Path::new("d/Trip.fr.srt")]);
        assert_eq!(files_beside(Path::new("d/Trip.mp4"), &found[..1]), [Path::new("d/Trip.srt")]);
        let twice = [found[0].clone(), Subtitles { name: "For: all".into(), ..found[0].clone() }];
        assert_eq!(files_beside(Path::new("Trip.mp4"), &twice), [Path::new("Trip.English.srt"), Path::new("Trip.For_ all.srt")]);

        // A language that nobody speaks is not said.
        let mut odd = p.clone();
        odd.video_tracks[1].subtitles.as_mut().unwrap().language = "../x".into();
        let found = streams(&odd, (s(0.0), s(9.0)));
        assert_eq!((found[0].name.as_str(), found[0].language.as_str()), ("Traduction", ""));

        // One that is not shown is not written; what is over another stops it.
        p.video_tracks[1].muted = true;
        let last = p.video_tracks[2].events[1].clone();
        p.video_tracks[2].events[0].length = s(4.0);
        assert_eq!(streams(&p, (s(0.0), s(9.0))).iter().map(|f| parse(&f.text)[0].end).collect::<Vec<_>>(), [last.start]);
        // A project from before: named so, with nothing else on it.
        p.video_tracks[2].subtitles = None;
        assert!(holds_them(&p, &p.video_tracks[2]));
        let mut other = VideoEvent { id: p.new_id(), ..last.clone() };
        other.fx.clear();
        p.video_tracks[2].events.push(other);
        assert!(!holds_them(&p, &p.video_tracks[2]));
        // Said to be some, what else is on the track stays in the picture.
        p.video_tracks[2].subtitles = Some(SubtitleTrack { on: true, language: String::new() });
        hide(&mut p);
        assert_eq!(p.video_tracks.iter().map(|t| t.events.len()).collect::<Vec<_>>(), [2, 0, 1, 0]);
    }

    #[test]
    fn subtitles_become_title_clips_on_a_track_of_their_own_and_come_back_out() {
        let mut p = Project::new(Default::default());
        p.add_video_track("Video");
        // Overlapping cues: the first stops where the second starts.
        let mut cues = parse(SRT);
        cues[0].end = Time::from_millis(5000);
        let rate = p.settings.frame_rate;
        let chain = |_: usize, text: &str| {
            let mut t = PluginRef::new(TITLE, Default::default());
            t.params.insert("text".to_owned(), ParamValue::Text(text.to_owned()));
            vec![t]
        };
        let index = place(&mut p, &cues, rate, "Title", "Subtitles", chain);
        assert_eq!((index, p.video_tracks.len()), (0, 2));
        let track = &p.video_tracks[0];
        assert_eq!(track.events.len(), 2);
        assert!(track.events[0].end() <= track.events[1].start);
        assert!(track.events.iter().all(|e| is_title_clip(&p, e)));
        // One picture for every title, made once.
        let media = p.media.len();
        place(&mut p, &cues, rate, "Title", "Subtitles", chain);
        assert_eq!(p.media.len(), media);
        // Back out: the same words at the same times (on frames).
        let out = cues_of(&p, &[1]);
        assert_eq!(out.iter().map(|c| c.text.as_str()).collect::<Vec<_>>(), ["Hello there,\nGeneral.", "Up top & bold"]);
        assert!((out[0].start.seconds() - 1.0).abs() < 0.02 && (out[0].end.seconds() - 4.25).abs() < 0.02);
    }
}
