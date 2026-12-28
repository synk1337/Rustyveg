//! The markers of a timeline: flags put at a moment, with a color, and a name if they are given one.
//!
//! They are kept in the order of time, and that is what numbers them: the third from the left is number 3,
//! which its flag shows, and the key 3 goes to it. A number is not kept: it follows the marker when it is moved
//! past another one, and none is missing when one is deleted.

use rveg_core::Time;
use rveg_core::i18n::{n_, tr};
use serde::{Deserialize, Serialize};

use crate::model::{Id, Marker, Project, Shared};

/// The color of a marker.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MarkerColor {
    #[default]
    Yellow,
    Orange,
    Red,
    Pink,
    Purple,
    Blue,
    Green,
    White,
}

impl MarkerColor {
    pub const ALL: [MarkerColor; 8] = [MarkerColor::Yellow, MarkerColor::Orange, MarkerColor::Red, MarkerColor::Pink, MarkerColor::Purple, MarkerColor::Blue, MarkerColor::Green, MarkerColor::White];

    pub fn name(self) -> &'static str {
        tr(match self {
            MarkerColor::Yellow => n_("Yellow"),
            MarkerColor::Orange => n_("Orange"),
            MarkerColor::Red => n_("Red"),
            MarkerColor::Pink => n_("Pink"),
            MarkerColor::Purple => n_("Purple"),
            MarkerColor::Blue => n_("Blue"),
            MarkerColor::Green => n_("Green"),
            MarkerColor::White => n_("White"),
        })
    }

    /// The usual color is not written in the files.
    pub(crate) fn is_usual(&self) -> bool {
        *self == MarkerColor::default()
    }
}

impl Marker {
    /// Not on a timeline yet: [`Project::add_marker`] puts one there.
    pub fn new(time: Time, label: impl Into<String>) -> Marker {
        Marker { time, label: label.into(), ..Marker::default() }
    }
}

impl Project {
    pub fn marker(&self, id: Id) -> Option<&Marker> {
        self.markers.iter().find(|m| m.id == id)
    }

    /// The number of a marker, from 1: its place from the left.
    pub fn marker_number(&self, id: Id) -> Option<usize> {
        self.markers.iter().position(|m| m.id == id).map(|i| i + 1)
    }

    /// The first marker on the picture shown at `time`.
    pub fn marker_at(&self, time: Time) -> Option<&Marker> {
        let rate = self.settings.frame_rate;
        self.markers.iter().find(|m| rate.frame_at(m.time) == rate.frame_at(time))
    }

    /// Puts `marker` on the timeline that is open, after those of the same moment.
    pub fn add_marker(&mut self, marker: Marker) -> Id {
        let id = self.new_id();
        let at = self.markers.partition_point(|m| m.time <= marker.time);
        self.markers.insert(at, Marker { id, ..marker });
        id
    }
}

/// Moves these markers together by `by`, no further than the start; returns how far they went.
pub fn shift(p: &mut Project, ids: &[Id], by: Time) -> Time {
    let Some(first) = p.markers.iter().filter(|m| ids.contains(&m.id)).map(|m| m.time).min() else { return Time::ZERO };
    let by = by.max(Time::ZERO - first);
    p.markers.iter_mut().filter(|m| ids.contains(&m.id)).for_each(|m| m.time += by);
    p.markers.sort_by_key(|m| m.time);
    by
}

pub fn remove(p: &mut Project, ids: &[Id]) {
    p.markers.retain(|m| !ids.contains(&m.id));
}

pub fn paint(p: &mut Project, ids: &[Id], color: MarkerColor) {
    p.markers.iter_mut().filter(|m| ids.contains(&m.id)).for_each(|m| m.color = color);
}

/// Markers made before they had an identity get one. Their name was then the number they were given when they
/// were added: they have none, and are numbered by their place.
pub(crate) fn adopt(p: &mut Project) {
    let unknown = |all: &[Marker]| all.iter().any(|m| m.id == Id::default());
    if !unknown(&p.markers) && !p.timelines.iter().any(|t| unknown(&t.markers)) {
        return;
    }
    let mut next = p.next_id;
    let mut own = |m: &mut Marker| {
        if m.id == Id::default() {
            m.id = Id(next);
            next += 1;
            if is_number(&m.label) {
                m.label.clear();
            }
        }
    };
    p.markers.iter_mut().for_each(&mut own);
    for t in p.timelines.iter_mut().filter(|t| unknown(&t.markers)) {
        Shared::make_mut(t).markers.iter_mut().for_each(&mut own);
    }
    p.next_id = next;
}

/// What a marker was named by itself: "1", "12", not "007" nor "2026".
fn is_number(label: &str) -> bool {
    (1..=3).contains(&label.len()) && label.bytes().all(|b| b.is_ascii_digit()) && !label.starts_with('0')
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::ProjectSettings;

    fn s(t: f64) -> Time {
        Time::from_seconds(t)
    }

    fn project(times: &[f64]) -> (Project, Vec<Id>) {
        let mut p = Project::new(ProjectSettings::default());
        let ids = times.iter().map(|t| p.add_marker(Marker::new(s(*t), ""))).collect();
        (p, ids)
    }

    #[test]
    fn markers_are_numbered_from_the_left_whatever_the_order_they_are_put_in() {
        let (mut p, ids) = project(&[5.0, 1.0, 3.0]);
        assert_eq!([ids[0], ids[1], ids[2]].map(|id| p.marker_number(id).unwrap()), [3, 1, 2]);
        // Moved past another one, it takes its place; the numbers have no hole once one is gone.
        assert_eq!(shift(&mut p, &[ids[1]], s(3.0)), s(3.0));
        assert_eq!([ids[0], ids[1], ids[2]].map(|id| p.marker_number(id).unwrap()), [3, 2, 1]);
        remove(&mut p, &[ids[1]]);
        assert_eq!((p.marker_number(ids[0]), p.marker_number(ids[1]), p.marker_number(ids[2])), (Some(2), None, Some(1)));
    }

    #[test]
    fn markers_that_move_together_keep_their_distances_and_stop_at_the_start() {
        let (mut p, ids) = project(&[1.0, 2.0, 4.0]);
        assert_eq!(shift(&mut p, &[ids[0], ids[2]], s(-3.0)), s(-1.0));
        assert_eq!(p.markers.iter().map(|m| m.time.seconds()).collect::<Vec<_>>(), [0.0, 2.0, 3.0]);
        assert_eq!(shift(&mut p, &[], s(1.0)), Time::ZERO);
        assert_eq!(shift(&mut p, &[Id(99)], s(1.0)), Time::ZERO);
        // Colors go to those that are chosen.
        paint(&mut p, &[ids[1], ids[2]], MarkerColor::Red);
        assert_eq!(p.markers.iter().map(|m| m.color).collect::<Vec<_>>(), [MarkerColor::Yellow, MarkerColor::Red, MarkerColor::Red]);
    }

    #[test]
    fn a_marker_is_found_on_the_whole_of_its_picture() {
        let (p, ids) = project(&[1.0]);
        let frame = p.settings.frame_rate.frame_duration();
        assert_eq!(p.marker_at(s(1.0) + frame - Time(1)).map(|m| m.id), Some(ids[0]));
        assert!(p.marker_at(s(1.0) + frame).is_none() && p.marker_at(s(1.0) - Time(1)).is_none());
    }

    #[test]
    fn markers_of_an_older_project_get_an_identity_and_lose_the_number_they_had_for_a_name() {
        let (mut p, _) = project(&[]);
        p.markers = ["3", "Drop", "1", "007", "2026"].iter().enumerate().map(|(i, l)| Marker::new(s(i as f64), *l)).collect();
        let first = p.next_id;
        adopt(&mut p);
        assert_eq!(p.markers.iter().map(|m| m.label.as_str()).collect::<Vec<_>>(), ["", "Drop", "", "007", "2026"]);
        assert_eq!(p.markers.iter().map(|m| m.id.0).collect::<Vec<_>>(), (first..first + 5).collect::<Vec<_>>());
        // From then on, a number typed for a name is one.
        p.markers[0].label = "12".into();
        let (before, next) = (p.markers.clone(), p.next_id);
        adopt(&mut p);
        assert_eq!((&p.markers, p.next_id), (&before, next));
    }
}
