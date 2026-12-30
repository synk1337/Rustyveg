//! The media of a project put in order: tags, a color and a note on each of them, and folders.
//!
//! A folder is of one of two kinds. One holds what is put in it, and other folders: a media says which
//! one it is in ([`MediaItem::folder`]), and is in one at most. The other fills itself: it has [`Rules`],
//! and holds the media that answer them, those that come later too. A media can be in as many of these
//! as it answers.
//!
//! Nothing here changes what is seen and heard. It belongs to the project all the same, and to its
//! history; which folders are closed is a matter of view ([`crate::document::View::closed`]).

use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};
use std::time::{Duration, SystemTime};

use rveg_core::i18n::{decimal, n_, tr, trc};
use rveg_core::{Time, tr};
use serde::{Deserialize, Deserializer, Serialize};

use crate::markers::MarkerColor;
use crate::model::{Id, MediaItem, MediaSource, Project};
use crate::pieces;
use crate::runtime::Runtime;
use crate::search::folded;

/// A folder of media.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct MediaFolder {
    pub id: Id,
    /// Empty, for one that fills itself: what its rules say.
    #[serde(default)]
    pub name: String,
    /// The one it is in.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent: Option<Id>,
    /// It fills itself with what answers them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rules: Option<Rules>,
}

impl MediaFolder {
    /// What it is called.
    pub fn title(&self, p: &Project) -> String {
        match &self.rules {
            Some(rules) if self.name.trim().is_empty() => rules.says(p),
            _ => self.name.clone(),
        }
    }
}

// ---- What a media is ----------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug, Hash)]
pub enum Kind {
    Timeline,
    Video,
    Image,
    Sound,
    /// A picture made here.
    Picture,
    /// A sound made here.
    Effect,
    /// Not known yet.
    Opening,
    Offline,
}

impl Kind {
    pub fn of(rt: &Runtime, m: &MediaItem) -> Kind {
        match &m.source {
            MediaSource::Timeline => Kind::Timeline,
            _ if rt.is_offline(m.id) => Kind::Offline,
            _ if rt.awaits_picture(m.id) => Kind::Opening,
            MediaSource::File { .. } if rt.has_video(m.id) && rt.duration(m.id).is_none() => Kind::Image,
            MediaSource::File { .. } if rt.has_video(m.id) => Kind::Video,
            MediaSource::File { .. } => Kind::Sound,
            MediaSource::VideoGenerator { .. } => Kind::Picture,
            MediaSource::AudioGenerator { .. } => Kind::Effect,
        }
    }
}

/// The kinds as one looks for them.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Type {
    Videos,
    Images,
    Sounds,
    Generated,
    Timelines,
}

impl Type {
    pub const ALL: [Type; 5] = [Type::Videos, Type::Images, Type::Sounds, Type::Generated, Type::Timelines];

    pub fn name(self) -> &'static str {
        match self {
            Type::Videos => trc("media", "Videos"),
            Type::Images => trc("media", "Images"),
            Type::Sounds => trc("media", "Sounds"),
            Type::Generated => trc("media", "Generated"),
            Type::Timelines => trc("media", "Timelines"),
        }
    }

    pub fn holds(self, kind: Kind) -> bool {
        match self {
            Type::Videos => kind == Kind::Video,
            Type::Images => kind == Kind::Image,
            Type::Sounds => matches!(kind, Kind::Sound | Kind::Effect),
            Type::Generated => matches!(kind, Kind::Picture | Kind::Effect),
            Type::Timelines => kind == Kind::Timeline,
        }
    }
}

// ---- Rules --------------------------------------------------------------------------------------

/// What a folder that fills itself holds.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Rules {
    /// What answers one of them is enough; otherwise, all of them.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub any: bool,
    /// Those of a later version are left out.
    #[serde(default, deserialize_with = "known")]
    pub list: Vec<Rule>,
}

fn known<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<Rule>, D::Error> {
    let all = Vec::<serde_json::Value>::deserialize(d)?;
    Ok(all.into_iter().filter_map(|v| serde_json::from_value(v).ok()).collect())
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Rule {
    /// The other way round.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub not: bool,
    #[serde(flatten)]
    pub test: Test,
}

/// What can be asked of a media.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "by", rename_all = "snake_case")]
pub enum Test {
    /// All of these words, in its name, its tags or its note, as in a search.
    Words { text: String },
    Type { is: Type },
    Tag { tag: String },
    /// `None`: it has no color.
    Color { color: Option<MarkerColor> },
    /// It has a note.
    Note,
    /// In this folder, or in one inside.
    Within { folder: Id },
    /// Some timeline has it.
    Used,
    /// At least this many pictures a second.
    Rate { fps: f64 },
    /// At least this many pixels on its shorter side: 1080, 2160…
    Size { lines: u32 },
    /// Taller than it is wide.
    Tall,
    /// At least this long.
    Length { seconds: f64 },
    /// It has a sound.
    Sound,
    /// These words are said in it, one after another.
    Said { text: String },
    /// Pieces of it are kept aside.
    Parts,
    /// Its file was made or changed in the last days.
    Recent { days: u32 },
    /// This is in the path of its file.
    Path { text: String },
}

impl Test {
    /// One of each, as it is offered first.
    pub fn all() -> [Test; 16] {
        [
            Test::Words { text: String::new() },
            Test::Type { is: Type::Videos },
            Test::Tag { tag: String::new() },
            Test::Color { color: Some(MarkerColor::Red) },
            Test::Note,
            Test::Within { folder: Id(0) },
            Test::Used,
            Test::Rate { fps: 120.0 },
            Test::Size { lines: 2160 },
            Test::Tall,
            Test::Length { seconds: 60.0 },
            Test::Sound,
            Test::Said { text: String::new() },
            Test::Parts,
            Test::Recent { days: 7 },
            Test::Path { text: String::new() },
        ]
    }

    /// What it is about.
    pub fn about(&self) -> &'static str {
        tr(match self {
            Test::Words { .. } => n_("Name, tags or note"),
            Test::Type { .. } => n_("Type of media"),
            Test::Tag { .. } => n_("Tag"),
            Test::Color { .. } => n_("Color"),
            Test::Note => n_("Note"),
            Test::Within { .. } => n_("Folder"),
            Test::Used => n_("On the timeline"),
            Test::Rate { .. } => n_("Frame rate"),
            Test::Size { .. } => n_("Resolution"),
            Test::Tall => n_("Vertical"),
            Test::Length { .. } => n_("Length"),
            Test::Sound => n_("Sound"),
            Test::Said { .. } => n_("What is said"),
            Test::Parts => n_("Parts kept"),
            Test::Recent { .. } => n_("Date of the file"),
            Test::Path { .. } => n_("Place on the disk"),
        })
    }

    /// How it is asked, and the other way round.
    pub fn ways(&self) -> [&'static str; 2] {
        match self {
            Test::Words { .. } | Test::Said { .. } | Test::Path { .. } => [trc("rule", "contains"), trc("rule", "does not contain")],
            Test::Type { .. } | Test::Tag { .. } | Test::Color { .. } | Test::Within { .. } => [trc("rule", "is"), trc("rule", "is not")],
            Test::Note | Test::Used | Test::Tall | Test::Sound | Test::Parts => [trc("rule", "yes"), trc("rule", "no")],
            Test::Rate { .. } | Test::Size { .. } | Test::Length { .. } => [trc("rule", "at least"), trc("rule", "less than")],
            Test::Recent { .. } => [trc("rule", "in the last"), trc("rule", "before the last")],
        }
    }

    /// Whether what it asks for was said: a rule begun does not empty the folder.
    fn is_ready(&self) -> bool {
        match self {
            Test::Words { text } | Test::Said { text } | Test::Path { text } | Test::Tag { tag: text } => !text.trim().is_empty(),
            _ => true,
        }
    }

    fn value(&self, p: &Project) -> String {
        match self {
            Test::Words { text } | Test::Said { text } | Test::Path { text } | Test::Tag { tag: text } => format!("“{}”", text.trim()),
            Test::Type { is } => is.name().to_owned(),
            Test::Color { color } => color.map_or(trc("color", "None"), MarkerColor::name).to_owned(),
            Test::Within { folder } => format!("“{}”", get(p, *folder).map_or("?", |f| &f.name)),
            Test::Rate { fps } => tr!("{fps} fps", fps = decimal(*fps, if (fps - fps.round()).abs() < 0.005 { 0 } else { 2 })),
            Test::Size { lines } => format!("{lines}p"),
            Test::Length { seconds } => span(*seconds),
            Test::Recent { days } => rveg_core::trn!("{n} day", "{n} days", *days),
            Test::Note | Test::Used | Test::Tall | Test::Sound | Test::Parts => String::new(),
        }
    }
}

/// So many seconds, as short as it can be said.
pub fn span(seconds: f64) -> String {
    let whole = seconds.round().max(0.0) as u64;
    match (whole / 60, whole % 60) {
        (0, s) => tr!("{n} s", n = s),
        (m, s) => format!("{m}:{s:02}"),
    }
}

impl Rule {
    pub fn new(test: Test) -> Rule {
        Rule { not: false, test }
    }

    pub fn no(test: Test) -> Rule {
        Rule { not: true, test }
    }

    fn says(&self, p: &Project) -> String {
        let way = self.test.ways()[usize::from(self.not)];
        format!("{} · {way} {}", self.test.about(), self.test.value(p)).trim_end().to_owned()
    }
}

impl Rules {
    pub fn all_of(list: impl IntoIterator<Item = Rule>) -> Rules {
        Rules { any: false, list: list.into_iter().collect() }
    }

    /// In a few words, for a folder without a name.
    pub fn says(&self, p: &Project) -> String {
        let all: Vec<String> = self.list.iter().filter(|r| r.test.is_ready()).map(|r| r.says(p)).collect();
        if all.is_empty() { tr!("Automatic folder").to_owned() } else { all.join(", ") }
    }

    /// Without what only means something in the project it was made in.
    pub fn abroad(&self) -> Rules {
        Rules { any: self.any, list: self.list.iter().filter(|r| !matches!(r.test, Test::Within { .. })).cloned().collect() }
    }
}

/// What the rules ask about, for each media.
#[derive(Clone, Debug)]
pub struct Facts {
    pub id: Id,
    /// Its place among all of them, by name.
    pub rank: usize,
    pub kind: Kind,
    /// How many times the timelines have it.
    pub uses: usize,
    pub color: Option<MarkerColor>,
    /// The folder it is in, and those around it.
    pub folders: Vec<Id>,
    pub date: Option<SystemTime>,
    pub length: Option<Time>,
    /// Its name, its tags and its note, each on a line, ready to be compared.
    text: String,
    tags: Vec<String>,
    noted: bool,
    parts: bool,
    sound: bool,
    size: Option<(u32, u32)>,
    fps: Option<f64>,
    /// `None`: nobody listened to it.
    said: Option<String>,
    path: Option<String>,
}

/// All the media of `p`, in the order they were added; `said`: with what is said in them, which takes
/// longer.
pub fn facts(p: &Project, rt: &Runtime, said: bool) -> Vec<Facts> {
    let uses = pieces::uses(p);
    let mut all: Vec<Facts> = p.media.iter().map(|m| Facts::of(p, rt, m, uses.get(&m.id).copied().unwrap_or(0), said)).collect();
    let mut order: Vec<usize> = (0..all.len()).collect();
    order.sort_by_cached_key(|i| (read(&p.media[*i].name), &p.media[*i].name));
    order.into_iter().enumerate().for_each(|(rank, i)| all[i].rank = rank);
    all
}

impl Facts {
    fn of(p: &Project, rt: &Runtime, m: &MediaItem, uses: usize, said: bool) -> Facts {
        let kind = Kind::of(rt, m);
        let format = rt.video_format(m.id).filter(|_| !matches!(kind, Kind::Offline | Kind::Opening));
        let tags: Vec<String> = m.tags.iter().map(|t| folded(t)).collect();
        let said = (said && !m.transcripts.is_empty()).then(|| {
            let words = m.transcripts.iter().flat_map(|t| &t.words).map(|w| (w.glued, folded(w.text.trim())));
            words.fold(String::new(), |line, (glued, w)| if glued || line.is_empty() { line + &w } else { line + " " + &w })
        });
        Facts {
            id: m.id,
            rank: 0,
            kind,
            uses,
            color: m.color,
            folders: m.folder.map_or_else(Vec::new, |f| around(p, f)),
            date: rt.file_date(m.id),
            length: if p.open_timeline == Some(m.id) { Some(p.duration()) } else { rt.duration(m.id) },
            text: std::iter::once(folded(&m.name)).chain(tags.iter().cloned()).chain(std::iter::once(folded(&m.note))).collect::<Vec<_>>().join("\n"),
            tags,
            noted: !m.note.trim().is_empty(),
            parts: !m.parts.is_empty(),
            sound: rt.has_audio(m.id),
            size: format.map(|(w, h, _)| (w, h)),
            fps: format.filter(|_| matches!(kind, Kind::Video | Kind::Timeline)).map(|(_, _, r)| r.fps()),
            said,
            path: if let MediaSource::File { path } = &m.source { Some(folded(&rt.resolve(path).display().to_string())) } else { None },
        }
    }

    /// Whether all these words (from [`words`]) are in its name, its tags or its note.
    pub fn has_words(&self, words: &[String]) -> bool {
        words.iter().all(|w| self.text.contains(w.as_str()))
    }
}

/// Rules ready to be asked of many media: their texts are worked out once.
pub struct Asked<'a> {
    any: bool,
    list: Vec<(&'a Rule, Vec<String>)>,
    now: SystemTime,
}

impl Rules {
    pub fn ask(&self, now: SystemTime) -> Asked<'_> {
        let texts = |test: &Test| match test {
            Test::Words { text } => words(text),
            Test::Said { text } => vec![words(text).join(" ")],
            Test::Tag { tag: text } | Test::Path { text } => vec![folded(text.trim())],
            _ => Vec::new(),
        };
        Asked { any: self.any, list: self.list.iter().filter(|r| r.test.is_ready()).map(|r| (r, texts(&r.test))).collect(), now }
    }
}

impl Asked<'_> {
    /// Whether this media answers them.
    pub fn of(&self, f: &Facts) -> bool {
        // Where nothing is asked yet, there is nothing.
        if self.list.is_empty() {
            return false;
        }
        let mut yes = |(r, texts): &(&Rule, Vec<String>)| self.passes(f, &r.test, texts).is_some_and(|yes| yes != r.not);
        if self.any { self.list.iter().any(&mut yes) } else { self.list.iter().all(&mut yes) }
    }

    /// `None`: it makes no sense for this media, neither way. A music does not have "less than 60
    /// pictures a second".
    fn passes(&self, f: &Facts, test: &Test, texts: &[String]) -> Option<bool> {
        let text = texts.first();
        Some(match test {
            Test::Words { .. } => f.has_words(texts),
            Test::Type { is } => is.holds(f.kind),
            Test::Tag { .. } => f.tags.contains(text?),
            Test::Color { color } => f.color == *color,
            Test::Note => f.noted,
            Test::Within { folder } => f.folders.contains(folder),
            Test::Used => f.uses > 0,
            // 59.94 is 60 for whoever asks.
            Test::Rate { fps } => f.fps? >= fps * 0.998,
            Test::Size { lines } => f.size.map(|(w, h)| w.min(h))? >= *lines,
            Test::Tall => f.size.map(|(w, h)| h > w)?,
            Test::Length { seconds } => f.length?.seconds() >= *seconds,
            Test::Sound => matches!(f.kind, Kind::Video | Kind::Sound | Kind::Effect | Kind::Timeline).then_some(f.sound)?,
            Test::Said { .. } => f.said.as_ref()?.contains(text?.as_str()),
            Test::Parts => f.parts,
            Test::Recent { days } => self.now.duration_since(f.date?).unwrap_or(Duration::ZERO) <= Duration::from_secs(u64::from(*days) * 86_400),
            Test::Path { .. } => f.path.as_ref()?.contains(text?.as_str()),
        })
    }
}

/// The words of a search, ready to be compared.
pub fn words(text: &str) -> Vec<String> {
    folded(text).split_whitespace().map(str::to_owned).collect()
}

/// What a name is sorted by, as one reads it: "clip 2" before "clip 10", whatever the case and the accents.
fn read(name: &str) -> String {
    let text = folded(name);
    let mut out = String::with_capacity(text.len() + 8);
    let mut rest = text.as_str();
    while let Some(at) = rest.find(|c: char| c.is_ascii_digit()) {
        out += &rest[..at];
        let end = rest[at..].find(|c: char| !c.is_ascii_digit()).map_or(rest.len(), |n| at + n);
        let digits = rest[at..end].trim_start_matches('0');
        // Without the zeros in front, the longer is the larger.
        out.push('0');
        out.push(char::from_u32(digits.len().min(0xD7FF) as u32).unwrap_or('0'));
        out += digits;
        rest = &rest[end..];
    }
    out + rest
}

/// The order of names as one reads them.
pub fn by_name(a: &str, b: &str) -> Ordering {
    read(a).cmp(&read(b)).then_with(|| a.cmp(b))
}

// ---- Folders ------------------------------------------------------------------------------------

pub fn get(p: &Project, id: Id) -> Option<&MediaFolder> {
    p.media_folders.iter().find(|f| f.id == id)
}

pub fn get_mut(p: &mut Project, id: Id) -> Option<&mut MediaFolder> {
    p.media_folders.iter_mut().find(|f| f.id == id)
}

/// One that holds what is put in it.
pub fn is_plain(p: &Project, id: Id) -> bool {
    get(p, id).is_some_and(|f| f.rules.is_none())
}

/// `id` and the folders it is in, from the nearest.
fn around(p: &Project, id: Id) -> Vec<Id> {
    let mut out = Vec::new();
    let mut next = Some(id);
    // Going round in circles is damage: `tidy` mends it.
    while let Some(f) = next.and_then(|id| get(p, id)).filter(|f| !out.contains(&f.id)) {
        out.push(f.id);
        next = f.parent;
    }
    out
}

/// The folders that hold what is put in them, in the order of their names, each followed by those inside:
/// how deep each one is.
pub fn tree(p: &Project) -> Vec<(usize, &MediaFolder)> {
    fn inside<'a>(all: &HashMap<Option<Id>, Vec<&'a MediaFolder>>, parent: Option<Id>, depth: usize, out: &mut Vec<(usize, &'a MediaFolder)>) {
        for f in all.get(&parent).into_iter().flatten() {
            out.push((depth, *f));
            inside(all, Some(f.id), depth + 1, out);
        }
    }
    let mut all: HashMap<Option<Id>, Vec<&MediaFolder>> = HashMap::new();
    for f in p.media_folders.iter().filter(|f| f.rules.is_none()) {
        all.entry(f.parent).or_default().push(f);
    }
    all.values_mut().for_each(|list| list.sort_by_cached_key(|f| (read(&f.name), &f.name)));
    let mut out = Vec::new();
    inside(&all, None, 0, &mut out);
    out
}

/// Those that fill themselves, in the order of their names.
pub fn automatic(p: &Project) -> Vec<&MediaFolder> {
    let mut all: Vec<&MediaFolder> = p.media_folders.iter().filter(|f| f.rules.is_some()).collect();
    all.sort_by_cached_key(|f| read(&f.title(p)));
    all
}

/// A name that no folder has in `parent`.
pub fn free_name(p: &Project, parent: Option<Id>) -> String {
    let taken: HashSet<&str> = p.media_folders.iter().filter(|f| f.parent == parent).map(|f| f.name.as_str()).collect();
    (1..).map(|n| tr!("Folder {n}", n = n)).find(|name| !taken.contains(name.as_str())).unwrap_or_default()
}

/// A new folder, in `parent` if it is one that holds others.
pub fn add(p: &mut Project, name: &str, parent: Option<Id>) -> Id {
    let parent = parent.filter(|f| is_plain(p, *f));
    let id = p.new_id();
    p.media_folders.push(MediaFolder { id, name: name.to_owned(), parent, rules: None });
    id
}

/// A new folder that fills itself.
pub fn add_automatic(p: &mut Project, name: &str, rules: Rules) -> Id {
    let id = p.new_id();
    p.media_folders.push(MediaFolder { id, name: name.to_owned(), parent: None, rules: Some(rules) });
    id
}

/// The folder these names lead to from `parent`, made where there is none.
pub fn along(p: &mut Project, parent: Option<Id>, names: &[String]) -> Option<Id> {
    let mut at = parent.filter(|f| is_plain(p, *f));
    for name in names {
        let there = p.media_folders.iter().find(|f| f.rules.is_none() && f.parent == at && folded(&f.name) == folded(name)).map(|f| f.id);
        at = Some(there.unwrap_or_else(|| add(p, name, at)));
    }
    at
}

/// Puts these media in a folder; `None`: out of any.
pub fn put(p: &mut Project, media: &[Id], folder: Option<Id>) {
    if folder.is_some_and(|f| !is_plain(p, f)) {
        return;
    }
    p.media.iter_mut().filter(|m| media.contains(&m.id)).for_each(|m| m.folder = folder);
}

/// Whether the folder `id` can go in `parent`: not in itself, nor in one inside.
pub fn can_go(p: &Project, id: Id, parent: Option<Id>) -> bool {
    is_plain(p, id) && parent.is_none_or(|to| is_plain(p, to) && !around(p, to).contains(&id))
}

pub fn move_to(p: &mut Project, id: Id, parent: Option<Id>) {
    if can_go(p, id, parent) {
        if let Some(f) = get_mut(p, id) {
            f.parent = parent;
        }
    }
}

/// Removes a folder: what it held goes where it was.
pub fn remove(p: &mut Project, id: Id) {
    let Some(at) = p.media_folders.iter().position(|f| f.id == id) else { return };
    let parent = p.media_folders.remove(at).parent;
    p.media_folders.iter_mut().filter(|f| f.parent == Some(id)).for_each(|f| f.parent = parent);
    p.media.iter_mut().filter(|m| m.folder == Some(id)).for_each(|m| m.folder = parent);
    // Nothing can be in it any more.
    for f in &mut p.media_folders {
        if let Some(rules) = &mut f.rules {
            rules.list.retain(|r| r.test != Test::Within { folder: id });
        }
    }
}

// ---- Tags ---------------------------------------------------------------------------------------

/// The tags in use, in the order of their names, and how many media have each.
pub fn tags(p: &Project) -> Vec<(String, usize)> {
    let mut all: Vec<(String, usize)> = Vec::new();
    let mut known: HashMap<String, usize> = HashMap::new();
    for t in p.media.iter().flat_map(|m| &m.tags) {
        let i = *known.entry(folded(t)).or_insert_with(|| {
            all.push((t.clone(), 0));
            all.len() - 1
        });
        all[i].1 += 1;
    }
    all.sort_by_cached_key(|(t, _)| (read(t), t.clone()));
    all
}

/// The tags in what was typed: a comma between two.
pub fn typed(text: &str) -> Vec<String> {
    text.split([',', ';', '、', '，']).map(|t| t.split_whitespace().collect::<Vec<_>>().join(" ")).filter(|t| !t.is_empty()).collect()
}

/// Gives these media a tag, or takes it away. One that exists keeps its spelling.
pub fn set_tag(p: &mut Project, media: &[Id], tag: &str, on: bool) {
    let key = folded(tag);
    let tag = p.media.iter().flat_map(|m| &m.tags).find(|t| folded(t) == key).cloned().unwrap_or_else(|| tag.to_owned());
    for m in p.media.iter_mut().filter(|m| media.contains(&m.id)) {
        let has = m.tags.iter().any(|t| folded(t) == key);
        if on && !has {
            m.tags.push(tag.clone());
        } else if !on {
            m.tags.retain(|t| folded(t) != key);
        }
    }
}

/// Another name for a tag, wherever it is; that of another one: they become one.
pub fn rename_tag(p: &mut Project, from: &str, to: &str) {
    let (key, new) = (folded(from), folded(to));
    for m in &mut p.media {
        if !m.tags.iter().any(|t| folded(t) == key) {
            continue;
        }
        m.tags.retain(|t| folded(t) == key || folded(t) != new);
        m.tags.iter_mut().filter(|t| folded(t) == key).for_each(|t| *t = to.to_owned());
    }
    let rules = p.media_folders.iter_mut().filter_map(|f| f.rules.as_mut()).flat_map(|r| &mut r.list);
    for r in rules {
        if let Test::Tag { tag } = &mut r.test {
            if folded(tag) == key {
                *tag = to.to_owned();
            }
        }
    }
}

// ---- Damage -------------------------------------------------------------------------------------

/// Puts right what a file could say wrong; returns how many things were.
pub(crate) fn tidy(p: &mut Project) -> usize {
    let mut n = 0;
    let plain: HashSet<Id> = p.media_folders.iter().filter(|f| f.rules.is_none()).map(|f| f.id).collect();
    for i in 0..p.media_folders.len() {
        let f = &p.media_folders[i];
        let lost = f.parent.is_some_and(|to| f.rules.is_some() || !plain.contains(&to));
        // Inside itself, by way of others or not.
        let round = f.parent.is_some_and(|to| around(p, to).contains(&f.id));
        if lost || round {
            p.media_folders[i].parent = None;
            n += 1;
        }
        for r in p.media_folders[i].rules.iter_mut().flat_map(|r| &mut r.list) {
            let v = match &mut r.test {
                Test::Rate { fps } => fps,
                Test::Length { seconds } => seconds,
                _ => continue,
            };
            let right = if v.is_finite() { v.clamp(0.0, 1e6) } else { 0.0 };
            n += usize::from(right != *v);
            *v = right;
        }
    }
    for m in &mut p.media {
        if m.folder.is_some_and(|f| !plain.contains(&f)) {
            m.folder = None;
            n += 1;
        }
        let before = m.tags.len();
        let mut seen = HashSet::new();
        m.tags.retain(|t| !t.trim().is_empty() && seen.insert(folded(t)));
        n += before - m.tags.len();
    }
    n
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::document;
    use crate::pieces::Piece;
    use crate::slots::tests::{Bench, s};
    use crate::speech::{Transcript, Word};
    use rveg_core::FrameRate;

    /// A game at 600 pictures a second, one filmed with a phone, a music and a logo.
    fn bench() -> (Bench, [Id; 4]) {
        let mut b = Bench::new();
        let fast = b.film_at(FrameRate::new(600, 1), "Écran 10.mp4", (1920, 1080), 20.0, &["Game"]);
        let phone = b.film_at(FrameRate::FPS_59_94, "phone.mp4", (1080, 1920), 90.0, &[]);
        let song = b.film("song.mp3", (0, 0), 90.0, &["a"]);
        let logo = b.film("logo.png", (200, 100), None, &[]);
        (b, [fast, phone, song, logo])
    }

    fn holds(b: &Bench, rules: &Rules) -> Vec<Id> {
        facts(&b.p, &b.rt, true).iter().filter(|f| rules.ask(SystemTime::now()).of(f)).map(|f| f.id).collect()
    }

    fn one(b: &Bench, rule: Rule) -> Vec<Id> {
        holds(b, &Rules::all_of([rule]))
    }

    #[test]
    fn names_are_in_the_order_one_reads_them() {
        let mut names = ["clip 10", "Clip 2", "clip 2b", "écran", "ecran 1", "Zoo", "clip 02", "a"];
        names.sort_by(|a, b| by_name(a, b));
        assert_eq!(names, ["a", "Clip 2", "clip 02", "clip 2b", "clip 10", "écran", "ecran 1", "Zoo"]);
        assert_eq!(by_name("99999999999999999999999 b", "99999999999999999999999 a"), Ordering::Greater);
    }

    #[test]
    fn a_folder_fills_itself_with_what_answers_its_rules() {
        let (mut b, [fast, phone, song, logo]) = bench();
        assert_eq!(one(&b, Rule::new(Test::Rate { fps: 240.0 })), [fast]);
        // The other way round: neither a music nor a picture has "less than 240 pictures a second".
        assert_eq!(one(&b, Rule::no(Test::Rate { fps: 240.0 })), [phone]);
        assert_eq!(one(&b, Rule::new(Test::Rate { fps: 60.0 })), [fast, phone], "59.94 is 60");
        assert_eq!(one(&b, Rule::new(Test::Tall)), [phone]);
        assert_eq!(one(&b, Rule::new(Test::Size { lines: 1080 })), [fast, phone]);
        assert_eq!(one(&b, Rule::new(Test::Type { is: Type::Images })), [logo]);
        assert_eq!(one(&b, Rule::no(Test::Type { is: Type::Videos })), [song, logo]);
        assert_eq!(one(&b, Rule::no(Test::Sound)), [phone]);
        assert_eq!(one(&b, Rule::new(Test::Words { text: "ecran".into() })), [fast]);
        // Nothing is asked yet: nothing answers, and a rule begun changes nothing to the others.
        assert!(one(&b, Rule::new(Test::Words { text: " ".into() })).is_empty() && holds(&b, &Rules::default()).is_empty());
        let begun = Rules::all_of([Rule::new(Test::Tall), Rule::new(Test::Tag { tag: String::new() })]);
        assert_eq!(holds(&b, &begun), [phone]);
        // One is enough, or all of them.
        let mut rules = Rules::all_of([Rule::new(Test::Tall), Rule::new(Test::Sound)]);
        assert!(holds(&b, &rules).is_empty());
        rules.any = true;
        assert_eq!(holds(&b, &rules), [fast, phone, song]);
        // What comes later goes in by itself; what is used leaves.
        let unused = Rule::no(Test::Used);
        assert_eq!(one(&b, unused.clone()).len(), 4);
        crate::pieces::place(&mut b.p, &b.rt, &Piece::whole(fast), Time::ZERO, 0, 0);
        assert_eq!(one(&b, unused.clone()), [phone, song, logo]);
        let late = b.film("late.mp4", (640, 360), 30.0, &[]);
        assert_eq!(one(&b, unused), [phone, song, logo, late]);
    }

    #[test]
    fn what_is_said_and_noted_can_be_asked_too() {
        let (mut b, [fast, phone, ..]) = bench();
        let word = |from: f64, text: &str, glued| Word { start: s(from), end: s(from + 0.2), text: text.into(), glued };
        let m = b.p.media.iter_mut().find(|m| m.id == fast).unwrap();
        let words = vec![word(1.0, "Quel", false), word(1.2, "clutch", false), word(1.4, "!", true)];
        m.transcripts.push(Transcript { stream: 0, language: "fr".into(), model: String::new(), from: Time::ZERO, to: s(20.0), words, sounds: Vec::new(), edition: 0 });
        m.note = "La fin du match\nà garder".into();
        assert_eq!(one(&b, Rule::new(Test::Said { text: "QUEL clutch".into() })), [fast]);
        // Nobody listened to the others: they do not answer either.
        assert!(one(&b, Rule::no(Test::Said { text: "clutch".into() })).is_empty());
        assert_eq!(one(&b, Rule::new(Test::Note)), [fast]);
        assert_eq!(one(&b, Rule::new(Test::Words { text: "garder ecran".into() })), [fast], "words of its name and of its note");
        set_tag(&mut b.p, &[phone], "Rushs", true);
        assert_eq!(one(&b, Rule::new(Test::Tag { tag: "rushs".into() })), [phone]);
        assert_eq!(one(&b, Rule::new(Test::Color { color: None })).len(), 4);
    }

    #[test]
    fn folders_go_in_one_another_and_never_in_themselves() {
        let (mut b, [fast, phone, ..]) = bench();
        let p = &mut b.p;
        let day = add(p, "Day 10", None);
        let first = add(p, "Day 9", None);
        let round = along(p, Some(day), &["Round".into(), "Best".into()]).unwrap();
        assert_eq!(along(p, Some(day), &["round".into(), "BEST".into()]), Some(round), "the same ones, not two more");
        let shown: Vec<(usize, String)> = tree(p).into_iter().map(|(d, f)| (d, f.name.clone())).collect();
        assert_eq!(shown, [(0, "Day 9".into()), (0, "Day 10".into()), (1, "Round".into()), (2, "Best".into())]);
        assert!(!can_go(p, day, Some(round)) && !can_go(p, day, Some(day)) && can_go(p, day, Some(first)));
        move_to(p, day, Some(round));
        assert_eq!(get(p, day).unwrap().parent, None);
        put(p, &[fast, phone], Some(round));
        // A folder holds what is in those inside it.
        assert_eq!(one(&b, Rule::new(Test::Within { folder: day })), [fast, phone]);
        assert!(one(&b, Rule::new(Test::Within { folder: first })).is_empty());
        // One that fills itself takes nothing by hand.
        let own = add_automatic(&mut b.p, "", Rules::all_of([Rule::new(Test::Within { folder: round }), Rule::new(Test::Tall)]));
        put(&mut b.p, &[fast], Some(own));
        assert_eq!(b.p.media_item(fast).unwrap().folder, Some(round));
        assert!(add(&mut b.p, "x", Some(own)) != own && get(&b.p, own).unwrap().title(&b.p).contains("Best"));
        // Removed: what it held goes where it was, and nothing asks for it any more.
        remove(&mut b.p, round);
        let up = get(&b.p, day).map(|_| tree(&b.p).iter().find(|(_, f)| f.name == "Round").unwrap().1.id);
        assert_eq!(b.p.media_item(fast).unwrap().folder, up);
        assert_eq!(get(&b.p, own).unwrap().rules.as_ref().unwrap().list.len(), 1);
    }

    #[test]
    fn a_tag_has_one_spelling() {
        let (mut b, [fast, phone, song, _]) = bench();
        let p = &mut b.p;
        assert_eq!(typed(" ace,  round  3 ,,"), ["ace", "round 3"]);
        set_tag(p, &[fast], "Été", true);
        set_tag(p, &[fast, phone], "ete", true);
        set_tag(p, &[song, phone], "calm", true);
        assert_eq!(tags(p), [("calm".to_owned(), 2), ("Été".to_owned(), 2)]);
        add_automatic(p, "", Rules::all_of([Rule::new(Test::Tag { tag: "été".into() })]));
        // Two that become one.
        rename_tag(p, "été", "Calm");
        assert_eq!(tags(p), [("Calm".to_owned(), 3)]);
        assert!(p.media.iter().all(|m| m.tags.len() <= 1));
        assert_eq!(p.media_folders[0].rules.as_ref().unwrap().list[0].test, Test::Tag { tag: "Calm".into() });
        set_tag(p, &[fast, phone, song], "CALM", false);
        assert!(tags(p).is_empty());
    }

    #[test]
    fn it_is_saved_with_the_project_and_mended() {
        let (mut b, [fast, phone, ..]) = bench();
        let day = add(&mut b.p, "Day", None);
        put(&mut b.p, &[fast], Some(day));
        set_tag(&mut b.p, &[fast], "ace", true);
        let m = b.p.media.iter_mut().find(|m| m.id == fast).unwrap();
        (m.color, m.note) = (Some(MarkerColor::Red), "good".into());
        // Every rule there is, both ways.
        let list = Test::all().into_iter().flat_map(|t| [Rule::new(t.clone()), Rule::no(t)]).map(|r| if let Test::Within { .. } = r.test { Rule { test: Test::Within { folder: day }, ..r } } else { r }).collect();
        add_automatic(&mut b.p, "All", Rules { any: true, list });
        let text = document::to_json(&b.p);
        let back = document::from_json(&text).unwrap();
        assert_eq!(back, b.p);
        assert_eq!(document::to_json(&b.p).matches("\"by\"").count(), 32);
        // A rule of a later version is left out, and nothing else with it.
        let later = document::from_json(&text.replacen("\"by\": \"tall\"", "\"by\": \"smell\"", 1).replacen("\"by\":\"tall\"", "\"by\":\"smell\"", 1)).unwrap();
        assert_eq!(later.media_folders[1].rules.as_ref().unwrap().list.len(), 31);
        // Damage: folders in a circle, one that is not there, an endless speed, an empty tag.
        let inner = add(&mut b.p, "Inner", Some(day));
        get_mut(&mut b.p, day).unwrap().parent = Some(inner);
        let m = b.p.media.iter_mut().find(|m| m.id == phone).unwrap();
        (m.folder, m.tags) = (Some(Id(99_999)), vec!["a".into(), " ".into(), "A".into()]);
        b.p.media_folders[1].rules.as_mut().unwrap().list.push(Rule::new(Test::Rate { fps: f64::INFINITY }));
        assert!(tidy(&mut b.p) >= 4 && tidy(&mut b.p) == 0);
        assert_eq!(tree(&b.p).len(), 2);
        assert_eq!((b.p.media_item(phone).unwrap().folder, b.p.media_item(phone).unwrap().tags.len()), (None, 1));
    }

    #[test]
    fn nothing_of_it_is_rendered_again() {
        let (mut b, [fast, ..]) = bench();
        crate::pieces::place(&mut b.p, &b.rt, &Piece::whole(fast), Time::ZERO, 0, 0);
        let prints = |b: &Bench| crate::frame_prints(&b.p, &b.rt, crate::Quality::FULL, 0, 1, 3);
        let before = prints(&b);
        let day = add(&mut b.p, "Day", None);
        put(&mut b.p, &[fast], Some(day));
        set_tag(&mut b.p, &[fast], "ace", true);
        assert_eq!(prints(&b), before);
    }
}
