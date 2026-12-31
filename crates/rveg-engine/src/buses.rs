//! Buses: audio tracks that sound together. All the voices, or all the sounds of the game, go through one
//! volume, one pan and the same effects before they reach the master bus.
//!
//! A track says which bus it goes to; without one, it goes straight to the master bus. A bus goes to another
//! one in the same way. Besides, a bus may get a part of any of them ([`Sent`]): one reverb for all the voices,
//! each with as much of it as one likes. No sound ever comes back to where it was ([`can_go`]). A bus has the
//! time of the project, as a track does.
//!
//! **What is heard** ([`playing`]): what is muted lets nothing in and nothing out. As soon as something is
//! soloed, a sound is heard only on the ways to the master bus where something is: a voice alone keeps its
//! reverb, without that of the others, and a reverb alone is heard without the voices themselves.

use std::collections::HashSet;

use rveg_core::{Envelope, tr};

use crate::model::{AudioTrack, Bus, Id, Project, Sent};

/// How much a bus gets of what is first sent to it (dB): a reverb that one hears without drowning in it.
pub const FIRST_DB: f32 = -12.0;

/// The bus of a track. `None`: the master bus.
pub fn of<'a>(buses: &'a [Bus], track: &AudioTrack) -> Option<&'a Bus> {
    buses.iter().find(|b| Some(b.id) == track.bus)
}

/// The buses that a sound goes through one after the other up to the master bus, from the bus `first`.
pub fn path(buses: &[Bus], first: Option<Id>) -> impl Iterator<Item = &Bus> {
    let (mut next, mut left) = (first, buses.len());
    std::iter::from_fn(move || {
        let bus = buses.iter().find(|b| Some(b.id) == next).filter(|_| left > 0)?;
        (next, left) = (bus.bus, left - 1);
        Some(bus)
    })
}

/// From where to where the sound of the buses goes, what is sent and off included.
fn links(buses: &[Bus]) -> Vec<(Id, Id)> {
    let known = |id: &Id| buses.iter().any(|b| b.id == *id);
    buses.iter().flat_map(|b| b.bus.into_iter().chain(b.sends.iter().map(|s| s.to)).filter(known).map(|to| (b.id, to))).collect()
}

/// Whether one gets from `from` to `to` by these ways, `from` itself included.
fn leads(links: &[(Id, Id)], from: Id, to: Id) -> bool {
    let (mut todo, mut seen) = (vec![from], HashSet::new());
    while let Some(id) = todo.pop() {
        if id == to {
            return true;
        }
        if seen.insert(id) {
            todo.extend(links.iter().filter(|l| l.0 == id).map(|l| l.1));
        }
    }
    false
}

/// Whether the track or the bus `from` can go, or be sent, to the bus `to`: its sound must not come back to it.
pub fn can_go(buses: &[Bus], from: Id, to: Id) -> bool {
    !leads(&links(buses), to, from)
}

/// One of the ways that sounds go.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub(crate) struct Way {
    /// The track or the bus it leaves: its place among the tracks, then the buses after them.
    pub from: usize,
    /// The bus it reaches; `None`: the master bus.
    pub to: Option<usize>,
    /// Which of its sends it is; `None`: where all of it goes.
    pub sent: Option<usize>,
}

/// The ways between tracks and buses, heard or not, but for the sends that are off. None goes round in circles.
fn ways(tracks: &[AudioTrack], buses: &[Bus]) -> Vec<Way> {
    let place = |id: Id| buses.iter().position(|b| b.id == id);
    let on = |sends: &[Sent]| sends.iter().enumerate().filter(|(_, s)| !s.off).filter_map(|(i, s)| Some((i, place(s.to)?))).collect::<Vec<_>>();
    let mut all = Vec::with_capacity(tracks.len() + buses.len());
    for (from, t) in tracks.iter().enumerate() {
        all.push(Way { from, to: t.bus.and_then(place), sent: None });
        all.extend(on(&t.sends).into_iter().map(|(i, to)| Way { from, to: Some(to), sent: Some(i) }));
    }
    let mut known: Vec<(Id, Id)> = Vec::new();
    for (i, b) in buses.iter().enumerate() {
        let from = tracks.len() + i;
        let mut open = |to: usize| {
            let free = !leads(&known, buses[to].id, b.id);
            known.extend(free.then_some((b.id, buses[to].id)));
            free
        };
        all.push(Way { from, to: b.bus.and_then(place).filter(|to| open(*to)), sent: None });
        all.extend(on(&b.sends).into_iter().filter(|(_, to)| open(*to)).map(|(i, to)| Way { from, to: Some(to), sent: Some(i) }));
    }
    all
}

/// The ways on which something may be heard at the end of all: tracks first, in their order.
pub(crate) fn playing(tracks: &[AudioTrack], buses: &[Bus]) -> Vec<Way> {
    let mut all = ways(tracks, buses);
    let flags = |track: fn(&AudioTrack) -> bool, bus: fn(&Bus) -> bool| -> Vec<bool> { tracks.iter().map(track).chain(buses.iter().map(bus)).collect() };
    let (muted, solo) = (flags(|t| t.muted, |b| b.muted), flags(|t| t.solo, |b| b.solo));
    let end = |w: &Way| w.to.map(|b| tracks.len() + b);
    all.retain(|w| !muted[w.from] && !end(w).is_some_and(|b| muted[b]));
    // From one to the next, until nothing changes: there are few buses in a row.
    let spread = |ways: &[Way], on: &mut [bool], step: &dyn Fn(&Way, &[bool]) -> Option<usize>| {
        while ways.iter().fold(false, |more, w| match step(w, on) {
            Some(i) if !on[i] => {
                on[i] = true;
                true
            }
            _ => more,
        }) {}
    };
    if solo.iter().any(|s| *s) {
        // What gets something soloed, and what goes to something soloed.
        let (mut gets, mut goes) = (solo.clone(), solo);
        spread(&all, &mut gets, &|w, on| end(w).filter(|_| on[w.from]));
        spread(&all, &mut goes, &|w, on| end(w).filter(|b| on[*b]).map(|_| w.from));
        all.retain(|w| gets[w.from] || end(w).is_some_and(|b| goes[b]));
    }
    let mut out = vec![false; tracks.len() + buses.len()];
    spread(&all, &mut out, &|w, on| end(w).is_none_or(|b| on[b]).then_some(w.from));
    all.retain(|w| end(w).is_none_or(|b| out[b]));
    all
}

/// Of these ways, those that the sound of the tracks `only` takes: a reverb gives what it makes of them, and
/// nothing else.
pub(crate) fn taken(mut ways: Vec<Way>, tracks: &[AudioTrack], only: &[Id]) -> Vec<Way> {
    let mut on: HashSet<usize> = (0..tracks.len()).filter(|i| only.contains(&tracks[*i].id)).collect();
    loop {
        let more: Vec<usize> = ways.iter().filter(|w| on.contains(&w.from)).filter_map(|w| w.to).map(|b| tracks.len() + b).filter(|b| !on.contains(b)).collect();
        if more.is_empty() {
            break;
        }
        on.extend(more);
    }
    ways.retain(|w| on.contains(&w.from));
    ways
}

/// Whether a track is heard, among those of a timeline: where it goes, or somewhere it is sent.
pub fn heard(tracks: &[AudioTrack], buses: &[Bus]) -> impl Fn(&AudioTrack) -> bool + use<> {
    let mut all: Vec<Id> = playing(tracks, buses).iter().filter_map(|w| tracks.get(w.from)).map(|t| t.id).collect();
    all.sort_unstable();
    move |t| all.binary_search(&t.id).is_ok()
}

/// From where to where the sound of a timeline goes, what is off but for: to know when it changes.
pub(crate) fn routes(tracks: &[AudioTrack], buses: &[Bus]) -> Vec<(Id, Option<Id>)> {
    let id = |n: usize| tracks.get(n).map_or_else(|| buses[n - tracks.len()].id, |t| t.id);
    ways(tracks, buses).iter().map(|w| (id(w.from), w.to.map(|b| buses[b].id))).collect()
}

/// All that a bus gets something of, by these routes.
pub(crate) fn reaching(routes: &[(Id, Option<Id>)], bus: Id) -> HashSet<Id> {
    let (mut todo, mut seen) = (vec![bus], HashSet::new());
    while let Some(id) = todo.pop() {
        todo.extend(routes.iter().filter(|r| r.1 == Some(id)).map(|r| r.0).filter(|from| seen.insert(*from)));
    }
    seen
}

impl Project {
    /// Whether an audio track of the timeline that is open is heard.
    pub fn heard(&self) -> impl Fn(&AudioTrack) -> bool + use<> {
        heard(&self.audio_tracks, &self.buses)
    }

    /// The buses whose sound is heard: the others are muted, or something else is soloed.
    pub fn heard_buses(&self) -> HashSet<Id> {
        let n = self.audio_tracks.len();
        playing(&self.audio_tracks, &self.buses).iter().filter_map(|w| self.buses.get(w.from.checked_sub(n)?)).map(|b| b.id).collect()
    }

    pub fn bus(&self, id: Id) -> Option<&Bus> {
        self.buses.iter().find(|b| b.id == id)
    }

    pub fn bus_mut(&mut self, id: Id) -> Option<&mut Bus> {
        self.buses.iter_mut().find(|b| b.id == id)
    }

    /// What is sent of a track or a bus.
    pub fn sends(&self, id: Id) -> Option<&[Sent]> {
        self.audio_tracks.iter().find(|t| t.id == id).map(|t| &t.sends).or_else(|| self.bus(id).map(|b| &b.sends)).map(Vec::as_slice)
    }

    pub fn sends_mut(&mut self, id: Id) -> Option<&mut Vec<Sent>> {
        match self.audio_tracks.iter_mut().find(|t| t.id == id) {
            Some(t) => Some(&mut t.sends),
            None => self.buses.iter_mut().find(|b| b.id == id).map(|b| &mut b.sends),
        }
    }
}

fn is(e: &Envelope<f32>, value: f32) -> bool {
    e.is_constant() && e.keys()[0].value == value
}

/// A bus that changes nothing of what goes through it, and sends nothing elsewhere.
pub fn is_plain(b: &Bus) -> bool {
    b.fx.is_empty() && b.sends.is_empty() && is(&b.volume_db, 0.0) && is(&b.pan, 0.0) && b.around.does_nothing() && !b.muted && !b.solo && !b.duck.as_ref().is_some_and(|d| d.on)
}

/// Whether what a track, or a bus it goes through, sends besides is heard.
pub(crate) fn is_sent(tracks: &[AudioTrack], buses: &[Bus], track: &AudioTrack) -> bool {
    let own = |id: Id| id == track.id || path(buses, track.bus).any(|b| b.id == id);
    playing(tracks, buses).iter().any(|w| w.sent.is_some() && own(tracks.get(w.from).map_or_else(|| buses[w.from - tracks.len()].id, |t| t.id)))
}

/// The tracks that go to a bus.
pub fn tracks(p: &Project, bus: Id) -> Vec<Id> {
    p.audio_tracks.iter().filter(|t| t.bus == Some(bus)).map(|t| t.id).collect()
}

/// The buses that go to a bus.
pub fn inputs(p: &Project, bus: Id) -> Vec<Id> {
    p.buses.iter().filter(|b| b.bus == Some(bus)).map(|b| b.id).collect()
}

/// The tracks and buses that a bus gets a part of, besides those that go to it.
pub fn senders(p: &Project, bus: Id) -> Vec<Id> {
    let to = |sends: &[Sent]| sends.iter().any(|s| s.to == bus);
    p.audio_tracks.iter().filter(|t| to(&t.sends)).map(|t| t.id).chain(p.buses.iter().filter(|b| to(&b.sends)).map(|b| b.id)).collect()
}

/// A bus that only gets parts of what goes elsewhere: its effects are heard beside the sounds themselves.
pub fn is_aside(p: &Project, bus: Id) -> bool {
    tracks(p, bus).is_empty() && inputs(p, bus).is_empty() && !senders(p, bus).is_empty()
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

/// A new bus after the others, which the audio tracks and the buses among `ids` go to. Returns it.
pub fn make(p: &mut Project, ids: &[Id], name: &str) -> Id {
    let id = p.new_id();
    p.buses.push(Bus::new(id, name));
    route(p, ids, Some(id));
    id
}

/// The audio tracks and the buses among `ids` go to this bus; `None`, or a bus that is not there: to the master
/// bus. Those that cannot go there stay where they are. What they sent there besides stops: it gets all of them.
pub fn route(p: &mut Project, ids: &[Id], bus: Option<Id>) {
    let bus = bus.filter(|id| p.bus(*id).is_some());
    for id in ids {
        if bus.is_some_and(|to| !can_go(&p.buses, *id, to)) {
            continue;
        }
        if let Some(t) = p.audio_tracks.iter_mut().find(|t| t.id == *id) {
            t.bus = bus;
        } else if let Some(b) = p.bus_mut(*id) {
            b.bus = bus;
        }
        if let Some(sends) = p.sends_mut(*id) {
            sends.retain(|s| Some(s.to) != bus);
        }
    }
}

/// A part of the audio tracks and of the buses among `ids` goes to this bus besides. Not of those that go there, send
/// something there already, or cannot. Returns how many now do.
pub fn send(p: &mut Project, ids: &[Id], to: Id) -> usize {
    let mut n = 0;
    for id in ids.iter().filter(|_| p.bus(to).is_some()).copied().collect::<Vec<_>>() {
        let goes = p.audio_tracks.iter().find(|t| t.id == id).map(|t| t.bus).or_else(|| p.bus(id).map(|b| b.bus));
        if goes.is_none_or(|bus| bus == Some(to)) || !can_go(&p.buses, id, to) {
            continue;
        }
        if let Some(sends) = p.sends_mut(id).filter(|s| s.iter().all(|s| s.to != to)) {
            sends.push(Sent::new(to, FIRST_DB));
            n += 1;
        }
    }
    n
}

/// The bus `to` gets nothing more of the track or the bus `from`, but for what goes there.
pub fn unsend(p: &mut Project, from: Id, to: Id) {
    if let Some(sends) = p.sends_mut(from) {
        sends.retain(|s| s.to != to);
    }
}

/// The bus takes the place `at` among the others.
pub fn place(p: &mut Project, bus: Id, at: usize) {
    if let Some(i) = p.buses.iter().position(|b| b.id == bus) {
        let b = p.buses.remove(i);
        p.buses.insert(at.min(p.buses.len()), b);
    }
}

/// The bus goes, what came to it stays, and goes where it went. What was sent to it is no more.
pub fn remove(p: &mut Project, bus: Id) {
    let Some(next) = p.bus(bus).map(|b| b.bus) else { return };
    p.audio_tracks.iter_mut().map(|t| (&mut t.bus, &mut t.sends)).chain(p.buses.iter_mut().map(|b| (&mut b.bus, &mut b.sends))).filter(|(b, _)| **b == Some(bus)).for_each(|(b, sends)| {
        *b = next;
        sends.retain(|s| Some(s.to) != next);
    });
    p.buses.retain(|b| b.id != bus);
    tidy(p);
}

/// Each bus once, nothing that goes to one that is not there, twice to the same one, or round in circles. Returns
/// how many things changed.
pub(crate) fn tidy(p: &mut Project) -> usize {
    let mut known = HashSet::new();
    let before = p.buses.len();
    p.buses.retain(|b| known.insert(b.id));
    let mut n = before - p.buses.len();
    // Of a circle, the last of its ways is the one that goes.
    let mut links: Vec<(Id, Id)> = Vec::new();
    let tracks = p.audio_tracks.iter_mut().map(|t| (t.id, false, &mut t.bus, &mut t.sends));
    for (id, is_bus, bus, sends) in tracks.chain(p.buses.iter_mut().map(|b| (b.id, true, &mut b.bus, &mut b.sends))) {
        let mut open = |to: Id| {
            let free = known.contains(&to) && !(is_bus && leads(&links, to, id));
            links.extend((is_bus && free).then_some((id, to)));
            free
        };
        if bus.is_some_and(|to| !open(to)) {
            *bus = None;
            n += 1;
        }
        let (count, mut got): (_, HashSet<Id>) = (sends.len(), bus.iter().copied().collect());
        sends.retain(|s| got.insert(s.to) && open(s.to));
        n += count - sends.len();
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
        route(&mut p, &[mic], Some(second));
        route(&mut p, &[music], None);
        // One that is not there: the master bus.
        route(&mut p, &[friend], Some(Id(999)));
        assert_eq!((tracks(&p, first), tracks(&p, second)), (vec![], vec![mic]));
        remove(&mut p, second);
        assert_eq!((p.buses.len(), p.audio_tracks[0].bus), (1, None));
        assert_eq!(tidy(&mut p), 0);
    }

    #[test]
    fn a_bus_goes_to_another_and_nothing_goes_round_in_circles() {
        let (mut p, [mic, friend, music]) = three();
        let voices = make(&mut p, &[mic, friend], "Voices");
        let all = make(&mut p, &[voices, music], "All");
        let room = make(&mut p, &[], "Room");
        assert_eq!((p.bus(voices).unwrap().bus, tracks(&p, all), inputs(&p, all)), (Some(all), vec![music], vec![voices]));
        assert_eq!(path(&p.buses, p.audio_tracks[0].bus).map(|b| b.id).collect::<Vec<_>>(), [voices, all]);
        // Not to itself, nor to what goes to it, straight or through another; a send counts as well.
        assert!(!can_go(&p.buses, all, all) && !can_go(&p.buses, all, voices) && can_go(&p.buses, voices, room) && can_go(&p.buses, mic, all));
        assert_eq!(send(&mut p, &[voices, mic, mic, room], room), 2);
        assert!(!can_go(&p.buses, room, voices) && can_go(&p.buses, room, all));
        route(&mut p, &[all, room], Some(voices));
        assert_eq!((p.bus(all).unwrap().bus, p.bus(room).unwrap().bus), (None, None));
        assert_eq!(send(&mut p, &[all], voices), 0);
        // What gets all of it needs no part of it.
        assert_eq!(send(&mut p, &[mic], voices), 0);
        route(&mut p, &[mic], Some(room));
        assert!(p.audio_tracks[0].sends.is_empty() && p.audio_tracks[0].bus == Some(room));
        assert_eq!((senders(&p, room), is_aside(&p, room), tidy(&mut p)), (vec![voices], false, 0));
        // It goes: what came to it goes where it went, what was sent to it is no more.
        remove(&mut p, room);
        assert_eq!((p.audio_tracks[0].bus, p.bus(voices).unwrap().sends.len()), (None, 0));
        remove(&mut p, voices);
        assert_eq!((p.audio_tracks[1].bus, p.audio_tracks[2].bus), (Some(all), Some(all)));
        assert_eq!(music, p.audio_tracks[2].id);
    }

    #[test]
    fn soloed_a_voice_keeps_its_reverb_and_a_reverb_is_heard_alone() {
        let (mut p, [mic, friend, _]) = three();
        let voices = make(&mut p, &[mic, friend], "Voices");
        let room = make(&mut p, &[], "Room");
        send(&mut p, &[mic, friend], room);
        // From the track, to where, sent or not.
        let on = |p: &Project| -> Vec<(usize, Option<usize>, bool)> { playing(&p.audio_tracks, &p.buses).iter().map(|w| (w.from, w.to, w.sent.is_some())).collect() };
        let (both, music, buses) = ([(0, Some(0), false), (0, Some(1), true), (1, Some(0), false), (1, Some(1), true)], (2, None, false), [(3, None, false), (4, None, false)]);
        assert_eq!(on(&p), [&both[..], &[music], &buses].concat());
        p.audio_tracks[0].solo = true;
        assert_eq!(on(&p), [&both[..2], &buses].concat());
        assert_eq!(p.audio_tracks.iter().map(p.heard()).collect::<Vec<_>>(), [true, false, false]);
        p.audio_tracks[0].solo = false;
        p.bus_mut(room).unwrap().solo = true;
        assert_eq!(on(&p), [both[1], both[3], buses[1]]);
        // The group: with their reverb.
        (p.bus_mut(room).unwrap().solo, p.bus_mut(voices).unwrap().solo) = (false, true);
        assert_eq!(on(&p), [both[0], both[2], buses[0]]);
        // Muted: nothing to it, nothing out of it. A send that is off: as if it was not there.
        p.bus_mut(voices).unwrap().solo = false;
        p.bus_mut(room).unwrap().muted = true;
        assert_eq!(on(&p), [both[0], both[2], music, buses[0]]);
        p.bus_mut(room).unwrap().muted = false;
        p.audio_tracks[1].sends[0].off = true;
        assert_eq!(on(&p), [&both[..3], &[music], &buses].concat());
        // Sent to a bus that goes nowhere: not heard by it.
        p.bus_mut(voices).unwrap().muted = true;
        assert_eq!(p.audio_tracks.iter().map(p.heard()).collect::<Vec<_>>(), [true, false, true]);
        let last = make(&mut p, &[room], "Last");
        assert!(p.heard()(&p.audio_tracks[0]));
        p.bus_mut(last).unwrap().muted = true;
        assert!(!p.heard()(&p.audio_tracks[0]));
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
        // Circles, what is sent twice or nowhere, and there where all of it goes.
        let (b, c) = (make(&mut p, &[], "B"), make(&mut p, &[], "C"));
        let sent = |to: Id| Sent { off: true, ..Sent::new(to, 0.0) };
        p.bus_mut(bus).unwrap().bus = Some(b);
        p.bus_mut(b).unwrap().bus = Some(c);
        (p.bus_mut(c).unwrap().bus, p.bus_mut(c).unwrap().sends) = (Some(bus), vec![sent(b), sent(c)]);
        p.audio_tracks[0].sends = vec![sent(bus), sent(b), sent(b), sent(Id(5000))];
        // The sound of a project that nobody tidied ends all the same.
        assert_eq!(playing(&p.audio_tracks, &p.buses).iter().filter(|w| w.to.is_none()).count(), 3);
        assert_eq!(tidy(&mut p), 6);
        assert_eq!((p.bus(c).unwrap().bus, p.bus(c).unwrap().sends.len(), p.audio_tracks[0].sends.len(), tidy(&mut p)), (None, 0, 1, 0));
    }

    #[test]
    fn only_a_project_with_sends_or_buses_in_a_row_needs_the_next_version() {
        let (mut p, [mic, ..]) = three();
        let version = |p: &Project| crate::document::to_json(p).lines().find(|l| l.contains("\"version\"")).unwrap().trim().to_owned();
        let (a, b) = (make(&mut p, &[mic], "A"), make(&mut p, &[], "B"));
        p.bus_mut(a).unwrap().show_volume = true;
        assert_eq!(version(&p), "\"version\": 6,");
        let mut q = p.clone();
        route(&mut q, &[a], Some(b));
        send(&mut p, &[mic], b);
        for p in [p, q] {
            assert_eq!(version(&p), "\"version\": 11,");
            assert_eq!(crate::document::from_json(&crate::document::to_json(&p)).unwrap(), p);
        }
    }
}
