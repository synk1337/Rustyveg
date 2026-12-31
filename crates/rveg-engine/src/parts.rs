//! The parts of a mix: the voices, the game and the music, each with its own sound beside the whole. Another
//! program can then turn the music down in a finished movie, or leave it out.
//!
//! A part is made of tracks. It is heard as it is in the mix, through the buses these tracks go to and the master
//! bus, with what they send to a reverb: put together again, the parts are the mix.

use std::collections::HashSet;

use rveg_core::{Time, tr};

use crate::buses;
use crate::model::{Id, Project};

/// What has its own sound beside the mix.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub enum Parts {
    /// Nothing: the mix is alone.
    #[default]
    None,
    /// Each bus, with all that goes through it, and each track that goes to none.
    Buses,
    Tracks,
}

/// One of the parts of a mix.
#[derive(Clone, Debug, PartialEq)]
pub struct Part {
    pub name: String,
    pub(crate) tracks: Vec<Id>,
}

/// The most sounds a file gets besides the mix. Few programs open one with more.
pub const MOST: usize = 31;

/// The parts of what is heard of a project from `from` to `to`, in the order of its tracks. Empty if there is only
/// one: it is the mix.
pub fn of(p: &Project, parts: Parts, (from, to): (Time, Time)) -> Vec<Part> {
    if parts == Parts::None {
        return Vec::new();
    }
    let heard = p.heard();
    let playing = |e: &crate::AudioEvent| !e.off && e.start < to && e.end() > from;
    let mut all: Vec<(Id, Part)> = Vec::new();
    for (i, t) in p.audio_tracks.iter().enumerate().filter(|(_, t)| heard(t) && t.events.iter().any(playing)) {
        // The last bus before the master one has all that goes through the others.
        let bus = (parts == Parts::Buses).then(|| buses::path(&p.buses, t.bus).last()).flatten();
        let key = bus.map_or(t.id, |b| b.id);
        if let Some((_, part)) = all.iter_mut().find(|(k, _)| *k == key) {
            part.tracks.push(t.id);
            continue;
        }
        let name = match bus {
            Some(b) if !b.name.trim().is_empty() => b.name.trim().to_owned(),
            Some(_) => tr!("Bus {n}", n = p.buses.iter().position(|b| b.id == key).unwrap_or(0) + 1),
            None if !t.name.trim().is_empty() => t.name.trim().to_owned(),
            None => tr!("Audio {n}", n = i + 1),
        };
        all.push((key, Part { name, tracks: vec![t.id] }));
    }
    if all.len() < 2 {
        return Vec::new();
    }
    // Two of the same name could not be told apart, nor be two files.
    let mut taken: HashSet<String> = HashSet::new();
    let mut all: Vec<Part> = all.into_iter().map(|(_, part)| part).collect();
    for part in &mut all {
        let own: String = part.name.chars().take(60).collect();
        part.name = own.clone();
        let mut n = 2;
        while !taken.insert(crate::template::clean(&format!("{}.wav", part.name)).to_lowercase()) {
            part.name = format!("{own} ({n})");
            n += 1;
        }
    }
    // What is over goes in the last one.
    if all.len() > MOST {
        let rest = all.split_off(MOST);
        let last = &mut all[MOST - 1];
        last.tracks.extend(rest.into_iter().flat_map(|part| part.tracks));
        last.name = tr!("Others").into();
    }
    all
}

#[cfg(test)]
mod tests {
    use rveg_core::PluginRef;
    use rveg_core::params::values;

    use super::*;
    use crate::model::{AudioEvent, MediaSource, Sent};
    use crate::render_audio::{AudioRenderer, render_audio, render_with};
    use crate::{Runtime, buses};

    fn s(x: f64) -> Time {
        Time::from_seconds(x)
    }

    /// Five tracks of a tone each: two voices on a bus, the game, the music on a bus that goes to another one, and
    /// one that is muted.
    fn mixed() -> Project {
        let mut p = Project::default();
        for (i, (name, freq)) in [("Me", 300.0), ("Them", 410.0), ("Game", 700.0), ("Music", 150.0), ("Off", 1000.0)].into_iter().enumerate() {
            let tone = p.add_media(name, MediaSource::AudioGenerator { generator: PluginRef::new("rveg.gen.tone", values([("freq", freq.into()), ("level", (-18.0).into()), ("length", 4.0.into())])) });
            p.add_audio_track(name);
            let id = p.new_id();
            p.audio_tracks[i].add(AudioEvent::new(id, tone, s(0.2 * i as f64), s(2.0)));
        }
        let ids: Vec<Id> = p.audio_tracks.iter().map(|t| t.id).collect();
        let voices = buses::make(&mut p, &ids[..2], "Voices");
        let inner = buses::make(&mut p, &ids[3..4], "Inner");
        buses::make(&mut p, &[inner], "Songs");
        let room = buses::make(&mut p, &[], "Room");
        p.bus_mut(room).unwrap().fx.push(PluginRef::new("rveg.reverb", values([])));
        for from in [ids[0], ids[2], voices] {
            p.sends_mut(from).unwrap().push(Sent::new(room, -9.0));
        }
        p.audio_tracks[4].muted = true;
        p.audio_tracks[2].pan = 0.4.into();
        p.audio_tracks[1].volume_db = (-3.0).into();
        p
    }

    fn names(parts: &[Part]) -> Vec<&str> {
        parts.iter().map(|part| part.name.as_str()).collect()
    }

    #[test]
    fn put_together_again_the_parts_are_the_mix() {
        let p = mixed();
        let rt = Runtime::for_project(&p);
        let (from, to) = (s(0.1), s(3.0));
        let whole = render_audio(&p, &rt, from, to);
        for (parts, expected) in [(Parts::Tracks, vec!["Me", "Them", "Game", "Music"]), (Parts::Buses, vec!["Voices", "Game", "Songs"])] {
            let parts = of(&p, parts, (from, to));
            assert_eq!(names(&parts), expected);
            let mut sum = rveg_audio::AudioBuffer::new(whole.channels(), whole.frames());
            for part in &parts {
                let mut at = 0;
                let _ = render_with(AudioRenderer::of_tracks(&part.tracks), &p, &rt, (from, to), |block| {
                    (0..block.channels()).for_each(|c| sum.channel_mut(c)[at..at + block.frames()].iter_mut().zip(block.channel(c)).for_each(|(a, b)| *a += b));
                    at += block.frames();
                    Ok::<(), ()>(())
                });
            }
            let apart = (0..2).flat_map(|c| whole.channel(c).iter().zip(sum.channel(c)).map(|(a, b)| (a - b).abs())).fold(0.0f32, f32::max);
            assert!(apart < 1e-4 && whole.channel(0).iter().any(|x| x.abs() > 0.1), "{expected:?}: {apart} apart");
        }
    }

    #[test]
    fn what_is_not_heard_is_no_part_and_no_two_have_the_same_name() {
        let mut p = mixed();
        assert_eq!(of(&p, Parts::None, (s(0.0), s(3.0))), []);
        // Before the game starts, and the music.
        assert_eq!(names(&of(&p, Parts::Tracks, (s(0.0), s(0.3)))), ["Me", "Them"]);
        // Alone, it is the mix.
        assert_eq!(of(&p, Parts::Buses, (s(0.0), s(0.3))), []);
        p.audio_tracks[1].name = "me".into();
        p.audio_tracks[2].name = " ".into();
        p.audio_tracks[3].name = "a/b".into();
        p.audio_tracks[4].name = "a_b".into();
        p.audio_tracks[4].muted = false;
        assert_eq!(names(&of(&p, Parts::Tracks, (s(0.0), s(3.0)))), ["Me", "me (2)", "Audio 3", "a/b", "a_b (2)"]);
        // A track alone keeps what is heard of it.
        p.audio_tracks[0].solo = true;
        p.audio_tracks[3].solo = true;
        assert_eq!(names(&of(&p, Parts::Buses, (s(0.0), s(3.0)))), ["Voices", "Songs"]);
        // Too many: the last one has all the others.
        let ids: Vec<Id> = (0..40).map(|_| p.new_id()).collect();
        let mut like = p.audio_tracks[2].clone();
        p.audio_tracks.iter_mut().for_each(|t| t.solo = false);
        for id in ids {
            like.id = id;
            p.audio_tracks.push(like.clone());
        }
        let all = of(&p, Parts::Tracks, (s(0.0), s(3.0)));
        assert_eq!((all.len(), all.iter().map(|part| part.tracks.len()).sum::<usize>(), all[MOST - 1].name.as_str()), (MOST, 45, "Others"));
    }
}
