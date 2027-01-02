//! A montage to make again with other clips: its cuts, its speed ramps, its effects and its music,
//! with empty places ([`crate::slots`]) where the clips were.
//!
//! In one file, to be given to others: a ZIP file with what it is (`template.json`), its project,
//! a few of its pictures, and the files it needs — a logo, a music, a LUT. Of the clips of its
//! maker, only what the cover shows is in it: no path, no name, nothing that was said in them.

use std::collections::{HashMap, HashSet};
use std::path::{Component, Path, PathBuf};

use rveg_audio::source::METRONOME_ID;
use rveg_core::params::values;
use rveg_core::{PluginRef, Time, tr};
use rveg_media::Series;
use rveg_video::color::Grade;
use rveg_video::png;
use serde::{Deserialize, Serialize};

use crate::archive::{self, Archive, Content};
use crate::beats::{self, Beats};
use crate::model::{Id, MediaSource, Project, ProjectSettings, Shared, VideoTrack};
use crate::runtime::Runtime;
use crate::{document, remusic, slots, takes};

/// The extension of these files.
pub const EXTENSION: &str = "rvegt";

const FORMAT: &str = "rustyveg-template";
const VERSION: u32 = 1;

/// The most a project, and a cover, take in a file that is read.
const PROJECT_WITHIN: u64 = 128 << 20;
const COVER_WITHIN: u64 = 16 << 20;
const COVER_PIXELS: usize = 8 << 20;

/// What a template file may bring, by extension: nothing that runs.
const BRINGS: [&str; 53] = [
    "mp4", "mov", "mkv", "webm", "avi", "m4v", "mxf", "ts", "m2t", "mts", "m2ts", "wmv", "flv", "f4v", "mpg", "mpeg", "m2v", "vob", "mod", "tod", "dv", "ogv", "3gp", "gif", "png", "jpg", "jpeg", "webp", "bmp", "tif", "tiff", "exr", "hdr", "dpx", "tga", "jp2", "cin", "sgi", "ppm", "pgm", "pnm", "wav", "mp3", "flac", "ogg", "opus", "m4a", "aac", "aif", "aiff", "wma", "mka", "cube",
];

/// A template can come with files of this extension.
pub fn may_bring(extension: &str) -> bool {
    BRINGS.contains(&extension.to_lowercase().as_str())
}

/// What a template is, without opening its project.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct About {
    format: String,
    version: u32,
    pub name: String,
    /// How many clips it takes.
    pub places: usize,
    /// How long it lasts, in seconds.
    pub seconds: f64,
    pub width: u32,
    pub height: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bpm: Option<f64>,
    /// The pictures of its cover, side by side in `cover.png`.
    #[serde(default)]
    pub pictures: u32,
}

impl About {
    pub fn of(p: &Project, rt: &Runtime, name: &str) -> About {
        let places = slots::all(p, rt).iter().filter(|s| !s.stays).count();
        let bpm = remusic::music(p, rt).and_then(|m| p.media_item(m)?.beats.as_ref()).map(|b| b.bpm);
        About { format: FORMAT.into(), version: VERSION, name: name.to_owned(), places, seconds: montage_end(p, rt).seconds(), width: p.settings.width, height: p.settings.height, bpm, pictures: 0 }
    }
}

/// Where its last picture ends (its music may go on).
pub fn montage_end(p: &Project, _: &Runtime) -> Time {
    let end = p.video_tracks.iter().flat_map(|t| t.on()).map(|e| e.end()).max();
    end.unwrap_or_else(|| p.ends())
}

/// Pictures side by side, all of the same size: 8-bit RGB.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Cover {
    /// Size of each.
    pub width: u32,
    pub height: u32,
    pub pictures: Vec<Vec<u8>>,
}

impl Cover {
    fn to_png(&self) -> Vec<u8> {
        let row = self.width as usize * 3;
        let mut all = Vec::with_capacity(row * self.height as usize * self.pictures.len());
        for y in 0..self.height as usize {
            self.pictures.iter().for_each(|p| all.extend_from_slice(&p[y * row..(y + 1) * row]));
        }
        png::encode_rgb8(self.width * self.pictures.len() as u32, self.height, &all)
    }

    fn from_png(data: &[u8], count: u32) -> Option<Cover> {
        let (w, height, all) = png::decode_rgb8(data, COVER_PIXELS)?;
        if count == 0 || w % count != 0 {
            return None;
        }
        let (width, row) = (w / count, w as usize * 3);
        let part = width as usize * 3;
        let one = |n: usize| (0..height as usize).flat_map(|y| &all[y * row + n * part..y * row + (n + 1) * part]).copied().collect();
        Some(Cover { width, height, pictures: (0..count as usize).map(one).collect() })
    }
}

/// The files that go with a montage when it becomes a template: what stays in it and what is heard
/// in it. Each with its media. The timelines inside it stay as they are.
pub fn brings(p: &Project, rt: &Runtime) -> Vec<(Id, PathBuf)> {
    let places: HashSet<Id> = slots::all(p, rt).iter().filter(|s| !s.stays).map(|s| s.media).collect();
    let (used, inside) = (p.shown_in(p.open_timeline), inside_others(p));
    p.media.iter().filter(|m| used.contains(&m.id) && (!places.contains(&m.id) || inside.contains(&m.id))).flat_map(|m| {
        // Of numbered pictures, the first that is there stands for all of them.
        let first = m.series(rt).and_then(|s| s.files().next());
        let own = first.is_some() as usize;
        first.into_iter().chain(m.files().skip(own).map(|path| rt.resolve(path))).map(|path| (m.id, path)).collect::<Vec<_>>()
    }).collect()
}

/// The media shown by the timelines inside the one that is open.
fn inside_others(p: &Project) -> HashSet<Id> {
    p.shown_in(p.open_timeline).into_iter().filter(|id| p.is_timeline(*id)).flat_map(|id| p.shown_in(Some(id))).collect()
}

/// A template ready to be written.
#[derive(Clone, Debug)]
pub struct Made {
    pub project: Project,
    /// The files it brings, and their names in it.
    pub files: Vec<(PathBuf, String)>,
}

impl Made {
    /// What its files weigh, in bytes.
    pub fn weight(&self) -> u64 {
        self.files.iter().filter_map(|(path, _)| std::fs::metadata(path).ok()).map(|m| m.len()).sum()
    }
}

/// Every grade of a project, on all its timelines.
pub(crate) fn grades(p: &mut Project) -> impl Iterator<Item = &mut Grade> {
    fn all<'a>(tracks: &'a mut [VideoTrack], output: &'a mut Option<Grade>) -> impl Iterator<Item = &'a mut Grade> {
        tracks.iter_mut().flat_map(|t| t.grade.iter_mut().chain(t.events.iter_mut().flat_map(|e| &mut e.grade))).chain(output)
    }
    let others = p.timelines.iter_mut().map(Shared::make_mut).flat_map(|t| all(&mut t.video_tracks, &mut t.video_output_grade));
    all(&mut p.video_tracks, &mut p.video_output_grade).chain(others)
}

/// The template of a montage: empty places instead of its clips. The media `without` are left out;
/// a metronome keeps the tempo of the music when it is one of them.
pub fn make(p: &Project, rt: &Runtime, without: &HashSet<Id>) -> Made {
    let mut p = p.clone();
    // Only what plays: a template has nothing to choose from.
    p.each_timeline_mut(takes::forget_all);
    let unread: Vec<Id> = p.media.iter().filter(|m| m.apart.iter().any(|a| !rt.resolve(&a.path).is_file())).map(|m| m.id).collect();
    for m in unread {
        crate::apart::forget(&mut p, rt, m);
    }
    crate::timelines::keep_shown(&mut p);
    let music = remusic::music(&p, rt);
    // The clips go.
    let mut gone: HashSet<Id> = HashSet::new();
    for s in slots::all(&p, rt).into_iter().filter(|s| !s.stays && !s.empty) {
        slots::empty(&mut p, rt, &s.clips);
        gone.insert(s.media);
    }
    let staying: HashSet<Id> = p.video_tracks.iter().flat_map(|t| &t.events).map(|e| e.media).collect();
    // What was said in them, set apart from them, too.
    gone.retain(|m| !staying.contains(m));
    if let Some(m) = music.filter(|m| without.contains(m)) {
        keep_time(&mut p, m);
    }
    p.video_tracks.iter_mut().for_each(|t| t.events.retain(|e| !gone.contains(&e.media)));
    p.audio_tracks.iter_mut().for_each(|t| t.events.retain(|e| !gone.contains(&e.media)));
    // A file that is not there any more cannot be given.
    let lost = brings(&p, rt).into_iter().filter(|(_, path)| !path.is_file()).map(|(id, _)| id);
    let nowhere: Vec<Id> = without.iter().copied().chain(lost).collect();
    crate::timelines::remove_media(&mut p, &nowhere);
    let used = p.shown_in(p.open_timeline);
    p.media.retain(|m| used.contains(&m.id) || Some(m.id) == p.open_timeline);

    let mut files: Vec<(PathBuf, String)> = Vec::new();
    let mut named = |path: PathBuf| match files.iter().find(|(p, _)| *p == path) {
        Some((_, name)) => name.clone(),
        None => {
            let name = path.file_name().map_or_else(|| "file".into(), |n| n.to_string_lossy().into_owned());
            let name = format!("files/{}-{}", files.len() + 1, clean(&name));
            files.push((path, name.clone()));
            name
        }
    };
    let series: HashMap<Id, Series> = p.media.iter().filter_map(|m| Some((m.id, m.series(rt)?))).collect();
    for m in &mut p.media {
        let own = usize::from(series.contains_key(&m.id));
        for path in m.files_mut().skip(own) {
            *path = named(rt.resolve(path)).into();
        }
        m.parts.clear();
        m.transcripts.clear();
        m.talk.clear();
    }
    for g in grades(&mut p) {
        let file = g.lut.as_ref().map(|l| rt.resolve(Path::new(&l.path)));
        match (file, &mut g.lut) {
            (Some(file), Some(lut)) if file.is_file() => lut.path = named(file),
            _ => g.lut = None,
        }
    }
    // Numbered pictures share the number that goes before a name: this is how they are found together.
    let mut done: HashMap<PathBuf, String> = HashMap::new();
    for m in &mut p.media {
        let (Some(series), MediaSource::File { path }) = (series.get(&m.id), &mut m.source) else { continue };
        let place = done.entry(series.first()).or_insert_with(|| {
            let group = files.len() + 1;
            let all: Vec<(PathBuf, String)> = series.files_named(&short(series.prefix())).map(|(from, name)| (from, format!("files/{group}-{name}"))).collect();
            let first = all.first().map(|f| f.1.clone()).unwrap_or_default();
            files.extend(all);
            first
        });
        *path = PathBuf::from(&*place);
    }
    slots::number_cards(&mut p, rt);
    Made { project: p, files }
}

/// A metronome instead of the music, its bars where they were; nothing when its beat is not known.
fn keep_time(p: &mut Project, music: Id) {
    let Some(b) = p.media_item(music).and_then(|m| m.beats.clone()) else { return };
    let generator = PluginRef::new(METRONOME_ID, values([("bpm", (b.bpm as f32).into()), ("bar", (b.bar as f32).into())]));
    let id = p.add_media(tr!("Metronome"), MediaSource::AudioGenerator { generator });
    // The first bar of the metronome under one of those of the music.
    let bar = b.period() * f64::from(b.bar.max(1));
    let first = (b.first.seconds() + f64::from(b.downbeat) * b.period()).rem_euclid(bar);
    let steady = b.is_steady();
    if let Some(m) = p.media.iter_mut().find(|m| m.id == id) {
        m.beats = Some(if steady { Beats { first: Time::ZERO, downbeat: 0, ..b } } else { b });
    }
    for e in p.audio_tracks.iter_mut().flat_map(|t| &mut t.events).filter(|e| e.media == music) {
        (e.media, e.stream) = (id, 0);
        if steady {
            let offset = e.take_offset.seconds() - first;
            e.take_offset = Time::from_seconds(if offset < 0.0 { offset + bar } else { offset });
        }
    }
}

/// Is it said to be there? A name in the archive, as [`make`] writes them.
fn inside(path: &str) -> Option<&str> {
    let name = path.strip_prefix("files/")?;
    (!name.is_empty() && !name.contains(['/', '\\', ':']) && name != "..").then_some(name)
}

/// What numbered pictures are called before their number, for every system. Never ends with a digit.
fn short(prefix: &str) -> String {
    let kept: String = prefix.chars().map(|c| if c.is_alphabetic() || " -_.".contains(c) || c.is_ascii_digit() { c } else { '_' }).take(40).collect();
    format!("{}_", kept.trim_matches(['.', ' ', '_', '-']))
}

/// A name that every system takes for a file.
pub fn clean(name: &str) -> String {
    let kept: String = name.chars().map(|c| if c.is_alphanumeric() || " -_.()[]',&+!".contains(c) { c } else { '_' }).collect();
    let (stem, extension) = match kept.rsplit_once('.') {
        Some((stem, extension)) if !stem.is_empty() => (stem.to_owned(), format!(".{extension}")),
        _ => (kept.clone(), String::new()),
    };
    let stem: String = stem.trim_matches(['.', ' ']).chars().take(80).collect();
    let stem = stem.trim_end_matches(['.', ' ']);
    let reserved = ["con", "prn", "aux", "nul"].contains(&stem.to_lowercase().as_str()) || matches!(stem.to_lowercase().as_bytes(), [b'c', b'o', b'm', b'0'..=b'9'] | [b'l', b'p', b't', b'0'..=b'9']);
    let stem = if stem.is_empty() || reserved { format!("_{stem}") } else { stem.to_owned() };
    let extension: String = extension.chars().take(12).collect();
    format!("{stem}{}", extension.trim_end_matches(['.', ' ']))
}

/// Writes a template in the file `path`.
pub fn write(path: &Path, about: &About, made: &Made, cover: Option<&Cover>) -> Result<(), String> {
    let cover = cover.filter(|c| !c.pictures.is_empty());
    let about = About { pictures: cover.map_or(0, |c| c.pictures.len() as u32), ..about.clone() };
    let about = serde_json::to_vec_pretty(&about).map_err(|e| e.to_string())?;
    let project = document::to_json(&made.project);
    let cover = cover.map(Cover::to_png);
    let mut files = vec![("template.json".to_owned(), Content::Bytes(&about)), ("project.rveg".to_owned(), Content::Bytes(project.as_bytes()))];
    files.extend(cover.as_ref().map(|c| ("cover.png".to_owned(), Content::Bytes(c))));
    files.extend(made.files.iter().map(|(path, name)| (name.clone(), Content::File(path))));
    archive::write(path, &files)
}

fn unreadable() -> String {
    tr!("this is not a Rustyveg template, or it is damaged").into()
}

fn about_in(a: &mut Archive) -> Result<About, String> {
    let e = a.entry("template.json").ok_or_else(unreadable)?;
    let text = a.read(&e, 1 << 20).ok_or_else(unreadable)?;
    let mut about: About = serde_json::from_slice(&text).map_err(|_| unreadable())?;
    if about.format != FORMAT {
        return Err(unreadable());
    }
    if about.version > VERSION {
        return Err(tr!("template made by a newer version of Rustyveg").into());
    }
    about.name = about.name.chars().filter(|c| !c.is_control()).take(120).collect();
    about.seconds = if about.seconds.is_finite() { about.seconds.clamp(0.0, 1e6) } else { 0.0 };
    about.bpm = about.bpm.filter(|b| (beats::MIN_BPM..=beats::MAX_BPM).contains(b));
    (about.width, about.height) = (about.width.clamp(1, 16_384), about.height.clamp(1, 16_384));
    Ok(about)
}

/// What a template file is, and its cover.
pub fn peek(path: &Path) -> Result<(About, Option<Cover>), String> {
    let mut a = Archive::open(path).ok_or_else(unreadable)?;
    let about = about_in(&mut a)?;
    let cover = a.entry("cover.png").and_then(|e| a.read(&e, COVER_WITHIN)).and_then(|png| Cover::from_png(&png, about.pictures));
    Ok((about, cover))
}

/// Reads a template. The files it brings go in `media`, each in a folder of its own that goes by
/// its contents: twice the same template, once the files. It is read with care: it may come from
/// anyone.
pub fn open(path: &Path, media: &Path) -> Result<(About, Project), String> {
    let mut a = Archive::open(path).ok_or_else(unreadable)?;
    let about = about_in(&mut a)?;
    let project = a.entry("project.rveg").and_then(|e| a.read(&e, PROJECT_WITHIN)).ok_or_else(unreadable)?;
    let mut p = document::from_json(&String::from_utf8_lossy(&project))?;

    let mut brought: HashMap<(String, bool), Option<PathBuf>> = HashMap::new();
    // `series`: with those numbered after it.
    let mut bring = |name: &str, series: bool| -> Result<Option<PathBuf>, String> {
        if let Some(known) = brought.get(&(name.to_owned(), series)) {
            return Ok(known.clone());
        }
        let known = |file: &str| Path::new(file).extension().is_some_and(|x| may_bring(&x.to_string_lossy()));
        let entry = inside(name).filter(|file| known(file)).and_then(|file| Some((file, a.entry(name)?)));
        let to = match entry {
            Some((file, first)) => {
                let folder = media.join(format!("{:08x}-{:x}", first.crc, first.size));
                // The number before its name was for the archive.
                let (group, own) = file.split_once('-').unwrap_or(("", file));
                let mut all = vec![(clean(own), first)];
                if series && !group.is_empty() {
                    let others = a.entries.iter().filter_map(|e| Some((inside(&e.name).filter(|f| known(f) && *f != file)?.split_once('-')?, e)));
                    all.extend(others.filter(|((g, _), _)| *g == group).map(|((_, own), e)| (clean(own), e.clone())));
                }
                for (name, e) in &all {
                    let to = folder.join(name);
                    debug_assert!(to.components().all(|c| c != Component::ParentDir));
                    if std::fs::metadata(&to).map(|m| m.len()).ok() != Some(e.size) {
                        std::fs::create_dir_all(&folder).map_err(|e| e.to_string())?;
                        a.extract(e, &to)?;
                    }
                }
                Some(folder.join(&all[0].0))
            }
            None => None,
        };
        brought.insert((name.to_owned(), series), to.clone());
        Ok(to)
    };
    // A file that is not in it: nothing of this computer is looked for in its place.
    let (mut missing, mut silent): (Vec<Id>, Vec<Id>) = Default::default();
    for m in &mut p.media {
        if let MediaSource::File { path } = &mut m.source {
            match bring(&path.to_string_lossy(), m.reading.pictures.is_some())? {
                Some(file) => *path = file,
                None => missing.push(m.id),
            }
        }
        for a in &mut m.apart {
            match bring(&a.path.to_string_lossy(), false)? {
                Some(file) => a.path = file,
                None => silent.push(m.id),
            }
        }
    }
    for g in grades(&mut p) {
        let file = g.lut.as_ref().map(|l| bring(&l.path, false)).transpose()?.flatten();
        match (file, &mut g.lut) {
            (Some(file), Some(lut)) => lut.path = file.to_string_lossy().into_owned(),
            _ => g.lut = None,
        }
    }
    let rt = Runtime::new(Default::default());
    for id in silent {
        crate::apart::forget(&mut p, &rt, id);
    }
    for id in missing {
        // By its picture an empty place; a sound of its own has nothing to say.
        let clips: Vec<Id> = p.video_tracks.iter().flat_map(|t| &t.events).filter(|e| e.media == id).map(|e| e.id).collect();
        for clip in clips {
            slots::empty(&mut p, &rt, &[clip]);
        }
        crate::timelines::remove_media(&mut p, &[id]);
    }
    slots::number_cards(&mut p, &rt);
    Ok((about, p))
}

/// The texts of a montage that can be changed: its titles, in the order of the timeline.
pub fn texts(p: &Project) -> Vec<(Id, String)> {
    let mut all: Vec<(Time, Id, String)> = Vec::new();
    for e in p.video_tracks.iter().flat_map(|t| &t.events) {
        if let Some(text) = crate::subtitles::title_text(e) {
            all.push((e.start, e.id, text.to_owned()));
        }
    }
    all.sort();
    all.into_iter().map(|(_, id, text)| (id, text)).collect()
}

/// Types something else in a title.
pub fn set_text(p: &mut Project, id: Id, text: &str) {
    let title = crate::edit::video_event_mut(p, id).and_then(|e| e.fx.iter_mut().find(|f| f.plugin == crate::subtitles::TITLE));
    if let Some(t) = title {
        t.params.insert("text".into(), text.into());
    }
}

/// The montage put in the project `p`, whose open timeline has nothing on it: its settings, its media
/// and its tracks. What `p` had among its media stays, and so do its other timelines.
pub fn pour(p: &mut Project, montage: Project) {
    // Its numbers after those that are taken.
    let shift = p.next_id;
    let mut text = serde_json::to_value(&montage).unwrap_or_default();
    renumber(&mut text, shift);
    let Ok(new) = serde_json::from_value::<Project>(text) else { return };
    let (kept, mut others) = (std::mem::take(&mut p.media), std::mem::take(&mut p.timelines));
    let mut new = new;
    if let Some(open) = p.open_timeline {
        // It takes the place of the one open; what all of them share does not change.
        new.media.retain(|m| Some(m.id) != new.open_timeline);
        new.open_timeline = Some(open);
        let ProjectSettings { frame_rate, sample_rate, channels, hdr, .. } = p.settings;
        new.settings = ProjectSettings { frame_rate, sample_rate, channels, hdr, ..new.settings };
    }
    others.append(&mut new.timelines);
    let folders = std::mem::take(&mut p.media_folders).into_iter().chain(std::mem::take(&mut new.media_folders)).collect();
    *p = Project { media: kept.into_iter().chain(new.media).collect(), media_folders: folders, timelines: others, next_id: new.next_id, ..new };
}

/// Adds `shift` to every number of a project, media, tracks, clips and crosses, where they are
/// said and where they are referred to.
fn renumber(v: &mut serde_json::Value, shift: u64) {
    const NAMES: [&str; 14] = ["id", "media", "group", "next_id", "cross", "cutout", "filming", "second", "track", "open_timeline", "folder", "parent", "camera", "playing"];
    match v {
        serde_json::Value::Object(all) => {
            for (name, v) in all {
                match v.as_u64() {
                    // The settings of an effect have names of their own.
                    _ if name == "params" => {}
                    Some(n) if NAMES.contains(&name.as_str()) => *v = (n + shift).into(),
                    // The tracks of a folder that were muted before it was.
                    None if name == "muted_before" => v.as_array_mut().into_iter().flatten().for_each(|v| *v = v.as_u64().map_or(0, |n| n + shift).into()),
                    _ => renumber(v, shift),
                }
            }
        }
        serde_json::Value::Array(all) => all.iter_mut().for_each(|v| renumber(v, shift)),
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::edit;
    use crate::archive::tests::folder;
    use crate::model::{AudioEvent, VideoEvent};
    use crate::slots::tests::{Bench, s};
    use crate::slots::{Choice, Slot};
    use rveg_core::{Curve, Envelope, Keyframe};

    /// Two clips and a logo on a music at 100, a sentence of the first one on its own at the end.
    fn montage(dir: &Path) -> (Bench, [Id; 5]) {
        std::fs::write(dir.join("logo été.png"), b"a picture").unwrap();
        std::fs::write(dir.join("song.mp3"), b"a music").unwrap();
        std::fs::write(dir.join("look.cube"), b"LUT_3D_SIZE 2").unwrap();
        let mut b = Bench::new();
        let game = b.film("secret.mp4", (1920, 1080), 60.0, &["a"]);
        let other = b.film("private.mp4", (1280, 720), 60.0, &[]);
        let logo = b.film("logo.png", (200, 200), None, &[]);
        let song = b.film("song.mp3", (2, 2), 90.0, &["a"]);
        let one = b.clip(1, game, 0.0, 1.2, 20.0);
        b.clip(1, other, 1.2, 1.2, 7.0);
        let mark = b.clip(0, logo, 0.0, 2.4, 0.0);
        b.with_sound(one, 0);
        for (id, file) in [(logo, "logo été.png"), (song, "song.mp3")] {
            b.p.media.iter_mut().find(|m| m.id == id).unwrap().source = MediaSource::File { path: dir.join(file) };
        }
        let e = edit::video_event_mut(&mut b.p, one).unwrap();
        e.velocity = Some(Envelope::from_keys([Keyframe::at(0.0, 2.0, Curve::Smooth), Keyframe::at(0.6, 0.3, Curve::Smooth)]));
        e.grade = Some(Grade { lut: Some(rveg_video::color::LutRef { path: dir.join("look.cube").to_string_lossy().into_owned(), intensity: Envelope::constant(1.0), stage: Default::default() }), ..Default::default() });
        let id = b.p.new_id();
        let mut e = AudioEvent::new(id, song, Time::ZERO, s(2.4));
        e.take_offset = s(3.1);
        b.p.add_audio_track("Music").add(e);
        let voice = b.p.new_id();
        b.p.audio_tracks[1].add(AudioEvent::new(voice, game, s(3.0), s(1.0)));
        let m = b.p.media.iter_mut().find(|m| m.id == song).unwrap();
        m.beats = Some(Beats { bpm: 100.0, first: s(0.1), free: Vec::new(), bar: 4, downbeat: 1 });
        m.parts.push(crate::model::Part { id: Id(9_000), name: "private".into(), start: s(1.0), end: s(2.0) });
        (b, [game, other, logo, song, mark])
    }

    fn places(p: &Project) -> Vec<Slot> {
        slots::all(p, &Runtime::new(Default::default()))
    }

    #[test]
    fn folders_and_cameras_are_still_theirs_once_poured() {
        let mut m = Project::default();
        let wide = m.add_media("Wide", MediaSource::File { path: "Z:/nowhere/wide.mp4".into() });
        let track = m.new_id();
        m.video_tracks.push(VideoTrack::new(track, "V"));
        let sound = m.add_audio_track("A").id;
        let other = m.add_audio_track("B").id;
        m.audio_tracks[1].muted = true;
        let folder = crate::folders::make(&mut m, &[sound, other], "Voices").unwrap();
        crate::folders::toggle_mute(&mut m, folder);
        let mut e = VideoEvent::new(m.new_id(), wide, Time::ZERO, s(1.0));
        e.camera = Some(track);
        m.video_tracks[0].add(e);

        let mut p = Project::default();
        p.next_id += 7;
        let shift = p.next_id;
        pour(&mut p, m.clone());
        let later = |id: Id| Id(id.0 + shift);
        assert_eq!(p.folders.iter().map(|f| (f.id, f.muted_before.clone())).collect::<Vec<_>>(), [(later(folder), m.folders[0].muted_before.iter().map(|id| later(*id)).collect())]);
        assert!(!m.folders[0].muted_before.is_empty());
        assert!(p.audio_tracks.iter().all(|t| t.folder == Some(later(folder))));
        assert_eq!((p.video_tracks[0].id, p.video_tracks[0].events[0].camera), (later(track), Some(later(track))));
    }

    #[test]
    fn a_template_holds_the_montage_and_nothing_else() {
        let dir = folder("template");
        let (b, [_, _, logo, song, mark]) = montage(&dir);
        assert_eq!(brings(&b.p, &b.rt).iter().map(|(id, _)| *id).collect::<Vec<_>>(), [logo, song]);
        let mut made = make(&b.p, &b.rt, &HashSet::new());
        assert_eq!(made.files.iter().map(|f| f.1.as_str()).collect::<Vec<_>>(), ["files/1-logo été.png", "files/2-song.mp3", "files/3-look.cube"]);
        assert_eq!(made.weight(), 9 + 7 + 13);
        let text = document::to_json(&made.project);
        for word in ["secret", "private", "nowhere", "rustyveg-test"] {
            assert!(!text.contains(word), "{word} is in it");
        }
        // The file, and what comes out of it.
        let cover = Cover { width: 3, height: 2, pictures: vec![(0..18).collect(), (100..118).collect()] };
        let about = About::of(&made.project, &b.rt, "Mine");
        assert_eq!((about.places, about.seconds, about.bpm), (2, 2.4, Some(100.0)));
        let file = dir.join("mine.rvegt");
        write(&file, &about, &made, Some(&cover)).unwrap();
        let (seen, picture) = peek(&file).unwrap();
        assert_eq!((seen, picture), (About { pictures: 2, ..about }, Some(cover)));
        let (_, p) = open(&file, &dir.join("media")).unwrap();
        assert_eq!(p.validate(), Ok(()));
        let path = |p: &Project, id: Id| match &p.media_item(id).unwrap().source {
            MediaSource::File { path } => path.clone(),
            other => panic!("{other:?}"),
        };
        assert!(path(&p, logo).ends_with("logo été.png") && std::fs::read(path(&p, logo)).unwrap() == b"a picture");
        let first = edit::video_event(&p, places(&p)[0].clips[0]).unwrap();
        assert!(first.velocity.is_some() && Path::new(&first.grade.as_ref().unwrap().lut.as_ref().unwrap().path).is_file());
        assert_eq!(p.audio_tracks.iter().map(|t| t.events.len()).collect::<Vec<_>>(), [1, 1], "what was said in a clip is gone");
        // The cuts are where they were.
        let mine: Vec<&VideoEvent> = p.video_tracks.iter().flat_map(|t| &t.events).collect();
        let theirs: Vec<&VideoEvent> = b.p.video_tracks.iter().flat_map(|t| &t.events).collect();
        assert!(mine.iter().zip(theirs).all(|(a, b)| (a.id, a.start, a.length, &a.velocity) == (b.id, b.start, b.length, &b.velocity)));
        assert!(mine.iter().any(|e| e.id == mark));

        // Without its music: a metronome on the same beats.
        made = make(&b.p, &b.rt, &HashSet::from([song]));
        assert_eq!(made.files.len(), 2);
        let beats = |p: &Project| beats::between(p, Time::ZERO, s(2.4), &[]).iter().map(|b| ((b.time.seconds() * 1e4).round(), b.place)).collect::<Vec<_>>();
        assert!(beats(&b.p).len() == 5 && beats(&made.project) == beats(&b.p), "{:?}", beats(&made.project));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_file_from_anyone_reaches_nothing_of_this_computer() {
        let dir = folder("hostile");
        std::fs::write(dir.join("mine.png"), b"my picture").unwrap();
        let mut b = Bench::new();
        let film = b.film("a.mp4", (64, 36), 10.0, &[]);
        let clip = b.clip(0, film, 0.0, 1.0, 0.0);
        let about = About::of(&b.p, &b.rt, "\u{7}x");
        let file = dir.join("t.rvegt");
        let mine = dir.join("mine.png").to_string_lossy().into_owned();
        for path in [mine.as_str(), "files/../../mine.png", "..\\mine.png", "\\\\server\\share\\a.mp4", "http://example.com/a.mp4", "files/run.exe", "files/none.mp4"] {
            let mut p = b.p.clone();
            p.media[0].source = MediaSource::File { path: path.into() };
            edit::video_event_mut(&mut p, clip).unwrap().grade = Some(Grade { lut: Some(rveg_video::color::LutRef { path: path.into(), intensity: Envelope::constant(1.0), stage: Default::default() }), ..Default::default() });
            let mut made = Made { project: p, files: vec![(dir.join("mine.png"), "files/../../mine.png".into()), (dir.join("mine.png"), "files/run.exe".into())] };
            write(&file, &about, &made, None).unwrap();
            let (seen, p) = open(&file, &dir.join("media")).unwrap();
            assert_eq!((seen.name.as_str(), p.media.len()), ("x", 1));
            assert!(p.media[0].is_empty_slot(), "{path}: an empty place");
            assert!(edit::video_event(&p, clip).unwrap().grade.as_ref().unwrap().lut.is_none());
            made.files.clear();
        }
        assert!(!dir.join("media").exists(), "nothing was written");
        // Not a template, a damaged one.
        assert!(peek(&dir.join("mine.png")).is_err() && open(&dir.join("mine.png"), &dir).is_err());
        assert_eq!(clean("..\\CON.mp4"), "_CON.mp4");
        for (name, good) in [("con.mp4", "_con.mp4"), ("a:b?.mp4", "a_b_.mp4"), ("  été 1.MP4 ", "été 1.MP4"), ("...", "_"), ("nom.", "nom")] {
            assert_eq!(clean(name), good);
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_template_goes_in_the_open_project() {
        let dir = folder("pour");
        let (b, _) = montage(&dir);
        let made = make(&b.p, &b.rt, &HashSet::new());
        // A project with a recording, nothing on its timeline.
        let mut c = Bench::new();
        let film = c.film("mine.mp4", (1920, 1080), 30.0, &["a"]);
        let recording = c.p.media[0].clone();
        pour(&mut c.p, made.project.clone());
        assert_eq!((c.p.validate(), &c.p.media[0]), (Ok(()), &recording));
        assert_eq!(c.p.repair(), 0, "no number twice");
        c.rt.sync(&c.p);
        let there = places(&c.p);
        assert_eq!((there.len(), places(&made.project).len()), (3, 3));
        let empty: Vec<&Slot> = there.iter().filter(|s| s.empty).collect();
        slots::fill(&mut c.p, &c.rt, &empty[0].clips, &Choice::whole(film)).unwrap();
        let sound = edit::linked_sounds(&c.p, empty[0].clips[0]);
        assert_eq!(edit::audio_event(&c.p, sound[0]).unwrap().media, film, "its sound is still linked to it");
        assert_eq!(slots::of_clip(&c.p, &c.rt, empty[1].clips[0]).unwrap().media, empty[1].media);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
