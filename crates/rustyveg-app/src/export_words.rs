//! In the "Export" window: the chapters of the movie and where its subtitles are ([`rveg_engine::chapters`],
//! [`rveg_engine::subtitles`]).

use eframe::egui::{self, vec2};
use rveg_core::i18n::trc;
use rveg_core::{Time, tr, trn};
use rveg_engine::chapters::{self, Chapters};
use rveg_engine::markers::MarkerColor;
use rveg_engine::order::{Captions, Order, What};
use rveg_engine::{Marker, Project, subtitles};

use crate::app::State;
use crate::{icons, theme};

/// How many markers of `p` have a name, all of them or those of a color.
fn named(p: &Project, color: Option<MarkerColor>) -> usize {
    let answers = |m: &&Marker| !m.label.trim().is_empty() && color.is_none_or(|c| m.color == c);
    p.markers.iter().filter(answers).count()
}

fn name(which: Chapters) -> String {
    match which {
        Chapters::None => trc("chapters", "None").to_owned(),
        Chapters::Named => tr!("Named markers").to_owned(),
        Chapters::Color(color) => tr!("Named markers: {color}", color = color.name()),
    }
}

/// The chapters of `span` go to the clipboard, for YouTube. Returns what to say of it.
fn copy(ctx: &egui::Context, p: &Project, which: Chapters, span: (Time, Time)) -> String {
    let y = chapters::for_youtube(p, which, span);
    if y.kept == 0 {
        return tr!("No marker has a name: a chapter is a marker with a name").to_owned();
    }
    ctx.copy_text(y.text.clone());
    let said = trn!("{n} chapter copied: paste it in the description of the video", "{n} chapters copied: paste them in the description of the video", y.kept);
    y.but().map_or(said.clone(), |but| format!("{said} · {but}"))
}

/// The button of the "Markers" panel: all those that have a name.
pub fn copy_button(ui: &mut egui::Ui, st: &mut State) {
    let p = &st.doc.project;
    let tip = tr!("Copy the markers that have a name as chapters, for the description of a YouTube video");
    if theme::tool_if(ui, named(p, None) > 0, icons::COPY, false, tip).clicked() {
        st.status = copy(ui.ctx(), p, Chapters::Named, (Time::ZERO, p.duration()));
    }
}

/// `span`: what is exported; `None`: several movies. Returns what to say once the chapters are copied.
pub fn chapters_row(ui: &mut egui::Ui, order: &mut Order, p: &Project, span: Option<(Time, Time)>, width: f32) -> Option<String> {
    let can = Order { chapters: Chapters::Named, ..*order }.chapters() != Chapters::None;
    if !can && !matches!(order.what, What::Sound(_)) {
        return None;
    }
    theme::name(ui, tr!("Chapters")).on_hover_text(tr!("The markers that have a name: players go from one to the other, and YouTube shows them once they are pasted in the description"));
    let mut said = None;
    let all = named(p, None);
    ui.horizontal(|ui| {
        let mut chosen = if can && all > 0 { order.chapters } else { Chapters::None };
        let before = chosen;
        let shown = if all == 0 { tr!("no marker has a name").to_owned() } else { name(chosen) };
        let menu = ui.add_enabled_ui(can && all > 0, |ui| {
            theme::combo("export_chapters").selected_text(shown).width(width).show_ui(ui, |ui| {
                let colors: Vec<MarkerColor> = MarkerColor::ALL.into_iter().filter(|c| named(p, Some(*c)) > 0).collect();
                let several = colors.len() > 1;
                for which in [Chapters::None, Chapters::Named].into_iter().chain(colors.into_iter().filter(|_| several).map(Chapters::Color)) {
                    let count = match which {
                        Chapters::None => String::new(),
                        Chapters::Named => all.to_string(),
                        Chapters::Color(color) => named(p, Some(color)).to_string(),
                    };
                    let text = theme::entry(&format!("{}\t{count}", name(which)));
                    if ui.add(egui::Button::selectable(chosen == which, text).min_size(vec2(250.0, 0.0))).clicked() {
                        chosen = which;
                    }
                }
            });
        });
        menu.response.on_disabled_hover_text(if can { tr!("A chapter is a marker with a name: double-click a marker to give it one") } else { tr!("Neither a WAV nor a FLAC holds chapters") });
        if chosen != before {
            order.chapters = chosen;
        }
        let Some(span) = span.filter(|_| chosen != Chapters::None) else { return };
        let y = chapters::for_youtube(p, chosen, span);
        let list = chapters::of(p, chosen, span);
        let lines: Vec<String> = list.iter().map(|c| format!("{}  {}", p.settings.frame_rate.timecode(c.from), c.title)).collect();
        if theme::tool_if(ui, y.kept > 0, icons::COPY, false, format!("{}\n\n{}", tr!("Copy them for the description of a YouTube video"), y.text.trim_end())).clicked() {
            said = Some(copy(ui.ctx(), p, chosen, span));
        }
        let count = trn!("{n} chapter", "{n} chapters", list.len());
        let mut tip = lines.join("\n");
        let text = match y.but() {
            Some(but) if !list.is_empty() => {
                tip += &format!("\n\n{but}");
                // What YouTube makes of them only matters there.
                if y.is_enough() { trn!("{n} for YouTube", "{n} for YouTube", y.kept) } else { tr!("too few for YouTube").to_owned() }
            }
            _ => String::new(),
        };
        let text = if text.is_empty() { count } else { format!("{count} · {text}") };
        let label = ui.add(egui::Label::new(theme::note(text)).truncate());
        if !tip.is_empty() {
            label.on_hover_text(tip);
        }
    });
    ui.end_row();
    said
}

pub fn subtitles_row(ui: &mut egui::Ui, order: &mut Order, p: &Project, span: (Time, Time)) {
    if (Order { captions: Captions::File, ..*order }).captions() == Captions::Picture {
        return;
    }
    theme::name(ui, tr!("Subtitles"));
    let found = subtitles::streams(p, span);
    ui.horizontal(|ui| {
        let options = [
            (Captions::Picture, trc("subtitles", "In the picture"), tr!("Everyone sees them, as they are in the preview")),
            (Captions::File, trc("subtitles", "In the file"), tr!("Out of the picture: whoever watches the movie shows or hides them, and picks their language if there are several. The player gives them its own look")),
            (Captions::Beside, trc("subtitles", "Beside it"), tr!("Out of the picture, in an .srt file under the same name: YouTube takes it, and players find it by themselves")),
        ];
        let mut chosen = if found.is_empty() { Captions::Picture } else { order.captions };
        ui.add_enabled_ui(!found.is_empty(), |ui| {
            if theme::choice(ui, &mut chosen, &options) {
                order.captions = chosen;
            }
        })
        .response
        .on_disabled_hover_text(tr!("No track that is shown holds subtitles. Those you import and those made from the voice do; the properties of a track say it for the others"));
        let names = found.iter().map(|s| s.name.as_str()).collect::<Vec<_>>().join(", ");
        if !names.is_empty() {
            ui.add(egui::Label::new(theme::note(&names)).truncate()).on_hover_text(names);
        }
    });
    ui.end_row();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chapters_go_to_the_clipboard_as_youtube_reads_them() {
        let mut p = Project::new(Default::default());
        let s = Time::from_seconds;
        for (at, label, color) in [(0.0, "Intro", MarkerColor::Yellow), (20.0, "Round 1", MarkerColor::Blue), (30.0, "", MarkerColor::Red), (45.0, "Round 2", MarkerColor::Blue)] {
            p.add_marker(Marker { color, ..Marker::new(s(at), label) });
        }
        assert_eq!((named(&p, None), named(&p, Some(MarkerColor::Blue)), named(&p, Some(MarkerColor::Red))), (3, 2, 0));
        let ctx = egui::Context::default();
        let copied = |which| {
            let mut said = String::new();
            let out = ctx.run_ui(egui::RawInput::default(), |ui| said = copy(ui.ctx(), &p, which, (Time::ZERO, s(90.0))));
            let text = out.platform_output.commands.into_iter().find_map(|c| if let egui::OutputCommand::CopyText(t) = c { Some(t) } else { None });
            (text, said)
        };
        let (text, said) = copied(Chapters::Named);
        assert_eq!(text.as_deref(), Some("00:00 Intro\n00:20 Round 1\n00:45 Round 2\n"));
        assert!(said.starts_with("3 chapters copied") && !said.contains('·'), "{said}");
        let (text, _) = copied(Chapters::Color(MarkerColor::Blue));
        assert_eq!(text.as_deref(), Some("00:00 Start\n00:20 Round 1\n00:45 Round 2\n"));
        assert_eq!(copied(Chapters::Color(MarkerColor::Red)).0, None);
    }
}
