//! The projects of CapCut. [`write_capcut`](super::write_capcut) says how they count.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use rveg_core::{Curve, Handles, Time};
use serde_json::Value;

use super::bends::piece;
use super::names::{self, Look};
use super::report::count;
use super::write_capcut::{POINT, blend_of, lines_of, look_of};
use super::{Basis, Clip, Edit, Framing, Keys, Media, Pace, Passage, Sequence, Source, Title, Track, seconds};

/// What stands for the folder of the project in the paths of its files.
const HERE: &str = "##_draftpath_placeholder";

/// The largest number of its clips.
const MOST: usize = 100_000;

pub fn is(v: &Value) -> bool {
    v["tracks"].is_array() && v["materials"].is_object()
}

/// The paths of its files that start from its folder, `folder`.
pub fn placed(edit: &mut Edit, folder: &Path) {
    for m in &mut edit.media {
        let text = m.path.to_string_lossy().into_owned();
        if let Some((_, rest)) = text.strip_prefix(HERE).and_then(|t| t.split_once(['/', '\\'])) {
            m.path = folder.join(rest);
        }
    }
}

fn list<'a>(v: &'a Value, name: &str) -> &'a [Value] {
    v[name].as_array().map_or(&[], Vec::as_slice)
}

fn text<'a>(v: &'a Value, name: &str) -> &'a str {
    v[name].as_str().unwrap_or_default()
}

/// A number, `usual` where there is none.
fn real(v: &Value, usual: f64) -> f64 {
    v.as_f64().filter(|x| x.is_finite() && x.abs() < 1e12).unwrap_or(usual)
}

/// Of microseconds.
fn time(v: &Value) -> Time {
    seconds(real(v, 0.0) / 1e6)
}

fn range(v: &Value) -> (Time, Time) {
    (time(&v["start"]), time(&v["duration"]))
}

/// What a clip refers to, by kind.
type Refs<'a> = Vec<(&'a str, &'a Value)>;

struct Reader<'a> {
    /// By their identifiers, with their kinds.
    materials: HashMap<&'a str, (&'a str, &'a Value)>,
    size: (f64, f64),
    media_at: HashMap<&'a str, usize>,
    links: u64,
    seen: usize,
    edit: Edit,
}

pub fn read(root: &Value) -> Edit {
    let kinds = root["materials"].as_object().into_iter().flatten();
    let materials = kinds.flat_map(|(kind, all)| all.as_array().into_iter().flatten().filter_map(move |m| Some((m["id"].as_str()?, (kind.as_str(), m))))).collect();
    let canvas = &root["canvas_config"];
    let side = |name: &str, usual: f64| real(&canvas[name], usual).clamp(1.0, 20_000.0).round();
    let size = (side("width", 1920.0), side("height", 1080.0));
    let mut r = Reader { materials, size, media_at: HashMap::new(), links: 0, seen: 0, edit: Edit { mono_low: true, ..Edit::default() } };
    let mut s = Sequence { name: text(root, "name").to_owned(), size: Some((size.0 as u32, size.1 as u32)), rate: super::otio::rate_near(real(&root["fps"], 30.0)), ..Sequence::default() };
    let mut sounds = Vec::new();
    for t in list(root, "tracks") {
        let kind = text(t, "type");
        let mut track = Track { name: text(t, "name").to_owned(), muted: real(&t["attribute"], 0.0) as i64 & 1 == 1, ..Track::default() };
        let mut own = track.clone();
        match kind {
            "video" => r.pictures(t, &mut track.clips, &mut own.clips),
            "text" => track.clips.extend(list(t, "segments").iter().filter_map(|c| r.words(c))),
            "audio" => own.clips.extend(list(t, "segments").iter().filter_map(|c| r.sound(c))),
            _ => list(t, "segments").iter().for_each(|c| r.stays(kind, c)),
        }
        // The lowest one first, there.
        if !track.clips.is_empty() {
            s.video.insert(0, track);
        }
        if !own.clips.is_empty() {
            sounds.push(own);
        }
    }
    s.audio = sounds;
    r.edit.sequences.push(s);
    r.edit
}

impl<'a> Reader<'a> {
    /// Something that is only named.
    fn stays(&mut self, kind: &str, c: &Value) {
        let name = self.materials.get(text(c, "material_id")).map(|m| text(m.1, "name")).filter(|n| !n.is_empty()).unwrap_or(kind).to_owned();
        count(if kind == "sticker" { &mut self.edit.report.generators } else { &mut self.edit.report.effects }, &name);
    }

    fn refs(&self, c: &'a Value) -> Refs<'a> {
        list(c, "extra_material_refs").iter().filter_map(|id| self.materials.get(id.as_str()?).copied()).collect()
    }

    fn file(&mut self, id: &'a str, m: &'a Value, picture: bool) -> usize {
        if let Some(at) = self.media_at.get(id) {
            return *at;
        }
        let path = PathBuf::from(text(m, "path"));
        // The same file may be there twice, with another part of its picture.
        if let Some(at) = self.edit.media.iter().position(|m| m.path == path && !path.as_os_str().is_empty()) {
            self.media_at.insert(id, at);
            return at;
        }
        let name = [text(m, "material_name"), text(m, "name")].into_iter().find(|n| !n.is_empty()).unwrap_or_default().to_owned();
        let size = (real(&m["width"], 0.0) as u32, real(&m["height"], 0.0) as u32);
        let length = Some(time(&m["duration"])).filter(|d| *d > Time::ZERO && text(m, "type") != "photo");
        self.edit.media.push(Media { name, path, size: Some(size).filter(|s| picture && s.0 > 0 && s.1 > 0), length, ..Media::default() });
        self.media_at.insert(id, self.edit.media.len() - 1);
        self.edit.media.len() - 1
    }

    /// The clip `c` of something, and how it goes through it.
    fn clip(&mut self, c: &'a Value, name: &str, source: Source, refs: &Refs) -> Option<(Clip, Way)> {
        self.seen += 1;
        let (start, length) = range(&c["target_timerange"]);
        if length <= Time::ZERO || self.seen > MOST {
            return None;
        }
        let mut clip = Clip::new(name, source, start.max(Time::ZERO), length);
        let (take, long) = range(&c["source_timerange"]);
        clip.take = take.max(Time::ZERO);
        let speed = refs.iter().find(|r| r.0 == "speeds").map(|r| r.1);
        let points: Vec<(f64, f64)> = speed.filter(|s| real(&s["mode"], 0.0) == 1.0).map(|s| list(&s["curve_speed"], "speed_points").iter().map(|p| (real(&p["x"], 0.0).clamp(0.0, 1.0), real(&p["y"], 1.0).clamp(0.01, 100.0))).collect()).unwrap_or_default();
        let mut way = Way { take, speed: real(&c["speed"], 1.0).clamp(0.001, 1000.0), curve: Vec::new() };
        if points.len() > 1 {
            let mut at = (0.0, 0.0);
            way.curve.push((0.0, 0.0, points[0].1));
            for k in points.windows(2) {
                let dx = (k[1].0 - k[0].0).max(0.0) * long.seconds();
                at = (at.0 + dx / ((k[0].1 + k[1].1) / 2.0), at.1 + dx);
                way.curve.push((at.0, at.1, k[1].1));
            }
            clip.pace = Pace::of(way.curve.iter().map(|k| (seconds(k.0), k.2, Curve::Linear)).collect());
        } else {
            clip.pace = Pace::Steady(if c["reverse"] == true { -way.speed } else { way.speed });
        }
        if c["reverse"] == true {
            clip.take = take + long;
        }
        clip.off = c["visible"] == false;
        Some((clip, way))
    }

    fn pictures(&mut self, t: &'a Value, clips: &mut Vec<Clip>, sounds: &mut Vec<Clip>) {
        // The transition with the next one.
        let mut leaves: Option<(Time, Passage)> = None;
        for c in list(t, "segments") {
            let refs = self.refs(c);
            let (id, before) = (text(c, "material_id"), leaves.take());
            let Some((_, m)) = self.materials.get(id).copied().filter(|m| m.0 == "videos") else {
                self.stays("video", c);
                continue;
            };
            let at = self.file(id, m, true);
            let name = self.edit.media[at].name.clone();
            let Some((mut clip, way)) = self.clip(c, &name, Source::File(at), &refs) else { continue };
            for (kind, m) in &refs {
                match *kind {
                    "transitions" => {
                        let length = time(&m["duration"]);
                        let look = look_of(text(m, "effect_id")).unwrap_or_else(|| names::transition(text(m, "name"), None));
                        if look == Look::Foreign {
                            count(&mut self.edit.report.transitions, text(m, "name"));
                        }
                        let look = if let Look::Known(p) = look { Some(p) } else { None };
                        leaves = (length > Time::ZERO).then_some((clip.end(), Passage { length, look, curve: Curve::Linear }));
                    }
                    "effects" if text(m, "type") == "mix_mode" => match blend_of(text(m, "resource_id")).or_else(|| names::blend(text(m, "name"))) {
                        Some(mode) => clip.blend = mode,
                        None => count(&mut self.edit.report.effects, text(m, "name")),
                    },
                    "effects" | "video_effects" | "audio_effects" | "chromas" | "common_mask" => count(&mut self.edit.report.effects, [text(m, "name"), *kind].into_iter().find(|n| !n.is_empty()).unwrap_or_default()),
                    "material_animations" => list(m, "animations").iter().for_each(|a| count(&mut self.edit.report.effects, text(a, "name"))),
                    _ => {}
                }
            }
            self.framed(&mut clip, c, &way, &m["crop"]);
            let volume = self.volume(c, &way);
            let sound = (m["has_audio"] == true && volume.iter().any(|k| k.1 > 0.0) && text(m, "type") != "photo").then(|| {
                let mut s = Clip { framing: Framing::new(Basis::Fit), crop: Default::default(), opacity: Vec::new(), fx: Vec::new(), blend: Default::default(), ..clip.clone() };
                (s.fade_in, s.fade_out) = fades(&refs);
                s.gain = usual(volume, 1.0);
                s
            });
            self.links += 1;
            for (mut clip, to) in [(Some(clip), &mut *clips), (sound, &mut *sounds)].into_iter().filter_map(|(c, to)| Some((c?, to))) {
                clip.link = Some(self.links);
                let last = to.last_mut().filter(|l| before.as_ref().is_some_and(|b| b.0 == l.end()) && (l.end() - clip.start).seconds().abs() < 1e-3);
                if let (Some((_, p)), Some(last)) = (&before, last) {
                    // Both are there all along it.
                    let half = p.length.scale(0.5);
                    let speed = way.speed_at(0.0);
                    let lead = half.min(clip.start);
                    last.length += half;
                    (clip.start, clip.length, clip.take) = (clip.start - lead, clip.length + lead, (clip.take - lead.scale(speed)).max(Time::ZERO));
                    let later = |keys: &mut dyn Iterator<Item = &mut Time>| keys.for_each(|t| *t += lead);
                    later(&mut clip.framing.scale.iter_mut().map(|k| &mut k.0));
                    later(&mut clip.framing.place.iter_mut().map(|k| &mut k.0));
                    later(&mut clip.framing.turn.iter_mut().map(|k| &mut k.0));
                    later(&mut clip.opacity.iter_mut().chain(&mut clip.gain).map(|k| &mut k.0));
                    if let Pace::Changing(keys) = &mut clip.pace {
                        later(&mut keys.iter_mut().map(|k| &mut k.0));
                    }
                    clip.into = Some(Passage { length: half + lead, ..p.clone() });
                }
                to.push(clip);
            }
        }
    }

    /// The points of the setting `name` of `c`, in the time of the clip.
    fn keys(&self, c: &Value, name: &str, way: &Way) -> Keys<f64> {
        let mut all: Vec<&Value> = list(c, "common_keyframes").iter().filter(|k| text(k, "property_type") == name).flat_map(|k| list(k, "keyframe_list")).collect();
        let at = |k: &Value| real(&k["time_offset"], 0.0);
        all.sort_by(|a, b| at(a).total_cmp(&at(b)));
        let mut out = Keys::new();
        for (i, k) in all.iter().enumerate() {
            let (v, next) = (real(&k["values"][0], 0.0), all.get(i + 1));
            let own = next.map(|b| bend(k, b, at(b) - at(k), real(&b["values"][0], 0.0) - v));
            out.push((way.when(at(k) / 1e6), v, own.unwrap_or_default().unwrap_or(Curve::Linear)));
            // Away and back to where it was: no curve from one value to the same says it.
            if let (Some(None), Some(b)) = (own, next)
                && let Some(h) = handles(k, b, at(b) - at(k))
            {
                out.extend((1..16).map(|n| f64::from(n) / 16.0).map(|x| (way.when((at(k) + (at(b) - at(k)) * x) / 1e6), h.at(v, v, x), Curve::Linear)));
            }
        }
        out
    }

    fn volume(&self, c: &Value, way: &Way) -> Keys<f32> {
        let gain = |v: f64| v.clamp(0.0, 1000.0) as f32;
        let keys = self.keys(c, "KFTypeVolume", way);
        if keys.is_empty() { vec![(Time::ZERO, gain(real(&c["volume"], 1.0)), Curve::Linear)] } else { keys.into_iter().map(|(t, v, c)| (t, gain(v), c)).collect() }
    }

    /// Where the picture of `c` is.
    fn framed(&self, clip: &mut Clip, c: &Value, way: &Way, crop: &Value) {
        let own = &c["clip"];
        let f = &mut clip.framing;
        let corner = |name: &str, usual: f64| real(&crop[name], usual).clamp(0.0, 1.0);
        let part = [corner("upper_left_x", 0.0), corner("upper_left_y", 0.0), corner("lower_right_x", 1.0), corner("lower_right_y", 1.0)];
        if part != [0.0, 0.0, 1.0, 1.0] && part[0] < part[2] && part[1] < part[3] {
            f.part = vec![(Time::ZERO, part, Curve::Linear)];
        }
        let flip = (if own["flip"]["horizontal"] == true { -1.0 } else { 1.0 }, if own["flip"]["vertical"] == true { -1.0 } else { 1.0 });
        let fixed = (real(&own["scale"]["x"], 1.0), real(&own["scale"]["y"], 1.0));
        let (across, down) = (self.keys(c, "KFTypeScaleX", way), self.keys(c, "KFTypeScaleY", way));
        // One size for both, unless it says otherwise.
        let down = if down.is_empty() && c["uniform_scale"]["on"] != false { across.clone() } else { down };
        let scale = together(&across, &down, fixed).into_iter().map(|(t, v, c)| (t, (v.0 * flip.0, v.1 * flip.1), c)).collect();
        f.scale = usual(scale, (1.0, 1.0));
        let (w, h) = (self.size.0 / 2.0, self.size.1 / 2.0);
        let fixed = (real(&own["transform"]["x"], 0.0), real(&own["transform"]["y"], 0.0));
        let place = together(&self.keys(c, "KFTypePositionX", way), &self.keys(c, "KFTypePositionY", way), fixed).into_iter().map(|(t, v, c)| (t, (v.0 * w, -v.1 * h), c)).collect();
        f.place = usual(place, (0.0, 0.0));
        let one = |name: &str, fixed: f64| -> Keys<f64> { Some(self.keys(c, name, way)).filter(|k| !k.is_empty()).unwrap_or_else(|| vec![(Time::ZERO, fixed, Curve::Linear)]) };
        f.turn = usual(one("KFTypeRotation", real(&own["rotation"], 0.0)), 0.0);
        clip.opacity = usual(one("KFTypeAlpha", real(&own["alpha"], 1.0)).into_iter().map(|(t, v, c)| (t, v.clamp(0.0, 1.0) as f32, c)).collect(), 1.0);
    }

    fn sound(&mut self, c: &'a Value) -> Option<Clip> {
        let refs = self.refs(c);
        let id = text(c, "material_id");
        let (_, m) = self.materials.get(id).copied().filter(|m| m.0 == "audios")?;
        let at = self.file(id, m, false);
        let name = self.edit.media[at].name.clone();
        let (mut clip, way) = self.clip(c, &name, Source::File(at), &refs)?;
        (clip.fade_in, clip.fade_out) = fades(&refs);
        clip.gain = usual(self.volume(c, &way), 1.0);
        refs.iter().filter(|r| r.0 == "audio_effects").for_each(|r| count(&mut self.edit.report.effects, text(r.1, "name")));
        Some(clip)
    }

    fn words(&mut self, c: &'a Value) -> Option<Clip> {
        let (_, m) = self.materials.get(text(c, "material_id")).copied()?;
        let content: Value = serde_json::from_str(text(m, "content")).unwrap_or_default();
        // Written as it is in the oldest ones.
        let said = content["text"].as_str().unwrap_or_else(|| text(m, "content")).to_owned();
        let style = &content["styles"][0];
        let solid = &style["fill"]["content"]["solid"]["color"];
        let mut t = Title { text: said, align: real(&m["alignment"], 1.0).clamp(0.0, 2.0) as u32, weight: if style["bold"] == true { 700 } else { 400 }, italic: style["italic"] == true, ..Title::default() };
        t.color = std::array::from_fn(|i| if i == 3 { 1.0 } else { real(&solid[i], 1.0).clamp(0.0, 1.0) as f32 });
        let path = text(&style["font"], "path").to_owned();
        let face = rveg_video::font::families().iter().find_map(|f| Some((f, f.faces.iter().find(|x| super::write_capcut::slashes(&x.path).eq_ignore_ascii_case(&path))?)));
        if let Some((family, face)) = face {
            t.font = Some(family.name.clone());
            (t.weight, t.italic) = (t.weight.max(face.info.weight), t.italic || face.info.italic);
        }
        let face = rveg_video::font::face(t.font.as_deref().unwrap_or_default(), t.weight, t.italic);
        let lines = lines_of(face.as_deref());
        t.tracking = (real(&m["letter_spacing"], 0.0) * lines.theirs) as f32;
        t.leading = (lines.theirs * (1.0 + real(&m["line_spacing"], 0.02)) / lines.ours).clamp(0.5, 3.0) as f32;
        t.size = (real(&style["size"], real(&m["font_size"], 15.0)) * POINT / lines.theirs * self.size.0 / self.size.1).clamp(0.002, 2.0) as f32;
        let name: String = t.text.split_whitespace().collect::<Vec<_>>().join(" ").chars().take(40).collect();
        let (mut clip, way) = self.clip(c, &name, Source::Titles(Vec::new()), &Vec::new())?;
        (clip.take, clip.pace) = (Time::ZERO, Pace::Steady(1.0));
        self.framed(&mut clip, c, &way, &Value::Null);
        let f = &mut clip.framing;
        if f.scale.len() < 2 && f.place.len() < 2 && f.turn.is_empty() {
            t.size *= f.scale.first().map_or(1.0, |k| k.1.1) as f32;
            t.place = f.place.first().map_or((0.0, 0.0), |k| ((100.0 * k.1.0 / self.size.0) as f32, (100.0 * k.1.1 / self.size.1) as f32));
            *f = Framing::new(Basis::Fit);
        }
        t.place.1 -= 100.0 * t.size * lines.drop as f32;
        clip.source = Source::Titles(vec![t]);
        self.edit.report.titles += 1;
        Some(clip)
    }
}

/// How a clip goes through its media: its place in it, by the time, in seconds.
struct Way {
    take: Time,
    speed: f64,
    /// When, how far in its part of the media, and how fast.
    curve: Vec<(f64, f64, f64)>,
}

impl Way {
    fn speed_at(&self, t: f64) -> f64 {
        self.curve.iter().rev().find(|k| k.0 <= t).map_or(self.speed, |k| k.2)
    }

    /// The instant of the clip when it is at `x` in its media.
    fn when(&self, x: f64) -> Time {
        let x = x - self.take.seconds();
        if let Some(k) = self.curve.windows(2).find(|k| x <= k[1].1) {
            // The speed goes evenly from one to the other.
            let (dt, a, b) = (k[1].0 - k[0].0, k[0].2, k[1].2);
            let (gain, far) = ((b - a) / dt.max(1e-9), (x - k[0].1).max(0.0));
            let t = if gain.abs() < 1e-9 { far / a } else { ((a * a + 2.0 * gain * far).max(0.0).sqrt() - a) / gain };
            return seconds(k[0].0 + t);
        }
        seconds(x / self.speed)
    }
}

/// The handles between the points `a` and `b`, `long` microseconds apart: that of the first after it, that of the second
/// before it, each as far above its own. `None`: straight.
fn handles(a: &Value, b: &Value, long: f64) -> Option<Handles> {
    let of = |v: &Value| (real(&v["x"], 0.0), real(&v["y"], 0.0));
    let (right, left) = (of(&a["right_control"]), of(&b["left_control"]));
    (long > 0.0 && (right, left) != ((0.0, 0.0), (0.0, 0.0))).then(|| Handles::new([right.0 / long, right.1], [1.0 + left.0 / long, left.1]))
}

/// The curve between them, as they are `rise` apart; `None`: it goes away and comes back.
fn bend(a: &Value, b: &Value, long: f64, rise: f64) -> Option<Curve> {
    let Some(h) = handles(a, b, long) else { return Some(Curve::Linear) };
    if h.leave()[1].abs().max(h.arrive()[1].abs()) > 1e3 * rise.abs() {
        return None;
    }
    Some(if rise == 0.0 { Curve::Linear } else { Curve::Free(h.scaled(1.0 / rise)) })
}

/// The points of two numbers that go together; `fixed`: what they are without.
fn together(a: &Keys<f64>, b: &Keys<f64>, fixed: (f64, f64)) -> Keys<(f64, f64)> {
    let mut times: Vec<Time> = a.iter().chain(b).map(|k| k.0).collect();
    times.sort();
    times.dedup();
    if times.is_empty() {
        times.push(Time::ZERO);
    }
    let of = |keys: &Keys<f64>, t: Time, fixed: f64| super::build::value(keys, t, fixed, |a, b, x| a + (b - a) * x);
    let both = |t: Time| (of(a, t, fixed.0), of(b, t, fixed.1));
    // How a number goes between two of these instants.
    let way = |keys: &Keys<f64>, from: Time, to: Time| {
        let i = keys.partition_point(|k| k.0 <= from).checked_sub(1)?;
        let (a, b) = (&keys[i], keys.get(i + 1)?);
        let part = |t: Time| (t - a.0).0 as f64 / (b.0 - a.0).0.max(1) as f64;
        (a.1 != b.1).then(|| piece(a.2, part(from), part(to)))
    };
    let near = |a: Curve, b: Curve| (1..8).map(|k| f64::from(k) / 8.0).all(|x| (a.shape(x) - b.shape(x)).abs() < 2e-3);
    let mut out = Keys::new();
    for (i, t) in times.iter().enumerate() {
        let curve = match times.get(i + 1).map(|next| (way(a, *t, *next), way(b, *t, *next))) {
            Some((Some(a), Some(b))) if !near(a, b) => None,
            Some((Some(c), _) | (None, Some(c))) => Some(c),
            _ => Some(Curve::Linear),
        };
        out.push((*t, both(*t), curve.unwrap_or(Curve::Linear)));
        // Each has a way of its own.
        if curve.is_none() {
            let long = times[i + 1] - *t;
            out.extend((1..24).map(|k| *t + long.scale(f64::from(k) / 24.0)).map(|t| (t, both(t), Curve::Linear)));
        }
    }
    out
}

/// `keys`, or none when they say nothing.
fn usual<T: Copy + PartialEq>(keys: Keys<T>, usual: T) -> Keys<T> {
    match keys.as_slice() {
        [one] if one.1 == usual => Vec::new(),
        _ => keys,
    }
}

fn fades(refs: &Refs) -> (Option<Passage>, Option<Passage>) {
    let own = refs.iter().find(|r| r.0 == "audio_fades").map(|r| r.1);
    let fade = |name: &str| own.map(|f| time(&f[name])).filter(|l| *l > Time::ZERO).map(|length| Passage { length, look: None, curve: Curve::Linear });
    (fade("fade_in_duration"), fade("fade_out_duration"))
}
