//! OpenTimelineIO (`.otio`): tracks whose clips follow each other, in JSON.
//!
//! What a clip plays is counted in the time of its media, which may start by a clock. A transition is
//! between two clips, that are both cut in the middle of it: what it needs of them is before and after.

use rveg_core::{Curve, FrameRate, Time};
use serde_json::Value;

use super::names::{self, Look};
use super::report::count;
use super::{Clip, Edit, Mark, Media, Pace, Passage, Sequence, Source, Track, files, lasting, seconds};
use crate::markers::MarkerColor;

/// Items looked at, at most.
const MOST: usize = 200_000;

pub fn is(v: &Value) -> bool {
    v["OTIO_SCHEMA"].is_string()
}

/// Whether `v` is one of these, whatever its version.
fn kind(v: &Value) -> &str {
    v["OTIO_SCHEMA"].as_str().unwrap_or_default().split('.').next().unwrap_or_default()
}

fn list<'a>(v: &'a Value, name: &str) -> &'a [Value] {
    v[name].as_array().map_or(&[], Vec::as_slice)
}

fn text(v: &Value, name: &str) -> String {
    v[name].as_str().unwrap_or_default().to_owned()
}

fn time(v: &Value) -> Option<Time> {
    let (value, rate) = (v["value"].as_f64()?, v["rate"].as_f64().filter(|r| *r > 0.0)?);
    Some(match rate_near(rate) {
        Some(rate) if value.fract() == 0.0 => super::frames(rate, value),
        _ => seconds(value / rate),
    })
}

/// A range: where it starts, how long it is.
fn range(v: &Value) -> Option<(Time, Time)> {
    Some((time(&v["start_time"])?, time(&v["duration"])?))
}

/// The usual rate that is this many frames per second.
pub(super) fn rate_near(fps: f64) -> Option<FrameRate> {
    let whole = fps.round();
    if !(fps > 0.0 && fps < 1000.0) {
        None
    } else if (fps - whole).abs() < 0.002 {
        FrameRate::reduced(whole as u64, 1)
    } else if ((fps * 1.001).round() / 1.001 - fps).abs() < 0.005 {
        FrameRate::reduced((fps * 1.001).round() as u64 * 1000, 1001)
    } else {
        FrameRate::reduced((fps * 1000.0).round() as u64, 1000)
    }
}

pub fn read(root: &Value) -> Edit {
    let mut r = Reader { edit: Edit::default(), seen: 0 };
    r.look(root, 0);
    r.edit
}

struct Reader {
    edit: Edit,
    seen: usize,
}

impl Reader {
    /// The timelines in `v`, alone or among others.
    fn look(&mut self, v: &Value, deep: usize) {
        match kind(v) {
            "Timeline" => self.timeline(v),
            "SerializableCollection" if deep < 8 => list(v, "children").iter().for_each(|c| self.look(c, deep + 1)),
            _ => {}
        }
    }

    fn timeline(&mut self, v: &Value) {
        let stack = &v["tracks"];
        let mut s = Sequence { name: text(v, "name"), ..Sequence::default() };
        for t in list(stack, "children").iter().filter(|t| kind(t) == "Track") {
            let track = self.track(t);
            s.rate = s.rate.or_else(|| list(t, "children").iter().find_map(|c| rate_near(c["source_range"]["duration"]["rate"].as_f64()?)));
            if text(t, "kind").eq_ignore_ascii_case("audio") { s.audio.push(track) } else { s.video.insert(0, track) }
        }
        let markers = [stack].into_iter().chain(list(stack, "children")).flat_map(|v| list(v, "markers"));
        let mark = |m: &Value| {
            let (at, lasts) = range(&m["marked_range"])?;
            Some(Mark { lasts: lasting(Some(lasts), s.rate), color: MarkerColor::named(&text(m, "color")), ..Mark::new(at, text(m, "name")) })
        };
        s.markers = markers.filter_map(mark).collect();
        s.markers.sort_by_key(|m| m.at);
        self.edit.sequences.push(s);
    }

    fn track(&mut self, t: &Value) -> Track {
        let mut out = Track { name: text(t, "name"), muted: t["enabled"] == false, ..Track::default() };
        let mut at = Time::ZERO;
        // The one before, how much of it goes past the cut, and how much of the next comes before.
        let mut passage: Option<(Time, Time, String)> = None;
        let mut beside = false;
        for item in list(t, "children") {
            self.seen += 1;
            if self.seen > MOST {
                break;
            }
            match kind(item) {
                "Transition" => {
                    let part = |name: &str| time(&item[name]).unwrap_or_default().max(Time::ZERO);
                    passage = Some((part("in_offset"), part("out_offset"), text(item, "name")));
                    if let Some(last) = out.clips.last_mut().filter(|_| beside) {
                        last.length += part("out_offset");
                    }
                }
                "Gap" => {
                    let length = range(&item["source_range"]).map_or(Time::ZERO, |r| r.1);
                    if let Some((_, after, _)) = passage.take()
                        && let Some(last) = out.clips.last_mut().filter(|_| beside)
                    {
                        // It goes away over nothing.
                        last.fade_out = Some(Passage { length: after.max(Time(1)), look: None, curve: Curve::Linear });
                    }
                    (at, beside) = (at + length, false);
                }
                "Clip" | "Stack" | "Track" => {
                    let Some(mut clip) = self.clip(item, at) else { continue };
                    let length = clip.length;
                    if let Some((before, after, name)) = passage.take() {
                        let speed = if let Pace::Steady(s) = clip.pace { s } else { 1.0 };
                        // Not before the beginning of its media.
                        let lead = if speed > 0.0 { before.min(clip.take.scale(1.0 / speed)) } else { before }.min(at);
                        (clip.start, clip.length) = (clip.start - lead, clip.length + lead);
                        clip.take = (clip.take - lead.scale(speed)).max(Time::ZERO);
                        let look = match names::transition(&name, None) {
                            Look::Known(look) => Some(look),
                            Look::Dissolve => None,
                            Look::Foreign => {
                                count(&mut self.edit.report.transitions, &name);
                                None
                            }
                        };
                        let passage = Some(Passage { length: lead + after, look, curve: Curve::Linear });
                        *if beside { &mut clip.into } else { &mut clip.fade_in } = passage;
                    }
                    (at, beside) = (at + length, true);
                    out.clips.push(clip);
                }
                _ => {}
            }
        }
        if let (Some((_, after, _)), true) = (passage, beside)
            && let Some(last) = out.clips.last_mut()
        {
            last.fade_out = Some(Passage { length: after.max(Time(1)), look: None, curve: Curve::Linear });
        }
        out
    }

    fn clip(&mut self, v: &Value, at: Time) -> Option<Clip> {
        let name = text(v, "name");
        let chosen = v["active_media_reference_key"].as_str().unwrap_or("DEFAULT_MEDIA");
        let media = if v["media_references"].is_object() { &v["media_references"][chosen] } else { &v["media_reference"] };
        let there = range(&media["available_range"]);
        let (start, length) = range(&v["source_range"]).or(there)?;
        if length <= Time::ZERO {
            return None;
        }
        let source = match media["target_url"].as_str().filter(|_| kind(media) == "ExternalReference") {
            Some(url) => {
                let path = files::of_url(url);
                let known = self.edit.media.iter().position(|m| m.path == path);
                Source::File(known.unwrap_or_else(|| {
                    let named = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| name.clone());
                    self.edit.media.push(Media { name: named, path, length: there.map(|r| r.1).filter(|l| *l > Time::ZERO), ..Media::default() });
                    self.edit.media.len() - 1
                }))
            }
            None => {
                count(&mut self.edit.report.generators, &name);
                Source::Unknown(name.clone())
            }
        };
        let mut clip = Clip::new(&name, source, at, length);
        clip.take = (start - there.map_or(Time::ZERO, |r| r.0)).max(Time::ZERO);
        clip.off = v["enabled"] == false;
        for e in list(v, "effects").iter().filter(|e| e["enabled"] != false) {
            match kind(e) {
                "LinearTimeWarp" => clip.pace = Pace::Steady(e["time_scalar"].as_f64().filter(|s| s.is_finite() && s.abs() < 1e4).unwrap_or(1.0)),
                "FreezeFrame" => clip.pace = Pace::Steady(0.0),
                _ => count(&mut self.edit.report.effects, [&e["effect_name"], &e["name"]].into_iter().find_map(|n| n.as_str().filter(|n| !n.is_empty())).unwrap_or("?")),
            }
        }
        Some(clip)
    }
}
