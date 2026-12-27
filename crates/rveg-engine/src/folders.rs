//! Folders of tracks: those of an intro, of the music, of a camera, put away under one line of the
//! timeline.
//!
//! A track says which folder it is in; the folder has a name. Whether it is closed is a matter of
//! view ([`crate::document::View::closed`]): it is no step of the history. The tracks of a folder
//! follow one another. It can hold both kinds: it then has a line above its pictures and
//! one above its sounds, which open, close and mute together.
//!
//! Nothing here changes what is seen and heard but the order of the tracks, when some are moved, and
//! the mute and solo buttons of a folder, which press those of its tracks.

use std::collections::HashSet;

use rveg_core::tr;

use crate::edit::Kind;
use crate::model::{AudioTrack, Folder, Id, Project, VideoTrack};

/// What the tracks of both kinds have in common.
pub trait Lane {
    fn id(&self) -> Id;
    fn folder(&self) -> Option<Id>;
    fn set_folder(&mut self, folder: Option<Id>);
    fn muted(&mut self) -> &mut bool;
    fn solo(&mut self) -> &mut bool;
}

macro_rules! lane {
    ($track:ty) => {
        impl Lane for $track {
            fn id(&self) -> Id {
                self.id
            }
            fn folder(&self) -> Option<Id> {
                self.folder
            }
            fn set_folder(&mut self, folder: Option<Id>) {
                self.folder = folder;
            }
            fn muted(&mut self) -> &mut bool {
                &mut self.muted
            }
            fn solo(&mut self) -> &mut bool {
                &mut self.solo
            }
        }
    };
}
lane!(VideoTrack);
lane!(AudioTrack);

pub fn get(p: &Project, folder: Id) -> Option<&Folder> {
    p.folders.iter().find(|f| f.id == folder)
}

pub fn get_mut(p: &mut Project, folder: Id) -> Option<&mut Folder> {
    p.folders.iter_mut().find(|f| f.id == folder)
}

/// The tracks of a kind, from top to bottom: their numbers and those of their folders.
pub fn lanes(p: &Project, kind: Kind) -> Vec<(Id, Option<Id>)> {
    match kind {
        Kind::Video => p.video_tracks.iter().map(|t| (t.id, t.folder)).collect(),
        Kind::Audio => p.audio_tracks.iter().map(|t| (t.id, t.folder)).collect(),
    }
}

/// The tracks of a folder, those of the pictures first.
pub fn tracks(p: &Project, folder: Id) -> Vec<Id> {
    [Kind::Video, Kind::Audio].into_iter().flat_map(|k| lanes(p, k)).filter(|(_, f)| *f == Some(folder)).map(|(id, _)| id).collect()
}

/// The folder of a track.
pub fn of(p: &Project, track: Id) -> Option<Id> {
    [Kind::Video, Kind::Audio].into_iter().flat_map(|k| lanes(p, k)).find(|(id, _)| *id == track)?.1
}

/// A name for a new folder that none has.
pub fn free_name(p: &Project) -> String {
    let taken: HashSet<&str> = p.folders.iter().map(|f| f.name.as_str()).collect();
    (p.folders.len() + 1..).map(|n| tr!("Folder {n}", n = n)).find(|name| !taken.contains(name.as_str())).unwrap_or_default()
}

/// The tracks `ids` go to a new folder, where the first of them is (the first of each kind). Returns
/// it. `None`: none of them exists.
pub fn make(p: &mut Project, ids: &[Id], name: &str) -> Option<Id> {
    let there: HashSet<Id> = [Kind::Video, Kind::Audio].into_iter().flat_map(|k| lanes(p, k)).map(|(id, _)| id).filter(|id| ids.contains(id)).collect();
    if there.is_empty() {
        return None;
    }
    let folder = p.new_id();
    p.folders.push(Folder { id: folder, name: name.to_owned(), muted_before: Vec::new() });
    for kind in [Kind::Video, Kind::Audio] {
        let all = lanes(p, kind);
        let Some(first) = all.iter().position(|(id, _)| there.contains(id)) else { continue };
        // Out of the folder it was in, if some of that one stay on both sides.
        let mut at = first;
        if let Some(old) = all[first].1 {
            let stays = |(id, f): &(Id, Option<Id>)| *f == Some(old) && !there.contains(id);
            if all[..first].iter().any(stays) && all[first..].iter().any(stays) {
                at = all.iter().rposition(|(_, f)| *f == Some(old)).map_or(first, |i| i + 1);
            }
        }
        move_tracks(p, ids, kind, at, Some(folder));
    }
    tidy(p);
    Some(folder)
}

/// Moves the tracks `ids` of a kind, in their order, before the one that is number `at` (their
/// count: after the last), into `folder` or out of any.
pub fn move_tracks(p: &mut Project, ids: &[Id], kind: Kind, at: usize, folder: Option<Id>) {
    fn go<T: Lane>(tracks: &mut Vec<T>, ids: &[Id], at: usize, folder: Option<Id>) {
        let before = tracks.iter().take(at).filter(|t| !ids.contains(&t.id())).count();
        let (mut moved, mut stay): (Vec<T>, Vec<T>) = std::mem::take(tracks).into_iter().partition(|t| ids.contains(&t.id()));
        moved.iter_mut().for_each(|t| t.set_folder(folder));
        stay.splice(before..before, moved);
        *tracks = stay;
    }
    match kind {
        Kind::Video => go(&mut p.video_tracks, ids, at, folder),
        Kind::Audio => go(&mut p.audio_tracks, ids, at, folder),
    }
}

/// The tracks `ids` join a folder that exists, after those it has of their kind.
pub fn join(p: &mut Project, ids: &[Id], folder: Id) {
    for kind in [Kind::Video, Kind::Audio] {
        let all = lanes(p, kind);
        let coming: Vec<Id> = all.iter().filter(|(id, f)| ids.contains(id) && *f != Some(folder)).map(|(id, _)| *id).collect();
        let Some(first) = all.iter().position(|(id, _)| coming.contains(id)) else { continue };
        let at = all.iter().rposition(|(_, f)| *f == Some(folder)).map_or(first, |i| i + 1);
        move_tracks(p, &coming, kind, at, Some(folder));
    }
    tidy(p);
}

/// The tracks `ids` leave their folders, just below them.
pub fn leave(p: &mut Project, ids: &[Id]) {
    for kind in [Kind::Video, Kind::Audio] {
        // From the last one: each goes just below its folder, and they keep their order.
        for (id, folder) in lanes(p, kind).into_iter().rev().filter(|(id, f)| ids.contains(id) && f.is_some()) {
            let at = lanes(p, kind).iter().rposition(|(_, f)| *f == folder).map_or(0, |i| i + 1);
            move_tracks(p, &[id], kind, at, None);
        }
    }
    tidy(p);
}

/// The folder goes, its tracks stay.
pub fn dissolve(p: &mut Project, folder: Id) {
    p.folders.retain(|f| f.id != folder);
    tidy(p);
}

fn each(p: &mut Project, folder: Id, mut change: impl FnMut(&mut dyn Lane)) {
    p.video_tracks.iter_mut().filter(|t| t.folder == Some(folder)).for_each(|t| change(t));
    p.audio_tracks.iter_mut().filter(|t| t.folder == Some(folder)).for_each(|t| change(t));
}

/// Whether all its tracks are muted; whether all are soloed.
pub fn state(p: &Project, folder: Id) -> (bool, bool) {
    let video = p.video_tracks.iter().filter(|t| t.folder == Some(folder)).map(|t| (t.muted, t.solo));
    video.chain(p.audio_tracks.iter().filter(|t| t.folder == Some(folder)).map(|t| (t.muted, t.solo))).fold((true, true), |(m, s), t| (m && t.0, s && t.1))
}

/// The M button of a folder: silences and hides all its tracks; pressed again, those that were
/// muted before stay so.
pub fn toggle_mute(p: &mut Project, folder: Id) {
    let (muted, _) = state(p, folder);
    let mut before = Vec::new();
    let kept = get(p, folder).map(|f| f.muted_before.clone()).unwrap_or_default();
    // All of them, one by one: they all play again.
    let kept = if kept.len() == tracks(p, folder).len() { Vec::new() } else { kept };
    each(p, folder, |t| {
        let id = t.id();
        let m = t.muted();
        if muted {
            *m = kept.contains(&id);
        } else {
            before.extend(m.then_some(id));
            *m = true;
        }
    });
    if let Some(f) = get_mut(p, folder) {
        f.muted_before = before;
    }
}

/// The S button of a folder: only its tracks play.
pub fn toggle_solo(p: &mut Project, folder: Id) {
    let (_, solo) = state(p, folder);
    each(p, folder, |t| *t.solo() = !solo);
}

/// Folders of tracks that follow one another, without any that is empty. A track that comes between
/// two of the same folder is in it; one that is away from the others is not. Returns how many things
/// changed.
pub(crate) fn tidy(p: &mut Project) -> usize {
    fn along<T: Lane>(tracks: &mut [T], known: &HashSet<Id>) -> usize {
        let mut n = 0;
        let mut set = |t: &mut T, f: Option<Id>| {
            t.set_folder(f);
            n += 1;
        };
        tracks.iter_mut().filter(|t| t.folder().is_some_and(|f| !known.contains(&f))).for_each(|t| set(t, None));
        // A newcomer with no folder, right in the middle of one.
        for i in 1..tracks.len().saturating_sub(1) {
            let above = tracks[i - 1].folder();
            if tracks[i].folder().is_none() && above.is_some() && tracks[i + 1..].iter().find(|t| t.folder().is_some()).is_some_and(|t| t.folder() == above) {
                set(&mut tracks[i], above);
            }
        }
        let mut done: HashSet<Id> = HashSet::new();
        let mut last = None;
        for t in tracks.iter_mut() {
            let now = t.folder();
            if now != last {
                done.extend(last);
                last = now;
            }
            if now.is_some_and(|f| done.contains(&f)) {
                set(t, None);
                last = None;
            }
        }
        n
    }
    if p.folders.is_empty() && p.video_tracks.iter().all(|t| t.folder.is_none()) && p.audio_tracks.iter().all(|t| t.folder.is_none()) {
        return 0;
    }
    let mut known = HashSet::new();
    let before = p.folders.len();
    p.folders.retain(|f| known.insert(f.id));
    let n = along(&mut p.video_tracks, &known) + along(&mut p.audio_tracks, &known);
    let used: HashSet<Id> = p.video_tracks.iter().filter_map(|t| t.folder).chain(p.audio_tracks.iter().filter_map(|t| t.folder)).collect();
    p.folders.retain(|f| used.contains(&f.id));
    n + before - p.folders.len()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::ProjectSettings;

    /// Five tracks of pictures, two of sound: their numbers.
    fn project() -> (Project, Vec<Id>, Vec<Id>) {
        let mut p = Project::new(ProjectSettings::default());
        let video = (0..5).map(|n| p.add_video_track(&format!("V{n}")).id).collect();
        let audio = (0..2).map(|n| p.add_audio_track(&format!("A{n}")).id).collect();
        (p, video, audio)
    }

    fn drawn(p: &Project) -> String {
        let name = |f: Option<Id>| f.and_then(|f| get(p, f)).map_or(String::new(), |f| format!("/{}", f.name));
        let v = p.video_tracks.iter().map(|t| format!("{}{}", t.name, name(t.folder)));
        v.chain(p.audio_tracks.iter().map(|t| format!("{}{}", t.name, name(t.folder)))).collect::<Vec<_>>().join(" ")
    }

    #[test]
    fn tracks_go_in_a_folder_and_out() {
        let (mut p, v, a) = project();
        let f = make(&mut p, &[v[3], v[1], a[1]], "Intro").unwrap();
        assert_eq!(drawn(&p), "V0 V1/Intro V3/Intro V2 V4 A0 A1/Intro");
        assert_eq!(tracks(&p, f), [v[1], v[3], a[1]]);
        join(&mut p, &[v[4]], f);
        assert_eq!(drawn(&p), "V0 V1/Intro V3/Intro V4/Intro V2 A0 A1/Intro");
        leave(&mut p, &[v[1], v[3]]);
        assert_eq!(drawn(&p), "V0 V4/Intro V1 V3 V2 A0 A1/Intro");
        // Taken from the middle of a folder, for another one.
        join(&mut p, &[v[1], v[3]], f);
        let g = make(&mut p, &[v[1]], "Two").unwrap();
        assert_eq!(drawn(&p), "V0 V4/Intro V3/Intro V1/Two V2 A0 A1/Intro");
        dissolve(&mut p, f);
        assert_eq!(drawn(&p), "V0 V4 V3 V1/Two V2 A0 A1");
        assert_eq!(p.folders.len(), 1);
        leave(&mut p, &[v[1]]);
        assert!(p.folders.is_empty(), "an empty folder goes");
        assert_eq!((make(&mut p, &[Id(999)], "?"), get(&p, g)), (None, None));
    }

    #[test]
    fn moved_tracks_stay_in_order() {
        let (mut p, v, _) = project();
        move_tracks(&mut p, &[v[0], v[3]], Kind::Video, 3, None);
        assert_eq!(drawn(&p), "V1 V2 V0 V3 V4 A0 A1");
        move_tracks(&mut p, &[v[4]], Kind::Video, 0, None);
        assert_eq!(drawn(&p), "V4 V1 V2 V0 V3 A0 A1");
        move_tracks(&mut p, &[v[4]], Kind::Video, 5, None);
        assert_eq!(drawn(&p), "V1 V2 V0 V3 V4 A0 A1");
        move_tracks(&mut p, &[v[1]], Kind::Video, 99, None);
        assert_eq!(drawn(&p), "V2 V0 V3 V4 V1 A0 A1");
    }

    #[test]
    fn a_folder_is_one_piece() {
        let (mut p, v, _) = project();
        let f = make(&mut p, &[v[1], v[2]], "F").unwrap();
        assert_eq!(tidy(&mut p), 0);
        // A new track in the middle of it is in it; one of its own gone further is not.
        let new = p.new_id();
        p.video_tracks.insert(2, VideoTrack::new(new, "New"));
        assert_eq!(tidy(&mut p), 1);
        assert_eq!(drawn(&p), "V0 V1/F New/F V2/F V3 V4 A0 A1");
        // Another folder between two parts of it: the second one is out.
        p.video_tracks.swap(3, 5);
        p.video_tracks[3].folder = None;
        let g = p.new_id();
        p.folders.push(Folder { id: g, name: "G".into(), muted_before: Vec::new() });
        p.video_tracks[4].folder = Some(g);
        assert_eq!(tidy(&mut p), 1);
        assert_eq!(drawn(&p), "V0 V1/F New/F V4 V3/G V2 A0 A1");
        p.video_tracks[5].folder = Some(Id(12_345));
        assert_eq!(tidy(&mut p), 1);
        assert_eq!((tracks(&p, f).len(), tracks(&p, g).len()), (2, 1));
    }

    #[test]
    fn muting_a_folder_remembers_what_was_muted() {
        let (mut p, v, a) = project();
        let f = make(&mut p, &[v[0], v[1], a[0]], "F").unwrap();
        p.video_tracks[1].muted = true;
        toggle_mute(&mut p, f);
        assert_eq!(state(&p, f), (true, false));
        toggle_mute(&mut p, f);
        assert_eq!(p.video_tracks.iter().map(|t| t.muted).collect::<Vec<_>>(), [false, true, false, false, false]);
        assert!(!p.audio_tracks[0].muted);
        // Muted one by one: the folder makes them all play.
        p.video_tracks[0].muted = true;
        p.audio_tracks[0].muted = true;
        toggle_mute(&mut p, f);
        assert_eq!(p.video_tracks.iter().filter(|t| t.muted).count() + p.audio_tracks.iter().filter(|t| t.muted).count(), 0);
        toggle_solo(&mut p, f);
        assert_eq!(state(&p, f), (false, true));
        toggle_solo(&mut p, f);
        assert_eq!(state(&p, f), (false, false));
    }
}
