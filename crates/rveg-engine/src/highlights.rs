//! The best moments of a long recording: where the player kills, shoots, shouts or laughs.
//!
//! The sound says nearly everything ([`rveg_audio::ears`]) and an hour of it is heard in a few
//! seconds: the game and the voices are told apart, even in a single sound. The pictures are only
//! looked at when shots are heard, for the kills of Counter-Strike ([`rveg_media::kills`]): they come
//! before everything else.
//!
//! What was heard and seen is kept ([`Known`]); choosing something else ([`Wish`]) finds other
//! moments at once.

use rveg_audio::ears::{self, EVERY, Heard, SPAN};
use rveg_core::Time;

use crate::model::Id;
use crate::runtime::Runtime;

/// What makes a moment worth keeping.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Sign {
    Kill,
    Shots,
    /// Explosions, heavy blows, a sudden din.
    Blast,
    Shout,
    Laugh,
    /// Cheers, applause.
    Cheer,
}

/// What is looked for.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Wish {
    pub kills: bool,
    /// Shots and explosions.
    pub action: bool,
    /// Shouts and cheers.
    pub shouts: bool,
    pub laughs: bool,
    /// The longest moment (seconds).
    pub longest: f64,
}

impl Default for Wish {
    fn default() -> Wish {
        Wish { kills: true, action: true, shouts: true, laughs: true, longest: 60.0 }
    }
}

/// What is known of a recording.
#[derive(Clone, Debug, Default)]
pub struct Known {
    /// Its length (seconds).
    pub length: f64,
    /// Each of its sounds, every [`EVERY`] seconds.
    pub heard: Vec<Vec<Heard>>,
    /// The kills of the player (seconds); `None`: not looked at.
    pub kills: Option<Vec<f64>>,
}

/// A moment, in the time of its recording.
#[derive(Clone, Debug, PartialEq)]
pub struct Moment {
    pub start: Time,
    pub end: Time,
    /// Its strongest instant.
    pub best: Time,
    /// 0..1.
    pub score: f32,
    pub kills: usize,
    /// What it holds, what counts most first.
    pub signs: Vec<Sign>,
}

/// Moments closer than this (seconds) are one.
const GAP: f64 = 4.0;
/// Kills that follow one another within this time are one feat, even with nothing in between.
const FEAT: f64 = 13.0;
/// Kept before what happens, and after it (seconds), and how far a calmer instant is looked for.
const BEFORE: f64 = 2.5;
const AFTER: f64 = 2.5;
const AROUND: f64 = 1.0;
/// Under this, nothing happens.
const LEAST: f32 = 0.3;
/// A moment that scores less is not worth showing.
const FAINT: f32 = 0.15;
/// How much a kill counts, against a second of fight.
const KILL: f32 = 3.0;

/// Listens to all the sounds a recording places on the timeline. `each`: how far it is (0..1), and
/// whether to go on. `None`: stopped.
pub fn listen(rt: &Runtime, media: Id, each: &(dyn Fn(f32) -> bool + Sync)) -> Option<Known> {
    let length = rt.duration(media).unwrap_or(Time::ZERO);
    let sounds: Vec<_> = rt.placed_sounds(media).into_iter().filter_map(|i| rt.sound(media, i)).collect();
    let n = sounds.len().max(1) as f32;
    let heard = sounds.iter().enumerate().map(|(i, s)| ears::listen(s.as_ref(), Time::ZERO, length, &|x| each((i as f32 + x) / n))).collect::<Option<_>>()?;
    Some(Known { length: length.seconds(), heard, kills: None })
}

/// Whether the pictures of a recording are worth looking at for kills: some shots are heard.
pub fn has_shots(known: &Known) -> bool {
    known.heard.iter().any(|h| h.iter().filter(|h| h.shots > 0.3).count() >= 4)
}

fn looks(known: &Known) -> usize {
    known.heard.iter().map(Vec::len).max().unwrap_or(0).max((known.length / EVERY).ceil() as usize)
}

/// How strong each sign is (0..1) at each look; the kills are numbers of them.
#[derive(Clone, Copy, Debug, Default)]
struct Look {
    shots: f32,
    blast: f32,
    shout: f32,
    laugh: f32,
    cheer: f32,
    kills: f32,
    /// How much a cut would be heard here: a voice, a din.
    busy: f32,
}

impl Look {
    fn strength(&self) -> f32 {
        self.shots.max(0.8 * self.blast) + 0.9 * self.shout + 0.8 * self.laugh + 0.6 * self.cheer + KILL * self.kills
    }
}

/// 0 at `a`, 1 at `b`, in a straight line.
fn between(x: f32, a: f32, b: f32) -> f32 {
    ((x - a) / (b - a)).clamp(0.0, 1.0)
}

fn ranked(mut values: Vec<f32>, q: f32) -> Option<f32> {
    values.sort_by(f32::total_cmp);
    values.get((values.len().saturating_sub(1) as f32 * q).round() as usize).copied()
}

/// Whether a sound is a voice alone: a microphone, a chat.
fn is_voice(heard: &[Heard]) -> bool {
    let loud: Vec<&Heard> = heard.iter().filter(|h| h.level > -55.0).collect();
    let share = |f: &dyn Fn(&Heard) -> bool| loud.iter().filter(|h| f(h)).count() as f32 / loud.len().max(1) as f32;
    share(&|h| h.speech > 0.5) > 0.4 && share(&|h| h.shots > 0.2 || h.music > 0.4) < 0.15
}

/// The signs in one sound.
fn signs(heard: &[Heard]) -> Vec<Look> {
    let log = |x: f32| (x + 1e-9).log10();
    let top = ranked(heard.iter().map(|h| h.level).collect(), 0.99).unwrap_or(0.0).max(-40.0);
    // How that person usually talks.
    let talks: Vec<&Heard> = heard.iter().filter(|h| h.speech > 0.5 && h.voiced > 0.15).collect();
    let voice = ranked(talks.iter().map(|h| h.voice).collect(), 0.5).unwrap_or(-20.0);
    let pitch = ranked(talks.iter().map(|h| h.pitch).collect(), 0.5).unwrap_or(180.0).max(1.0);
    heard.iter().enumerate().map(|(j, h)| {
        // The player's own shots are the loudest; those far away count less.
        let near = between(h.level, top - 26.0, top - 8.0);
        // A louder and higher voice, which the network often only hears as someone speaking.
        let louder = h.voice - voice;
        let effort = 0.5 * between(louder, 1.0, 12.0) + 0.5 * between((h.pitch.max(1.0) / pitch).log2(), 0.15, 0.8);
        let effort = if h.voiced > 0.0 && louder > 0.0 { effort * between(h.speech, 0.25, 0.6) * between(h.voiced, 0.15, 0.45) } else { 0.0 };
        // A sudden din that nothing else explains.
        let past = &heard[j.saturating_sub(30)..j];
        let jump = if past.len() >= 10 && h.speech < 0.3 && h.music < 0.5 { h.level - ranked(past.iter().map(|h| h.level).collect(), 0.6).unwrap_or(h.level) } else { 0.0 };
        Look {
            shots: between(log(h.shots), -1.3, -0.2) * near,
            blast: (between(log(h.blast), -1.1, -0.15) * near).max(0.5 * between(jump, 12.0, 24.0) * between(h.level, top - 12.0, top - 4.0)),
            shout: between(log(h.shout), -2.6, -1.0).max(between(effort, 0.35, 0.85)) * between(h.level, top - 40.0, top - 25.0),
            laugh: between(log(h.laugh), -2.6, -0.9) * between(h.level, top - 40.0, top - 25.0),
            cheer: between(log(h.cheer), -1.8, -0.5) * near,
            kills: 0.0,
            busy: h.speech.max(between(h.level, top - 40.0, top)),
        }
    }).collect()
}

/// The signs in all the sounds of a recording, and its kills.
fn all_signs(known: &Known) -> Vec<Look> {
    let mut all = vec![Look::default(); looks(known)];
    let voices: Vec<bool> = known.heard.iter().map(|h| is_voice(h)).collect();
    // With the microphone apart, those who shout in the game are its characters.
    let apart = known.heard.len() > 1 && voices.contains(&true);
    for (heard, voice) in known.heard.iter().zip(voices) {
        let people = if apart && !voice { 0.3 } else { 1.0 };
        for (a, l) in all.iter_mut().zip(signs(heard)) {
            a.shots = a.shots.max(l.shots);
            a.blast = a.blast.max(l.blast);
            a.shout = a.shout.max(l.shout * people);
            a.laugh = a.laugh.max(l.laugh * people);
            a.cheer = a.cheer.max(l.cheer);
            a.busy = a.busy.max(l.busy);
        }
    }
    for t in known.kills.iter().flatten() {
        if let Some(a) = all.get_mut((t / EVERY) as usize) {
            a.kills += 1.0;
        }
    }
    all
}

/// The moments of a recording that hold what is wished for, in the order of the recording.
pub fn find(known: &Known, wish: &Wish) -> Vec<Moment> {
    let all = all_signs(known);
    let wished = |l: &Look| {
        let on = |yes: bool, x: f32| if yes { x } else { 0.0 };
        Look {
            shots: on(wish.action, l.shots),
            blast: on(wish.action, l.blast),
            shout: on(wish.shouts, l.shout),
            laugh: on(wish.laughs, l.laugh),
            cheer: on(wish.shouts, l.cheer),
            kills: on(wish.kills, l.kills),
            busy: l.busy,
        }
    };
    let looks: Vec<Look> = all.iter().map(wished).collect();
    let strength: Vec<f32> = looks.iter().map(Look::strength).collect();
    let mut groups: Vec<(usize, usize)> = Vec::new();
    let mut last_kill: Option<usize> = None;
    for j in (0..looks.len()).filter(|j| strength[*j] > LEAST) {
        let feat = looks[j].kills > 0.0 && last_kill.is_some_and(|k| (j - k) as f64 * EVERY <= FEAT);
        let from = if feat { last_kill.unwrap_or(j) } else { j };
        // What a feat goes over is part of it.
        while groups.len() > 1 && feat && groups[groups.len() - 1].0 > from {
            groups.pop();
        }
        match groups.last_mut().filter(|g| feat || (j - g.1) as f64 * EVERY <= GAP) {
            Some(g) => g.1 = j,
            None => groups.push((j, j)),
        }
        if looks[j].kills > 0.0 {
            last_kill = Some(j);
        }
    }
    let mut cores = Vec::new();
    for g in groups {
        split(&looks, &strength, g, (wish.longest - BEFORE - AFTER).max(4.0), &mut cores);
    }
    let edges = edges(&looks, &cores, known.length);
    cores.iter().zip(edges).map(|((a, b), (start, end))| {
        let part = &looks[*a..=*b];
        let sum = |f: &dyn Fn(&Look) -> f32| part.iter().map(f).sum::<f32>();
        let kills = sum(&|l| l.kills).round() as usize;
        let mut signs: Vec<(Sign, f32)> = [
            (Sign::Kill, sum(&|l| l.kills) * 100.0),
            (Sign::Shots, sum(&|l| l.shots)),
            (Sign::Blast, sum(&|l| l.blast) * 0.8),
            (Sign::Shout, sum(&|l| l.shout) * 1.5),
            (Sign::Laugh, sum(&|l| l.laugh) * 1.5),
            (Sign::Cheer, sum(&|l| l.cheer)),
        ].into_iter().filter(|s| s.1 > 0.5).collect();
        signs.sort_by(|a, b| b.1.total_cmp(&a.1));
        // The shots are explosions as well for the network.
        if signs.iter().any(|s| s.0 == Sign::Shots) {
            let shots = sum(&|l| l.shots);
            signs.retain(|s| s.0 != Sign::Blast || s.1 > 1.5 * shots);
        }
        let mut strongest = strength[*a..=*b].to_vec();
        strongest.sort_by(|a, b| b.total_cmp(a));
        let peak = strongest.iter().take(4).sum::<f32>() / 4.0;
        let total = strongest.iter().sum::<f32>() * EVERY as f32;
        let best = (*a..=*b).max_by(|i, j| strength[*i].total_cmp(&strength[*j])).unwrap_or(*a);
        Moment {
            start: Time::from_seconds(start),
            end: Time::from_seconds(end),
            best: Time::from_seconds((best as f64 * EVERY + SPAN / 2.0).clamp(start, end)),
            score: 1.0 - (-0.9 * (total / 7.0 + 0.8 * peak)).exp(),
            kills,
            signs: signs.into_iter().map(|s| s.0).collect(),
        }
    }).filter(|m: &Moment| !m.signs.is_empty() && m.score > FAINT).collect()
}

/// Cuts a group longer than `longest` where the least happens, rather in its middle and never within a
/// feat if it can be helped.
fn split(looks: &[Look], strength: &[f32], (a, b): (usize, usize), longest: f64, out: &mut Vec<(usize, usize)>) {
    if (b - a) as f64 * EVERY + SPAN <= longest || b - a < 8 {
        out.push((a, b));
        return;
    }
    let kills: Vec<usize> = (a..=b).filter(|j| looks[*j].kills > 0.0).collect();
    let cost = |j: usize| {
        let near = strength[j - 2..(j + 3).min(b + 1)].iter().sum::<f32>() / 5.0;
        let place = (j - a) as f32 / (b - a) as f32;
        let feat = kills.windows(2).any(|k| k[0] < j && j <= k[1] && (k[1] - k[0]) as f64 * EVERY <= FEAT);
        near + 4.0 * (0.2 - place).max(place - 0.8).max(0.0) + if feat { 10.0 } else { 0.0 }
    };
    let m = (a + 3..b - 2).min_by(|i, j| cost(*i).total_cmp(&cost(*j))).unwrap_or((a + b) / 2);
    split(looks, strength, (a, m - 1), longest, out);
    split(looks, strength, (m, b), longest, out);
}

/// Where the moments start and end (seconds): with some time before and after, at a calm instant
/// rather than in the middle of a word, and without covering one another.
fn edges(looks: &[Look], cores: &[(usize, usize)], length: f64) -> Vec<(f64, f64)> {
    let calm = |t: f64, from: f64, to: f64| {
        let (from, to) = (from.max(t - AROUND), to.min(t + AROUND));
        let at = |j: usize| j as f64 * EVERY + SPAN / 2.0;
        let cost = |j: usize| looks[j].busy + 0.15 * (at(j) - t).abs() as f32;
        (0..looks.len()).filter(|j| (from..=to).contains(&at(*j))).min_by(|i, j| cost(*i).total_cmp(&cost(*j))).map_or(t.clamp(from.min(to), to.max(from)), at)
    };
    let core = |k: usize| (cores[k].0 as f64 * EVERY, (cores[k].1 as f64 * EVERY + SPAN).min(length));
    let mut out: Vec<(f64, f64)> = (0..cores.len()).map(|k| {
        let (a, b) = core(k);
        let start = if a <= BEFORE { 0.0 } else { calm(a - BEFORE, 0.0, a) };
        let end = if length - b <= AFTER { length } else { calm(b + AFTER, b, length) };
        (start, end)
    }).collect();
    for k in 1..out.len() {
        if out[k - 1].1 > out[k].0 {
            let (a, b) = (core(k - 1).1, core(k).0);
            let t = if b > a { calm((a + b) / 2.0, a, b) } else { (a + b) / 2.0 };
            (out[k - 1].1, out[k].0) = (t, t);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `seconds` of a quiet game where someone talks from time to time.
    fn calm(seconds: f64) -> Vec<Heard> {
        (0..(seconds / EVERY) as usize).map(|j| {
            let talks = j % 20 < 8;
            Heard { speech: if talks { 0.95 } else { 0.01 }, level: if talks { -18.0 } else { -45.0 }, voiced: if talks { 0.6 } else { 0.0 }, voice: -20.0, pitch: 130.0, ..Heard::default() }
        }).collect()
    }

    fn during(heard: &mut [Heard], from: f64, to: f64, f: impl Fn(&mut Heard)) {
        heard[(from / EVERY) as usize..(to / EVERY) as usize].iter_mut().for_each(f);
    }

    fn shots(h: &mut Heard) {
        *h = Heard { shots: 0.9, blast: 0.8, level: -5.0, ..Heard::default() };
    }

    fn known(heard: Vec<Vec<Heard>>, kills: Option<Vec<f64>>) -> Known {
        Known { length: heard[0].len() as f64 * EVERY, heard, kills }
    }

    fn spans(m: &[Moment]) -> Vec<(i32, i32)> {
        m.iter().map(|m| (m.start.seconds().round() as i32, m.end.seconds().round() as i32)).collect()
    }

    #[test]
    fn fights_shouts_and_laughs_are_moments_and_talking_is_not() {
        let mut heard = calm(300.0);
        during(&mut heard, 60.0, 66.0, shots);
        during(&mut heard, 68.0, 70.0, shots);
        // Louder and an octave higher; and a laugh.
        during(&mut heard, 150.0, 152.0, |h| *h = Heard { speech: 0.9, level: -6.0, voiced: 0.8, voice: -6.0, pitch: 270.0, ..Heard::default() });
        during(&mut heard, 220.0, 222.5, |h| *h = Heard { laugh: 0.2, speech: 0.5, level: -15.0, ..Heard::default() });
        // Shots far away.
        during(&mut heard, 260.0, 264.0, |h| *h = Heard { shots: 0.9, level: -38.0, ..Heard::default() });
        let k = known(vec![heard], None);
        let m = find(&k, &Wish::default());
        assert_eq!(m.iter().map(|m| m.signs.clone()).collect::<Vec<_>>(), [vec![Sign::Shots], vec![Sign::Shout], vec![Sign::Laugh]]);
        for (m, (a, b)) in m.iter().zip([(60.0, 70.0), (150.0, 152.0), (220.0, 222.5)]) {
            let (start, end) = (m.start.seconds(), m.end.seconds());
            assert!((a - 4.0..a - 1.0).contains(&start) && (b + 1.0..b + 4.5).contains(&end) && (a..b + 1.0).contains(&m.best.seconds()), "{m:?}");
            assert!((0.3..1.0).contains(&m.score));
        }
        assert!(m[0].score > m[2].score);
        // Only what is wished for.
        let laughs = find(&k, &Wish { action: false, shouts: false, ..Wish::default() });
        assert_eq!((laughs.len(), &laughs[0].signs[..]), (1, &[Sign::Laugh][..]));
        assert!(find(&known(vec![calm(200.0)], None), &Wish::default()).is_empty());
        assert!(find(&Known::default(), &Wish::default()).is_empty());
    }

    #[test]
    fn kills_come_first_and_a_feat_is_not_cut() {
        let mut heard = calm(400.0);
        for t in [100.0, 112.0, 123.0, 200.0, 300.0] {
            during(&mut heard, t - 1.0, t + 0.5, shots);
        }
        during(&mut heard, 250.0, 262.0, shots);
        let k = known(vec![heard.clone()], Some(vec![100.0, 112.0, 123.0, 200.0]));
        let m = find(&k, &Wish::default());
        assert_eq!(m.iter().map(|m| m.kills).collect::<Vec<_>>(), [3, 1, 0, 0]);
        assert!(spans(&m)[0].0 <= 98 && spans(&m)[0].1 >= 125 && m[0].signs[0] == Sign::Kill, "{m:?}");
        assert!(m[0].score > m[1].score && m[1].score > m[3].score, "{m:?}");
        // Unless it is longer than what is asked for.
        let short = find(&k, &Wish { longest: 20.0, ..Wish::default() });
        assert!(short.iter().all(|m| (m.end - m.start).seconds() <= 22.0), "{short:?}");
        assert_eq!(short.iter().map(|m| m.kills).sum::<usize>(), 4);
        assert!(has_shots(&known(vec![heard], None)) && !has_shots(&known(vec![calm(300.0)], None)));
    }

    #[test]
    fn a_long_fight_is_cut_where_it_is_calmer_and_nothing_overlaps() {
        let mut heard = calm(200.0);
        during(&mut heard, 40.0, 160.0, shots);
        during(&mut heard, 88.0, 90.5, |h| *h = Heard { shots: 0.2, level: -20.0, ..Heard::default() });
        let k = known(vec![heard], None);
        let m = find(&k, &Wish::default());
        assert!(m.len() >= 2 && m.iter().all(|m| (m.end - m.start).seconds() <= 62.0), "{:?}", spans(&m));
        assert!(m.windows(2).all(|w| w[0].end <= w[1].start));
        assert!(m.iter().any(|m| (86.0..92.0).contains(&m.end.seconds())), "{:?}", spans(&m));
    }

    #[test]
    fn with_a_microphone_apart_the_characters_of_the_game_do_not_count() {
        let mut game = calm(200.0);
        during(&mut game, 0.0, 200.0, |h| h.music = 0.8);
        let mut mic = calm(200.0);
        during(&mut game, 50.0, 53.0, |h| h.shout = 0.2);
        during(&mut mic, 120.0, 123.0, |h| h.shout = 0.2);
        let m = find(&known(vec![game.clone(), mic], None), &Wish::default());
        assert_eq!(m.len(), 1, "{m:?}");
        assert!((115.0..121.0).contains(&m[0].start.seconds()));
        assert_eq!(find(&known(vec![game], None), &Wish::default()).len(), 1);
    }
}
