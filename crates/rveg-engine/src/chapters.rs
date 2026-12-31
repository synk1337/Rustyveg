//! The chapters of what is exported: its markers that have a name, those of one color only if some are for
//! oneself. They are kept in the file, for players to go from one to the other, or written as YouTube reads them
//! in the description of a video.

use rveg_core::i18n::trc;
use rveg_core::{Time, tr};
pub use rveg_media::words::Chapter;

use crate::markers::MarkerColor;
use crate::model::Project;

/// The markers that are chapters.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Chapters {
    #[default]
    None,
    /// All those that have a name.
    Named,
    /// Those of this color that have a name.
    Color(MarkerColor),
}

impl Chapters {
    /// As it is written in a file and on the command line: "none", "named", or the color.
    pub fn key(self) -> String {
        match self {
            Chapters::None => "none".into(),
            Chapters::Named => "named".into(),
            Chapters::Color(color) => color.said(false).to_ascii_lowercase(),
        }
    }

    pub fn of_key(key: &str) -> Option<Chapters> {
        [Chapters::None, Chapters::Named].into_iter().chain(MarkerColor::ALL.map(Chapters::Color)).find(|c| c.key() == key)
    }

    fn takes(self, color: MarkerColor) -> bool {
        match self {
            Chapters::None => false,
            Chapters::Named => true,
            Chapters::Color(own) => own == color,
        }
    }
}

/// Those of `p` from `from` to `to`, counted from there. The first one is at the very start, under the name of the
/// marker before it if there is one.
pub fn of(p: &Project, which: Chapters, span: (Time, Time)) -> Vec<Chapter> {
    all(p, which, span).0
}

/// The same, and whether the first one is of no marker.
fn all(p: &Project, which: Chapters, (from, to): (Time, Time)) -> (Vec<Chapter>, bool) {
    let close = p.settings.frame_rate.frame_duration();
    let named = p.markers.iter().filter(|m| which.takes(m.color) && !m.label.trim().is_empty() && m.time < to);
    let (before, after): (Vec<_>, Vec<_>) = named.partition(|m| m.time < from + close);
    let mut marks: Vec<(Time, String)> = Vec::new();
    for m in after {
        let (at, title) = (m.time - from, m.label.trim().to_owned());
        match marks.last_mut() {
            // On the same frame: a chapter that lasts nothing would be one no player goes to.
            Some(last) if at - last.0 < close => last.1 = title,
            _ => marks.push((at, title)),
        }
    }
    if marks.is_empty() && before.is_empty() {
        return (Vec::new(), false);
    }
    let first = before.last().map(|m| m.label.trim().to_owned());
    let added = first.is_none();
    marks.insert(0, (Time::ZERO, first.unwrap_or_else(|| trc("chapter", "Start").to_owned())));
    let ends: Vec<Time> = marks.iter().skip(1).map(|m| m.0).chain([to - from]).collect();
    (marks.into_iter().zip(ends).map(|((from, title), to)| Chapter { from, to, title }).collect(), added)
}

/// Seconds a chapter lasts at least on YouTube, and how many it takes for any to be shown.
/// (<https://support.google.com/youtube/answer/9884579>)
const LEAST: i64 = 10;
const FEWEST: usize = 3;

/// The lines to paste in the description of a video.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ForYouTube {
    pub text: String,
    /// How many there are.
    pub kept: usize,
    /// Those left out, shorter than YouTube wants.
    pub short: usize,
}

impl ForYouTube {
    /// Whether YouTube will show them.
    pub fn is_enough(&self) -> bool {
        self.kept >= FEWEST
    }

    /// What to know about it; nothing: all is well.
    pub fn but(&self) -> Option<&'static str> {
        if !self.is_enough() {
            Some(tr!("YouTube shows chapters from three of them on, of at least 10 seconds each"))
        } else if self.short > 0 {
            Some(tr!("Those shorter than 10 seconds are left out: YouTube takes none of them otherwise"))
        } else {
            None
        }
    }
}

/// The chapters of `p` from one end of `span` to the other, as YouTube wants them.
pub fn for_youtube(p: &Project, which: Chapters, span: (Time, Time)) -> ForYouTube {
    let (chapters, mut added) = all(p, which, span);
    let second = |t: Time| (t.seconds() + 1e-6).floor() as i64;
    let end = second(span.1 - span.0);
    let mut kept: Vec<(i64, String)> = Vec::new();
    let mut short = 0;
    for c in chapters {
        let at = second(c.from);
        match kept.last_mut() {
            Some(last) if at - last.0 < LEAST => {
                if added && last.0 == 0 {
                    // What was only there to start with makes room for it.
                    (last.1, added) = (c.title, false);
                } else {
                    short += 1;
                }
            }
            _ => kept.push((at, c.title)),
        }
    }
    while kept.len() > 1 && kept.last().is_some_and(|l| end - l.0 < LEAST) {
        kept.pop();
        short += 1;
    }
    let time = |s: i64| if s >= 3600 { format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60) } else { format!("{:02}:{:02}", s / 60, s % 60) };
    let text = kept.iter().map(|(at, title)| format!("{} {}\n", time(*at), title.replace(['\n', '\r'], " "))).collect();
    ForYouTube { text, kept: kept.len(), short }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Marker;

    fn s(t: f64) -> Time {
        Time::from_seconds(t)
    }

    fn project(marks: &[(f64, &str, MarkerColor)]) -> Project {
        let mut p = Project::new(Default::default());
        for (at, label, color) in marks {
            p.add_marker(Marker { color: *color, ..Marker::new(s(*at), *label) });
        }
        p
    }

    fn told(chapters: &[Chapter]) -> Vec<(f64, f64, &str)> {
        chapters.iter().map(|c| (c.from.seconds(), c.to.seconds(), c.title.as_str())).collect()
    }

    const Y: MarkerColor = MarkerColor::Yellow;
    const B: MarkerColor = MarkerColor::Blue;

    #[test]
    fn the_markers_that_have_a_name_are_the_chapters() {
        let p = project(&[(0.0, "Intro", Y), (20.0, " Round 1 ", B), (25.0, "", B), (40.0, "to fix", Y), (60.0, "Round 2", B), (300.0, "after", Y)]);
        assert_eq!(told(&of(&p, Chapters::Named, (s(0.0), s(90.0)))), [(0.0, 20.0, "Intro"), (20.0, 40.0, "Round 1"), (40.0, 60.0, "to fix"), (60.0, 90.0, "Round 2")]);
        // One color; the start is then that of no marker.
        assert_eq!(told(&of(&p, Chapters::Color(B), (s(0.0), s(90.0)))), [(0.0, 20.0, "Start"), (20.0, 60.0, "Round 1"), (60.0, 90.0, "Round 2")]);
        // From the middle of one.
        assert_eq!(told(&of(&p, Chapters::Color(B), (s(30.0), s(90.0)))), [(0.0, 30.0, "Round 1"), (30.0, 60.0, "Round 2")]);
        assert!(of(&p, Chapters::None, (s(0.0), s(90.0))).is_empty() && of(&p, Chapters::Color(MarkerColor::Red), (s(0.0), s(90.0))).is_empty());
        assert!(of(&project(&[(5.0, "", Y)]), Chapters::Named, (s(0.0), s(90.0))).is_empty());
        // Two at the same moment make one, under the name of the last.
        let p = project(&[(0.0, "Intro", Y), (20.0, "Ace", Y), (20.0, "Round 1", B)]);
        assert_eq!(told(&of(&p, Chapters::Named, (s(0.0), s(90.0)))), [(0.0, 20.0, "Intro"), (20.0, 90.0, "Round 1")]);
    }

    #[test]
    fn what_is_chosen_can_be_written() {
        for c in [Chapters::None, Chapters::Named, Chapters::Color(B), Chapters::Color(MarkerColor::Pink)] {
            assert_eq!(Chapters::of_key(&c.key()), Some(c));
        }
        assert_eq!((Chapters::of_key("blue"), Chapters::of_key("mauve")), (Some(Chapters::Color(B)), None));
    }

    #[test]
    fn youtube_gets_what_it_shows() {
        let of = |marks: &[(f64, &str)], end: f64| {
            let marks: Vec<_> = marks.iter().map(|(at, label)| (*at, *label, Y)).collect();
            for_youtube(&project(&marks), Chapters::Named, (s(0.0), s(end)))
        };
        let y = of(&[(0.0, "Intro"), (75.5, "Round 1"), (3700.0, "Round 2")], 4000.0);
        assert_eq!((y.text.as_str(), y.kept, y.short, y.but()), ("00:00 Intro\n01:15 Round 1\n1:01:40 Round 2\n", 3, 0, None));
        // One that comes soon after the start, without a name of its own, is there from the start.
        let y = of(&[(4.0, "Round 1"), (30.0, "Round 2"), (60.0, "Round 3")], 90.0);
        assert_eq!(y.text, "00:00 Round 1\n00:30 Round 2\n01:00 Round 3\n");
        // The short ones are left out, the last one too.
        let y = of(&[(0.0, "Intro"), (5.0, "Hello"), (30.0, "A"), (39.0, "B"), (41.0, "C"), (85.0, "Bye")], 90.0);
        assert_eq!((y.text.as_str(), y.short), ("00:00 Intro\n00:30 A\n00:41 C\n", 3));
        assert!(y.is_enough() && y.but().is_some());
        let y = of(&[(0.0, "Intro"), (30.0, "A")], 90.0);
        assert!(!y.is_enough() && y.but().is_some() && y.kept == 2);
        assert_eq!(of(&[], 90.0), ForYouTube::default());
    }
}
