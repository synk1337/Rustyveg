//! Transitions handled as things of their own on the timeline: an overlap of two video events gets
//! longer, moves or goes back to a cut, and what it is set to is given to other cuts.
//!
//! Whatever is asked, both clips keep showing their own pictures at the same instants, and the rest
//! of the timeline does not move.

use crate::edit::{self, EditPoint, media_reach};
use crate::model::{Id, ProgressKey, Project};
use crate::runtime::Runtime;
use rveg_core::{Curve, PluginRef, Time};

/// Two video events of a track that overlap: `incoming` carries their transition.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct Overlap {
    pub outgoing: Id,
    pub incoming: Id,
    pub start: Time,
    pub end: Time,
}

impl Overlap {
    pub fn length(&self) -> Time {
        self.end - self.start
    }

    /// The cut it goes back to: its middle, on the frame grid.
    pub fn middle(&self, frame: Time) -> Time {
        let f = frame.0.max(1);
        self.start + Time(self.length().0 / f / 2 * f)
    }

    pub fn point(&self) -> EditPoint {
        EditPoint::Overlap { outgoing: self.outgoing, incoming: self.incoming }
    }
}

/// The overlap whose transition is carried by video event `incoming`: with the event before it that
/// goes the farthest over it. `None`: nothing overlaps its start.
pub fn overlap_of(p: &Project, incoming: Id) -> Option<Overlap> {
    let loc = edit::locate(p, incoming).filter(|l| l.kind == edit::Kind::Video)?;
    let events = &p.video_tracks[loc.track].events;
    let e = &events[loc.index];
    events[..loc.index]
        .iter()
        .map(|o| Overlap { outgoing: o.id, incoming, start: e.start, end: o.end().min(e.end()) })
        .filter(|o| o.end > o.start)
        .max_by_key(|o| o.end)
}

/// Moves an overlap along its two clips by `dt`: the same transition, earlier or later. It stops
/// where one of the clips has no pictures left, and at the transitions on either side. Returns the
/// shift applied, in whole frames.
pub fn move_overlap(p: &mut Project, rt: &Runtime, o: &Overlap, dt: Time, frame: Time) -> Time {
    let (Some(e), Some(n)) = (edit::video_event(p, o.outgoing), edit::video_event(p, o.incoming)) else { return Time::ZERO };
    let (f, out) = (frame.0.max(1), e.end());
    let others = |id: Id| edit::locate(p, id).map(|l| p.video_tracks[l.track].events.iter().filter(|x| x.id != o.outgoing && x.id != o.incoming));
    // Both clips stay at least a frame long, outside the overlaps on their other sides.
    let first = others(o.outgoing).into_iter().flatten().filter(|x| x.start <= e.start).map(|x| x.end()).fold(e.start + frame, Time::max);
    let last = others(o.incoming).into_iter().flatten().filter(|x| x.start > n.start).map(|x| x.start).fold(n.end() - frame, Time::min);
    let room = |t: Time| t.max(Time::ZERO);
    let back = media_reach(rt, n, true, room(o.start - first)).0 / f;
    let ahead = media_reach(rt, e, false, room(last - o.end)).0 / f;
    let d = Time((dt.0 as f64 / f as f64).round().clamp(-back as f64, ahead as f64) as i64 * f);
    if d == Time::ZERO {
        return d;
    }
    edit::trim_end(p, o.outgoing, out + d, frame);
    edit::trim_start(p, o.incoming, o.start + d, frame);
    d
}

/// Back to a cut, in the middle of the overlap of `outgoing` and `incoming` (video, with the sound
/// grouped with it, or two sounds): nothing is left of the transition. Returns where the cut is.
pub fn remove(p: &mut Project, outgoing: Id, incoming: Id, frame: Time) -> Option<Time> {
    let (start, end) = (edit::span(p, incoming)?.0, edit::span(p, outgoing)?.1);
    if end <= start {
        return None;
    }
    let at = Overlap { outgoing, incoming, start, end }.middle(frame);
    edit::trim_end(p, outgoing, at, frame);
    edit::trim_start(p, incoming, at, frame);
    if let Some(e) = edit::video_event_mut(p, incoming) {
        e.transition = None;
        e.transition_curve = Curve::Smooth;
        e.transition_keys.clear();
    }
    Some(at)
}

/// All that a transition is set to: what is copied from one cut to others.
#[derive(Clone, Debug, PartialEq)]
pub struct Look {
    /// `None`: a crossfade.
    pub transition: Option<PluginRef>,
    pub curve: Curve,
    pub keys: Vec<ProgressKey>,
    pub length: Time,
}

/// What the transition of `o` is set to.
pub fn look(p: &Project, o: &Overlap) -> Option<Look> {
    let e = edit::video_event(p, o.incoming)?;
    Some(Look { transition: e.transition.clone(), curve: e.transition_curve, keys: e.transition_keys.clone(), length: o.length() })
}

/// Gives `look` to `point`, its length included as far as the pictures go: a cut becomes an
/// overlap, an overlap is made again around its middle; a free end takes the transition as a fade
/// from or to nothing. Returns its span, `None` if there is no room for it (nothing changes then).
pub fn give(p: &mut Project, rt: &Runtime, point: EditPoint, look: &Look, frame: Time) -> Option<(Time, Time)> {
    let mut span = edit::put_transition(p, rt, point, look.transition.clone(), look.length, frame)?;
    let incoming = match point {
        EditPoint::Overlap { outgoing, incoming } => {
            if span.1 - span.0 != look.length {
                span = edit::resize_overlap(p, rt, outgoing, incoming, look.length, frame).unwrap_or(span);
            }
            incoming
        }
        EditPoint::Cut(cut) => cut.incoming,
        EditPoint::Head(_) | EditPoint::Tail(_) => return Some(span),
    };
    let e = edit::video_event_mut(p, incoming)?;
    e.transition_curve = look.curve;
    e.transition_keys = look.keys.clone();
    Some(span)
}

/// `n` draws among `count` choices, for a series of cuts: every choice comes once before any comes
/// back, and never twice in a row. Another `seed`, another order.
pub fn draw(n: usize, count: usize, seed: u64) -> Vec<usize> {
    let mut state = seed;
    // SplitMix64.
    let mut next = |below: usize| {
        state = state.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = state;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        ((z ^ (z >> 31)) % below as u64) as usize
    };
    let mut out: Vec<usize> = Vec::with_capacity(n);
    while count > 0 && out.len() < n {
        let mut deck: Vec<usize> = (0..count).collect();
        for i in (1..count).rev() {
            deck.swap(i, next(i + 1));
        }
        if count > 1 && out.last() == Some(&deck[0]) {
            deck.swap(0, count - 1);
        }
        out.extend(deck);
    }
    out.truncate(n);
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::edit::Cut;
    use crate::model::*;
    use crate::render_video::{Quality, render_at};

    fn s(x: f64) -> Time {
        Time::from_seconds(x)
    }

    /// A clock cut every 4 s, its pictures going on: `n` clips that touch, each from its own
    /// instant of the media.
    fn clocks(n: usize) -> (Project, Runtime, Vec<Id>, Time) {
        let mut p = Project::new(ProjectSettings { width: 64, height: 36, ..Default::default() });
        let clock = p.add_media("clock", MediaSource::VideoGenerator { generator: PluginRef::new("rveg.gen.clock", Default::default()), width: 64, height: 36 });
        let rt = Runtime::for_project(&p);
        let first = edit::place_media(&mut p, &rt, clock, s(0.0), 0, 0)[0];
        edit::video_event_mut(&mut p, first).unwrap().length = s(4.0 * n as f64);
        let mut ids = vec![first];
        for k in 1..n {
            ids.push(edit::split(&mut p, *ids.last().unwrap(), s(4.0 * k as f64))[0]);
        }
        let frame = p.settings.frame_rate.frame_duration();
        (p, rt, ids, frame)
    }

    fn cut(p: &Project, ids: &[Id], k: usize) -> EditPoint {
        EditPoint::Cut(Cut { outgoing: ids[k], incoming: ids[k + 1], at: edit::video_event(p, ids[k + 1]).unwrap().start })
    }

    fn push() -> PluginRef {
        PluginRef::new("rveg.push", Default::default())
    }

    #[test]
    fn a_transition_moves_along_its_cut_and_the_pictures_stay_in_place() {
        let (mut p, rt, ids, frame) = clocks(3);
        let point = cut(&p, &ids, 0);
        edit::put_transition(&mut p, &rt, point, Some(push()), s(1.0), frame);
        let o = overlap_of(&p, ids[1]).expect("overlap");
        assert_eq!((o.outgoing, o.start, o.end), (ids[0], s(3.5), s(4.5)));
        assert_eq!(overlap_of(&p, ids[2]), None, "the next cut is a plain one");
        let before: Vec<_> = [1.0, 7.0, 9.0].iter().map(|t| render_at(&p, &rt, s(*t), Quality::FULL)).collect();
        assert_eq!(move_overlap(&mut p, &rt, &o, s(1.5), frame), s(1.5));
        let o = overlap_of(&p, ids[1]).expect("overlap");
        assert_eq!((o.start, o.end), (s(5.0), s(6.0)), "the same length, later");
        let after: Vec<_> = [1.0, 7.0, 9.0].iter().map(|t| render_at(&p, &rt, s(*t), Quality::FULL)).collect();
        assert_eq!(before, after);
        // It stops before the next cut, and before the start of the outgoing clip.
        assert_eq!(move_overlap(&mut p, &rt, &o, s(20.0), frame), s(2.0) - frame);
        let o = overlap_of(&p, ids[1]).expect("overlap");
        assert_eq!(move_overlap(&mut p, &rt, &o, s(-20.0), frame), frame - o.start);
        assert!(p.validate().is_ok());
    }

    #[test]
    fn a_transition_stops_where_a_clip_has_no_pictures_left() {
        let (mut p, rt, ids, frame) = clocks(2);
        let point = cut(&p, &ids, 0);
        edit::put_transition(&mut p, &rt, point, None, s(1.0), frame);
        // The incoming clip starts a second into its media.
        edit::video_event_mut(&mut p, ids[1]).unwrap().take_offset = s(1.0);
        let o = overlap_of(&p, ids[1]).unwrap();
        assert_eq!(move_overlap(&mut p, &rt, &o, s(-3.0), frame), s(-1.0));
        let o = overlap_of(&p, ids[1]).unwrap();
        assert_eq!(o.start, s(2.5));
        assert_eq!(edit::video_event(&p, ids[1]).unwrap().take_offset, Time::ZERO);
        assert_eq!(move_overlap(&mut p, &rt, &o, s(-1.0), frame), Time::ZERO, "nothing left");
    }

    #[test]
    fn photos_overlap_around_their_cut() {
        let (mut p, _, _, frame) = clocks(1);
        let color = |p: &mut Project, name: &str| p.add_media(name, MediaSource::VideoGenerator { generator: PluginRef::new("rveg.gen.solid", Default::default()), width: 64, height: 36 });
        let (a, b) = (color(&mut p, "a"), color(&mut p, "b"));
        let (first, second) = (p.new_id(), p.new_id());
        let t = p.add_video_track("photos");
        // Both from the first instant of their media, as they come from the media panel.
        t.add(VideoEvent::new(first, a, s(0.0), s(3.0)));
        t.add(VideoEvent::new(second, b, s(3.0), s(3.0)));
        let rt = Runtime::for_project(&p);
        assert!(rt.is_still(a));
        let point = EditPoint::Cut(Cut { outgoing: first, incoming: second, at: s(3.0) });
        assert_eq!(edit::put_transition(&mut p, &rt, point, None, s(1.0), frame), Some((s(2.5), s(3.5))), "centered");
        let o = overlap_of(&p, second).unwrap();
        assert_eq!(move_overlap(&mut p, &rt, &o, s(-1.0), frame), s(-1.0));
        assert!(p.validate().is_ok());
    }

    #[test]
    fn removing_a_transition_gives_the_cut_back() {
        let (mut p, rt, ids, frame) = clocks(2);
        let first = p.clone();
        let point = cut(&p, &ids, 0);
        edit::put_transition(&mut p, &rt, point, Some(push()), s(1.0), frame);
        edit::video_event_mut(&mut p, ids[1]).unwrap().transition_keys.push(ProgressKey::new(0.5, 0.8, Curve::Linear));
        assert_eq!(remove(&mut p, ids[0], ids[1], frame), Some(s(4.0)));
        assert_eq!(p.video_tracks, first.video_tracks, "as it was before the transition");
        assert_eq!(remove(&mut p, ids[0], ids[1], frame), None, "a cut has none to remove");
    }

    #[test]
    fn a_look_goes_from_a_transition_to_cuts_and_overlaps() {
        let (mut p, rt, ids, frame) = clocks(4);
        let point = cut(&p, &ids, 0);
        edit::put_transition(&mut p, &rt, point, Some(push()), s(0.4), frame);
        let e = edit::video_event_mut(&mut p, ids[1]).unwrap();
        (e.transition_curve, e.transition_keys) = (Curve::Fast, vec![ProgressKey::new(0.3, 0.6, Curve::Slow)]);
        let first = look(&p, &overlap_of(&p, ids[1]).unwrap()).unwrap();
        assert_eq!(first.length, s(0.4));
        // On a cut, then on a longer crossfade.
        let point = cut(&p, &ids, 1);
        assert_eq!(give(&mut p, &rt, point, &first, frame), Some((s(7.8), s(8.2))));
        let point = cut(&p, &ids, 2);
        edit::put_transition(&mut p, &rt, point, None, s(2.0), frame);
        let long = overlap_of(&p, ids[3]).unwrap();
        assert_eq!(give(&mut p, &rt, long.point(), &first, frame), Some((s(11.8), s(12.2))));
        for id in &ids[1..] {
            assert_eq!(look(&p, &overlap_of(&p, *id).unwrap()).unwrap(), first);
        }
        // On a free end: a fade that plays it.
        assert_eq!(give(&mut p, &rt, EditPoint::Tail(ids[3]), &first, frame), Some((s(15.6), s(16.0))));
        assert_eq!(edit::video_event(&p, ids[3]).unwrap().fade_out_transition, first.transition);
        assert!(p.validate().is_ok());
    }

    #[test]
    fn a_transition_grows_on_the_side_that_has_pictures() {
        let (mut p, rt, ids, frame) = clocks(2);
        let point = cut(&p, &ids, 0);
        edit::put_transition(&mut p, &rt, point, None, s(1.0), frame);
        // The incoming clip starts at the first frame of its media, the generator never ends.
        edit::video_event_mut(&mut p, ids[1]).unwrap().take_offset = Time::ZERO;
        let o = overlap_of(&p, ids[1]).unwrap();
        let longer = edit::resize_overlap(&mut p, &rt, ids[0], ids[1], s(2.0), frame).expect("one of the clips has pictures");
        assert!(longer.1 - longer.0 > o.length() && longer.0 >= o.start, "{longer:?}");
    }

    #[test]
    fn a_draw_uses_every_choice_before_any_comes_back() {
        for seed in 0..50 {
            let picks = draw(23, 5, seed);
            assert_eq!(picks.len(), 23);
            for deck in picks.chunks(5).filter(|d| d.len() == 5) {
                let mut sorted = deck.to_vec();
                sorted.sort();
                assert_eq!(sorted, [0, 1, 2, 3, 4]);
            }
            assert!(picks.windows(2).all(|w| w[0] != w[1]), "seed {seed}: {picks:?}");
        }
        assert_ne!(draw(10, 8, 1), draw(10, 8, 2));
        assert_eq!(draw(3, 1, 7), [0, 0, 0], "a single choice");
        assert!(draw(3, 0, 7).is_empty());
    }
}
