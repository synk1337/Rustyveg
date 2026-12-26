//! The "EDL text file" of Vegas: a table separated by semicolons, one line for each event, its times
//! in thousandths of a second. It says neither the size of the picture nor its rate.

use std::collections::HashMap;
use std::path::PathBuf;

use rveg_core::Curve;

use super::xml::number;
use super::{Clip, Edit, Media, Pace, Passage, Sequence, Source, Track, seconds};

/// The columns without which nothing can be placed.
const NEEDED: [&str; 5] = ["track", "starttime", "length", "mediatype", "filename"];

/// Whether `text` starts with the names of the columns of such a table.
pub fn is_list(text: &str) -> bool {
    let first = text.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or_default();
    let names = cells(first);
    NEEDED.iter().all(|n| names.iter().any(|c| c.eq_ignore_ascii_case(n)))
}

/// The cells of a line; what is between quotes may hold semicolons.
fn cells(line: &str) -> Vec<String> {
    let mut out = vec![String::new()];
    let mut quoted = false;
    for c in line.chars() {
        match c {
            '"' => quoted = !quoted,
            ';' if !quoted => out.push(String::new()),
            c => out.last_mut().expect("a cell").push(c),
        }
    }
    out.iter_mut().for_each(|c| *c = c.trim().to_owned());
    out
}

/// The shapes of fades, by the numbers Vegas gives them.
fn curve(n: f64) -> Curve {
    match n.round() as i32 {
        2 => Curve::Fast,
        -2 => Curve::Slow,
        4 => Curve::Smooth,
        -4 => Curve::Sharp,
        _ => Curve::Linear,
    }
}

pub fn read(text: &str) -> Edit {
    let mut lines = text.lines().map(str::trim).filter(|l| !l.is_empty());
    let names: Vec<String> = cells(lines.next().unwrap_or_default()).iter().map(|n| n.to_lowercase()).collect();
    let mut edit = Edit::default();
    let mut tracks: Vec<(i64, bool, Track)> = Vec::new();
    let mut media: HashMap<String, usize> = HashMap::new();
    let mut together: HashMap<(usize, i64), u64> = HashMap::new();
    for line in lines {
        let cells = cells(line);
        let cell = |name: &str| names.iter().position(|n| n == name).and_then(|i| cells.get(i)).map(String::as_str).filter(|c| !c.is_empty());
        let value = |name: &str| cell(name).and_then(number);
        let time = |name: &str| value(name).map(|ms| seconds(ms / 1000.0));
        let (Some(track), Some(start), Some(length), Some(path)) = (value("track"), time("starttime"), time("length"), cell("filename")) else { continue };
        if length.0 <= 0 || start.0 < 0 {
            continue;
        }
        let sound = cell("mediatype").is_some_and(|t| t.eq_ignore_ascii_case("audio"));
        let at = *media.entry(path.to_lowercase()).or_insert_with(|| {
            let name = path.rsplit(['\\', '/']).next().unwrap_or(path).to_owned();
            edit.media.push(Media { name, path: PathBuf::from(path), ..Media::default() });
            edit.media.len() - 1
        });
        let mut clip = Clip::new(&edit.media[at].name, Source::File(at), start, length);
        clip.take = time("streamstart").unwrap_or_default();
        clip.pace = Pace::Steady(value("playrate").filter(|r| *r != 0.0).unwrap_or(1.0));
        let fade = |time: Option<rveg_core::Time>, shape: &str| time.filter(|t| t.0 > 0).map(|length| Passage { length, look: None, curve: curve(value(shape).unwrap_or(1.0)) });
        (clip.fade_in, clip.fade_out) = (fade(time("fadetimein"), "curvein"), fade(time("fadetimeout"), "curveout"));
        // Two that overlap go from one to the other, whether it says how or not.
        clip.into = Some(clip.fade_in.clone().unwrap_or(Passage { length: start, look: None, curve: if sound { Curve::Fast } else { Curve::Smooth } }));
        clip.looped = cell("looped").is_some_and(|l| l.eq_ignore_ascii_case("true"));
        if let Some(gain) = value("sustaingain").filter(|g| (g - 1.0).abs() > 1e-4) {
            let keys = vec![(rveg_core::Time::ZERO, gain.max(0.0) as f32, Curve::Linear)];
            if sound { clip.gain = keys } else { clip.opacity = keys }
        }
        if sound {
            // Its sounds are counted, not its channels.
            let stream = value("stream").unwrap_or(0.0).max(0.0) as usize;
            clip.channels = Some((stream.min(100) * 2, 2));
        }
        // A picture and its sound are two lines, that start together.
        let next = together.len() as u64 + 1;
        clip.link = Some(*together.entry((at, start.0)).or_insert(next));
        let n = track.round() as i64;
        match tracks.iter_mut().find(|t| t.0 == n && t.1 == sound) {
            Some(t) => t.2.clips.push(clip),
            None => tracks.push((n, sound, Track { clips: vec![clip], ..Track::default() })),
        }
    }
    tracks.sort_by_key(|t| t.0);
    let (audio, video): (Vec<_>, Vec<_>) = tracks.into_iter().partition(|t| t.1);
    let mut s = Sequence { video: video.into_iter().map(|t| t.2).collect(), audio: audio.into_iter().map(|t| t.2).collect(), ..Sequence::default() };
    s.video.iter_mut().chain(&mut s.audio).for_each(|t| t.clips.sort_by_key(|c| c.start));
    edit.sequences.push(s);
    edit
}

#[cfg(test)]
mod tests {
    use super::*;
    use rveg_core::Time;

    const LIST: &str = "\"ID\";\"Track\";\"StartTime\";\"Length\";\"PlayRate\";\"Locked\";\"Normalized\";\"StretchMethod\";\"Looped\";\"OnRuler\";\"MediaType\";\"FileName\";\"Stream\";\"StreamStart\";\"StreamLength\";\"FadeTimeIn\";\"FadeTimeOut\";\"SustainGain\";\"CurveIn\";\"GainIn\";\"CurveOut\";\"GainOut\";\"Layer\";\"Color\";\"CurveInR\";\"CurveOutR\";\"PlayPitch\";\"LockPitch\";\"FirstChannel\";\"Channels\"\r\n\
        1; 0; 0.0000; 5000.0000; 1.000000; FALSE; FALSE; 0; TRUE; FALSE; VIDEO; \"D:\\My; clips\\A.mp4\"; 0; 2000.0000; 5000.0000; 500.0000; 1000.0000; 1.000000; 4; 0.000000; 4; 0.000000; 0; -1; 4; 4; 0.000000; FALSE; 0; 0\r\n\
        2; 0; 4000.0000; 5000.0000; 2.000000; FALSE; FALSE; 0; TRUE; FALSE; VIDEO; \"D:\\My; clips\\B.mp4\"; 0; 0.0000; 5000.0000; 1000.0000; 0.0000; 0.500000; 1; 0.000000; 4; 0.000000; 0; -1; 4; 4; 0.000000; FALSE; 0; 0\r\n\
        3; 1; 0.0000; 5000.0000; 1.000000; FALSE; FALSE; 0; TRUE; FALSE; AUDIO; \"D:\\My; clips\\A.mp4\"; 0; 2000.0000; 5000.0000; 10.0000; 10.0000; 0.500000; 2; 0.000000; -2; 0.000000; 0; -1; -2; 2; 0.000000; FALSE; 0; 0\r\n";

    #[test]
    fn the_events_of_a_list_are_read_with_their_fades_and_levels() {
        assert!(is_list(LIST) && !is_list("ID;Track\n1;2") && !is_list(""));
        let e = read(LIST);
        let s = &e.sequences[0];
        assert_eq!((s.video.len(), s.audio.len(), e.media.len()), (1, 1, 2));
        assert_eq!((e.media[0].name.as_str(), e.media[0].path.as_path()), ("A.mp4", std::path::Path::new("D:\\My; clips\\A.mp4")));
        let [a, b] = &s.video[0].clips[..] else { panic!() };
        assert_eq!((a.start, a.length, a.take), (Time::ZERO, Time::from_seconds(5.0), Time::from_seconds(2.0)));
        assert_eq!(a.fade_in, Some(Passage { length: Time::from_millis(500), look: None, curve: Curve::Smooth }));
        assert_eq!((b.start, &b.pace, b.opacity[0].1), (Time::from_seconds(4.0), &Pace::Steady(2.0), 0.5));
        let sound = &s.audio[0].clips[0];
        assert_eq!((sound.link, sound.gain[0].1, sound.fade_out.as_ref().map(|f| f.curve)), (a.link, 0.5, Some(Curve::Slow)));
        assert_ne!(a.link, b.link);
    }
}
