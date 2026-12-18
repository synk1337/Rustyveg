//! Opérations de montage, indépendantes de l'interface (et donc testées).
//!
//! Elles reproduisent les gestes qui font la vitesse du montage « tout sur la timeline » :
//! couper (S), rogner un bord, Ctrl + glisser un bord pour changer le débit, déplacer,
//! poser un média (vidéo + audio groupés), supprimer.

use rveg_core::{Envelope, Keyframe, ParamValue, PluginRef, Time};

use crate::model::{AudioEvent, Fade, Id, Project, VideoEvent};
use crate::runtime::Runtime;

/// Durée d'un événement créé à partir d'un média sans durée (image fixe, générateur).
pub const DEFAULT_STILL_LENGTH: Time = Time(5 * rveg_core::FLICKS_PER_SECOND);

/// Débit de lecture autorisé par Ctrl + glisser.
pub const MIN_RATE: f64 = 0.05;
pub const MAX_RATE: f64 = 20.0;

#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub enum Kind {
    Video,
    Audio,
}

/// Emplacement d'un événement : type de piste, index de piste, index dans la piste.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct Loc {
    pub kind: Kind,
    pub track: usize,
    pub index: usize,
}

pub fn locate(p: &Project, id: Id) -> Option<Loc> {
    for (track, t) in p.video_tracks.iter().enumerate() {
        if let Some(index) = t.events.iter().position(|e| e.id == id) {
            return Some(Loc { kind: Kind::Video, track, index });
        }
    }
    for (track, t) in p.audio_tracks.iter().enumerate() {
        if let Some(index) = t.events.iter().position(|e| e.id == id) {
            return Some(Loc { kind: Kind::Audio, track, index });
        }
    }
    None
}

pub fn video_event(p: &Project, id: Id) -> Option<&VideoEvent> {
    p.video_tracks.iter().flat_map(|t| &t.events).find(|e| e.id == id)
}

pub fn video_event_mut(p: &mut Project, id: Id) -> Option<&mut VideoEvent> {
    p.video_tracks.iter_mut().flat_map(|t| &mut t.events).find(|e| e.id == id)
}

pub fn audio_event(p: &Project, id: Id) -> Option<&AudioEvent> {
    p.audio_tracks.iter().flat_map(|t| &t.events).find(|e| e.id == id)
}

pub fn audio_event_mut(p: &mut Project, id: Id) -> Option<&mut AudioEvent> {
    p.audio_tracks.iter_mut().flat_map(|t| &mut t.events).find(|e| e.id == id)
}

/// Début, fin et groupe d'un événement, quel que soit son type.
pub fn span(p: &Project, id: Id) -> Option<(Time, Time, Option<Id>)> {
    video_event(p, id)
        .map(|e| (e.start, e.end(), e.group))
        .or_else(|| audio_event(p, id).map(|e| (e.start, e.end(), e.group)))
}

/// L'événement et ceux de son groupe.
pub fn with_group(p: &Project, id: Id) -> Vec<Id> {
    let Some((_, _, Some(g))) = span(p, id) else { return vec![id] };
    let v = p.video_tracks.iter().flat_map(|t| &t.events).filter(|e| e.group == Some(g)).map(|e| e.id);
    let a = p.audio_tracks.iter().flat_map(|t| &t.events).filter(|e| e.group == Some(g)).map(|e| e.id);
    v.chain(a).collect()
}

fn resort(p: &mut Project) {
    p.video_tracks.iter_mut().for_each(|t| t.sort());
    p.audio_tracks.iter_mut().for_each(|t| t.sort());
}

fn shift_params(fx: &mut [PluginRef], dt: Time) {
    for r in fx {
        for v in r.params.values_mut() {
            if let ParamValue::Float(env) = v {
                *env = env.shifted(dt);
            }
        }
    }
}

fn split_params(fx: &[PluginRef], at: Time) -> (Vec<PluginRef>, Vec<PluginRef>) {
    let (mut left, mut right) = (fx.to_vec(), fx.to_vec());
    for (l, r) in left.iter_mut().zip(right.iter_mut()) {
        for (key, v) in l.params.iter_mut() {
            if let ParamValue::Float(env) = v {
                let (a, b) = env.split_at(at);
                *env = a;
                r.params.insert(key.clone(), ParamValue::Float(b));
            }
        }
    }
    (left, right)
}

/// Coupe l'événement `id` (et son groupe) à l'instant `t` de la timeline.
/// Renvoie les identifiants des nouvelles parties droites.
pub fn split(p: &mut Project, id: Id, t: Time) -> Vec<Id> {
    let members = with_group(p, id);
    let new_group = if members.len() > 1 { Some(p.new_id()) } else { None };
    let mut created = Vec::new();
    for m in members {
        let Some((start, end, _)) = span(p, m) else { continue };
        if t <= start || t >= end {
            continue;
        }
        let right_id = p.new_id();
        let local = t - start;
        if let Some(e) = video_event_mut(p, m) {
            let mut right = e.clone();
            right.id = right_id;
            right.start = t;
            right.length = e.end() - t;
            right.take_offset = Time::from_seconds(e.source_seconds(local));
            right.fade_in = Fade::NONE;
            right.transition = None;
            right.group = new_group.or(e.group);
            if let Some(v) = &e.velocity {
                let (a, b) = v.split_at(local);
                e.velocity = Some(a);
                right.velocity = Some(b);
            }
            if let Some(pc) = &mut e.pan_crop {
                let (a, b) = pc.frame.split_at(local);
                pc.frame = a;
                right.pan_crop.as_mut().expect("cloné").frame = b;
            }
            let (l, r) = split_params(&e.fx, local);
            e.fx = l;
            right.fx = r;
            if let Some(g) = &e.grade {
                let (l, r) = g.split_at(local);
                e.grade = Some(l);
                right.grade = Some(r);
            }
            e.length = local;
            e.fade_out = Fade::NONE;
            let track = p.video_tracks.iter_mut().find(|tr| tr.events.iter().any(|x| x.id == m)).expect("piste");
            track.add(right);
        } else if let Some(e) = audio_event_mut(p, m) {
            let mut right = e.clone();
            right.id = right_id;
            right.start = t;
            right.length = e.end() - t;
            right.take_offset = e.take_offset + local;
            right.fade_in = Fade::NONE;
            right.group = new_group.or(e.group);
            e.length = local;
            e.fade_out = Fade::NONE;
            let track = p.audio_tracks.iter_mut().find(|tr| tr.events.iter().any(|x| x.id == m)).expect("piste");
            track.add(right);
        }
        created.push(right_id);
    }
    created
}

/// Déplace l'événement (et son groupe) de `dt`, sans passer avant 0.
pub fn move_by(p: &mut Project, ids: &[Id], dt: Time) {
    let mut all: Vec<Id> = ids.iter().flat_map(|id| with_group(p, *id)).collect();
    all.sort();
    all.dedup();
    let earliest = all.iter().filter_map(|id| span(p, *id)).map(|s| s.0).min().unwrap_or(Time::ZERO);
    let dt = if earliest + dt < Time::ZERO { Time::ZERO - earliest } else { dt };
    for id in all {
        if let Some(e) = video_event_mut(p, id) {
            e.start += dt;
        } else if let Some(e) = audio_event_mut(p, id) {
            e.start += dt;
        }
    }
    resort(p);
}

/// Change de piste (même type) un événement seul.
pub fn move_to_track(p: &mut Project, id: Id, track: usize) {
    let Some(loc) = locate(p, id) else { return };
    match loc.kind {
        Kind::Video if track < p.video_tracks.len() && track != loc.track => {
            let e = p.video_tracks[loc.track].events.remove(loc.index);
            p.video_tracks[track].add(e);
        }
        Kind::Audio if track < p.audio_tracks.len() && track != loc.track => {
            let e = p.audio_tracks[loc.track].events.remove(loc.index);
            p.audio_tracks[track].add(e);
        }
        _ => {}
    }
}

/// Rogne (ou rallonge) le début : le contenu reste en place sur la timeline.
pub fn trim_start(p: &mut Project, id: Id, new_start: Time, min_len: Time) {
    for m in with_group(p, id) {
        let Some((start, end, _)) = span(p, m) else { continue };
        let new_start = new_start.max(Time::ZERO).min(end - min_len);
        let dt = new_start - start;
        if dt == Time::ZERO {
            continue;
        }
        if let Some(e) = video_event_mut(p, m) {
            e.take_offset = Time::from_seconds(e.source_seconds(dt));
            e.velocity = e.velocity.as_ref().map(|v| v.shifted(Time::ZERO - dt));
            if let Some(pc) = &mut e.pan_crop {
                pc.frame = pc.frame.shifted(Time::ZERO - dt);
            }
            shift_params(&mut e.fx, Time::ZERO - dt);
            e.grade = e.grade.as_ref().map(|g| g.shifted(Time::ZERO - dt));
            e.start = new_start;
            e.length = end - new_start;
        } else if let Some(e) = audio_event_mut(p, m) {
            e.take_offset += dt;
            e.start = new_start;
            e.length = end - new_start;
        }
    }
    resort(p);
}

/// Rogne (ou rallonge) la fin.
pub fn trim_end(p: &mut Project, id: Id, new_end: Time, min_len: Time) {
    for m in with_group(p, id) {
        let Some((start, _, _)) = span(p, m) else { continue };
        let length = (new_end - start).max(min_len);
        if let Some(e) = video_event_mut(p, m) {
            e.length = length;
        } else if let Some(e) = audio_event_mut(p, m) {
            e.length = length;
        }
    }
}

/// Ctrl + glisser la fin : le même contenu remplit la nouvelle durée (le débit change).
/// Seuls les événements vidéo ont un débit ; l'audio groupé est simplement rogné.
pub fn stretch_end(p: &mut Project, id: Id, new_end: Time, min_len: Time) {
    let Some(e) = video_event_mut(p, id) else {
        trim_end(p, id, new_end, min_len);
        return;
    };
    let old = e.length.seconds();
    let length = (new_end - e.start).max(min_len);
    let rate = (e.playback_rate * old / length.seconds()).clamp(MIN_RATE, MAX_RATE);
    // Si la borne de débit est atteinte, la durée suit le débit autorisé.
    e.length = Time::from_seconds(old * e.playback_rate / rate);
    e.playback_rate = rate;
}

pub fn delete(p: &mut Project, ids: &[Id]) {
    for t in &mut p.video_tracks {
        t.events.retain(|e| !ids.contains(&e.id));
    }
    for t in &mut p.audio_tracks {
        t.events.retain(|e| !ids.contains(&e.id));
    }
}

/// Place qu'un média prend une fois posé sur la timeline (fantôme d'un glisser, pose).
#[derive(Copy, Clone, Debug, PartialEq)]
pub struct Footprint {
    /// Un événement vidéo (images, et tout média sans son).
    pub video: bool,
    /// Un événement audio.
    pub audio: bool,
    pub length: Time,
}

/// Ce que [`place_media`] posera pour `media`.
pub fn footprint(rt: &Runtime, media: Id) -> Footprint {
    Footprint { video: rt.has_video(media) || !rt.has_audio(media), audio: rt.has_audio(media), length: rt.duration(media).unwrap_or(DEFAULT_STILL_LENGTH) }
}

/// Pose un média sur la timeline à `at` : un événement vidéo et/ou audio, groupés.
/// Crée les pistes manquantes. Renvoie les identifiants créés.
pub fn place_media(p: &mut Project, rt: &Runtime, media: Id, at: Time, video_track: usize, audio_track: usize) -> Vec<Id> {
    let Footprint { video: has_v, audio: has_a, length } = footprint(rt, media);
    let group = if has_v && has_a { Some(p.new_id()) } else { None };
    let mut created = Vec::new();
    if has_v {
        while p.video_tracks.len() <= video_track {
            let n = p.video_tracks.len() + 1;
            p.add_video_track(&format!("Vidéo {n}"));
        }
        let id = p.new_id();
        let mut e = VideoEvent::new(id, media, at, length);
        e.group = group;
        p.video_tracks[video_track].add(e);
        created.push(id);
    }
    if has_a {
        while p.audio_tracks.len() <= audio_track {
            let n = p.audio_tracks.len() + 1;
            p.add_audio_track(&format!("Audio {n}"));
        }
        let id = p.new_id();
        let mut e = AudioEvent::new(id, media, at, length);
        e.group = group;
        p.audio_tracks[audio_track].add(e);
        created.push(id);
    }
    created
}

/// Ajoute une clé à une enveloppe en conservant la valeur courante à cet instant.
pub fn add_key_keeping_value<T: rveg_core::Lerp>(env: &mut Envelope<T>, t: Time) {
    let v = env.value_at(t);
    let curve = env.keys()[env.keys().partition_point(|k| k.time <= t).saturating_sub(1)].curve;
    env.insert(rveg_core::Keyframe::new(t, v, curve));
}

// ---- Édition ondulante -------------------------------------------------------------------------

/// Édition ondulante (l'« Auto Ripple » de Vegas, Ctrl+L) : ce qui suit un montage se décale avec
/// lui, sans laisser de trou ni recouvrir la suite.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub enum Ripple {
    #[default]
    Off,
    /// Les pistes des événements touchés (et de leurs groupes).
    Tracks,
    /// Toutes les pistes, et les repères.
    All,
}

impl Ripple {
    pub fn is_on(self) -> bool {
        self != Ripple::Off
    }

    pub fn label(self) -> &'static str {
        match self {
            Ripple::Off => "Désactivée",
            Ripple::Tracks => "Pistes concernées",
            Ripple::All => "Toutes les pistes et les repères",
        }
    }
}

/// Pistes (type, numéro) des événements `ids`, sans doublon.
fn tracks_of(p: &Project, ids: &[Id]) -> Vec<(Kind, usize)> {
    let mut v: Vec<(Kind, usize)> = ids.iter().filter_map(|id| locate(p, *id)).map(|l| (l.kind, l.track)).collect();
    v.dedup();
    v.sort_by_key(|(k, t)| (*k == Kind::Audio, *t));
    v.dedup();
    v
}

fn in_scope(mode: Ripple, tracks: &[(Kind, usize)], kind: Kind, track: usize) -> bool {
    mode == Ripple::All || tracks.contains(&(kind, track))
}

/// Décale de `dt` les événements que `pick(type, piste, début, id)` désigne.
fn shift_events(p: &mut Project, dt: Time, mut pick: impl FnMut(Kind, usize, Time, Id) -> bool) {
    for (ti, t) in p.video_tracks.iter_mut().enumerate() {
        for e in t.events.iter_mut().filter(|e| pick(Kind::Video, ti, e.start, e.id)).collect::<Vec<_>>() {
            e.start += dt;
        }
    }
    for (ti, t) in p.audio_tracks.iter_mut().enumerate() {
        for e in t.events.iter_mut().filter(|e| pick(Kind::Audio, ti, e.start, e.id)).collect::<Vec<_>>() {
            e.start += dt;
        }
    }
    resort(p);
}

/// Plus petit début parmi les événements que `pick` désigne.
fn earliest(p: &Project, mut pick: impl FnMut(Kind, usize, Time, Id) -> bool) -> Option<Time> {
    let v = p.video_tracks.iter().enumerate().flat_map(|(ti, t)| t.events.iter().map(move |e| (Kind::Video, ti, e.start, e.id)));
    let a = p.audio_tracks.iter().enumerate().flat_map(|(ti, t)| t.events.iter().map(move |e| (Kind::Audio, ti, e.start, e.id)));
    v.chain(a).filter(|(k, t, s, id)| pick(*k, *t, *s, *id)).map(|(_, _, s, _)| s).min()
}

/// Les points d'une enveloppe de piste à `at` ou après se décalent de `dt`. En refermant un trou
/// (`close`, `dt` < 0), ceux de la partie retirée `[at + dt, at)` disparaissent.
fn ripple_envelope<T: rveg_core::Lerp>(env: &mut Envelope<T>, at: Time, dt: Time, close: bool) {
    if dt == Time::ZERO || env.is_constant() {
        return;
    }
    let gone = at + dt;
    let keys: Vec<Keyframe<T>> = env
        .keys()
        .iter()
        .filter(|k| !(close && dt < Time::ZERO && k.time >= gone && k.time < at))
        .cloned()
        .map(|mut k| {
            if k.time >= at {
                k.time = (k.time + dt).max(Time::ZERO);
            }
            k
        })
        .collect();
    if !keys.is_empty() {
        *env = Envelope::from_keys(keys);
    }
}

/// Enveloppes des pistes concernées et, en mode « tout », repères : ce qui est à `at` ou après
/// se décale de `dt`.
fn shift_lanes(p: &mut Project, mode: Ripple, tracks: &[(Kind, usize)], at: Time, dt: Time, close: bool) {
    for (ti, t) in p.video_tracks.iter_mut().enumerate() {
        if in_scope(mode, tracks, Kind::Video, ti) {
            ripple_envelope(&mut t.opacity, at, dt, close);
        }
    }
    for (ti, t) in p.audio_tracks.iter_mut().enumerate() {
        if in_scope(mode, tracks, Kind::Audio, ti) {
            ripple_envelope(&mut t.volume_db, at, dt, close);
            ripple_envelope(&mut t.pan, at, dt, close);
        }
    }
    if mode == Ripple::All {
        for m in &mut p.markers {
            if m.time >= at {
                m.time = (m.time + dt).max(Time::ZERO);
            } else if close && dt < Time::ZERO && m.time >= at + dt {
                // Repère dans la partie retirée : il reste au point de coupe.
                m.time = at + dt;
            }
        }
        p.markers.sort_by_key(|m| m.time);
    }
}

/// Ce qui suit un événement modifié (`group`, qui commençait à `start` et finissait à `end`) se
/// décale de `dt` : sur ses pistes, tout ce qui commence après son début ; ailleurs (mode
/// « tout »), ce qui commence à sa fin ou après. Rien ne passe avant 0.
fn follow(p: &mut Project, mode: Ripple, group: &[Id], start: Time, end: Time, dt: Time) {
    if !mode.is_on() || dt == Time::ZERO {
        return;
    }
    let tracks = tracks_of(p, group);
    let pick = |k: Kind, t: usize, s: Time, id: Id| !group.contains(&id) && if tracks.contains(&(k, t)) { s > start } else { mode == Ripple::All && s >= end };
    let dt = earliest(p, pick).map_or(dt, |first| dt.max(Time::ZERO - first));
    shift_events(p, dt, pick);
    shift_lanes(p, mode, &tracks, end, dt, true);
}

/// Supprime `ids` ; en ondulation, la suite recule pour refermer le temps qu'ils occupaient, sans
/// rien tirer avant le début du trou (ni recouvrir ce qui y commence déjà).
pub fn delete_ripple(p: &mut Project, ids: &[Id], mode: Ripple) {
    let spans: Vec<(Kind, usize, Time, Time)> = ids
        .iter()
        .filter_map(|id| {
            let l = locate(p, *id)?;
            let (s, e, _) = span(p, *id)?;
            Some((l.kind, l.track, s, e))
        })
        .collect();
    let tracks = tracks_of(p, ids);
    delete(p, ids);
    if !mode.is_on() {
        return;
    }
    // Chaque piste à part (mode « pistes »), ou toutes ensemble.
    let scopes: Vec<Vec<(Kind, usize)>> = if mode == Ripple::All { vec![tracks.clone()] } else { tracks.iter().map(|t| vec![*t]).collect() };
    for scope in scopes {
        let mut ranges: Vec<(Time, Time)> = spans.iter().filter(|s| mode == Ripple::All || scope.contains(&(s.0, s.1))).map(|s| (s.2, s.3)).collect();
        ranges.sort();
        let mut merged: Vec<(Time, Time)> = Vec::new();
        for (a, b) in ranges {
            match merged.last_mut() {
                Some(last) if a <= last.1 => last.1 = last.1.max(b),
                _ => merged.push((a, b)),
            }
        }
        // De droite à gauche : les trous de gauche ne sont pas déplacés par ceux de droite.
        for (a, b) in merged.into_iter().rev() {
            let pick = |k: Kind, t: usize, s: Time, _: Id| in_scope(mode, &scope, k, t) && s >= a;
            let shift = earliest(p, pick).map_or(b - a, |first| (b - a).min(first - a));
            if shift <= Time::ZERO {
                continue;
            }
            shift_events(p, Time::ZERO - shift, pick);
            shift_lanes(p, mode, &scope, a + shift, Time::ZERO - shift, true);
        }
    }
}

/// Insertion en ondulant : `created` vient d'être posé à partir de `at` ; ce qui commençait à
/// `at` ou après sur les pistes concernées recule jusqu'après sa fin, et ce qui chevauchait `at`
/// est coupé en deux.
pub fn insert_ripple(p: &mut Project, created: &[Id], at: Time, mode: Ripple) {
    let Some(len) = created.iter().filter_map(|id| span(p, *id)).map(|(_, e, _)| e - at).max() else { return };
    if !mode.is_on() {
        return;
    }
    let tracks = tracks_of(p, created);
    let straddling: Vec<Id> = p
        .video_tracks
        .iter()
        .enumerate()
        .flat_map(|(ti, t)| t.events.iter().map(move |e| (Kind::Video, ti, e.start, e.end(), e.id)))
        .chain(p.audio_tracks.iter().enumerate().flat_map(|(ti, t)| t.events.iter().map(move |e| (Kind::Audio, ti, e.start, e.end(), e.id))))
        .filter(|(k, t, s, e, id)| in_scope(mode, &tracks, *k, *t) && *s < at && *e > at && !created.contains(id))
        .map(|(.., id)| id)
        .collect();
    for id in straddling {
        // Un membre de groupe a pu être coupé avec le précédent.
        if span(p, id).is_some_and(|(s, e, _)| s < at && e > at) {
            split(p, id, at);
        }
    }
    shift_events(p, len, |k, t, s, id| in_scope(mode, &tracks, k, t) && s >= at && !created.contains(&id));
    shift_lanes(p, mode, &tracks, at, len, false);
}

/// Rognage de la fin (ou changement de débit, `stretch`) ; en ondulation, la suite suit la fin.
pub fn trim_end_ripple(p: &mut Project, id: Id, new_end: Time, min_len: Time, stretch: bool, mode: Ripple) {
    let group = with_group(p, id);
    let Some((s0, e0, _)) = span(p, id) else { return };
    if stretch {
        stretch_end(p, id, new_end, min_len);
    } else {
        trim_end(p, id, new_end, min_len);
    }
    let Some((_, e1, _)) = span(p, id) else { return };
    follow(p, mode, &group, s0, e0, e1 - e0);
}

/// Rognage du début ; en ondulation, l'événement reste à sa place (son contenu commence plus tôt
/// ou plus tard) et la suite se décale d'autant.
pub fn trim_start_ripple(p: &mut Project, id: Id, new_start: Time, min_len: Time, mode: Ripple) {
    let group = with_group(p, id);
    let Some((s0, e0, _)) = span(p, id) else { return };
    trim_start(p, id, new_start, min_len);
    if !mode.is_on() {
        return;
    }
    let Some((s1, _, _)) = span(p, id) else { return };
    if s1 == s0 {
        return;
    }
    move_by(p, &[id], s0 - s1);
    follow(p, mode, &group, s0, e0, s0 - s1);
}

/// Déplacement ; en ondulation, ce qui suit les événements déplacés sur leurs pistes (ou partout)
/// les accompagne.
pub fn move_ripple(p: &mut Project, ids: &[Id], dt: Time, mode: Ripple) {
    let mut all: Vec<Id> = ids.iter().flat_map(|id| with_group(p, *id)).collect();
    all.sort();
    all.dedup();
    let Some(s0) = all.iter().filter_map(|id| span(p, *id)).map(|s| s.0).min() else { return };
    move_by(p, ids, dt);
    if !mode.is_on() {
        return;
    }
    let Some(s1) = all.iter().filter_map(|id| span(p, *id)).map(|s| s.0).min() else { return };
    let dt = s1 - s0;
    if dt == Time::ZERO {
        return;
    }
    let tracks = tracks_of(p, &all);
    let pick = |k: Kind, t: usize, s: Time, id: Id| !all.contains(&id) && in_scope(mode, &tracks, k, t) && s >= s0;
    let dt = earliest(p, pick).map_or(dt, |first| dt.max(Time::ZERO - first));
    shift_events(p, dt, pick);
    shift_lanes(p, mode, &tracks, s0, dt, false);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::*;
    use crate::render_video::{Quality, render_at};
    use rveg_core::params::values;
    use rveg_core::{Curve, Keyframe};

    fn s(x: f64) -> Time {
        Time::from_seconds(x)
    }

    fn project() -> (Project, Runtime, Id, Id) {
        let mut p = Project::new(ProjectSettings { width: 64, height: 36, ..Default::default() });
        let clock = p.add_media("horloge", MediaSource::VideoGenerator { generator: PluginRef::new("rveg.gen.clock", Default::default()), width: 64, height: 36 });
        let tone = p.add_media("bip", MediaSource::AudioGenerator { generator: PluginRef::new("rveg.gen.tone", values([("length", 8.0.into())])) });
        let rt = Runtime::for_project(&p);
        (p, rt, clock, tone)
    }

    #[test]
    fn split_preserves_the_picture_on_both_sides() {
        let (mut p, rt, clock, _) = project();
        let ids = place_media(&mut p, &rt, clock, s(1.0), 0, 0);
        let id = ids[0];
        {
            let e = video_event_mut(&mut p, id).unwrap();
            e.velocity = Some(Envelope::from_keys([Keyframe::at(0.0, 1.0, Curve::Smooth), Keyframe::at(3.0, 3.0, Curve::Linear)]));
            e.fx.push(PluginRef::new("rveg.invert", values([("amount", Envelope::ramp(s(0.0), 0.0, s(4.0), 1.0, Curve::Linear).into())])));
        }
        let before: Vec<_> = [1.5, 2.9, 3.3, 5.5].iter().map(|t| render_at(&p, &rt, s(*t), Quality::FULL)).collect();
        let right = split(&mut p, id, s(3.0));
        assert_eq!(right.len(), 1);
        assert_eq!(p.video_tracks[0].events.len(), 2);
        let after: Vec<_> = [1.5, 2.9, 3.3, 5.5].iter().map(|t| render_at(&p, &rt, s(*t), Quality::FULL)).collect();
        for (a, b) in before.iter().zip(&after) {
            let err = a.pixels().iter().zip(b.pixels()).fold(0.0f32, |m, (x, y)| m.max((x.r - y.r).abs()));
            assert!(err < 0.02, "une coupe ne doit rien changer à l'image ({err})");
        }
        assert!(p.validate().is_ok());
    }

    #[test]
    fn grouped_events_move_and_split_together() {
        let (mut p, rt, _, tone) = project();
        // Un média audio seul ne crée pas de vidéo.
        assert_eq!(place_media(&mut p, &rt, tone, s(0.0), 0, 0).len(), 1);
        assert!(p.video_tracks.is_empty());
        // Vidéo + audio groupés « à la main ».
        let (mut p, rt, clock, tone) = project();
        let v = place_media(&mut p, &rt, clock, s(0.0), 0, 0)[0];
        let a = place_media(&mut p, &rt, tone, s(0.0), 0, 0)[0];
        let g = p.new_id();
        video_event_mut(&mut p, v).unwrap().group = Some(g);
        audio_event_mut(&mut p, a).unwrap().group = Some(g);
        move_by(&mut p, &[v], s(2.0));
        assert_eq!(audio_event(&p, a).unwrap().start, s(2.0));
        move_by(&mut p, &[v], s(-10.0));
        assert_eq!(video_event(&p, v).unwrap().start, Time::ZERO, "jamais avant 0");
        let right = split(&mut p, a, s(1.0));
        assert_eq!(right.len(), 2, "la coupe s'applique au groupe");
        assert_eq!(span(&p, right[0]).unwrap().2, span(&p, right[1]).unwrap().2, "les parties droites forment un nouveau groupe");
        assert_ne!(span(&p, right[0]).unwrap().2, Some(g));
        assert_eq!(audio_event(&p, right[1]).unwrap().take_offset, s(1.0));
    }

    #[test]
    fn trim_start_keeps_content_in_place() {
        let (mut p, rt, clock, _) = project();
        let id = place_media(&mut p, &rt, clock, s(1.0), 0, 0)[0];
        video_event_mut(&mut p, id).unwrap().velocity = Some(Envelope::ramp(s(0.0), 0.5, s(4.0), 2.0, Curve::Smooth));
        let before = render_at(&p, &rt, s(3.2), Quality::FULL);
        trim_start(&mut p, id, s(2.0), s(0.1));
        let e = video_event(&p, id).unwrap();
        assert_eq!((e.start, e.end()), (s(2.0), s(6.0)));
        let after = render_at(&p, &rt, s(3.2), Quality::FULL);
        let err = before.pixels().iter().zip(after.pixels()).fold(0.0f32, |m, (x, y)| m.max((x.r - y.r).abs()));
        assert!(err < 0.02, "{err}");
        trim_end(&mut p, id, s(1.0), s(0.1));
        assert_eq!(video_event(&p, id).unwrap().length, s(0.1), "durée minimale respectée");
    }

    #[test]
    fn ctrl_drag_changes_the_playback_rate() {
        let (mut p, rt, clock, _) = project();
        let id = place_media(&mut p, &rt, clock, s(0.0), 0, 0)[0];
        stretch_end(&mut p, id, s(10.0), s(0.1));
        let e = video_event(&p, id).unwrap();
        assert!((e.playback_rate - 0.5).abs() < 1e-9 && e.length == s(10.0));
        stretch_end(&mut p, id, s(0.01), s(0.1));
        let e = video_event(&p, id).unwrap();
        assert_eq!(e.playback_rate, MAX_RATE);
        assert!((e.length.seconds() - 0.25).abs() < 1e-6, "la durée suit la borne de débit");
    }

    #[test]
    fn delete_and_keys() {
        let (mut p, rt, clock, _) = project();
        let ids = place_media(&mut p, &rt, clock, s(0.0), 0, 0);
        delete(&mut p, &ids);
        assert!(p.video_tracks[0].events.is_empty());
        let mut env = Envelope::ramp(s(0.0), 0.0f32, s(2.0), 1.0, Curve::Linear);
        add_key_keeping_value(&mut env, s(1.0));
        assert_eq!(env.keys().len(), 3);
        assert_eq!(env.value_at(s(1.0)), 0.5);
    }
    /// Piste vidéo `track` faite d'événements aux intervalles donnés (en secondes).
    fn strip(p: &mut Project, rt: &Runtime, clock: Id, track: usize, spans: &[(f64, f64)]) -> Vec<Id> {
        spans
            .iter()
            .map(|(a, b)| {
                let id = place_media(p, rt, clock, s(*a), track, 0)[0];
                video_event_mut(p, id).unwrap().length = s(b - a);
                id
            })
            .collect()
    }

    fn spans_of(p: &Project, track: usize) -> Vec<(f64, f64)> {
        p.video_tracks[track].events.iter().map(|e| (e.start.seconds(), e.end().seconds())).collect()
    }

    #[test]
    fn ripple_delete_closes_the_gap_without_pulling_anything_before_it() {
        let (mut p, rt, clock, _) = project();
        let ids = strip(&mut p, &rt, clock, 0, &[(0.0, 2.0), (2.0, 5.0), (6.0, 8.0)]);
        strip(&mut p, &rt, clock, 1, &[(3.0, 4.0)]);
        p.markers.push(Marker { time: s(7.0), label: "fin".into() });
        p.video_tracks[0].opacity = Envelope::from_keys([Keyframe::at(0.0, 1.0, Curve::Linear), Keyframe::at(3.0, 0.2, Curve::Linear), Keyframe::at(7.0, 0.5, Curve::Linear)]);

        // Sans ondulation : un trou.
        let mut off = p.clone();
        delete_ripple(&mut off, &[ids[1]], Ripple::Off);
        assert_eq!(spans_of(&off, 0), [(0.0, 2.0), (6.0, 8.0)]);

        // Pistes concernées : la suite de la piste recule des 3 s retirées ; l'autre piste et le
        // repère ne bougent pas ; le point d'enveloppe dans la partie retirée disparaît.
        let mut tracks = p.clone();
        delete_ripple(&mut tracks, &[ids[1]], Ripple::Tracks);
        assert_eq!(spans_of(&tracks, 0), [(0.0, 2.0), (3.0, 5.0)]);
        assert_eq!(spans_of(&tracks, 1), [(3.0, 4.0)]);
        assert_eq!(tracks.markers[0].time, s(7.0));
        let keys: Vec<f64> = tracks.video_tracks[0].opacity.keys().iter().map(|k| k.time.seconds()).collect();
        assert_eq!(keys, [0.0, 4.0]);

        // Toutes les pistes : l'événement de la piste 2 commence dans le trou, 1 s après son
        // début ; tout ne recule donc que d'1 s (rien ne passe avant le trou).
        let mut all = p.clone();
        delete_ripple(&mut all, &[ids[1]], Ripple::All);
        assert_eq!(spans_of(&all, 0), [(0.0, 2.0), (5.0, 7.0)]);
        assert_eq!(spans_of(&all, 1), [(2.0, 3.0)]);
        assert_eq!(all.markers[0].time, s(6.0));
    }

    #[test]
    fn ripple_trims_keep_what_follows_attached() {
        let (mut p, rt, clock, _) = project();
        let ids = strip(&mut p, &rt, clock, 0, &[(0.0, 2.0), (2.0, 5.0), (6.0, 8.0)]);
        // Fin raccourcie d'1 s : la suite recule d'1 s.
        let mut end = p.clone();
        trim_end_ripple(&mut end, ids[1], s(4.0), s(0.1), false, Ripple::Tracks);
        assert_eq!(spans_of(&end, 0), [(0.0, 2.0), (2.0, 4.0), (5.0, 7.0)]);
        // Rallongée : la suite avance d'autant.
        let mut longer = p.clone();
        trim_end_ripple(&mut longer, ids[1], s(5.5), s(0.1), false, Ripple::Tracks);
        assert_eq!(spans_of(&longer, 0), [(0.0, 2.0), (2.0, 5.5), (6.5, 8.5)]);
        // Début rogné d'1 s : l'événement reste à 2 s, son contenu commence 1 s plus loin.
        let mut start = p.clone();
        let offset0 = video_event(&p, ids[1]).unwrap().take_offset;
        trim_start_ripple(&mut start, ids[1], s(3.0), s(0.1), Ripple::Tracks);
        assert_eq!(spans_of(&start, 0), [(0.0, 2.0), (2.0, 4.0), (5.0, 7.0)]);
        assert!(video_event(&start, ids[1]).unwrap().take_offset > offset0, "le contenu est rogné au début");
        // Sans ondulation, les rognages restent locaux.
        let mut plain = p.clone();
        trim_start_ripple(&mut plain, ids[1], s(3.0), s(0.1), Ripple::Off);
        assert_eq!(spans_of(&plain, 0), [(0.0, 2.0), (3.0, 5.0), (6.0, 8.0)]);
    }

    #[test]
    fn ripple_move_and_insert_carry_the_rest_along() {
        let (mut p, rt, clock, _) = project();
        let ids = strip(&mut p, &rt, clock, 0, &[(0.0, 2.0), (2.0, 5.0), (6.0, 8.0)]);
        let mut moved = p.clone();
        move_ripple(&mut moved, &[ids[1]], s(1.0), Ripple::Tracks);
        assert_eq!(spans_of(&moved, 0), [(0.0, 2.0), (3.0, 6.0), (7.0, 9.0)]);
        // Vers la gauche, la suite suit, sans passer avant 0.
        let mut left = p.clone();
        move_ripple(&mut left, &[ids[2]], s(-10.0), Ripple::Tracks);
        assert_eq!(spans_of(&left, 0), [(0.0, 2.0), (0.0, 2.0), (2.0, 5.0)]);

        // Insertion à 3 s d'un média de 5 s : l'événement à cheval est coupé, la suite recule.
        let mut ins = p.clone();
        let created = place_media(&mut ins, &rt, clock, s(3.0), 0, 0);
        insert_ripple(&mut ins, &created, s(3.0), Ripple::Tracks);
        assert_eq!(spans_of(&ins, 0), [(0.0, 2.0), (2.0, 3.0), (3.0, 8.0), (8.0, 10.0), (11.0, 13.0)]);
        // Sans ondulation, rien d'autre ne bouge.
        let mut plain = p.clone();
        let created = place_media(&mut plain, &rt, clock, s(3.0), 0, 0);
        insert_ripple(&mut plain, &created, s(3.0), Ripple::Off);
        assert_eq!(plain.video_tracks[0].events.len(), 4);
    }
}
