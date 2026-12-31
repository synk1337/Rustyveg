//! In the "Export" window: what part of the timeline goes in the file, or in several, and what they are called
//! ([`crate::export_names`]).

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use eframe::egui;
use rveg_core::{Time, tr, trn};
use rveg_engine::export;
use rveg_engine::order::{Order, What};
use rveg_engine::parts::Part;
use rveg_engine::{Marker, ProjectSettings};
use rveg_media::VideoCodec;

use crate::app::State;
use crate::export_names::{self, Facts, Naming, Piece, allowed};
use crate::export_presets::Presets;
use crate::{icons, theme};

/// The least width of the menu of what the names say.
const NAMING: f32 = 300.0;

/// What is exported.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Span {
    #[default]
    Whole,
    /// The render region drawn on the timeline.
    Region,
    /// A movie for each marker that lasts.
    Each,
}

/// One of the movies that are exported.
#[derive(Clone, Debug, PartialEq)]
pub struct Movie {
    /// The marker it is about; empty: the only one, or that one.
    pub name: String,
    /// `None`: the whole project.
    pub range: Option<(Time, Time)>,
}

/// The markers of `st` that last: those that are chosen, if some are.
fn lasting(st: &State) -> Vec<(usize, &Marker)> {
    let all = || st.doc.project.markers.iter().enumerate().filter(|(_, m)| m.lasts());
    let chosen: Vec<(usize, &Marker)> = all().filter(|(_, m)| st.markers.chosen.contains(&m.id)).collect();
    if chosen.is_empty() { all().collect() } else { chosen }
}

impl Span {
    /// The movies it makes, one at least.
    pub fn movies(self, st: &State) -> Vec<Movie> {
        let one = |range| vec![Movie { name: String::new(), range }];
        match self {
            Span::Whole => one(None),
            Span::Region => one(st.region),
            Span::Each => {
                let end = st.doc.project.ends();
                let name = |i: usize, m: &Marker| Some(allowed(&m.label)).filter(|n| !n.is_empty()).unwrap_or_else(|| tr!("Marker {n}", n = i + 1));
                let all: Vec<Movie> = lasting(st).into_iter().filter(|(_, m)| m.time < end).map(|(i, m)| Movie { name: name(i, m), range: Some((m.time, m.end().min(end))) }).collect();
                if all.is_empty() { one(None) } else { all }
            }
        }
    }

    /// The same, if it is still possible.
    pub fn settle(&mut self, st: &State) {
        let gone = match self {
            Span::Whole => false,
            Span::Region => st.region.is_none(),
            Span::Each => lasting(st).is_empty(),
        };
        if gone {
            *self = Span::Whole;
        }
    }
}

pub fn range_row(ui: &mut egui::Ui, st: &State, span: &mut Span) {
    let rate = st.doc.project.settings.frame_rate;
    theme::name(ui, tr!("Range"));
    ui.horizontal(|ui| {
        let region = st.region.map(|(a, b)| tr!("{start} → {end}", start = rate.timecode(a), end = rate.timecode(b)));
        let markers = lasting(st);
        let picked = markers.iter().any(|(_, m)| st.markers.chosen.contains(&m.id));
        let each = if picked { trn!("{n} chosen marker", "{n} chosen markers", markers.len()) } else { tr!("Each marker that lasts").to_owned() };
        let about = tr!("A file for each marker that lasts, named after it: your best moments at once. If some are chosen, for those alone");
        // Only what can be chosen: the reasons for the rest are in its tip.
        let whole = tr!("The movie from one end to the other");
        let drawn = region.clone().unwrap_or_default();
        let mut options = vec![(Span::Whole, tr!("Whole project"), whole)];
        if region.is_some() {
            options.push((Span::Region, tr!("Render region"), drawn.as_str()));
        }
        if !markers.is_empty() {
            options.push((Span::Each, each.as_str(), about));
        }
        if options.len() > 1 {
            theme::choice(ui, span, &options);
        } else {
            // The others are shown, to be known of.
            let options = [(Span::Whole, tr!("Whole project"), ""), (Span::Region, tr!("Render region"), "")];
            ui.add_enabled_ui(false, |ui| theme::choice(ui, span, &options)).response.on_disabled_hover_text(tr!("Drag in the strip above the timeline ruler to draw a render region. With markers that last, a file can be made for each of them."));
        }
        if let Some(region) = region.filter(|_| *span == Span::Region) {
            ui.add(egui::Label::new(theme::note(region)).truncate());
        }
    });
    ui.end_row();
}

/// Where the file goes: the name comes from the project, unless it was typed.
#[derive(Default)]
pub struct Target {
    /// The project it is about (`None` inside: not saved yet).
    of: Option<(Option<PathBuf>, Option<String>)>,
    pub folder: PathBuf,
    /// The name of the project; what is typed instead of it.
    own: String,
    pub stem: String,
    /// The whole name was given, for the exports of this preset: nothing is added to it.
    whole: Option<String>,
    /// Whether a file is there, looked at now and then.
    seen: Option<(PathBuf, Instant, bool)>,
}

impl Target {
    /// Named after the project of `st`, and its timeline that is open unless it is the first one, when
    /// they are not the same any more.
    pub fn follow(&mut self, st: &State) {
        let p = &st.doc.project;
        let timeline = p.timeline_names().iter().skip(1).find(|t| Some(t.0) == p.open_timeline).map(|t| t.1.to_owned());
        let of = (st.doc.path.clone(), timeline);
        if self.of.as_ref() == Some(&of) {
            return;
        }
        let own = |p: &PathBuf| Some((p.parent()?.to_path_buf(), p.file_stem()?.to_string_lossy().into_owned()));
        let videos = || std::env::var_os("USERPROFILE").map_or_else(std::env::temp_dir, |h| PathBuf::from(h).join("Videos"));
        let folder = self.of.as_ref().filter(|was| was.0 == of.0).map(|_| self.folder.clone());
        (self.folder, self.own) = of.0.as_ref().and_then(own).unwrap_or_else(|| (videos(), tr!("Untitled").to_owned()));
        // Another timeline of the same project goes beside the last one.
        self.folder = folder.unwrap_or_else(|| self.folder.clone());
        if let Some(name) = &of.1 {
            self.own = format!("{} - {}", self.own, rveg_engine::template::clean(name.trim()));
        }
        self.stem.clone_from(&self.own);
        (self.of, self.whole) = (Some(of), None);
    }

    /// What goes after the name typed, for the movie about `name`; `preset`: the place or the preset it is for.
    fn rest(&self, preset: &str, name: &str, suffix: &str) -> String {
        let about = if name.is_empty() { String::new() } else { format!(" - {name}") };
        about + if self.whole.as_deref() == Some(preset) { "" } else { suffix }
    }

    fn path(&self, rest: &str, extension: &str) -> PathBuf {
        let typed = allowed(&self.stem);
        let stem = if typed.is_empty() { &self.own } else { &typed };
        self.folder.join(format!("{stem}{rest}.{extension}"))
    }

    /// Whether there is a file at `path`, or a folder.
    fn is_there(&mut self, path: &Path) -> bool {
        match &self.seen {
            Some((p, at, there)) if p == path && at.elapsed() < Duration::from_secs(1) => *there,
            _ => {
                let there = path.exists();
                self.seen = Some((path.to_path_buf(), Instant::now(), there));
                there
            }
        }
    }
}

/// What the names say of an export with these settings, now.
fn suffix(presets: &Presets, order: &Order, s: &ProjectSettings) -> String {
    let now = crate::crash::now();
    presets.naming.suffix(&facts(presets, order, s, &now))
}

fn facts<'a>(presets: &'a Presets, order: &'a Order, settings: &'a ProjectSettings, now: &'a str) -> Facts<'a> {
    Facts { place: presets.named.as_deref().unwrap_or_else(|| presets.place.suffix()), order, settings, now }
}

/// The file of each of `movies`; `order`: as this project can have it.
pub fn paths(target: &Target, presets: &Presets, order: &Order, s: &ProjectSettings, movies: &[Movie]) -> Vec<PathBuf> {
    let (suffix, preset) = (suffix(presets, order, s), presets.key());
    movies.iter().map(|m| target.path(&target.rest(&preset, &m.name, &suffix), order.what.extension())).collect()
}

/// What the files will hold.
pub struct Coming<'a> {
    pub order: &'a Order,
    pub settings: &'a ProjectSettings,
    pub movies: &'a [Movie],
    /// That of the longest.
    pub length: Time,
    /// The sounds that go with the mix.
    pub parts: &'a [Part],
}

/// Returns whether what the names say was changed.
pub fn file_row(ui: &mut egui::Ui, target: &mut Target, presets: &mut Presets, coming: &Coming) -> bool {
    let &Coming { order, settings: s, movies, length, parts } = coming;
    theme::name(ui, tr!("File"));
    let (suffix, preset) = (suffix(presets, order, s), presets.key());
    let extension = order.what.extension();
    let rest = target.rest(&preset, &movies[0].name, &suffix);
    let path = target.path(&rest, extension);
    let pictures = order.what == What::Video(VideoCodec::Pictures);
    let shown = if pictures { export::folder_of(&path) } else { path.clone() };
    let there = target.is_there(&shown);
    let (mut browse, mut changed) = (false, false);
    ui.horizontal(|ui| {
        let hint = target.own.clone();
        let field = egui::TextEdit::singleline(&mut target.stem).id(egui::Id::unique("export name")).desired_width(170.0).hint_text(hint);
        ui.add(field).on_hover_text(tr!("The beginning of the name: that of the project, unless you type another one"));
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            browse = theme::tool(ui, icons::FOLDER, tr!("Browse…")).clicked();
            changed = naming_menu(ui, target, presets, order, s);
            ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                let mut tip = format!("{}\n{}", if pictures { tr!("Output folder") } else { tr!("Output file") }, shown.display());
                movies.iter().skip(1).for_each(|m| tip += &format!("\n{}", target.path(&target.rest(&preset, &m.name, &suffix), extension).display()));
                let end = if pictures || movies.len() > 1 { rest.clone() } else { format!("{rest}.{extension}") };
                let text = if movies.len() > 1 {
                    theme::note(trn!("{name} and {n} other", "{name} and {n} others", movies.len() - 1, name = end))
                } else {
                    match (pictures, there) {
                        (true, false) => {
                            let n = order.frame_rate(s).frame_at(length).max(1);
                            theme::note(trn!("{name}: a folder of {n} picture", "{name}: a folder of {n} pictures", n, name = if end.is_empty() { "…" } else { &end }))
                        }
                        // Nothing is ever taken out of a folder.
                        (true, true) => theme::note(tr!("already there: a new folder goes beside it")),
                        (_, true) if presets.naming.keep => theme::note(tr!("{name} (there already: it gets a number)", name = end)),
                        (_, true) => theme::note(tr!("{name} (will be replaced)", name = end)).color(theme::WARN),
                        (_, false) => theme::note(end),
                    }
                };
                if matches!(order.what, What::Sound(_)) {
                    parts.iter().for_each(|part| tip += &format!("\n{}", export::file_of(&path, part).display()));
                }
                ui.add(egui::Label::new(text).truncate()).on_hover_text(tip);
            });
        });
    });
    ui.end_row();
    if browse {
        // With several movies, the name asked for is what they have in common.
        let common = target.path(&target.rest(&preset, "", &suffix), extension);
        let name = common.file_name().unwrap_or_default().to_string_lossy().into_owned();
        let dialog = rfd::FileDialog::new().set_title(tr!("Export")).add_filter(extension.to_uppercase(), &[extension]).set_directory(&target.folder).set_file_name(&name);
        if let Some(p) = crate::outside::save_file(dialog, extension) {
            take(target, &p, &name, extension, preset);
        }
    }
    changed
}

/// The file `p` was given in place of the one called `offered`.
fn take(target: &mut Target, p: &Path, offered: &str, extension: &str, preset: String) {
    let (Some(folder), Some(name)) = (p.parent(), p.file_name()) else { return };
    let name = name.to_string_lossy();
    // The name offered, kept as it was: it still follows the place.
    if name != offered {
        let end = format!(".{extension}");
        (target.stem, target.whole) = (name.strip_suffix(&end).unwrap_or(&name).to_owned(), Some(preset));
    }
    target.folder = folder.to_path_buf();
}

/// What goes in the names. Returns whether it was changed.
fn naming_menu(ui: &mut egui::Ui, target: &mut Target, presets: &mut Presets, order: &Order, s: &ProjectSettings) -> bool {
    let button = theme::tool(ui, icons::TAG, tr!("What the name says: what the movie is for, the date, its size…"));
    let now = crate::crash::now();
    let before = presets.naming.clone();
    let mut naming: Naming = before.clone();
    egui::Popup::menu(&button).close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside).show(|ui| {
        let keep = tr!("Keep the file that is there: the new one gets a number");
        // As wide as its longest line, for the examples to be at its edge.
        let long = ui.painter().layout_no_wrap(keep.to_owned(), theme::font(theme::BODY), theme::TEXT).size().x;
        let width = (long + ui.spacing().icon_width + ui.spacing().icon_spacing).max(NAMING);
        ui.label(theme::strong(tr!("After the name")));
        for piece in Piece::ALL {
            let mut on = naming.has(piece);
            let example = export_names::said(piece, &facts(presets, order, s, &now));
            let changed = ui.horizontal(|ui| {
                ui.set_width(width);
                let changed = ui.checkbox(&mut on, piece.name()).changed();
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| ui.add(egui::Label::new(theme::note(example)).truncate()));
                changed
            });
            if changed.inner {
                naming.set(piece, on);
                // Asked for: a name that was given whole has it too.
                target.whole = None;
            }
        }
        ui.separator();
        ui.checkbox(&mut naming.keep, keep);
    });
    presets.naming = naming;
    presets.naming != before
}

#[cfg(test)]
mod tests {
    use rveg_core::FrameRate;
    use rveg_engine::Project;

    use super::*;
    use crate::export_presets::Place;

    fn target(stem: &str) -> Target {
        Target { folder: "D:/films".into(), own: "Trip".into(), stem: stem.into(), ..Target::default() }
    }

    #[test]
    fn a_file_is_named_after_the_project_and_what_it_is_for() {
        let mut presets = Presets::load("");
        let one = [Movie { name: String::new(), range: None }];
        let s = ProjectSettings { width: 1920, height: 1080, frame_rate: FrameRate::FPS_60, ..Default::default() };
        let name = |t: &Target, p: &Presets, movies: &[Movie]| paths(t, p, &p.order, &s, movies).iter().map(|p| p.file_name().unwrap().to_string_lossy().into_owned()).collect::<Vec<_>>();
        let mut t = target("Trip");
        assert_eq!(paths(&t, &presets, &presets.order, &s, &one), [PathBuf::from("D:/films/Trip.mp4")]);
        presets.choose(Place::YouTube);
        assert_eq!(name(&t, &presets, &one), ["Trip - YouTube.mp4"]);
        // A name with dots stays whole; without a name, that of the project.
        for (typed, wanted) in [("Trip v1.2", "Trip v1.2 - YouTube.mp4"), ("  ", "Trip - YouTube.mp4"), ("Day: 1?", "Day- 1- - YouTube.mp4")] {
            assert_eq!(name(&target(typed), &presets, &one), [wanted]);
        }
        // Given whole: as it is, for that place only.
        take(&mut t, Path::new("E:/out/Final.mp4"), "Trip - YouTube.mp4", "mp4", presets.key());
        assert_eq!(paths(&t, &presets, &presets.order, &s, &one), [PathBuf::from("E:/out/Final.mp4")]);
        presets.choose(Place::Discord);
        assert_eq!(name(&t, &presets, &one), ["Final - Discord.mp4"]);
        // The name offered, in another folder: it still says the place.
        take(&mut t, Path::new("F:/Final - Discord.mp4"), "Final - Discord.mp4", "mp4", presets.key());
        assert_eq!(paths(&t, &presets, &presets.order, &s, &one), [PathBuf::from("F:/Final - Discord.mp4")]);
        // One for each marker, and the size.
        presets.naming.set(Piece::Size, true);
        let two = ["Round 1", "Round 2"].map(|n| Movie { name: n.into(), range: None });
        assert_eq!(name(&target("Trip"), &presets, &two), ["Trip - Round 1 - Discord - 1080p60.mp4", "Trip - Round 2 - Discord - 1080p60.mp4"]);
    }

    #[test]
    fn a_timeline_gives_its_name_to_its_file() {
        let mut st = State::new(rveg_engine::Document::new(rveg_engine::demo::build()));
        st.doc.path = Some("D:/films/Trip.rveg".into());
        let mut t = Target::default();
        t.follow(&st);
        assert_eq!(t.path("", "mp4"), PathBuf::from("D:/films/Trip.mp4"));
        t.folder = "D:/exports".into();
        crate::timelines_ui::create(&mut st);
        t.follow(&st);
        assert_eq!(t.path("", "mp4"), PathBuf::from("D:/exports/Trip - Timeline 2.mp4"));
        // The main one keeps the name of the project.
        crate::timelines_ui::next(&mut st, true);
        t.follow(&st);
        assert_eq!(t.path("", "mp4"), PathBuf::from("D:/exports/Trip.mp4"));
    }

    #[test]
    fn each_marker_that_lasts_makes_a_movie() {
        let mut p: Project = rveg_engine::demo::build();
        p.markers.clear();
        let s = Time::from_seconds;
        for (at, long, label) in [(0.0, 0.0, "a moment"), (1.0, 2.0, "Round 1/2"), (4.0, 1.0, ""), (5.0, 500.0, "End"), (900.0, 1.0, "after everything")] {
            p.add_marker(Marker { length: s(long), ..Marker::new(s(at), label) });
        }
        let end = p.ends();
        let mut st = State::new(rveg_engine::Document::new(p));
        let mut span = Span::Each;
        span.settle(&st);
        let movies = span.movies(&st);
        assert_eq!(movies.iter().map(|m| (m.name.as_str(), m.range)).collect::<Vec<_>>(), [("Round 1-2", Some((s(1.0), s(3.0)))), ("Marker 3", Some((s(4.0), s(5.0)))), ("End", Some((s(5.0), end)))]);
        // Some of them are chosen: those alone; one that is only a moment changes nothing.
        st.markers.chosen = vec![st.doc.project.markers[0].id];
        assert_eq!(span.movies(&st).len(), 3);
        st.markers.chosen.push(st.doc.project.markers[3].id);
        assert_eq!(span.movies(&st).iter().map(|m| m.name.as_str()).collect::<Vec<_>>(), ["End"]);
        st.doc.edit("test", |p| p.markers.retain(|m| !m.lasts()));
        span.settle(&st);
        assert_eq!((span, span.movies(&st).len()), (Span::Whole, 1));
    }
}
