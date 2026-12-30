//! Finding something on the timelines of a project: a clip by the name of its media, by the words of
//! its title, by its effects, by the tags and the note of its media or by what is said in it; a marker, a track, a folder of tracks.
//!
//! Case and accents do not matter. Several words are looked for in any order in a name; what is said
//! has to be said in that order.

use std::collections::{HashMap, HashSet};

use rveg_core::{PluginRef, Time};

use crate::edit::Kind;
use crate::model::{AudioEvent, Id, Marker, Project, Takes, Timeline, VideoEvent};
use crate::timelines::Tracks;
use crate::{speech, subtitles};

/// What was found.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum What {
    /// A clip, by its name.
    Picture,
    Sound,
    /// By the words of its title.
    Title,
    /// By a take that does not play.
    Take,
    /// By an effect, or the transition that brings it in.
    Effect,
    /// By a tag, or the note, of its media.
    Tag,
    /// Words that are said.
    Speech,
    Marker,
    Track,
    Folder,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Found {
    pub what: What,
    /// The timeline it is on; `None`: the project has only one.
    pub timeline: Option<Id>,
    /// What says it: a name, or the words around those that are said.
    pub text: String,
    /// The clip it is in, when `text` is not its name.
    pub name: String,
    pub at: Time,
    /// The clip, and the sounds that go with it; none for a marker or a track.
    pub clips: Vec<Id>,
    /// Where it is, but for a marker.
    pub track: Option<(Kind, usize)>,
}

/// Most of what is found: beyond, one says more.
pub const MOST: usize = 2_000;

/// `s` in lowercase and without its accents, to compare a search with a name: typed quickly,
/// « ecran » finds « Écran », « lodz » finds « Łódź ».
pub fn folded(s: &str) -> String {
    s.to_lowercase()
        .chars()
        .filter(|c| !('\u{300}'..='\u{36f}').contains(c))
        .map(|c| match c {
            'à' | 'á' | 'â' | 'ã' | 'ä' | 'å' | 'ą' => 'a',
            'ç' | 'ć' | 'č' => 'c',
            'è' | 'é' | 'ê' | 'ë' | 'ę' | 'ě' => 'e',
            'ì' | 'í' | 'î' | 'ï' | 'ı' => 'i',
            'ł' => 'l',
            'ñ' | 'ń' | 'ň' => 'n',
            'ò' | 'ó' | 'ô' | 'õ' | 'ö' | 'ø' => 'o',
            'ś' | 'š' | 'ş' => 's',
            'ù' | 'ú' | 'û' | 'ü' | 'ů' => 'u',
            'ý' | 'ÿ' => 'y',
            'ź' | 'ż' | 'ž' => 'z',
            'ğ' => 'g',
            other => other,
        })
        .collect()
}

/// What is looked for.
struct Query {
    words: Vec<String>,
    /// The words one after another.
    whole: String,
}

impl Query {
    fn new(text: &str) -> Option<Query> {
        let words: Vec<String> = folded(text).split_whitespace().map(str::to_owned).collect();
        (!words.is_empty()).then(|| Query { whole: words.join(" "), words })
    }

    fn is_in(&self, name: &str) -> bool {
        let name = folded(name);
        self.words.iter().all(|w| name.contains(w.as_str()))
    }
}

/// Finds `text` on all the timelines, the one that is open first, then in the order of time. `names`:
/// what an effect or a transition is called.
pub fn find(p: &Project, text: &str, names: &dyn Fn(&PluginRef) -> Vec<String>) -> Vec<Found> {
    let Some(q) = Query::new(text) else { return Vec::new() };
    let mut out = Vec::new();
    let others: Vec<&Timeline> = p.timelines.iter().map(|t| &**t).collect();
    for t in p.each_timeline() {
        let away = others.iter().find(|o| Some(o.media) == t.media);
        let (markers, folders) = away.map_or((&p.markers, &p.folders), |o| (&o.markers, &o.folders));
        let mut here = on(p, &t, markers, &q, names);
        for f in folders.iter().filter(|f| q.is_in(&f.name)) {
            let first = |kind| match kind {
                Kind::Video => t.video.iter().position(|x| x.folder == Some(f.id)),
                Kind::Audio => t.audio.iter().position(|x| x.folder == Some(f.id)),
            };
            let track = first(Kind::Video).map(|i| (Kind::Video, i)).or_else(|| first(Kind::Audio).map(|i| (Kind::Audio, i)));
            here.push(Found { what: What::Folder, timeline: None, text: f.name.clone(), name: String::new(), at: Time::ZERO, clips: Vec::new(), track });
        }
        here.sort_by_key(|f| (f.at, f.track.map(|(kind, i)| (kind == Kind::Audio, i))));
        out.extend(here.into_iter().map(|f| Found { timeline: t.media.filter(|_| !others.is_empty()), ..f }));
        if out.len() > MOST {
            out.truncate(MOST);
            break;
        }
    }
    out
}

fn on(p: &Project, t: &Tracks, markers: &[Marker], q: &Query, names: &dyn Fn(&PluginRef) -> Vec<String>) -> Vec<Found> {
    let mut out: Vec<Found> = Vec::new();
    let name_of = |media: Id| p.media_item(media).map_or("", |m| m.name.as_str());
    let take = |takes: &Option<Takes>| {
        let of = |t: &crate::model::Take| if t.name.is_empty() { name_of(t.media).to_owned() } else { t.name.clone() };
        // The one that plays, only by the name it was given.
        let mut all = takes.iter().flat_map(|t| t.all.iter().filter(|x| x.id != t.playing || !x.name.is_empty()));
        all.find_map(|t| Some(of(t)).filter(|n| q.is_in(n)))
    };
    let effect = |chain: &[&PluginRef]| chain.iter().find_map(|r| {
        let all = names(r);
        all.iter().any(|n| q.is_in(n)).then(|| all.first().cloned().unwrap_or_default())
    });
    let tagged = |media: Id| {
        let m = p.media_item(media)?;
        let tag = m.tags.iter().find(|t| q.is_in(t)).cloned();
        tag.or_else(|| m.note.lines().map(str::trim).find(|l| q.is_in(l)).map(str::to_owned))
    };
    // The sounds found with their picture: they are not found again on their own.
    let mut heard: HashSet<(Id, What)> = HashSet::new();
    let mut together: HashMap<Id, Vec<&AudioEvent>> = HashMap::new();
    for (group, e) in t.audio.iter().flat_map(|t| &t.events).filter_map(|e| Some((e.group?, e))) {
        together.entry(group).or_default().push(e);
    }

    for (i, track) in t.video.iter().enumerate() {
        if q.is_in(&track.name) {
            out.push(Found { what: What::Track, timeline: None, text: track.name.clone(), name: String::new(), at: Time::ZERO, clips: Vec::new(), track: Some((Kind::Video, i)) });
        }
        for e in &track.events {
            let Some((what, text)) = seen(e, q, name_of(e.media), &take, &effect).or_else(|| Some((What::Tag, tagged(e.media)?))) else { continue };
            let with = e.group.and_then(|g| together.get(&g)).into_iter().flatten();
            let sounds: Vec<Id> = with.filter(|s| s.start < e.end() && s.end() > e.start).map(|s| s.id).collect();
            heard.extend(sounds.iter().map(|s| (*s, what)));
            let name = if matches!(what, What::Take | What::Effect | What::Tag) { name_of(e.media).to_owned() } else { String::new() };
            out.push(Found { what, timeline: None, text, name, at: e.start, clips: std::iter::once(e.id).chain(sounds).collect(), track: Some((Kind::Video, i)) });
        }
    }
    for (i, track) in t.audio.iter().enumerate() {
        if q.is_in(&track.name) {
            out.push(Found { what: What::Track, timeline: None, text: track.name.clone(), name: String::new(), at: Time::ZERO, clips: Vec::new(), track: Some((Kind::Audio, i)) });
        }
        for e in &track.events {
            let name = name_of(e.media);
            let found = |what, text, at| Found { what, timeline: None, text, name: if what == What::Sound { String::new() } else { name.to_owned() }, at, clips: vec![e.id], track: Some((Kind::Audio, i)) };
            let by_name = q.is_in(name).then(|| (What::Sound, name.to_owned()));
            let by = by_name.or_else(|| take(&e.takes).map(|n| (What::Take, n))).or_else(|| effect(&e.fx.iter().collect::<Vec<_>>()).map(|n| (What::Effect, n))).or_else(|| Some((What::Tag, tagged(e.media)?)));
            if let Some((what, text)) = by {
                let with = if what == What::Sound { What::Picture } else { what };
                if !heard.contains(&(e.id, with)) {
                    out.push(found(what, text, e.start));
                }
            }
            out.extend(said(p, e, q).into_iter().map(|(at, text)| found(What::Speech, text, at)));
        }
    }
    out.extend(markers.iter().filter(|m| q.is_in(&m.label)).map(|m| Found { what: What::Marker, timeline: None, text: m.label.clone(), name: String::new(), at: m.time, clips: Vec::new(), track: None }));
    out
}

type Named<'a> = &'a dyn Fn(&Option<Takes>) -> Option<String>;
type Made<'a> = &'a dyn Fn(&[&PluginRef]) -> Option<String>;

/// Why a clip answers, the plainest reason first.
fn seen(e: &VideoEvent, q: &Query, name: &str, take: Named, effect: Made) -> Option<(What, String)> {
    let title = e.fx.iter().filter_map(subtitles::words_of).find(|t| q.is_in(t));
    if let Some(words) = title {
        return Some((What::Title, words.split_whitespace().collect::<Vec<_>>().join(" ")));
    }
    if q.is_in(name) {
        return Some((What::Picture, name.to_owned()));
    }
    if let Some(name) = take(&e.takes) {
        return Some((What::Take, name));
    }
    let all = [&e.transition, &e.fade_in_transition, &e.fade_out_transition];
    effect(&e.fx.iter().chain(all.into_iter().flatten()).collect::<Vec<_>>()).map(|name| (What::Effect, name))
}

/// Where a clip says it, and the words around.
fn said(p: &Project, e: &AudioEvent, q: &Query) -> Vec<(Time, String)> {
    if p.media_item(e.media).is_none_or(|m| m.transcripts.is_empty()) {
        return Vec::new();
    }
    let words = speech::said(p, e);
    // All of it on one line, and where each word starts in it.
    let (mut line, mut starts) = (String::new(), Vec::new());
    for w in &words {
        if !w.glued && !line.is_empty() {
            line.push(' ');
        }
        starts.push(line.len());
        line.push_str(&folded(w.text.trim()).split_whitespace().collect::<Vec<_>>().join(" "));
    }
    let mut out = Vec::new();
    let mut from = 0;
    while let Some(at) = line[from..].find(&q.whole).map(|i| i + from) {
        let first = starts.partition_point(|s| *s <= at).saturating_sub(1);
        let last = starts.partition_point(|s| *s < at + q.whole.len());
        let (a, b) = (first.saturating_sub(4), (last + 5).min(words.len()));
        let mut text = String::new();
        for w in &words[a..b] {
            if !w.glued && !text.is_empty() {
                text.push(' ');
            }
            text.push_str(w.text.trim());
        }
        out.push((words[first].start, format!("{}{text}{}", if a > 0 { "… " } else { "" }, if b < words.len() { " …" } else { "" })));
        from = at + q.whole.len();
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Take;
    use crate::pieces::{self, Piece};
    use crate::slots::tests::{Bench, s};
    use crate::speech::{Transcript, Word};
    use rveg_core::params::values;

    fn names(r: &PluginRef) -> Vec<String> {
        vec![if r.plugin == "rveg.blur" { "Flou".into() } else { r.plugin.clone() }, r.plugin.clone()]
    }

    fn found(p: &Project, text: &str) -> Vec<(What, f64)> {
        find(p, text, &names).into_iter().map(|f| (f.what, f.at.seconds())).collect()
    }

    fn bench() -> (Bench, Vec<Id>) {
        let mut b = Bench::new();
        let a = b.film("Écran final.mp4", (1920, 1080), 60.0, &["Game", "Mic"]);
        let other = b.film("lobby.mp4", (1920, 1080), 60.0, &["Game"]);
        let mut ids = pieces::place(&mut b.p, &b.rt, &Piece::of(a, Some((s(10.0), s(20.0)))), s(2.0), 0, 0);
        ids.extend(pieces::place(&mut b.p, &b.rt, &Piece::of(other, Some((s(0.0), s(5.0)))), s(12.0), 0, 0));
        (b, ids)
    }

    #[test]
    fn a_clip_is_found_once_by_its_name() {
        let (b, ids) = bench();
        let all = find(&b.p, "  final ECRAN ", &names);
        assert_eq!(all.len(), 1, "with its sounds, not one by one: {all:?}");
        assert_eq!((all[0].what, all[0].at, &all[0].clips[..], all[0].track), (What::Picture, s(2.0), &ids[..3], Some((Kind::Video, 0))));
        assert_eq!(found(&b.p, "mp4"), [(What::Picture, 2.0), (What::Picture, 12.0)]);
        assert!(found(&b.p, "  ").is_empty() && found(&b.p, "nothing").is_empty());
    }

    #[test]
    fn titles_effects_takes_markers_and_tracks_answer() {
        let (mut b, ids) = bench();
        let e = crate::edit::video_event_mut(&mut b.p, ids[3]).unwrap();
        e.fx.push(PluginRef::new("rveg.title", values([("text", "Bien\njoué".into())])));
        e.fx.push(PluginRef::new("rveg.blur", Default::default()));
        e.fade_in_transition = Some(PluginRef::new("rveg.wipe", Default::default()));
        let take = |id, name: &str| Take { id: Id(id), name: name.into(), media: Id(0), camera: None, stream: 0, later: Time::ZERO, own: None };
        crate::edit::video_event_mut(&mut b.p, ids[0]).unwrap().takes = Some(Takes { playing: Id(900), all: vec![take(900, ""), take(901, "Best jump")] });
        b.p.add_marker(Marker::new(s(7.0), "Fin du jeu"));
        b.p.video_tracks[0].name = "Gameplay".into();
        assert_eq!(found(&b.p, "joue"), [(What::Title, 12.0)]);
        assert_eq!(found(&b.p, "flou"), [(What::Effect, 12.0)]);
        assert_eq!(found(&b.p, "wipe"), [(What::Effect, 12.0)]);
        assert_eq!(found(&b.p, "jump"), [(What::Take, 2.0)]);
        assert_eq!(found(&b.p, "jeu"), [(What::Marker, 7.0)]);
        assert_eq!(found(&b.p, "gamepl"), [(What::Track, 0.0)]);
    }

    #[test]
    fn what_is_said_is_found_where_it_is_said() {
        let (mut b, ids) = bench();
        let word = |start: f64, text: &str| Word { start: s(start), end: s(start + 0.3), text: text.into(), glued: false };
        let media = crate::edit::audio_event(&b.p, ids[2]).unwrap().media;
        let words = [(9.0, "Salut"), (11.0, "Bonjour"), (11.5, "à"), (12.0, "tous,"), (13.0, "bonjour"), (13.5, "encore"), (25.0, "bonjour")];
        let heard = Transcript { stream: 1, language: "fr".into(), model: String::new(), from: Time::ZERO, to: s(60.0), words: words.map(|(t, w)| word(t, w)).to_vec(), sounds: Vec::new(), edition: 0 };
        speech::learn(&mut b.p, media, heard);
        assert_eq!(found(&b.p, "bonjour"), [(What::Speech, 3.0), (What::Speech, 5.0)], "what the clip does not play is not there");
        assert_eq!(found(&b.p, "bonjour a tous"), [(What::Speech, 3.0)]);
        let f = &find(&b.p, "tous", &names)[0];
        assert_eq!((f.text.as_str(), &f.clips[..]), ("Bonjour à tous, bonjour encore", &ids[2..3]));
        assert!(found(&b.p, "tous a").is_empty());
    }

    #[test]
    fn all_the_timelines_are_searched() {
        let (mut b, ids) = bench();
        let other = crate::timelines::add(&mut b.p, "Intro");
        assert_eq!(find(&b.p, "lobby", &names)[0].timeline, b.p.open_timeline);
        let home = b.p.open_timeline;
        assert!(b.p.go_to(other));
        let all = find(&b.p, "lobby", &names);
        assert_eq!(all.iter().map(|f| (f.timeline, f.clips[0])).collect::<Vec<_>>(), [(home, ids[3])]);
    }
}
