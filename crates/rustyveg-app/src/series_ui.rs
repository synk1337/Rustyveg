//! How a file is read: numbered pictures (`shot_0001.png`, `shot_0002.png`…) as one video, and the
//! lines of interlaced videos.
//!
//! Nothing decides alone that photos are a video: a camera numbers them too. Those that come together
//! are asked about; one chosen alone stays a photo, and becomes a video from its menu.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use eframe::egui;
use rveg_core::i18n::n_;
use rveg_core::{FrameRate, tr, trn};
use rveg_engine::model::MediaItem;
use rveg_engine::{Id, MediaSource};
use rveg_media::Series;
use rveg_video::{Fields, Reading};

use crate::app::State;
use crate::{icons, theme};

/// Numbered pictures that come together are asked about from this many: fewer are photos.
pub const LEAST: usize = 10;

/// A file to import: how it is read, and the names of the folders that lead to it.
pub type Wanted = (PathBuf, Reading, Vec<String>);

/// Numbered pictures were chosen: one video, or photos?
pub struct Question {
    series: Vec<Series>,
    /// All the files that came with them. Empty: a video was asked for, there is nothing to choose.
    all: Vec<(PathBuf, Vec<String>)>,
    rate: FrameRate,
}

/// What was answered.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Answer {
    Video,
    Photos,
    /// Nothing is imported.
    Nothing,
}

impl Question {
    /// `None`: there is nothing to ask about these files.
    pub fn about(all: &[(PathBuf, Vec<String>)], rate: FrameRate) -> Option<Question> {
        let paths: Vec<PathBuf> = all.iter().map(|(p, _)| p.clone()).collect();
        let (series, _) = rveg_media::numbered::series_among(&paths, LEAST);
        (!series.is_empty()).then(|| Question { series, all: all.to_vec(), rate })
    }

    /// A video of the pictures numbered like this one.
    pub fn of_one(path: &Path, rate: FrameRate) -> Option<Question> {
        Some(Question { series: vec![Series::around(path)?], all: Vec::new(), rate })
    }

    /// The files to import, each series in the place of its first picture.
    pub fn files(self, answer: Answer) -> Vec<Wanted> {
        let photos = |(path, names): (PathBuf, Vec<String>)| (path, Reading::default(), names);
        match answer {
            Answer::Nothing => Vec::new(),
            Answer::Photos => self.all.into_iter().take(crate::media_ui::MOST_FILES).map(photos).collect(),
            Answer::Video => {
                let video = |s: &Series, names: Vec<String>| (s.first(), Reading::pictures(self.rate), names);
                if self.all.is_empty() {
                    return self.series.iter().map(|s| video(s, Vec::new())).collect();
                }
                let mut said = HashSet::new();
                let each = self.all.into_iter().filter_map(|(path, names)| match self.series.iter().position(|s| s.holds(&path)) {
                    Some(i) => said.insert(i).then(|| video(&self.series[i], names)),
                    None => Some(photos((path, names))),
                });
                each.take(crate::media_ui::MOST_FILES).collect()
            }
        }
    }

    /// The window that asks. `None`: not answered yet.
    pub fn window(&mut self, ctx: &egui::Context) -> Option<Answer> {
        /// Names shown at most.
        const SHOWN: usize = 6;
        let mut answer = None;
        let photos = self.all.len().min(crate::media_ui::MOST_FILES);
        let modal = egui::Modal::new(egui::Id::unique("numbered pictures")).show(ctx, |ui| {
            ui.set_width(460.0);
            theme::title(ui, icons::FILM, tr!("Image sequence"), "");
            let pictures: usize = self.series.iter().map(Series::pictures).sum();
            match self.series.len() {
                // It is already said to be one.
                1 if photos == 0 => ui.label(trn!("{n} numbered picture: one for each frame of the video", "{n} numbered pictures: one for each frame of the video", pictures)),
                1 => ui.label(trn!("{n} numbered picture: is it a video, one picture for each frame?", "{n} numbered pictures: are they a video, one picture for each frame?", pictures)),
                n => ui.label(tr!("{n} numbered pictures, in {series} sequences: are they videos, one picture for each frame?", n = pictures, series = n)),
            };
            for s in self.series.iter().take(SHOWN) {
                let missing = s.missing();
                let text = if missing > 0 { format!("{} · {}", s.name(), trn!("{n} missing", "{n} missing", missing)) } else { s.name() };
                theme::line(ui, theme::note(text)).on_hover_text(s.first().display().to_string());
            }
            if self.series.len() > SHOWN {
                ui.label(theme::note("…"));
            }
            ui.add_space(4.0);
            theme::grid(ui, "numbered pictures", |ui| {
                theme::name(ui, tr!("Frame rate")).on_hover_text(tr!("How many pictures each second shows. It can be changed later, in the properties of the media"));
                crate::inspector::frame_rate_field(ui, "numbered pictures", &mut self.rate);
                ui.end_row();
            });
            theme::buttons(ui, |ui| {
                let one = self.series.len() == 1;
                if theme::main_button(ui, true, if one { tr!("One video") } else { tr!("Videos") }).clicked() {
                    answer = Some(Answer::Video);
                }
                if photos > 0 && theme::other_button(ui, &trn!("{n} separate file", "{n} separate files", photos)).clicked() {
                    answer = Some(Answer::Photos);
                }
                if theme::other_button(ui, tr!("Cancel")).clicked() {
                    answer = Some(Answer::Nothing);
                }
            });
        });
        // A rate being typed: Enter is for it.
        if answer.is_none() && !ctx.egui_wants_keyboard_input() && ctx.input(|i| i.key_pressed(egui::Key::Enter)) {
            answer = Some(Answer::Video);
        } else if answer.is_none() && modal.should_close() {
            answer = Some(Answer::Nothing);
        }
        answer
    }
}

fn file_name(path: &Path) -> String {
    path.file_name().map_or(tr!("media").into(), |n| n.to_string_lossy().into_owned())
}

/// The name a file gives to its media.
pub fn name_of(path: &Path, reading: Reading) -> String {
    reading.pictures.and_then(|_| Series::from(path)).map_or_else(|| file_name(path), |s| s.name())
}

fn item(st: &State, media: Id) -> Option<(&MediaItem, PathBuf)> {
    let m = st.doc.project.media_item(media)?;
    let MediaSource::File { path } = &m.source else { return None };
    Some((m, st.rt.resolve(path)))
}

/// The pictures numbered like the photo `media` become a video, with it.
pub fn as_video(st: &mut State, media: Id) {
    let Some((m, path)) = item(st, media) else { return };
    let named = m.name == file_name(&path);
    let Some(series) = Series::around(&path) else {
        st.status = alone(&path);
        return;
    };
    let (rate, name) = (st.doc.project.settings.frame_rate, series.name());
    let first = st.as_written(series.first());
    let read = (Reading::pictures(rate), first, if named { Some(name) } else { None });
    st.doc.edit(n_("Read as one video"), |p| set(p, media, read.clone()));
    st.status = trn!("{n} picture read as one video, at {fps} fps: this can be changed in its properties", "{n} pictures read as one video, at {fps} fps: this can be changed in its properties", series.pictures(), fps = crate::app::fps_label(rate));
}

/// The video that `media` is becomes the photo of its first picture.
pub fn as_photo(st: &mut State, media: Id) {
    let Some((m, path)) = item(st, media) else { return };
    let Some(series) = Series::from(&path) else { return };
    // The very first one may be missing.
    let Some(first) = series.files().next() else { return };
    let named = m.name == series.name();
    let read = (Reading::default(), st.as_written(first.clone()), named.then(|| file_name(&first)));
    st.doc.edit(n_("Read as a photo"), |p| set(p, media, read.clone()));
}

fn set(p: &mut rveg_engine::Project, media: Id, (reading, path, name): (Reading, PathBuf, Option<String>)) {
    let Some(m) = p.media.iter_mut().find(|m| m.id == media) else { return };
    (m.reading, m.source) = (reading, MediaSource::File { path });
    if let Some(name) = name {
        m.name = name;
    }
}

/// No picture is numbered like this one.
pub fn alone(path: &Path) -> String {
    tr!("“{name}” is alone: the pictures of a video are in the same folder, and only their number changes (shot_0001.png, shot_0002.png…)", name = file_name(path))
}

/// How `media` is read, in its properties. Returns what was changed.
pub fn section(ui: &mut egui::Ui, st: &mut State, media: Id) -> Option<&'static str> {
    let rt = st.rt.clone();
    let (m, path) = item(st, media)?;
    let (mut reading, before) = (m.reading, m.reading);
    let info = rt.decoder(media).map(|d| d.info());
    let mut turn = None;
    if let Some(rate) = &mut reading.pictures {
        if let Some(series) = info.and_then(|i| i.series.as_ref()) {
            ui.label(trn!("{n} numbered picture, read as one video", "{n} numbered pictures, read as one video", series.pictures()));
            if series.missing() > 0 {
                ui.label(theme::warning(trn!("{n} picture is missing: the one before it stays in its place", "{n} pictures are missing: the one before them stays in their place", series.missing())));
            }
        }
        theme::grid(ui, "reading", |ui| {
            theme::name(ui, tr!("Frame rate")).on_hover_text(tr!("How many pictures each second shows. The clips keep their place and their length"));
            crate::inspector::frame_rate_field(ui, "media", rate);
            ui.end_row();
        });
        if ui.button(icons::with(icons::IMAGE, tr!("Read as a photo"))).on_hover_text(tr!("Only its first picture")).clicked() {
            turn = Some(false);
        }
    } else if info.is_some_and(|i| i.still) && rveg_media::numbered::has_number(&path) {
        let button = ui.button(icons::with(icons::FILM, tr!("Read as one video")));
        if button.on_hover_text(tr!("With the pictures numbered like this one in its folder: one picture for each frame")).clicked() {
            turn = Some(true);
        }
    } else if let Some(info) = info.filter(|i| !i.still) {
        let fields = &mut reading.fields;
        let woven = info.woven.is_some();
        if woven {
            ui.label(theme::note(tr!("Interlaced: {fps} pictures a second in the file, each made of two halves taken one after the other. Each half gives a whole picture", fps = crate::app::fps_label(info.file_rate()))));
        }
        theme::grid(ui, "reading", |ui| {
            theme::name(ui, tr!("Interlaced")).on_hover_text(tr!("Old camcorders, DVDs and television film one line out of two, then the others: what moves has teeth like a comb. They are taken away.\nIf a picture that moves trembles back and forth, choose the other order"));
            let automatic = if woven { tr!("Automatic: yes") } else { tr!("Automatic: no") };
            let name = |f: Fields| match f {
                Fields::Auto => tr!("Automatic"),
                Fields::Top => tr!("Upper lines first"),
                Fields::Bottom => tr!("Lower lines first"),
                Fields::Whole => tr!("No: whole pictures"),
            };
            let shown = if *fields == Fields::Auto { automatic } else { name(*fields) };
            theme::combo("fields").selected_text(shown).show_ui(ui, |ui| {
                for f in Fields::ALL {
                    ui.selectable_value(fields, f, name(f));
                }
            });
            ui.end_row();
        });
    }
    match turn {
        Some(true) => as_video(st, media),
        Some(false) => as_photo(st, media),
        None => {}
    }
    if turn.is_some() || reading == before {
        return None;
    }
    let m = st.doc.project.media.iter_mut().find(|m| m.id == media)?;
    m.reading = reading;
    Some(if reading.pictures != before.pictures { n_("Frame rate") } else { n_("Interlaced video") })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn folder(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("rustyveg-series-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn found(paths: &[PathBuf]) -> Vec<(PathBuf, Vec<String>)> {
        paths.iter().map(|p| (p.clone(), vec!["Shots".to_owned()])).collect()
    }

    #[test]
    fn numbered_pictures_chosen_together_are_asked_about() {
        let dir = folder("asked");
        let shots: Vec<PathBuf> = (1..=12).map(|n| dir.join(format!("shot_{n:04}.png"))).collect();
        let others = [dir.join("music.wav"), dir.join("cover.png")];
        shots.iter().chain(&others).for_each(|p| std::fs::write(p, "x").unwrap());
        let all: Vec<PathBuf> = others[..1].iter().chain(&shots).chain(&others[1..]).cloned().collect();
        let ask = || Question::about(&found(&all), FrameRate::FPS_24).unwrap();

        let files = ask().files(Answer::Video);
        assert_eq!(files.iter().map(|f| f.0.clone()).collect::<Vec<_>>(), [others[0].clone(), shots[0].clone(), others[1].clone()]);
        assert_eq!(files.iter().map(|f| f.1.pictures).collect::<Vec<_>>(), [None, Some(FrameRate::FPS_24), None]);
        assert!(files.iter().all(|f| f.2 == ["Shots"]));
        assert_eq!(name_of(&files[1].0, files[1].1), "shot_[0001-0012].png");
        let photos = ask().files(Answer::Photos);
        assert!(photos.len() == 14 && photos.iter().all(|f| f.1.is_usual()));
        assert!(ask().files(Answer::Nothing).is_empty());

        // A few of them, chosen by hand, are photos.
        assert!(Question::about(&found(&all[..6]), FrameRate::FPS_24).is_none());
        // One of them is enough to ask for the video.
        let one = Question::of_one(&shots[7], FrameRate::FPS_30).unwrap().files(Answer::Video);
        assert_eq!((one.len(), &one[0].0, one[0].1.pictures), (1, &shots[0], Some(FrameRate::FPS_30)));
        assert!(Question::of_one(&others[1], FrameRate::FPS_30).is_none());
        let _ = std::fs::remove_dir_all(dir);
    }
}
