//! What differs between two states of a project ([`rveg_engine::changes`]), in words and drawn on
//! their timelines.

use std::collections::HashMap;

use eframe::egui::{self, Color32, Rect, Sense, pos2, vec2};
use rveg_core::i18n::{n_, tr};
use rveg_core::{Time, tr, trn};
use rveg_engine::attributes::Part;
use rveg_engine::changes::{Change, Has, Sort, State, What};
use rveg_engine::{Id, Project};

use crate::sound_library::length_text;
use crate::theme;

/// The colors of what is only on one side.
const ADDED: Color32 = theme::GOOD;
const REMOVED: Color32 = theme::BAD;
const MOVED: Color32 = theme::ACCENT;
const CHANGED: Color32 = theme::WARN;

pub fn color(what: &What) -> Color32 {
    match what {
        What::Added(_) | What::TimelineAdded | What::TracksAdded(_) | What::BusesAdded(_) | What::MarkersAdded | What::MediaAdded => ADDED,
        What::Removed(_) | What::TimelineRemoved | What::TracksRemoved(_) | What::BusesRemoved(_) | What::MarkersRemoved | What::MediaRemoved => REMOVED,
        What::Moved { .. } | What::Lane | What::Elsewhere(_) | What::TracksOrdered => MOVED,
        _ => CHANGED,
    }
}

fn part(p: Part) -> &'static str {
    match p {
        // (Its words are in it too.)
        Part::Text => tr!("Text"),
        p => crate::attributes_ui::name(p),
    }
}

fn has(all: &[Has]) -> String {
    let one = |h: &Has| match h {
        Has::Name => tr!("New name"),
        Has::Fx => tr!("Effects"),
        Has::Volume => tr!("Volume"),
        Has::Balance => tr!("Pan"),
        Has::Opacity => tr!("Opacity and blend mode"),
        Has::Colors => tr!("Color grade"),
        Has::Matte => tr!("Matte"),
        Has::Mute => tr!("Mute"),
        Has::Solo => tr!("Solo"),
        Has::Bus => tr!("Output"),
        Has::Sends => tr!("Parts sent to buses"),
        Has::Ducking => tr!("Goes down while someone speaks"),
        Has::Folder => tr!("Folder"),
        Has::Subtitles => tr!("Subtitles"),
        Has::Loudness => tr!("Loudness"),
    };
    all.iter().map(one).collect::<Vec<_>>().join(", ")
}

/// How long something moved: "0.40 s", "1:05".
fn shift(t: Time) -> String {
    let s = t.0.abs();
    if s < Time::from_seconds(60.0).0 { tr!("{n} s", n = rveg_core::i18n::decimal(Time(s).seconds(), 2)) } else { length_text(Time(s)) }
}

/// The name of a timeline, in one state or the other.
fn timeline(id: Id, states: [&Project; 2]) -> String {
    states.iter().find_map(|p| p.media_item(id)).map_or_else(|| tr!("Main timeline").to_owned(), |m| m.name.clone())
}

/// A change in a few words. `states`: before and after.
pub fn text(c: &Change, states: [&Project; 2]) -> String {
    let n = c.count;
    let clips = |what: &str| trn!("{what}: {n} clip", "{what}: {n} clips", n, what = what);
    let own = || c.timeline.map(|id| timeline(id, states)).unwrap_or_default();
    match &c.what {
        What::Added(Sort::Clip) => trn!("{n} clip added", "{n} clips added", n),
        What::Added(Sort::Title) => trn!("{n} title added", "{n} titles added", n),
        What::Added(Sort::Sound) => trn!("{n} sound added", "{n} sounds added", n),
        What::Removed(Sort::Clip) => trn!("{n} clip removed", "{n} clips removed", n),
        What::Removed(Sort::Title) => trn!("{n} title removed", "{n} titles removed", n),
        What::Removed(Sort::Sound) => trn!("{n} sound removed", "{n} sounds removed", n),
        What::Elsewhere(to) => trn!("{n} clip went to “{name}”", "{n} clips went to “{name}”", n, name = timeline(*to, states)),
        What::Cut { pieces } => trn!("{n} clip cut into {pieces} pieces", "{n} clips cut into {pieces} pieces", n, pieces = pieces),
        What::Trimmed => trn!("{n} clip trimmed", "{n} clips trimmed", n),
        What::Moved { by: Some(t) } if *t < Time::ZERO => trn!("{n} clip {time} earlier", "{n} clips {time} earlier", n, time = shift(*t)),
        What::Moved { by: Some(t) } => trn!("{n} clip {time} later", "{n} clips {time} later", n, time = shift(*t)),
        What::Moved { by: None } => trn!("{n} clip moved", "{n} clips moved", n),
        What::Lane => trn!("{n} clip on another track", "{n} clips on another track", n),
        What::Slipped => clips(tr!("Another part of the media")),
        What::Replaced => clips(tr!("Another media")),
        What::Take => clips(tr!("Take")),
        What::Camera => clips(tr!("Camera")),
        What::Part(p) => clips(part(*p)),
        What::Transition => clips(tr!("Transition")),
        What::Stabilized => clips(tr!("Stabilization")),
        What::Attached => clips(tr!("Attached to a tracked point")),
        What::Off => trn!("{n} clip turned off", "{n} clips turned off", n),
        What::On => trn!("{n} clip turned on again", "{n} clips turned on again", n),
        What::Clips => clips(tr!("Other settings")),
        What::TracksAdded(names) => trn!("{n} track added: {names}", "{n} tracks added: {names}", n, names = names.join(", ")),
        What::TracksRemoved(names) => trn!("{n} track removed: {names}", "{n} tracks removed: {names}", n, names = names.join(", ")),
        What::TracksOrdered => tr!("Order of the tracks").into(),
        What::TrackFolders => tr!("Folders of the tracks").into(),
        What::Track { name, has: all } => tr!("{name}: {what}", name = name, what = has(all)),
        What::BusesAdded(names) => trn!("{n} bus added: {names}", "{n} buses added: {names}", n, names = names.join(", ")),
        What::BusesRemoved(names) => trn!("{n} bus removed: {names}", "{n} buses removed: {names}", n, names = names.join(", ")),
        What::Bus { name, has: all } => tr!("{name}: {what}", name = name, what = has(all)),
        What::Master(all) => tr!("{name}: {what}", name = tr!("Master"), what = has(all)),
        What::Output(all) => tr!("{name}: {what}", name = tr!("Video output"), what = has(all)),
        What::MarkersAdded => trn!("{n} marker added", "{n} markers added", n),
        What::MarkersRemoved => trn!("{n} marker removed", "{n} markers removed", n),
        What::MarkersChanged => trn!("{n} marker changed", "{n} markers changed", n),
        What::Length { from, to } => tr!("Length: {from} → {to}", from = length_text(*from), to = length_text(*to)),
        What::Size { from, to } => tr!("Picture: {from} → {to}", from = format!("{} × {}", from.0, from.1), to = format!("{} × {}", to.0, to.1)),
        What::Rate { from, to } => tr!("Frames per second: {from} → {to}", from = rate(from.fps()), to = rate(to.fps())),
        What::MotionBlur => tr!("Motion blur").into(),
        What::Settings => tr!("Settings of the project").into(),
        What::TimelineAdded => tr!("Timeline added: {name}", name = own()),
        What::TimelineRemoved => tr!("Timeline removed: {name}", name = own()),
        What::TimelineNamed { from } => tr!("Timeline renamed: {from} → {to}", from = from, to = own()),
        What::MediaAdded => trn!("{n} media added", "{n} media added", n),
        What::MediaRemoved => trn!("{n} media removed", "{n} media removed", n),
        What::MediaChanged => trn!("{n} media changed", "{n} media changed", n),
        What::MediaTidied => tr!("The media were tidied").into(),
        What::Other => tr!("Small settings").into(),
    }
}

fn rate(fps: f64) -> String {
    rveg_core::i18n::decimal(fps, if (fps - fps.round()).abs() < 0.005 { 0 } else { 2 })
}

/// The changes in one line, the most telling first: how long the timeline is says less than what was
/// done to it.
pub fn summary(all: &[Change], states: [&Project; 2]) -> String {
    let telling = |c: &&Change| !matches!(c.what, What::Length { .. } | What::MediaTidied | What::Other);
    let mut few: Vec<&Change> = all.iter().filter(telling).collect();
    if few.is_empty() {
        few = all.iter().collect();
    }
    let mut out: Vec<String> = few.iter().take(3).map(|c| text(c, states)).collect();
    if few.len() > 3 {
        out.push("…".into());
    }
    out.join("  ·  ")
}

/// What the colors of [`lanes`] mean, for whoever has never seen them.
pub const LEGEND: [(Color32, &str); 4] = [(REMOVED, n_("Only before")), (ADDED, n_("Only after")), (CHANGED, n_("Changed")), (MOVED, n_("Moved"))];

pub fn legend(ui: &mut egui::Ui) {
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 5.0;
        for (color, name) in LEGEND {
            let (r, _) = ui.allocate_exact_size(vec2(9.0, 9.0), Sense::hover());
            ui.painter().rect_filled(r, 1.0, color);
            ui.label(theme::note(tr(name)));
            ui.add_space(8.0);
        }
    });
}

/// A timeline drawn small in `rect`, `end` long: a line for each track, and its clips, those that differ
/// in the color of how. `new`: it is the state after, where what is alone was added.
pub fn lanes(painter: &egui::Painter, rect: Rect, p: &Project, states: &HashMap<Id, State>, new: bool, end: Time) {
    painter.rect_filled(rect, theme::ROUND, theme::FIELD);
    let count = p.video_tracks.len() + p.audio_tracks.len();
    if count == 0 || end <= Time::ZERO {
        return;
    }
    let inside = rect.shrink2(vec2(0.0, 3.0));
    let height = (inside.height() / count as f32).min(9.0);
    let top = inside.center().y - height * count as f32 / 2.0;
    let gap = if height > 4.0 { 1.0 } else { 0.0 };
    let x = |t: Time| rect.left() + (t.seconds() / end.seconds()) as f32 * rect.width();
    let mut lane = 0;
    let mut row = |events: &mut dyn Iterator<Item = (Id, Time, Time)>, plain: Color32| {
        let y = top + lane as f32 * height;
        lane += 1;
        // Thousands of clips are as many points on the same few pixels: one that is alike is not drawn twice.
        let mut last = (f32::MIN, plain);
        for (id, from, to) in events {
            let color = match states.get(&id) {
                None => plain,
                Some(State::Alone) if new => ADDED,
                Some(State::Alone) => REMOVED,
                Some(State::Moved) => MOVED,
                Some(State::Changed) => CHANGED,
            };
            let (left, right) = (x(from), x(to));
            if right <= last.0 + 0.5 && (color == last.1 || color == plain) {
                continue;
            }
            // A line between two clips, where there is room for it.
            let right = (right - if right - left > 4.0 { 1.0 } else { 0.0 }).max(left + 1.0);
            painter.rect_filled(Rect::from_min_max(pos2(left, y), pos2(right, y + height - gap)), 0.0, color);
            last = (right, color);
        }
    };
    for t in &p.video_tracks {
        row(&mut t.events.iter().map(|e| (e.id, e.start, e.end())), theme::faded(theme::VIDEO, 0.34));
    }
    for t in &p.audio_tracks {
        row(&mut t.events.iter().map(|e| (e.id, e.start, e.end())), theme::faded(theme::AUDIO, 0.34));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rveg_engine::changes;

    #[test]
    fn changes_are_told_in_words() {
        let a = rveg_engine::demo::build();
        let mut b = a.clone();
        let first = b.video_tracks.iter().flat_map(|t| &t.events).next().unwrap().id;
        rveg_engine::edit::delete(&mut b, &rveg_engine::edit::with_group(&a, first));
        b.master_volume_db = (-3.0).into();
        let c = changes::between(&a, &b);
        let said = summary(&c.all, [&a, &b]);
        assert!(said.contains(" removed") && said.contains("Master: Volume"), "{said}");
        // Nothing but its length: it is said all the same.
        let only = [Change { timeline: None, what: What::Length { from: Time::from_seconds(65.0), to: Time::from_seconds(5.0) }, ids: Vec::new(), count: 1 }];
        assert!(summary(&only, [&a, &b]).starts_with("Length: "));
        let moved = |s: f64| text(&Change { timeline: None, what: What::Moved { by: Some(Time::from_seconds(s)) }, ids: Vec::new(), count: 3 }, [&a, &b]);
        assert_eq!((moved(-0.4), moved(90.0)), ("3 clips 0.40 s earlier".to_owned(), format!("3 clips {} later", length_text(Time::from_seconds(90.0)))));
        assert_eq!((rate(60.0), rate(59.94)), ("60".to_owned(), "59.94".to_owned()));
    }

    #[test]
    fn timelines_of_any_size_are_drawn() {
        let ctx = egui::Context::default();
        let _ = ctx.run_ui(Default::default(), |ui| {
            let p = rveg_engine::demo::build();
            let r = Rect::from_min_size(pos2(0.0, 0.0), vec2(300.0, 40.0));
            for p in [p, Project::default()] {
                lanes(ui.painter(), r, &p, &HashMap::new(), true, p.ends());
                lanes(ui.painter(), r, &p, &HashMap::new(), false, Time::ZERO);
            }
        });
    }
}
