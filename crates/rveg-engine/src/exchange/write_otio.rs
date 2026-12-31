//! Writing an OpenTimelineIO (`.otio`): tracks, clips that follow each other, gaps, transitions. It is
//! JSON, and says the cuts well; each program puts in it what it wants for the rest, which the others do not
//! read. So the rest is rendered before ([`bake`](super::bake)).

use rveg_core::{FrameRate, Time};
use serde_json::{Value, json};

use super::describe::Described;
use super::laid::{Cut, cuts, frame, rate_of, told};
use super::{Pace, Source, Track};

/// The document of an edit. `urls`: its files are said by URL, not by path.
pub fn write(d: &Described, urls: bool) -> String {
    let s = &d.edit.sequences[d.edit.main];
    let rate = rate_of(told(s.rate.unwrap_or(FrameRate::FPS_30)));
    let w = Writer { d, rate, urls };
    // The lowest one first; those that are turned off say so.
    let video = s.video.iter().rev().map(|t| w.track(t, "Video"));
    let tracks: Vec<Value> = video.chain(s.audio.iter().map(|t| w.track(t, "Audio"))).collect();
    let markers: Vec<Value> = s
        .markers
        .iter()
        .map(|m| {
            let (from, to) = (frame(rate, m.at), frame(rate, m.at + m.lasts));
            json!({ "OTIO_SCHEMA": "Marker.2", "metadata": {}, "name": m.label, "color": m.color.said(false), "marked_range": w.range(rate.time_of_frame(from), (to - from).max(1), rate) })
        })
        .collect();
    let stack = json!({ "OTIO_SCHEMA": "Stack.1", "metadata": {}, "name": "tracks", "source_range": null, "effects": [], "markers": markers, "enabled": true, "children": tracks });
    let all = json!({ "OTIO_SCHEMA": "Timeline.1", "metadata": {}, "name": s.name, "global_start_time": null, "tracks": stack });
    serde_json::to_string_pretty(&all).unwrap_or_default()
}

struct Writer<'a> {
    d: &'a Described,
    rate: FrameRate,
    urls: bool,
}

impl Writer<'_> {
    fn time(&self, t: Time, rate: FrameRate) -> Value {
        json!({ "OTIO_SCHEMA": "RationalTime.1", "rate": rate.fps(), "value": frame(rate, t) as f64 })
    }

    /// From `start`, for `n` frames of the timeline.
    fn range(&self, start: Time, n: i64, rate: FrameRate) -> Value {
        json!({ "OTIO_SCHEMA": "TimeRange.1", "start_time": self.time(start, rate), "duration": json!({ "OTIO_SCHEMA": "RationalTime.1", "rate": self.rate.fps(), "value": n as f64 }) })
    }

    fn track(&self, t: &Track, kind: &str) -> Value {
        let mut children = Vec::new();
        let mut last = 0;
        for cut in cuts(t, self.rate) {
            let Some(clip) = self.clip(&cut) else { continue };
            if cut.start > last {
                children.push(json!({ "OTIO_SCHEMA": "Gap.1", "metadata": {}, "name": "", "source_range": self.range(Time::ZERO, cut.start - last, self.rate), "effects": [], "markers": [], "enabled": true }));
            } else if let Some((_, n)) = cut.into.filter(|i| i.1 > 1) {
                let part = |n: i64| self.time(self.rate.time_of_frame(n), self.rate);
                children.push(json!({ "OTIO_SCHEMA": "Transition.1", "metadata": {}, "name": "Cross Dissolve", "transition_type": "SMPTE_Dissolve", "in_offset": part(n / 2), "out_offset": part(n - n / 2) }));
            }
            last = cut.end;
            children.push(clip);
        }
        json!({ "OTIO_SCHEMA": "Track.1", "metadata": {}, "name": t.name, "kind": kind, "source_range": null, "effects": [], "markers": [], "enabled": !t.muted, "children": children })
    }

    fn clip(&self, cut: &Cut) -> Option<Value> {
        let c = cut.clip;
        let Source::File(i) = c.source else { return None };
        let (m, f) = (&self.d.edit.media[i], self.d.facts[i].as_ref());
        let still = f.is_some_and(|f| f.still);
        let begin = self.rate.time_of_frame(cut.start) - c.start;
        let speed = if let Pace::Steady(s) = c.pace { s } else { 1.0 };
        let take = if still { Time::ZERO } else { c.take + begin.scale(speed) };
        // In frames of the timeline when that is one of them, otherwise in those of its media.
        let own = m.rate.filter(|_| m.size.is_some() && (self.rate.time_of_frame(frame(self.rate, take)) - take).seconds().abs() > 1e-4).map_or(self.rate, |r| rate_of(told(r)));
        let path = m.path.to_string_lossy().replace('\\', "/");
        let path = path.strip_prefix("//?/").unwrap_or(&path).to_owned();
        let there = m.length.filter(|_| !still).map(|l| self.range(Time::ZERO, frame(self.rate, l), self.rate));
        let media = json!({ "OTIO_SCHEMA": "ExternalReference.1", "metadata": {}, "name": m.name, "available_range": there, "available_image_bounds": null, "target_url": if self.urls { super::write_fcp7::url(&m.path).replacen("file://localhost", "file://", 1) } else { path } });
        let effects = if (speed - 1.0).abs() < 1e-6 || still { json!([]) } else { json!([{ "OTIO_SCHEMA": "LinearTimeWarp.1", "metadata": {}, "name": "", "effect_name": "LinearTimeWarp", "time_scalar": speed }]) };
        Some(json!({
            "OTIO_SCHEMA": "Clip.2", "metadata": {}, "name": c.name, "source_range": self.range(take, cut.end - cut.start, own), "effects": effects, "markers": [], "enabled": !c.off,
            "media_references": { "DEFAULT_MEDIA": media }, "active_media_reference_key": "DEFAULT_MEDIA",
        }))
    }
}
