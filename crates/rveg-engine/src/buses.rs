//! Buses: audio tracks that sound together. All the voices, or all the sounds of the game, go through one
//! volume, one pan and the same effects before they reach the master bus.
//!
//! A track says which bus it goes to; without one, it goes straight to the master bus. A bus has the time of
//! the project, as a track does. A track is heard when neither it nor its bus is muted, and, as soon as
//! something is soloed, when one of the two is.

use std::collections::HashSet;

use rveg_core::{Envelope, tr};

use crate::model::{AudioTrack, Bus, Id, Project};

/// The bus of a track. `None`: the master bus.
pub fn of<'a>(buses: &'a [Bus], track: &AudioTrack) -> Option<&'a Bus> {
    buses.iter().find(|b| Some(b.id) == track.bus)
}

/// Whether a track is heard, among those of a timeline.
pub fn heard<'a>(tracks: &[AudioTrack], buses: &'a [Bus]) -> impl Fn(&AudioTrack) -> bool + use<'a> {
    let some = tracks.iter().any(|t| t.solo) || buses.iter().any(|b| b.solo);
    move |t| {
        let bus = of(buses, t);
        !t.muted && !bus.is_some_and(|b| b.muted) && (!some || t.solo || bus.is_some_and(|b| b.solo))
    }
}

impl Project {
    /// Whether an audio track of the timeline that is open is heard.
    pub fn heard(&self) -> impl Fn(&AudioTrack) -> bool + '_ {
        heard(&self.audio_tracks, &self.buses)
    }

    pub fn bus(&self, id: Id) -> Option<&Bus> {
        self.buses.iter().find(|b| b.id == id)
    }

    pub fn bus_mut(&mut self, id: Id) -> Option<&mut Bus> {
        self.buses.iter_mut().find(|b| b.id == id)
    }
}

fn is(e: &Envelope<f32>, value: f32) -> bool {
    e.is_constant() && e.keys()[0].value == value
}

/// A bus that changes nothing of what goes through it.
pub fn is_plain(b: &Bus) -> bool {
    b.fx.is_empty() && is(&b.volume_db, 0.0) && is(&b.pan, 0.0) && !b.muted && !b.solo && !b.duck.as_ref().is_some_and(|d| d.on)
}

/// The tracks that go to a bus.
pub fn tracks(p: &Project, bus: Id) -> Vec<Id> {
    p.audio_tracks.iter().filter(|t| t.bus == Some(bus)).map(|t| t.id).collect()
}

/// A name for a new bus that the tracks `ids` go to: that of their folder if they are all in the same one,
/// otherwise a number. None has it yet.
pub fn free_name(p: &Project, ids: &[Id]) -> String {
    let taken: HashSet<&str> = p.buses.iter().map(|b| b.name.as_str()).collect();
    let mut folders = p.audio_tracks.iter().filter(|t| ids.contains(&t.id)).map(|t| t.folder);
    let folder = folders.next().flatten().filter(|f| folders.all(|o| o == Some(*f)));
    let name = folder.and_then(|id| crate::folders::get(p, id)).map(|f| f.name.clone());
    if let Some(name) = name.filter(|n| !n.is_empty() && !taken.contains(n.as_str())) {
        return name;
    }
    (p.buses.len() + 1..).map(|n| tr!("Bus {n}", n = n)).find(|name| !taken.contains(name.as_str())).unwrap_or_default()
}

/// A new bus after the others, which the audio tracks among `ids` go to. Returns it.
pub fn make(p: &mut Project, ids: &[Id], name: &str) -> Id {
    let id = p.new_id();
    p.buses.push(Bus::new(id, name));
    send(p, ids, Some(id));
    id
}

/// The audio tracks among `ids` go to this bus; `None`, or a bus that is not there: to the master bus.
pub fn send(p: &mut Project, ids: &[Id], bus: Option<Id>) {
    let bus = bus.filter(|id| p.bus(*id).is_some());
    p.audio_tracks.iter_mut().filter(|t| ids.contains(&t.id)).for_each(|t| t.bus = bus);
}

/// The bus goes, its tracks stay: they go to the master bus.
pub fn remove(p: &mut Project, bus: Id) {
    p.buses.retain(|b| b.id != bus);
    tidy(p);
}

/// Each bus once, and no track that goes to one that is not there. Returns how many things changed.
pub(crate) fn tidy(p: &mut Project) -> usize {
    let mut known = HashSet::new();
    let before = p.buses.len();
    p.buses.retain(|b| known.insert(b.id));
    let mut n = before - p.buses.len();
    for t in p.audio_tracks.iter_mut().filter(|t| t.bus.is_some_and(|b| !known.contains(&b))) {
        t.bus = None;
        n += 1;
    }
    n
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::ProjectSettings;

    fn three() -> (Project, [Id; 3]) {
        let mut p = Project::new(ProjectSettings::default());
        let ids = ["Mic", "Friend", "Music"].map(|n| p.add_audio_track(n).id);
        (p, ids)
    }

    #[test]
    fn a_track_is_heard_with_its_bus() {
        let (mut p, [mic, friend, music]) = three();
        let voices = make(&mut p, &[mic, friend], "Voices");
        let heard = |p: &Project| p.audio_tracks.iter().map(p.heard()).collect::<Vec<_>>();
        assert_eq!(tracks(&p, voices), [mic, friend]);
        assert_eq!(heard(&p), [true, true, true]);
        p.bus_mut(voices).unwrap().muted = true;
        assert_eq!(heard(&p), [false, false, true]);
        // Soloed as well: muted all the same, as a track is.
        p.bus_mut(voices).unwrap().solo = true;
        assert_eq!(heard(&p), [false, false, false]);
        p.bus_mut(voices).unwrap().muted = false;
        assert_eq!(heard(&p), [true, true, false]);
        // A track soloed beside it: with it.
        p.audio_tracks[2].solo = true;
        assert_eq!(heard(&p), [true, true, true]);
        p.bus_mut(voices).unwrap().solo = false;
        p.audio_tracks[0].solo = true;
        assert_eq!(heard(&p), [true, false, true]);
        p.audio_tracks[0].muted = true;
        assert_eq!(heard(&p), [false, false, true]);
        assert_eq!(p.audio_tracks[2].id, music);
    }

    #[test]
    fn tracks_go_from_one_bus_to_another_and_a_bus_that_goes_frees_them() {
        let (mut p, [mic, friend, music]) = three();
        let name = free_name(&p, &[mic]);
        let first = make(&mut p, &[mic, friend], &name);
        // Not that name again.
        let other = free_name(&p, &[mic]);
        assert!(!name.is_empty() && name != other);
        let second = make(&mut p, &[friend, music], &other);
        assert_eq!((tracks(&p, first), tracks(&p, second)), (vec![mic], vec![friend, music]));
        send(&mut p, &[mic], Some(second));
        send(&mut p, &[music], None);
        // One that is not there: the master bus.
        send(&mut p, &[friend], Some(Id(999)));
        assert_eq!((tracks(&p, first), tracks(&p, second)), (vec![], vec![mic]));
        remove(&mut p, second);
        assert_eq!((p.buses.len(), p.audio_tracks[0].bus), (1, None));
        assert_eq!(tidy(&mut p), 0);
    }

    #[test]
    fn the_bus_of_a_folder_has_its_name() {
        let (mut p, [mic, friend, music]) = three();
        crate::folders::make(&mut p, &[mic, friend], "People").unwrap();
        assert_eq!(free_name(&p, &[mic, friend]), "People");
        assert_ne!(free_name(&p, &[mic, friend, music]), "People");
        assert_ne!(free_name(&p, &[]), "People");
        make(&mut p, &[mic], "People");
        assert_ne!(free_name(&p, &[mic]), "People", "taken");
    }

    #[test]
    fn an_older_version_is_told_that_it_cannot_read_a_project_with_buses() {
        let (mut p, [mic, ..]) = three();
        let text = |p: &Project| crate::document::to_json(p);
        assert!(text(&p).contains("\"version\": 1") && !text(&p).contains("bus"));
        make(&mut p, &[mic], "Voices");
        assert!(text(&p).contains("\"version\": 6"));
        assert_eq!(crate::document::from_json(&text(&p)).unwrap(), p);
        // Damaged: read all the same.
        let odd = text(&p).replacen(&format!("\"bus\": {}", p.buses[0].id.0), "\"bus\": 4242", 1);
        assert_ne!(odd, text(&p));
        assert_eq!(crate::document::from_json(&odd).unwrap().audio_tracks[0].bus, None);
        // On another timeline too.
        crate::timelines::add(&mut p, "Other");
        let other = p.timelines[0].media;
        p.go_to(other);
        assert!(p.buses.is_empty() && text(&p).contains("\"version\": 6"));
    }

    #[test]
    fn a_bus_lost_or_there_twice_is_put_right() {
        let (mut p, [mic, friend, _]) = three();
        let bus = make(&mut p, &[mic], "Voices");
        p.buses.push(Bus::new(bus, "Again"));
        p.audio_tracks[1].bus = Some(Id(777));
        assert_eq!(tidy(&mut p), 2);
        assert_eq!((p.buses.len(), p.buses[0].name.as_str()), (1, "Voices"));
        assert_eq!((tracks(&p, bus), p.audio_tracks[1].bus, p.audio_tracks[1].id), (vec![mic], None, friend));
    }
}
